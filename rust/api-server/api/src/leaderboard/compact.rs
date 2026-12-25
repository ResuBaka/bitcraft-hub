//! Dense leaderboard arrays share a single stable player-ID registry. Removed
//! players leave absent slots in their boards; registry indices are never
//! renumbered or assigned to another player. Immediate scores and published
//! rankings are separate snapshots.
use super::{BucketDistribution, BucketLayout, EXCLUDED_USERS_FROM_LEADERBOARD, LeaderboardEntry};
use kanal::{Receiver, Sender, bounded};
use parking_lot::{Mutex, RwLock};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

mod order;
use order::RankOrder;

// Coalesce bursts so large batches can use one linear merge. Small batches use
// targeted rotations instead of scanning and merging the entire ranking.
const RANK_REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const SPARSE_UPDATE_LIMIT: usize = 128;
// Size recycled maps for a live publication window, not the snapshot.
const MAX_RETAINED_PENDING_CAPACITY: usize = 2_048;
const PENDING_RESERVE: usize = 1_024;

/// Check the adjacent player first: most score changes do not change rank.
/// Fall back to the directional binary search for actual moves, preserving
/// logarithmic search cost even for jumps across the entire board.
fn sparse_update_position(
    sorted: &RankOrder,
    old_position: usize,
    increasing: bool,
    mut higher_than_new: impl FnMut(u32) -> bool,
) -> usize {
    if increasing {
        if old_position == 0 || higher_than_new(sorted.at(old_position - 1)) {
            old_position
        } else {
            partition_point(0, old_position, |i| higher_than_new(sorted.at(i)))
        }
    } else if old_position + 1 == sorted.len() || !higher_than_new(sorted.at(old_position + 1)) {
        old_position
    } else {
        partition_point(old_position + 1, sorted.len(), |i| {
            higher_than_new(sorted.at(i))
        }) - 1
    }
}

fn partition_point(mut lo: usize, mut hi: usize, mut before: impl FnMut(usize) -> bool) -> usize {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Shared by every board in a RankingSystem. Indices are stable and never reused.
#[derive(Default)]
pub(super) struct PlayerRegistry {
    inner: RwLock<PlayerIds>,
    capacity_hint: AtomicUsize,
    pub(super) staff: RwLock<StaffExclusions>,
}

#[derive(Default)]
pub(super) struct StaffExclusions {
    pub(super) pending: bool,
    player_ids: HashSet<i64>,
    slots: Vec<u32>,
}

impl StaffExclusions {
    pub(super) fn includes_player(&self, id: i64) -> bool {
        !self.pending
            && !self.player_ids.contains(&id)
            && !EXCLUDED_USERS_FROM_LEADERBOARD.contains(&id)
    }
}

#[derive(Default)]
struct PlayerIds {
    by_id: HashMap<i64, u32>,
    ids: Vec<i64>,
}

/// A stable identity slot, not a cached score/rank. Borrowing the registry ties
/// its lifetime to the owner; slots are never renumbered or reused.
pub(crate) struct ResolvedPlayer<'a> {
    registry: &'a PlayerRegistry,
    index: Option<u32>,
}

impl ResolvedPlayer<'_> {
    fn index_for(&self, board: &Leaderboard) -> Option<u32> {
        assert!(
            std::ptr::eq(self.registry, board.players.as_ref()),
            "player handle belongs to another ranking system"
        );
        self.index
    }
}

impl PlayerRegistry {
    // Always lock the registry before staff. Keep IDs for eligibility checks
    // and future registrations; rank reads need only stable, registered slots.
    pub(super) fn replace_staff(&self, ids: HashSet<i64>) -> bool {
        let players = self.inner.read();
        let mut staff = self.staff.write();
        let changed = staff.pending || staff.player_ids != ids;
        if changed {
            staff.pending = false;
            staff.slots = ids
                .iter()
                .filter_map(|id| players.by_id.get(id).copied())
                .collect();
            staff.player_ids = ids;
        }
        changed
    }

    pub(super) fn reserve_players(&self, count: usize) {
        self.capacity_hint.fetch_max(count, AtomicOrdering::Relaxed);
        let mut inner = self.inner.write();
        reserve_vec(&mut inner.ids, count);
        let additional = count.saturating_sub(inner.by_id.len());
        inner.by_id.reserve(additional);
    }

    pub(super) fn len(&self) -> usize {
        self.inner.read().ids.len()
    }

    pub(super) fn get(&self, user_id: i64) -> Option<u32> {
        self.inner.read().by_id.get(&user_id).copied()
    }

    fn register(&self, user_id: i64) -> u32 {
        if let Some(index) = self.get(user_id) {
            return index;
        }
        let mut inner = self.inner.write();
        if let Some(&index) = inner.by_id.get(&user_id) {
            return index;
        }
        // Reserve zero as the absent rank; the number of players must fit u32.
        let index = u32::try_from(inner.ids.len() + 1)
            .expect("leaderboard player registry exhausted u32 indices")
            - 1;
        inner.ids.push(user_id);
        inner.by_id.insert(user_id, index);
        let mut staff = self.staff.write();
        if staff.player_ids.contains(&user_id) {
            staff.slots.push(index);
        }
        index
    }
}

// Reserve a total capacity, not `count` additional elements. Never create slots
// or shrink existing allocations: a hint may be stale or an underestimate.
fn reserve_vec<T>(values: &mut Vec<T>, count: usize) {
    if values.capacity() < count {
        values.reserve_exact(count.saturating_sub(values.len()));
    }
}

// Crossing the startup estimate by even one player otherwise doubles every
// full vector on every board. Keep amortized growth with 12.5% headroom.
fn grow_vec<T>(values: &mut Vec<T>, needed: usize) {
    let cap = values.capacity();
    if needed > cap && cap >= 4096 {
        reserve_vec(values, needed.max(cap + cap / 8));
    }
}

#[derive(Clone, Copy)]
pub(super) enum ScoreWidth {
    Compact,
    Wide,
}

enum ScoreValues {
    Compact(Vec<i32>),
    Wide(Vec<i64>),
}

struct Scores {
    values: ScoreValues,
    // Explicit presence: zero, negative scores and every i64 value remain valid.
    present: Vec<u64>,
    len: usize,
}

impl Scores {
    fn reserve_players(&mut self, count: usize) {
        match &mut self.values {
            ScoreValues::Compact(values) => reserve_vec(values, count),
            ScoreValues::Wide(values) => reserve_vec(values, count),
        }
        reserve_vec(&mut self.present, count.div_ceil(64));
    }

    fn buffer_bytes(&self) -> usize {
        let values = match &self.values {
            ScoreValues::Compact(values) => values.capacity() * std::mem::size_of::<i32>(),
            ScoreValues::Wide(values) => values.capacity() * std::mem::size_of::<i64>(),
        };
        values + self.present.capacity() * std::mem::size_of::<u64>()
    }

    fn new(width: ScoreWidth) -> Self {
        Self {
            values: match width {
                ScoreWidth::Compact => ScoreValues::Compact(Vec::new()),
                ScoreWidth::Wide => ScoreValues::Wide(Vec::new()),
            },
            present: Vec::new(),
            len: 0,
        }
    }

    fn slots(&self) -> usize {
        match &self.values {
            ScoreValues::Compact(values) => values.len(),
            ScoreValues::Wide(values) => values.len(),
        }
    }

    fn get(&self, index: u32) -> Option<i64> {
        let index = index as usize;
        if self.present.get(index / 64).copied().unwrap_or(0) & (1 << (index % 64)) == 0 {
            return None;
        }
        Some(self.ranked(index as u32))
    }

    // Both sides of a merge and all order entries have a published score.
    // Avoid a random presence-bit load for each comparison and page row.
    fn ranked(&self, index: u32) -> i64 {
        let index = index as usize;
        match &self.values {
            ScoreValues::Compact(values) => i64::from(values[index]),
            ScoreValues::Wide(values) => values[index],
        }
    }

    fn set(&mut self, index: u32, previous: Option<i64>, value: Option<i64>) {
        let index = index as usize;
        if let Some(value) = value {
            // Skills are i32 and many aggregates also fit. Promote each
            // snapshot independently on its first out-of-range value.
            if let ScoreValues::Compact(values) = &self.values
                && i32::try_from(value).is_err()
            {
                let mut wide = Vec::with_capacity(values.capacity());
                wide.extend(values.iter().map(|&v| i64::from(v)));
                self.values = ScoreValues::Wide(wide);
            }
            match &mut self.values {
                ScoreValues::Compact(values) => {
                    if index >= values.len() {
                        grow_vec(values, index + 1);
                        values.resize(index + 1, 0);
                    }
                    values[index] = value as i32;
                }
                ScoreValues::Wide(values) => {
                    if index >= values.len() {
                        grow_vec(values, index + 1);
                        values.resize(index + 1, 0);
                    }
                    values[index] = value;
                }
            }
            if previous.is_none() {
                if index / 64 >= self.present.len() {
                    self.present.resize(index / 64 + 1, 0);
                }
                self.present[index / 64] |= 1 << (index % 64);
                self.len += 1;
            }
        } else if previous.is_some() {
            self.present[index / 64] &= !(1 << (index % 64));
            self.len -= 1;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum LeaderboardOp {
    Insert { new_xp: i64 },
    Update { old_xp: i64, new_xp: i64 },
    Remove { xp: i64 },
}

impl LeaderboardOp {
    fn previous_score(self) -> Option<i64> {
        match self {
            Self::Insert { .. } => None,
            Self::Update { old_xp, .. } => Some(old_xp),
            Self::Remove { xp } => Some(xp),
        }
    }

    fn latest_score(self) -> Option<i64> {
        match self {
            Self::Insert { new_xp } | Self::Update { new_xp, .. } => Some(new_xp),
            Self::Remove { .. } => None,
        }
    }
}

// The keys here are dense, server-assigned slots. Keep the separately
// addressable external player-ID registry on the standard hasher.
type PendingChanges = foldhash::HashMap<u32, LeaderboardOp>;

pub(super) struct BoardState {
    scores: Scores,
    pub(super) pending: PendingChanges,
}

struct WorkerTask {
    data: Weak<RwLock<LeaderboardInner>>,
    state: Weak<Mutex<BoardState>>,
    players: Weak<PlayerRegistry>,
}

/// One publisher per RankingSystem, not one allocating thread per board. Weak
/// task registrations must not keep dropped boards or the RankingSystem alive.
pub(super) struct RankingWorker {
    tasks: Arc<Mutex<Vec<WorkerTask>>>,
    wakeup: Sender<()>,
    published: tokio::sync::watch::Sender<u64>,
    stopping: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl RankingWorker {
    pub(super) fn new() -> Self {
        let tasks = Arc::new(Mutex::new(Vec::<WorkerTask>::new()));
        let worker_tasks = Arc::clone(&tasks);
        let (wakeup, rx) = bounded(1);
        let (published, _) = tokio::sync::watch::channel(0u64);
        let publication = published.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let thread = std::thread::spawn(move || {
            let mut last_refresh: Option<Instant> = None;
            let mut changes = PendingChanges::default();
            let mut ready = Vec::new();
            while rx.recv().is_ok() {
                // A stop arriving mid-pass needs another complete pass: an
                // already-visited board may have received its final update.
                let final_pass = stop.load(AtomicOrdering::Acquire);
                if let Some(last) = last_refresh
                    && let Some(wait) = RANK_REFRESH_INTERVAL.checked_sub(last.elapsed())
                {
                    std::thread::sleep(wait);
                }
                worker_tasks.lock().retain(|task| {
                    match (
                        task.data.upgrade(),
                        task.state.upgrade(),
                        task.players.upgrade(),
                    ) {
                        (Some(data), Some(state), Some(players)) => {
                            ready.push((data, state, players));
                            true
                        }
                        _ => false,
                    }
                });
                let mut published = false;
                for (data, state, players) in ready.drain(..) {
                    std::mem::swap(&mut changes, &mut state.lock().pending);
                    if !changes.is_empty() {
                        Leaderboard::apply_reused(&data, &players, &mut changes);
                        if changes.capacity() > MAX_RETAINED_PENDING_CAPACITY {
                            changes.shrink_to(PENDING_RESERVE);
                        }
                        published = true;
                    }
                }
                if published {
                    last_refresh = Some(Instant::now());
                    publication.send_modify(|revision| *revision = revision.wrapping_add(1));
                }
                if final_pass {
                    break;
                }
            }
        });
        Self {
            tasks,
            wakeup,
            published,
            stopping,
            thread: Mutex::new(Some(thread)),
        }
    }

    pub(super) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.published.subscribe()
    }

    pub(super) fn notify_publication(&self) {
        self.published
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    /// Call only after score producers stop. The final wake publishes pending
    /// updates before the thread exits; joining also releases its scratch buffers.
    pub(super) fn stop(&self) -> Option<std::thread::JoinHandle<()>> {
        self.stopping.store(true, AtomicOrdering::Release);
        let _ = self.wakeup.try_send(());
        self.thread.lock().take()
    }

    fn register(&self, board: &Leaderboard) {
        self.tasks.lock().push(WorkerTask {
            data: Arc::downgrade(&board.data),
            state: Arc::downgrade(&board.state),
            players: Arc::downgrade(&board.players),
        });
        let _ = self.wakeup.try_send(());
    }
}

/// A consistent published ranking. Scores are separate from the immediate score
/// array so reads never combine an old ordering with a newly updated score.
pub(super) struct LeaderboardInner {
    buckets: BucketLayout,
    scores: Scores,
    pub(super) order: RankOrder,
    updated_players: Vec<u32>,
    pub(super) bucket_counts: BTreeMap<i64, usize>,
}

impl LeaderboardInner {
    fn reserve_players(&mut self, count: usize) {
        self.scores.reserve_players(count);
        self.order.reserve(count);
        // This buffer is deliberately trimmed to 1,024 after publication.
        reserve_vec(&mut self.updated_players, count.min(1_024));
        // BTreeMap bucket nodes are allocated on demand; it has no reserve API.
    }

    fn new(width: ScoreWidth) -> Self {
        Self {
            buckets: BucketLayout::default(),
            scores: Scores::new(width),
            order: RankOrder::default(),
            updated_players: Vec::new(),
            bucket_counts: BTreeMap::new(),
        }
    }

    fn apply(&mut self, players: &PlayerIds, changes: &mut PendingChanges) {
        if changes.is_empty() {
            return;
        }
        // A whole-board merge scales with board size. Allow larger live
        // windows before paying for that scan on million-player boards.
        let sparse_limit = (self.order.len() / 1024).clamp(SPARSE_UPDATE_LIMIT, 1024);
        if changes.len() > sparse_limit && changes.len() <= self.order.len() / 64 {
            // A burst of small gains can exceed the threshold with very few
            // actual moves. Publish safe in-place changes first. Check each
            // against the *current* neighbor so two gains cannot cross unseen.
            changes.retain(|&index, op| {
                let LeaderboardOp::Update { old_xp, new_xp } = *op else {
                    return true;
                };
                let pos = self.order.position(index).unwrap();
                let moves = if new_xp > old_xp {
                    pos > 0 && !self.ahead(players, self.order.at(pos - 1), index, new_xp)
                } else {
                    pos + 1 < self.order.len()
                        && self.ahead(players, self.order.at(pos + 1), index, new_xp)
                };
                if !moves {
                    self.set_score(index, *op);
                }
                moves
            });
        }
        if changes.len() <= sparse_limit {
            self.apply_sparse(players, changes);
            return;
        }
        let mut updated = std::mem::take(&mut self.updated_players);
        updated.clear();
        updated.reserve(changes.len());
        for (&index, &op) in changes.iter() {
            self.set_score(index, op);
            if op.latest_score().is_some() {
                updated.push(index);
            }
        }
        let compare = |a: &u32, b: &u32| {
            self.scores
                .ranked(*b)
                .cmp(&self.scores.ranked(*a))
                .then_with(|| players.ids[*b as usize].cmp(&players.ids[*a as usize]))
        };
        // Sort only changed players, then merge with the unchanged ordering.
        // Avoid O(N log N) full re-sorts, or O(N) shifting for every single update.
        updated.sort_unstable_by(compare);
        self.order.merge(
            self.scores.slots(),
            changes.keys().copied(),
            &updated,
            |a, b| compare(&a, &b) == Ordering::Less,
        );
        updated.clear();
        if updated.capacity() > 1_024 {
            updated.shrink_to(1_024);
        }
        self.updated_players = updated;
        debug_assert_eq!(self.order.len(), self.scores.len);
        changes.clear();
    }

    fn set_score(&mut self, index: u32, op: LeaderboardOp) {
        // The single publisher applies coalesced batches in order. Even
        // during a handoff, the first previous score is the published one.
        let old = op.previous_score();
        debug_assert_eq!(self.scores.get(index), old);
        let new = op.latest_score();
        let old_bucket = old.map(|score| self.buckets.bucket_for(score));
        let new_bucket = new.map(|score| self.buckets.bucket_for(score));
        if old_bucket != new_bucket {
            if let Some(bucket) = old_bucket
                && let Some(count) = self.bucket_counts.get_mut(&bucket)
            {
                *count -= 1;
                if *count == 0 {
                    self.bucket_counts.remove(&bucket);
                }
            }
            if let Some(bucket) = new_bucket {
                *self.bucket_counts.entry(bucket).or_insert(0) += 1;
            }
        }
        self.scores.set(index, old, new);
    }

    fn ahead(&self, players: &PlayerIds, other: u32, index: u32, xp: i64) -> bool {
        self.scores
            .ranked(other)
            .cmp(&xp)
            .then_with(|| players.ids[other as usize].cmp(&players.ids[index as usize]))
            == Ordering::Greater
    }

    fn apply_sparse(&mut self, players: &PlayerIds, changes: &mut PendingChanges) {
        for (index, op) in changes.drain() {
            match op {
                LeaderboardOp::Update { old_xp, new_xp } => {
                    let old_position = self.order.position(index).unwrap();
                    let new_position = sparse_update_position(
                        &self.order,
                        old_position,
                        new_xp > old_xp,
                        |other| self.ahead(players, other, index, new_xp),
                    );
                    self.set_score(index, op);
                    self.order.relocate(old_position, new_position);
                }
                LeaderboardOp::Insert { new_xp } => {
                    let position = partition_point(0, self.order.len(), |i| {
                        self.ahead(players, self.order.at(i), index, new_xp)
                    });
                    self.set_score(index, op);
                    self.order.insert(index, position);
                }
                LeaderboardOp::Remove { .. } => {
                    let position = self.order.position(index).unwrap();
                    self.set_score(index, op);
                    self.order.remove(position);
                }
            }
        }
        debug_assert_eq!(self.order.len(), self.scores.len);
    }
}

pub(crate) struct Leaderboard {
    pub(super) players: Arc<PlayerRegistry>,
    pub(super) state: Arc<Mutex<BoardState>>,
    pub(super) data: Arc<RwLock<LeaderboardInner>>,
    tx: Sender<()>,
}

pub(super) struct BoardMemory {
    pub active_players: usize,
    pub score_slots: usize,
    pub buffer_bytes: usize,
    pub pending_changes: usize,
    pub pending_capacity: usize,
}

impl Default for Leaderboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Leaderboard {
    pub(super) fn reserve_players(&self, count: usize) {
        {
            let mut state = self.state.lock();
            state.scores.reserve_players(count);
            // Pending maps are swapped through the shared publisher and large
            // batches are trimmed there. Avoid full-player maps on every board.
            let pending_count = count.min(PENDING_RESERVE);
            let additional = pending_count.saturating_sub(state.pending.len());
            state.pending.reserve(additional);
        }
        self.data.write().reserve_players(count);
    }

    pub(super) fn memory_stats(&self) -> BoardMemory {
        let mut stats = {
            let state = self.state.lock();
            BoardMemory {
                active_players: state.scores.len,
                score_slots: state.scores.slots(),
                buffer_bytes: state.scores.buffer_bytes(),
                pending_changes: state.pending.len(),
                pending_capacity: state.pending.capacity(),
            }
        };
        let data = self.data.read();
        stats.buffer_bytes += data.scores.buffer_bytes()
            + data.order.buffer_bytes()
            + data.updated_players.capacity() * std::mem::size_of::<u32>();
        stats
    }
    pub fn new() -> Self {
        Self::with_players(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide)
    }

    pub(super) fn paused(players: Arc<PlayerRegistry>, width: ScoreWidth) -> (Self, Receiver<()>) {
        let (tx, rx) = bounded(1);
        (Self::build(players, width, tx), rx)
    }

    fn build(players: Arc<PlayerRegistry>, width: ScoreWidth, tx: Sender<()>) -> Self {
        let count = players.capacity_hint.load(AtomicOrdering::Relaxed);
        let board = Self {
            players,
            state: Arc::new(Mutex::new(BoardState {
                scores: Scores::new(width),
                pending: PendingChanges::default(),
            })),
            data: Arc::new(RwLock::new(LeaderboardInner::new(width))),
            tx,
        };
        board.reserve_players(count);
        board
    }

    #[cfg(test)]
    pub(super) fn with_worker(
        players: Arc<PlayerRegistry>,
        width: ScoreWidth,
        worker: &RankingWorker,
    ) -> Self {
        Self::with_worker_and_buckets(players, width, worker, BucketLayout::default())
    }

    pub(super) fn with_worker_and_buckets(
        players: Arc<PlayerRegistry>,
        width: ScoreWidth,
        worker: &RankingWorker,
        buckets: BucketLayout,
    ) -> Self {
        let board = Self::build(players, width, worker.wakeup.clone());
        board.data.write().buckets = buckets;
        worker.register(&board);
        board
    }

    pub(super) fn with_players(players: Arc<PlayerRegistry>, width: ScoreWidth) -> Self {
        let (board, rx) = Self::paused(players, width);
        let data = Arc::clone(&board.data);
        let state = Arc::clone(&board.state);
        let players = Arc::clone(&board.players);
        std::thread::spawn(move || Self::worker_loop(data, state, players, rx));
        board
    }

    pub(super) fn worker_loop(
        data: Arc<RwLock<LeaderboardInner>>,
        state: Arc<Mutex<BoardState>>,
        players: Arc<PlayerRegistry>,
        rx: Receiver<()>,
    ) {
        let mut last_refresh: Option<Instant> = None;
        let mut changes = PendingChanges::default();
        while rx.recv().is_ok() {
            if let Some(last_refresh) = last_refresh
                && let Some(wait) = RANK_REFRESH_INTERVAL.checked_sub(last_refresh.elapsed())
            {
                std::thread::sleep(wait);
            }
            std::mem::swap(&mut changes, &mut state.lock().pending);
            if !changes.is_empty() {
                Self::apply_reused(&data, &players, &mut changes);
                // Recycle normal batches rather than allocating/freeing a new
                // map across producer/worker threads every refresh. Do not keep
                // an unusually large startup map indefinitely.
                if changes.capacity() > MAX_RETAINED_PENDING_CAPACITY {
                    changes.shrink_to(PENDING_RESERVE);
                }
                last_refresh = Some(Instant::now());
            }
        }
    }

    // Deterministic tests and standalone benchmarks publish owned batches.
    #[allow(dead_code)]
    pub(super) fn apply_changes(
        data: &RwLock<LeaderboardInner>,
        players: &PlayerRegistry,
        mut changes: PendingChanges,
    ) {
        Self::apply_reused(data, players, &mut changes);
    }

    fn apply_reused(
        data: &RwLock<LeaderboardInner>,
        players: &PlayerRegistry,
        changes: &mut PendingChanges,
    ) {
        if !changes.is_empty() {
            // No producer holds the registry lock while locking board state.
            let mut data = data.write();
            let players = players.inner.read();
            data.apply(&players, changes);
        }
    }

    pub(crate) fn update(&self, user_id: i64, new_xp: i64) {
        if EXCLUDED_USERS_FROM_LEADERBOARD.contains(&user_id) {
            return;
        }
        let index = self.players.register(user_id);
        self.update_index(index, new_xp);
    }

    pub(crate) fn resolve_player(&self, user_id: i64) -> ResolvedPlayer<'_> {
        ResolvedPlayer {
            registry: self.players.as_ref(),
            index: (!EXCLUDED_USERS_FROM_LEADERBOARD.contains(&user_id))
                .then(|| self.players.register(user_id)),
        }
    }

    pub(crate) fn update_resolved(&self, player: &ResolvedPlayer<'_>, new_xp: i64) {
        if let Some(index) = player.index_for(self) {
            self.update_index(index, new_xp);
        }
    }

    fn update_index(&self, index: u32, new_xp: i64) {
        let mut state = self.state.lock();
        let old = state.scores.get(index);
        if old == Some(new_xp) {
            return;
        }
        state.scores.set(index, old, Some(new_xp));
        let wake = Self::queue_change(&mut state, index, old, Some(new_xp));
        drop(state);
        if wake {
            let _ = self.tx.try_send(());
        }
    }

    fn queue_change(
        state: &mut BoardState,
        index: u32,
        previous: Option<i64>,
        latest: Option<i64>,
    ) -> bool {
        use std::collections::hash_map::Entry;
        // The publisher swaps the entire pending map under this lock. The
        // first change after each swap schedules the next pass for this board.
        let was_empty = state.pending.is_empty();
        let entry = state.pending.entry(index);
        let previous = match &entry {
            Entry::Occupied(e) => e.get().previous_score(),
            Entry::Vacant(_) => previous,
        };
        if previous == latest {
            if let Entry::Occupied(e) = entry {
                e.remove();
            }
            false
        } else {
            let op = match (previous, latest) {
                (None, Some(new_xp)) => LeaderboardOp::Insert { new_xp },
                (Some(old_xp), Some(new_xp)) => LeaderboardOp::Update { old_xp, new_xp },
                (Some(xp), None) => LeaderboardOp::Remove { xp },
                (None, None) => unreachable!(),
            };
            entry.insert_entry(op);
            was_empty
        }
    }

    #[allow(dead_code)]
    pub(crate) fn has(&self, user_id: &i64) -> bool {
        self.get_value(user_id).is_some()
    }

    pub(crate) fn get_value(&self, user_id: &i64) -> Option<i64> {
        let index = self.players.get(*user_id)?;
        self.state.lock().scores.get(index)
    }

    /// Resolve a read-only roster once across boards, without registering unknown IDs.
    pub(crate) fn lookup_players(&self, ids: impl Iterator<Item = i64>) -> Vec<ResolvedPlayer<'_>> {
        let players = self.players.inner.read();
        ids.map(|id| ResolvedPlayer {
            registry: self.players.as_ref(),
            index: players.by_id.get(&id).copied(),
        })
        .collect()
    }

    pub(crate) fn read_scores(
        &self,
        players: &[ResolvedPlayer<'_>],
        scores: &mut Vec<Option<i64>>,
    ) {
        scores.clear();
        scores.reserve(players.len());
        let state = self.state.lock();
        scores.extend(
            players
                .iter()
                .map(|player| player.index_for(self).and_then(|i| state.scores.get(i))),
        );
    }

    /// Return the last published rank, not a read-your-write rank. In particular,
    /// a newly inserted player has a score immediately but no rank until the
    /// asynchronous publisher processes their insertion.
    pub(crate) fn get_rank(&self, user_id: i64) -> Option<usize> {
        let index = self.players.get(user_id)?;
        self.get_rank_index(index)
    }

    pub(super) fn get_rank_resolved(&self, player: &ResolvedPlayer<'_>) -> Option<usize> {
        player
            .index_for(self)
            .and_then(|index| self.get_rank_index(index))
    }

    fn get_rank_index(&self, index: u32) -> Option<usize> {
        self.state.lock().scores.get(index)?;
        let data = self.data.read();
        let staff = self.players.staff.read();
        if staff.pending {
            return None;
        }
        let position = data.order.position(index)?;
        // Keep the underlying scores current even while staff are hidden, so
        // removing a role restores the player without an XP or play-time update.
        let mut rank = position + 1;
        for &hidden in &staff.slots {
            if hidden == index {
                return None;
            }
            if data.order.position(hidden).is_some_and(|p| p < position) {
                rank -= 1;
            }
        }
        Some(rank)
    }

    #[allow(dead_code)]
    pub(crate) fn remove(&self, user_id: i64) {
        let Some(index) = self.players.get(user_id) else {
            return;
        };
        let mut state = self.state.lock();
        let Some(old) = state.scores.get(index) else {
            return;
        };
        state.scores.set(index, Some(old), None);
        let wake = Self::queue_change(&mut state, index, Some(old), None);
        drop(state);
        if wake {
            let _ = self.tx.try_send(());
        }
    }

    pub(crate) fn get_range(&self, offset: usize, limit: usize) -> Vec<LeaderboardEntry> {
        let data = self.data.read();
        let players = self.players.inner.read();
        let staff = self.players.staff.read();
        if staff.pending {
            return Vec::new();
        }
        // Skip directly to the raw offset, then compensate for hidden rows
        // in that prefix. This also keeps deep filtered pages cheap.
        let filtered_skip = if offset == 0 {
            0
        } else {
            staff
                .slots
                .iter()
                .filter_map(|&i| data.order.position(i))
                .filter(|&p| p < offset)
                .count()
        };
        let mut page = Vec::with_capacity(limit.min(data.order.len().saturating_sub(offset)));
        for index in data
            .order
            .iter_from(offset)
            .filter(|&index| {
                staff.slots.is_empty() || !staff.player_ids.contains(&players.ids[index as usize])
            })
            .skip(filtered_skip)
            .take(limit)
        {
            page.push(LeaderboardEntry {
                rank: offset + page.len() + 1,
                user_id: players.ids[index as usize],
                xp: data.scores.ranked(index),
            });
        }
        page
    }

    pub fn bucket_distribution(&self) -> Vec<BucketDistribution> {
        let data = self.data.read();
        data.bucket_counts
            .iter()
            .map(|(&bucket, &count)| {
                let (min_xp, max_xp) = data.buckets.bucket_bounds(bucket);
                BucketDistribution {
                    bucket,
                    min_xp,
                    max_xp,
                    count,
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn score_entries(&self) -> Vec<(i64, i64)> {
        let state = self.state.lock();
        let players = self.players.inner.read();
        (0..state.scores.slots())
            .filter_map(|index| {
                state
                    .scores
                    .get(index as u32)
                    .map(|xp| (players.ids[index], xp))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "synthetic ranking capacity and synchronous publication benchmark"]
    fn profile_rank_publication() {
        use std::hint::black_box;
        for n in [48_506usize, 1_000_000] {
            let players = Arc::new(PlayerRegistry::default());
            players.reserve_players(n);
            let (board, _rx) = Leaderboard::paused(players, ScoreWidth::Compact);
            // Coprime stride gives a different registration and ranking order.
            let xp = |i: usize| (i * 73_939 % n) as i64 * 32;
            let start = Instant::now();
            for i in 0..n {
                board.update(i as i64, xp(i));
            }
            flush(&board);
            println!("rank,{n},initial_ns,{}", start.elapsed().as_nanos());
            println!("rank,{n},bytes,{}", board.memory_stats().buffer_bytes);
            let start = Instant::now();
            let mut checksum = 0;
            for i in 0..500_000 {
                checksum += board.get_rank((i * 17_713 % n) as i64).unwrap();
            }
            println!(
                "rank,{n},lookup_ns,{},{}",
                start.elapsed().as_nanos() / 500_000,
                checksum
            );
            let start = Instant::now();
            for i in 0..10_000 {
                black_box(board.get_range(i * 7919 % (n - 100), 100));
            }
            println!("rank,{n},page_ns,{}", start.elapsed().as_nanos() / 10_000);
            for (name, batch, rounds, delta) in [
                ("local_1", 1, 20000, 1),
                ("local_128", 128, 1000, 1),
                ("local_256", 256, 32, 1),
                ("near_128", 128, 100, 160),
                ("jump_1", 1, 64, n as i64 * 32),
                ("jump_64", 64, 6, n as i64 * 32),
                ("jump_256", 256, 10, n as i64 * 32),
                ("bulk_5000", 5000, 10, n as i64 * 32),
            ] {
                let start = Instant::now();
                for pass in 0..rounds {
                    for j in 0..batch {
                        let i = ((pass / 2 * batch + j) * 17_713 + 321) % n;
                        board.update(i as i64, xp(i) + if pass % 2 == 0 { delta } else { 0 });
                    }
                    flush(&board);
                }
                println!(
                    "rank,{n},{name}_ns,{}",
                    start.elapsed().as_nanos() / rounds as u128
                );
                let page = board.get_range(0, n);
                assert_eq!(page.len(), n);
                for (i, entry) in page.iter().enumerate() {
                    assert_eq!(entry.xp, xp(entry.user_id as usize));
                    assert_eq!(entry.rank, i + 1);
                    if i != 0 {
                        assert!(page[i - 1].xp > entry.xp);
                    }
                }
            }
        }
    }

    #[test]
    fn excluded_users_cannot_enter_any_board_through_direct_or_resolved_updates() {
        let players = Arc::new(PlayerRegistry::default());
        let (wide, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Wide);
        let (skill, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Compact);

        for &id in EXCLUDED_USERS_FROM_LEADERBOARD.iter() {
            wide.update(id, 10_000);
            let player = wide.resolve_player(id);
            wide.update_resolved(&player, 20_000);
            skill.update_resolved(&player, 30_000);
            assert_eq!(wide.get_rank_resolved(&player), None);
            assert_eq!(skill.get_rank_resolved(&player), None);
        }
        assert_eq!(players.len(), 0);

        wide.update(1, 100);
        let allowed = wide.resolve_player(1);
        skill.update_resolved(&allowed, 200);
        flush(&wide);
        flush(&skill);
        assert_eq!(wide.get_range(0, 10).len(), 1);
        assert_eq!(skill.get_range(0, 10).len(), 1);
        assert_eq!(wide.get_rank(1), Some(1));
        assert_eq!(skill.get_rank(1), Some(1));
        for &id in EXCLUDED_USERS_FROM_LEADERBOARD.iter() {
            assert_eq!(wide.get_value(&id), None);
            assert_eq!(skill.get_value(&id), None);
            assert_eq!(wide.get_rank(id), None);
            assert_eq!(skill.get_rank(id), None);
        }
    }

    #[test]
    fn roster_reads_keep_order_and_absence_across_boards() {
        let players = Arc::new(PlayerRegistry::default());
        let (first, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Wide);
        let (second, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Compact);
        first.update(1, 0);
        second.update(2, -10);
        let roster = first.lookup_players([2, 1, 3, 2].into_iter());
        let mut scores = Vec::new();
        first.read_scores(&roster, &mut scores);
        assert_eq!(scores, [None, Some(0), None, None]);
        second.read_scores(&roster, &mut scores);
        assert_eq!(scores, [Some(-10), None, None, Some(-10)]);
        assert_eq!(players.len(), 2);
    }

    #[test]
    fn resolved_player_reuses_identity_but_reads_current_board_presence_and_rank() {
        let players = Arc::new(PlayerRegistry::default());
        let (first, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Wide);
        let player = first.resolve_player(7);
        assert_eq!(first.get_rank_resolved(&player), None);
        first.update_resolved(&player, 100);
        assert_eq!(
            first.get_rank_resolved(&player),
            None,
            "no rank until published"
        );
        first.update(8, 200);
        flush(&first);
        assert_eq!(first.get_rank_resolved(&player), Some(2));
        first.update(8, 0);
        flush(&first);
        assert_eq!(
            first.get_rank_resolved(&player),
            Some(1),
            "other players invalidate rank, not identity"
        );

        // Dynamically created boards and registry growth share the same stable
        // slot, but membership and published ranks remain independent per board.
        let (second, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Compact);
        assert_eq!(second.get_rank_resolved(&player), None);
        for id in 100..1000 {
            players.register(id);
        }
        second.update_resolved(&player, 300);
        flush(&second);
        assert_eq!(second.get_value(&7), Some(300));
        assert_eq!(second.get_rank_resolved(&player), Some(1));
        first.remove(7);
        assert_eq!(first.get_rank_resolved(&player), None);
        assert_eq!(second.get_rank_resolved(&player), Some(1));
        first.update_resolved(&player, -100);
        flush(&first);
        assert_eq!(first.get_rank_resolved(&player), first.get_rank(7));
        assert_eq!(first.get_value(&7), Some(-100));
    }

    #[test]
    #[should_panic(expected = "player handle belongs to another ranking system")]
    fn resolved_player_cannot_alias_another_registry_slot() {
        let (first, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        let (second, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        let player = first.resolve_player(7);
        second.update_resolved(&player, 100);
    }

    #[test]
    fn neighbor_fast_path_matches_directional_search_for_every_destination() {
        for len in 1..=64 {
            let mut sorted = RankOrder::default();
            for i in 0..len {
                sorted.insert(i, i as usize);
            }
            for old_position in 0..len as usize {
                for boundary in 0..=len {
                    // The predicate is true before the insertion boundary.
                    // Excluding the player's own slot adjusts downward moves.
                    let increasing = boundary as usize <= old_position;
                    let expected = if increasing {
                        boundary as usize
                    } else {
                        boundary as usize - 1
                    };
                    assert_eq!(
                        sparse_update_position(&sorted, old_position, increasing, |other| other
                            < boundary),
                        expected,
                        "len={len} old={old_position} boundary={boundary}",
                    );
                }
            }
        }
    }

    #[test]
    fn unchanged_position_needs_at_most_one_comparison() {
        let mut sorted = RankOrder::default();
        for i in 0..4096 {
            sorted.insert(i, i as usize);
        }
        for position in [0, 1, 2048, 4095] {
            for increasing in [true, false] {
                let mut comparisons = 0;
                let boundary = position + usize::from(!increasing);
                let result = sparse_update_position(&sorted, position, increasing, |other| {
                    comparisons += 1;
                    (other as usize) < boundary
                });
                assert_eq!(result, position);
                assert!(
                    comparisons <= 1,
                    "unchanged rank must not binary-search the board"
                );
            }
        }
    }

    #[test]
    fn custom_buckets_track_bulk_updates_moves_and_removals() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        board.data.write().buckets = BucketLayout::Fixed(std::num::NonZeroU32::new(1).unwrap());
        for id in 1..=150 {
            board.update(id, id);
        }
        let changes = std::mem::take(&mut board.state.lock().pending);
        Leaderboard::apply_changes(&board.data, &board.players, changes);
        let distribution = board.bucket_distribution();
        assert_eq!(distribution.len(), 150);
        for (level, bucket) in (1..=150).zip(distribution) {
            assert_eq!(
                (bucket.min_xp, bucket.max_xp, bucket.count),
                (level, level, 1)
            );
        }
        board.update(1, 150);
        board.remove(2);
        let changes = std::mem::take(&mut board.state.lock().pending);
        Leaderboard::apply_changes(&board.data, &board.players, changes);
        let distribution = board.bucket_distribution();
        assert_eq!(distribution.len(), 148);
        assert_eq!(distribution.last().unwrap().count, 2);
        assert_eq!(
            distribution
                .iter()
                .map(|bucket| bucket.count)
                .sum::<usize>(),
            149
        );
    }

    #[test]
    fn ranking_system_applies_bucket_config_to_aggregate_and_dynamic_boards() {
        let config =
            serde_json::from_str(r#"{"bucket_widths":{"level":5,"skill_1":100}}"#).unwrap();
        let system = super::super::RankingSystem::with_bucket_config(config);
        system.ensure_skill_leaderboard(1);
        system.ensure_skill_leaderboard(2);
        let bounds = |board: &Leaderboard| {
            let buckets = board.data.read().buckets;
            buckets.bucket_bounds(buckets.bucket_for(149))
        };
        assert_eq!(bounds(&system.level_leaderboard), (145, 149));
        assert_eq!(bounds(&system.global_leaderboard), (0, 999));
        assert_eq!(bounds(&system.skill_leaderboard(1).unwrap()), (100, 199));
        assert_eq!(bounds(&system.skill_leaderboard(2).unwrap()), (0, 999));
    }

    #[test]
    fn unchanged_rank_still_publishes_scores_and_bucket_changes() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        let mut expected = BTreeMap::from([(1, 1_000_000), (2, 5_000), (3, -1_000_000)]);
        for (&id, &xp) in &expected {
            board.update(id, xp);
        }
        flush(&board);
        for xp in [10_000, 100, -100, -5_000, 5_000] {
            board.update(2, xp);
            expected.insert(2, xp);
            flush(&board);
            assert_eq!(board.get_rank(2), Some(2));
            verify(&board, &expected);
        }
    }

    fn flush(board: &Leaderboard) {
        let changes = std::mem::take(&mut board.state.lock().pending);
        Leaderboard::apply_changes(&board.data, &board.players, changes);
    }

    fn verify(board: &Leaderboard, reference: &BTreeMap<i64, i64>) {
        let mut expected = reference
            .iter()
            .map(|(&id, &xp)| (xp, id))
            .collect::<Vec<_>>();
        expected.sort_unstable_by(|a, b| b.cmp(a));
        let actual = board.get_range(0, usize::MAX);
        assert_eq!(
            actual
                .iter()
                .map(|entry| (entry.xp, entry.user_id))
                .collect::<Vec<_>>(),
            expected
        );
        let mut buckets = BTreeMap::new();
        for (position, &(xp, id)) in expected.iter().enumerate() {
            assert_eq!(board.get_rank(id), Some(position + 1));
            assert_eq!(board.get_value(&id), Some(xp));
            assert_eq!(actual[position].rank, position + 1);
            *buckets
                .entry(BucketLayout::default().bucket_for(xp))
                .or_insert(0) += 1;
        }
        let data = board.data.read();
        assert_eq!(data.bucket_counts, buckets);
        assert_eq!(data.scores.len, reference.len());
        assert!(
            data.order
                .iter_from(0)
                .all(|index| data.scores.get(index).is_some())
        );
    }

    #[test]
    fn shared_indices_are_stable_and_absence_is_independent_for_each_board() {
        let players = Arc::new(PlayerRegistry::default());
        let (skill, _rx) = Leaderboard::paused(Arc::clone(&players), ScoreWidth::Compact);
        let (aggregate, _rx2) = Leaderboard::paused(Arc::clone(&players), ScoreWidth::Wide);
        skill.update(i64::MAX - 1, 0);
        aggregate.update(42, 100);
        aggregate.update(i64::MAX - 1, 200);
        let index = players.get(i64::MAX - 1).unwrap();
        assert_eq!(index, 0);
        assert_eq!(players.get(42), Some(1));
        assert!(skill.has(&(i64::MAX - 1)));
        assert!(!skill.has(&42));
        skill.remove(i64::MAX - 1);
        assert_eq!(players.get(i64::MAX - 1), Some(index));
        skill.update(-7, 10);
        skill.update(i64::MAX - 1, 0);
        assert_eq!(players.get(i64::MAX - 1), Some(index));
        assert_eq!(players.get(-7), Some(2));
        flush(&skill);
        flush(&aggregate);
        verify(&skill, &BTreeMap::from([(i64::MAX - 1, 0), (-7, 10)]));
        verify(
            &aggregate,
            &BTreeMap::from([(i64::MAX - 1, 200), (42, 100)]),
        );
    }

    #[test]
    fn equal_scores_are_ordered_by_real_player_id_not_registration_index() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        let mut expected = BTreeMap::new();
        for id in [300, -20, i64::MAX - 1, 0, 42] {
            board.update(id, 0);
            expected.insert(id, 0);
        }
        flush(&board);
        verify(&board, &expected);
        assert_eq!(board.get_rank(i64::MAX - 1), Some(1));
        assert_eq!(board.get_rank(-20), Some(5));
        let page = board.get_range(1, 2);
        assert_eq!(
            page.iter()
                .map(|entry| (entry.user_id, entry.rank))
                .collect::<Vec<_>>(),
            [(300, 2), (42, 3)]
        );
        assert!(board.get_range(usize::MAX, 10).is_empty());
    }

    #[test]
    fn skill_storage_is_narrow_and_unexpected_wide_scores_are_not_truncated() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        board.update(1, i64::from(i32::MAX));
        board.update(2, i64::from(i32::MIN));
        flush(&board);
        assert!(matches!(
            board.state.lock().scores.values,
            ScoreValues::Compact(_)
        ));
        assert!(matches!(
            board.data.read().scores.values,
            ScoreValues::Compact(_)
        ));
        board.update(3, i64::from(i32::MAX) + 1);
        flush(&board);
        assert!(matches!(
            board.state.lock().scores.values,
            ScoreValues::Wide(_)
        ));
        assert!(matches!(
            board.data.read().scores.values,
            ScoreValues::Wide(_)
        ));
        verify(
            &board,
            &BTreeMap::from([
                (1, i64::from(i32::MAX)),
                (2, i64::from(i32::MIN)),
                (3, i64::from(i32::MAX) + 1),
            ]),
        );
    }

    #[test]
    fn aggregates_preserve_all_i64_scores_and_zero_membership() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        let expected = BTreeMap::from([
            (1, i64::MAX),
            (2, i64::MIN),
            (3, 0),
            (4, i64::from(i32::MAX) + 5),
        ]);
        for (&id, &xp) in &expected {
            board.update(id, xp);
        }
        flush(&board);
        verify(&board, &expected);
        assert!(
            board
                .bucket_distribution()
                .iter()
                .any(|bucket| bucket.max_xp == i64::MAX)
        );
        assert_eq!(board.get_value(&5), None);
        assert_eq!(board.get_rank(5), None);
    }

    #[test]
    fn presence_bitset_and_rank_tombstones_work_across_word_boundaries() {
        let players = Arc::new(PlayerRegistry::default());
        for id in 0..150 {
            players.register(id);
        }
        let (board, _rx) = Leaderboard::paused(players, ScoreWidth::Compact);
        let mut expected = BTreeMap::new();
        for id in [0, 63, 64, 65, 127, 128, 149] {
            board.update(id, 0);
            expected.insert(id, 0);
        }
        flush(&board);
        for id in [63, 64, 128] {
            board.remove(id);
            expected.remove(&id);
        }
        flush(&board);
        verify(&board, &expected);
        for id in [1, 62, 63, 64, 66, 126, 128, 148] {
            assert_eq!(board.get_value(&id), None);
            assert_eq!(board.get_rank(id), None);
        }
        board.update(64, 0);
        expected.insert(64, 0);
        flush(&board);
        verify(&board, &expected);
    }

    #[test]
    fn published_scores_and_ordering_stay_consistent_while_updates_are_pending() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        board.update(1, 100);
        board.update(2, 200);
        flush(&board);
        board.update(1, 300);
        assert_eq!(board.get_value(&1), Some(300));
        assert_eq!(board.get_rank(1), Some(2));
        assert_eq!(
            board
                .get_range(0, 2)
                .iter()
                .map(|entry| (entry.user_id, entry.xp))
                .collect::<Vec<_>>(),
            [(2, 200), (1, 100)]
        );
        flush(&board);
        verify(&board, &BTreeMap::from([(1, 300), (2, 200)]));
    }

    #[test]
    fn new_player_can_receive_experience_updates_before_their_first_rank_is_published() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        board.update(1, 100);
        flush(&board);
        assert_eq!(board.get_rank(2), None); // handler's prev_rank
        board.update(2, 150);
        assert_eq!(board.get_value(&2), Some(150));
        assert_eq!(board.get_rank(2), None); // handler's immediate post_rank
        board.update(2, 200); // another live update before first publication
        assert_eq!(board.get_rank(2), None);
        flush(&board);
        assert_eq!(board.get_rank(2), Some(1));
        assert_eq!(board.get_rank(1), Some(2));
        verify(&board, &BTreeMap::from([(1, 100), (2, 200)]));
    }

    #[test]
    fn batched_merges_match_a_full_sort_after_mixed_changes_and_removals() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        let mut reference = BTreeMap::new();
        let mut seed = 42u64;
        for step in 0..10_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let id = ((seed >> 32) % 150) as i64 * 1_000_000_000_000;
            if seed.is_multiple_of(5) {
                board.remove(id);
                reference.remove(&id);
            } else {
                let xp = ((seed >> 16) % 100_000) as i64;
                board.update(id, xp);
                reference.insert(id, xp);
            }
            if step % 17 == 0 {
                flush(&board);
                verify(&board, &reference);
            }
        }
        flush(&board);
        verify(&board, &reference);
    }

    #[test]
    fn adjacent_gains_cannot_cross_unnoticed_in_a_mostly_stationary_batch() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
        let mut reference = (0..20_000)
            .map(|id| (id, id * 100))
            .collect::<BTreeMap<_, _>>();
        for (&id, &xp) in &reference {
            board.update(id, xp);
        }
        flush(&board);
        for moving in [2, 280] {
            let mut change = |id, xp| {
                board.update(id, xp);
                reference.insert(id, xp);
            };
            for id in 0..300 {
                // The two players in each pair pass one another while both
                // new scores are still inside the old pair's interval.
                let delta = if id >= moving {
                    moving
                } else if id % 2 == 0 {
                    80
                } else {
                    -80
                };
                change(id, id * 100 + delta);
            }
            flush(&board);
            verify(&board, &reference);
        }
    }

    #[test]
    fn wrapped_blocks_stay_exact_across_bulk_merges_ties_and_staff_changes() {
        let players = Arc::new(PlayerRegistry::default());
        players.replace_staff(HashSet::from([5, 600, 1500, 2047, 9999]));
        let (board, _rx) = Leaderboard::paused(players.clone(), ScoreWidth::Compact);
        let mut reference = BTreeMap::new();
        for id in 0..2048 {
            board.update(id, id);
            reference.insert(id, id);
        }
        flush(&board);
        board.update(0, 3000);
        reference.insert(0, 3000);
        flush(&board);
        let visible: Vec<_> = std::iter::once(0)
            .chain((1..2048).rev())
            .filter(|id| ![5, 600, 1500, 2047].contains(id))
            .collect();
        for offset in [0, 1, 508, 512, 1024, 2010, 2044, usize::MAX] {
            let page = board.get_range(offset, 100);
            assert!(
                page.iter()
                    .map(|r| r.user_id)
                    .eq(visible.iter().copied().skip(offset).take(100))
            );
            for entry in page {
                assert_eq!(board.get_rank(entry.user_id), Some(entry.rank));
            }
        }
        assert_eq!(board.get_rank(1500), None);
        players.replace_staff(HashSet::new());
        verify(&board, &reference);
        board.remove(0);
        reference.remove(&0);
        flush(&board);
        verify(&board, &reference);

        let mut seed = 42u64;
        for pass in 0..200 {
            for _ in 0..if pass % 8 == 7 { 500 } else { 64 } {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let id = (seed >> 32) as i64 % 4096;
                if seed.is_multiple_of(5) {
                    board.remove(id);
                    reference.remove(&id);
                } else {
                    let xp = ((seed >> 16) % 70) as i64 - 10;
                    board.update(id, xp);
                    reference.insert(id, xp);
                }
            }
            flush(&board);
            verify(&board, &reference);
        }
    }

    #[test]
    fn ranking_system_shares_one_registry_for_all_aggregate_and_dynamic_skill_boards() {
        let system = super::super::RankingSystem::default();
        system.ensure_skill_leaderboard(10);
        system.ensure_skill_leaderboard(11);
        let skill = system.skill_leaderboard(10).unwrap();
        skill.update(123, 0);
        for board in [
            &system.global_leaderboard,
            &system.profession_leaderboard,
            &system.adventure_leaderboard,
            &system.xp_per_hour,
            &system.level_leaderboard,
            &system.time_played,
            &system.time_signed_in,
        ] {
            assert!(Arc::ptr_eq(&skill.players, &board.players));
            board.update(123, i64::from(i32::MAX) + 1);
            assert_eq!(board.players.get(123), skill.players.get(123));
        }
        assert!(Arc::ptr_eq(
            &skill.players,
            &system.skill_leaderboard(11).unwrap().players
        ));
        drop(skill);
        system.ensure_skill_leaderboard(10);
        assert_eq!(
            system.skill_leaderboard(10).unwrap().get_value(&123),
            Some(0)
        );
    }
    #[test]
    fn skill_board_handles_cover_dense_and_sparse_ids_without_retaining_locks() {
        let system = super::super::RankingSystem::default();
        let ids = [i64::MIN, -1, 0, 63, 64, i64::MAX];
        let boards = ids.map(|id| system.ensure_skill_leaderboard(id));
        let snapshot = system.skill_boards();
        assert_eq!(snapshot.len(), ids.len());
        for (id, board) in ids.into_iter().zip(boards) {
            let lookup = system.skill_leaderboard(id).unwrap();
            let (_, saved) = snapshot.iter().find(|(key, _)| *key == id).unwrap();
            assert!(Arc::ptr_eq(&board, &lookup));
            assert!(Arc::ptr_eq(&board, saved));
            assert!(system.sparse_skill_leaderboards.try_write().is_some());
            board.update(123, 42);
            assert_eq!(lookup.get_value(&123), Some(42));
            assert_eq!(saved.get_value(&123), Some(42));
        }
    }

    #[test]
    fn concurrent_skill_board_creation_returns_the_same_board() {
        let system = super::super::RankingSystem::default();
        let barrier = std::sync::Barrier::new(8);
        let boards = std::thread::scope(|scope| {
            let threads = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        [10, -1].map(|id| system.ensure_skill_leaderboard(id))
                    })
                })
                .collect::<Vec<_>>();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(system.skill_boards().len(), 2);
        for pair in &boards {
            assert!(Arc::ptr_eq(&boards[0][0], &pair[0]));
            assert!(Arc::ptr_eq(&boards[0][1], &pair[1]));
        }
    }

    #[test]
    fn production_sized_boards_use_compact_array_payloads() {
        use std::mem::size_of;
        fn score_bytes(scores: &Scores) -> usize {
            let values = match &scores.values {
                ScoreValues::Compact(values) => values.capacity() * size_of::<i32>(),
                ScoreValues::Wide(values) => values.capacity() * size_of::<i64>(),
            };
            values + scores.present.capacity() * size_of::<u64>()
        }
        fn array_bytes(board: &Leaderboard) -> usize {
            let state = board.state.lock();
            let data = board.data.read();
            score_bytes(&state.scores)
                + score_bytes(&data.scores)
                + data.order.buffer_bytes()
                + data.updated_players.capacity() * size_of::<u32>()
        }
        const PLAYERS: usize = 48_506;
        let players = Arc::new(PlayerRegistry::default());
        let (skill, _rx) = Leaderboard::paused(Arc::clone(&players), ScoreWidth::Compact);
        let (aggregate, _rx2) = Leaderboard::paused(players, ScoreWidth::Wide);
        for id in 0..PLAYERS as i64 {
            skill.update(id, id % 10_000);
            aggregate.update(id, id * 100_000);
        }
        for board in [&skill, &aggregate] {
            flush(board);
            for id in 0..=SPARSE_UPDATE_LIMIT as i64 {
                board.update(id, 100_000 + id);
            }
            flush(board);
            assert_eq!(board.get_range(0, usize::MAX).len(), PLAYERS);
        }
        let skill_bytes = array_bytes(&skill);
        let aggregate_bytes = array_bytes(&aggregate);
        println!(
            "{PLAYERS} players: skill array payload = {skill_bytes} bytes; aggregate array payload = {aggregate_bytes} bytes (excludes shared registry, pending changes, allocator overhead)"
        );
        assert!(skill_bytes < PLAYERS * 32);
        assert!(aggregate_bytes < PLAYERS * 48);
    }

    #[test]
    fn sparse_updates_cross_ties_and_preserve_unaffected_rank_positions() {
        let (board, _rx) =
            Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Wide);
        let mut reference = (1..=500)
            .map(|id| (id, id / 10))
            .collect::<BTreeMap<_, _>>();
        for (&id, &xp) in &reference {
            board.update(id, xp);
        }
        flush(&board);
        for (id, xp) in [
            (1, 100),
            (500, -100),
            (250, 25),
            (251, 25),
            (1, 0),
            (500, 50),
            (499, 0),
        ] {
            board.update(id, xp);
            reference.insert(id, xp);
            flush(&board);
            verify(&board, &reference);
        }
        for id in [1, 250, 500] {
            board.remove(id);
            reference.remove(&id);
            flush(&board);
            verify(&board, &reference);
        }
    }

    #[test]
    fn both_sides_of_sparse_batch_threshold_match_full_sort() {
        for batch_size in [
            SPARSE_UPDATE_LIMIT - 1,
            SPARSE_UPDATE_LIMIT,
            SPARSE_UPDATE_LIMIT + 1,
        ] {
            let (board, _rx) =
                Leaderboard::paused(Arc::new(PlayerRegistry::default()), ScoreWidth::Compact);
            let mut reference = (1..=600)
                .map(|id| (id, id * 10))
                .collect::<BTreeMap<_, _>>();
            for (&id, &xp) in &reference {
                board.update(id, xp);
            }
            flush(&board);
            for id in 1..=batch_size as i64 {
                if id % 3 == 0 {
                    board.remove(id);
                    reference.remove(&id);
                } else {
                    board.update(id, 10_000 - id);
                    reference.insert(id, 10_000 - id);
                }
            }
            flush(&board);
            verify(&board, &reference);
        }
    }

    fn wait_for(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "shared ranking worker did not finish"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn publication_notification_follows_applied_rankings() {
        let worker = RankingWorker::new();
        let mut published = worker.subscribe();
        let board = Leaderboard::with_worker(
            Arc::new(PlayerRegistry::default()),
            ScoreWidth::Wide,
            &worker,
        );
        board.update(42, 100);
        wait_for(|| published.has_changed().unwrap());
        published.borrow_and_update();
        assert_eq!(board.get_rank(42), Some(1));
        assert_eq!(board.get_range(0, 1)[0].xp, 100);
        worker.stop().unwrap().join().unwrap();
    }

    #[test]
    fn shared_worker_publishes_independent_boards_and_dynamic_registrations() {
        let worker = RankingWorker::new();
        let players = Arc::new(PlayerRegistry::default());
        let first = Leaderboard::with_worker(Arc::clone(&players), ScoreWidth::Compact, &worker);
        let second = Leaderboard::with_worker(Arc::clone(&players), ScoreWidth::Wide, &worker);
        for id in 1..=300 {
            first.update(id, id);
            second.update(id, id * 2);
        }
        wait_for(|| first.data.read().order.len() == 300 && second.data.read().order.len() == 300);
        let third = Leaderboard::with_worker(players, ScoreWidth::Compact, &worker);
        first.update(1, 0);
        second.remove(1);
        third.update(1, 500);
        wait_for(|| {
            first
                .get_range(299, 1)
                .first()
                .is_some_and(|entry| entry.user_id == 1 && entry.xp == 0)
                && second.data.read().order.len() == 299
                && third.get_rank(1) == Some(1)
        });
        verify(
            &first,
            &(1..=300)
                .map(|id| (id, if id == 1 { 0 } else { id }))
                .collect(),
        );
        verify(&second, &(2..=300).map(|id| (id, id * 2)).collect());
        verify(&third, &BTreeMap::from([(1, 500)]));
    }

    #[test]
    fn stopping_shared_worker_publishes_pending_changes_and_joins() {
        let worker = RankingWorker::new();
        let board = Leaderboard::with_worker(
            Arc::new(PlayerRegistry::default()),
            ScoreWidth::Compact,
            &worker,
        );
        for id in 1..=100 {
            board.update(id, id);
        }
        worker.stop().unwrap().join().unwrap();
        assert_eq!(board.get_rank(100), Some(1));
        assert!(board.state.lock().pending.is_empty());
        assert!(worker.stop().is_none());
    }

    #[test]
    fn stop_during_publication_refreshes_already_visited_boards() {
        let worker = RankingWorker::new();
        let players = Arc::new(PlayerRegistry::default());
        let first = Leaderboard::with_worker(players.clone(), ScoreWidth::Compact, &worker);
        let second = Leaderboard::with_worker(players, ScoreWidth::Compact, &worker);
        let blocked = second.data.write();
        first.update(1, 1);
        second.update(2, 2);
        // The publisher has visited first and drained second's pending map,
        // but is blocked applying second. Queue first's final score now.
        wait_for(|| first.get_rank(1) == Some(1) && second.state.lock().pending.is_empty());
        first.update(1, 9);
        let thread = worker.stop().unwrap();
        drop(blocked);
        thread.join().unwrap();
        assert_eq!(first.get_range(0, 1)[0].xp, 9);
        assert!(first.state.lock().pending.is_empty());
    }

    #[test]
    fn shared_worker_does_not_keep_dropped_boards_alive() {
        let worker = RankingWorker::new();
        let board = Leaderboard::with_worker(
            Arc::new(PlayerRegistry::default()),
            ScoreWidth::Compact,
            &worker,
        );
        board.update(1, 100);
        let data = Arc::downgrade(&board.data);
        let state = Arc::downgrade(&board.state);
        drop(board);
        wait_for(|| data.upgrade().is_none() && state.upgrade().is_none());
        let _ = worker.wakeup.try_send(());
        wait_for(|| worker.tasks.lock().is_empty());
    }

    #[test]
    fn board_can_outlive_scheduler_owner_without_losing_pending_changes() {
        let worker = RankingWorker::new();
        let board = Leaderboard::with_worker(
            Arc::new(PlayerRegistry::default()),
            ScoreWidth::Compact,
            &worker,
        );
        drop(worker);
        board.update(1, 0);
        board.update(1, 100);
        wait_for(|| {
            board
                .get_range(0, 1)
                .first()
                .is_some_and(|entry| entry.xp == 100)
        });
        verify(&board, &BTreeMap::from([(1, 100)]));
    }

    #[test]
    fn memory_stats_expose_sparse_slot_overhead_and_all_array_buffers() {
        let players = Arc::new(PlayerRegistry::default());
        for id in 0..1_000 {
            players.register(id);
        }
        let (board, _rx) = Leaderboard::paused(players, ScoreWidth::Compact);
        board.update(999, 0);
        let pending = board.memory_stats();
        assert_eq!(pending.active_players, 1);
        assert_eq!(pending.score_slots, 1_000);
        assert_eq!(pending.pending_changes, 1);
        flush(&board);
        let published = board.memory_stats();
        assert_eq!(published.active_players, 1);
        assert_eq!(published.pending_changes, 0);
        assert!(published.buffer_bytes > pending.buffer_bytes);
        assert!(published.buffer_bytes >= 1_000 * (4 + 4 + 4));
    }

    #[test]
    fn capacity_hint_reserves_without_creating_players_or_scores() {
        let players = Arc::new(PlayerRegistry::default());
        players.reserve_players(1_000);
        let (board, _rx) = Leaderboard::paused(Arc::clone(&players), ScoreWidth::Compact);
        assert_eq!(players.len(), 0);
        assert!(players.inner.read().ids.capacity() >= 1_000);
        assert!(players.inner.read().by_id.capacity() >= 1_000);
        assert_eq!(board.memory_stats().active_players, 0);
        assert_eq!(board.memory_stats().score_slots, 0);
        assert!(board.get_range(0, 10).is_empty());
        assert!(board.state.lock().pending.capacity() >= 1_000);
        let before = board.memory_stats().buffer_bytes;
        for id in 0..1_000 {
            board.update(id, id);
        }
        flush(&board);
        assert_eq!(board.memory_stats().buffer_bytes, before);
        verify(&board, &(0..1_000).map(|id| (id, id)).collect());
    }

    #[test]
    fn one_extra_player_does_not_double_all_reserved_arrays() {
        let players = Arc::new(PlayerRegistry::default());
        players.reserve_players(48_506);
        let (board, _rx) = Leaderboard::paused(players, ScoreWidth::Compact);
        for id in 0..48_506 {
            board.update(id, id);
        }
        flush(&board);
        let before = board.memory_stats().buffer_bytes;
        assert!(before < 48_506 * 17);
        board.update(48_506, 48_506);
        flush(&board);
        assert_eq!(board.get_rank(48_506), Some(1));
        assert!(board.memory_stats().buffer_bytes < before * 6 / 5);
    }

    #[test]
    fn capacity_hint_can_be_exceeded_or_applied_to_populated_boards() {
        let players = Arc::new(PlayerRegistry::default());
        players.reserve_players(1);
        let (board, _rx) = Leaderboard::paused(Arc::clone(&players), ScoreWidth::Wide);
        for id in 0..200 {
            board.update(id, id);
        }
        flush(&board);
        let expected = (0..200).map(|id| (id, id)).collect();
        verify(&board, &expected);
        players.reserve_players(1_000);
        board.reserve_players(1_000);
        let bytes = board.memory_stats().buffer_bytes;
        board.reserve_players(0);
        assert_eq!(board.memory_stats().buffer_bytes, bytes);
        verify(&board, &expected);
    }

    #[test]
    fn ranking_system_hint_reaches_existing_and_future_skill_boards() {
        let system = super::super::RankingSystem::default();
        system.ensure_skill_leaderboard(1);
        system.reserve_player_capacity(1_000);
        system.ensure_skill_leaderboard(2);
        assert_eq!(system.players.len(), 0);
        for board in [
            &system.global_leaderboard,
            &system.profession_leaderboard,
            &system.adventure_leaderboard,
            &system.level_leaderboard,
            &system.xp_per_hour,
            &system.time_played,
            &system.time_signed_in,
        ] {
            assert!(board.data.read().order.buffer_bytes() >= 8_000);
            assert_eq!(board.memory_stats().active_players, 0);
        }
        for id in [1, 2] {
            let board = system.skill_leaderboard(id).unwrap();
            assert!(board.data.read().order.buffer_bytes() >= 8_000);
            assert_eq!(board.memory_stats().score_slots, 0);
        }
    }
}
