//! Keep the small recipe-to-building index needed by the placement catalog.
//! Recipe IDs (rather than building IDs) are the keys: multiple recipes can produce one building.
use super::{
    SpacetimeUpdateMessages as Message, WorkerReceiveMetrics, initial_batches, worker_channel,
};
use crate::AppState;
use futures::TryStreamExt;
use game_module::module_bindings::ConstructionRecipeDesc;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait};

const UPSERT: &str = "INSERT INTO construction_recipe_building(recipe_id,building_id)
    SELECT * FROM unnest($1::int[], $2::int[])
    ON CONFLICT(recipe_id) DO UPDATE SET building_id=excluded.building_id";

// secondary_knowledge_desc: “The Art of Cheating”, used by developer-only recipes.
const CHEAT_KNOWLEDGE: i32 = 12345;
fn player_recipe(row: &ConstructionRecipeDesc) -> bool {
    !row.required_knowledges.contains(&CHEAT_KNOWLEDGE)
}

pub(super) fn start(
    state: &AppState,
) -> worker_channel::UnboundedSender<Message<ConstructionRecipeDesc>> {
    let (tx, mut rx) = worker_channel::shutdown_channel(&state.shutdown);
    let db = state.conn.clone();
    state.shutdown.spawn_worker(async move {
        let metrics = WorkerReceiveMetrics::new("construction_recipe_desc");
        while let Some(message) = rx.recv().await {
            metrics.record(1);
            if let Err(error) = apply(&db, message).await {
                tracing::error!(%error,"Could not sync construction recipe buildings");
            }
        }
    });
    tx
}

async fn apply(
    db: &DatabaseConnection,
    message: Message<ConstructionRecipeDesc>,
) -> Result<(), DbErr> {
    let id = match message {
        Message::Initial { data, batches, .. } => {
            let rows: Vec<_> = initial_batches::rows(data, batches).try_collect().await?;
            let (ids, buildings): (Vec<_>, Vec<_>) = rows
                .iter()
                .filter(|r| player_recipe(r))
                .map(|r| (r.id, r.building_description_id))
                .unzip();
            let tx = db.begin().await?;
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM construction_recipe_building WHERE NOT(recipe_id=ANY($1::int[]))",
                [ids.clone().into()],
            ))
            .await?;
            tx.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                UPSERT,
                [ids.into(), buildings.into()],
            ))
            .await?;
            return tx.commit().await;
        }
        Message::Insert { new, .. } | Message::Update { new, .. } => {
            if player_recipe(&new) {
                db.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    UPSERT,
                    [
                        vec![new.id].into(),
                        vec![new.building_description_id].into(),
                    ],
                ))
                .await?;
                return Ok(());
            }
            new.id
        }
        Message::Remove { delete, .. } => delete.id,
    };
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM construction_recipe_building WHERE recipe_id=$1",
        [id.into()],
    ))
    .await?;
    Ok(())
}
