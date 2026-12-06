use super::import::Landmark;
use super::*;
use crate::world_map::{PlannerTerrain, planner_terrain};

#[derive(Serialize, FromQueryResult)]
struct Source {
    id: String,
    name: String,
    #[serde(skip)]
    world_x: Option<i32>,
    #[serde(skip)]
    world_z: Option<i32>,
    #[serde(skip)]
    stone_x: Option<i32>,
    #[serde(skip)]
    stone_z: Option<i32>,
}

#[derive(Deserialize)]
pub(super) struct Choice {
    claim: Option<String>,
    #[serde(default)]
    alignment_only: bool,
    #[serde(default)]
    surroundings: bool,
}

#[derive(Serialize)]
pub(super) struct Background {
    sources: Vec<Source>,
    claim: Option<String>,
    grid_version: i32,
    // World offset of board cell (0, 0), with rows increasing south.
    board_origin: Option<(i32, i32)>,
    // Only the background samples and paving use the padded row stride.
    margin: i32,
    claim_stone: Option<(i32, i32)>,
    terrain: Option<PlannerTerrain>,
    // Material ID to background indices, excluding the source claim.
    paving: Option<std::collections::BTreeMap<i32, Vec<i32>>>,
    notice: Option<&'static str>,
}

pub(super) async fn read(
    State(state): State<crate::AppState>,
    Path(link): Path<String>,
    Query(choice): Query<Choice>,
    headers: HeaderMap,
    axum::Extension(directory): axum::Extension<std::path::PathBuf>,
) -> Result<Json<Background>, Error> {
    let tx = state
        .conn
        .begin_with_config(
            Some(sea_orm::IsolationLevel::RepeatableRead),
            Some(sea_orm::AccessMode::ReadOnly),
        )
        .await
        .map_err(database_error)?;
    let id = sharing::access(&tx, &link, &headers, false).await?.plan;
    let grid = grid::Grid::find_by_statement(sql(
        "SELECT * FROM claim_plan WHERE id=$1",
        [id.clone().into()],
    ))
    .one(&tx)
    .await
    .map_err(database_error)?
    .ok_or(NOT_FOUND)?;
    // Multiple imported claims can occupy the same planner coordinates. Give
    // each its own background; never merge their unrelated world locations.
    let sources = Source::find_by_statement(sql(
        "SELECT source.*, stone.x::int AS stone_x, stone.z::int AS stone_z FROM (
            SELECT a.claim::text AS id,COALESCE(c.name,a.claim::text) AS name,a.world_x,a.world_z
            FROM claim_plan_alignment a LEFT JOIN claim_state c ON c.entity_id=a.claim WHERE a.plan=$1
            UNION ALL
            SELECT c.entity_id::text,c.name,NULL,NULL FROM claim_state c JOIN claim_plan p ON p.name=c.name
            WHERE p.id=$1 AND EXISTS(SELECT 1 FROM claim_plan_change h WHERE h.plan=p.id AND h.layer=0
                AND h.author='Claim import' AND h.building_id IS NOT NULL)
            AND NOT EXISTS(SELECT 1 FROM claim_plan_alignment a WHERE a.plan=p.id AND a.claim=c.entity_id)
         ) source LEFT JOIN claim_state owner ON owner.entity_id=source.id::bigint
         LEFT JOIN location_state stone ON stone.entity_id=owner.owner_building_entity_id AND stone.region=owner.region AND stone.dimension=1
         ORDER BY (source.name=(SELECT name FROM claim_plan WHERE id=$1)) DESC, source.name,source.id",
        [id.clone().into()],
    ))
    .all(&tx)
    .await
    .map_err(database_error)?;
    let source = choice
        .claim
        .as_ref()
        .and_then(|wanted| sources.iter().find(|s| &s.id == wanted))
        .or_else(|| sources.first());
    let mut origin = None;
    if let Some(s) = source {
        origin = match (s.world_x, s.world_z) {
            (Some(x), Some(z)) => Some((x, z)),
            _ => {
                let anchors = Landmark::find_by_statement(sql(
                    "SELECT b.building_description_id AS building_id,b.direction_index AS direction,l.x::int AS x,(-l.z)::int AS z
                     FROM building_state b JOIN location_state l USING(region,entity_id) WHERE l.dimension=1 AND b.claim_entity_id=$1",
                    [s.id.parse::<i64>().map_err(|_| NOT_FOUND)?.into()],
                ))
                .all(&tx)
                .await
                .map_err(database_error)?;
                import::recover_origin(
                    &tx,
                    &id,
                    &s.name,
                    &grid,
                    anchors.into_iter().map(Landmark::coordinates),
                    None,
                )
                .await?
            }
        };
    }
    tx.commit().await.map_err(database_error)?;
    let claim = source.map(|s| s.id.clone());
    let mut notice = None;
    let mut paving = None;
    let board_origin = origin.map(|(x, z)| (x + grid.grid_x, z + grid.grid_z));
    let claim_stone = source.and_then(|s| {
        let (left, top) = board_origin?;
        Some((s.stone_x? - left, -s.stone_z? - top))
    });
    let margin = if choice.surroundings && !choice.alignment_only && origin.is_some() {
        24
    } else {
        0
    };
    let terrain = if choice.alignment_only {
        None
    } else if let Some((left, top)) = board_origin {
        let (left, top) = (left - margin, top - margin);
        let (cols, rows) = (grid.cols + 2 * margin, grid.rows + 2 * margin);
        let source_region = claim
            .as_ref()
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|id| {
                state
                    .claim_local_state
                    .get(&id)
                    .map(|local| (id, local.region))
            });
        let (atlas, nearby) = tokio::task::spawn_blocking(move || {
            let nearby = source_region.and_then(|(id, region)| {
                let claimed = state.claim_locations.planner_tiles(region, id)?;
                let tiles = state.atlas_roads.planner_surroundings(
                    region,
                    (left, -top - rows + 1),
                    (left + cols - 1, -top),
                    &claimed,
                )?;
                let mut materials = std::collections::BTreeMap::<i32, Vec<i32>>::new();
                for ((x, z), material) in tiles {
                    materials
                        .entry(material)
                        .or_default()
                        .push((-z - top) * cols + x - left);
                }
                Some(materials)
            });
            (planner_terrain(&directory, left, top, cols, rows), nearby)
        })
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not load planner surroundings.",
            )
        })?;
        paving = nearby;
        match atlas {
            Ok(terrain) => Some(terrain),
            Err(error) => {
                tracing::warn!(%error, "Could not read planner terrain from the atlas");
                notice = Some("The atlas terrain snapshot is unavailable.");
                None
            }
        }
    } else {
        notice = Some(if claim.is_some() {
            "Could not align this older import with the current claim."
        } else {
            "Import a claim to give this plan a world location."
        });
        None
    };
    Ok(Json(Background {
        sources,
        claim,
        grid_version: grid.grid_version,
        board_origin,
        margin,
        claim_stone,
        terrain,
        paving,
        notice,
    }))
}
