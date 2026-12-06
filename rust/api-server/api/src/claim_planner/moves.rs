use super::*;
use sea_orm::DatabaseTransaction;
use std::collections::{HashMap, HashSet};

#[derive(Deserialize)]
pub(super) struct SelectionMove {
    from: i32,
    to: i32,
    items: Vec<Picked>,
}

#[derive(Deserialize)]
struct Picked {
    revision: i32,
    // A tile stroke may be partially selected. Buildings always move whole.
    cells: Option<Vec<i32>>,
}

#[derive(Clone, Copy)]
enum Transform {
    Shift { dq: i32, dr: i32 },
    Rotate,
}

impl Transform {
    fn index(self, index: i32, anchor: (i32, i32), grid: grid::Grid) -> Result<i32, Error> {
        let row = index / grid.cols;
        let q = index % grid.cols - row / 2;
        let (q, row) = match self {
            Self::Shift { dq, dr } => (q + dq, row + dr),
            Self::Rotate => {
                // In planner axial space (rows increase south), clockwise is
                // (dq,dr) -> (-dr,dq+dr), the same turn as footprint direction +2.
                let (x, z) = anchor;
                let aq = x - z / 2;
                let (dq, dr) = (q - aq, row - z);
                (aq - dr, z + dq + dr)
            }
        };
        let col = q + row.div_euclid(2);
        if (0..grid.cols).contains(&col) && (0..grid.rows).contains(&row) {
            Ok(row * grid.cols + col)
        } else {
            Err((
                StatusCode::CONFLICT,
                "The selection and its clearance must fit on the board.",
            ))
        }
    }
}

pub(super) struct Batch<'a> {
    tx: &'a DatabaseTransaction,
    plan: &'a str,
    first: i32,
    next: i32,
    request: &'a str,
    author: &'a str,
    editor: Option<&'a str>,
}

impl<'a> Batch<'a> {
    pub(super) fn new(
        tx: &'a DatabaseTransaction,
        plan: &'a str,
        first: i32,
        author: &'a str,
        editor: Option<&'a str>,
        request: &'a str,
    ) -> Self {
        Self {
            tx,
            plan,
            first,
            next: first,
            request,
            author,
            editor,
        }
    }

    async fn write(&mut self, change: &Change) -> Result<(), Error> {
        let request = if self.next == self.first {
            self.request.to_owned()
        } else {
            nanoid::nanoid!()
        };
        self.tx.execute_raw(sql("INSERT INTO claim_plan_change
            (plan,revision,move_group,request_id,author,editor,layer,kind,x,z,cells,perimeter,value,building_id,direction,reverts,redo)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
            [self.plan.into(), self.next.into(), self.first.into(), request.into(), self.author.into(), self.editor.into(),
             change.layer.into(), change.kind.as_str().into(), change.x.into(), change.z.into(),
             change.cells.clone().into(), change.perimeter.clone().into(), change.value.as_deref().into(),
             change.value.as_ref().and(change.building_id).into(), change.value.as_ref().and(change.direction).into(),
             change.reverts.into(), change.redo.into()]
        )).await.map_err(database_error)?;
        self.next += 1;
        Ok(())
    }
    pub(super) async fn apply(
        &mut self,
        grid: grid::Grid,
        selection: SelectionMove,
    ) -> Result<(), EditError> {
        let (cols, rows) = (grid.cols, grid.rows);
        let bounds = 0..cols * rows;
        if !bounds.contains(&selection.from)
            || !bounds.contains(&selection.to)
            || selection.from == selection.to
            || selection.items.is_empty()
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Choose a different destination on the board.",
            )
                .into());
        }
        let from = (selection.from % cols, selection.from / cols);
        let to = (selection.to % cols, selection.to / cols);
        // Convert odd-row offset coordinates to axial coordinates before translating.
        let dq = to.0 - to.1 / 2 - (from.0 - from.1 / 2);
        let dr = to.1 - from.1;
        self.transform(grid, selection.items, Transform::Shift { dq, dr })
            .await
    }

    pub(super) async fn rotate(
        &mut self,
        grid: grid::Grid,
        revisions: Vec<i32>,
    ) -> Result<(), EditError> {
        if revisions.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "Select a building to rotate.").into());
        }
        let items = revisions
            .into_iter()
            .map(|revision| Picked {
                revision,
                cells: None,
            })
            .collect();
        self.transform(grid, items, Transform::Rotate).await
    }

    async fn transform(
        &mut self,
        grid: grid::Grid,
        items: Vec<Picked>,
        transform: Transform,
    ) -> Result<(), EditError> {
        let (tx, id) = (self.tx, self.plan);
        let (cols, rows) = (grid.cols, grid.rows);
        let ids: Vec<_> = items.iter().map(|item| item.revision).collect();
        let mut sources: HashMap<_, _> = Change::find_by_statement(sql(
            "SELECT c.* FROM claim_plan_change c
        JOIN claim_plan_active_change a USING(plan,revision) WHERE c.plan=$1 AND c.revision=ANY($2)
        AND c.value IS NOT NULL AND c.kind IN ('tile','claim','building')
        AND NOT EXISTS(SELECT 1 FROM claim_plan_live l WHERE l.plan=c.plan AND l.layer=c.layer)",
            [id.into(), ids.clone().into()],
        ))
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|c| (c.revision, c))
        .collect();
        let mut placements = Vec::new();
        let mut layers = HashSet::new();
        for item in items {
            let mut c = sources.remove(&item.revision).ok_or(CONFLICT)?;
            if layers.insert(c.layer) {
                require_layer(tx, id, c.layer).await?;
            }
            let anchor = c.z * cols + c.x;
            if matches!(transform, Transform::Rotate)
                && (c.kind != "building" || c.building_id.is_none() || c.direction.is_none())
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Only placed buildings have a rotation.",
                )
                    .into());
            }
            let shift = |index| transform.index(index, (c.x, c.z), grid);
            let cells = match (c.kind.as_str(), item.cells) {
                ("building", None) => c.cells.clone().unwrap_or_else(|| vec![anchor]),
                ("claim" | "tile", Some(cells)) => cells,
                _ => return Err(CONFLICT.into()),
            };
            let stroke: Vec<_> = cells
                .iter()
                .map(|&index| BrushCell {
                    index,
                    expected: c.revision,
                })
                .collect();
            validate_stroke(tx, id, c.layer, &c.kind, &None, &stroke, cols, rows).await?;
            let dest = cells
                .iter()
                .copied()
                .map(shift)
                .collect::<Result<Vec<_>, _>>()?;
            let perimeter = c
                .perimeter
                .as_deref()
                .map(|v| v.iter().copied().map(shift).collect::<Result<Vec<_>, _>>())
                .transpose()?;
            let src_anchor = if c.kind == "building" {
                anchor
            } else {
                cells[0]
            };
            let dest_anchor = shift(src_anchor)?;
            let value = c.value.take();
            c.x = src_anchor % cols;
            c.z = src_anchor / cols;
            c.cells = Some(cells);
            self.write(&c).await?;

            c.x = dest_anchor % cols;
            c.z = dest_anchor / cols;
            c.value = value;
            if matches!(transform, Transform::Rotate) {
                c.direction = c.direction.map(|d| (d + 2).rem_euclid(12));
            }
            c.cells = Some(dest);
            c.perimeter = perimeter;
            placements.push(c);
        }
        // Clear every source before placing anything: a translated group can overlap itself.
        for c in placements {
            let cells = c.cells.as_ref().expect("translated move cells");
            if c.kind == "building" {
                // Ignore only these source revisions, never the building type.
                // New placements from this batch must still block each other.
                require_building_space(
                    tx,
                    id,
                    c.layer,
                    cells,
                    c.perimeter.as_deref().unwrap_or_default(),
                    cols,
                    &ids,
                )
                .await?;
            } else {
                let occupied = latest_cells(tx, id, c.layer, &c.kind, cells.clone(), cols).await?;
                if occupied.values().any(|(_, v, _)| v.is_some()) {
                    return Err((
                        StatusCode::CONFLICT,
                        "The destination already contains an unselected item on this layer.",
                    )
                        .into());
                }
            }
            self.write(&c).await?;
        }
        Ok(())
    }

    pub(super) async fn toggle(
        &mut self,
        target: i32,
        redo: bool,
        cols: i32,
    ) -> Result<bool, EditError> {
        let (tx, id) = (self.tx, self.plan);
        let members = tx
            .query_all_raw(sql(
                "SELECT revision FROM claim_plan_change WHERE plan=$1 AND move_group=(
        SELECT move_group FROM claim_plan_change WHERE plan=$1 AND revision=$2 AND reverts IS NULL)
        ORDER BY revision",
                [id.into(), target.into()],
            ))
            .await
            .map_err(database_error)?;
        if members.is_empty() {
            return Ok(false);
        }
        let mut revisions = members
            .iter()
            .map(|r| r.try_get::<i32>("", "revision"))
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        if !redo {
            revisions.reverse();
        }
        for rev in revisions {
            let mut c = toggle_target(tx, id, rev, redo, cols).await?;
            c.value = None;
            c.reverts = Some(rev);
            c.redo = redo;
            c.cells = None;
            c.perimeter = None;
            self.write(&c).await?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;

    #[test]
    fn in_place_turn_matches_catalog_for_both_row_parities() {
        use entity::building_desc::{FootprintTile, FootprintType};
        let shape = [
            FootprintTile {
                x: 2,
                z: 1,
                footprint_type: FootprintType::Platform,
            },
            FootprintTile {
                x: -1,
                z: 2,
                footprint_type: FootprintType::Perimeter,
            },
        ];
        let grid = grid::Grid {
            cols: 32,
            rows: 32,
            grid_x: 0,
            grid_z: 0,
            grid_version: 0,
        };
        for anchor in [(10, 10), (10, 11)] {
            let index = |offset| {
                let (x, z) = footprint::at(anchor, offset);
                z * grid.cols + x
            };
            for direction in (0..12).step_by(2) {
                let current = footprint::offsets(&shape, direction);
                let next = footprint::offsets(&shape, (direction + 2) % 12);
                for (before, after) in [
                    (current.cells, next.cells),
                    (current.perimeter, next.perimeter),
                ] {
                    let actual: HashSet<_> = before
                        .into_iter()
                        .map(|d| Transform::Rotate.index(index(d), anchor, grid).unwrap())
                        .collect();
                    assert_eq!(actual, after.into_iter().map(index).collect());
                }
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with planner migrations"]
    async fn overlapping_move_is_atomic_and_reversible() {
        let db = Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let id = nanoid::nanoid!();
        db.execute_raw(sql(
            "INSERT INTO claim_plan(id,name) VALUES($1,'Move test')",
            [id.clone().into()],
        ))
        .await
        .unwrap();
        // Mixed layers, a partial paving stroke and an asymmetric rotated footprint.
        db.execute_raw(sql("INSERT INTO claim_plan_change(plan,revision,request_id,author,kind,value,layer,x,z,cells,perimeter,building_id,direction)
           VALUES ($1,1,'layer','Test','layer','Buildings',1,0,0,NULL,NULL,NULL,NULL),
                  ($1,2,'house','Test','building','House',1,3,2,ARRAY[67,99],ARRAY[68,132],42,4),
                  ($1,3,'road','Test','tile','12',0,3,2,ARRAY[67,99,130,135],NULL,NULL,NULL),
                  ($1,4,'blocked','Test','building','Marker',1,6,3,ARRAY[102],NULL,NULL,NULL)",[id.clone().into()])).await.unwrap();
        let send = |request: &str, action| {
            append(
                &db,
                &id,
                HeaderMap::new(),
                Edit {
                    grid: None,
                    grid_version: 0,
                    editor: Some("editor".into()),
                    request_id: request.into(),
                    author: "Editor".into(),
                    action,
                },
            )
        };
        let shift = |to| {
            Action::Move(SelectionMove {
                from: 67,
                to,
                items: vec![
                    Picked {
                        revision: 3,
                        cells: Some(vec![67, 99]),
                    },
                    Picked {
                        revision: 2,
                        cells: None,
                    },
                ],
            })
        };
        // Its new clearance would hit the marker. All clears must roll back.
        assert_eq!(
            send("blocked-move", shift(101)).await.unwrap_err().1,
            "Marker at (6, 3) occupies hex (6, 3) on this layer."
        );
        assert!(send("outside", shift(1023)).await.is_err());
        // Destination hex 132 used to be this building's own reserved clearance.
        let group = send("move", shift(99)).await.unwrap();
        assert_eq!(group, 5);
        assert_eq!(send("move", shift(99)).await.unwrap(), group);
        assert!(send("stale", shift(99)).await.is_err());
        let placed=Change::find_by_statement(sql("SELECT * FROM claim_plan_change WHERE plan=$1 AND move_group=$2 AND kind='building' AND value IS NOT NULL",[id.clone().into(),group.into()])).one(&db).await.unwrap().unwrap();
        assert_eq!(
            (
                placed.layer,
                placed.x,
                placed.z,
                placed.direction,
                placed.building_id
            ),
            (1, 3, 3, Some(4), Some(42))
        );
        assert_eq!(placed.cells, Some(vec![99, 132]));
        assert_eq!(placed.perimeter, Some(vec![100, 164]));
        // Toggle a non-leading member; its entire group toggles as one.
        let undo = send(
            "undo",
            Action::Revert {
                revision: placed.revision,
            },
        )
        .await
        .unwrap();
        assert_eq!(undo, 9);
        let inspect = |db: DatabaseConnection, id: String| async move {
            let tx = db.begin().await.unwrap();
            let tiles = latest_cells(&tx, &id, 0, "tile", vec![67, 99, 132, 130, 135], 32)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            tiles
                .into_iter()
                .filter_map(|(i, (_, v, _))| v.is_some().then_some(i))
                .collect::<HashSet<_>>()
        };
        assert_eq!(
            inspect(db.clone(), id.clone()).await,
            HashSet::from([67, 99, 130, 135])
        );
        send("redo", Action::Redo { revision: group })
            .await
            .unwrap();
        assert_eq!(
            inspect(db.clone(), id.clone()).await,
            HashSet::from([99, 132, 130, 135])
        );
        db.execute_raw(sql("DELETE FROM claim_plan WHERE id=$1", [id.into()]))
            .await
            .unwrap();
    }
}
