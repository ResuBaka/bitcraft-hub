//! Binary COPY for large batches expected to contain only new keys.
//! A uniqueness race rolls back the statement; callers retain the rows for upsert.
use sea_orm::sqlx::{self, PgPool};

pub(crate) struct BinaryRows {
    buf: Vec<u8>,
    rows: u64,
}

impl BinaryRows {
    pub(crate) fn new(bytes: usize) -> Self {
        let mut buf = Vec::with_capacity(21 + bytes);
        buf.extend_from_slice(b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0");
        Self { buf, rows: 0 }
    }

    pub(crate) fn row<const N: usize>(&mut self, fields: [&[u8]; N]) {
        self.nullable_row(fields.map(Some));
    }

    pub(crate) fn nullable_row<const N: usize>(&mut self, fields: [Option<&[u8]>; N]) {
        self.rows += 1;
        self.buf.extend_from_slice(&(N as i16).to_be_bytes());
        for field in fields {
            let Some(field) = field else {
                self.buf.extend_from_slice(&(-1i32).to_be_bytes());
                continue;
            };
            self.buf
                .extend_from_slice(&(field.len() as i32).to_be_bytes());
            self.buf.extend_from_slice(field);
        }
    }

    /// Keep a single COPY statement (and its uniqueness check) for all rows.
    /// Both this encoder and the SQLx socket buffer only need one chunk.
    pub(crate) async fn insert<T>(
        pool: &PgPool,
        sql: &'static str,
        rows: &[T],
        row_bytes: usize,
        encode: impl Fn(&mut Self, &T),
    ) -> sqlx::Result<Option<u64>> {
        const CHUNK: usize = 4096;
        let mut chunks = rows.chunks(CHUNK);
        let buf = Self::new(rows.len().min(CHUNK) * row_bytes);
        let result = buf
            .append_chunks(pool, sql, |buf| {
                if let Some(chunk) = chunks.next() {
                    for row in chunk {
                        encode(buf, row);
                    }
                }
                chunks.len() > 0
            })
            .await;
        match result {
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(None),
            result => result.map(Some),
        }
    }

    pub(crate) async fn append(self, pool: &PgPool, sql: &'static str) -> sqlx::Result<u64> {
        self.append_chunks(pool, sql, |_| false).await
    }

    async fn append_chunks(
        mut self,
        pool: &PgPool,
        sql: &'static str,
        mut fill: impl FnMut(&mut Self) -> bool,
    ) -> sqlx::Result<u64> {
        // A cancelled or timed-out COPY may still be in COPY protocol mode.
        let mut conn = scopeguard::guard(pool.acquire().await?, |mut conn| conn.close_on_drop());
        let mut copy = conn.copy_in_raw(sql).await?;
        while fill(&mut self) {
            copy.send(self.buf.as_slice()).await?;
            self.buf.clear();
        }
        self.buf.extend_from_slice(&(-1i16).to_be_bytes());
        copy.send(self.buf.as_slice()).await?;
        let result = copy.finish().await;
        // SQLx drains ReadyForQuery after a server-side rejection.
        if matches!(result, Ok(_) | Err(sqlx::Error::Database(_))) {
            drop(scopeguard::ScopeGuard::into_inner(conn));
        }
        let n = result?;
        if n != self.rows {
            return Err(sqlx::Error::Protocol(format!(
                "incomplete COPY: wrote {n} of {} rows",
                self.rows
            )));
        }
        Ok(n)
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; uses a temporary table"]
async fn cancelled_copy_discards_connection_before_pool_reuse() -> anyhow::Result<()> {
    use std::time::Duration;
    let url = std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await?;
    sqlx::raw_sql(
        "CREATE TEMP TABLE copy_cancel (id integer);
         CREATE FUNCTION pg_temp.slow_copy() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM pg_sleep(1); RETURN NEW; END $$;
         CREATE TRIGGER slow BEFORE INSERT ON copy_cancel
         FOR EACH ROW EXECUTE FUNCTION pg_temp.slow_copy();",
    )
    .execute(&pool)
    .await?;
    let mut rows = BinaryRows::new(10);
    rows.row([&1_i32.to_be_bytes()]);
    let write = rows.append(&pool, "COPY pg_temp.copy_cancel FROM STDIN (FORMAT BINARY)");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), write)
            .await
            .is_err()
    );
    let next = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await?;
    assert_ne!(pid, next);
    Ok(())
}
