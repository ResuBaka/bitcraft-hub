//! Invalidations contain bounds and types, never individual resource nodes.
use super::RegionFilter;
use crate::{AppState, Message, WEBSOCKET_CLIENT_WRITE_TIMEOUT, WebSocket};
use entity::shared::Region;
use futures::{SinkExt, StreamExt};
use sea_orm::sqlx::postgres::PgListener;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::Duration};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

pub(super) const CHANNEL: &str = "atlas_resource_changed";
const MAX_TYPES: usize = 128;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Area(pub i32, pub i32, pub i32, pub i32); // min X/Z, max X/Z

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Change {
    region: Region,
    // Null denotes a whole-region invalidation (e.g. an initial snapshot).
    areas: Option<HashMap<i32, Area>>,
}

impl Change {
    pub(super) fn new(region: Region) -> Self {
        Self {
            region,
            areas: Some(HashMap::new()),
        }
    }

    pub(super) fn whole(region: Region) -> Self {
        Self {
            region,
            areas: None,
        }
    }

    pub(super) fn add_point(&mut self, id: i32, x: i32, z: i32) {
        self.add_area(id, Area(x, z, x, z));
    }

    fn add_area(&mut self, id: i32, area: Area) {
        let Some(areas) = &mut self.areas else { return };
        areas
            .entry(id)
            .and_modify(|current| {
                current.0 = current.0.min(area.0);
                current.1 = current.1.min(area.1);
                current.2 = current.2.max(area.2);
                current.3 = current.3.max(area.3);
            })
            .or_insert(area);
        if areas.len() > MAX_TYPES {
            self.areas = None;
        }
    }

    fn merge(&mut self, other: Change) {
        match other.areas {
            Some(areas) => {
                for (id, area) in areas {
                    self.add_area(id, area);
                }
            }
            None => self.areas = None,
        }
    }

    pub(super) fn payload(&self) -> anyhow::Result<Option<String>> {
        if self.areas.as_ref().is_some_and(HashMap::is_empty) {
            return Ok(None);
        }
        Ok(Some(serde_json::to_string(self)?))
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Update<'a> {
    Reset,
    Changed { changes: Vec<&'a Change> },
}

pub(crate) struct ResourceUpdates(broadcast::Sender<Option<Vec<Change>>>);

impl Default for ResourceUpdates {
    fn default() -> Self {
        Self(broadcast::channel(16).0)
    }
}

pub(crate) fn start(state: &AppState) {
    let pool = state.conn.get_postgres_connection_pool().clone();
    let tx = state.resource_updates.0.clone();
    let stop = state.shutdown.stop.clone();
    state.shutdown.spawn_connection(async move {
        stop.run_until_cancelled(async {
            loop {
                let listen = async {
                    let mut listener = PgListener::connect_with(&pool).await?;
                    listener.listen(CHANNEL).await?;
                    let _ = tx.send(None);
                    let mut changes: HashMap<Region, Change> = HashMap::new();
                    let mut tick = tokio::time::interval(Duration::from_millis(500));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = tick.tick() => {
                                if !changes.is_empty() {
                                    let _ = tx.send(Some(changes.drain().map(|(_, change)| change).collect()));
                                }
                            }
                            notice = listener.try_recv() => match notice? {
                                Some(notice) => {
                                    if let Ok(change) = serde_json::from_str::<Change>(notice.payload()) {
                                        changes.entry(change.region).or_insert_with(|| Change::new(change.region)).merge(change);
                                    }
                                }
                                None => return Ok::<(), sea_orm::sqlx::Error>(()),
                            }
                        }
                    }
                };
                if let Err(error) = listen.await {
                    tracing::warn!(%error, "Atlas resource notifications disconnected");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }).await;
    });
}

impl ResourceUpdates {
    pub(crate) async fn serve(
        &self,
        socket: WebSocket,
        stop: CancellationToken,
        filter: RegionFilter,
    ) {
        let (mut writer, mut reader) = StreamExt::split(socket);
        let mut updates = self.0.subscribe();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
        // Refresh once at connect, including after a browser reconnect.
        let mut next = Message::Text(r#"{"type":"reset"}"#.into());
        loop {
            if !matches!(
                tokio::time::timeout(WEBSOCKET_CLIENT_WRITE_TIMEOUT, writer.send(next)).await,
                Ok(Ok(()))
            ) {
                break;
            }
            next = loop {
                let update = tokio::select! {
                    _ = stop.cancelled() => return,
                    incoming = reader.next() => match incoming {
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                        _ => continue,
                    },
                    _ = heartbeat.tick() => break Message::Ping(Vec::new().into()),
                    event = updates.recv() => match event {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(_)) => None,
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
                };
                let message = match &update {
                    Some(updates) => {
                        let changes: Vec<_> = updates
                            .iter()
                            .filter(|change| filter.includes(change.region))
                            .collect();
                        if changes.is_empty() {
                            continue;
                        }
                        Update::Changed { changes }
                    }
                    None => Update::Reset,
                };
                break Message::Text(
                    serde_json::to_string(&message)
                        .expect("serializable resource update")
                        .into(),
                );
            };
        }
    }
}
