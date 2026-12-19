//! Desktop counterpart of frontend/app/utils/playerActivity.ts.
use crate::api::{Action, Activity, Craft};

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Current {
    pub label: String,
    pub detail: Option<String>,
    mount: Option<String>,
    pub kind: Option<&'static str>,
    pub recipe: Option<i32>,
    pub target: Option<String>,
    pub owner: Option<u64>,
    craft: Option<String>,
}

fn priority(a: &Action) -> u8 {
    match a.action_type.as_str() {
        "Craft" | "Extract" => 2,
        "PlayerMove" | "DeployableMove" => 0,
        _ => 1,
    }
}

impl Activity {
    fn clock(&self, now: i64) -> u64 {
        self.server_time_ms
            .saturating_add(now.saturating_sub(self.received_ms).max(0) as u64)
    }
    pub fn ticking(&self, now: i64) -> bool {
        let t = self.clock(now);
        self.signed_in
            && self.available
            && self.actions.iter().flatten().any(|a| {
                a.successful
                    && a.action_type != "None"
                    && !a.consumed
                    && a.duration_ms > 0
                    && a.start_ms.saturating_add(a.duration_ms) > t
            })
    }
    pub fn current(&self, now: i64) -> Current {
        let mut c = Current {
            mount: self.mount.as_ref().map(|m| m.entity_id.clone()),
            ..Default::default()
        };
        if !self.signed_in {
            c.label = "Offline".into();
            return c;
        }
        let Some(actions) = self.actions.as_ref().filter(|_| self.available) else {
            c.label = "Activity unavailable".into();
            return c;
        };
        let t = self.clock(now);
        let a = actions
            .iter()
            .rev() // max_by_key keeps the last tie; Nuxt's stable sort keeps the first.
            .filter(|a| {
                a.successful
                    && !a.consumed
                    && a.action_type != "None"
                    && a.duration_ms > 0
                    && a.start_ms <= t.saturating_add(if priority(a) == 2 { 1000 } else { 500 })
                    && a.start_ms.saturating_add(a.duration_ms) > t
            })
            .max_by_key(|a| (priority(a), a.start_ms))
            .or_else(|| {
                actions
                    .iter()
                    .rev()
                    .filter(|a| {
                        priority(a) == 2
                            && a.successful
                            && a.start_ms <= self.server_time_ms.saturating_add(1000)
                            && self.server_time_ms <= a.start_ms.saturating_add(8000)
                            && t - self.server_time_ms < a.duration_ms.min(1500)
                    })
                    .max_by_key(|a| a.start_ms)
            });
        let mount_name = self.mount.as_ref().map(|m| {
            m.name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "a {}",
                        m.kind
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("deployable")
                            .to_lowercase()
                    )
                })
        });
        let Some(a) = a else {
            c.label = "Idle".into();
            c.detail = mount_name.map(|n| format!("On {n}"));
            return c;
        };
        c.label = match a.action_type.as_str() {
            "Craft" | "Extract" => {
                let craft = a.action_type == "Craft";
                c.kind = Some(if craft { "craft" } else { "gather" });
                c.recipe = a.recipe_id;
                c.target.clone_from(&a.target_id);
                if craft {
                    c.owner = a.craft_owner_id.as_ref().and_then(|s| s.parse().ok());
                    c.craft.clone_from(&a.craft_id);
                }
                if craft { "Crafting" } else { "Gathering" }.into()
            }
            "PlayerMove" | "DeployableMove" => {
                if let (Some(m), Some(n)) = (&self.mount, mount_name) {
                    let verb = match (m.kind.as_deref(), m.driver) {
                        (Some("Boat"), true) => "Sailing",
                        (Some("Boat"), false) => "Aboard",
                        (Some("Cart"), true) => "Pulling",
                        (Some("Mount"), _) | (_, false) => "Riding",
                        _ => "Using",
                    };
                    format!("{verb} {n}")
                } else if a.action_type == "DeployableMove" {
                    "Traveling".into()
                } else {
                    match self.walking {
                        Some(true) => "Walking",
                        Some(false) => "Running",
                        None => "Moving",
                    }
                    .into()
                }
            }
            other => {
                let mut label = String::new();
                let mut lower = false;
                for ch in other.chars() {
                    if lower && ch.is_ascii_uppercase() {
                        label.push(' ');
                    }
                    lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
                    label.push(ch);
                }
                label
            }
        };
        c
    }
}

#[derive(Default)]
pub struct Display {
    pub current: Current,
    last_seen: Option<i64>,
}
impl Display {
    pub fn ticking(&self) -> bool {
        self.last_seen.is_some()
    }
    pub fn update(&mut self, raw: Current, now: i64) {
        match raw.label.as_str() {
            "Idle"
                if self.current.mount == raw.mount
                    && self
                        .last_seen
                        .is_some_and(|at| now.saturating_sub(at) < 3000) =>
            {
                return;
            }
            "Offline" | "Activity unavailable" | "Idle" | "Loading…" => self.last_seen = None,
            _ => self.last_seen = Some(now),
        }
        self.current = raw;
    }
}

impl Current {
    pub fn project<'a>(&self, crafts: &'a [Craft]) -> Option<&'a Craft> {
        let target = self
            .target
            .as_ref()
            .filter(|_| self.kind == Some("craft"))?;
        let mut matches = crafts.iter().filter(|c| {
            c.kind == "Active"
                && &c.building_id == target
                && self.recipe.is_none_or(|r| r == c.recipe_id)
        });
        if let Some(id) = &self.craft {
            return matches.find(|c| &c.id == id);
        }
        self.recipe?;
        let mut active = matches.filter(|c| matches!(c.status.as_str(), "Active" | "Unknown"));
        let first = active.next()?;
        active.next().is_none().then_some(first)
    }
}
