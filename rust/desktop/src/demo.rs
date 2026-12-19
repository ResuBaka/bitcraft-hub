use crate::api::{Action, Activity, Craft, Dashboard, Output, Player, Stats};

pub const SAMPLE_MS: i64 = 1_700_000_000_000;
pub const FINISH_EVENTS: &str = include_str!("../demo/finish.jsonl");

pub fn players() -> Vec<Player> {
    ["Alder Finch", "Mira Reed", "Rowan Vale"]
        .into_iter()
        .zip(101..)
        .map(|(name, entity_id)| Player {
            entity_id,
            username: name.into(),
            layout: Default::default(),
        })
        .collect()
}

pub fn dashboard(id: u64) -> Dashboard {
    let working = id == 101;
    let craft = |id: &str, kind: &str, recipe: &str, station: &str, status: &str, quantity| Craft {
        id: id.into(),
        building_id: station.into(),
        kind: kind.into(),
        recipe_name: Some(recipe.into()),
        recipe_id: 1,
        building_name: station.into(),
        status: status.into(),
        quantity,
        progress: (kind == "Active").then_some(18),
        progress_total: (kind == "Active").then_some(30),
        outputs: vec![Output {
            name: recipe.into(),
            tier: Some(1),
            icon_asset_name: recipe.into(),
        }],
        timestamp: chrono::DateTime::from_timestamp_millis(
            SAMPLE_MS + if kind == "Active" { 60_000 } else { -30_000 },
        ),
        duration_seconds: Some(150.0),
    };
    Dashboard {
        activity: Ok(Activity {
            player_id: id.to_string(),
            received_ms: SAMPLE_MS,
            signed_in: id != 102,
            available: true,
            server_time_ms: 100,
            walking: None,
            mount: None,
            actions: Some(if working {
                vec![Action {
                    action_type: "Craft".into(),
                    successful: true,
                    consumed: false,
                    start_ms: 50,
                    duration_ms: 100,
                    recipe_id: Some(1),
                    target_id: Some("Carpentry workbench".into()),
                    craft_id: Some("a1".into()),
                    craft_owner_id: Some(id.to_string()),
                }]
            } else {
                vec![]
            }),
        }),
        stats: Ok(Stats {
            player_id: id.to_string(),
            available: true,
            health: Some(if working { 86.0 } else { 100.0 }),
            max_health: Some(100.0),
            stamina: Some(if working { 52.0 } else { 80.0 }),
            max_stamina: Some(80.0),
        }),
        crafts: Ok(if working {
            vec![
                craft(
                    "a1",
                    "Active",
                    "Rough timber",
                    "Carpentry workbench",
                    "Active",
                    12,
                ),
                craft(
                    "p1",
                    "Passive",
                    "Tanned hide",
                    "East tanning rack",
                    "Complete",
                    4,
                ),
                craft(
                    "p2",
                    "Passive",
                    "Tanned hide",
                    "West tanning rack",
                    "Processing",
                    1,
                ),
                craft(
                    "p3",
                    "Passive",
                    "Tanned hide",
                    "West tanning rack",
                    "Queued",
                    2,
                ),
            ]
        } else {
            vec![]
        }),
    }
}
