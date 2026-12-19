use crate::AppState;
use crate::websocket::batched_worker::collect_db_batch;
use crate::websocket::worker_channel::{UnboundedSender, shutdown_channel};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Days, NaiveDate, Utc};
use entity::{market_trade_history, shared::Region};
use game_module::module_bindings::{DbConnection, MarketOrderType, MarketTradeEventTableAccess};
use sea_orm::{
    DbBackend, DbErr, EntityTrait, FromQueryResult, Set, Statement, sea_query::OnConflict,
};
use serde::{Deserialize, Serialize};
use spacetimedb_sdk::EventTable;
use std::time::Duration;
use ts_rs::TS;

pub(crate) fn listen(
    ctx: &DbConnection,
    region: Region,
    tx: UnboundedSender<market_trade_history::ActiveModel>,
) {
    EventTable::on_insert(&ctx.db.market_trade_event(), move |_, trade| {
        let Some(timestamp) =
            DateTime::from_timestamp_micros(trade.timestamp.to_micros_since_unix_epoch())
        else {
            tracing::warn!(region, "Invalid market trade timestamp");
            return;
        };
        let row = market_trade_history::ActiveModel {
            timestamp: Set(timestamp),
            region: Set(region),
            listing_entity_id: Set(trade.listing_entity_id as i64),
            listing_remaining_quantity: Set(trade.listing_remaining_quantity),
            listing_type: Set(match trade.listing_type {
                MarketOrderType::BuyOrder => "Buy",
                MarketOrderType::SellOrder => "Sell",
            }
            .to_owned()),
            claim_entity_id: Set(trade.claim_entity_id as i64),
            buyer_entity_id: Set(trade.buyer_entity_id as i64),
            seller_entity_id: Set(trade.seller_entity_id as i64),
            item_type: Set(trade.item_type as i32),
            item_id: Set(trade.item_id),
            quantity: Set(trade.quantity),
            unit_price: Set(trade.unit_price),
            ..Default::default()
        };
        if tx.send(row).is_err() {
            tracing::warn!(region, "Could not queue market trade");
        }
    });
}

pub(crate) fn start_worker(
    state: AppState,
    delay: Duration,
) -> UnboundedSender<market_trade_history::ActiveModel> {
    let (tx, mut rx) = shutdown_channel(&state.shutdown);
    state.shutdown.clone().spawn_worker(async move {
        let mut batch = Vec::new();
        while collect_db_batch(&mut rx, &mut batch, 500, delay).await != 0 {
            for attempt in 1..=3 {
                let insert = market_trade_history::Entity::insert_many(batch.clone())
                    .on_conflict(OnConflict::new().do_nothing().to_owned())
                    .exec_without_returning(&state.conn);
                match tokio::time::timeout(Duration::from_secs(30), insert).await {
                    Ok(Ok(_)) => break,
                    Ok(Err(err)) => {
                        tracing::error!(%err, attempt, "Could not persist market trades")
                    }
                    Err(_) => tracing::error!(attempt, "Market trade persistence timed out"),
                }
                if attempt < 3 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                } else {
                    metrics::counter!("market_trades_dropped_total").increment(batch.len() as u64);
                }
            }
            batch.clear();
        }
    });
    tx
}

#[derive(Deserialize)]
pub(crate) struct HistoryParams {
    items: Option<String>,
    end: Option<NaiveDate>,
    page: Option<u32>,
}

#[derive(Serialize, TS, FromQueryResult)]
struct MarketSale {
    #[ts(as = "String")]
    timestamp: DateTime<Utc>,
    region: Region,
    item_id: i32,
    item_type: i32,
    listing_type: String,
    quantity: i32,
    unit_price: i32,
    coins: i64,
}

#[derive(Serialize, TS, FromQueryResult)]
struct MarketSalesDay {
    day: String,
    trades: i64,
    units: i64,
    coins: String,
    average_unit_price: Option<f64>,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub(crate) struct MarketSalesHistory {
    sales: Vec<MarketSale>,
    daily: Vec<MarketSalesDay>,
    per_page: u32,
}

fn query_error(error: DbErr) -> StatusCode {
    tracing::error!(%error, "Could not query market sales history");
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(crate) async fn list(
    State(state): State<AppState>,
    Query(params): Query<HistoryParams>,
) -> Result<axum_codec::Codec<MarketSalesHistory>, StatusCode> {
    const PAGE_SIZE: u32 = 25;
    let page = params
        .page
        .unwrap_or(1)
        .checked_sub(1)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let end = params.end.unwrap_or_else(|| Utc::now().date_naive());
    let start = end
        .checked_sub_days(Days::new(6))
        .ok_or(StatusCode::BAD_REQUEST)?;
    let until = end.succ_opt().ok_or(StatusCode::BAD_REQUEST)?;
    let mut args = vec![start.into(), until.into()];
    let mut filter = String::from(
        "FROM market_trade_history WHERE timestamp >= ($1::date::timestamp AT TIME ZONE 'UTC') AND timestamp < ($2::date::timestamp AT TIME ZONE 'UTC')",
    );
    let keys = super::parse_selected_item_keys(params.items.as_deref());
    if !keys.is_empty() {
        let mut types = Vec::<i32>::new();
        let mut ids = Vec::<i32>::new();
        for key in &keys {
            let (kind, id) = key.split_once(':').ok_or(StatusCode::BAD_REQUEST)?;
            types.push(match kind {
                "0" => 0,
                "1" => 1,
                _ => return Err(StatusCode::BAD_REQUEST),
            });
            ids.push(id.parse().map_err(|_| StatusCode::BAD_REQUEST)?);
        }
        filter
            .push_str(" AND (item_type, item_id) IN (SELECT * FROM unnest($3::int[], $4::int[]))");
        args.extend([types.into(), ids.into()]);
    }
    // A unit price spanning unrelated items would be misleading.
    let average = if keys.len() == 1 {
        "(sum(quantity::bigint * unit_price) / nullif(sum(quantity), 0))::float8"
    } else {
        "NULL::float8"
    };
    let daily = MarketSalesDay::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT to_char(timestamp AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day,
                        count(*) AS trades, sum(quantity) AS units,
                        sum(quantity::bigint * unit_price)::text AS coins,
                        {average} AS average_unit_price
                 {filter} GROUP BY day ORDER BY day DESC"
        ),
        args.clone(),
    ))
    .all(&state.conn)
    .await
    .map_err(query_error)?;
    let offset = i64::from(page) * i64::from(PAGE_SIZE);
    let offset_arg = args.len() + 1;
    args.push(offset.into());
    let sales = MarketSale::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT timestamp, region, item_id, item_type, listing_type, quantity, unit_price,
                        quantity::bigint * unit_price AS coins
                 {filter} ORDER BY timestamp DESC, id DESC LIMIT {PAGE_SIZE} OFFSET ${offset_arg}"
        ),
        args,
    ))
    .all(&state.conn)
    .await
    .map_err(query_error)?;
    Ok(axum_codec::Codec(MarketSalesHistory {
        sales,
        daily,
        per_page: PAGE_SIZE,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use migration::MigratorTrait;
    use sea_orm::{ConnectOptions, ConnectionTrait, Database};

    #[tokio::test]
    #[ignore = "requires MARKET_TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn sales_replays_partial_fills_and_typed_price_history() -> anyhow::Result<()> {
        let schema = format!("market_test_{}", rand::random::<u64>());
        let mut options = ConnectOptions::new(std::env::var("MARKET_TEST_DATABASE_URL")?);
        options.max_connections(1).set_schema_search_path(&schema);
        let db = Database::connect(options).await?;
        db.execute_unprepared(&format!("CREATE SCHEMA {schema}"))
            .await?;
        let migration = migration::Migrator::migrations()
            .into_iter()
            .find(|m| m.name() == "m20261205_000001_market_trade_history")
            .unwrap();
        let manager = migration::SchemaManager::new(&db);
        migration.up(&manager).await?;
        let (out, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), out, Default::default());
        let tx = start_worker(state.clone(), Duration::from_secs(60));
        let fill = |kind, remaining, price, quantity| market_trade_history::ActiveModel {
            timestamp: Set("2026-12-01T23:59:59Z".parse().unwrap()),
            region: Set(1),
            listing_entity_id: Set(7 + i64::from(kind)),
            listing_remaining_quantity: Set(remaining),
            listing_type: Set("Sell".into()),
            buyer_entity_id: Set(1),
            seller_entity_id: Set(2),
            claim_entity_id: Set(3),
            item_type: Set(kind),
            item_id: Set(42),
            quantity: Set(quantity),
            unit_price: Set(price),
            ..Default::default()
        };
        for row in [
            fill(0, 3, 10, 1),
            fill(0, 3, 10, 1),
            fill(0, 0, 20, 3),
            fill(1, 0, 100, 2),
        ] {
            tx.send(row).unwrap();
        }
        state.shutdown.drain().await;
        let history = |items: Option<String>| {
            list(
                State(state.clone()),
                Query(HistoryParams {
                    end: Some(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()),
                    items,
                    page: None,
                }),
            )
        };
        let all = history(None).await.unwrap().0;
        assert_eq!(all.sales.len(), 3);
        assert_eq!(all.daily[0].coins, "270");
        assert_eq!(all.daily[0].average_unit_price, None);
        let item = history(Some("0:42".into())).await.unwrap().0;
        assert_eq!(item.sales.len(), 2);
        assert_eq!(item.daily[0].average_unit_price, Some(17.5));
        assert_eq!(item.sales[0].coins, 60);
        migration.down(&manager).await?;
        db.execute_unprepared(&format!("DROP SCHEMA {schema}"))
            .await?;
        Ok(())
    }
}
