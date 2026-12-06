use super::*;
use entity::building_desc::{FootprintTile, FootprintType};

pub(super) type Cell = (i32, i32);

#[derive(Serialize)]
pub(super) struct Shape {
    pub cells: Vec<Cell>,
    pub perimeter: Vec<Cell>,
}

// BitCraft rotates axial deltas around the building origin by direction_index / 2.
// Return offsets for an even board row; north is up (decreasing planner row).
pub(super) fn offsets(footprint: &[FootprintTile], direction: i32) -> Shape {
    let mut cells = Vec::new();
    let mut perimeter = Vec::new();
    for tile in footprint {
        let (mut q, mut r) = (tile.x, tile.z);
        for _ in 0..(direction / 2).rem_euclid(6) {
            (q, r) = (q + r, -q);
        }
        let target = if tile.footprint_type == FootprintType::Perimeter {
            &mut perimeter
        } else {
            &mut cells
        };
        target.push((q + r.div_euclid(2), -r));
    }
    cells.sort_unstable();
    cells.dedup();
    if cells.is_empty() {
        cells.push((0, 0));
    }
    cells.sort_by_key(|&(x, z)| x.abs() + z.abs());
    perimeter.sort_unstable();
    perimeter.dedup();
    Shape { cells, perimeter }
}

pub(super) fn at((x, z): Cell, (dx, dz): Cell) -> Cell {
    (x + dx + (z & 1) * (dz & 1), z + dz)
}

#[derive(Serialize, FromQueryResult)]
pub(super) struct CatalogEntry {
    id: i64,
    name: String,
    icon_asset_name: String,
    tier: Option<i32>,
}

pub(super) async fn catalog(
    State(db): State<DatabaseConnection>,
) -> Result<Json<Vec<CatalogEntry>>, Error> {
    let entries = CatalogEntry::find_by_statement(sql(
        "SELECT id, name, icon_asset_name, (functions->0->>'level')::integer AS tier
         FROM player_buildable_building_desc ORDER BY name,id",
        [],
    ))
    .all(&db)
    .await
    .map_err(database_error)?;
    if entries.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Player construction recipes are not ready yet.",
        ));
    }
    Ok(Json(entries))
}

pub(super) async fn description(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<entity::building_desc::Model, Error> {
    entity::building_desc::Model::find_by_statement(sql(
        "SELECT * FROM player_buildable_building_desc WHERE id=$1",
        [i64::from(id).into()],
    ))
    .one(db)
    .await
    .map_err(database_error)?
    .ok_or((
        StatusCode::NOT_FOUND,
        "This building has no player construction recipe.",
    ))
}

#[derive(Serialize)]
pub(super) struct Footprints {
    id: i32,
    rotations: Vec<Shape>,
}

pub(super) async fn shapes(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
) -> Result<Json<Footprints>, Error> {
    let desc = description(&db, id).await?;
    Ok(Json(Footprints {
        id,
        rotations: (0..6).map(|r| offsets(&desc.footprint, 2 * r)).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_asymmetric_footprint_crosses_an_odd_row() {
        let tile = |x, z, footprint_type| FootprintTile {
            x,
            z,
            footprint_type,
        };
        let shape = offsets(
            &[
                tile(0, 0, FootprintType::Platform),
                tile(1, 0, FootprintType::Hitbox),
                tile(0, 2, FootprintType::Walkable),
                tile(1, -1, FootprintType::Perimeter),
            ],
            2,
        );
        let anchor = (40, 35);
        let absolute = |cells: Vec<Cell>| {
            cells
                .into_iter()
                .map(|d| at(anchor, d))
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(absolute(shape.cells), [(40, 35), (41, 36), (42, 35)].into());
        assert_eq!(absolute(shape.perimeter), [(40, 36)].into());
    }
}
