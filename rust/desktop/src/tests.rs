use super::{demo, groups, live};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};

#[test]
fn late_http_snapshot_preserves_live_updates_including_group_counts() {
    let mut pending = live::DuringFetch::default();
    for line in demo::FINISH_EVENTS.lines() {
        assert!(
            live::decode(line, "102").is_none(),
            "another player must ignore the event"
        );
        match live::decode(line, "101").unwrap() {
            live::Update::Craft(p) => pending.record(p),
            live::Update::Stats(s) => pending.stats = Some(s),
            live::Update::Activity(a) => pending.activity = Some(a),
            _ => panic!("expected a data update"),
        }
    }
    let mut d = demo::dashboard(101);
    assert!(!pending.finish(&mut d));
    assert_eq!(d.stats.unwrap().stamina, Some(40.));
    assert_eq!(d.activity.unwrap().current(demo::SAMPLE_MS).label, "Idle");
    let crafts = d.crafts.unwrap();
    assert_eq!(crafts[0].status, "Complete");
    let groups = groups::passive(&crafts);
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (groups[0].ready, groups[0].processing, groups[0].queued),
        (2, 1, 0)
    );
    assert_eq!(groups[0].next_finish, Some(demo::SAMPLE_MS + 270_000));
}

#[test]
fn group_counts_projects_not_units_and_keeps_distinct_outputs_and_tiers() {
    let mut crafts = demo::dashboard(101).crafts.unwrap();
    let duplicate = crafts[1].outputs[0].clone();
    crafts[1].outputs.push(duplicate.clone());
    let mut other_tier = duplicate;
    other_tier.tier = Some(2);
    crafts[1].outputs.push(other_tier);
    crafts[3].outputs.clear(); // fallback by recipe, not by display name
    let groups = groups::passive(&crafts);
    assert_eq!(groups.len(), 3);
    let first = &groups[0];
    assert_eq!((first.total, first.ready, first.stations.len()), (2, 1, 2));
    assert_eq!((groups[1].tier, groups[1].ready), (Some(2), 1));
    assert_eq!((groups[2].tier, groups[2].queued), (None, 1));
}

#[tokio::test]
async fn socket_resubscribes_and_drops_the_old_connection_on_deselection() {
    timeout(Duration::from_secs(6), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = live::endpoint(&format!("http://{}", listener.local_addr().unwrap()));
        let mut events = live::subscribe(url, live::Scope::Player(101), Arc::new(|| {}));
        for attempt in 0..2 {
            let mut ws = accept_async(listener.accept().await.unwrap().0).await.unwrap();
            let subscribe: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(subscribe["t"], "Subscribe");
            let topics = subscribe["c"]["topics"].as_array().unwrap();
            assert!(topics.contains(&json!("player_stats.101")) && topics.contains(&json!("player_stats")));
            let list = ws.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(list.to_text().unwrap()).unwrap(), json!({"t":"ListSubscribedTopics"}));
            let ack = json!({"t":"SubscribedTopics", "c": topics.iter().filter(|t| t.as_str().unwrap().contains('.')).collect::<Vec<_>>()});
            ws.send(Message::text(ack.to_string())).await.unwrap();
            assert!(matches!(events.recv().await, Some(live::Update::Live)));
            ws.send(Message::text(r#"{"t":"PlayerCraftingChanged","c":{"player_id":null}}"#)).await.unwrap();
            assert!(matches!(events.recv().await, Some(live::Update::Refresh)));
            if attempt == 0 {
                ws.close(None).await.unwrap();
                assert!(matches!(events.recv().await, Some(live::Update::Retrying)));
            } else {
                drop(events);
                assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
                break;
            }
        }
    }).await.expect("subscription, reconnect and cancellation must finish");
}

#[test]
fn delayed_work_uses_server_clock_then_lingers_but_offline_is_immediate() {
    let mut a = demo::dashboard(101).activity.unwrap();
    a.server_time_ms = 9296;
    let hit = &mut a.actions.as_mut().unwrap()[0];
    hit.start_ms = 2000;
    hit.duration_ms = 1190;
    hit.consumed = true;
    let wall = a.received_ms;
    let mut display = super::activity::Display::default();
    let sample = a.current(wall);
    assert_eq!(sample.label, "Crafting");
    display.update(sample.clone(), wall);
    assert_eq!(a.current(wall + 1190).label, "Idle");
    display.update(a.current(wall + 2999), wall + 2999);
    assert_eq!(display.current.label, "Crafting");
    display.update(a.current(wall + 3000), wall + 3000);
    assert_eq!(display.current.label, "Idle");
    display.update(sample, wall + 3100);
    a.signed_in = false;
    display.update(a.current(wall + 3200), wall + 3200);
    assert_eq!(display.current.label, "Offline");
}

#[test]
fn movement_tracks_walking_mount_and_gathering_priority() {
    let mut a = demo::dashboard(101).activity.unwrap();
    let now = a.received_ms;
    a.actions.as_mut().unwrap()[0].action_type = "PlayerMove".into();
    a.walking = Some(false);
    assert_eq!(a.current(now).label, "Running");
    a.walking = Some(true);
    assert_eq!(a.current(now).label, "Walking");
    a.mount = Some(
        serde_json::from_value(
            json!({"entity_id":"2","kind":"Boat","name":"Fishing Skiff","driver":true}),
        )
        .unwrap(),
    );
    assert_eq!(a.current(now).label, "Sailing Fishing Skiff");
    let acts = a.actions.as_mut().unwrap();
    let mut gather = acts[0].clone();
    gather.action_type = "Extract".into();
    acts.push(gather);
    assert_eq!(a.current(now).label, "Gathering");
    let mut display = super::activity::Display::default();
    display.update(a.current(now), now);
    a.actions = Some(vec![]);
    assert_eq!(a.current(now).detail.as_deref(), Some("On Fishing Skiff"));
    a.mount = None;
    display.update(a.current(now), now);
    assert_eq!(display.current.label, "Idle");
}

#[test]
fn project_progress_never_guesses_between_matching_stations_and_recipes() {
    let d = demo::dashboard(101);
    let mut a = d.activity.unwrap();
    let now = a.received_ms;
    let p = d.crafts.unwrap().remove(0);
    let mut other = p.clone();
    other.id = "other".into();
    let mut cs = [other, p];
    assert_eq!(a.current(now).project(&cs).unwrap().id, "a1");
    a.actions.as_mut().unwrap()[0].craft_id = None;
    assert!(a.current(now).project(&cs).is_none());
    cs[0].status = "Complete".into();
    assert_eq!(a.current(now).project(&cs).unwrap().id, "a1");
}

#[test]
fn changing_one_board_leaves_other_players_and_their_layouts_alone() {
    use super::{
        State,
        layout::{Block, Rect},
    };
    let mut s = State::new();
    s.load_mode(true);
    s.editing = Some(102);
    s.edit_layout(|l| {
        l.pin(
            Block::Stats,
            Rect {
                x: 0,
                y: 0,
                w: 6,
                h: 4,
            },
        )
    });
    s.advance_demo();
    assert_eq!(s.boards[&101].display.current.label, "Idle");
    assert_eq!(s.boards[&102].display.current.label, "Offline");
    assert!(s.players[1].layout.pinned(Block::Stats));
    assert!(!s.players[0].layout.pinned(Block::Stats));
    s.remove(101);
    assert_eq!(s.boards.len(), 1);
    assert_eq!(s.players[0].entity_id, 102);
    assert_eq!(s.editing, Some(102));
}
