//! Regional data outlives its SDK connection. Only a new subscription replaces it.
use super::{OutboundWebSocketMessages as Out, subscriptions::OutboundSender};
use crate::AppState;
use entity::shared::Region;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use ts_rs::TS;

pub(crate) const TOPIC: &str = "region_status";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct RegionStatus {
    pub disconnected: Vec<Region>,
    pub syncing: Vec<Region>,
}

#[derive(Clone, Copy)]
enum Phase {
    Disconnected(u64),
    Syncing,
}

// Only unavailable regions need tracking. A sorted snapshot is also the entire
// wire format, so clients can recover from a missed transition on resubscribe.
#[derive(Default)]
pub(crate) struct Regions(RwLock<BTreeMap<Region, Phase>>);

impl RegionStatus {
    fn from_phases(phases: &BTreeMap<Region, Phase>) -> Self {
        let mut status = Self::default();
        for (&region, phase) in phases {
            match phase {
                Phase::Disconnected(_) => status.disconnected.push(region),
                Phase::Syncing => status.syncing.push(region),
            }
        }
        status
    }
}

impl Regions {
    pub(crate) fn snapshot(&self) -> RegionStatus {
        RegionStatus::from_phases(&self.0.read())
    }

    pub(crate) fn is_live(&self, region: Region) -> bool {
        !self.0.read().contains_key(&region)
    }

    pub(crate) fn disconnected_at_ms(&self, region: Region) -> Option<u64> {
        match self.0.read().get(&region) {
            Some(Phase::Disconnected(at)) => Some(*at),
            _ => None,
        }
    }

    fn set(&self, region: Region, next: Option<Phase>, tx: &OutboundSender) {
        let mut phases = self.0.write();
        match (phases.get(&region), next) {
            // Failed retries must not advance the clock on a frozen snapshot.
            (Some(Phase::Disconnected(_)), Some(Phase::Disconnected(_)))
            | (Some(Phase::Syncing), Some(Phase::Syncing))
            | (None, None) => return,
            (_, Some(phase)) => {
                phases.insert(region, phase);
            }
            (_, None) => {
                phases.remove(&region);
            }
        }
        // Serialize transitions and enqueue under the same lock across regions.
        let _ = tx.send(Out::RegionStatus(RegionStatus::from_phases(&phases)));
    }

    pub(crate) fn disconnected(&self, region: Region, tx: &OutboundSender) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        self.set(
            region,
            Some(Phase::Disconnected(now.as_millis() as u64)),
            tx,
        );
    }

    pub(crate) fn syncing(&self, region: Region, tx: &OutboundSender) {
        self.set(region, Some(Phase::Syncing), tx);
    }

    pub(super) fn ready(&self, region: Region, tx: &OutboundSender) {
        self.set(region, None, tx);
    }
}

pub(crate) async fn status(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl axum::response::IntoResponse {
    (
        [("cache-control", "no-store")],
        axum::Json(state.regions.snapshot()),
    )
}

// Check at fan-out: workers can still have messages queued when the SDK exits.
// Keep global refreshes and unrelated regions flowing; these are live deltas,
// not the cached snapshots returned by the HTTP endpoints.
pub(crate) fn allow(state: &AppState, message: &Out) -> bool {
    if state.regions.0.read().is_empty() {
        return true;
    }
    let player_region = |id: i64| state.player_state.get(&id).map(|p| p.region);
    let region = match message {
        Out::MobileEntityState(row) => Some(row.region),
        Out::PlayerLocation(row) => row
            .location
            .as_ref()
            .map(|l| l.region)
            .or_else(|| player_region(row.entity_id as i64)),
        Out::PlayerState(row) => Some(row.region),
        Out::ActionState(row) => Some(row.region),
        Out::PlayerActionState(row) => Some(row.region),
        Out::PlayerActivityChanged {
            activity: Some(row),
            ..
        } => Some(row.region),
        Out::PlayerPresenceChanged { player_id, .. }
        | Out::PlayerActivityChanged {
            player_id: Some(player_id),
            ..
        }
        | Out::PlayerStatsChanged {
            player_id: Some(player_id),
            ..
        }
        | Out::PlayerCharacterStatsChanged {
            player_id: Some(player_id),
            ..
        } => player_id.parse().ok().and_then(player_region),
        Out::Level { user_id, .. }
        | Out::Experience { user_id, .. }
        | Out::TotalExperience { user_id, .. }
        | Out::TotalProfessionExperience { user_id, .. }
        | Out::TotalAdventureExperience { user_id, .. }
        | Out::TimeSignedIn { user_id, .. }
        | Out::TimePlayed { user_id, .. } => player_region(*user_id),
        _ => None,
    };
    region.is_none_or(|region| state.regions.is_live(region))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outage_preserves_snapshots_and_filters_only_the_affected_region() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        let _client = state.subscribe_test_client(&[(TOPIC, None)]).await;
        state.player_stats.reset(12);
        state.player_stats.ready(12);
        let location = |region| {
            Out::MobileEntityState(entity::mobile_entity_state::Model {
                entity_id: 1,
                chunk_index: 0,
                timestamp: 0,
                location_x: 0,
                location_z: 0,
                destination_x: 0,
                destination_z: 0,
                dimension: 1,
                is_walking: true,
                region,
            })
        };
        state.regions.disconnected(12, &state.tx);
        let at = state.regions.disconnected_at_ms(12).unwrap();
        state.regions.disconnected(12, &state.tx);
        assert_eq!(state.regions.disconnected_at_ms(12), Some(at));
        assert!(state.player_stats.snapshot(12, 42, true).available);
        assert!(!allow(&state, &location(12)));
        assert!(allow(&state, &location(7)));
        let Out::RegionStatus(first) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(first.disconnected, [12]);
        assert!(rx.try_recv().is_err());

        state.regions.disconnected(7, &state.tx);
        state.regions.syncing(12, &state.tx);
        assert!(!allow(&state, &location(12)));
        assert_eq!(
            state.regions.snapshot(),
            RegionStatus {
                disconnected: vec![7],
                syncing: vec![12]
            }
        );
        state.regions.ready(12, &state.tx);
        assert!(allow(&state, &location(12)));
        assert!(!allow(&state, &location(7)));
        assert_eq!(state.regions.snapshot().disconnected, [7]);
        state.regions.ready(7, &state.tx);
        assert_eq!(state.regions.snapshot(), RegionStatus::default());
    }
}
