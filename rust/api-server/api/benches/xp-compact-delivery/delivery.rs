use super::*;
use crate::websocket::{
    batched_worker::run_batched_worker, bench_xp_callback, worker_channel::shutdown_channel,
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Barrier, mpsc},
    thread,
};

type Input = (ExperienceState, ExperienceState, Option<Position>);
type Move = Option<Option<Position>>;
#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;
fn cpu() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
fn pin(env: &str) {
    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, size: usize, mask: *const u64) -> i32;
    }
    let core: usize = std::env::var(env).unwrap().parse().unwrap();
    let mut mask = [0u64; 16];
    mask[core / 64] = 1u64 << (core % 64);
    assert_eq!(unsafe { sched_setaffinity(0, 128, mask.as_ptr()) }, 0);
}
trait Arm: Sized + Send + 'static {
    fn project(old: &ExperienceState, new: &ExperienceState) -> (Self, Self);
    fn consume(
        w: &mut ExperienceStateWorker,
        msg: SpacetimeUpdateMessages<Self>,
    ) -> impl Future<Output = ()> + Send;
}
impl Arm for ExperienceState {
    fn project(old: &Self, new: &Self) -> (Self, Self) {
        (old.clone(), new.clone())
    }
    async fn consume(w: &mut ExperienceStateWorker, msg: SpacetimeUpdateMessages<Self>) {
        w.process_message(msg).await
    }
}
enum Compact {
    Row(ExperienceState),
    Single(usize, i32),
}
impl Arm for Compact {
    fn project(old: &ExperienceState, new: &ExperienceState) -> (Self, Self) {
        let prev = match stack_change(&old.experience_stacks, &new.experience_stacks) {
            StackChange::Single(i) => Self::Single(i, old.experience_stacks[i].quantity),
            _ => Self::Row(old.clone()),
        };
        (prev, Self::Row(new.clone()))
    }
    async fn consume(w: &mut ExperienceStateWorker, msg: SpacetimeUpdateMessages<Self>) {
        let SpacetimeUpdateMessages::Update {
            old,
            new: Self::Row(new),
            database_name,
            ..
        } = msg
        else {
            panic!("not an update")
        };
        match old {
            Self::Single(i, quantity) => {
                w.bench_handle_single(new, database_name, i, quantity).await
            }
            Self::Row(old) => w.handle_update(new, database_name, old).await,
        }
    }
}
struct Probe<A> {
    worker: ExperienceStateWorker,
    rx: UnboundedReceiver<SpacetimeUpdateMessages<A>>,
    tx: UnboundedSender<SpacetimeUpdateMessages<A>>,
    input: Arc<Vec<Input>>,
    moves: Vec<Move>,
    i: usize,
    burst: usize,
    ack: mpsc::Sender<()>,
    done: Option<tokio::sync::oneshot::Sender<()>>,
    ends: Option<Vec<Instant>>,
    parity: bool,
    scores: DefaultHasher,
    events: DefaultHasher,
    pending_scores: DefaultHasher,
    notices: usize,
    out: tokio::sync::mpsc::UnboundedReceiver<OutboundWebSocketMessages>,
}
impl<A: Arm> BatchedWorker for Probe<A> {
    type Message = SpacetimeUpdateMessages<A>;
    fn rx(&mut self) -> &mut UnboundedReceiver<SpacetimeUpdateMessages<A>> {
        &mut self.rx
    }
    fn tx(&self) -> UnboundedSender<SpacetimeUpdateMessages<A>> {
        self.tx.clone()
    }
    fn worker_name(&self) -> &'static str {
        "experience_state"
    }
    fn batch_delay(&self) -> Duration {
        self.worker.batch_delay()
    }
    fn should_flush(&self) -> bool {
        self.worker.should_flush()
    }
    fn is_idle(&self) -> bool {
        self.worker.is_idle()
    }
    fn reset_batch(&mut self) {}
    async fn flush(&mut self) {
        panic!("unexpected SQL flush during measured pass")
    }
    async fn handle_message(&mut self, msg: SpacetimeUpdateMessages<A>) {
        let (_, row, _) = &self.input[self.i];
        let id = row.entity_id;
        let state = &self.worker.global_app_state;
        if let Some(pos) = self.moves[self.i] {
            if let Some((dimension, location_x, location_z)) = pos {
                state.mobile_entity_state.insert(
                    id,
                    entity::mobile_entity_state::Model {
                        entity_id: id,
                        dimension,
                        location_x,
                        location_z,
                        region: REGION,
                        chunk_index: 0,
                        timestamp: 0,
                        destination_x: location_x,
                        destination_z: location_z,
                        is_walking: false,
                    },
                );
            } else {
                state.mobile_entity_state.remove(&id);
            }
        }
        A::consume(&mut self.worker, msg).await;
        if let Some(end) = &mut self.ends {
            end.push(Instant::now());
        }
        if self.parity {
            let ranking = &self.worker.global_app_state.ranking_system;
            let id = id as i64;
            id.hash(&mut self.scores);
            for board in [
                &ranking.global_leaderboard,
                &ranking.level_leaderboard,
                &ranking.profession_leaderboard,
                &ranking.adventure_leaderboard,
                &ranking.xp_per_hour,
            ] {
                board.get_value(&id).hash(&mut self.scores);
            }
            for es in &row.experience_stacks {
                es.skill_id.hash(&mut self.scores);
                ranking
                    .skill_leaderboard(i64::from(es.skill_id))
                    .and_then(|b| b.get_value(&id))
                    .hash(&mut self.scores);
                self.worker
                    .pending
                    .upserts
                    .get(&(id, es.skill_id))
                    .map(|m| (m.experience, m.region))
                    .hash(&mut self.pending_scores);
            }
            self.notices.hash(&mut self.events);
            while let Ok(m) = self.out.try_recv() {
                serde_json::to_vec(&m).unwrap().hash(&mut self.events);
                self.notices += 1;
            }
        }
        self.i += 1;
        if (self.burst != 0 && self.i % self.burst == 0) || self.i == self.input.len() {
            self.ack.send(()).unwrap();
        }
        if self.i == self.input.len() {
            self.done.take().unwrap().send(()).unwrap();
        }
    }
}
async fn pass<A: Arm>(
    input: Arc<Vec<Input>>,
    state: &AppState,
    burst: usize,
    latency: bool,
    parity: bool,
    groups: Arc<Vec<usize>>,
    out: tokio::sync::mpsc::UnboundedReceiver<OutboundWebSocketMessages>,
) -> tokio::sync::mpsc::UnboundedReceiver<OutboundWebSocketMessages> {
    let n = input.len();
    let mut w = ExperienceStateWorker::new(state.clone(), usize::MAX, Duration::from_secs(3600));
    let mut seen = HashSet::new();
    let mut last = HashMap::new();
    let mut moves = Vec::with_capacity(n);
    for (o, _, pos) in input.iter() {
        if !parity && seen.insert(o.entity_id) {
            w.handle_insert(o.clone(), REGION).await;
        }
        moves.push((last.insert(o.entity_id, *pos) != Some(*pos)).then_some(*pos));
    }
    w.pending = Default::default();
    state.mobile_entity_state.clear();
    let (tx, rx) = shutdown_channel(&state.shutdown);
    let (ack, receipt) = mpsc::channel();
    let (done, finished) = tokio::sync::oneshot::channel();
    let mut probe = Probe::<A> {
        worker: w,
        rx,
        tx: tx.clone(),
        input: input.clone(),
        moves,
        i: 0,
        burst,
        ack,
        done: Some(done),
        ends: latency.then(|| Vec::with_capacity(n)),
        parity,
        scores: Default::default(),
        events: Default::default(),
        pending_scores: Default::default(),
        notices: 0,
        out,
    };
    while probe.out.try_recv().is_ok() {} // exclude seed notifications
    let barrier = Arc::new(Barrier::new(2));
    let go = barrier.clone();
    let producer = thread::spawn(move || {
        pin("XP_PRODUCER_CPU");
        let callback = bench_xp_callback(tx, A::project);
        let mut stamps = Vec::with_capacity(if latency { n } else { 0 });
        go.wait();
        let start = cpu();
        let send_chunk = |chunk: &[Input], stamps: &mut Vec<(Instant, Instant)>| {
            for (old, new, _) in chunk {
                if latency {
                    let t = Instant::now();
                    callback(old, new);
                    stamps.push((t, Instant::now()));
                } else {
                    callback(old, new);
                }
            }
        };
        if burst == 0 {
            let epoch = Instant::now();
            let mut i = 0;
            for &count in groups.iter() {
                let target = epoch + Duration::from_nanos(i as u64 * 1_000_000_000 / 675);
                thread::sleep(target.saturating_duration_since(Instant::now()));
                send_chunk(&input[i..i + count], &mut stamps);
                i += count;
            }
            assert_eq!(i, n);
            receipt.recv().unwrap();
        } else {
            for chunk in input.chunks(burst) {
                send_chunk(chunk, &mut stamps);
                receipt.recv().unwrap();
            }
        }
        (cpu() - start, stamps)
    });
    barrier.wait();
    let t = cpu();
    tokio::select! {biased; _=finished=>{}, _=run_batched_worker(&mut probe)=>panic!("worker ended")}
    let wc = cpu() - t;
    let (pc, starts) = producer.join().unwrap();
    assert_eq!(probe.i, n);
    let mut h = 0u64;
    for event in &probe.worker.pending.claim_history {
        for v in [
            event.player_id as u64,
            event.skill_id as u64,
            event.previous_experience as u64,
            event.experience as u64,
            match event.location {
                ClaimAtLocation::Claim(id) => id,
                ClaimAtLocation::Unclaimed => 1,
                ClaimAtLocation::Unknown => 2,
            },
        ] {
            h = h.wrapping_mul(31).wrapping_add(v);
        }
    }
    let mut result = serde_json::json!({"burst":burst,"latency":latency,"parity":parity,"n":n,"producer":pc as f64/n as f64,"worker":wc as f64/n as f64,
        "history":format!("{h:016x}"),"history_count":probe.worker.pending.claim_history.len(),"scores":format!("{:016x}",probe.scores.finish()),
        "payloads":format!("{:016x}",probe.events.finish()),"notices":probe.notices,"pending":format!("{:016x}",probe.pending_scores.finish())});
    if let Some(ends) = probe.ends {
        let mut cb = Vec::with_capacity(n);
        let mut e2e = Vec::with_capacity(n);
        for ((a, b), e) in starts.into_iter().zip(ends) {
            cb.push((b - a).as_nanos() as u64);
            e2e.push((e - a).as_nanos() as u64);
        }
        for (name, mut x) in [("callback", cb), ("end_to_end", e2e)] {
            x.sort_unstable();
            for pct in [50, 95, 99] {
                result[format!("{name}_p{pct}")] = x[(n * pct).div_ceil(100) - 1].into();
            }
        }
    }
    println!("XP_DELIVERY {result}");
    probe.out
}
#[tokio::test]
#[ignore = "private region-14 two-core callback-to-handler release replay"]
async fn compact_delivery() {
    pin("XP_WORKER_CPU");
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .unwrap();
    let (tx, mut out) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Default::default(), tx, Default::default());
    let ops = replay_input(&state);
    let mut data = ops.messages;
    let mut groups = ops.delivery_groups;
    assert_eq!(groups.iter().sum::<usize>(), data.len());
    let parity = std::env::var_os("XP_PARITY").is_some();
    for (o, n, _) in &data {
        assert!(matches!(
            stack_change(&o.experience_stacks, &n.experience_stacks),
            StackChange::Single(_)
        ));
    }
    assert_eq!(data.len(), 37649);
    let slice = std::env::var("XP_PACED_SLICE")
        .ok()
        .map(|x| x.parse::<usize>().unwrap());
    if let Some(part) = slice {
        assert!(part < 10 && !parity);
        let start = groups.len() * part / 10;
        let end = groups.len() * (part + 1) / 10;
        let lo = groups[..start].iter().sum::<usize>();
        let hi = lo + groups[start..end].iter().sum::<usize>();
        data = data.drain(lo..hi).collect();
        groups = groups[start..end].to_vec();
        println!(
            "XP_GROUPS {}",
            serde_json::json!({"count":groups.len(),"singletons":groups.iter().filter(|&&v|v==1).count(),"max":groups.iter().max(),"slice":part})
        );
    }
    let groups = Arc::new(groups);
    if std::env::var_os("XP_EDGES").is_some() {
        assert!(parity);
        let orig = data[0].clone();
        let row = orig.1;
        for k in 0..6 {
            let mut new = row.clone();
            let s = &mut new.experience_stacks;
            match k {
                0 => {}
                1 => s.swap(0, 1),
                2 => {
                    s[0].quantity += 1;
                    s[1].quantity += 1;
                }
                3 => s.push(ExperienceStack {
                    skill_id: 99999,
                    quantity: 300,
                }),
                4 => {
                    s.pop();
                }
                _ => s[0].quantity -= 1,
            };
            data.push((row.clone(), new, orig.2));
        }
    }
    let data = Arc::new(data);
    let mut players = HashSet::new();
    let mut topics = vec![];
    let mut seed = ExperienceStateWorker::new(state.clone(), usize::MAX, Duration::from_secs(3600));
    for (old, _, _) in data.iter() {
        if players.insert(old.entity_id) {
            for es in &old.experience_stacks {
                state
                    .ranking_system
                    .ensure_skill_leaderboard(i64::from(es.skill_id));
            }
            seed.handle_insert(old.clone(), REGION).await;
            for topic in [
                "level",
                "experience",
                "total_experience",
                "total_adventure_experience",
                "total_profession_experience",
            ] {
                topics.push((topic, Some(old.entity_id as i64)));
            }
        }
    }
    state.ranking_system.shutdown().await;
    drop(seed);
    let _sub = if parity {
        Some(state.subscribe_test_client(&topics).await)
    } else {
        None
    };
    let cases = if slice.is_some() {
        vec![
            (32, false),
            (0, std::env::var_os("XP_PACED_CPU_ONLY").is_none()),
        ]
    } else if parity {
        vec![(32, false)]
    } else {
        let mut c = vec![(32, false), (1, false), (32, false), (1, true), (32, true)];
        if std::env::var_os("XP_REVERSE").is_some() {
            c[1..].reverse();
        }
        c
    };
    let expected = (cases.len() * data.len()) as u64;
    for (burst, latency) in cases {
        out = if std::env::var("XP_ARM").unwrap() == "base" {
            pass::<ExperienceState>(
                data.clone(),
                &state,
                burst,
                latency,
                parity,
                groups.clone(),
                out,
            )
            .await
        } else {
            pass::<Compact>(
                data.clone(),
                &state,
                burst,
                latency,
                parity,
                groups.clone(),
                out,
            )
            .await
        };
    }
    let rendered = recorder.render();
    for (name, label) in [
        ("worker_queue_sent_total{", "worker=\"experience_state\""),
        (
            "worker_queue_received_total{",
            "worker=\"experience_state\"",
        ),
        ("game_message_events{", "table=\"experience_state\""),
    ] {
        let line = rendered
            .lines()
            .find(|l| l.starts_with(name) && l.contains(label))
            .unwrap();
        assert_eq!(
            line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap(),
            expected
        );
    }
}
