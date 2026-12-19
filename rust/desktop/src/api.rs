use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// Only the fields used on the overview. Player IDs never pass through a float.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Player {
    pub entity_id: u64,
    pub username: String,
    #[serde(default, skip_serializing_if = "crate::layout::Layout::is_empty")]
    pub layout: crate::layout::Layout,
}

impl Player {
    pub fn name(&self) -> String {
        if self.username.is_empty() {
            format!("Player #{}", self.entity_id)
        } else {
            self.username.clone()
        }
    }
}

#[derive(Deserialize)]
struct Players {
    players: Vec<Player>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Stats {
    pub player_id: String,
    pub available: bool,
    pub health: Option<f32>,
    pub max_health: Option<f32>,
    pub stamina: Option<f32>,
    pub max_stamina: Option<f32>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Activity {
    pub player_id: String,
    #[serde(skip, default = "now_ms")]
    pub received_ms: i64,
    pub signed_in: bool,
    pub available: bool,
    pub server_time_ms: u64,
    pub actions: Option<Vec<Action>>,
    pub walking: Option<bool>,
    pub mount: Option<Mount>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Mount {
    pub entity_id: String,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub driver: bool,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Action {
    pub action_type: String,
    pub successful: bool,
    pub consumed: bool,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub recipe_id: Option<i32>,
    pub target_id: Option<String>,
    pub craft_owner_id: Option<String>,
    pub craft_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Recipe {
    pub name: Option<String>,
    pub tier: Option<i32>,
    pub max_health: Option<i32>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
pub struct Output {
    pub name: String,
    pub tier: Option<i32>,
    pub icon_asset_name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Craft {
    pub id: String,
    pub building_id: String,
    pub kind: String,
    pub status: String,
    pub building_name: String,
    pub recipe_id: i32,
    pub recipe_name: Option<String>,
    pub quantity: i32,
    pub progress: Option<i64>,
    pub progress_total: Option<i64>,
    #[serde(default)]
    pub outputs: Vec<Output>,
    pub timestamp: Option<DateTime<Utc>>,
    pub duration_seconds: Option<f64>,
}

impl Craft {
    pub fn recipe(&self) -> String {
        self.recipe_name
            .clone()
            .unwrap_or_else(|| format!("Recipe #{}", self.recipe_id))
    }
    pub fn deadline(&self) -> Option<i64> {
        let start = self.timestamp?.timestamp_millis();
        match (self.kind.as_str(), self.status.as_str()) {
            ("Active", "Active") => Some(start),
            ("Passive", "Processing") => Some(
                start.saturating_add((self.duration_seconds.filter(|s| *s >= 0.)? * 1000.) as i64),
            ),
            _ => None,
        }
    }
}

pub type Reply<T> = Result<T, String>;
pub struct Dashboard {
    pub activity: Reply<Activity>,
    pub stats: Reply<Stats>,
    pub crafts: Reply<Vec<Craft>>,
}

#[derive(Clone)]
pub struct Api {
    base: String,
    agent: ureq::Agent,
}

impl Api {
    pub fn new(origin: &str) -> Self {
        Self {
            base: format!("{}/api/bitcraft", origin.trim_end_matches('/')),
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(6)))
                .build()
                .into(),
        }
    }

    pub fn search(&self, query: &str) -> Reply<Vec<Player>> {
        let request = self
            .agent
            .get(format!("{}/players", self.base))
            .query("per_page", "20")
            .query("search", query);
        Ok(json::<Players>(request)?.players)
    }

    pub fn dashboard(&self, id: u64) -> Dashboard {
        let get = |resource| {
            self.agent
                .get(format!("{}/players/{id}/{resource}", self.base))
        };
        Dashboard {
            stats: json(get("stats")),
            crafts: self.crafts(id),
            activity: json(get("activity")),
        }
    }
    pub fn crafts(&self, id: u64) -> Reply<Vec<Craft>> {
        json(
            self.agent
                .get(format!("{}/players/{id}/crafting", self.base)),
        )
    }
    pub fn recipe(&self, kind: &str, id: i32) -> Reply<Recipe> {
        json(
            self.agent
                .get(format!("{}/activity/recipe/{kind}/{id}", self.base)),
        )
    }
    pub fn health(&self, id: u64) -> Reply<Option<i32>> {
        #[derive(Deserialize)]
        struct Resource {
            health: Option<i32>,
        }
        json::<Resource>(
            self.agent
                .get(format!("{}/resources/{id}/health", self.base)),
        )
        .map(|r| r.health)
    }
}

fn json<T: DeserializeOwned>(
    request: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
) -> Reply<T> {
    request
        .header("Accept", "application/json")
        .call()
        .and_then(|mut response| response.body_mut().read_json())
        .map_err(|e| e.to_string())
}
