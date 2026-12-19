use std::collections::HashMap;

use crate::{AppRouter, AppState};
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use entity::cargo_desc;
use entity::item_desc;
use sea_orm::{DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ts_rs::TS;

pub(crate) fn get_routes() -> AppRouter {
    Router::new().route(
        "/api/bitcraft/itemsAndCargo",
        axum_codec::routing::get(list_items_and_cargo).into(),
    )
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type")]
pub(crate) enum ItemCargo {
    Item(Arc<item_desc::Model>),
    Cargo(Arc<cargo_desc::Model>),
}

impl ItemCargo {
    fn tier_and_tag(&self) -> (i32, &str) {
        match self {
            Self::Item(row) => (row.tier, &row.tag),
            Self::Cargo(row) => (row.tier, &row.tag),
        }
    }

    pub(crate) fn sort_key(&self) -> (bool, i32, i32, bool) {
        // Preserve the original stable item-before-cargo tie break for shared IDs.
        let (tier, id, cargo) = match self {
            Self::Item(row) => (row.tier, row.id, false),
            Self::Cargo(row) => (row.tier, row.id, true),
        };
        (tier <= 0, tier, id, cargo)
    }
}

#[derive(FromQueryResult)]
struct NameMatch {
    id: i32,
    is_cargo: bool,
    match_rank: i32,
    similarity: f32,
}

async fn search_names(
    conn: &sea_orm::DatabaseConnection,
    search: &str,
    tier: Option<i32>,
    tag: Option<&str>,
) -> Result<Vec<NameMatch>, sea_orm::DbErr> {
    NameMatch::find_by_statement(name_search_statement(search, tier, tag))
        .all(conn)
        .await
}

fn name_search_statement(search: &str, tier: Option<i32>, tag: Option<&str>) -> Statement {
    let pattern = format!(
        "%{}%",
        search
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let fuzzy = search.chars().count() >= 3;
    let match_clause = if fuzzy {
        "name ILIKE $2 ESCAPE '\\' OR (name % $1 AND similarity(name, $1) >= 0.5)"
    } else {
        "name ILIKE $2 ESCAPE '\\'"
    };
    let score = if fuzzy {
        "similarity(name, $1)"
    } else {
        "0::real"
    };
    let sql = format!(
        "WITH candidates AS (\
         SELECT id, false AS is_cargo, CASE WHEN lower(name) = lower($1) THEN 0 WHEN name ILIKE $2 ESCAPE '\\' THEN 1 ELSE 2 END AS match_rank, {score} AS similarity FROM item_desc WHERE item_list_id <= 0 AND ($3::integer IS NULL OR tier = $3) AND ($4::text IS NULL OR tag = $4) AND ({match_clause}) \
         UNION ALL SELECT id, true AS is_cargo, CASE WHEN lower(name) = lower($1) THEN 0 WHEN name ILIKE $2 ESCAPE '\\' THEN 1 ELSE 2 END AS match_rank, {score} AS similarity FROM cargo_desc WHERE ($3::integer IS NULL OR tier = $3) AND ($4::text IS NULL OR tag = $4) AND ({match_clause})) \
         SELECT * FROM candidates WHERE match_rank < 2 OR similarity >= 0.65 OR NOT EXISTS (SELECT 1 FROM candidates WHERE match_rank < 2 OR similarity >= 0.65)"
    );
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            search.into(),
            pattern.into(),
            tier.into(),
            tag.map(str::to_owned).into(),
        ],
    )
}

#[cfg(test)]
#[path = "../../benches/catalog-page/replay.rs"]
mod page_benchmark;

#[cfg(test)]
mod name_search_tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::inventory::resolution_tests::{cargo_description, item_description};

    #[test]
    fn catalog_pages_preserve_order_filters_and_snapshot_visibility() {
        let catalog = Catalog::default();
        for (id, tier, item_list_id) in [(1, 0, 0), (2, 1, -1), (3, -1, 0), (4, 1, 1)] {
            catalog.upsert_item(item_desc::Model {
                id,
                tier,
                item_list_id,
                ..item_description()
            });
        }
        catalog.upsert_cargo(cargo_description());
        let before = catalog.snapshot();
        let (rows, total) = catalog_page(&before, None, None, None, 0, 10);
        assert_eq!(total, 4);
        assert_eq!(
            rows.iter().map(ItemCargo::sort_key).collect::<Vec<_>>(),
            [
                (false, 1, 2, false),
                (false, 1, 2, true),
                (true, -1, 3, false),
                (true, 0, 1, false)
            ]
        );
        let (rows, total) = catalog_page(&before, None, Some(1), Some(""), 1, 1);
        assert_eq!(total, 2);
        assert!(matches!(rows.as_slice(), [ItemCargo::Cargo(_)]));
        assert!(
            catalog_page(&before, None, None, None, u64::MAX, 10)
                .0
                .is_empty()
        );
        catalog.remove_item(2);
        catalog.remove_cargo(2);
        let after = catalog.snapshot();
        assert_eq!(after.listing().len(), 2);
        assert_eq!(after.visible_items().len(), 2);
        assert_eq!(before.visible_items().len(), 3);
        assert_eq!(before.listing().len(), 4);
    }

    #[test]
    fn search_ranks_snapshot_matches_and_skips_stale_candidates() {
        let catalog = Catalog::default();
        catalog.upsert_item(item_description());
        catalog.upsert_cargo(cargo_description());
        catalog.upsert_item(item_desc::Model {
            id: 3,
            item_list_id: 1,
            ..item_description()
        });
        catalog.upsert_item(item_desc::Model {
            id: 4,
            tier: 2,
            ..item_description()
        });
        catalog.upsert_item(item_desc::Model {
            id: 5,
            ..item_description()
        });
        let hit = |id, match_rank, similarity| NameMatch {
            id,
            is_cargo: id == 2,
            match_rank,
            similarity,
        };
        let hits = vec![
            hit(1, 1, 0.6),
            hit(2, 1, 0.8),
            hit(3, 0, 1.0),
            hit(4, 0, 1.0),
            hit(5, 0, 0.5),
            hit(6, 0, 1.0),
        ];
        let (rows, total) = catalog_page(&catalog.snapshot(), Some(hits), Some(1), None, 0, 2);
        assert_eq!(total, 3);
        assert_eq!(rows[0].sort_key().2, 5);
        assert!(matches!(rows[1], ItemCargo::Cargo(_)));
    }

    #[test]
    fn long_search_is_parameterized_and_searches_both_types() {
        let statement = name_search_statement("O'_%", None, None);
        assert!(statement.sql.as_str().contains("FROM item_desc"));
        assert!(statement.sql.as_str().contains("FROM cargo_desc"));
        assert!(statement.sql.as_str().contains("name % $1"));
        assert!(
            statement
                .sql
                .as_str()
                .contains("similarity(name, $1) >= 0.5")
        );
        assert!(statement.sql.as_str().contains("NOT EXISTS"));
        assert!(!statement.sql.as_str().contains("O'_%"));
        assert!(
            format!("{:?}", statement.values)
                .as_str()
                .contains("\\\\_\\\\%")
        );
    }

    #[test]
    fn short_search_is_substring_only() {
        let statement = name_search_statement("ab", None, None);
        assert!(!statement.sql.as_str().contains("name % $1"));
        assert!(!statement.sql.as_str().contains("similarity(name"));
    }
}

#[derive(Deserialize)]
pub(crate) struct ItemsAndCargoParams {
    page: Option<u64>,
    per_page: Option<u64>,
    search: Option<String>,
    tier: Option<i32>,
    tag: Option<String>,
    no_item_list: Option<bool>,
}

#[derive(Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct ItemsAndCargoResponse {
    items: Vec<ItemCargo>,
    per_page: u64,
    total: u64,
    page: u64,
    pages: u64,
}

#[derive(Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct MetaResponse {
    tags: Vec<String>,
    tiers: Vec<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct ItemsAndCargollResponse {
    cargo_desc: Arc<HashMap<i32, Arc<cargo_desc::Model>>>,
    item_desc: Arc<HashMap<i32, Arc<item_desc::Model>>>,
}
pub(crate) async fn get_all(
    state: State<AppState>,
) -> Result<axum_codec::Codec<ItemsAndCargollResponse>, (StatusCode, &'static str)> {
    let descriptions = state.catalog.snapshot();
    Ok(axum_codec::Codec(ItemsAndCargollResponse {
        cargo_desc: Arc::clone(&descriptions.cargo),
        item_desc: Arc::clone(descriptions.visible_items()),
    }))
}

pub(crate) async fn list_items_and_cargo(
    state: State<AppState>,
    Query(params): Query<ItemsAndCargoParams>,
) -> Result<axum_codec::Codec<ItemsAndCargoResponse>, (StatusCode, &'static str)> {
    let page = params.page.unwrap_or(1).max(1);
    let posts_per_page = params.per_page.unwrap_or(5).max(1);
    let search = params.search.map(|search| search.to_lowercase());
    let tier = params.tier;
    let tag = params.tag;
    let _no_item_list = params.no_item_list;
    let name_matches = if let Some(search) = search.as_deref().filter(|search| !search.is_empty()) {
        Some(
            search_names(&state.conn, search, tier, tag.as_deref())
                .await
                .map_err(|error| {
                    tracing::error!(%error, "Failed to search item and cargo names");
                    (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
                })?,
        )
    } else {
        None
    };
    let descriptions = state.catalog.snapshot();
    let (items, total) = catalog_page(
        &descriptions,
        name_matches,
        tier,
        tag.as_deref(),
        (page - 1).saturating_mul(posts_per_page),
        posts_per_page,
    );
    Ok(axum_codec::Codec(ItemsAndCargoResponse {
        items,
        per_page: posts_per_page,
        total,
        page,
        pages: total.div_ceil(posts_per_page),
    }))
}

fn catalog_page(
    descriptions: &crate::catalog::Descriptions,
    names: Option<Vec<NameMatch>>,
    tier: Option<i32>,
    tag: Option<&str>,
    start: u64,
    limit: u64,
) -> (Vec<ItemCargo>, u64) {
    let matches = |row: &ItemCargo| {
        let (row_tier, row_tag) = row.tier_and_tag();
        tier.is_none_or(|t| t == row_tier) && tag.is_none_or(|t| t == row_tag)
    };
    let range = |len: usize| {
        start.min(len as u64) as usize..start.saturating_add(limit).min(len as u64) as usize
    };
    if let Some(names) = names {
        // Resolve just the SQL candidates. The snapshot can have changed during the query.
        let mut ranked = Vec::with_capacity(names.len());
        for name in names {
            let row = if name.is_cargo {
                descriptions
                    .cargo
                    .get(&name.id)
                    .cloned()
                    .map(ItemCargo::Cargo)
            } else {
                descriptions
                    .items
                    .get(&name.id)
                    .filter(|item| item.item_list_id <= 0)
                    .cloned()
                    .map(ItemCargo::Item)
            };
            if let Some(row) = row.filter(matches) {
                ranked.push((name, row));
            }
        }
        ranked.sort_unstable_by(|(a, left), (b, right)| {
            a.match_rank
                .cmp(&b.match_rank)
                .then_with(|| b.similarity.total_cmp(&a.similarity))
                .then_with(|| left.sort_key().cmp(&right.sort_key()))
        });
        let total = ranked.len();
        let page = ranked.drain(range(total)).map(|(_, row)| row).collect();
        return (page, total as u64);
    }

    let mut rows = descriptions.listing();
    if let Some(tier) = tier {
        let target = (tier <= 0, tier);
        let first = rows.partition_point(|row| {
            let t = row.tier_and_tag().0;
            (t <= 0, t) < target
        });
        rows = &rows[first..];
        rows = &rows[..rows.partition_point(|row| row.tier_and_tag().0 == tier)];
    }
    if tag.is_none() {
        return (rows[range(rows.len())].to_vec(), rows.len() as u64);
    }
    let mut page = Vec::new();
    let mut total = 0;
    for row in rows.iter().filter(|row| matches(row)) {
        if total >= start && (page.len() as u64) < limit {
            page.push(row.clone());
        }
        total += 1;
    }
    (page, total)
}

pub(crate) async fn meta(
    state: State<AppState>,
) -> Result<axum_codec::Codec<MetaResponse>, (StatusCode, &'static str)> {
    let descriptions = state.catalog.snapshot();
    let metadata = descriptions.metadata();
    Ok(axum_codec::Codec(MetaResponse {
        tiers: metadata
            .item_tiers
            .union(&metadata.cargo_tiers)
            .copied()
            .collect(),
        tags: metadata
            .item_tags
            .union(&metadata.cargo_tags)
            .cloned()
            .collect(),
    }))
}
