#![warn(clippy::await_holding_invalid_type)]

mod auction_listing_state;
mod buildings;
mod cargo_desc;
mod catalog;
mod catalog_http;
mod claim_planner;
mod claim_tech_desc;
mod claim_tech_state;
mod claims;
mod collectible_desc;
mod compact;
mod config;
mod crafting;
mod crafting_recipe_desc;
mod deployable_state;
mod empires;
mod extraction_recipe_desc;
mod houses;
mod inventory;
mod item_list_desc;
mod items;
mod items_and_cargo;
#[cfg(feature = "bench")]
pub mod leaderboard;
#[cfg(not(feature = "bench"))]
mod leaderboard;
mod location_state;
mod locations;
mod mobile_entity_state;
mod npc_desc;
mod player_state;
mod recipes;
mod resource_desc;
mod shutdown;
#[cfg(test)]
mod shutdown_tests;
mod skill_descriptions;
mod startup_memory;
mod state_loading;
mod trading_orders;
mod traveler_task_desc;
mod traveler_task_state;
mod traveler_tasks;
mod user_state;
mod vault_state;
mod websocket;

use crate::config::{Config, TechTierResearchMap};
use crate::leaderboard::{
    EXCLUDED_USERS_FROM_LEADERBOARD, Leaderboard, RankingSystem, experience_to_level,
};
use crate::websocket::{
    InboundWebSocketMessages, OutboundWebSocketMessages, outbound::QueuedMessage,
};
use axum::extract::{MatchedPath, Query, Request, State};
use axum::http::{HeaderValue, Version};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::routing::any;
use axum::{Router, http::StatusCode, middleware, routing::get};
use clap::{Parser, Subcommand};
use entity::player_username_state;
use futures::{SinkExt, StreamExt, TryStreamExt};
use kanal::AsyncSender;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use metrics_process::Collector;
use migration::{Migrator, MigratorTrait};
use sea_orm::{ConnectOptions, EntityTrait, PaginatorTrait};
use sea_orm_cli::MigrateSubcommands;
use serde::Deserialize;
use service::sea_orm::{Database, DatabaseConnection};
use sockudo_ws::{
    Config as WebSocketConfig, Message,
    axum_integration::{WebSocket, WebSocketUpgrade},
    deflate::{DeflateConfig, DeflateWindowBits},
};
use spacetimedb_sdk::Identity;
use spacetimedb_sdk::unstable::CLIENT_METRICS;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt::{Display, Write};
use std::process::exit;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tracing::error;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt;

async fn start(database_connection: DatabaseConnection, config: Config) -> anyhow::Result<()> {
    let shutdown = shutdown::Shutdown::default();
    let stop = shutdown.stop.clone();
    let after = config.shutdown.after_seconds.map(Duration::from_secs);
    let trigger = tokio::spawn(async move {
        let reason = shutdown::wait_for_trigger(after).await;
        tracing::info!(reason, "Graceful shutdown requested");
        stop.cancel();
    });
    let result = serve_with_shutdown(database_connection, config, shutdown.clone()).await;
    shutdown.stop.cancel();
    trigger.abort();
    let _ = trigger.await;
    result
}

async fn serve_with_shutdown(
    database_connection: DatabaseConnection,
    config: Config,
    shutdown: shutdown::Shutdown,
) -> anyhow::Result<()> {
    tracing::info!("Starting up server");
    let prometheus = setup_metrics_recorder();

    tracing::info!("Checking database migrations");
    let started = Instant::now();
    {
        let migrations = Migrator::up(&database_connection, None);
        tokio::pin!(migrations);
        loop {
            tokio::select! { biased;
                _ = shutdown.stop.cancelled() => return Ok(()),
                result = &mut migrations => break result?,
                _ = tokio::time::sleep(Duration::from_secs(30)) => {
                    tracing::info!(elapsed_s = started.elapsed().as_secs(), "Still waiting for database migrations");
                }
            }
        }
    }
    tracing::info!(elapsed_ms = started.elapsed().as_millis(), "Database migrations complete; initializing app state");

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<OutboundWebSocketMessages>();

    let state = AppState::with_leaderboard_config(
        database_connection.clone(),
        tx.clone(),
        config.tech_tier_research_map.clone(),
        config.leaderboard.clone(),
        shutdown.clone(),
    );

    tracing::info!("App state initialized");
    let server_url = config.server_url()?;
    // Bind before spawning workers: bind failure must not leave sync running.
    let listener = tokio::net::TcpListener::bind(&server_url).await?;
    let mut broadcaster = None;
    // Keep the sync I/O driver alive through the worker drain and pool close.
    let sync_runtime;
    let (db_loaded, db_ready) = tokio::sync::watch::channel(false);

    if config.live_updates_ws {
        let has_global = !config.spacetimedb.database.trim().is_empty();
        if !has_global && config.spacetimedb.regional_databases().next().is_none() {
            tracing::warn!("You need to set spacetimedb databases");
            drop(rx);
        } else {
            tracing::info!("Starting Bitcraft websocket connections while loading app state");

            if !config.spacetimedb.skip_state_tables {
                state.ranking_system.await_staff_snapshot();
                if !has_global {
                    tracing::warn!(
                        "Set spacetimedb.database to the global database to enable leaderboards"
                    );
                }
            }
            sync_runtime = config
                .spacetimedb
                .sync_threads
                .map(websocket::sync_runtime)
                .transpose()?;
            broadcaster = Some(tokio::spawn(broadcast_message(state.clone(), rx)));

            let tmp_config = config.clone();

            if !config.spacetimedb.skip_state_tables {
                for database in config.spacetimedb.regional_databases() {
                    if let Ok(region) = database.split('-').next_back().unwrap_or_default().parse() {
                        state.regions.syncing(region, &state.tx);
                    }
                }
            }

            // Only the sync root and its descendants inherit this runtime.
            // Drop the enter guard before spawning the HTTP server or awaiting.
            let _entered = sync_runtime.as_ref().map(|runtime| runtime.enter());
            websocket::start_websocket_bitcraft_logic(tmp_config, state.clone(), db_ready);
        }
    } else {
        drop(rx);
    }
    drop(tx);

    let app = create_app(&config, state.clone(), prometheus);
    let serve_state = state.clone();
    let live_updates = broadcaster.is_some();
    let resource_sync_config = config.clone();
    let stop = shutdown.stop.clone();
    let mut server = tokio::spawn(async move {
        // Loading errors and shutdown during loading use the same producer and
        // worker drain as shutdown after the server has started.
        tokio::select! { biased;
            _ = stop.cancelled() => return Ok::<(), anyhow::Error>(()),
            result = serve_state.fill_state_from_db(None) => result?,
        }
        tracing::info!(elapsed_ms = started.elapsed().as_millis(), "App state ready");
        world_map::resource_updates::start(&serve_state);
        if live_updates {
            leaderboard::start_live_updates(serve_state.clone());
            serve_state.atlas_players.clone().start(stop.clone());
            world_map::resource_sync::start(&resource_sync_config, &serve_state);
        }
        db_loaded.send_replace(true);
        leaderboard::snapshots::start(serve_state);

        tracing::info!("Server started on http://{}", server_url);
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await?;
        Ok(())
    });
    let mut server_result = None;
    tokio::select! {
        _ = shutdown.stop.cancelled() => {},
        result = &mut server => { server_result = Some(result); shutdown.stop.cancel(); },
    }
    tracing::info!(
        grace_seconds = config.shutdown.grace_seconds,
        "Stopping connections and draining accepted work"
    );
    let memory = config
        .shutdown
        .memory_snapshots
        .then(startup_memory::StartupMemory::new);
    if let Some(memory) = &memory {
        memory.snapshot("shutdown_requested");
    }
    let drain = async {
        let http = async {
            if server_result.is_none() {
                server_result = Some((&mut server).await);
            }
        };
        tokio::join!(http, shutdown.drain());
        state.ranking_system.shutdown().await;
        if let Some(task) = &mut broadcaster {
            let _ = task.await;
        }
        if let Some(memory) = &memory {
            memory.snapshot("shutdown_drained_state_retained");
        }
        // Pool closure is part of the same grace budget, not an unbounded wait
        // after it (for example if a detached request still holds a connection).
        database_connection.clone().close().await
    };
    let drained =
        tokio::time::timeout(Duration::from_secs(config.shutdown.grace_seconds), drain).await;
    if drained.is_err() {
        tracing::error!(
            "Shutdown grace period expired; cancelling unfinished work (queued writes may be lost)"
        );
        server.abort();
        if let Some(task) = &broadcaster {
            task.abort();
        }
        shutdown.force_stop().await;
        if server_result.is_none() {
            let _ = (&mut server).await;
        }
        if let Some(task) = &mut broadcaster
            && !task.is_finished()
        {
            let _ = task.await;
        }
        // No further ranking writes can be accepted after tracked tasks stop.
        state.ranking_system.shutdown().await;
        return Err(anyhow::anyhow!("shutdown grace period expired"));
    }
    drained.unwrap()?;
    drop(state);
    drop(database_connection);
    if let Some(memory) = &memory {
        memory.snapshot("shutdown_state_dropped");
    }
    if let Some(result) = server_result {
        result??;
    }
    tracing::info!("Graceful shutdown complete");
    Ok(())
}

pub(crate) async fn create_db_connection(config: &Config) -> anyhow::Result<DatabaseConnection> {
    let mut connection_options = ConnectOptions::new(config.database.url.clone());
    connection_options
        .max_connections(config.database.max_connections)
        .min_connections(config.database.min_connections)
        .set_schema_search_path("public")
        // Bulk snapshot arrays can grow several pooled connections to MiB
        // each. Return normal-sized buffers to the pool, including on errors.
        .map_sqlx_postgres_pool_opts(|pool| {
            pool.after_release(|conn, _| {
                sea_orm::sqlx::Connection::shrink_buffers(conn);
                Box::pin(std::future::ready(Ok(true)))
            })
        })
        .connect_timeout(Duration::from_secs(config.database.connect_timeout))
        .idle_timeout(Duration::from_secs(config.database.idle_timeout))
        .sqlx_logging(env::var("SQLX_LOG").is_ok());

    if let Some(max_lifetime) = config.database.max_lifetime {
        connection_options = connection_options
            .max_lifetime(Duration::from_secs(max_lifetime))
            .to_owned();
    }

    let mut connection = Database::connect(connection_options)
        .await
        .expect("Database connection failed");

    connection.set_metric_callback(|arg| {
        let latency = arg.elapsed.as_secs_f64();
        let labels = database_query_labels(&arg.statement.sql, arg.failed);

        metrics::counter!("database_query_total", labels.iter()).increment(1);
        metrics::histogram!("database_query_duration_seconds", labels.iter()).record(latency);
    });

    connection.ping().await?;

    Ok(connection)
}

fn database_query_labels(sql: &str, failed: bool) -> [metrics::Label; 3] {
    // Preserve the existing upper/lowercase-only method classification. Table
    // extraction below has always accepted mixed-case keywords independently.
    let method = match sql.split_whitespace().next() {
        Some("SELECT" | "select") => "SELECT",
        Some("UPDATE" | "update") => "UPDATE",
        Some("INSERT" | "insert") => "INSERT",
        Some("ALTER" | "alter") => "ALTER",
        Some("CREATE" | "create") => "CREATE",
        Some("DELETE" | "delete") => "DELETE",
        Some("WITH" | "with") => "WITH",
        Some(possible_query_type) => {
            tracing::info!("Could not find type for {possible_query_type}");
            "UNKNOWN"
        }
        None => {
            tracing::info!("Could not find type for {sql}");
            "UNKNOWN"
        }
    };
    [
        metrics::Label::from_static_parts("method", method),
        metrics::Label::from_static_parts("failed", if failed { "true" } else { "false" }),
        match extract_table_name(sql) {
            // The registry must own this runtime label after the callback exits.
            Some(table) => metrics::Label::new("table", table.to_owned()),
            None => metrics::Label::from_static_parts("table", "UNKNOWN"),
        },
    ]
}

fn extract_table_name(sql: &str) -> Option<&str> {
    let mut tokens = sql.split_whitespace().peekable();
    let mut from = None;
    let mut into = None;
    let mut update = None;
    let mut table = None;
    // One pass without materializing tokens. FROM wins even if INTO/UPDATE/TABLE
    // occurred earlier; each keyword's first following token wins, as before.
    while let Some(token) = tokens.next() {
        if token.eq_ignore_ascii_case("from") {
            from = tokens.peek().copied();
            // INSERT ... SELECT FROM unnest(...) writes the INTO table. The
            // set-returning function isn't a useful table label for the writer.
            if into.is_some()
                && from.is_some_and(|s| {
                    s.get(..7)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("unnest("))
                })
            {
                from = None;
            }
            break;
        }
        // Once a higher-priority fallback exists, only look for keywords that
        // could supersede it. Large INSERT value lists then only check FROM.
        if into.is_some() {
            continue;
        }
        let candidate = if token.eq_ignore_ascii_case("into") {
            &mut into
        } else if update.is_some() {
            continue;
        } else if token.eq_ignore_ascii_case("update") {
            &mut update
        } else if table.is_none() && token.eq_ignore_ascii_case("table") {
            &mut table
        } else {
            continue;
        };
        if candidate.is_none() {
            *candidate = tokens.peek().copied();
        }
    }

    from.or(into).or(update).or(table).map(|token| {
        let token = token
            .trim_matches(|c: char| c == ';' || c == ',' || c == ')' || c == '(')
            .trim_matches(|c: char| c == '"' || c == '`' || c == '[' || c == ']');
        token.split('(').next().unwrap_or(token)
    })
}

#[cfg(test)]
mod database_metric_tests {
    use super::{database_query_labels, extract_table_name};

    // Keep the former implementation as an independent compatibility oracle:
    // these are metric-label heuristics, not an SQL parser to fix in this patch.
    fn legacy_table_name(sql: &str) -> Option<String> {
        let tokens: Vec<&str> = sql.split_whitespace().collect();
        let find_next = |keyword: &str| {
            tokens
                .iter()
                .position(|token| token.eq_ignore_ascii_case(keyword))
                .and_then(|index| tokens.get(index + 1).copied())
        };
        find_next("from")
            .or_else(|| find_next("into"))
            .or_else(|| find_next("update"))
            .or_else(|| find_next("table"))
            .map(|token| {
                let token = token
                    .trim_matches(|c: char| c == ';' || c == ',' || c == ')' || c == '(')
                    .trim_matches(|c: char| c == '"' || c == '`' || c == '[' || c == ']');
                token.split('(').next().unwrap_or(token).to_owned()
            })
    }

    #[test]
    fn table_extraction_preserves_priority_first_matches_and_trimming() {
        for (sql, expected) in [
            (
                "SELECT * FROM \"inventory\" WHERE entity_id = $1",
                Some("inventory"),
            ),
            (
                "insert into inventory(entity_id) values ($1)",
                Some("inventory"),
            ),
            (
                "UPDATE `player_state` SET time_played = $1",
                Some("player_state"),
            ),
            ("ALTER TABLE [experience_state];", Some("experience_state")),
            (
                "CREATE TABLE \"public\".\"inventory\" (id bigint)",
                Some("public\".\"inventory"),
            ),
            (
                "TABLE low UPDATE middle INTO high FROM highest",
                Some("highest"),
            ),
            ("TABLE low UPDATE middle INTO high", Some("high")),
            ("FROM first FROM second", Some("first")),
            ("INTO first INTO second FROM", Some("first")),
            ("INTO UPDATE FROM", Some("UPDATE")),
            ("SELECT * FrOm (\"inventory\"),", Some("inventory")),
            (
                "\u{2003}SELECT\n*\tFROM\u{2003}\"inventory\"",
                Some("inventory"),
            ),
            ("FROM (", Some("")),
            ("SELECT 1", None),
            ("FROM", None),
            ("", None),
        ] {
            assert_eq!(extract_table_name(sql), expected, "SQL={sql}");
            assert_eq!(
                extract_table_name(sql).map(str::to_owned),
                legacy_table_name(sql),
                "SQL={sql}"
            );
        }
    }

    #[test]
    fn iterator_parser_matches_legacy_for_keyword_combinations() {
        let vocabulary = [
            "FROM",
            "from",
            "iNtO",
            "UPDATE",
            "TaBlE",
            "\"quoted\"",
            "x(y)",
            ";",
            "FROM,",
            "(",
        ];
        for length in 0..=4 {
            for mut number in 0..vocabulary.len().pow(length) {
                let mut sql = String::new();
                for _ in 0..length {
                    sql.push_str(vocabulary[number % vocabulary.len()]);
                    sql.push_str(" \t");
                    number /= vocabulary.len();
                }
                assert_eq!(
                    extract_table_name(&sql).map(str::to_owned),
                    legacy_table_name(&sql),
                    "SQL={sql:?}"
                );
            }
        }
    }

    #[test]
    fn extracted_table_borrows_the_original_sql_storage() {
        let sql = String::from("SELECT * FROM \"inventory\" WHERE entity_id = $1");
        let table = extract_table_name(&sql).unwrap();
        assert_eq!(
            table.as_ptr(),
            sql[sql.find("inventory").unwrap()..].as_ptr()
        );
    }

    #[test]
    fn array_upserts_keep_the_target_table_metric() {
        let sql = "INSERT INTO inventory (entity_id) SELECT id FROM UNNEST($1::bigint[]) AS b(id)";
        assert_eq!(database_query_labels(sql, false)[2].value(), "inventory");
    }

    #[test]
    fn metric_labels_preserve_methods_booleans_unknowns_and_ownership() {
        for method in ["SELECT", "UPDATE", "INSERT", "ALTER", "CREATE", "DELETE"] {
            for token in [method.to_owned(), method.to_lowercase()] {
                for failed in [false, true] {
                    let sql = format!("  {token} FROM \"inventory\"  ");
                    let labels = database_query_labels(&sql, failed);
                    assert_eq!(
                        labels
                            .iter()
                            .map(|label| (label.key(), label.value()))
                            .collect::<Vec<_>>(),
                        [
                            ("method", method),
                            ("failed", if failed { "true" } else { "false" }),
                            ("table", "inventory")
                        ]
                    );
                }
            }
        }
        for sql in ["", "  \t", "SeLeCt 1", "BEGIN"] {
            let labels = database_query_labels(sql, false);
            assert_eq!(labels[0].value(), "UNKNOWN");
            assert_eq!(labels[2].value(), "UNKNOWN");
        }
        let labels = {
            let sql = String::from("SeLeCt * FROM inventory");
            database_query_labels(&sql, true)
        };
        assert_eq!(labels[0].value(), "UNKNOWN");
        assert_eq!(labels[1].value(), "true");
        assert_eq!(
            labels[2].value(),
            "inventory",
            "runtime label outlives SQL buffer"
        );
    }

    #[test]
    fn cte_query_is_labeled_with() {
        for keyword in ["WITH", "with"] {
            let sql = format!(
                "{keyword} candidates AS (SELECT id FROM inventory WHERE available) \
                 SELECT id FROM candidates"
            );
            let labels = database_query_labels(&sql, false);
            assert_eq!(labels[0].value(), "WITH");
            assert_eq!(labels[2].value(), "inventory");
        }
    }
}

#[derive(Deserialize)]
struct QueryWebsocketOptions {
    encoding: Option<WebsocketEncoding>,
    protocol: Option<String>,
    stream: Option<websocket::atlas_players::StreamKind>,
    regions: Option<String>,
}

async fn websocket_handler(
    ws: WebSocketUpgrade,
    version: Version,
    State(state): State<AppState>,
    Query(websocket_options): Query<QueryWebsocketOptions>,
) -> impl IntoResponse {
    let protobuf = websocket_options.encoding == Some(WebsocketEncoding::Protobuf);
    if protobuf && websocket_options.stream.is_some() {
        // Atlas streams use their own snapshot and delta protocols.
        return StatusCode::BAD_REQUEST.into_response();
    }
    let filter = match world_map::RegionFilter::parse(
        websocket_options
            .stream
            .as_ref()
            .and(websocket_options.regions.as_deref()),
    ) {
        Ok(filter) => filter,
        Err(status) => return status.into_response(),
    };
    tracing::debug!("Websocket upgraded with version: {version:?}");
    let clients = state.shutdown.clients.clone();
    let config = WebSocketConfig::builder()
        // Incoming messages are usually small subscription requests. The read
        // buffer grows for larger frames, independently of the message limit.
        .read_buffer_size(4 * 1024)
        .deflate_config(DeflateConfig {
            // Keep an 8 KiB outgoing history per client. Leave the incoming
            // window unrestricted for clients that don't negotiate its size.
            server_max_window_bits: DeflateWindowBits::Bits13,
            compression_level: 1,
            // Many repeated Protobuf events are below the default 32-byte
            // threshold but still benefit from the shared DEFLATE history.
            compression_threshold: if protobuf { 16 } else { 32 },
            ..Default::default()
        })
        // Keep the existing lifetime semantics for quiet subscriptions.
        .idle_timeout(0)
        .auto_ping(false)
        .build();
    ws.config(config)
        .on_upgrade(move |socket| {
            clients.track_future(websocket(socket, state, websocket_options, filter))
        })
        .into_response()
}

#[allow(dead_code)]
struct ServerInstance {
    // cached_resources
    connected_clients: HashMap<String, (UnboundedSender<OutboundWebSocketMessages>, Vec<String>)>,
    topics_listen_to: HashMap<String, Vec<String>>,
}

// This function deals with a single websocket connection, i.e., a single
// connected client / user, for which we will spawn two independent tasks (for
// receiving / sending chat messages).
async fn websocket(
    stream: WebSocket,
    state: AppState,
    websocket_options: QueryWebsocketOptions,
    filter: world_map::RegionFilter,
) {
    use sea_orm::{ColumnTrait, QueryFilter};
    if state.shutdown.stop.is_cancelled() {
        return;
    }
    if websocket_options.encoding == Some(WebsocketEncoding::Protobuf) {
        // Unversioned connections predate negotiation and always mean v1.
        let protocol = websocket_options.protocol.as_deref().unwrap_or("bitcraft.websocket.v1");
        if protocol != websocket::protobuf::PROTOCOL {
            // Browsers can't read an HTTP upgrade error. Use a WebSocket close
            // before registering the client or sending any application data.
            let _ = stream.close(4001, websocket::protobuf::PROTOCOL).await;
            return;
        }
    }
    use websocket::atlas_players::StreamKind;
    match websocket_options.stream {
        Some(StreamKind::AtlasPlayers) => {
            state
                .atlas_players
                .serve(stream, state.shutdown.stop.clone(), filter)
                .await;
            return;
        }
        Some(StreamKind::AtlasResources) => {
            state
                .resource_updates
                .serve(stream, state.shutdown.stop.clone(), filter)
                .await;
            return;
        }
        None => {}
    }
    let stop = state.shutdown.stop.clone();

    // By splitting, we can send and receive at the same time.
    let (mut sender, mut receiver) = StreamExt::split(stream);

    let id = nanoid::nanoid!();
    let encoding = websocket_options
        .encoding
        .unwrap_or(WebsocketEncoding::Json);

    let (tx, rx) = kanal::bounded_async::<QueuedMessage>(WEBSOCKET_CLIENT_QUEUE_CAPACITY);

    state.clients_state.add_client(id.clone(), tx.clone()).await;

    let msg = format!("{id} joined.");
    let _ = tx
        .send(OutboundWebSocketMessages::Message(msg).into())
        .await;

    let internal_id = id.clone();
    let writer_stop = stop.clone();
    let mut send_task = tokio::spawn(async move {
        let mut writer = websocket::outbound::BurstWriter::new(encoding);
        loop {
            let msg = tokio::select! { biased;
                _ = writer_stop.cancelled() => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), sender.send(Message::Close(None))).await;
                    break;
                },
                msg = rx.recv() => match msg { Ok(msg) => msg, Err(_) => break },
            };

            match writer.send(&mut sender, msg, &rx, &writer_stop).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::error!("Error sending message to client: {error}");
                    break;
                }
                Err(_) => {
                    tracing::warn!(
                        client = internal_id,
                        "Disconnecting client after websocket write timeout"
                    );
                    break;
                }
            }
        }
    });

    let inner_id = id.clone();
    let inner_state = state.clone();
    let recv_state = state.clone();
    let mut recv_task = tokio::spawn(async move {
        while let Some(Ok(message)) = receiver.next().await {
            let command = match message {
                Message::Binary(bytes) if encoding == WebsocketEncoding::Protobuf => {
                    websocket::protobuf::decode(&bytes)
                }
                Message::Text(text) if encoding != WebsocketEncoding::Protobuf => {
                    serde_json::from_slice::<InboundWebSocketMessages>(&text).map_err(Into::into)
                }
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) | Message::Text(_) | Message::Binary(_) => break,
            };
            match command {
                Ok(message) => match message {
                    InboundWebSocketMessages::Subscribe { topics } => {
                        for topic in topics {
                            let possible_topic = topic.split_once(".");

                            if let Some((topic, id)) = possible_topic {
                                let Ok(id) = id.parse::<i64>() else { continue };

                                inner_state
                                    .clients_state
                                    .add_topic_to_client(&inner_id, topic, Some(id))
                                    .await;

                                #[allow(clippy::single_match)]
                                match topic {
                                    "player_username" => {
                                        let player_username = player_username_state::Entity::find()
                                            .filter(player_username_state::Column::EntityId.eq(id))
                                            .one(&recv_state.conn)
                                            .await
                                            .expect("Cannot find player_username");

                                        if let Some(player_username) = player_username {
                                            let _ = inner_state.tx.send(
                                                OutboundWebSocketMessages::PlayerUsername {
                                                    username: player_username.username,
                                                    entity_id: id,
                                                },
                                            );
                                        } else {
                                            tracing::debug!(
                                                topic = topic,
                                                id = id,
                                                "Could not find player_username"
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            } else {
                                inner_state
                                    .clients_state
                                    .add_topic_to_client(&inner_id, &topic, None)
                                    .await;
                                if topic == websocket::regions::TOPIC {
                                    let status = inner_state.regions.snapshot();
                                    let _ = tx.send(OutboundWebSocketMessages::RegionStatus(status).into()).await;
                                }
                            }
                        }
                    }
                    InboundWebSocketMessages::Unsubscribe { topic } => {
                        let possible_topic = topic.split_once(".");

                        if let Some((topic, id)) = possible_topic {
                            let Ok(id) = id.parse::<i64>() else { continue };
                            inner_state
                                .clients_state
                                .remove_topic_from_client(&inner_id, &topic.to_string(), Some(id))
                                .await;
                        } else {
                            inner_state
                                .clients_state
                                .remove_topic_from_client(&inner_id, &topic.to_string(), None)
                                .await;
                        }
                    }
                    InboundWebSocketMessages::ListSubscribedTopics => {
                        let topics = inner_state
                            .clients_state
                            .get_topics_for_client(&inner_id)
                            .await;

                        if topics.is_none() {
                            continue;
                        }

                        let topics = topics.unwrap();
                        let _ = tx
                            .send(OutboundWebSocketMessages::SubscribedTopics(topics).into())
                            .await;
                    }
                    InboundWebSocketMessages::SyncLeaderboardBoard {
                        board_id,
                        epoch,
                        revision,
                    } => {
                        if inner_state
                            .clients_state
                            .has_keyed_topic(
                                &inner_id,
                                leaderboard::live::DELTA_TOPIC,
                                i64::from(board_id),
                            )
                            .await
                            && let Some(frame) = inner_state.live_leaderboards.sync(
                                board_id,
                                epoch.as_deref(),
                                revision,
                            )
                        {
                            let _ = tx.send(frame.into()).await;
                        }
                    }
                },
                Err(error) => {
                    tracing::error!("Error handling websocket message from client: {error}");
                }
            }
        }
    });

    // If any one of the tasks run to completion, we abort the other.
    tokio::select! {
        _ = &mut send_task => recv_task.abort(),
        _ = &mut recv_task => send_task.abort(),
        _ = stop.cancelled() => {
            recv_task.abort();
            // Allow a close frame, but do not let a slow client hold shutdown.
            if tokio::time::timeout(Duration::from_secs(2), &mut send_task).await.is_err() {
                send_task.abort();
            }
        },
    };
    // Await aborted tasks so their socket halves and app-state clones are gone.
    if !send_task.is_finished() {
        let _ = send_task.await;
    }
    if !recv_task.is_finished() {
        let _ = recv_task.await;
    }

    // Remove username from map so new clients can take it again.
    state.clients_state.remove_client(&id).await;
}

async fn broadcast_message(state: AppState, mut rx: UnboundedReceiver<OutboundWebSocketMessages>) {
    let mut buffer = Vec::with_capacity(500);
    let remaining = metrics::gauge!("websocket_broadcast_queue_after_receive_messages");
    remaining.set(0.0);

    loop {
        buffer.shrink_to(500);
        let count = tokio::select! { biased;
            _ = state.shutdown.broadcast_stop.cancelled(), if !rx.is_closed() => { rx.close(); continue; },
            count = rx.recv_many(&mut buffer, 500) => count,
        };
        remaining.set(rx.len() as f64);
        if count == 0 {
            break;
        }

        if !state.clients_state.clients.read().await.is_empty() {
            for message in buffer.drain(..) {
                if websocket::regions::allow(&state, &message)
                    && let Some(topics) = message.topics()
                {
                    state.clients_state.broadcast_topics(topics, message).await;
                }
            }
        } else {
            buffer.clear();
        }
    }
}

// This bounds application-owned messages; OS/socket buffers are managed separately.
const WEBSOCKET_CLIENT_MAX_IN_FLIGHT: usize = 2_000;
// Producers can refill the queue while the entire burst is waiting for a flush.
const WEBSOCKET_CLIENT_QUEUE_CAPACITY: usize =
    WEBSOCKET_CLIENT_MAX_IN_FLIGHT - websocket::outbound::MAX_BURST;
const WEBSOCKET_CLIENT_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn broadcast_to_clients<'a>(
    senders: impl IntoIterator<Item = &'a AsyncSender<QueuedMessage>>,
    message: OutboundWebSocketMessages,
) {
    // A client may have unsubscribed since the producer's interest check.
    let message = std::cell::LazyCell::new(|| QueuedMessage::from(message));
    for sender in senders {
        match sender.try_send(message.clone()) {
            Ok(true) => {}
            Ok(false) => {
                // A missing update would leave the client out of sync. Close instead,
                // dropping its backlog and waking its receive loop. A stalled socket
                // write is bounded by WEBSOCKET_CLIENT_WRITE_TIMEOUT.
                let _ = sender.close();
                metrics::counter!("websocket_slow_client_disconnects_total").increment(1);
                tracing::warn!("Disconnecting websocket client with a full outgoing queue");
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod websocket_broadcast_tests {
    use super::*;

    #[tokio::test]
    async fn websocket_upgrade_supports_deflate_and_plain_clients() {
        use sockudo_ws::{CompressedWebSocketStream, WebSocketStream};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::{TcpListener, TcpStream};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let conn = sea_orm::MockDatabase::new(sea_orm::DatabaseBackend::Postgres).into_connection();
        let state = AppState::new(conn, tx, Default::default());
        let app = Router::new()
            .route("/websocket", any(websocket_handler))
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        tokio::time::timeout(Duration::from_secs(5), async {
            let current = format!(
                "/websocket?encoding=Protobuf&protocol={}",
                websocket::protobuf::PROTOCOL
            );
            let incompatible = "/websocket?encoding=Protobuf&protocol=bitcraft.websocket.v999";
            for (target, encoding, compressed) in [
                ("/websocket", WebsocketEncoding::Json, false),
                ("/websocket?encoding=MessagePack", WebsocketEncoding::MessagePack, true),
                ("/websocket?encoding=Protobuf", WebsocketEncoding::Protobuf, false),
                (current.as_str(), WebsocketEncoding::Protobuf, true),
                (incompatible, WebsocketEncoding::Protobuf, false),
            ] {
                let offer = if compressed {
                    "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n"
                } else {
                    ""
                };
                let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
                stream
                    .write_all(
                        format!(
                            "GET {target} HTTP/1.1\r\nHost: {addr}\r\n\
                             Connection: Upgrade\r\nUpgrade: websocket\r\n\
                             Sec-WebSocket-Version: 13\r\n\
                             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{offer}\r\n"
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();

                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("HTTP/1.1 101 "), "{line}");
                let mut extension = None;
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("sec-websocket-extensions")
                    {
                        extension = Some(value.trim().to_owned());
                    }
                }

                if compressed {
                    let offer = extension.expect("compression should be negotiated");
                    let params = sockudo_ws::deflate::parse_deflate_offer(&offer).unwrap();
                    let deflate = DeflateConfig::from_params(&params).unwrap();
                    let socket =
                        CompressedWebSocketStream::client(stream, Default::default(), deflate);
                    check_round_trip(socket, encoding).await;
                } else {
                    assert!(extension.is_none());
                    let mut socket = WebSocketStream::client(stream, Default::default());
                    if target == incompatible {
                        let Message::Close(Some(reason)) = socket.next().await.unwrap().unwrap() else {
                            panic!("incompatible client received application data");
                        };
                        assert_eq!(reason.code, 4001);
                        assert_eq!(reason.reason, websocket::protobuf::PROTOCOL);
                    } else {
                        check_round_trip(socket, encoding).await;
                    }
                }
            }
        })
        .await
        .expect("WebSocket round trips did not finish");
        server.abort();
    }

    async fn check_round_trip<T>(mut socket: T, encoding: WebsocketEncoding)
    where
        T: futures::Stream<Item = sockudo_ws::Result<Message>>
            + futures::Sink<Message, Error = sockudo_ws::Error>
            + Unpin,
    {
        if encoding == WebsocketEncoding::Protobuf {
            assert!(socket.next().await.unwrap().unwrap().is_binary());
            // Browser command vectors: subscribe, list, unsubscribe, list.
            // A malformed frame must not terminate the receiving task.
            for command in [
                &b"\x0a\x01"[..],
                b"\x0a\x09\x0a\x07test.xx",
                b"\x22\x07test.xx",
                b"\x0a\x09\x0a\x07test.42",
                b"\x12\x00",
                b"\x22\x07test.42",
                b"\x12\x00",
            ] {
                socket.send(Message::Binary(command.into())).await.unwrap();
            }
            for expected in [&b"\x12\x09\x0a\x07test.42"[..], b"\x12\x00"] {
                let frame = socket.next().await.unwrap().unwrap();
                assert!(frame.is_binary());
                assert_eq!(frame.as_bytes(), expected);
            }

            // Exercise both directions above the compression threshold.
            let topic = format!("{}.42", "test".repeat(20));
            let topics = [b"\x55\x0a\x53".as_slice(), topic.as_bytes()].concat();
            let subscribe = [b"\x0a".as_slice(), &topics].concat();
            socket.send(Message::Binary(subscribe.into())).await.unwrap();
            socket.send(Message::Binary(b"\x12\x00".as_slice().into())).await.unwrap();
            let frame = socket.next().await.unwrap().unwrap();
            assert!(frame.is_binary());
            assert_eq!(frame.as_bytes(), [b"\x12".as_slice(), &topics].concat());
            return;
        }
        let decode = |frame| match (frame, encoding) {
            (Message::Text(payload), WebsocketEncoding::Json) => {
                serde_json::from_slice(&payload).unwrap()
            }
            (Message::Binary(payload), WebsocketEncoding::MessagePack) => {
                axum_codec::Codec::from_msgpack(&payload).unwrap().0
            }
            _ => panic!("unexpected frame for the requested encoding"),
        };
        assert!(matches!(
            decode(socket.next().await.unwrap().unwrap()),
            OutboundWebSocketMessages::Message(_)
        ));

        // A new subscriber gets the current status even without a transition.
        socket
            .send(Message::text(r#"{"t":"Subscribe","c":{"topics":["region_status"]}}"#))
            .await
            .unwrap();
        assert!(matches!(
            decode(socket.next().await.unwrap().unwrap()),
            OutboundWebSocketMessages::RegionStatus(status) if status == Default::default()
        ));
        socket
            .send(Message::text(r#"{"t":"Unsubscribe","c":{"topic":"region_status"}}"#))
            .await
            .unwrap();

        // A compressible, scoped topic exercises a compressed request and reply.
        let topic = format!("{}.42", "test".repeat(200));
        socket
            .send(Message::text(
                serde_json::json!({
                    "t": "Subscribe", "c": { "topics": [&topic] }
                })
                .to_string(),
            ))
            .await
            .unwrap();
        socket
            .send(Message::text(r#"{"t":"ListSubscribedTopics"}"#))
            .await
            .unwrap();
        assert!(matches!(
            decode(socket.next().await.unwrap().unwrap()),
            OutboundWebSocketMessages::SubscribedTopics(topics) if topics == [topic]
        ));
    }

    #[tokio::test]
    async fn routing_preserves_overlap_order_global_topics_and_unsubscribe() {
        let clients = ClientsState::new();
        let (tx, rx) = kanal::bounded_async(10);
        let id = "overlap".to_string();
        clients.add_client(id.clone(), tx).await;
        for topic in ["experience:Mining", "experience"] {
            clients.add_topic_to_client(&id, topic, Some(7)).await;
        }
        for xp in [100, 200] {
            let message = OutboundWebSocketMessages::Experience {
                experience: xp,
                level: 1,
                rank: 2,
                skill_name: "Mining".into(),
                user_id: 7,
            };
            clients
                .broadcast_topics(message.topics().unwrap(), message)
                .await;
        }
        for expected in [100, 100, 200, 200] {
            assert!(matches!(
                rx.try_recv().unwrap().unwrap().raw(),
                OutboundWebSocketMessages::Experience { experience, .. } if *experience == expected
            ));
        }
        clients
            .remove_topic_from_client(&id, &"experience".into(), Some(7))
            .await;
        let message = OutboundWebSocketMessages::Experience {
            experience: 300,
            level: 1,
            rank: 2,
            skill_name: "Mining".into(),
            user_id: 7,
        };
        clients
            .broadcast_topics(message.topics().unwrap(), message)
            .await;
        assert!(matches!(
            rx.try_recv().unwrap().unwrap().raw(),
            OutboundWebSocketMessages::Experience {
                experience: 300,
                ..
            }
        ));
        assert!(rx.try_recv().unwrap().is_none());

        let order = entity::auction_listing_state::AuctionListingState {
            entity_id: 77,
            item_id: 9,
            owner_entity_id: 0,
            claim_entity_id: 0,
            item_type: 0,
            price_threshold: 0,
            quantity: 1,
            stored_coins: 0,
            region: 1,
            timestamp: entity::shared::timestamp::Timestamp {
                __timestamp_micros_since_unix_epoch__: chrono::DateTime::from_timestamp_micros(0)
                    .unwrap(),
            },
        };
        // A keyed subscription to this name must not panic or match None.
        clients
            .add_topic_to_client(&id, "insert_sell_order", Some(999))
            .await;
        let message = OutboundWebSocketMessages::InsertSellOrder(order);
        clients
            .broadcast_topics(message.topics().unwrap(), message.clone())
            .await;
        assert!(rx.try_recv().unwrap().is_none());
        clients
            .add_topic_to_client(&id, "insert_sell_order", None)
            .await;
        clients
            .broadcast_topics(message.topics().unwrap(), message.clone())
            .await;
        let received = rx.try_recv().unwrap().unwrap();
        assert!(matches!(
            received.raw(),
            OutboundWebSocketMessages::InsertSellOrder(_)
        ));
        assert!(rx.try_recv().unwrap().is_none());
        assert_eq!(
            axum_codec::Codec(received.raw()).to_msgpack().unwrap(),
            axum_codec::Codec(message).to_msgpack().unwrap()
        );
    }

    #[tokio::test]
    async fn routed_slow_client_does_not_block_healthy_clients() {
        let clients = ClientsState::new();
        let (slow_tx, slow_rx) = kanal::bounded_async(1);
        let (healthy_tx, healthy_rx) = kanal::bounded_async(3);
        for (id, tx) in [("slow", slow_tx), ("healthy", healthy_tx)] {
            clients.add_client(id.into(), tx).await;
            clients
                .add_topic_to_client(&id.into(), "total_experience", Some(7))
                .await;
        }
        for xp in [1, 2] {
            let message = OutboundWebSocketMessages::TotalExperience {
                user_id: 7,
                experience: xp,
                experience_per_hour: 0,
                rank: 1,
            };
            clients
                .broadcast_topics(message.topics().unwrap(), message)
                .await;
        }
        assert!(slow_rx.is_closed());
        assert_eq!(slow_rx.len(), 0);
        for xp in [1, 2] {
            assert!(matches!(
                healthy_rx.try_recv().unwrap().unwrap().raw(),
                OutboundWebSocketMessages::TotalExperience { experience, .. } if *experience == xp
            ));
        }
    }

    #[tokio::test]
    async fn full_client_is_closed_without_blocking_healthy_clients() {
        let (slow_tx, slow_rx) = kanal::bounded_async(WEBSOCKET_CLIENT_QUEUE_CAPACITY);
        let (healthy_tx, healthy_rx) = kanal::bounded_async(WEBSOCKET_CLIENT_QUEUE_CAPACITY);
        let message = OutboundWebSocketMessages::Message("update".to_string());

        let queued = QueuedMessage::from(message.clone());
        for _ in 0..WEBSOCKET_CLIENT_QUEUE_CAPACITY {
            assert!(slow_tx.try_send(queued.clone()).unwrap());
        }
        assert_eq!(slow_tx.len() + websocket::outbound::MAX_BURST, 2_000);

        broadcast_to_clients([&slow_tx, &healthy_tx], message);

        assert!(slow_rx.is_closed());
        assert_eq!(slow_tx.len(), 0, "disconnect must release the backlog");
        assert!(matches!(
            healthy_rx.recv().await.unwrap().raw(),
            OutboundWebSocketMessages::Message(value) if value == "update"
        ));
    }

    #[tokio::test]
    async fn closed_client_does_not_prevent_delivery_and_order_is_preserved() {
        let (closed_tx, closed_rx) = kanal::bounded_async(1);
        closed_rx.close().unwrap();
        let (healthy_tx, healthy_rx) = kanal::bounded_async(2);

        for value in ["first", "second"] {
            broadcast_to_clients(
                [&closed_tx, &healthy_tx],
                OutboundWebSocketMessages::Message(value.to_string()),
            );
        }

        for expected in ["first", "second"] {
            assert!(matches!(
                healthy_rx.recv().await.unwrap().raw(),
                OutboundWebSocketMessages::Message(value) if value == expected
            ));
        }
        assert!(!healthy_rx.is_closed());
    }
}

mod world_map;

pub(crate) type AppRouter = Router<AppState>;

fn create_app(config: &Config, state: AppState, prometheus: PrometheusHandle) -> Router {
    let desc_router = Router::new()
        .route(
            "/buildings/{id}",
            axum_codec::routing::get(buildings::find_claim_description).into(),
        )
        .route(
            "/buildings",
            axum_codec::routing::get(buildings::find_building_descriptions).into(),
        );

    let collector = Collector::default();
    // Call `describe()` method to register help string.
    collector.describe();

    Router::new()
        .route("/websocket", any(websocket_handler))
        .route("/api/bitcraft/region-status", axum::routing::get(websocket::regions::status))
        // .route(
        //     "/locations",
        //     axum_codec::routing::get(locations::list_locations).into(),
        // )
        .route("/items", axum_codec::routing::get(items::list_items).into())
        .merge(player_state::get_routes())
        .merge(claims::get_routes())
        .merge(claim_planner::routes(state.clone(), config.world_map.directory.clone()).with_state(state.conn.clone()))
        .route("/api/bitcraft/claim-plans/{id}/claim-layers", axum::routing::post(claim_planner::import::attach))
        .route("/api/bitcraft/claim-plans/{id}/live/{layer}", axum::routing::get(claim_planner::import::refresh))
        .route("/api/bitcraft/claim-plans/import/{claim}", axum::routing::post(claim_planner::import::create))
        .merge(empires::get_routes())
        .merge(buildings::get_routes())
        .merge(inventory::get_routes())
        .merge(items_and_cargo::get_routes())
        .merge(extraction_recipe_desc::get_routes())
        .merge(leaderboard::get_routes())
        .merge(trading_orders::get_routes())
        .merge(traveler_tasks::get_routes())
        .merge(auction_listing_state::get_routes())
        .merge(houses::get_routes())
        .merge(crafting::get_routes())
        .merge(world_map::routes(config.world_map.directory.clone()))
        .merge(world_map::resources::routes())
        .nest("/desc", desc_router)
        .route(
            "/metrics",
            get(|State(app_state): State<AppState>| async move {
                // Collect before rendering so even the first scrape reports
                // this process, before allocating the response buffers.
                collector.collect();
                #[cfg(target_os = "linux")]
                startup_memory::record_rss_components();
                let encoder = prometheus::TextEncoder::new();

                metrics::gauge!("database_connection_pool_idle")
                    .set(app_state.conn.get_postgres_connection_pool().num_idle() as f64);
                metrics::gauge!("database_connection_pool_total")
                    .set(app_state.conn.get_postgres_connection_pool().size() as f64);

                record_app_state_metrics(&app_state);
                app_state.clients_state.record_queue_metrics().await;

                let metric_families = app_state.metrics_registry.gather();
                let prometheus_body = encoder.encode_to_string(&metric_families).map_err(|err| {
                    error!("Error: {:?}", err);
                    (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
                })?;
                let mut body = prometheus.render();
                body.push('\n');
                body.push_str(&prometheus_body);
                body.push('\n');
                let _ = writeln!(
                    body,
                    "# HELP leaderboard_bucket_count Bucket distribution for leaderboards"
                );
                let _ = writeln!(
                    body,
                    "# TYPE leaderboard_bucket_count gauge"
                );

                let append_bucket_metrics = |output: &mut String,
                                             name: &str,
                                             board: &Leaderboard| {
                    for bucket in board.bucket_distribution() {
                        let _ = writeln!(
                            output,
                            "leaderboard_bucket_count{{leaderboard=\"{name}\",bucket=\"{}\",min_xp=\"{}\",max_xp=\"{}\"}} {}",
                            bucket.bucket,
                            bucket.min_xp,
                            bucket.max_xp,
                            bucket.count
                        );
                    }
                };

                append_bucket_metrics(
                    &mut body,
                    "global_experience",
                    &app_state.ranking_system.global_leaderboard,
                );
                append_bucket_metrics(
                    &mut body,
                    "level",
                    &app_state.ranking_system.level_leaderboard,
                );
                append_bucket_metrics(
                    &mut body,
                    "xp_per_hour",
                    &app_state.ranking_system.xp_per_hour,
                );
                append_bucket_metrics(
                    &mut body,
                    "time_played",
                    &app_state.ranking_system.time_played,
                );
                append_bucket_metrics(
                    &mut body,
                    "time_signed_in",
                    &app_state.ranking_system.time_signed_in,
                );

                for (skill_id, board) in app_state.ranking_system.skill_boards() {
                    append_bucket_metrics(
                        &mut body,
                        &format!("skill_{skill_id}"),
                        &board,
                    );
                }

                Ok::<_, (StatusCode, &'static str)>(body)
            }),
        )
        .layer(CompressionLayer::new())
        .merge(catalog_http::routes(&state))
        .layer(
            CorsLayer::new()
                .allow_origin(
                    config
                        .origins
                        .origin
                        .iter()
                        .map(|origin| origin.parse::<HeaderValue>().unwrap())
                        .collect::<Vec<HeaderValue>>(),
                )
                .allow_headers([axum::http::header::CONTENT_TYPE, axum::http::header::AUTHORIZATION, axum::http::HeaderName::from_static("x-plan-edit-code")])
                .allow_methods(Any),
        )
        .route_layer(middleware::from_fn(track_metrics))
        .with_state(state)
}

fn record_app_state_metrics(app_state: &AppState) {
    app_state.ranking_system.record_memory_metrics();
    app_state.atlas_roads.record_memory_metrics();
    metrics::gauge!("app_state_cache_size", &[("cache", "mobile_entity_state")])
        .set(app_state.mobile_entity_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "player_state")])
        .set(app_state.player_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "claim_member_state")])
        .set(app_state.claim_member_state.len() as f64);
    metrics::gauge!(
        "app_state_cache_size",
        &[("cache", "claim_member_state_total")]
    )
    .set(
        app_state
            .claim_member_state
            .iter()
            .map(|entry| entry.value().len())
            .sum::<usize>() as f64,
    );
    metrics::gauge!(
        "app_state_cache_size",
        &[("cache", "player_to_claim_id_cache")]
    )
    .set(app_state.player_to_claim_id_cache.len() as f64);
    metrics::gauge!(
        "app_state_cache_size",
        &[("cache", "player_to_claim_id_cache_total")]
    )
    .set(
        app_state
            .player_to_claim_id_cache
            .iter()
            .map(|entry| entry.value().len())
            .sum::<usize>() as f64,
    );
    metrics::gauge!("app_state_cache_size", &[("cache", "claim_local_state")])
        .set(app_state.claim_local_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "claim_state")])
        .set(app_state.claim_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "claim_tile_state")])
        .set(app_state.claim_tile_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "player_action_state")])
        .set(app_state.player_action_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "crafting_recipe_desc")])
        .set(app_state.crafting_recipe_desc.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "claim_tech_desc")])
        .set(app_state.claim_tech_desc.len() as f64);
    let descriptions = app_state.catalog.snapshot();
    let metadata = descriptions.metadata();
    metrics::gauge!("app_state_cache_size", &[("cache", "item_tags")])
        .set(metadata.item_tags.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "item_tiers")])
        .set(metadata.item_tiers.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "item_desc")])
        .set(descriptions.items.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "item_list_desc")])
        .set(app_state.item_list_desc.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "skill_desc")])
        .set(app_state.skill_desc.read().len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "cargo_desc")])
        .set(descriptions.cargo.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "cargo_tags")])
        .set(metadata.cargo_tags.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "cargo_tiers")])
        .set(metadata.cargo_tiers.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "building_desc")])
        .set(app_state.building_desc.len() as f64);
    metrics::gauge!(
        "app_state_cache_size",
        &[("cache", "building_nickname_state")]
    )
    .set(app_state.building_nickname_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "action_state")])
        .set(app_state.action_state.len() as f64);
    let action_maps = app_state
        .action_state
        .iter()
        .map(|entry| Arc::clone(entry.value()))
        .collect::<Vec<_>>();
    metrics::gauge!("app_state_cache_size", &[("cache", "action_state_total")]).set(
        action_maps
            .iter()
            .map(|actions| actions.len())
            .sum::<usize>() as f64,
    );
    metrics::gauge!("app_state_cache_size", &[("cache", "location_state")])
        .set(app_state.location_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "connected_user_map")])
        .set(app_state.connected_user_map.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "traveler_task_desc")])
        .set(app_state.traveler_task_desc.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "user_state")])
        .set(app_state.user_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "trade_order_state")])
        .set(app_state.trade_order_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "deployable_state")])
        .set(app_state.deployable_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "buy_order_state")])
        .set(app_state.buy_order_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "sell_order_state")])
        .set(app_state.sell_order_state.len() as f64);
    metrics::gauge!("app_state_cache_size", &[("cache", "npc_desc")])
        .set(app_state.npc_desc.len() as f64);
}

// Axum, workers and SDK callbacks all clone this handle. Share the configuration
// and cache handles as a unit; individual caches still own their own locks.
#[derive(Clone)]
struct AppState(Arc<AppStateData>);

impl std::ops::Deref for AppState {
    type Target = AppStateData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

struct AppStateData {
    shutdown: shutdown::Shutdown,
    tech_tier_research_map: TechTierResearchMap,
    conn: DatabaseConnection,
    tx: websocket::subscriptions::OutboundSender,
    regions: Arc<websocket::regions::Regions>,
    clients_state: Arc<ClientsState>,
    mobile_entity_state: Arc<dashmap::DashMap<u64, entity::mobile_entity_state::Model>>,
    atlas_players: Arc<websocket::atlas_players::AtlasPlayers>,
    resource_updates: Arc<world_map::resource_updates::ResourceUpdates>,
    atlas_roads: Arc<websocket::atlas_roads::AtlasRoads>,
    player_state: Arc<dashmap::DashMap<i64, entity::player_state::Model>>,
    player_stats: Arc<player_state::stats::PlayerStats>,
    player_equipment: Arc<player_state::equipment::PlayerEquipment>,
    player_activity: Arc<player_state::activity::PlayerActivity>,
    claim_member_state: Arc<claims::member_cache::MembersByClaim>,
    player_to_claim_id_cache: Arc<claims::member_cache::ClaimsByPlayer>,
    claim_local_state: Arc<dashmap::DashMap<u64, entity::claim_local_state::Model>>,
    claim_map_cache: Arc<claims::ClaimMapCache>,
    claim_state: Arc<dashmap::DashMap<i64, entity::claim_state::Model>>,
    claim_tile_state: Arc<scc::HashMap<u64, entity::claim_tile_state::Model>>,
    claim_locations: Arc<claims::claim_location::ClaimLocationSubscriptions>,
    player_action_state: Arc<dashmap::DashMap<u64, entity::player_action_state::Model>>,
    crafting_recipe_desc: Arc<dashmap::DashMap<i32, Arc<entity::crafting_recipe::Model>>>,
    claim_tech_desc: Arc<dashmap::DashMap<i32, entity::claim_tech_desc::Model>>,
    catalog: Arc<catalog::Catalog>,
    item_list_desc: dashmap::DashMap<i32, Arc<entity::item_list_desc::Model>>,
    // Small, rarely edited definition table. XP handlers read one coherent set per player.
    skill_desc: Arc<parking_lot::RwLock<skill_descriptions::SkillDefinitions>>,
    building_desc: Arc<dashmap::DashMap<i64, entity::building_desc::Model>>,
    building_nickname_state: Arc<dashmap::DashMap<i64, entity::building_nickname_state::Model>>,
    action_state:
        Arc<dashmap::DashMap<u64, Arc<dashmap::DashMap<u64, entity::action_state::Model>>>>,
    location_state: Arc<dashmap::DashMap<i64, entity::location::Model>>,
    // inventory_state: Arc<dashmap::DashMap<i64, ::entity::inventory::Model>>,
    #[allow(dead_code)]
    connected_user_map: Arc<dashmap::DashMap<String, i64>>,
    traveler_task_desc: Arc<dashmap::DashMap<i32, entity::traveler_task_desc::Model>>,
    user_state: Arc<dashmap::DashMap<Identity, u64>>,
    trade_order_state: Arc<trading_orders::TradeOrderCache>,
    deployable_state: dashmap::DashMap<i64, deployable_state::CachedDeployable>,
    buy_order_state: Arc<auction_listing_state::OrderMap>,
    sell_order_state: Arc<auction_listing_state::OrderMap>,
    npc_desc: Arc<dashmap::DashMap<i32, entity::npc_desc::Model>>,
    metrics_registry: prometheus::Registry,
    ranking_system: Arc<RankingSystem>,
    live_leaderboards: Arc<leaderboard::live::LiveBoards>,
}

impl AppState {
    #[cfg(test)]
    pub(crate) async fn subscribe_test_client(
        &self,
        topics: &[(&str, Option<i64>)],
    ) -> kanal::AsyncReceiver<QueuedMessage> {
        let id = "test-subscriber".to_owned();
        let (tx, rx) = kanal::bounded_async(100);
        self.clients_state.add_client(id.clone(), tx).await;
        for &(topic, topic_id) in topics {
            self.clients_state
                .add_topic_to_client(&id, topic, topic_id)
                .await;
        }
        rx
    }

    #[cfg(test)]
    fn new(
        conn: DatabaseConnection,
        tx: UnboundedSender<OutboundWebSocketMessages>,
        tech_tier_research_map: TechTierResearchMap,
    ) -> Self {
        Self::with_leaderboard_config(
            conn,
            tx,
            tech_tier_research_map,
            Default::default(),
            Default::default(),
        )
    }

    fn with_leaderboard_config(
        conn: DatabaseConnection,
        tx: UnboundedSender<OutboundWebSocketMessages>,
        tech_tier_research_map: TechTierResearchMap,
        leaderboard_config: config::LeaderboardConfig,
        shutdown: shutdown::Shutdown,
    ) -> Self {
        let metrics_registry = prometheus::Registry::new();

        metrics_registry
            .register(Box::new(&*CLIENT_METRICS))
            .unwrap();

        let clients_state = Arc::new(ClientsState::new());
        let tx = websocket::subscriptions::OutboundSender::new(tx, clients_state.interest.clone());
        Self(Arc::new(AppStateData {
            shutdown,
            tech_tier_research_map,
            conn,
            tx,
            metrics_registry,
            regions: Arc::default(),
            player_state: Arc::new(dashmap::DashMap::new()),
            player_stats: Arc::new(player_state::stats::PlayerStats::default()),
            player_equipment: Arc::default(),
            player_activity: Arc::new(player_state::activity::PlayerActivity::default()),
            clients_state,
            mobile_entity_state: Arc::new(dashmap::DashMap::new()),
            atlas_players: Arc::new(websocket::atlas_players::AtlasPlayers::default()),
            resource_updates: Arc::default(),
            atlas_roads: Arc::new(websocket::atlas_roads::AtlasRoads::default()),
            claim_member_state: Arc::new(dashmap::DashMap::new()),
            player_to_claim_id_cache: Arc::new(dashmap::DashMap::new()),
            claim_local_state: Arc::new(dashmap::DashMap::new()),
            claim_map_cache: Arc::default(),
            claim_tile_state: Arc::new(scc::HashMap::new()),
            claim_locations: Arc::new(claims::claim_location::ClaimLocationSubscriptions::default()),
            claim_state: Arc::new(dashmap::DashMap::new()),
            player_action_state: Arc::new(dashmap::DashMap::new()),
            crafting_recipe_desc: Arc::new(dashmap::DashMap::new()),
            claim_tech_desc: Arc::new(dashmap::DashMap::new()),
            catalog: Arc::default(),
            item_list_desc: dashmap::DashMap::new(),
            skill_desc: Arc::default(),
            building_desc: Arc::new(dashmap::DashMap::new()),
            building_nickname_state: Arc::new(dashmap::DashMap::new()),
            action_state: Arc::new(dashmap::DashMap::new()),
            location_state: Arc::new(dashmap::DashMap::new()),
            // inventory_state: Arc::new(dashmap::DashMap::new()),
            connected_user_map: Arc::new(dashmap::DashMap::new()),
            traveler_task_desc: Arc::new(dashmap::DashMap::new()),
            trade_order_state: Arc::default(),
            buy_order_state: Arc::new(auction_listing_state::OrderMap::new()),
            sell_order_state: Arc::new(auction_listing_state::OrderMap::new()),
            user_state: Arc::new(dashmap::DashMap::new()),
            deployable_state: dashmap::DashMap::new(),
            npc_desc: Arc::new(dashmap::DashMap::new()),
            ranking_system: Arc::new(RankingSystem::with_bucket_config(leaderboard_config)),
            live_leaderboards: Arc::new(leaderboard::live::LiveBoards::default()),
        }))
    }

    async fn fill_state_from_db(
        &self,
        memory: Option<&startup_memory::StartupMemory>,
    ) -> anyhow::Result<()> {
        if let Some(memory) = memory {
            memory.snapshot("fill_state_begin");
        }
        use state_loading::stream_into;
        // Deserializing recipe and item JSON can monopolize the task polling
        // the other startup streams. Run those two CPU-heavy loads separately.
        // Cancelling startup also cancels both readers.
        use tokio_util::task::AbortOnDropHandle;
        let conn = self.conn.clone();
        let items = AbortOnDropHandle::new(tokio::spawn(async move {
            let mut rows = catalog::Rows::new();
            stream_into(::entity::item_desc::Entity::find(), &conn, |value| {
                rows.insert(value.id, Arc::new(value));
            })
            .await?;
            Ok::<_, anyhow::Error>(rows)
        }));
        let conn = self.conn.clone();
        let recipes = self.crafting_recipe_desc.clone();
        let recipes = AbortOnDropHandle::new(tokio::spawn(async move {
            stream_into(::entity::crafting_recipe::Entity::find(), &conn, |value| {
                recipes.insert(value.id, Arc::new(value));
            })
            .await
        }));
        let mut cargo = catalog::Rows::new();
        let (_, items, ..) = tokio::try_join!(
            self.load_rankings(memory),
            async { items.await? },
            async { recipes.await? },
            stream_into(::entity::cargo_desc::Entity::find(), &self.conn, |value| {
                cargo.insert(value.id, Arc::new(value));
            }),
            stream_into(
                ::entity::claim_local_state::Entity::find(),
                &self.conn,
                |value| {
                    self.claim_local_state.insert(value.entity_id as u64, value);
                }
            ),
            stream_into(::entity::claim_state::Entity::find(), &self.conn, |value| {
                self.claim_state.insert(value.entity_id, value);
            }),
            stream_into(
                ::entity::claim_member_state::Entity::find(),
                &self.conn,
                |value| self.add_claim_member(value)
            ),
            stream_into(
                ::entity::claim_tech_desc::Entity::find(),
                &self.conn,
                |value| {
                    self.claim_tech_desc.insert(value.id, value);
                }
            ),
            stream_into(
                ::entity::building_desc::Entity::find(),
                &self.conn,
                |value| {
                    self.building_desc.insert(value.id, value);
                }
            ),
            stream_into(
                ::entity::building_nickname_state::Entity::find(),
                &self.conn,
                |value| {
                    self.building_nickname_state.insert(value.entity_id, value);
                }
            ),
            stream_into(
                ::entity::item_list_desc::Entity::find(),
                &self.conn,
                |value| {
                    self.item_list_desc.insert(value.id, Arc::new(value));
                }
            ),
        )?;

        self.catalog.replace(items, cargo);

        if let Some(memory) = memory {
            let descriptions = self.catalog.snapshot();
            memory.snapshot("parallel_cache_loads_complete");
            eprintln!(
                "startup_cache_counts items={} cargo={} claims={} skills={} buildings={} building_nicknames={} recipes={} item_lists={} players={}",
                descriptions.items.len(),
                descriptions.cargo.len(),
                self.claim_local_state.len(),
                self.skill_desc.read().len(),
                self.building_desc.len(),
                self.building_nickname_state.len(),
                self.crafting_recipe_desc.len(),
                self.item_list_desc.len(),
                self.player_state.len()
            );
        }

        Ok(())
    }

    // Only player sign-in time and skill categories are prerequisites for
    // XP. Other caches can continue loading while the ranking stream runs.
    async fn load_rankings(
        &self,
        memory: Option<&startup_memory::StartupMemory>,
    ) -> anyhow::Result<()> {
        use state_loading::stream_into;
        tokio::try_join!(
            async {
                // Reserve before any ranking ingestion. Experience-only or
                // newly added players can still grow the allocation.
                let player_count = ::entity::player_state::Entity::find()
                    .count(&self.conn)
                    .await?;
                self.ranking_system
                    .reserve_player_capacity(usize::try_from(player_count)?);
                if let Some(memory) = memory {
                    memory.snapshot("ranking_capacity_reserved");
                    eprintln!("startup_ranking_capacity player_hint={player_count}");
                }
                stream_into(
                    ::entity::player_state::Entity::find(),
                    &self.conn,
                    |value| {
                        self.ranking_system
                            .time_played
                            .update(value.entity_id, i64::from(value.time_played));
                        self.ranking_system
                            .time_signed_in
                            .update(value.entity_id, i64::from(value.time_signed_in));
                        self.player_state.insert(value.entity_id, value);
                    },
                )
                .await
            },
            stream_into(::entity::skill_desc::Entity::find(), &self.conn, |value| {
                self.skill_desc.write().insert(value.id, value);
            }),
        )?;

        // Skills are loaded before subscriptions start. Resolve the category
        // and board once per skill rather than taking two locks per score.
        let skills: HashMap<_, _, foldhash::fast::RandomState> = self
            .skill_desc
            .read()
            .values()
            .map(|skill| {
                let board = (skill.skill_category != 0)
                    .then(|| self.ranking_system.ensure_skill_leaderboard(skill.id));
                (skill.id, (skill.skill_category, board))
            })
            .collect();

        if let Some(memory) = memory {
            memory.snapshot("experience_query_begin");
        }
        // Stream one player's scores at a time. Both arrays have the same
        // unique order even when the planner doesn't use the primary index.
        let mut items = sea_orm::sqlx::query_as::<_, (i64, Vec<i32>, Vec<i32>)>(
            "SELECT entity_id, array_agg(skill_id ORDER BY skill_id),
                    array_agg(experience ORDER BY skill_id)
             FROM experience_state WHERE entity_id <> ALL($1::bigint[])
             GROUP BY entity_id ORDER BY entity_id",
        )
        .bind(EXCLUDED_USERS_FROM_LEADERBOARD.as_slice())
        .fetch(self.conn.get_postgres_connection_pool());

        if let Some(memory) = memory {
            memory.snapshot("experience_stream_opened");
        }
        let mut experience_rows = 0usize;
        while let Some((player_id, ids, scores)) = items.try_next().await? {
            experience_rows += ids.len();
            let mut player = None;
            let mut total_xp = 0i64;
            let mut total_level = 0i64;
            let mut profession_xp = 0i64;
            let mut adventure_xp = 0i64;
            for (skill_id, score) in ids.into_iter().zip(scores) {
                let Some((category, board)) = skills.get(&i64::from(skill_id)) else {
                    tracing::error!(skill_id, "This should never happen");
                    continue;
                };
                let Some(board) = board else { continue };
                let experience = i64::from(score);
                total_xp += experience;
                total_level += i64::from(experience_to_level(experience));
                match category {
                    1 => profession_xp += experience,
                    2 => adventure_xp += experience,
                    _ => {}
                }
                let player = player.get_or_insert_with(|| {
                    self.ranking_system
                        .global_leaderboard
                        .resolve_player(player_id)
                });
                board.update_resolved(player, experience);
            }
            let Some(player) = player else { continue };
            let ranking = &self.ranking_system;
            ranking
                .global_leaderboard
                .update_resolved(&player, total_xp);
            ranking
                .level_leaderboard
                .update_resolved(&player, total_level);
            ranking
                .profession_leaderboard
                .update_resolved(&player, profession_xp);
            ranking
                .adventure_leaderboard
                .update_resolved(&player, adventure_xp);
            let xp_per_hour = self
                .player_state
                .get(&player_id)
                .filter(|player| player.time_signed_in >= 3600)
                .map_or(0, |player| {
                    total_xp / (i64::from(player.time_signed_in) / 3600)
                });
            ranking.xp_per_hour.update_resolved(&player, xp_per_hour);
        }
        drop(items);
        if let Some(memory) = memory {
            memory.snapshot("experience_stream_processed_and_dropped");
            eprintln!("startup_experience rows={experience_rows}");
        }
        Ok(())
    }

    fn add_claim_member(&self, claim_member_state: entity::claim_member_state::Model) {
        claims::member_cache::insert(
            &self.claim_member_state,
            &self.player_to_claim_id_cache,
            claim_member_state,
        );
    }

    fn remove_claim_member(&self, claim_member_state: entity::claim_member_state::Model) {
        claims::member_cache::remove(
            &self.claim_member_state,
            &self.player_to_claim_id_cache,
            &claim_member_state,
        );
    }
}

#[derive(Deserialize, Copy, Clone, Eq, PartialEq)]
enum WebsocketEncoding {
    Json,
    MessagePack,
    Protobuf,
}

impl WebsocketEncoding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::MessagePack => "messagepack",
            Self::Protobuf => "protobuf",
        }
    }
}

type WebsocketClient = (
    AsyncSender<QueuedMessage>,
    HashMap<String, HashSet<i64>>,
    HashSet<String>,
);

struct ClientsState {
    clients: Arc<RwLock<HashMap<String, WebsocketClient>>>,
    interest: Arc<websocket::subscriptions::SubscriptionInterest>,
}

impl ClientsState {
    async fn record_queue_metrics(&self) {
        let (mut queued, mut largest, mut subscriptions) = (0_usize, 0_usize, 0_usize);
        {
            let clients = self.clients.read().await;
            for (sender, keyed, global) in clients.values() {
                let depth = sender.len();
                queued += depth;
                largest = largest.max(depth);
                subscriptions += global.len() + keyed.values().map(HashSet::len).sum::<usize>();
            }
        }
        metrics::gauge!("websocket_client_queue_messages").set(queued as f64);
        metrics::gauge!("websocket_largest_client_queue_messages").set(largest as f64);
        metrics::gauge!("websocket_client_subscriptions").set(subscriptions as f64);
    }

    fn new() -> Self {
        Self {
            clients: Arc::new(RwLock::new(HashMap::new())),
            interest: Arc::new(Default::default()),
        }
    }

    pub(crate) async fn add_client(&self, id: String, tx: AsyncSender<QueuedMessage>) {
        let mut clients = self.clients.write().await;
        if let Some(previous) = clients.insert(id, (tx, HashMap::new(), HashSet::new())) {
            self.remove_interest(&previous);
        } else {
            metrics::gauge!("websocket_clients_connected_total").increment(1);
        }
    }

    pub(crate) async fn remove_client(&self, id: &String) {
        let mut clients = self.clients.write().await;
        if let Some(client) = clients.remove(id) {
            self.remove_interest(&client);
            metrics::gauge!("websocket_clients_connected_total").decrement(1);
        }
    }

    fn remove_interest(&self, client: &WebsocketClient) {
        for (topic, ids) in &client.1 {
            for &id in ids {
                self.interest.remove(topic, Some(id));
            }
        }
        for topic in &client.2 {
            self.interest.remove(topic, None);
        }
    }

    async fn has_keyed_topic(&self, id: &str, topic: &str, key: i64) -> bool {
        self.clients
            .read()
            .await
            .get(id)
            .and_then(|client| client.1.get(topic))
            .is_some_and(|keys| keys.contains(&key))
    }

    pub(crate) async fn get_topics_for_client(&self, id: &String) -> Option<Vec<String>> {
        let clients = self.clients.read().await;
        if let Some(client) = clients.get(id) {
            return Some(
                client
                    .1
                    .iter()
                    .flat_map(|(topic, ids)| {
                        ids.iter()
                            .map(|id| format!("{topic}.{id:?}"))
                            .collect::<Vec<String>>()
                    })
                    .collect::<Vec<String>>(),
            );
        }

        None
    }

    pub(crate) async fn add_topic_to_client(
        &self,
        id: &String,
        topic: &str,
        topic_id: Option<i64>,
    ) {
        let mut clients = self.clients.write().await;
        if let Some(client) = clients.get_mut(id) {
            let added = if let Some(topic_id) = topic_id {
                client
                    .1
                    .entry(topic.to_owned())
                    .or_default()
                    .insert(topic_id)
            } else {
                client.2.insert(topic.to_owned())
            };
            if added {
                self.interest.add(topic, topic_id);
            }
        }
    }

    pub(crate) async fn remove_topic_from_client(
        &self,
        id: &String,
        topic: &String,
        topic_id: Option<i64>,
    ) {
        let mut clients = self.clients.write().await;
        if let Some(client) = clients.get_mut(id) {
            let removed = match topic_id {
                None => client.2.remove(topic),
                Some(id) => {
                    let removed = client.1.get_mut(topic).is_some_and(|ids| ids.remove(&id));
                    if client.1.get(topic).is_some_and(HashSet::is_empty) {
                        client.1.remove(topic);
                    }
                    removed
                }
            };
            if removed {
                self.interest.remove(topic, topic_id);
            }
        }
    }

    async fn broadcast_topics(
        &self,
        topics: crate::websocket::BroadcastTopics,
        message: OutboundWebSocketMessages,
    ) {
        // No awaits while holding this guard. Preserve topic order and existing
        // duplicate deliveries for clients subscribed to multiple matching topics.
        let clients = self.clients.read().await;
        let senders = topics.into_iter().flat_map(|(topic, topic_id)| {
            clients
                .values()
                .filter_map(move |(tx, subscriptions, global)| {
                    let matches = match topic_id {
                        None => global.contains(topic.as_ref()),
                        Some(id) => subscriptions
                            .get(topic.as_ref())
                            .is_some_and(|ids| ids.contains(&id)),
                    };
                    matches.then_some(tx)
                })
        });
        broadcast_to_clients(senders, message);
    }
}

#[derive(Deserialize)]
struct Params {
    page: Option<u64>,
    per_page: Option<u64>,
    search: Option<String>,
}

fn setup_metrics_recorder() -> PrometheusHandle {
    const EXPONENTIAL_SECONDS: &[f64] = &[
        0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ];

    const EXPONENTIAL_SECONDS_INITIAL_SUBSCRIPTION: &[f64] = &[
        0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 100.0, 500.0, 1000.0,
    ];

    const EXPONENTIAL_SECONDS_TRANSACTION_UPDATE: &[f64] = &[
        0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
    ];

    metrics::describe_counter!(
        "worker_queue_received_total",
        "This shows how many events a worker got"
    );

    let handle = PrometheusBuilder::new()
        .set_buckets_for_metric(
            Matcher::Full("http_requests_duration_seconds".to_string()),
            EXPONENTIAL_SECONDS,
        )
        .unwrap()
        .set_buckets_for_metric(
            Matcher::Full("database_query_duration_seconds".to_string()),
            EXPONENTIAL_SECONDS,
        )
        .unwrap()
        .set_buckets_for_metric(
            Matcher::Full(
                "bitraft_event_handler_initial_subscription_duration_seconds".to_string(),
            ),
            EXPONENTIAL_SECONDS_INITIAL_SUBSCRIPTION,
        )
        .unwrap()
        .set_buckets_for_metric(
            Matcher::Full("bitraft_event_handler_transaction_update_duration_seconds".to_string()),
            EXPONENTIAL_SECONDS_TRANSACTION_UPDATE,
        )
        .unwrap()
        .install_recorder()
        .unwrap();
    websocket::outbound::describe_metrics();
    handle
}

async fn track_metrics(req: Request, next: Next) -> impl IntoResponse {
    let start = Instant::now();
    let path = if let Some(matched_path) = req.extensions().get::<MatchedPath>() {
        matched_path.as_str().to_owned()
    } else {
        req.uri().path().to_owned()
    };
    let method = req.method().clone();

    let response = next.run(req).await;

    let latency = start.elapsed().as_secs_f64();
    let status = response.status().as_u16().to_string();

    let labels = [
        ("method", method.to_string()),
        ("path", path),
        ("status", status),
    ];

    metrics::counter!("http_requests_total", &labels).increment(1);
    metrics::histogram!("http_requests_duration_seconds", &labels).record(latency);

    response
}

#[derive(Parser, Debug)]
#[command(version, author)]
pub struct Cli {
    #[arg(global = true, short = 'u', long, help = "Database URL")]
    database_url: Option<String>,

    #[arg(global = true, short = 'c', long, help = "Config path")]
    config_path: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, PartialEq, Eq, Debug)]
pub enum Commands {
    #[command(about = "Fetch Overworld terrain from SpacetimeDB and build the map tile cache")]
    GenerateWorldMap,
    #[command(
        about = "Measure database state initialization, then exit (no migrations or services)"
    )]
    ProfileInit {
        #[arg(
            long,
            default_value_t = 5,
            help = "Seconds to observe RSS after loading; not a ranking-publication barrier"
        )]
        settle_seconds: u64,
    },
    #[command(about = "Migration related commands", display_order = 20)]
    Migrate {
        #[arg(
            global = true,
            short = 'd',
            long,
            env = "MIGRATION_DIR",
            help = "Migration script directory.
If your migrations are in their own crate,
you can provide the root of that crate.
If your migrations are in a submodule of your app,
you should provide the directory of that submodule.",
            default_value = "./migration"
        )]
        migration_dir: String,

        #[command(subcommand)]
        command: Option<sea_orm_cli::MigrateSubcommands>,
    },
    Serve {
        #[arg(long, short = 'p', help = "Port to listen on")]
        port: Option<u16>,

        #[arg(long, short = 'H', help = "Host to listen on")]
        host: Option<String>,

        #[arg(long, help = "Storage path")]
        storage_path: Option<String>,

        #[arg(long, help = "Live updates")]
        live_updates_ws: Option<bool>,
        #[arg(
            long,
            help = "Request graceful shutdown after N seconds of serve startup (360 = six minutes)"
        )]
        shutdown_after_seconds: Option<u64>,
    },
    PrintConfig {
        #[arg(long, help = "Format to print the config", default_value = "json", value_parser = ["yml","yaml","json","toml"])]
        format: String,

        #[arg(long, help = "Show only default config", default_value_t = false)]
        show_default: bool,
    },
}

pub async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let mut cli_config_parameters = crate::config::CliConfigParameters::default();

    if let Some(db_url) = cli.database_url {
        cli_config_parameters.database_url = Some(db_url);
    }

    if let Some(config_path) = cli.config_path {
        cli_config_parameters.config_path = Some(config_path);
    }

    match &cli.command {
        Commands::ProfileInit { .. } => {}
        Commands::GenerateWorldMap => {}
        Commands::Migrate { .. } => {}
        Commands::PrintConfig { .. } => {}
        Commands::Serve {
            port,
            host,
            storage_path,
            live_updates_ws,
            shutdown_after_seconds,
        } => {
            cli_config_parameters.host = host.clone();
            cli_config_parameters.port = *port;
            cli_config_parameters.storage_path = storage_path.clone();
            cli_config_parameters.live_updates_ws = *live_updates_ws;
            cli_config_parameters.shutdown_after_seconds = *shutdown_after_seconds;
        }
    }

    dotenvy::dotenv().ok();
    let config: Config = Config::new(Some(cli_config_parameters))?;

    let _tracing_guard = setup_tracing(&config);

    match cli.command {
        Commands::GenerateWorldMap => world_map::generate(&config).await?,
        Commands::ProfileInit { settle_seconds } => {
            let memory = startup_memory::StartupMemory::new();
            memory.snapshot("before_database_connection");
            let database_connection = create_db_connection(&config).await?;
            memory.snapshot("database_connected");
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<OutboundWebSocketMessages>();
            let state = AppState::with_leaderboard_config(
                database_connection,
                tx,
                config.tech_tier_research_map.clone(),
                config.leaderboard.clone(),
                Default::default(),
            );
            memory.snapshot("empty_app_state");
            state.fill_state_from_db(Some(&memory)).await?;
            memory.snapshot("fill_state_returned");
            for _ in 0..settle_seconds {
                tokio::time::sleep(Duration::from_secs(1)).await;
                memory.snapshot("settling");
            }
            memory.snapshot("final_state_retained");
            state.ranking_system.print_startup_memory_stats();
            // Keep the caches alive through the final measurement, but do not
            // start HTTP, SpacetimeDB, broadcaster, or metrics background tasks.
            drop(state);
        }
        Commands::Migrate {
            command,
            migration_dir,
        } => {
            let database_connection = create_db_connection(&config).await?;

            match command {
                Some(MigrateSubcommands::Fresh) => Migrator::fresh(&database_connection)
                    .await
                    .unwrap_or_else(handle_error),
                Some(MigrateSubcommands::Refresh) => Migrator::refresh(&database_connection)
                    .await
                    .unwrap_or_else(handle_error),
                Some(MigrateSubcommands::Reset) => Migrator::reset(&database_connection)
                    .await
                    .unwrap_or_else(handle_error),
                Some(MigrateSubcommands::Status) => Migrator::status(&database_connection)
                    .await
                    .unwrap_or_else(handle_error),
                Some(MigrateSubcommands::Up { num }) => Migrator::up(&database_connection, num)
                    .await
                    .unwrap_or_else(handle_error),
                Some(MigrateSubcommands::Down { num }) => {
                    Migrator::down(&database_connection, Some(num))
                        .await
                        .unwrap_or_else(handle_error)
                }
                Some(MigrateSubcommands::Init) => {
                    sea_orm_cli::run_migrate_init(&migration_dir).unwrap_or_else(handle_error)
                }
                Some(MigrateSubcommands::Generate {
                    migration_name,
                    universal_time: _,
                    local_time,
                }) => {
                    sea_orm_cli::run_migrate_generate(&migration_dir, &migration_name, !local_time)
                        .unwrap_or_else(handle_error)
                }
                _ => Migrator::up(&database_connection, None)
                    .await
                    .unwrap_or_else(handle_error),
            };
        }
        Commands::Serve { .. } => {
            let database_connection = create_db_connection(&config).await?;

            start(database_connection, config).await?;
        }
        Commands::PrintConfig {
            format,
            show_default,
        } => {
            let config = if show_default {
                Config::default()
            } else {
                config
            };

            match format.as_str() {
                "yml" => {
                    println!("{:}", serde_yml::to_string(&config)?);
                }
                "yaml" => {
                    println!("{:}", serde_yml::to_string(&config)?);
                }
                "json" => {
                    println!("{:}", serde_json::to_string_pretty(&config)?);
                }
                "toml" => {
                    println!("{:}", toml::to_string_pretty(&config)?)
                }
                _ => {
                    error!("Unknown format: {format}");
                    exit(1);
                }
            }
        }
    };

    Ok(())
}

fn setup_tracing(cfg: &Config) -> tracing_appender::non_blocking::WorkerGuard {
    let filter_directive = std::env::var("RUST_LOG").unwrap_or_else(|e| {
        if let std::env::VarError::NotUnicode(_) = e {
            eprintln!("RUST_LOG is not unicode");
        };

        let log_level = &cfg.log_level;

        const CRATE_NAME: &str = env!("CARGO_CRATE_NAME");
        println!("RUST_LOG={log_level} CRATE_NAME={CRATE_NAME}");

        format!("{CRATE_NAME}={log_level},axum={log_level},spacetimedb_sdk={log_level},sea_orm_migration::migrator={log_level},tungstenite=warn",)
        // format!("{CRATE_NAME}={log_level},axum={log_level}",)
    });

    let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(8_192)
        .lossy(false)
        .finish(std::io::stdout());

    match cfg.log_type {
        config::LogType::Default => {
            let stdout_layer = tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_file(true)
                .with_line_number(true);

            tracing_subscriber::Registry::default()
                .with(stdout_layer)
                .with(tracing_subscriber::EnvFilter::new(filter_directive))
                .init()
        }
        config::LogType::Json => {
            let fmt = tracing_subscriber::fmt::format()
                .json()
                .flatten_event(true)
                .with_file(true)
                .with_line_number(true);
            let json_fields = tracing_subscriber::fmt::format::JsonFields::new();

            let stdout_layer = tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .event_format(fmt)
                .fmt_fields(json_fields);

            tracing_subscriber::Registry::default()
                .with(stdout_layer)
                .with(tracing_subscriber::EnvFilter::new(filter_directive))
                .init()
        }
        config::LogType::Pretty => {
            let fmt = tracing_subscriber::fmt::format()
                .pretty()
                .with_file(true)
                .with_line_number(true);
            let json_fields = tracing_subscriber::fmt::format::JsonFields::new();

            let stdout_layer = tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .event_format(fmt)
                .fmt_fields(json_fields);

            tracing_subscriber::Registry::default()
                .with(stdout_layer)
                .with(tracing_subscriber::EnvFilter::new(filter_directive))
                .init()
        }
    };

    guard
}

fn handle_error<E>(error: E)
where
    E: Display,
{
    eprintln!("{error}");
    exit(1);
}
