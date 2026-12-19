//! One prepared statement per connection, independent of timer flush size.
//! PostgreSQL assigns IDs in queue order; NULL is distinct from an omitted
//! field (which may have a database default).
use entity::craft_activity::{ActiveModel, Entity};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, RuntimeErr, sqlx};

const INSERT: &str = "
INSERT INTO craft_activity (region, timestamp, event_type, actor_entity_id,
    progressive_action_entity_id, building_entity_id, claim_entity_id,
    recipe_id, craft_count, progress, is_crit)
SELECT region, ts, kind, actor, project, building, claim, recipe, count, progress, crit
FROM unnest($1::smallint[], $2::timestamptz[], $3::smallint[], $4::bigint[],
    $5::bigint[], $6::bigint[], $7::bigint[], $8::integer[], $9::integer[],
    $10::integer[], $11::boolean[])
WITH ORDINALITY AS e(region, ts, kind, actor, project, building, claim,
    recipe, count, progress, crit, ord)
ORDER BY ord";

fn bind(
    batch: &[ActiveModel],
) -> Option<sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>> {
    if batch.iter().any(|r| !r.id.is_not_set()) {
        return None;
    }
    // Both event constructors populate all non-ID fields. Typed SQLx arrays
    // preserve individual NULLs without a bitmap or sentinel values.
    macro_rules! column {
        ($field:ident) => {
            batch
                .iter()
                .map(|r| r.$field.try_as_ref().copied())
                .collect::<Option<Vec<_>>>()?
        };
    }
    Some(
        sqlx::query(INSERT)
            .bind(column!(region))
            .bind(column!(timestamp))
            .bind(column!(event_type))
            .bind(column!(actor_entity_id))
            .bind(column!(progressive_action_entity_id))
            .bind(column!(building_entity_id))
            .bind(column!(claim_entity_id))
            .bind(column!(recipe_id))
            .bind(column!(craft_count))
            .bind(column!(progress))
            .bind(column!(is_crit)),
    )
}

fn encode(batch: &[ActiveModel]) -> Option<crate::websocket::snapshot_write::copy::BinaryRows> {
    let mut buffer = crate::websocket::snapshot_write::copy::BinaryRows::new(batch.len() * 104);
    for row in batch {
        if !row.id.is_not_set() {
            return None;
        }
        let timestamp = row
            .timestamp
            .try_as_ref()?
            .timestamp_micros()
            .checked_sub(946_684_800_000_000)?;
        let building = row.building_entity_id.try_as_ref()?.map(i64::to_be_bytes);
        let claim = row.claim_entity_id.try_as_ref()?.map(i64::to_be_bytes);
        let recipe = row.recipe_id.try_as_ref()?.map(i32::to_be_bytes);
        let count = row.craft_count.try_as_ref()?.map(i32::to_be_bytes);
        let progress = row.progress.try_as_ref()?.map(i32::to_be_bytes);
        let crit = row.is_crit.try_as_ref()?.map(|value| [u8::from(value)]);
        buffer.nullable_row([
            Some(&row.region.try_as_ref()?.to_be_bytes()),
            Some(&timestamp.to_be_bytes()),
            Some(&row.event_type.try_as_ref()?.to_be_bytes()),
            Some(&row.actor_entity_id.try_as_ref()?.to_be_bytes()),
            Some(&row.progressive_action_entity_id.try_as_ref()?.to_be_bytes()),
            building.as_ref().map(|b| b.as_slice()),
            claim.as_ref().map(|b| b.as_slice()),
            recipe.as_ref().map(|b| b.as_slice()),
            count.as_ref().map(|b| b.as_slice()),
            progress.as_ref().map(|b| b.as_slice()),
            crit.as_ref().map(|b| b.as_slice()),
        ]);
    }
    Some(buffer)
}

pub(super) async fn write(db: &DatabaseConnection, batch: &[ActiveModel]) -> Result<(), DbErr> {
    if batch.is_empty() {
        return Ok(());
    }
    if batch.len() >= 512
        && !db.is_mock_connection()
        && let Some(buffer) = encode(batch)
    {
        buffer
            .append(
                db.get_postgres_connection_pool(),
                "COPY craft_activity (region, timestamp, event_type, actor_entity_id,
                progressive_action_entity_id, building_entity_id, claim_entity_id,
                recipe_id, craft_count, progress, is_crit) FROM STDIN (FORMAT BINARY)",
            )
            .await
            .map_err(|e| DbErr::Exec(RuntimeErr::SqlxError(e.into())))?;
    } else if !db.is_mock_connection()
        && let Some(query) = bind(batch)
    {
        let result = query
            .execute(db.get_postgres_connection_pool())
            .await
            .map_err(|e| DbErr::Exec(RuntimeErr::SqlxError(e.into())))?;
        if result.rows_affected() == 0 {
            return Err(DbErr::RecordNotInserted);
        }
    } else {
        Entity::insert_many(batch.to_vec())
            .exec_without_returning(db)
            .await?;
    }
    Ok(())
}
