//! Dropping an inbox cancels even a pending handshake or reconnect delay.
use crate::api::{Activity, Craft, Stats};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use rune::Waker;
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const SCOPED: [&str; 7] = [
    "player_location",
    "player_stats",
    "player_activity",
    "player_presence",
    "player_crafting",
    "player_craft_progress",
    "player_passive_craft",
];
const GLOBAL: [&str; 3] = ["player_stats", "player_activity", "player_crafting"];

#[derive(Clone, Debug, Deserialize)]
pub struct Progress {
    player_id: String,
    pub craft_id: String,
    progress: i64,
    lock_expiration: DateTime<Utc>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Passive {
    player_id: String,
    pub craft_id: String,
    status: String,
    timestamp: DateTime<Utc>,
}
#[derive(Clone, Debug)]
pub enum Patch {
    Active(Progress),
    Passive(Passive),
}
impl Patch {
    fn key(&self) -> (bool, &str) {
        match self {
            Self::Active(p) => (true, &p.craft_id),
            Self::Passive(p) => (false, &p.craft_id),
        }
    }
    pub fn apply(&self, crafts: &mut [Craft]) -> bool {
        let (active, id) = self.key();
        let kind = if active { "Active" } else { "Passive" };
        let Some(c) = crafts.iter_mut().find(|c| c.id == id && c.kind == kind) else {
            return false;
        };
        match self {
            Self::Active(p) => {
                c.progress = Some(p.progress);
                c.timestamp = Some(p.lock_expiration);
                c.status = match c.progress_total {
                    None => "Unknown",
                    Some(total) if p.progress >= total => "Complete",
                    Some(_) => "Active", // the view also checks lock expiration
                }
                .into();
            }
            Self::Passive(p) => {
                c.status.clone_from(&p.status);
                c.timestamp = Some(p.timestamp);
            }
        }
        true
    }
}

pub enum Update {
    Live,
    Retrying,
    Refresh,
    Stats(Stats),
    Activity(Activity),
    Walking(Option<bool>),
    Presence(bool),
    Health(Option<i32>),
    Craft(Patch),
}

// Replay changes received during a snapshot fetch so its older values can't
// overwrite them. Progress/status messages are absolute, not additive.
#[derive(Default)]
pub struct DuringFetch {
    pub stats: Option<Stats>,
    pub activity: Option<Activity>,
    pub walking: Option<Option<bool>>,
    pub presence: Option<bool>,
    patches: CraftPatches,
    pub refresh_again: bool,
}
impl DuringFetch {
    pub fn record(&mut self, patch: Patch) {
        self.patches.record(patch);
    }
    pub fn finish(self, d: &mut crate::api::Dashboard) -> bool {
        if let Some(s) = self.stats {
            d.stats = Ok(s);
        }
        if let Some(a) = self.activity {
            d.activity = Ok(a);
        }
        if let Ok(a) = &mut d.activity {
            if let Some(w) = self.walking {
                a.walking = w;
            }
            if let Some(p) = self.presence {
                a.signed_in = p;
            }
        }
        self.patches.replay(&mut d.crafts) || self.refresh_again
    }
}
#[derive(Default)]
pub struct CraftPatches(HashMap<(bool, String), Patch>);
impl CraftPatches {
    pub fn record(&mut self, patch: Patch) {
        let (active, id) = patch.key();
        self.0.insert((active, id.to_owned()), patch);
    }
    pub fn replay(self, crafts: &mut crate::api::Reply<Vec<Craft>>) -> bool {
        let mut missing = false;
        for p in self.0.into_values() {
            missing |= !crafts.as_mut().is_ok_and(|cs| p.apply(cs));
        }
        missing
    }
}

#[derive(Deserialize)]
#[serde(tag = "t", content = "c")]
enum Wire {
    SubscribedTopics(Vec<String>),
    PlayerStatsChanged {
        player_id: Option<String>,
        stats: Option<Stats>,
    },
    PlayerActivityChanged {
        player_id: Option<String>,
        activity: Option<Activity>,
    },
    PlayerCraftingChanged {
        player_id: Option<String>,
    },
    PlayerPresenceChanged {
        player_id: String,
        signed_in: bool,
    },
    PlayerLocation {
        entity_id: u64,
        location: Option<Location>,
    },
    ResourceHealthChanged {
        target_id: Option<String>,
        health: Option<i32>,
    },
    CraftProgressChanged(Progress),
    PassiveCraftChanged(Passive),
}
#[derive(Deserialize)]
struct Location {
    is_walking: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Player(u64),
    Resource(u64),
    Owner(u64),
}
impl Scope {
    fn topics(self) -> (&'static [&'static str], &'static [&'static str], u64) {
        match self {
            Self::Player(id) => (&SCOPED, &GLOBAL, id),
            Self::Resource(id) => (&["resource_health"], &["resource_health"], id),
            Self::Owner(id) => (
                &["player_crafting", "player_craft_progress"],
                &["player_crafting"],
                id,
            ),
        }
    }
}

pub fn decode(text: &str, id: &str) -> Option<Update> {
    decode_topics(text, id, &SCOPED)
}
fn decode_topics(text: &str, id: &str, topics: &[&str]) -> Option<Update> {
    match serde_json::from_str::<Wire>(text).ok()? {
        Wire::SubscribedTopics(keys)
            if topics.iter().all(|t| {
                keys.contains(&format!("{t}.{id}")) || keys.contains(&format!("{t}.Some({id})"))
            }) =>
        {
            Some(Update::Live)
        }
        Wire::PlayerStatsChanged { player_id, stats }
            if player_id.as_deref().is_none_or(|p| p == id) =>
        {
            Some(
                stats
                    .filter(|s| player_id.is_some() && s.player_id == id)
                    .map_or(Update::Refresh, Update::Stats),
            )
        }
        Wire::PlayerActivityChanged {
            player_id,
            activity,
        } if player_id.as_deref().is_none_or(|p| p == id) => Some(
            activity
                .filter(|a| player_id.is_some() && a.player_id == id)
                .map_or(Update::Refresh, Update::Activity),
        ),
        Wire::PlayerCraftingChanged { player_id }
            if player_id.as_deref().is_none_or(|p| p == id) =>
        {
            Some(Update::Refresh)
        }
        Wire::PlayerPresenceChanged {
            player_id,
            signed_in,
        } if player_id == id => Some(Update::Presence(signed_in)),
        Wire::PlayerLocation {
            entity_id,
            location,
        } if id.parse() == Ok(entity_id) => {
            Some(Update::Walking(location.and_then(|l| l.is_walking)))
        }
        Wire::ResourceHealthChanged { target_id, health } if target_id.as_deref() == Some(id) => {
            Some(Update::Health(health))
        }
        Wire::ResourceHealthChanged {
            target_id: None, ..
        } => Some(Update::Refresh),
        Wire::CraftProgressChanged(p) if p.player_id == id => Some(Update::Craft(Patch::Active(p))),
        Wire::PassiveCraftChanged(p) if p.player_id == id => Some(Update::Craft(Patch::Passive(p))),
        _ => None,
    }
}

pub fn endpoint(origin: &str) -> String {
    let base = origin.trim_end_matches('/');
    let ws = base
        .strip_prefix("https://")
        .map(|s| format!("wss://{s}"))
        .unwrap_or_else(|| base.replacen("http://", "ws://", 1));
    format!("{ws}/websocket?encoding=Json")
}

pub type Inbox = mpsc::Receiver<Update>;
pub fn subscribe(url: String, scope: Scope, wake: Waker) -> Inbox {
    let (tx, rx) = mpsc::channel(64);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("WebSocket runtime");
        rt.block_on(async {
            tokio::select! {
                _ = tx.closed() => (),
                _ = listen(&url, scope, &tx, &wake) => (),
            }
        });
    });
    rx
}

async fn listen(url: &str, scope: Scope, tx: &mpsc::Sender<Update>, wake: &Waker) {
    let (scoped, global, id) = scope.topics();
    let id = id.to_string();
    let topics: Vec<_> = scoped
        .iter()
        .map(|t| format!("{t}.{id}"))
        .chain(global.iter().map(|s| (*s).to_owned()))
        .collect();
    let send = async |update| {
        if tx.send(update).await.is_ok() {
            wake();
        }
    };
    let mut backoff = 1;
    loop {
        let mut connected = false;
        if let Ok(Ok((mut ws, _))) = timeout(Duration::from_secs(8), connect_async(url)).await {
            let subscribe = json!({"t":"Subscribe","c":{"topics":topics}});
            let ack = json!({"t":"ListSubscribedTopics"});
            if ws.send(Message::text(subscribe.to_string())).await.is_ok()
                && ws.send(Message::text(ack.to_string())).await.is_ok()
            {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                loop {
                    let frame = if connected {
                        ws.next().await
                    } else {
                        tokio::time::timeout_at(deadline, ws.next())
                            .await
                            .ok()
                            .flatten()
                    };
                    match frame {
                        Some(Ok(Message::Text(text))) => {
                            if let Some(update) = decode_topics(&text, &id, scoped) {
                                if matches!(update, Update::Live) {
                                    connected = true;
                                }
                                send(update).await;
                            }
                        }
                        Some(Ok(Message::Ping(_))) => {
                            if ws.flush().await.is_err() {
                                break;
                            }
                        }
                        None | Some(Err(_) | Ok(Message::Close(_))) => break,
                        _ => {}
                    }
                }
            }
        }
        send(Update::Retrying).await;
        if connected {
            backoff = 1;
        }
        sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}
