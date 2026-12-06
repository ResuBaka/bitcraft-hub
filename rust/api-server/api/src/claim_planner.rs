mod footprint;
mod grid;
pub(crate) mod import;
mod moves;
mod sharing;
mod terrain;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement,
    TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};

pub(super) fn routes(
    state: crate::AppState,
    atlas_directory: std::path::PathBuf,
) -> Router<DatabaseConnection> {
    Router::new()
        .route("/api/bitcraft/claim-plans", post(create))
        .route(
            "/api/bitcraft/claim-plans/building-catalog",
            get(footprint::catalog),
        )
        .route(
            "/api/bitcraft/claim-plans/building-catalog/{id}",
            get(footprint::shapes),
        )
        .route(
            "/api/bitcraft/claim-plans/{id}/sharing",
            get(sharing::list).post(sharing::manage),
        )
        .route(
            "/api/bitcraft/claim-plans/{id}/sharing/setup",
            post(sharing::setup),
        )
        .route(
            "/api/bitcraft/claim-plans/{id}/unlock",
            post(sharing::unlock),
        )
        .route(
            "/api/bitcraft/claim-plans/{id}/terrain",
            get(terrain::read)
                .with_state(state)
                .layer(axum::Extension(atlas_directory)),
        )
        .route("/api/bitcraft/claim-plans/{id}/grow", post(grid::grow))
        .route("/api/bitcraft/claim-plans/{id}", get(read).post(edit))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
}

type Error = (StatusCode, &'static str);
const NOT_FOUND: Error = (StatusCode::NOT_FOUND, "Plan not found.");
const CONFLICT: Error = (
    StatusCode::CONFLICT,
    "This part of the plan has changed. Check the latest edits and try again.",
);
const PAGE_SIZE: i32 = 500;

fn database_error(error: DbErr) -> Error {
    tracing::error!(%error, "Claim planner database error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not access the plan.",
    )
}

fn sql<const N: usize>(query: &'static str, args: [Value; N]) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, query, args)
}

fn label(input: &str, max: usize) -> Result<String, Error> {
    let name = input.trim();
    if name.is_empty() || name.chars().count() > max || name.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "Invalid name or value."));
    }
    Ok(name.to_owned())
}

#[derive(Deserialize)]
struct NewPlan {
    name: String,
}

#[derive(Serialize)]
pub(crate) struct CreatedPlan {
    id: String,
    edit_code: String,
}

impl CreatedPlan {
    async fn insert(
        db: &impl ConnectionTrait,
        name: String,
        cols: i32,
        rows: i32,
    ) -> Result<Self, Error> {
        let id = nanoid::nanoid!();
        // 96 random bits, grouped for transcription. This credential never appears in a URL.
        let edit_code = (0..6)
            .map(|_| format!("{:04X}", rand::random::<u16>()))
            .collect::<Vec<_>>()
            .join("-");
        db.execute_raw(sql(
            "INSERT INTO claim_plan(id,name,cols,rows,owner_key,edit_code_hash) VALUES($1,$2,$3,$4,$1,$5)",
            [id.clone().into(),name.into(),cols.into(),rows.into(),sharing::code_digest(&edit_code).into()]
        )).await.map_err(database_error)?;
        Ok(Self { id, edit_code })
    }
}

async fn create(
    State(db): State<DatabaseConnection>,
    Json(body): Json<NewPlan>,
) -> Result<Json<CreatedPlan>, Error> {
    CreatedPlan::insert(&db, label(&body.name, 80)?, 32, 32)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct Cursor {
    #[serde(default)]
    after: i32,
}

#[derive(Serialize, FromQueryResult)]
struct Change {
    move_group: Option<i32>,
    perimeter: Option<Vec<i32>>,
    building_id: Option<i32>,
    direction: Option<i32>,
    request_id: String,
    cells: Option<Vec<i32>>,
    editor: Option<String>,
    redo: bool,
    revision: i32,
    author: String,
    created_at: DateTime<Utc>,
    layer: i32,
    x: i32,
    z: i32,
    kind: String,
    value: Option<String>,
    reverts: Option<i32>,
}

#[derive(FromQueryResult, Serialize)]
struct LiveLayer {
    layer: i32,
    claim: String,
}

#[derive(Serialize)]
struct Page {
    needs_edit_code: bool,
    role: String,
    live: Vec<LiveLayer>,
    parts: serde_json::Value,
    #[serde(flatten)]
    grid: grid::Grid,
    name: String,
    changes: Vec<Change>,
    more: bool,
}

async fn read(
    State(db): State<DatabaseConnection>,
    Path(id): Path<String>,
    Query(cursor): Query<Cursor>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Error> {
    let tx = db
        .begin_with_config(
            Some(sea_orm::IsolationLevel::RepeatableRead),
            Some(sea_orm::AccessMode::ReadOnly),
        )
        .await
        .map_err(database_error)?;
    let access = sharing::access(&tx, &id, &headers, false).await?;
    let id = access.plan;
    let plan = tx
        .query_one_raw(sql(
            "SELECT p.*, COALESCE((SELECT jsonb_object_agg(layer,parent) FROM claim_plan_part WHERE plan=p.id),'{}'::jsonb) AS parts FROM claim_plan p WHERE p.id=$1",
            [id.clone().into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(NOT_FOUND)?;
    let grid = grid::Grid::from_query_result(&plan, "").map_err(database_error)?;
    let name = plan.try_get("", "name").map_err(database_error)?;
    let changes = Change::find_by_statement(sql(
        "WITH page AS (SELECT revision,move_group FROM claim_plan_change WHERE plan=$1 AND revision>$2 ORDER BY revision LIMIT $3),
         tail AS (SELECT * FROM page ORDER BY revision DESC LIMIT 1)
         SELECT c.* FROM claim_plan_change c,tail WHERE c.plan=$1 AND c.revision>$2
         AND (c.revision<=tail.revision OR c.move_group=tail.move_group) ORDER BY c.revision",
        [id.clone().into(), cursor.after.into(), PAGE_SIZE.into()],
    )).all(&tx).await.map_err(database_error)?;
    let live=LiveLayer::find_by_statement(sql("SELECT l.layer,l.claim::text AS claim FROM claim_plan_live l JOIN claim_plan_available_layer c ON c.plan=l.plan AND c.layer=l.layer WHERE l.plan=$1 ORDER BY l.layer",[id.into()])).all(&tx).await.map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Page {
            role: access.role,
            needs_edit_code: access.needs_edit_code,
            grid,
            parts: plan.try_get("", "parts").map_err(database_error)?,
            live,
            name,
            more: changes.len() >= PAGE_SIZE as usize,
            changes,
        }),
    ))
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Field {
    Tile,
    Claim,
    Building,
}

impl Field {
    fn name(&self) -> &'static str {
        match self {
            Self::Tile => "tile",
            Self::Claim => "claim",
            Self::Building => "building",
        }
    }
}

#[derive(Deserialize)]
struct Placement {
    id: i32,
    direction: i32,
    x: i32,
    z: i32,
}

#[derive(Deserialize)]
struct BrushCell {
    index: i32,
    expected: i32,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Action {
    Move(moves::SelectionMove),
    Rotate {
        revisions: Vec<i32>,
    },
    #[serde(rename = "delete_layer")]
    DeleteLayer {
        layer: i32,
    },
    Layer {
        name: String,
    },
    Set {
        layer: i32,
        x: i32,
        z: i32,
        field: Field,
        value: Option<String>,
        expected: i32,
    },
    Brush {
        building: Option<Placement>,
        layer: i32,
        field: Field,
        value: Option<String>,
        cells: Vec<BrushCell>,
    },
    Redo {
        revision: i32,
    },
    Revert {
        revision: i32,
    },
}

#[derive(Deserialize)]
struct Edit {
    grid: Option<grid::Grid>,
    #[serde(default)]
    grid_version: i32,
    editor: Option<String>,
    request_id: String,
    author: String,
    action: Action,
}

#[derive(Debug, PartialEq)]
struct EditError(StatusCode, std::borrow::Cow<'static, str>);

impl From<Error> for EditError {
    fn from((status, message): Error) -> Self {
        Self(status, message.into())
    }
}

impl IntoResponse for EditError {
    fn into_response(self) -> axum::response::Response {
        (self.0, self.1).into_response()
    }
}

async fn edit(
    State(db): State<DatabaseConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Edit>,
) -> Result<Json<i32>, EditError> {
    append(&db, &id, headers, body).await.map(Json)
}

async fn append(
    db: &DatabaseConnection,
    link: &str,
    headers: HeaderMap,
    mut body: Edit,
) -> Result<i32, EditError> {
    let author = label(&body.author, 40)?;
    let request_id = label(&body.request_id, 64)?;
    let tx = db.begin().await.map_err(database_error)?;
    let access = sharing::writer(&tx, link, &headers).await?;
    let id = access.plan.as_str();
    // Serialize only writers to this plan. A cursor can never skip a still-uncommitted edit.
    let grid = grid::Grid::lock(&tx, id).await?;
    let (cols, rows) = (grid.cols, grid.rows);
    if let Some(row) = tx
        .query_one_raw(sql(
            "SELECT revision FROM claim_plan_change WHERE plan = $1 AND request_id = $2",
            [id.into(), request_id.clone().into()],
        ))
        .await
        .map_err(database_error)?
    {
        return Ok(row.try_get("", "revision").map_err(database_error)?);
    }
    if matches!(body.action, Action::Set { .. } | Action::Brush { .. })
        && body.grid_version != grid.grid_version
    {
        let from = body.grid.ok_or((
            StatusCode::CONFLICT,
            "The board grew. Reopen the plan before editing.",
        ))?;
        grid.rebase(from, &mut body.action)?;
    }
    let revision: i32 = tx
        .query_one_raw(sql(
            "SELECT COALESCE(MAX(revision), 0) + 1 AS next FROM claim_plan_change WHERE plan = $1",
            [id.into()],
        ))
        .await
        .map_err(database_error)?
        .unwrap()
        .try_get("", "next")
        .map_err(database_error)?;

    let editor = body.editor.as_deref().map(|s| label(s, 64)).transpose()?;
    let mut batch = moves::Batch::new(&tx, id, revision, &author, editor.as_deref(), &request_id);
    if matches!(body.action, Action::Move(_) | Action::Rotate { .. }) {
        if body.grid_version != grid.grid_version {
            return Err(CONFLICT.into());
        }
        match body.action {
            Action::Move(selection) => batch.apply(grid, selection).await?,
            Action::Rotate { revisions } => batch.rotate(grid, revisions).await?,
            _ => unreachable!(),
        }
        tx.commit().await.map_err(database_error)?;
        return Ok(revision);
    }
    let mut indices = None;
    let mut perimeter = None;
    let mut building_id = None;
    let mut direction = None;
    let redo = matches!(body.action, Action::Redo { .. });
    let (layer, x, z, kind, value, reverts) = match body.action {
        Action::Layer { name } => (
            revision,
            0,
            0,
            "layer".to_owned(),
            Some(label(&name, 40)?),
            None,
        ),
        Action::DeleteLayer { layer } => {
            if layer == 0 {
                return Err((StatusCode::BAD_REQUEST, "Ground cannot be deleted.").into());
            }
            require_layer(&tx, id, layer).await?;
            (layer, 0, 0, "delete_layer".to_owned(), None, None)
        }
        Action::Revert { revision: target } | Action::Redo { revision: target } => {
            if batch.toggle(target, redo, cols).await? {
                tx.commit().await.map_err(database_error)?;
                return Ok(revision);
            }
            let change = toggle_target(&tx, id, target, redo, cols).await?;
            (
                change.layer,
                change.x,
                change.z,
                change.kind,
                None,
                Some(target),
            )
        }
        action => {
            let (layer, field, value, cells, brush, building) = match action {
                Action::Set {
                    layer,
                    x,
                    z,
                    field,
                    value,
                    expected,
                } => {
                    if !(0..cols).contains(&x) || !(0..rows).contains(&z) {
                        return Err((StatusCode::BAD_REQUEST, "Tile outside the grid.").into());
                    }
                    (
                        layer,
                        field,
                        value,
                        vec![BrushCell {
                            index: z * cols + x,
                            expected,
                        }],
                        false,
                        None,
                    )
                }
                Action::Brush {
                    layer,
                    field,
                    value,
                    cells,
                    building,
                } => (layer, field, value, cells, true, building),
                _ => unreachable!(),
            };
            require_layer(&tx, id, layer).await?;
            if layer != 0
                && tx
                    .query_one_raw(sql(
                        "SELECT 1 FROM claim_plan_live WHERE plan=$1 AND layer=$2",
                        [id.into(), layer.into()],
                    ))
                    .await
                    .map_err(database_error)?
                    .is_some()
            {
                return Err((StatusCode::BAD_REQUEST, "Live claim layers are read-only.").into());
            }
            let value = value.as_deref().map(|s| label(s, 100)).transpose()?;
            if let Some(v) = &value {
                let valid = match field {
                    Field::Claim => v == "claimed",
                    Field::Tile => v.parse::<i32>().is_ok() || v.parse::<u32>().is_ok(),
                    Field::Building => true,
                };
                if !valid {
                    return Err((StatusCode::BAD_REQUEST, "Invalid tile value.").into());
                }
            }
            let mut anchor = None;
            if let Some(b) = building {
                if !matches!(field, Field::Building)
                    || !(0..12).contains(&b.direction)
                    || b.direction % 2 != 0
                    || !(0..cols).contains(&b.x)
                    || !(0..rows).contains(&b.z)
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Invalid building position or rotation.",
                    )
                        .into());
                }
                let desc = footprint::description(&tx, b.id).await?;
                if value.as_deref() != Some(desc.name.as_str()) {
                    return Err(CONFLICT.into());
                }
                let submitted: std::collections::HashSet<_> =
                    cells.iter().map(|c| c.index).collect();
                let shape = footprint::offsets(&desc.footprint, b.direction);
                let locate = |d| {
                    let (x, z) = footprint::at((b.x, b.z), d);
                    if (0..cols).contains(&x) && (0..rows).contains(&z) {
                        Ok(z * cols + x)
                    } else {
                        Err((
                            StatusCode::BAD_REQUEST,
                            "The entire building footprint must fit on the board.",
                        ))
                    }
                };
                let expected = shape
                    .cells
                    .into_iter()
                    .map(locate)
                    .collect::<Result<std::collections::HashSet<_>, _>>()?;
                if expected != submitted {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Footprint does not match the building description.",
                    )
                        .into());
                }
                perimeter = Some(
                    shape
                        .perimeter
                        .into_iter()
                        .map(locate)
                        .collect::<Result<Vec<_>, _>>()?,
                );
                anchor = Some(b.z * cols + b.x);
                building_id = Some(b.id);
                direction = Some(b.direction);
            } else if matches!(field, Field::Building) && value.is_some() && cells.len() != 1 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Select a building description for a multi-hex placement.",
                )
                    .into());
            }
            let painted =
                validate_stroke(&tx, id, layer, field.name(), &value, &cells, cols, rows).await?;
            if matches!(field, Field::Building) {
                if value.is_some() {
                    require_building_space(
                        &tx,
                        id,
                        layer,
                        &painted,
                        perimeter.as_deref().unwrap_or_default(),
                        cols,
                        &[],
                    )
                    .await?;
                } else {
                    let original = Change::find_by_statement(sql(
                        "SELECT * FROM claim_plan_change WHERE plan=$1 AND revision=$2",
                        [id.into(), cells[0].expected.into()],
                    ))
                    .one(&tx)
                    .await
                    .map_err(database_error)?
                    .ok_or(CONFLICT)?;
                    perimeter = original.perimeter;
                }
            }
            let first = anchor.unwrap_or(painted[0]);
            if brush {
                indices = Some(painted);
            }
            (
                layer,
                first % cols,
                first / cols,
                field.name().to_owned(),
                value,
                None,
            )
        }
    };
    tx.execute_raw(sql(
        "INSERT INTO claim_plan_change (plan, revision, request_id, author, layer, x, z, kind, value, reverts, cells, editor, redo, building_id, direction, perimeter)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
        [id.into(), revision.into(), request_id.into(), author.into(), layer.into(), x.into(), z.into(), kind.into(),
         value.into(), reverts.into(), indices.into(), editor.into(), redo.into(), building_id.into(),direction.into(),perimeter.into()],
    )).await.map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(revision)
}

async fn toggle_target(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    revision: i32,
    redo: bool,
    cols: i32,
) -> Result<Change, EditError> {
    let change = Change::find_by_statement(sql(
        "SELECT * FROM claim_plan_change WHERE plan = $1 AND revision = $2 AND reverts IS NULL",
        [id.into(), revision.into()],
    ))
    .one(tx)
    .await
    .map_err(database_error)?
    .ok_or(CONFLICT)?;
    let active = tx
        .query_one_raw(sql(
            "SELECT 1 FROM claim_plan_active_change WHERE plan = $1 AND revision = $2",
            [id.into(), revision.into()],
        ))
        .await
        .map_err(database_error)?
        .is_some();
    if active == redo {
        return Err(CONFLICT.into());
    }
    if change.kind == "building" {
        let footprint = change
            .cells
            .clone()
            .unwrap_or_else(|| vec![change.z * cols + change.x]);
        if redo == change.value.is_some() {
            require_building_space(
                tx,
                id,
                change.layer,
                &footprint,
                change.perimeter.as_deref().unwrap_or_default(),
                cols,
                &[],
            )
            .await?;
        }
        let current = latest_cells(tx, id, change.layer, "building", footprint, cols).await?;
        if current.values().any(|(rev, value, _)| {
            *rev > revision || (redo && change.value.is_some() && value.is_some())
        }) {
            return Err((
                StatusCode::CONFLICT,
                "Undo overlapping building edits first.",
            )
                .into());
        }
    }
    if change.kind == "layer" && !redo {
        let occupied = tx.query_one_raw(sql(
            "SELECT 1 FROM claim_plan_active_change WHERE plan = $1 AND ((layer = $2 AND kind <> 'layer') OR revision IN
               (SELECT layer FROM claim_plan_part WHERE plan=$1 AND parent=$2)) LIMIT 1",
            [id.into(), change.layer.into()],
        )).await.map_err(database_error)?;
        if occupied.is_some() {
            return Err((
                StatusCode::CONFLICT,
                "Undo the edits on this layer before removing it.",
            )
                .into());
        }
    }
    // Restoring a layer or undoing its deletion makes it available again.
    // Every other toggle must target a layer currently available for edits.
    if (redo && change.kind == "layer") || (!redo && change.kind == "delete_layer") {
        if let Some(part) = tx
            .query_one_raw(sql(
                "SELECT parent FROM claim_plan_part WHERE plan=$1 AND layer=$2",
                [id.into(), change.layer.into()],
            ))
            .await
            .map_err(database_error)?
        {
            require_layer(tx, id, part.try_get("", "parent").map_err(database_error)?).await?;
        }
    } else {
        require_layer(tx, id, change.layer).await?;
    }
    Ok(change)
}

async fn require_layer(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    layer: i32,
) -> Result<(), Error> {
    if layer == 0 {
        return Ok(());
    }
    tx.query_one_raw(sql(
        "SELECT 1 FROM claim_plan_available_layer WHERE plan=$1 AND layer=$2",
        [id.into(), layer.into()],
    ))
    .await
    .map_err(database_error)?
    .ok_or(CONFLICT)?;
    Ok(())
}

async fn validate_stroke(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    layer: i32,
    field: &str,
    value: &Option<String>,
    cells: &[BrushCell],
    cols: i32,
    rows: i32,
) -> Result<Vec<i32>, Error> {
    if cells.is_empty() || cells.len() > (cols * rows) as usize {
        return Err((StatusCode::BAD_REQUEST, "Invalid brush size."));
    }
    let mut seen = std::collections::HashSet::with_capacity(cells.len());
    let mut indices = Vec::with_capacity(cells.len());
    for cell in cells {
        if !(0..cols * rows).contains(&cell.index) || !seen.insert(cell.index) {
            return Err((StatusCode::BAD_REQUEST, "Invalid or duplicate brush hex."));
        }
        indices.push(cell.index);
    }
    let mut latest = latest_cells(tx, id, layer, field, indices, cols).await?;
    let mut painted = Vec::new();
    for cell in cells {
        let (revision, current, size) = latest.remove(&cell.index).unwrap_or_default();
        if revision != cell.expected {
            return Err(CONFLICT);
        }
        if field == "building" && value.is_none() && current.is_none() {
            return Err(CONFLICT);
        }
        if field == "building" && current.is_some() {
            if value.is_some() {
                return Err((
                    StatusCode::CONFLICT,
                    "Another building occupies part of this footprint.",
                ));
            }
            if size as usize != cells.len() || cell.expected != cells[0].expected {
                return Err((StatusCode::CONFLICT, "Erase the whole building at once."));
            }
        }
        if current != *value {
            painted.push(cell.index);
        }
    }
    if painted.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Already set to that value."));
    }
    Ok(painted)
}

// A footprint cell belongs to its latest active edit. A perimeter is reserved
// while the placement still owns its representative cell. Perimeters can overlap.
async fn require_building_space(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    layer: i32,
    cells: &[i32],
    perimeter: &[i32],
    cols: i32,
    vacated: &[i32],
) -> Result<(), EditError> {
    #[derive(FromQueryResult)]
    struct Blocker {
        name: String,
        x: i32,
        z: i32,
        hex: i32,
        reserved: bool,
    }
    let blocker = Blocker::find_by_statement(sql(
        "SELECT b.value AS name,b.x,b.z,hit.hex,hit.reserved FROM claim_plan_active_change b
         CROSS JOIN LATERAL (
             SELECT i AS hex,i AS owner_hex,false AS reserved
             FROM unnest(COALESCE(b.cells,ARRAY[b.z*$5+b.x])) i WHERE i=ANY($3) OR i=ANY($4)
             UNION ALL
             SELECT i,COALESCE(b.cells[1],b.z*$5+b.x),true
             FROM unnest(b.perimeter) i WHERE i=ANY($3)
         ) hit
         WHERE b.plan=$1 AND b.layer=$2 AND b.kind='building' AND b.value IS NOT NULL
           AND b.revision <> ALL($6)
           AND (b.perimeter && $3 OR COALESCE(b.cells,ARRAY[b.z*$5+b.x]) && ($3 || $4))
           AND NOT EXISTS (SELECT 1 FROM claim_plan_active_change later
               WHERE later.plan=b.plan AND later.layer=b.layer AND later.kind=b.kind
               AND later.revision>b.revision AND hit.owner_hex=ANY(COALESCE(later.cells,ARRAY[later.z*$5+later.x])))
         LIMIT 1",
        [id.into(),layer.into(),cells.to_vec().into(),perimeter.to_vec().into(),cols.into(),vacated.to_vec().into()]
    )).one(tx).await.map_err(database_error)?;
    if let Some(b) = blocker {
        let reason = if b.reserved { "reserves" } else { "occupies" };
        return Err(EditError(
            StatusCode::CONFLICT,
            format!(
                "{} at ({}, {}) {} hex ({}, {}) on this layer.",
                b.name,
                b.x,
                b.z,
                reason,
                b.hex % cols,
                b.hex / cols
            )
            .into(),
        ));
    }
    Ok(())
}

async fn latest_cells(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    layer: i32,
    field: &str,
    indices: Vec<i32>,
    cols: i32,
) -> Result<std::collections::HashMap<i32, (i32, Option<String>, i32)>, Error> {
    // One query for the entire stroke, including single-cell edits from older plans.
    let rows = tx
        .query_all_raw(sql(
            "SELECT DISTINCT ON (i) i, revision, value, coalesce(cardinality(c.cells),1) AS size FROM claim_plan_active_change c
         CROSS JOIN LATERAL unnest(COALESCE(c.cells, ARRAY[c.z * $5 + c.x])) AS i
         WHERE plan = $1 AND layer = $2 AND kind = $3
           AND COALESCE(c.cells, ARRAY[c.z * $5 + c.x]) && $4 AND i = ANY($4)
         ORDER BY i, revision DESC",
            [id.into(), layer.into(), field.into(), indices.into(),cols.into()],
        ))
        .await
        .map_err(database_error)?;
    let mut latest = std::collections::HashMap::new();
    for row in rows {
        latest.insert(
            row.try_get::<i32>("", "i").map_err(database_error)?,
            (
                row.try_get::<i32>("", "revision").map_err(database_error)?,
                row.try_get::<Option<String>>("", "value")
                    .map_err(database_error)?,
                row.try_get("", "size").map_err(database_error)?,
            ),
        );
    }
    Ok(latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with the claim planner migration applied"]
    async fn concurrent_edits_retries_and_selective_revert() {
        let db = Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let id = nanoid::nanoid!();
        db.execute_raw(sql(
            "INSERT INTO claim_plan VALUES ($1, 'Test')",
            [id.clone().into()],
        ))
        .await
        .unwrap();
        let send = |request: &str, action| {
            append(
                &db,
                &id,
                HeaderMap::new(),
                Edit {
                    grid: None,
                    grid_version: 0,
                    editor: None,
                    request_id: request.to_owned(),
                    author: "Editor".into(),
                    action,
                },
            )
        };
        let add_layer = || Action::Layer {
            name: "Upper".into(),
        };
        let layer = send("layer", add_layer()).await.unwrap();
        assert_eq!(send("layer", add_layer()).await.unwrap(), layer);
        let set = |x, field, value: &str, expected| Action::Set {
            layer,
            x,
            z: 0,
            field,
            value: Some(value.to_owned()),
            expected,
        };
        let (first, competing) = tokio::join!(
            send("first", set(0, Field::Tile, "1", 0)),
            send("competing", set(0, Field::Tile, "2", 0))
        );
        let tile = match (first, competing) {
            (Ok(tile), Err(err)) | (Err(err), Ok(tile)) if err == CONFLICT.into() => tile,
            other => panic!("expected exactly one accepted edit: {other:?}"),
        };
        let (replacement, building) = tokio::join!(
            send("replacement", set(0, Field::Tile, "3", tile)),
            send("building", set(0, Field::Building, "Storehouse", 0))
        );
        let replacement = replacement.unwrap();
        let building = building.unwrap();
        let revert = |revision| Action::Revert { revision };
        assert!(send("occupied", revert(layer)).await.is_err());
        send("undo-first", revert(tile)).await.unwrap();
        assert_eq!(send("undo-again", revert(tile)).await, Err(CONFLICT.into()));
        let active = Change::find_by_statement(sql(
            "SELECT * FROM claim_plan_active_change WHERE plan = $1 ORDER BY revision",
            [id.clone().into()],
        ))
        .all(&db)
        .await
        .unwrap();
        assert_eq!(active.len(), 3);
        assert!(
            active
                .iter()
                .any(|c| c.revision == replacement && c.value.as_deref() == Some("3"))
        );
        assert!(active.iter().any(|c| c.revision == building));
        send("undo-replacement", revert(replacement)).await.unwrap();
        send("undo-building", revert(building)).await.unwrap();
        send("undo-layer", revert(layer)).await.unwrap();
        assert_eq!(
            send("missing-layer", set(0, Field::Claim, "claimed", 0)).await,
            Err(CONFLICT.into())
        );
        let redo = |revision| Action::Redo { revision };
        assert_eq!(send("orphan-redo", redo(tile)).await, Err(CONFLICT.into()));
        send("redo-layer", redo(layer)).await.unwrap();
        let brush = |second_expected| Action::Brush {
            building: None,
            layer,
            field: Field::Tile,
            value: Some("12".into()),
            cells: vec![
                BrushCell {
                    index: 0,
                    expected: 0,
                },
                BrushCell {
                    index: 1,
                    expected: second_expected,
                },
            ],
        };
        assert_eq!(send("stale-stroke", brush(123)).await, Err(CONFLICT.into()));
        let stroke = send("stroke", brush(0)).await.unwrap();
        let over = send("over", set(0, Field::Tile, "14", stroke))
            .await
            .unwrap();
        send("undo-stroke", revert(stroke)).await.unwrap();
        send("redo-stroke", redo(stroke)).await.unwrap();
        assert_eq!(
            send("duplicate-redo", redo(stroke)).await,
            Err(CONFLICT.into())
        );
        // Restoring the stroke keeps it under the later single-hex replacement.
        send("original-order", set(0, Field::Tile, "1", over))
            .await
            .unwrap();
        send("second-hex", set(1, Field::Tile, "1", stroke))
            .await
            .unwrap();
        send("undo-stroke-again", revert(stroke)).await.unwrap();

        db.execute_raw(sql("DELETE FROM claim_plan WHERE id = $1", [id.into()]))
            .await
            .unwrap();
    }
}
