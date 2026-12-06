use super::*;
use sea_orm::DatabaseTransaction;

/// Logical position of the board's upper left corner. Vertical expansion is even to preserve hex parity.
#[derive(Clone, Copy, FromQueryResult, Serialize, Deserialize)]
pub(super) struct Grid {
    pub grid_x: i32,
    pub grid_z: i32,
    pub cols: i32,
    pub rows: i32,
    pub grid_version: i32,
}

impl Grid {
    pub fn rebase(self, from: Self, action: &mut Action) -> Result<(), Error> {
        if from.cols < 1 || from.rows < 1 || from.cols > self.cols || from.rows > self.rows {
            return Err(CONFLICT);
        }
        let dx = from.grid_x.checked_sub(self.grid_x).ok_or(CONFLICT)?;
        let dz = from.grid_z.checked_sub(self.grid_z).ok_or(CONFLICT)?;
        if !(0..=self.cols - from.cols).contains(&dx)
            || !(0..=self.rows - from.rows).contains(&dz)
            || dz % 2 != 0
        {
            return Err(CONFLICT);
        }
        let translate = |x: &mut i32, z: &mut i32| {
            if !(0..from.cols).contains(x) || !(0..from.rows).contains(z) {
                return Err(CONFLICT);
            }
            *x += dx;
            *z += dz;
            Ok(())
        };
        match action {
            Action::Set { x, z, .. } => translate(x, z)?,
            Action::Brush {
                cells, building, ..
            } => {
                if let Some(b) = building {
                    translate(&mut b.x, &mut b.z)?;
                }
                for c in cells {
                    if !(0..from.cols * from.rows).contains(&c.index) {
                        return Err(CONFLICT);
                    }
                    c.index = (c.index / from.cols + dz) * self.cols + c.index % from.cols + dx;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn lock(tx: &DatabaseTransaction, id: &str) -> Result<Self, Error> {
        Self::find_by_statement(sql(
            "SELECT * FROM claim_plan WHERE id=$1 FOR UPDATE",
            [id.into()],
        ))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(NOT_FOUND)
    }

    pub async fn include(
        self,
        tx: &DatabaseTransaction,
        id: &str,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    ) -> Result<Self, Error> {
        let x = self.grid_x.min(left);
        let z = self.grid_z.min(top & !1);
        let cols = (self.grid_x + self.cols).max(right) - x;
        let rows = (self.grid_z + self.rows).max(bottom) - z;
        if cols == self.cols && rows == self.rows {
            return Ok(self);
        }
        if cols > 1024 || rows > 1024 || cols * rows > 262144 {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "The planner grid has reached its size limit.",
            ));
        }
        let dx = self.grid_x - x;
        let dz = self.grid_z - z;
        // Rewrite every revision (even undone strokes) in the same transaction as the dimensions.
        // WITH ORDINALITY keeps the representative hex of a building unchanged.
        tx.execute_raw(sql("UPDATE claim_plan_change SET x=x+$2,z=z+$3,
           cells=CASE WHEN cells IS NULL THEN NULL ELSE ARRAY(SELECT (i/$4+$3)*$5+i%$4+$2 FROM unnest(cells) WITH ORDINALITY AS u(i,n) ORDER BY n) END,
           perimeter=CASE WHEN perimeter IS NULL THEN NULL ELSE ARRAY(SELECT (i/$4+$3)*$5+i%$4+$2 FROM unnest(perimeter) WITH ORDINALITY AS u(i,n) ORDER BY n) END
           WHERE plan=$1 AND kind NOT IN ('layer','delete_layer')",[id.into(),dx.into(),dz.into(),self.cols.into(),cols.into()])).await.map_err(database_error)?;
        tx.execute_raw(sql("UPDATE claim_plan SET grid_x=$2,grid_z=$3,cols=$4,rows=$5,grid_version=grid_version+1 WHERE id=$1",
            [id.into(),x.into(),z.into(),cols.into(),rows.into()])).await.map_err(database_error)?;
        Ok(Self {
            grid_x: x,
            grid_z: z,
            cols,
            rows,
            grid_version: self.grid_version + 1,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Near {
    x: i32,
    z: i32,
    grid_version: i32,
}

pub(super) async fn grow(
    State(db): State<DatabaseConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(near): Json<Near>,
) -> Result<Json<Grid>, Error> {
    let tx = db.begin().await.map_err(database_error)?;
    let id = sharing::writer(&tx, &id, &headers).await?.plan;
    let grid = Grid::lock(&tx, &id).await?;
    if grid.grid_version != near.grid_version {
        return Ok(Json(grid));
    }
    if !(0..grid.cols).contains(&near.x) || !(0..grid.rows).contains(&near.z) {
        return Err(CONFLICT);
    }
    let left = grid.grid_x - if near.x < 3 { 12 } else { 0 };
    let top = grid.grid_z - if near.z < 3 { 12 } else { 0 };
    let right = grid.grid_x + grid.cols + if near.x >= grid.cols - 3 { 12 } else { 0 };
    let bottom = grid.grid_z + grid.rows + if near.z >= grid.rows - 3 { 12 } else { 0 };
    let result = grid.include(&tx, &id, left, top, right, bottom).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(result))
}
