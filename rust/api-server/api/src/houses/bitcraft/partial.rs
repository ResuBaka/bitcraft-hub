//! Partial regional housing subscriptions: coalesce each bounded batch, write
//! only changed rows, and never delete a key because it was absent.
use super::{WRITE_BATCH_ESTIMATED_BYTES, flush_pending};
use foldhash::{HashMap, HashMapExt};
use migration::OnConflict;
use sea_orm::{
    DatabaseConnection, EntityTrait,
    sqlx::{self, Postgres, postgres::PgArguments, query::Query},
};

#[allow(clippy::too_many_arguments)]
pub(super) async fn apply<E: EntityTrait>(
    db: &DatabaseConnection,
    conflict: &OnConflict,
    pending: &mut Vec<E::ActiveModel>,
    deletes: &mut Vec<i64>,
    pk: E::Column,
    batch_size: usize,
    rows: impl Iterator<Item = (i64, E::Model)> + Send,
    bind: fn(&[E::Model]) -> Query<'static, Postgres, PgArguments>,
) -> anyhow::Result<()> {
    flush_pending::<E, _>(db, conflict, pending, deletes, pk, |_| 0).await?;
    // At most eleven scalar arrays. Allow space for the model, key index,
    // transposed values and encoded bind buffer, including array headers.
    // Transpose at most one live batch. The fixed-shape SQL has no per-row
    // expression nodes, so its bind buffer can use a larger, bounded budget.
    let limit = batch_size.clamp(1, 6 * WRITE_BATCH_ESTIMATED_BYTES / 512);
    let mut batch = Vec::with_capacity(limit);
    let mut positions = HashMap::with_capacity(limit);
    for (id, model) in rows {
        if let Some(&pos) = positions.get(&id) {
            batch[pos] = model;
        } else {
            positions.insert(id, batch.len());
            batch.push(model);
        }
        if batch.len() == limit {
            // A failed full batch used to remain in the buffer for the next
            // attempt. Retry the same idempotent upsert without growing it.
            let pool = db.get_postgres_connection_pool();
            if let Err(error) = bind(&batch).execute(pool).await {
                tracing::warn!(%error, table = E::default().table_name(), "Retrying housing snapshot batch");
                bind(&batch).execute(pool).await?;
            }
            positions.clear();
            batch.clear();
        }
    }
    if !batch.is_empty() {
        bind(&batch)
            .execute(db.get_postgres_connection_pool())
            .await?;
    }
    Ok(())
}

pub(super) fn permission_state(
    rows: &[entity::permission_state::Model],
) -> Query<'static, Postgres, PgArguments> {
    sqlx::query(r#"INSERT INTO permission_state
            (entity_id, ordained_entity_id, allowed_entity_id, "group", rank, region)
         SELECT src.* FROM unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::integer[], $5::integer[], $6::smallint[])
            AS src(entity_id, ordained_entity_id, allowed_entity_id, "group", rank, region)
         LEFT JOIN permission_state old USING (entity_id)
         WHERE old.entity_id IS NULL OR
            (old.ordained_entity_id, old.allowed_entity_id, old."group", old.rank, old.region)
            IS DISTINCT FROM
            (src.ordained_entity_id, src.allowed_entity_id, src."group", src.rank, src.region)
         ON CONFLICT (entity_id) DO UPDATE SET
            ordained_entity_id = EXCLUDED.ordained_entity_id,
            allowed_entity_id = EXCLUDED.allowed_entity_id,
            "group" = EXCLUDED."group",
            rank = EXCLUDED.rank,
            region = EXCLUDED.region"#)
    .bind(rows.iter().map(|r| r.entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.ordained_entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.allowed_entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.group).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.rank).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.region).collect::<Vec<_>>())
}

pub(super) fn portal_state(
    rows: &[entity::portal_state::Model],
) -> Query<'static, Postgres, PgArguments> {
    sqlx::query(r#"INSERT INTO portal_state
            (entity_id, target_building_entity_id, destination_x, destination_z, destination_dimension, enabled, allow_deployables, region)
         SELECT src.* FROM unnest($1::bigint[], $2::bigint[], $3::integer[], $4::integer[], $5::integer[], $6::boolean[], $7::boolean[], $8::smallint[])
            AS src(entity_id, target_building_entity_id, destination_x, destination_z, destination_dimension, enabled, allow_deployables, region)
         LEFT JOIN portal_state old USING (entity_id)
         WHERE old.entity_id IS NULL OR
            (old.target_building_entity_id, old.destination_x, old.destination_z, old.destination_dimension, old.enabled, old.allow_deployables, old.region)
            IS DISTINCT FROM
            (src.target_building_entity_id, src.destination_x, src.destination_z, src.destination_dimension, src.enabled, src.allow_deployables, src.region)
         ON CONFLICT (entity_id) DO UPDATE SET
            target_building_entity_id = EXCLUDED.target_building_entity_id,
            destination_x = EXCLUDED.destination_x,
            destination_z = EXCLUDED.destination_z,
            destination_dimension = EXCLUDED.destination_dimension,
            enabled = EXCLUDED.enabled,
            allow_deployables = EXCLUDED.allow_deployables,
            region = EXCLUDED.region"#)
    .bind(rows.iter().map(|r| r.entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.target_building_entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.destination_x).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.destination_z).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.destination_dimension).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.enabled).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.allow_deployables).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.region).collect::<Vec<_>>())
}

// Existing dimension rows only update the live worker's conflict columns.
pub(super) fn dimension_description_state(
    rows: &[entity::dimension_description_state::Model],
) -> Query<'static, Postgres, PgArguments> {
    sqlx::query(r#"INSERT INTO dimension_description_state
            (entity_id, dimension_network_entity_id, collapse_timestamp, interior_instance_id, dimension_position_large_x, dimension_position_large_z, dimension_size_large_x, dimension_size_large_z, dimension_id, dimension_type, region)
         SELECT src.* FROM unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::integer[], $5::bigint[], $6::bigint[], $7::bigint[], $8::bigint[], $9::bigint[], $10::integer[], $11::smallint[])
            AS src(entity_id, dimension_network_entity_id, collapse_timestamp, interior_instance_id, dimension_position_large_x, dimension_position_large_z, dimension_size_large_x, dimension_size_large_z, dimension_id, dimension_type, region)
         LEFT JOIN dimension_description_state old USING (entity_id)
         WHERE old.entity_id IS NULL OR
            (old.dimension_network_entity_id, old.dimension_id, old.dimension_type, old.interior_instance_id, old.region)
            IS DISTINCT FROM
            (src.dimension_network_entity_id, src.dimension_id, src.dimension_type, src.interior_instance_id, src.region)
         ON CONFLICT (entity_id) DO UPDATE SET
            dimension_network_entity_id = EXCLUDED.dimension_network_entity_id,
            dimension_id = EXCLUDED.dimension_id,
            dimension_type = EXCLUDED.dimension_type,
            interior_instance_id = EXCLUDED.interior_instance_id,
            region = EXCLUDED.region"#)
    .bind(rows.iter().map(|r| r.entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_network_entity_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.collapse_timestamp).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.interior_instance_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_position_large_x).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_position_large_z).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_size_large_x).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_size_large_z).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_id).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.dimension_type).collect::<Vec<_>>())
    .bind(rows.iter().map(|r| r.region).collect::<Vec<_>>())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; uses temporary tables"]
async fn partial_housing_keeps_absent_rows_and_applies_moves_in_order() -> anyhow::Result<()> {
    use entity::{dimension_description_state as dim, permission_state as perm};
    use sea_orm::{ConnectOptions, ConnectionTrait, Database, IntoActiveModel};

    let mut opts = ConnectOptions::new(std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared(
        r#"CREATE TEMP TABLE permission_state (entity_id bigint PRIMARY KEY, ordained_entity_id bigint,
         allowed_entity_id bigint, "group" int, rank int, region smallint);
         INSERT INTO permission_state VALUES (1,1,1,2,1,8),(2,1,1,2,2,7),(3,1,1,2,3,7),(5,1,1,2,5,7);
         CREATE TEMP SEQUENCE attempts;
         CREATE FUNCTION pg_temp.fail_once() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
            IF NEW.entity_id = 1 AND nextval('pg_temp.attempts') = 1 THEN
               RAISE EXCEPTION 'injected snapshot failure';
            END IF;
            RETURN NEW;
         END $$;
         CREATE TRIGGER retry BEFORE INSERT ON permission_state FOR EACH ROW EXECUTE FUNCTION pg_temp.fail_once();
         CREATE TEMP TABLE dimension_description_state (entity_id bigint PRIMARY KEY, dimension_network_entity_id bigint,
            collapse_timestamp bigint, interior_instance_id int, dimension_position_large_x bigint,
            dimension_position_large_z bigint, dimension_size_large_x bigint, dimension_size_large_z bigint,
            dimension_id bigint, dimension_type int, region smallint)"#
    ).await?;
    let pool = db.get_postgres_connection_pool();
    let row = |entity_id, rank| perm::Model {
        entity_id,
        ordained_entity_id: 1,
        allowed_entity_id: 1,
        group: 2,
        rank,
        region: 7,
    };
    let conflict = OnConflict::column(perm::Column::EntityId)
        .update_column(perm::Column::Rank)
        .to_owned();
    let mut pending = vec![row(2, 77).into_active_model()];
    let mut deletes = vec![3];
    let rows = [
        row(1, 9),
        row(1, 10),
        row(2, 11),
        row(3, 12),
        row(4, 13),
        row(2, 14),
    ];
    apply::<perm::Entity>(
        &db,
        &conflict,
        &mut pending,
        &mut deletes,
        perm::Column::EntityId,
        2,
        rows.into_iter().map(|r| (r.entity_id, r)),
        permission_state,
    )
    .await?;
    assert!(pending.is_empty() && deletes.is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT last_value FROM pg_temp.attempts")
            .fetch_one(pool)
            .await?,
        2
    );
    assert_eq!(
        permission_state(&[row(1, 10)])
            .execute(pool)
            .await?
            .rows_affected(),
        0
    );
    let saved = sqlx::query_as::<_, (i64, i32, i16)>(
        "SELECT entity_id,rank,region FROM permission_state ORDER BY 1",
    )
    .fetch_all(pool)
    .await?;
    assert_eq!(
        saved,
        [(1, 10, 7), (2, 14, 7), (3, 12, 7), (4, 13, 7), (5, 5, 7)]
    );

    let mut d = dim::Model {
        entity_id: 7,
        dimension_network_entity_id: 8,
        collapse_timestamp: 9,
        interior_instance_id: 10,
        dimension_position_large_x: 11,
        dimension_position_large_z: 12,
        dimension_size_large_x: 13,
        dimension_size_large_z: 14,
        dimension_id: 15,
        dimension_type: 16,
        region: 7,
    };
    dimension_description_state(std::slice::from_ref(&d))
        .execute(pool)
        .await?;
    d.collapse_timestamp = 0;
    d.dimension_id = 17;
    dimension_description_state(&[d]).execute(pool).await?;
    assert_eq!(
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT collapse_timestamp, dimension_id FROM dimension_description_state"
        )
        .fetch_one(pool)
        .await?,
        (9, 17)
    );
    Ok(())
}
