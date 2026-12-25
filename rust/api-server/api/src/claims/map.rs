use crate::AppState;
use crate::world_map::RegionFilter;
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use entity::{claim_tech_state, shared::Region};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range, sync::Arc};
use tokio::{
    sync::Mutex,
    time::{Duration, Instant},
};

const OVERWORLD: u32 = 1;
const BATCH_SIZE: usize = 4096;
const CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaimMarker {
    // Entity IDs exceed JavaScript's safe integer range.
    id: String,
    name: String,
    tier: i32,
    region: Region,
    // The claim flag's position in the small-hex offset grid.
    x: i32,
    z: i32,
    tiles: i32,
    members: usize,
}

#[derive(Deserialize)]
pub(super) struct Params {
    regions: Option<String>,
    claim: Option<u64>,
}

// Only the full public list is retained. Filters and shared claim IDs never become cache keys.
#[derive(Default)]
pub(crate) struct ClaimMapCache {
    snapshot: Mutex<Option<Arc<Snapshot>>>,
}

struct Snapshot {
    started: Instant,
    body: Bytes,
    markers: Box<[MarkerRange]>,
}

struct MarkerRange {
    id: u64,
    region: Region,
    json: Range<usize>,
}

impl ClaimMapCache {
    async fn get(&self, state: &AppState) -> Result<Arc<Snapshot>, StatusCode> {
        // One request refreshes the snapshot. Release the lock before filtering or sending it.
        let mut cached = self.snapshot.lock().await;
        if let Some(snapshot) = cached.as_ref()
            && snapshot.started.elapsed() < CACHE_TTL
        {
            return Ok(Arc::clone(snapshot));
        }
        *cached = None;
        let snapshot = Arc::new(build_snapshot(state).await?);
        if snapshot.body.len() + size_of_val(&*snapshot.markers) <= MAX_CACHE_BYTES {
            *cached = Some(Arc::clone(&snapshot));
        }
        Ok(snapshot)
    }
}

impl Snapshot {
    fn select(&self, regions: &RegionFilter, claim: Option<u64>) -> Bytes {
        if regions.ids().is_none() {
            return self.body.clone();
        }
        // Copy whole serialized objects in their original order, including a shared selection once.
        let mut body = vec![b'['];
        for marker in &self.markers {
            if regions.includes(marker.region) || claim == Some(marker.id) {
                if body.len() > 1 {
                    body.push(b',');
                }
                body.extend_from_slice(&self.body[marker.json.clone()]);
            }
        }
        body.push(b']');
        body.into()
    }
}

#[derive(Deserialize)]
pub(super) struct RosterParams {
    ids: String,
}

#[derive(Serialize)]
struct RosterMember {
    id: String,
    name: String,
}

pub(super) async fn rosters(
    State(state): State<AppState>,
    Query(params): Query<RosterParams>,
) -> Result<impl IntoResponse, StatusCode> {
    if params.ids.len() > 419 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let ids = params
        .ids
        .split(',')
        .map(|id| {
            id.parse::<u64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or(StatusCode::BAD_REQUEST)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > 20 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let rosters: HashMap<_, _> = ids
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|id| {
            let owner = state.claim_state.get(&(id as i64))?.owner_player_entity_id as u64;
            let mut members = std::collections::BTreeMap::new();
            if let Some(rows) = state.claim_member_state.get(&id) {
                for row in rows.values().filter(|row| row.player_entity_id != 0) {
                    members.insert(row.player_entity_id as u64, row.user_name.clone());
                }
            }
            if owner != 0 {
                members.entry(owner).or_default();
            }
            Some((
                id.to_string(),
                members
                    .into_iter()
                    .map(|(id, name)| RosterMember {
                        id: id.to_string(),
                        name,
                    })
                    .collect::<Vec<_>>(),
            ))
        })
        .collect();
    Ok(Json(rosters))
}

pub(super) async fn list(
    State(state): State<AppState>,
    Query(params): Query<Params>,
) -> Result<impl IntoResponse, StatusCode> {
    let regions = RegionFilter::parse(params.regions.as_deref())?;
    let (body, age) = if regions.ids() == Some(&[]) && params.claim.is_none() {
        (Bytes::from_static(b"[]"), 0)
    } else {
        let snapshot = state.claim_map_cache.get(&state).await?;
        let body = snapshot.select(&regions, params.claim);
        (body, snapshot.started.elapsed().as_secs())
    };
    Ok((
        [
            (header::CACHE_CONTROL, "public, max-age=30"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        // Downstream caches count our snapshot's age against the same 30 seconds.
        [(header::AGE, age.to_string())],
        body,
    ))
}

async fn build_snapshot(state: &AppState) -> Result<Snapshot, StatusCode> {
    let started = Instant::now();
    let mut positions = state
        .claim_local_state
        .iter()
        .filter_map(|entry| {
            let location = entry
                .location
                .as_ref()
                .filter(|location| location.dimension == OVERWORLD)?;
            Some((
                entry.entity_id,
                entry.region,
                location.x,
                location.z,
                entry.num_tiles,
            ))
        })
        .collect::<Vec<_>>();
    positions.sort_unstable_by_key(|position| position.0);

    let upgrades = state
        .claim_tech_desc
        .iter()
        .map(|entry| entry.value().clone())
        .collect::<Vec<_>>();
    let starter = super::starter_claim_tier(&upgrades);
    let tier_upgrades = upgrades
        .iter()
        .filter(|upgrade| super::is_claim_tier_upgrade(&upgrade.tech_type))
        .map(|upgrade| (upgrade.id, upgrade.tier))
        .collect::<HashMap<_, _>>();

    // Project only the columns we need. No per-claim database requests or building lookups.
    let mut tiers = HashMap::with_capacity(positions.len());
    for batch in positions.chunks(BATCH_SIZE) {
        let learned = claim_tech_state::Entity::find()
            .select_only()
            .column(claim_tech_state::Column::EntityId)
            .column(claim_tech_state::Column::Learned)
            .filter(
                claim_tech_state::Column::EntityId.is_in(batch.iter().map(|position| position.0)),
            )
            .into_tuple::<(i64, Vec<i32>)>()
            .all(&state.conn)
            .await
            .map_err(|error| {
                tracing::error!(%error, "Could not load claim tech for world map");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        tiers.extend(learned.into_iter().map(|(id, learned)| {
            let tier = learned
                .iter()
                .filter_map(|upgrade| tier_upgrades.get(upgrade))
                .copied()
                .max()
                .unwrap_or(starter);
            (id, tier)
        }));
    }
    let mut body = vec![b'['];
    let mut markers = Vec::with_capacity(positions.len());
    for (id, region, x, z, tiles) in positions {
        let Some(name) = state.claim_state.get(&id).map(|row| row.name.clone()) else {
            continue;
        };
        let marker = ClaimMarker {
            id: (id as u64).to_string(),
            name,
            tier: tiers.get(&id).copied().unwrap_or(starter),
            region,
            x,
            z,
            tiles,
            members: state
                .claim_member_state
                .get(&(id as u64))
                .map_or(0, |members| members.len()),
        };
        if !markers.is_empty() {
            body.push(b',');
        }
        let start = body.len();
        serde_json::to_writer(&mut body, &marker).map_err(|error| {
            tracing::error!(%error, "Could not serialize world map claim");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        markers.push(MarkerRange {
            id: id as u64,
            region,
            json: start..body.len(),
        });
    }
    body.push(b']');
    Ok(Snapshot {
        started,
        body: Bytes::from(body.into_boxed_slice()),
        markers: markers.into_boxed_slice(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
        response::Response,
    };
    use sea_orm::{DatabaseBackend, DbErr, MockDatabase};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    fn map_state(db: sea_orm::DatabaseConnection) -> AppState {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db, tx, Default::default());
        for (id, region, name) in [(-1, 7, "A, \"雪\""), (42, 8, "B"), (77, 9, "C")] {
            state.claim_state.insert(
                id,
                entity::claim_state::Model {
                    entity_id: id,
                    owner_player_entity_id: 0,
                    owner_building_entity_id: 0,
                    name: name.into(),
                    neutral: false,
                    region,
                },
            );
            state.claim_local_state.insert(
                id as u64,
                entity::claim_local_state::Model {
                    entity_id: id,
                    supplies: 0,
                    building_maintenance: 0.0,
                    num_tiles: 10,
                    num_tile_neighbors: 0,
                    location: Some(entity::shared::location::Location {
                        x: 1,
                        z: 2,
                        dimension: OVERWORLD,
                    }),
                    treasury: 0,
                    xp_gained_since_last_coin_minting: 0,
                    supplies_purchase_threshold: 0,
                    supplies_purchase_price: 0.0,
                    building_description_id: 0,
                    region,
                },
            );
        }
        state
    }

    async fn request(app: &Router, query: &str) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/world-map/claims{query}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn markers(app: &Router, query: &str) -> (Value, u64) {
        let response = request(app, query).await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=30");
        let age = headers[header::AGE].to_str().unwrap().parse().unwrap();
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        (serde_json::from_slice(&body).unwrap(), age)
    }

    #[tokio::test(start_paused = true)]
    async fn hits_share_one_load_until_expiry_and_report_the_snapshot_age() {
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([Vec::<claim_tech_state::Model>::new(), vec![]])
            .into_connection();
        let state = map_state(db.clone());
        let app = super::super::get_routes().with_state(state.clone());
        let ((first, age), concurrent) = tokio::join!(markers(&app, ""), markers(&app, ""));
        assert_eq!(age, 0);
        assert_eq!(concurrent.0, first);
        state.claim_state.get_mut(&42).unwrap().name = "Renamed".into();
        state.claim_local_state.remove(&77);
        tokio::time::advance(Duration::from_secs(2)).await;
        let (hit, age) = markers(&app, "").await;
        assert_eq!(hit, first);
        assert_eq!(age, 2);
        tokio::time::advance(CACHE_TTL - Duration::from_secs(2)).await;
        let (fresh, age) = markers(&app, "").await;
        assert_eq!(age, 0);
        assert_eq!(fresh.as_array().unwrap().len(), 2);
        assert_eq!(fresh[1]["name"], "Renamed");
        assert_eq!(db.into_transaction_log().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn filters_and_exact_shared_ids_are_request_local_even_on_a_filtered_miss() {
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([Vec::<claim_tech_state::Model>::new()])
            .into_connection();
        let app = super::super::get_routes().with_state(map_state(db.clone()));
        let (selected, _) = markers(&app, "?regions=9&claim=18446744073709551615").await;
        let (all, _) = markers(&app, "").await;
        assert_eq!(all.as_array().unwrap().len(), 3);
        assert_eq!(all[0]["id"], u64::MAX.to_string());
        assert_eq!(all[0]["name"], "A, \"雪\"");
        assert_eq!(selected, json!([all[0], all[2]]));
        for (query, expected) in [
            ("?regions=8,8&claim=42", json!([all[1]])),
            ("?regions=9,7", json!([all[0], all[2]])),
            ("?regions=none&claim=42", json!([all[1]])),
            ("?regions=none&claim=43", json!([])),
            ("?regions=none", json!([])),
            ("?regions=9", json!([all[2]])),
        ] {
            assert_eq!(markers(&app, query).await.0, expected, "{query}");
        }
        for query in ["?regions=0", "?regions=256&claim=42", "?claim=-1"] {
            assert_eq!(request(&app, query).await.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(db.into_transaction_log().len(), 1);
    }

    #[tokio::test]
    async fn disabled_regions_skip_loading_and_failed_refreshes_are_retried() {
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_errors([DbErr::Custom("failed read".into())])
            .append_query_results([Vec::<claim_tech_state::Model>::new()])
            .into_connection();
        let app = super::super::get_routes().with_state(map_state(db.clone()));
        assert_eq!(markers(&app, "?regions=none").await.0, json!([]));
        let error = request(&app, "").await;
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!error.headers().contains_key(header::CACHE_CONTROL));
        assert_eq!(markers(&app, "").await.0.as_array().unwrap().len(), 3);
        assert_eq!(db.into_transaction_log().len(), 2);
    }

    #[tokio::test]
    async fn roster_route_returns_current_unique_members_and_preserves_exact_ids() {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let claim_id = 9_007_199_254_740_993i64;
        state.claim_state.insert(
            claim_id,
            entity::claim_state::Model {
                entity_id: claim_id,
                owner_player_entity_id: -1,
                owner_building_entity_id: 0,
                name: "Monitor test".into(),
                neutral: false,
                region: 7,
            },
        );
        for id in [1, 2] {
            state.add_claim_member(entity::claim_member_state::Model {
                entity_id: id,
                claim_entity_id: claim_id,
                player_entity_id: 42,
                user_name: "Bea".into(),
                inventory_permission: false,
                build_permission: false,
                officer_permission: false,
                co_owner_permission: false,
                region: 7,
            });
        }
        let app = super::super::get_routes().with_state(state);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/world-map/claim-rosters?ids={claim_id},1,{claim_id}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({ (claim_id.to_string()): [
                {"id": "42", "name": "Bea"},
                {"id": "18446744073709551615", "name": ""}
            ] })
        );
        let invalid = app
            .oneshot(
                Request::builder()
                    .uri("/world-map/claim-rosters?ids=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    }
}
