use super::footprint::{Cell, at, offsets};
use super::grid::Grid;
use super::*;
use sea_orm::DatabaseTransaction;
mod layers;
use crate::AppState;
pub(crate) use layers::{attach, refresh};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(FromQueryResult)]
struct LiveBuilding {
    building_description_id: i32,
    direction_index: i32,
    x: Option<i64>,
    z: Option<i64>,
}

#[derive(FromQueryResult)]
pub(super) struct Landmark {
    building_id: i32,
    direction: i32,
    x: i32,
    z: i32,
}

impl Landmark {
    pub(super) fn coordinates(self) -> ((i32, i32), Cell) {
        ((self.building_id, self.direction), (self.x, self.z))
    }
}

// Old imports did not save their world origin. Match their original anchors (even if
// later edited) against present buildings of the same type and rotation.
pub(super) async fn recover_origin(
    tx: &DatabaseTransaction,
    id: &str,
    name: &str,
    grid: &Grid,
    landmarks: impl Iterator<Item = ((i32, i32), Cell)>,
    preferred: Option<Cell>,
) -> Result<Option<Cell>, Error> {
    let old = Landmark::find_by_statement(sql(
        "SELECT building_id,direction,x,z FROM claim_plan_change
         WHERE plan=$1 AND layer=0 AND building_id IS NOT NULL AND author='Claim import'
         AND EXISTS(SELECT 1 FROM claim_plan p WHERE p.id=$1 AND p.name=$2)",
        [id.into(), name.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    if old.is_empty() {
        return Ok(None);
    }
    let mut by_kind = HashMap::<_, HashSet<Cell>>::new();
    for (kind, cell) in landmarks {
        by_kind.entry(kind).or_default().insert(cell);
    }
    let Some(seed) = old
        .iter()
        .filter(|b| by_kind.contains_key(&(b.building_id, b.direction)))
        .min_by_key(|b| by_kind[&(b.building_id, b.direction)].len())
    else {
        return Ok(None);
    };
    let mut candidates = Vec::new();
    for &(x, z) in &by_kind[&(seed.building_id, seed.direction)] {
        let offset = (x - seed.x - grid.grid_x, z - seed.z - grid.grid_z);
        if offset.1 % 2 != 0 {
            continue;
        }
        let score = old
            .iter()
            .filter(|b| {
                by_kind
                    .get(&(b.building_id, b.direction))
                    .is_some_and(|cells| {
                        cells
                            .contains(&(b.x + grid.grid_x + offset.0, b.z + grid.grid_z + offset.1))
                    })
            })
            .count();
        if score >= old.len().min(3) {
            let distance = preferred.map_or(0, |(x, z)| {
                offset.0.abs_diff(x) as u64 + offset.1.abs_diff(z) as u64
            });
            candidates.push((score, std::cmp::Reverse(distance), offset));
        }
    }
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    let Some(&(score, _, offset)) = candidates.first() else {
        return Ok(None);
    };
    // Without a known claim boundary, don't show terrain for an ambiguous match.
    if preferred.is_none() && candidates.get(1).is_some_and(|c| c.0 == score) {
        return Ok(None);
    }
    Ok(Some(offset))
}

struct Building {
    id: i32,
    name: String,
    direction: i32,
    anchor: Cell,
    cells: Vec<Cell>,
    perimeter: Vec<Cell>,
}

#[derive(Default, Deserialize)]
pub(crate) struct ImportOptions {
    #[serde(default)]
    separate_layers: Vec<Field>,
}

pub(crate) async fn create(
    State(state): State<AppState>,
    Path(claim): Path<i64>,
    options: Option<Json<ImportOptions>>,
) -> Result<impl IntoResponse, Error> {
    let (name, snapshot) = load(&state, claim).await?;
    let options = options.map(|Json(options)| options).unwrap_or_default();
    let plan = persist(&state.conn, name, claim, snapshot, &options).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(plan)))
}

async fn load(state: &AppState, claim: i64) -> Result<(String, Snapshot), Error> {
    let name = state
        .claim_state
        .get(&claim)
        .ok_or((StatusCode::NOT_FOUND, "Claim not found."))?
        .name
        .clone();
    let region = state
        .claim_local_state
        .get(&(claim as u64))
        .ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Claim region is unavailable.",
        ))?
        .region;
    let locations = state.claim_locations.clone();
    let roads = state.atlas_roads.clone();
    let (tiles, paving) = tokio::task::spawn_blocking(move || {
        let tiles = locations.planner_tiles(region, claim as u64).ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Claim tiles are not ready. Try again after the region syncs.",
        ))?;
        if tiles.is_empty() {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "This claim has no overworld tiles.",
            ));
        }
        let paving = roads.planner_paving(region, &tiles).ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Claim paving is not ready. Try again after the region syncs.",
        ))?;
        Ok((tiles, paving))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the claim layout.",
        )
    })??;

    let rows = LiveBuilding::find_by_statement(sql(
        "SELECT b.building_description_id,b.direction_index,l.x,l.z FROM building_state b
         LEFT JOIN location_state l ON l.entity_id=b.entity_id AND l.region=b.region
         WHERE b.claim_entity_id=$1 AND b.region=$2 AND (l.dimension=1 OR l.entity_id IS NULL) ORDER BY b.entity_id",
        [claim.into(), region.into()],
    ))
    .all(&state.conn)
    .await
    .map_err(database_error)?;
    let mut buildings = Vec::with_capacity(rows.len());
    for row in rows {
        let desc = state
            .building_desc
            .get(&i64::from(row.building_description_id))
            .ok_or((
                StatusCode::SERVICE_UNAVAILABLE,
                "A claim building description is unavailable.",
            ))?;
        let (Some(x), Some(z)) = (row.x, row.z) else {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "A claim building location is unavailable.",
            ));
        };
        let anchor = (x as i32, -(z as i32));
        let shape = offsets(&desc.footprint, row.direction_index);
        buildings.push(Building {
            id: row.building_description_id,
            name: desc.name.clone(),
            direction: row.direction_index,
            anchor,
            perimeter: shape.perimeter.into_iter().map(|d| at(anchor, d)).collect(),
            cells: shape.cells.into_iter().map(|d| at(anchor, d)).collect(),
        });
    }

    Ok((name, Snapshot::new(tiles, paving, buildings)?))
}

fn grid_bounds(
    tiles: &HashSet<Cell>,
    buildings: &[Building],
) -> Result<(i32, i32, i32, i32), Error> {
    let mut coords = tiles
        .iter()
        .map(|&(x, z)| (x, -z))
        .chain(buildings.iter().flat_map(|b| {
            std::iter::once(b.anchor).chain(b.cells.iter().chain(&b.perimeter).copied())
        }));
    let (x, z) = coords.next().expect("nonempty claim");
    let (mut left, mut right, mut top, mut bottom) = (x, x, z, z);
    for (x, z) in coords {
        left = left.min(x);
        right = right.max(x);
        top = top.min(z);
        bottom = bottom.max(z);
    }
    left -= 2;
    top = (top - 2) & !1; // Even translation preserves the stagger of every row.
    let cols = (right - left + 3).max(32);
    let rows = (bottom - top + 3).max(32);
    if cols > 1024 || rows > 1024 || cols * rows > 262144 {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Claim is too spread out for a planner grid. No tiles were imported.",
        ));
    }
    Ok((cols, rows, left, top))
}

#[derive(Serialize)]
struct Structure {
    id: i32,
    name: String,
    direction: i32,
    anchor: i32,
    cells: Vec<i32>,
    perimeter: Vec<i32>,
}

/// Compact local indices are independent of any planner's current dimensions.
#[derive(Serialize)]
struct Snapshot {
    left: i32,
    top: i32,
    cols: i32,
    rows: i32,
    claimed: Vec<i32>,
    paving: BTreeMap<i32, Vec<i32>>,
    buildings: Vec<Structure>,
}
impl Snapshot {
    fn new(
        tiles: HashSet<Cell>,
        paving: HashMap<Cell, i32>,
        buildings: Vec<Building>,
    ) -> Result<Self, Error> {
        let (cols, rows, left, top) = grid_bounds(&tiles, &buildings)?;
        let index = |(x, z): Cell| (z - top) * cols + x - left;
        let mut claimed: Vec<_> = tiles.into_iter().map(|(x, z)| index((x, -z))).collect();
        claimed.sort_unstable();
        let mut materials = BTreeMap::<i32, Vec<i32>>::new();
        for ((x, z), material) in paving {
            materials.entry(material).or_default().push(index((x, -z)));
        }
        for cells in materials.values_mut() {
            cells.sort_unstable();
        }
        let buildings = buildings
            .into_iter()
            .map(|b| Structure {
                id: b.id,
                name: b.name,
                direction: b.direction,
                anchor: index(b.anchor),
                cells: b.cells.into_iter().map(index).collect(),
                perimeter: b.perimeter.into_iter().map(index).collect(),
            })
            .collect();
        Ok(Self {
            left,
            top,
            cols,
            rows,
            claimed,
            paving: materials,
            buildings,
        })
    }
}
async fn persist(
    db: &DatabaseConnection,
    name: String,
    claim: i64,
    snap: Snapshot,
    options: &ImportOptions,
) -> Result<CreatedPlan, Error> {
    let (cols, rows) = (snap.cols, snap.rows);
    let tx = db.begin().await.map_err(database_error)?;
    let plan = CreatedPlan::insert(&tx, name, cols, rows).await?;
    let id = &plan.id;
    tx.execute_raw(sql(
        "INSERT INTO claim_plan_alignment VALUES($1,$2,$3,$4)",
        [
            id.clone().into(),
            claim.into(),
            snap.left.into(),
            snap.top.into(),
        ],
    ))
    .await
    .map_err(database_error)?;
    let mut writer = ImportWriter {
        tx: &tx,
        plan: id,
        revision: 0,
        cols,
    };
    write_snapshot(&mut writer, &snap, 0, 0, 0, options).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(plan)
}

async fn write_snapshot(
    writer: &mut ImportWriter<'_>,
    snap: &Snapshot,
    base: i32,
    x: i32,
    z: i32,
    options: &ImportOptions,
) -> Result<(), Error> {
    let cols = writer.cols;
    let index = |i: i32| (i / snap.cols + z) * cols + i % snap.cols + x;
    let indices = |v: &[i32]| v.iter().copied().map(index).collect::<Vec<_>>();
    let claim_layer = writer
        .layer_for(options, Field::Claim, base, "Claim tiles")
        .await?;
    let paving_layer = writer
        .layer_for(options, Field::Tile, base, "Paving")
        .await?;
    let building_layer = writer
        .layer_for(options, Field::Building, base, "Buildings")
        .await?;
    writer
        .write(
            claim_layer,
            "claim",
            "claimed",
            indices(&snap.claimed),
            None,
        )
        .await?;
    for (material, cells) in &snap.paving {
        writer
            .write(
                paving_layer,
                "tile",
                &material.to_string(),
                indices(cells),
                None,
            )
            .await?;
    }
    // Real structures can overlap (e.g. on platforms). Keep both intact and individually editable.
    let mut occupied = vec![(building_layer, HashSet::<i32>::new(), HashSet::<i32>::new())];
    for building in &snap.buildings {
        let cells = indices(&building.cells);
        let perimeter = indices(&building.perimeter);
        let layer = match occupied.iter().position(|(_, used, clearance)| {
            cells
                .iter()
                .all(|i| !used.contains(i) && !clearance.contains(i))
                && perimeter.iter().all(|i| !used.contains(i))
        }) {
            Some(i) => i,
            None => {
                let prefix = if building_layer == base {
                    "Structures"
                } else {
                    "Buildings"
                };
                let name = format!("{prefix} {}", occupied.len() + 1);
                let layer = writer.add_layer(base, &name).await?;
                occupied.push((layer, HashSet::new(), HashSet::new()));
                occupied.len() - 1
            }
        };
        occupied[layer].1.extend(&cells);
        occupied[layer].2.extend(&perimeter);
        writer
            .write(
                occupied[layer].0,
                "building",
                &building.name,
                cells,
                Some((
                    index(building.anchor),
                    building.id,
                    building.direction,
                    perimeter,
                )),
            )
            .await?;
    }
    Ok(())
}

struct ImportWriter<'a> {
    tx: &'a sea_orm::DatabaseTransaction,
    plan: &'a str,
    revision: i32,
    cols: i32,
}

impl ImportWriter<'_> {
    async fn layer_for(
        &mut self,
        options: &ImportOptions,
        field: Field,
        base: i32,
        name: &str,
    ) -> Result<i32, Error> {
        if options.separate_layers.contains(&field) {
            self.add_layer(base, name).await
        } else {
            Ok(base)
        }
    }

    async fn add_layer(&mut self, parent: i32, name: &str) -> Result<i32, Error> {
        let layer = self.revision + 1;
        self.write(layer, "layer", name, vec![], None).await?;
        // Ground has no creation revision. New-plan imports use top-level layers;
        // attached imports keep every part under the claim's existing group.
        if parent != 0 {
            self.tx
                .execute_raw(sql(
                    "INSERT INTO claim_plan_part(plan,layer,parent) VALUES($1,$2,$3)",
                    [self.plan.into(), layer.into(), parent.into()],
                ))
                .await
                .map_err(database_error)?;
        }
        Ok(layer)
    }

    async fn write(
        &mut self,
        layer: i32,
        kind: &str,
        value: &str,
        cells: Vec<i32>,
        building: Option<(i32, i32, i32, Vec<i32>)>,
    ) -> Result<(), Error> {
        self.revision += 1;
        let anchor = building
            .as_ref()
            .map(|b| b.0)
            .or_else(|| cells.first().copied())
            .unwrap_or(0);
        self.tx.execute_raw(sql(
            "INSERT INTO claim_plan_change(plan,revision,request_id,author,layer,x,z,kind,value,cells,building_id,direction,perimeter)
             VALUES($1,$2,$3,'Claim import',$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            [self.plan.into(),self.revision.into(),format!("import-{}",self.revision).into(),layer.into(),
             (anchor%self.cols).into(),(anchor/self.cols).into(),kind.into(),value.into(),cells.into(),
             building.as_ref().map(|b|b.1).into(),building.as_ref().map(|b|b.2).into(),building.map(|b|b.3).into()],
        )).await.map_err(database_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with planner migrations"]
    async fn imported_footprints_reopen_and_erase_as_units_on_a_large_board() {
        use axum::{body::to_bytes, response::IntoResponse};
        let db =
            sea_orm::Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
        let building = || Building {
            id: 17,
            name: "Workshop".into(),
            direction: 2,
            anchor: (135, -51),
            cells: vec![(135, -51), (136, -50)],
            perimeter: vec![(136, -51)],
        };
        let tiles = (100..=140).map(|x| (x, 51)).collect();
        let CreatedPlan { id, edit_code } = persist(
            &db,
            "Test import".into(),
            99,
            Snapshot::new(
                tiles,
                HashMap::from([((135, 51), 12)]),
                vec![building(), building()],
            )
            .unwrap(),
            &ImportOptions::default(),
        )
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(sharing::EDIT_CODE_HEADER, edit_code.parse().unwrap());
        let response = read(
            State(db.clone()),
            Path(id.clone()),
            Query(Cursor { after: 0 }),
            headers.clone(),
        )
        .await
        .unwrap()
        .into_response();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let cols = page["cols"].as_i64().unwrap() as i32;
        assert_eq!(cols, 45);
        let changes = page["changes"].as_array().unwrap();
        assert_eq!(changes[0]["cells"].as_array().unwrap().len(), 41);
        assert_eq!(changes[1]["value"], "12");
        let b = &changes[2];
        assert_eq!(b["direction"], 2);
        assert_eq!(b["cells"], changes[4]["cells"]);
        assert_ne!(b["layer"], changes[4]["layer"]);
        let cells: Vec<i32> = serde_json::from_value(b["cells"].clone()).unwrap();
        let x = b["x"].as_i64().unwrap() as i32;
        let z = b["z"].as_i64().unwrap() as i32;
        assert_eq!(z % 2, 1);
        assert_eq!(cells, vec![z * cols + x, (z + 1) * cols + x + 1]);
        assert_eq!(changes[1]["cells"][0], cells[0]);
        let send = |action| {
            append(
                &db,
                &id,
                headers.clone(),
                Edit {
                    grid: None,
                    grid_version: 0,
                    editor: Some("second editor".into()),
                    author: "Another editor".into(),
                    request_id: nanoid::nanoid!(),
                    action,
                },
            )
        };
        let erase = |indices: &[i32]| Action::Brush {
            building: None,
            layer: 0,
            field: Field::Building,
            value: None,
            cells: indices
                .iter()
                .map(|&index| BrushCell { index, expected: 3 })
                .collect(),
        };
        assert!(send(erase(&cells[..1])).await.is_err());
        let mark = || Action::Set {
            layer: 0,
            x: x + 1,
            z,
            field: Field::Building,
            value: Some("Marker".into()),
            expected: 0,
        };
        assert!(send(mark()).await.is_err());
        let erased = send(erase(&cells)).await.unwrap();
        let marker = send(mark()).await.unwrap();
        assert!(send(Action::Revert { revision: erased }).await.is_err());
        send(Action::Revert { revision: marker }).await.unwrap();
        send(Action::Revert { revision: erased }).await.unwrap();
        assert!(send(mark()).await.is_err());
        send(Action::Redo { revision: erased }).await.unwrap();
        assert!(send(mark()).await.is_ok());
        db.execute_raw(sql("DELETE FROM claim_plan WHERE id=$1", [id.into()]))
            .await
            .unwrap();
    }
}
