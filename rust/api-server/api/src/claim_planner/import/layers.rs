use super::*;

#[derive(Deserialize)]
pub(crate) struct Attach {
    claim: String,
    live: bool,
    request_id: String,
    author: String,
}

async fn alignment(
    tx: &DatabaseTransaction,
    id: &str,
    claim: i64,
    snap: &Snapshot,
    grid: &Grid,
    name: &str,
) -> Result<Cell, Error> {
    if let Some(row) = tx
        .query_one_raw(sql(
            "SELECT world_x,world_z FROM claim_plan_alignment WHERE plan=$1 AND claim=$2",
            [id.into(), claim.into()],
        ))
        .await
        .map_err(database_error)?
    {
        return Ok((
            row.try_get("", "world_x").map_err(database_error)?,
            row.try_get("", "world_z").map_err(database_error)?,
        ));
    }
    // Before alignments were stored, imports recorded rotated building anchors on Ground.
    // Vote using the least common matching building type to recover the original translation.
    let old = Landmark::find_by_statement(sql(
        "SELECT building_id,direction,x,z FROM claim_plan_change
        WHERE plan=$1 AND layer=0 AND building_id IS NOT NULL AND author='Claim import' AND EXISTS(SELECT 1 FROM claim_plan p WHERE p.id=$1 AND p.name=$2)",
        [id.into(),name.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let mut origin = (snap.left, snap.top);
    if !old.is_empty() {
        let mut by_kind = HashMap::<_, Vec<Cell>>::new();
        for b in &snap.buildings {
            by_kind.entry((b.id, b.direction)).or_default().push((
                snap.left + b.anchor % snap.cols,
                snap.top + b.anchor / snap.cols,
            ));
        }
        let known: HashSet<_> = by_kind
            .iter()
            .flat_map(|(&kind, cells)| cells.iter().map(move |&cell| (kind, cell)))
            .collect();
        if let Some(seed) = old
            .iter()
            .filter(|b| by_kind.contains_key(&(b.building_id, b.direction)))
            .min_by_key(|b| by_kind[&(b.building_id, b.direction)].len())
        {
            let candidates = by_kind[&(seed.building_id, seed.direction)]
                .iter()
                .map(|&(x, z)| (x - seed.x - grid.grid_x, z - seed.z - grid.grid_z));
            if let Some((score, offset)) = candidates
                .filter(|c| c.1 % 2 == 0)
                .map(|offset| {
                    let count = old
                        .iter()
                        .filter(|b| {
                            known.contains(&(
                                (b.building_id, b.direction),
                                (b.x + grid.grid_x + offset.0, b.z + grid.grid_z + offset.1),
                            ))
                        })
                        .count();
                    (count, offset)
                })
                .max_by_key(|(count, offset)| {
                    (
                        *count,
                        std::cmp::Reverse(
                            (i64::from(offset.0) - i64::from(snap.left)).abs()
                                + (i64::from(offset.1) - i64::from(snap.top)).abs(),
                        ),
                    )
                })
            {
                if score >= old.len().min(3) {
                    origin = offset;
                }
            }
        }
    }
    tx.execute_raw(sql(
        "INSERT INTO claim_plan_alignment VALUES($1,$2,$3,$4)",
        [id.into(), claim.into(), origin.0.into(), origin.1.into()],
    ))
    .await
    .map_err(database_error)?;
    Ok(origin)
}

#[derive(FromQueryResult)]
struct Landmark {
    building_id: i32,
    direction: i32,
    x: i32,
    z: i32,
}

pub(crate) async fn attach(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Attach>,
) -> Result<Json<i32>, Error> {
    let claim = body
        .claim
        .parse::<i64>()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid claim ID."))?;
    let access = sharing::access(&state.conn, &id, &headers, true).await?;
    if let Some(revision) = prior_request(&state.conn, &access.plan, &body.request_id).await? {
        return Ok(Json(revision));
    }
    let (name, snap) = load(&state, claim).await?;
    attach_snapshot(&state.conn, id, headers, body, claim, name, snap)
        .await
        .map(Json)
}

async fn prior_request(
    db: &impl ConnectionTrait,
    id: &str,
    request: &str,
) -> Result<Option<i32>, Error> {
    db.query_one_raw(sql(
        "SELECT revision FROM claim_plan_change WHERE plan=$1 AND request_id=$2",
        [id.into(), request.into()],
    ))
    .await
    .map_err(database_error)?
    .map(|r| r.try_get("", "revision").map_err(database_error))
    .transpose()
}

async fn attach_snapshot(
    db: &DatabaseConnection,
    id: String,
    headers: HeaderMap,
    body: Attach,
    claim: i64,
    name: String,
    mut snap: Snapshot,
) -> Result<i32, Error> {
    let request = label(&body.request_id, 64)?;
    let author = label(&body.author, 40)?;
    let tx = db.begin().await.map_err(database_error)?;
    let id = sharing::writer(&tx, &id, &headers).await?.plan;
    let grid = Grid::lock(&tx, &id).await?;
    if let Some(revision) = prior_request(&tx, &id, &request).await? {
        return Ok(revision);
    }
    let origin = alignment(&tx, &id, claim, &snap, &grid, &name).await?;
    snap.left -= origin.0;
    snap.top -= origin.1;
    let grid = grid
        .include(
            &tx,
            &id,
            snap.left,
            snap.top,
            snap.left + snap.cols,
            snap.top + snap.rows,
        )
        .await?;
    let row=tx.query_one_raw(sql("INSERT INTO claim_plan_change(plan,revision,layer,request_id,author,x,z,kind,value)
        SELECT $1,n,n,$2,$3,0,0,'layer',$4 FROM (SELECT coalesce(max(revision),0)+1 n FROM claim_plan_change WHERE plan=$1) s RETURNING revision",
        [id.clone().into(),request.into(),author.into(),name.into()])).await.map_err(database_error)?.unwrap();
    let layer: i32 = row.try_get("", "revision").map_err(database_error)?;
    if body.live {
        tx.execute_raw(sql(
            "INSERT INTO claim_plan_live(plan,layer,claim,snapshot) VALUES($1,$2,$3,$4)",
            [
                id.clone().into(),
                layer.into(),
                claim.into(),
                serde_json::json!(snap).into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    } else {
        let mut writer = ImportWriter {
            tx: &tx,
            plan: &id,
            revision: layer,
            cols: grid.cols,
        };
        write_snapshot(
            &mut writer,
            &snap,
            layer,
            snap.left - grid.grid_x,
            snap.top - grid.grid_z,
        )
        .await?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(layer)
}

#[derive(Deserialize)]
pub(crate) struct Since {
    version: Option<i64>,
}

#[derive(FromQueryResult, Serialize)]
pub(crate) struct LiveResult {
    version: i64,
    snapshot: Option<serde_json::Value>,
    error: Option<String>,
}

/// Refresh only while someone is viewing this reference. A short DB lease coalesces
/// requests from viewers, including across API processes. Failed reads keep the last good layout.
pub(crate) async fn refresh(
    State(state): State<AppState>,
    Path((id, layer)): Path<(String, i32)>,
    Query(since): Query<Since>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Error> {
    let db = &state.conn;
    let id = sharing::access(db, &id, &headers, false).await?.plan;
    if let Some(row) = db
        .query_one_raw(sql(
            "UPDATE claim_plan_live SET lease=lease+1,checked_at=now()+interval '30 seconds'
        WHERE plan=$1 AND layer=$2 AND checked_at<now()-interval '4 seconds'
        AND EXISTS(SELECT 1 FROM claim_plan_available_layer c WHERE c.plan=$1 AND c.layer=$2)
        RETURNING claim,lease",
            [id.clone().into(), layer.into()],
        ))
        .await
        .map_err(database_error)?
    {
        let lease: i64 = row.try_get("", "lease").map_err(database_error)?;
        let claim = row.try_get("", "claim").map_err(database_error)?;
        if let Err((_, message)) = update(&state, &id, layer, lease, claim).await {
            db.execute_raw(sql(
                "UPDATE claim_plan_live SET error=$4,checked_at=now() WHERE plan=$1 AND layer=$2 AND lease=$3",
                [
                    id.clone().into(),
                    layer.into(),
                    lease.into(),
                    message.into(),
                ],
            ))
            .await
            .map_err(database_error)?;
        }
    }
    let result=LiveResult::find_by_statement(sql("SELECT version,error,CASE WHEN version IS DISTINCT FROM $3 THEN snapshot END AS snapshot
        FROM claim_plan_live WHERE plan=$1 AND layer=$2 AND EXISTS(SELECT 1 FROM claim_plan_available_layer c WHERE c.plan=$1 AND c.layer=$2)",
        [id.into(),layer.into(),since.version.into()])).one(db).await.map_err(database_error)?.ok_or(NOT_FOUND)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)))
}

async fn update(
    state: &AppState,
    id: &str,
    layer: i32,
    lease: i64,
    claim: i64,
) -> Result<(), Error> {
    let (_, snap) = load(state, claim).await?;
    replace_snapshot(&state.conn, id, layer, lease, snap).await
}

async fn replace_snapshot(
    db: &DatabaseConnection,
    id: &str,
    layer: i32,
    lease: i64,
    mut snap: Snapshot,
) -> Result<(), Error> {
    let tx = db.begin().await.map_err(database_error)?;
    let grid = Grid::lock(&tx, id).await?;
    let Some(row)=tx.query_one_raw(sql("SELECT world_x,world_z FROM claim_plan_alignment a JOIN claim_plan_live l USING(plan,claim)
        WHERE plan=$1 AND l.layer=$2 AND l.lease=$3 AND EXISTS(SELECT 1 FROM claim_plan_available_layer c WHERE c.plan=$1 AND c.layer=$2) FOR UPDATE OF l",[id.into(),layer.into(),lease.into()])).await.map_err(database_error)? else {return Ok(())};
    snap.left -= row.try_get::<i32>("", "world_x").map_err(database_error)?;
    snap.top -= row.try_get::<i32>("", "world_z").map_err(database_error)?;
    grid.include(
        &tx,
        id,
        snap.left,
        snap.top,
        snap.left + snap.cols,
        snap.top + snap.rows,
    )
    .await?;
    tx.execute_raw(sql("UPDATE claim_plan_live SET snapshot=$4,version=version+(snapshot<>$4)::int,error=NULL WHERE plan=$1 AND layer=$2 AND lease=$3 AND (snapshot<>$4 OR error IS NOT NULL)",
        [id.into(),layer.into(),lease.into(),serde_json::json!(snap).into()])).await.map_err(database_error)?;
    tx.execute_raw(sql(
        "UPDATE claim_plan_live SET checked_at=now() WHERE plan=$1 AND layer=$2 AND lease=$3",
        [id.into(), layer.into(), lease.into()],
    ))
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with planner migrations"]
    async fn growing_plans_keep_editable_and_live_layers_aligned() {
        let db =
            sea_orm::Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
        let source = |expanded| {
            let mut tiles = HashSet::from([(101, 51), (102, 51)]);
            if expanded {
                tiles.insert((80, 75));
            }
            Snapshot::new(
                tiles,
                HashMap::from([((101, 51), 12)]),
                vec![Building {
                    id: 17,
                    name: "Workshop".into(),
                    direction: 2,
                    anchor: (101, -51),
                    cells: vec![(101, -51), (102, -50)],
                    perimeter: vec![(102, -51)],
                }],
            )
            .unwrap()
        };
        let CreatedPlan { id, edit_code } = persist(&db, "Example".into(), 99, source(false))
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(sharing::EDIT_CODE_HEADER, edit_code.parse().unwrap());
        let body = |live, req: &str| Attach {
            claim: "99".into(),
            live,
            request_id: req.into(),
            author: "Editor".into(),
        };
        let add = |live, req| {
            attach_snapshot(
                &db,
                id.clone(),
                headers.clone(),
                body(live, req),
                99,
                "Example".into(),
                source(false),
            )
        };
        let copy = add(false, "copy").await.unwrap();
        assert_eq!(add(false, "copy").await.unwrap(), copy);
        let reference = add(true, "reference").await.unwrap();
        let initial = Grid {
            cols: 32,
            rows: 32,
            grid_x: 0,
            grid_z: 0,
            grid_version: 0,
        };
        let edit = |action| {
            append(
                &db,
                &id,
                headers.clone(),
                Edit {
                    request_id: nanoid::nanoid!(),
                    author: "Editor".into(),
                    editor: None,
                    grid: Some(initial),
                    grid_version: 0,
                    action,
                },
            )
        };
        let stroke = |layer| Action::Brush {
            building: None,
            layer,
            field: Field::Tile,
            value: Some("48".into()),
            cells: vec![
                BrushCell {
                    index: 0,
                    expected: 0,
                },
                BrushCell {
                    index: 1,
                    expected: 0,
                },
            ],
        };
        assert!(edit(stroke(reference)).await.is_err());
        let mark = edit(stroke(copy)).await.unwrap();
        edit(Action::Revert { revision: mark }).await.unwrap();
        replace_snapshot(&db, &id, reference, 0, source(true))
            .await
            .unwrap();
        replace_snapshot(&db, &id, reference, 0, source(true))
            .await
            .unwrap();
        // A stroke sent from the original client view lands on the same logical hex.
        edit(stroke(0)).await.unwrap();
        edit(Action::Redo { revision: mark }).await.unwrap();
        let row=db.query_one_raw(sql("SELECT p.*,l.version,l.snapshot FROM claim_plan p JOIN claim_plan_live l ON p.id=l.plan WHERE p.id=$1",[id.clone().into()])).await.unwrap().unwrap();
        let g = Grid::from_query_result(&row, "").unwrap();
        assert!(g.grid_x < 0 && g.grid_z < 0 && g.grid_z % 2 == 0);
        assert_eq!(row.try_get::<i64>("", "version").unwrap(), 2);
        let snap = row.try_get::<serde_json::Value>("", "snapshot").unwrap();
        let (left, top) = (
            snap["left"].as_i64().unwrap() as i32,
            snap["top"].as_i64().unwrap() as i32,
        );
        let anchor = snap["buildings"][0]["anchor"].as_i64().unwrap() as i32;
        let stride = snap["cols"].as_i64().unwrap() as i32;
        let revisions = Change::find_by_statement(sql(
            "SELECT * FROM claim_plan_active_change WHERE plan=$1",
            [id.clone().into()],
        ))
        .all(&db)
        .await
        .unwrap();
        for b in revisions.iter().filter(|c| c.kind == "building") {
            assert_eq!(
                (b.x + g.grid_x, b.z + g.grid_z),
                (anchor % stride + left, anchor / stride + top)
            );
            assert_eq!(b.cells.as_ref().unwrap()[0], b.z * g.cols + b.x);
            assert_eq!(b.perimeter.as_ref().unwrap()[0], b.z * g.cols + b.x + 1);
        }
        let start = -g.grid_z * g.cols - g.grid_x;
        assert_eq!(
            revisions
                .iter()
                .filter(|c| c.value.as_deref() == Some("48")
                    && c.cells.as_deref() == Some(&[start, start + 1]))
                .count(),
            2
        );
        // An unavailable claim leaves the last known reference accessible and marked stale.
        db.execute_raw(sql(
            "UPDATE claim_plan_live SET checked_at=now()-interval '1 minute' WHERE plan=$1",
            [id.clone().into()],
        ))
        .await
        .unwrap();
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        let response = refresh(
            State(state),
            Path((id.clone(), reference)),
            Query(Since { version: None }),
            headers.clone(),
        )
        .await
        .unwrap()
        .into_response();
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(body["snapshot"], snap);
        assert!(body["error"].is_string());
        assert_eq!(body["version"], 2);
        let delete = |layer| Action::DeleteLayer { layer };
        assert!(edit(delete(0)).await.is_err());
        let removal = edit(delete(copy)).await.unwrap();
        assert_eq!(edit(delete(copy)).await, Err(CONFLICT));
        assert_eq!(edit(Action::Revert { revision: mark }).await, Err(CONFLICT));
        assert_eq!(edit(stroke(copy)).await, Err(CONFLICT));
        edit(Action::Revert { revision: removal }).await.unwrap();
        edit(Action::Revert { revision: mark }).await.unwrap();
        edit(Action::Redo { revision: removal }).await.unwrap();
        let detach = edit(delete(reference)).await.unwrap();
        let (sender, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), sender, Default::default());
        let read_live = || {
            refresh(
                State(state.clone()),
                Path((id.clone(), reference)),
                Query(Since { version: Some(2) }),
                headers.clone(),
            )
        };
        assert_eq!(read_live().await.err(), Some(NOT_FOUND));
        edit(Action::Revert { revision: detach }).await.unwrap();
        assert!(read_live().await.is_ok());
        db.execute_raw(sql("DELETE FROM claim_plan WHERE id=$1", [id.into()]))
            .await
            .unwrap();
    }
}
