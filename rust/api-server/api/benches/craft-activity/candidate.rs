//! Bench-only candidate; the live worker still uses `insert_many`.
use entity::craft_activity::{ActiveModel, Entity};
use futures::{TryFutureExt, future::Either};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, EntityTrait, Statement};

// Small shutdown/timer tails stay on the ORM path. The smallest measured
// live flush was 309; this is not an estimated crossover point.
const MIN_ARRAY_ROWS: usize = 309;

const INSERT: &str = r#"
INSERT INTO craft_activity (region, timestamp, event_type, actor_entity_id,
    progressive_action_entity_id, building_entity_id, claim_entity_id,
    recipe_id, craft_count, progress, is_crit)
SELECT region, ts, kind, actor, project,
    CASE WHEN (nulls & 1) = 0 THEN building END,
    CASE WHEN (nulls & 2) = 0 THEN claim END,
    CASE WHEN (nulls & 4) = 0 THEN recipe END,
    CASE WHEN (nulls & 8) = 0 THEN count END,
    CASE WHEN (nulls & 16) = 0 THEN progress END,
    CASE WHEN (nulls & 32) = 0 THEN crit END
FROM unnest($1::smallint[], $2::timestamptz[], $3::smallint[], $4::bigint[],
    $5::bigint[], $6::bigint[], $7::bigint[], $8::integer[], $9::integer[],
    $10::integer[], $11::boolean[], $12::smallint[])
WITH ORDINALITY AS e(region, ts, kind, actor, project, building, claim,
    recipe, count, progress, crit, nulls, ord)
ORDER BY ord"#;

fn array_insert(batch: &[ActiveModel]) -> Option<Statement> {
    if batch.iter().any(|r| !r.id.is_not_set()) {
        return None;
    }
    // The two live constructors set every non-ID field. Preserve an omitted
    // field's DEFAULT semantics via the ORM if a different shape arrives.
    macro_rules! column {
        ($field:ident) => {
            batch
                .iter()
                .map(|r| r.$field.try_as_ref().copied())
                .collect::<Option<Vec<_>>>()?
        };
    }
    // SeaQuery's PostgreSQL binder expects dense Vec<T> arrays. Carry nulls
    // separately instead of reserving any valid data value as a sentinel.
    let mut nulls = vec![0i16; batch.len()];
    macro_rules! nullable {
        ($field:ident, $bit:literal) => {{
            let mut values = Vec::with_capacity(batch.len());
            for (row, mask) in batch.iter().zip(&mut nulls) {
                let value = row.$field.try_as_ref()?;
                if value.is_none() {
                    *mask |= $bit;
                }
                values.push(value.unwrap_or_default());
            }
            values
        }};
    }
    Some(Statement::from_sql_and_values(
        DbBackend::Postgres,
        INSERT,
        [
            column!(region).into(),
            column!(timestamp).into(),
            column!(event_type).into(),
            column!(actor_entity_id).into(),
            column!(progressive_action_entity_id).into(),
            nullable!(building_entity_id, 1).into(),
            nullable!(claim_entity_id, 2).into(),
            nullable!(recipe_id, 4).into(),
            nullable!(craft_count, 8).into(),
            nullable!(progress, 16).into(),
            nullable!(is_crit, 32).into(),
            nulls.into(),
        ],
    ))
}

pub(super) fn write<'a>(
    db: &'a impl ConnectionTrait,
    batch: &[ActiveModel],
) -> impl Future<Output = Result<(), DbErr>> + 'a {
    if batch.len() >= MIN_ARRAY_ROWS
        && let Some(query) = array_insert(batch)
    {
        Either::Left(async move {
            let result = db.execute_raw(query).await?;
            if result.rows_affected() == 0 {
                return Err(DbErr::RecordNotInserted);
            }
            Ok(())
        })
    } else {
        Either::Right(Entity::insert_many(batch.to_vec()).exec(db).map_ok(|_| ()))
    }
}
