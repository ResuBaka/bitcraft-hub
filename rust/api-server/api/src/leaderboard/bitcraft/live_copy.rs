use super::ExperienceStateDbOperation;
use crate::claims::claim_location::ClaimAtLocation;
use sea_orm::{DbErr, RuntimeErr, sqlx};

pub(super) fn db_error(e: sqlx::Error) -> DbErr {
    DbErr::Exec(RuntimeErr::SqlxError(e.into()))
}

fn field(buf: &mut Vec<u8>, value: &[u8]) {
    buf.extend_from_slice(&(value.len() as i32).to_be_bytes());
    buf.extend_from_slice(value);
}

pub(super) async fn state(
    conn: &mut sqlx::PgConnection,
    rows: &[entity::experience_state::Model],
) -> sqlx::Result<()> {
    if !rows.is_empty() {
        sqlx::query("INSERT INTO experience_state (entity_id, skill_id, experience, region)
            SELECT * FROM unnest($1::bigint[], $2::integer[], $3::integer[], $4::smallint[])
            ON CONFLICT (entity_id, skill_id) DO UPDATE SET experience = EXCLUDED.experience, region = EXCLUDED.region")
            .bind(rows.iter().map(|m| m.entity_id).collect::<Vec<_>>())
            .bind(rows.iter().map(|m| m.skill_id).collect::<Vec<_>>())
            .bind(rows.iter().map(|m| m.experience).collect::<Vec<_>>())
            .bind(rows.iter().map(|m| m.region).collect::<Vec<_>>())
            .execute(&mut *conn).await?;
    }
    Ok(())
}

pub(super) async fn history(
    conn: &mut sqlx::PgConnection,
    group: &std::collections::VecDeque<ExperienceStateDbOperation>,
    count: usize,
) -> sqlx::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let mut buffer = Vec::with_capacity(21 + 82 * count);
    let buf = &mut buffer;
    buf.extend_from_slice(b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0");
    for event in group.iter().flat_map(|op| match op {
        ExperienceStateDbOperation::Upsert(_, events) => events.as_slice(),
        _ => &[],
    }) {
        buf.extend_from_slice(&8i16.to_be_bytes());
        // PostgreSQL timestamps are signed microseconds since 2000-01-01 UTC.
        let micros = event.recorded_at.timestamp_micros() - 946_684_800_000_000;
        field(buf, &micros.to_be_bytes());
        field(buf, &event.player_id.to_be_bytes());
        field(buf, &event.skill_id.to_be_bytes());
        field(buf, &event.previous_experience.to_be_bytes());
        field(buf, &event.experience.to_be_bytes());
        field(buf, &event.region.to_be_bytes());
        match event.location {
            ClaimAtLocation::Claim(id) => {
                field(buf, b"claim");
                field(buf, &id.to_be_bytes());
            }
            other => {
                field(
                    buf,
                    if matches!(other, ClaimAtLocation::Unknown) {
                        b"unknown"
                    } else {
                        b"unclaimed"
                    },
                );
                buf.extend_from_slice(&(-1i32).to_be_bytes());
            }
        }
    }
    buf.extend_from_slice(&(-1i16).to_be_bytes());
    let mut copy = conn.copy_in_raw("COPY player_experience_history
        (recorded_at, player_id, skill_id, previous_experience, experience, region, location_status, claim_id)
        FROM STDIN (FORMAT BINARY)").await?;
    copy.send(buf.as_slice()).await?;
    if copy.finish().await? != count as u64 {
        return Err(sqlx::Error::Protocol("incomplete XP history COPY".into()));
    }
    Ok(())
}
