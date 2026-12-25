use crate::AppState;
use crate::leaderboard::experience_to_level;
use crate::websocket::batched_worker::BatchedWorker;
use crate::websocket::snapshot_write;
use crate::websocket::worker_channel::{UnboundedReceiver, UnboundedSender};
use crate::websocket::{BroadcastTopics, OutboundWebSocketMessages, SpacetimeUpdateMessages};
use entity::shared::Region;
use game_module::module_bindings::{ExperienceStack, ExperienceState};
use migration::sea_query;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, ExprTrait, QueryFilter, Statement,
    TransactionTrait,
};
use std::collections::{HashMap, HashSet};
use std::ops::AddAssign;
use std::time::Duration;
use tokio::sync::mpsc::{Sender, channel};

enum ExperienceStateDbOperation {
    Upsert(
        Vec<::entity::experience_state::Model>,
        Vec<ObservedClaimExperience>,
    ),
    Delete(Vec<(i64, i32)>),
    Barrier(tokio::sync::oneshot::Sender<()>),
}

#[derive(Clone, Debug)]
struct ObservedClaimExperience {
    recorded_at: chrono::DateTime<chrono::Utc>,
    player_id: i64,
    skill_id: i32,
    previous_experience: i32,
    experience: i32,
    region: Region,
    location: crate::claims::claim_location::ClaimAtLocation,
}

/// The database key deliberately excludes region, just like the table's primary
/// key. Keep only the last pending operation for each key, across all regions.
#[derive(Default)]
struct PendingExperienceWrites {
    upserts: HashMap<(i64, i32), ::entity::experience_state::Model>,
    deletes: HashSet<(i64, i32)>,
    claim_history: Vec<ObservedClaimExperience>,
}

impl PendingExperienceWrites {
    fn upsert(&mut self, model: ::entity::experience_state::Model) {
        let key = (model.entity_id, model.skill_id);
        self.deletes.remove(&key);
        self.upserts.insert(key, model);
    }

    fn delete(&mut self, key: (i64, i32)) {
        self.upserts.remove(&key);
        self.deletes.insert(key);
    }
}

#[derive(Clone, Copy)]
struct SkillCalculation<'a> {
    level: i32,
    desc: Option<&'a entity::skill_desc::Model>,
}

enum StackChange {
    Unchanged,
    Single(usize),
    General,
}

fn stack_change(old: &[ExperienceStack], new: &[ExperienceStack]) -> StackChange {
    if old.len() != new.len() {
        return StackChange::General;
    }
    let Some(i) = old.iter().zip(new).position(|(a, b)| a != b) else {
        return StackChange::Unchanged;
    };
    if old[i].skill_id == new[i].skill_id && old[i + 1..] == new[i + 1..] {
        StackChange::Single(i)
    } else {
        StackChange::General
    }
}

// Only changed boards get a new value. Values are absolute, even when a
// board is missing, stale, or skill categories have changed since the last row.
#[derive(Default)]
struct ChangedTotals {
    xp: Option<i64>,
    level: Option<i64>,
    profession: Option<i64>,
    adventure: Option<i64>,
}

#[derive(Default)]
struct StackTotals {
    xp: i64,
    level: i64,
    profession: i64,
    adventure: i64,
}

impl StackTotals {
    fn add(&mut self, stack: &ExperienceStack, calc: SkillCalculation<'_>) {
        let xp = i64::from(stack.quantity);
        self.xp += xp;
        self.level += i64::from(calc.level);
        match calc.desc.map(|s| s.skill_category) {
            Some(1) => self.profession += xp,
            Some(2) => self.adventure += xp,
            _ => {}
        }
    }
}

fn visit_changed_skills(
    old: &[ExperienceStack],
    new: &[ExperienceStack],
    change: StackChange,
    skills: &crate::skill_descriptions::SkillDefinitions,
    mut visit: impl FnMut(&ExperienceStack, &ExperienceStack, i32, SkillCalculation<'_>),
) -> ChangedTotals {
    let describe = |es: &ExperienceStack| skills.get(&i64::from(es.skill_id));
    let level = |es: &ExperienceStack| experience_to_level(i64::from(es.quantity));
    let calculate = |es: &ExperienceStack| SkillCalculation {
        level: level(es),
        desc: describe(es),
    };
    if let StackChange::Single(i) = change {
        let calc = calculate(&new[i]);
        let old_level = level(&old[i]);
        visit(&old[i], &new[i], old_level, calc);
        let mut totals = ChangedTotals {
            xp: Some(new.iter().map(|es| i64::from(es.quantity)).sum()),
            ..Default::default()
        };
        if calc.level != old_level {
            totals.level = Some(new.iter().map(|es| i64::from(level(es))).sum());
        }
        if let Some(category @ (1 | 2)) = calc.desc.map(|s| s.skill_category) {
            let sum = new
                .iter()
                .filter(|es| skills.category(es.skill_id) == Some(category))
                .map(|es| i64::from(es.quantity))
                .sum();
            if category == 1 {
                totals.profession = Some(sum);
            } else {
                totals.adventure = Some(sum);
            }
        }
        return totals;
    }

    // Reorder, add/remove, or multiple changed quantities. Count each stack
    // once on its own side; notify matched skills in the original old order.
    let mut before = StackTotals::default();
    let mut after = StackTotals::default();
    for i in 0..old.len().max(new.len()) {
        let indexed = new.get(i).map(|es| {
            let calc = calculate(es);
            after.add(es, calc);
            (es, calc)
        });
        let Some(es) = old.get(i) else { continue };
        let matched = indexed
            .filter(|(next, _)| next.skill_id == es.skill_id)
            .or_else(|| {
                new.iter()
                    .find(|next| next.skill_id == es.skill_id)
                    .map(|next| (next, calculate(next)))
            });
        if let Some((next, calc)) = matched {
            if next.quantity == es.quantity {
                before.add(es, calc);
            } else {
                let old_level = level(es);
                before.add(
                    es,
                    SkillCalculation {
                        level: old_level,
                        ..calc
                    },
                );
                visit(es, next, old_level, calc);
            }
        } else {
            before.add(es, calculate(es));
        }
    }
    ChangedTotals {
        xp: (after.xp != before.xp).then_some(after.xp),
        level: (after.level != before.level).then_some(after.level),
        profession: (after.profession != before.profession).then_some(after.profession),
        adventure: (after.adventure != before.adventure).then_some(after.adventure),
    }
}

pub(crate) struct ExperienceStateWorker {
    rx: UnboundedReceiver<SpacetimeUpdateMessages<ExperienceState>>,
    tx: UnboundedSender<SpacetimeUpdateMessages<ExperienceState>>,
    global_app_state: AppState,
    batch_size: usize,
    time_limit: Duration,
    db_tx: Sender<ExperienceStateDbOperation>,
    pending: PendingExperienceWrites,
}

/// Flatten lazily: do not allocate a second region-wide experience row vector.
fn initial_experience_rows(
    state: &AppState,
    data: Vec<ExperienceState>,
    region: Region,
) -> impl Iterator<Item = ::entity::experience_state::Model> + Send + '_ {
    data.into_iter().flat_map(move |value| {
        let id = value.entity_id as i64;
        let mut total_exp = 0;
        let mut total_level = 0;
        let mut profession_exp = 0;
        let mut adventure_exp = 0;
        let skills = state.skill_desc.read();
        for stack in &value.experience_stacks {
            total_exp += i64::from(stack.quantity);
            total_level += i64::from(experience_to_level(i64::from(stack.quantity)));
            if let Some(skill) = skills.get(&i64::from(stack.skill_id)) {
                match skill.skill_category {
                    1 => profession_exp += i64::from(stack.quantity),
                    2 => adventure_exp += i64::from(stack.quantity),
                    _ => {}
                }
            }
        }
        drop(skills);
        // A snapshot must also initialize players absent from the startup DB
        // load. Board updates already skip scores that have not changed.
        if state.ranking_system.global_leaderboard.get_value(&id) != Some(total_exp) {
            state
                .ranking_system
                .global_leaderboard
                .update(id, total_exp);
            let xp_per_hour = state
                .player_state
                .get(&id)
                .filter(|player| player.time_signed_in >= 3_600)
                .map_or(0, |player| {
                    total_exp / (i64::from(player.time_signed_in) / 3_600)
                });
            state.ranking_system.xp_per_hour.update(id, xp_per_hour);
        }
        state
            .ranking_system
            .level_leaderboard
            .update(id, total_level);
        state
            .ranking_system
            .adventure_leaderboard
            .update(id, adventure_exp);
        state
            .ranking_system
            .profession_leaderboard
            .update(id, profession_exp);
        value
            .experience_stacks
            .into_iter()
            .map(move |stack| ::entity::experience_state::Model {
                entity_id: id,
                skill_id: stack.skill_id,
                experience: stack.quantity,
                region,
            })
    })
}

fn notify_history(state: &AppState, history: &[ObservedClaimExperience]) {
    if !state.tx.has_subscribers() {
        return;
    }
    let players: HashSet<_> = history.iter().map(|event| event.player_id).collect();
    let claims: HashSet<_> = history
        .iter()
        .filter_map(|event| match event.location {
            crate::claims::claim_location::ClaimAtLocation::Claim(id) => Some(id as i64),
            _ => None,
        })
        .collect();
    for user_id in players {
        let _ = state
            .tx
            .send(OutboundWebSocketMessages::ExperienceHistoryChanged { user_id });
    }
    for claim_id in claims {
        let _ = state
            .tx
            .send(OutboundWebSocketMessages::ClaimExperienceHistoryChanged { claim_id });
    }
}

mod live_copy;

// Amortize durable commits across closely spaced large flushes. Keep each
// state statement (including its history trigger) in order. Snapshot
// barriers never enter the transaction.
async fn write_ready_experience(
    state: &AppState,
    messages: Vec<entity::experience_state::Model>,
    history: Vec<ObservedClaimExperience>,
    rx: &mut tokio::sync::mpsc::Receiver<ExperienceStateDbOperation>,
    pending: &mut Option<ExperienceStateDbOperation>,
    retry: &mut std::collections::VecDeque<ExperienceStateDbOperation>,
) -> Result<(), sea_orm::DbErr> {
    if state.conn.is_mock_connection() || history.len() < 256 {
        insert_multiple_experience_state(&state.conn, messages, &history).await?;
        notify_history(state, &history);
        return Ok(());
    }
    // Drop the socket if the worker is cancelled during a binary COPY.
    let mut conn = scopeguard::guard(
        state
            .conn
            .get_postgres_connection_pool()
            .acquire()
            .await
            .map_err(live_copy::db_error)?,
        |mut conn| conn.close_on_drop(),
    );
    use sea_orm::sqlx::Acquire;
    let mut txn = conn.begin().await.map_err(live_copy::db_error)?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
    let mut rows = messages.len() + history.len();
    live_copy::state(&mut txn, &messages)
        .await
        .map_err(live_copy::db_error)?;
    let mut count = history.len();
    let mut group =
        std::collections::VecDeque::from([ExperienceStateDbOperation::Upsert(messages, history)]);
    for _ in 1..32 {
        if rows >= 48_000 || tokio::time::Instant::now() >= deadline {
            break;
        }
        let next = match rx.try_recv() {
            Ok(next) => next,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                let until = deadline.min(tokio::time::Instant::now() + Duration::from_millis(6));
                let Ok(Some(next)) = tokio::time::timeout_at(until, rx.recv()).await else {
                    break;
                };
                next
            }
        };
        if let ExperienceStateDbOperation::Delete(keys) = &next
            && keys.len() <= 100
        {
            let (players, skills): (Vec<_>, Vec<_>) = keys.iter().copied().unzip();
            let result = sea_orm::sqlx::query(
                "DELETE FROM experience_state x USING unnest($1::bigint[], $2::integer[]) d(player, skill)
                 WHERE x.entity_id = d.player AND x.skill_id = d.skill",
            ).bind(players).bind(skills).execute(&mut *txn).await;
            rows += keys.len();
            group.push_back(next);
            if let Err(e) = result {
                txn.rollback().await.map_err(live_copy::db_error)?;
                *retry = group;
                return Err(live_copy::db_error(e));
            }
            continue;
        }
        let ExperienceStateDbOperation::Upsert(messages, history) = next else {
            *pending = Some(next);
            break;
        };
        let result = live_copy::state(&mut txn, &messages).await;
        rows += messages.len() + history.len();
        count += history.len();
        group.push_back(ExperienceStateDbOperation::Upsert(messages, history));
        if let Err(e) = result {
            txn.rollback().await.map_err(live_copy::db_error)?;
            *retry = group;
            return Err(live_copy::db_error(e));
        }
    }
    // Keep individual state transitions, but stream the observations through
    // a single COPY. Their explicit timestamps and order come from the worker.
    if let Err(e) = live_copy::history(&mut txn, &group, count).await {
        // Only a confirmed rollback permits retrying append-only events.
        txn.rollback().await.map_err(live_copy::db_error)?;
        *retry = group;
        return Err(live_copy::db_error(e));
    }
    txn.commit().await.map_err(live_copy::db_error)?;
    drop(scopeguard::ScopeGuard::into_inner(conn));
    for op in group {
        if let ExperienceStateDbOperation::Upsert(_, history) = op {
            notify_history(state, &history);
        }
    }
    Ok(())
}

fn start_experience_state_db_worker(
    global_app_state: AppState,
) -> Sender<ExperienceStateDbOperation> {
    let (tx, mut rx) = channel(16);

    global_app_state.shutdown.clone().spawn_worker(async move {
        let mut pending = None;
        let mut retry = std::collections::VecDeque::new();
        loop {
            let isolated = !retry.is_empty();
            let operation = match retry.pop_front().or_else(|| pending.take()) {
                Some(op) => op,
                None => match rx.recv().await {
                    Some(op) => op,
                    None => break,
                },
            };
            match operation {
                ExperienceStateDbOperation::Upsert(messages, history) if isolated => {
                    match insert_multiple_experience_state(
                        &global_app_state.conn,
                        messages,
                        &history,
                    )
                    .await
                    {
                        Ok(()) => notify_history(&global_app_state, &history),
                        Err(error) => {
                            tracing::error!(%error, "Could not persist isolated XP flush")
                        }
                    }
                }
                ExperienceStateDbOperation::Upsert(messages, history) => {
                    if let Err(error) = write_ready_experience(
                        &global_app_state,
                        messages,
                        history,
                        &mut rx,
                        &mut pending,
                        &mut retry,
                    )
                    .await
                    {
                        tracing::error!(%error, "Error while saving experience_state and history");
                    }
                }
                ExperienceStateDbOperation::Delete(ids) => {
                    tracing::debug!("ExperienceState::Remove");
                    for chunk_ids in ids.chunks(100) {
                        let mut query = sea_query::Condition::any();
                        for (entity_id, skill_id) in chunk_ids {
                            query = query.add(
                                ::entity::experience_state::Column::EntityId
                                    .eq(*entity_id)
                                    .and(::entity::experience_state::Column::SkillId.eq(*skill_id)),
                            );
                        }

                        let chunk_ids = chunk_ids.to_vec();
                        if let Err(error) = ::entity::experience_state::Entity::delete_many()
                            .filter(query)
                            .exec(&global_app_state.conn)
                            .await
                        {
                            let chunk_ids_str: Vec<String> = chunk_ids
                                .iter()
                                .map(|(entity_id, skill_id)| format!("{}:{}", entity_id, skill_id))
                                .collect();
                            tracing::error!(
                                ExperienceState = chunk_ids_str.join(","),
                                error = error.to_string(),
                                "Could not delete ExperienceState"
                            );
                        }
                    }
                }
                ExperienceStateDbOperation::Barrier(done) => {
                    let _ = done.send(());
                }
            }
        }
    });

    tx
}

impl ExperienceStateWorker {
    pub(crate) fn new(global_app_state: AppState, batch_size: usize, time_limit: Duration) -> Self {
        let db_tx = start_experience_state_db_worker(global_app_state.clone());
        let (tx, rx) =
            crate::websocket::worker_channel::shutdown_channel(&global_app_state.shutdown);

        Self {
            rx,
            tx,
            global_app_state,
            batch_size,
            time_limit,
            db_tx,
            pending: PendingExperienceWrites::default(),
        }
    }

    async fn queue_upserts(
        &self,
        messages: Vec<::entity::experience_state::Model>,
        history: Vec<ObservedClaimExperience>,
    ) {
        if messages.is_empty() && history.is_empty() {
            return;
        }

        if let Err(error) = self
            .db_tx
            .send(ExperienceStateDbOperation::Upsert(messages, history))
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue ExperienceState upserts"
            );
        }
    }

    async fn queue_deletes(&self, ids: Vec<(i64, i32)>) {
        if ids.is_empty() {
            return;
        }

        if let Err(error) = self
            .db_tx
            .send(ExperienceStateDbOperation::Delete(ids))
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue ExperienceState deletes"
            );
        }
    }

    async fn process_message(&mut self, msg: SpacetimeUpdateMessages<ExperienceState>) {
        match msg {
            SpacetimeUpdateMessages::Initial {
                data,
                database_name,
                ..
            } => {
                self.handle_initial(data, database_name).await;
            }
            SpacetimeUpdateMessages::Insert {
                new, database_name, ..
            } => {
                self.handle_insert(new, database_name).await;
            }
            SpacetimeUpdateMessages::Update {
                new,
                database_name,
                old,
                ..
            } => {
                self.handle_update(new, database_name, old).await;
            }
            SpacetimeUpdateMessages::Remove {
                delete,
                database_name,
                ..
            } => {
                self.handle_remove(delete, database_name).await;
            }
        }
    }

    async fn handle_initial(
        &mut self,
        data: Vec<ExperienceState>,
        database_name: entity::shared::Region,
    ) {
        tracing::debug!("Processed Initial ExperienceState {}", data.len());
        // Drain previously queued live writes before comparing a newer snapshot.
        self.flush_messages().await;
        self.flush_deletes().await;
        let (done, drained) = tokio::sync::oneshot::channel();
        if self
            .db_tx
            .send(ExperienceStateDbOperation::Barrier(done))
            .await
            .is_err()
            || drained.await.is_err()
        {
            tracing::error!(
                region = database_name,
                "Experience persistence worker stopped before initial sync"
            );
            return;
        }
        let state = &self.global_app_state;
        // Every score contributes to the in-memory boards, even on a warm DB.
        let rows = initial_experience_rows(state, data, database_name).inspect(|model| {
            if let Some(board) = state
                .ranking_system
                .skill_leaderboard(i64::from(model.skill_id))
            {
                board.update(model.entity_id, i64::from(model.experience));
            }
        });
        if let Err(error) = snapshot_write::staged::EXPERIENCE
            .reconcile(&state.conn, database_name, self.batch_size, rows)
            .await
        {
            tracing::error!(%error, region = database_name, "Could not reconcile initial experience");
        }
        tracing::debug!(
            "Processed Initial ExperienceState {}",
            database_name.to_string()
        );
    }

    async fn handle_insert(&mut self, new: ExperienceState, database_name: entity::shared::Region) {
        let id = new.entity_id as i64;
        let mut total_exp = 0;
        let mut total_level = 0;
        let mut profession_exp = 0;
        let mut adventure_exp = 0;
        let skills = self.global_app_state.skill_desc.read();
        new.experience_stacks.iter().for_each(|es| {
            total_exp.add_assign(es.quantity as i64);
            total_level += i64::from(experience_to_level(i64::from(es.quantity)));
            if let Some(skill_desc) = skills.get(&(es.skill_id as i64)) {
                match skill_desc.skill_category {
                    1 => {
                        profession_exp.add_assign(es.quantity as i64);
                    }
                    2 => {
                        adventure_exp.add_assign(es.quantity as i64);
                    }
                    _ => {}
                }
            };

            if let Some(board) = self
                .global_app_state
                .ranking_system
                .skill_leaderboard(i64::from(es.skill_id))
            {
                board.update(id, i64::from(es.quantity));
            }

            let model = ::entity::experience_state::Model {
                entity_id: id,
                skill_id: es.skill_id,
                experience: es.quantity,
                region: database_name,
            };

            self.pending.upsert(model);
        });
        drop(skills);

        let current_score = self
            .global_app_state
            .ranking_system
            .global_leaderboard
            .get_value(&(new.entity_id as i64));
        let mut xp_per_hour = 0;
        if let Some(player_state) = self
            .global_app_state
            .player_state
            .get(&(new.entity_id as i64))
            && player_state.time_signed_in >= 3600
        {
            xp_per_hour = total_exp / (player_state.time_signed_in as i64 / 3600);
        }
        self.global_app_state
            .ranking_system
            .xp_per_hour
            .update(new.entity_id as i64, xp_per_hour);
        self.global_app_state
            .ranking_system
            .profession_leaderboard
            .update(new.entity_id as i64, profession_exp);
        self.global_app_state
            .ranking_system
            .adventure_leaderboard
            .update(new.entity_id as i64, adventure_exp);
        self.global_app_state
            .ranking_system
            .level_leaderboard
            .update(id, total_level);

        if let Some(current_score) = current_score {
            let current_known_xp = current_score;

            if current_known_xp < total_exp {
                self.global_app_state
                    .ranking_system
                    .global_leaderboard
                    .update(new.entity_id as i64, total_exp);
            }
        } else {
            self.global_app_state
                .ranking_system
                .global_leaderboard
                .update(new.entity_id as i64, total_exp);
        }
    }

    async fn handle_update(
        &mut self,
        new: ExperienceState,
        database_name: entity::shared::Region,
        old: ExperienceState,
    ) {
        // if new.entity_id == 1224979098660016778 {
        //     if let Some(Event::Reducer(event)) = &event {
        //         match last_time {
        //             Some(time) => {
        //                 let current_time = DateTime::from_timestamp_micros(event.timestamp.to_micros_since_unix_epoch()).unwrap();
        //
        //                 let diff = current_time.timestamp_millis() - time.timestamp_millis();
        //
        //                 tracing::error!("Diff {:?} Off {} Off % {} ", diff, diff - 1170, (diff as f64 / 1170f64 * 100f64) - 100f64);
        //
        //                 last_time = Some(current_time);
        //             }
        //             None => {
        //                 tracing::error!("AA {:?}", event.timestamp);
        //                 last_time = Some(DateTime::from_timestamp_micros(event.timestamp.to_micros_since_unix_epoch()).unwrap());
        //             }
        //         }
        //
        //     }
        // }

        let change = stack_change(&old.experience_stacks, &new.experience_stacks);
        if matches!(change, StackChange::Unchanged) {
            return;
        }
        let id = new.entity_id as i64;
        // Capture time and location once per update with a positive XP delta,
        // never at DB flush time (the player might have moved by then).
        let observation = std::cell::OnceCell::new();
        let ranking = &self.global_app_state.ranking_system;
        let player = std::cell::OnceCell::new();
        // Resolve only if this event actually updates a board. Every board in
        // this RankingSystem shares the registry, while ranks remain fresh reads.
        let resolve_player =
            || player.get_or_init(|| ranking.global_leaderboard.resolve_player(id));
        let debug_ranks = tracing::enabled!(tracing::Level::DEBUG);
        let tx = &self.global_app_state.tx;
        let skills = self.global_app_state.skill_desc.read();
        let totals = visit_changed_skills(
            &old.experience_stacks,
            &new.experience_stacks,
            change,
            &skills,
            |es, new_skill, old_level, calculation| {
                let new_level = calculation.level;
                let desc = calculation.desc;
                let category = desc.map(|s| s.skill_category);
                let skill_name = desc
                    .filter(|_| tx.has_skill_subscribers())
                    .map(|skill| skill.name.as_str());
                if old_level != new_level
                    && let Some(skill_name) = skill_name
                {
                    let _ = tx.send_if_interested(BroadcastTopics::level(id, skill_name), || {
                        OutboundWebSocketMessages::Level {
                            level: new_level as u64,
                            skill_name: skill_name.to_owned(),
                            user_id: id,
                        }
                    });
                }

                if new_skill.quantity > es.quantity {
                    let &(observed_at, observed_claim) = observation.get_or_init(|| {
                        let at = chrono::Utc::now();
                        let claim = self
                            .global_app_state
                            .mobile_entity_state
                            .get(&new.entity_id)
                            .filter(|location| {
                                location.region == database_name
                                    && self.global_app_state.regions.is_live(database_name)
                            })
                            .map(|location| {
                                self.global_app_state.claim_locations.lookup(
                                    location.region,
                                    location.dimension,
                                    location.location_x,
                                    location.location_z,
                                )
                            })
                            .unwrap_or(crate::claims::claim_location::ClaimAtLocation::Unknown);
                        (at, claim)
                    });
                    self.pending.claim_history.push(ObservedClaimExperience {
                        recorded_at: observed_at,
                        player_id: id,
                        skill_id: es.skill_id,
                        previous_experience: es.quantity,
                        experience: new_skill.quantity,
                        region: database_name,
                        location: observed_claim,
                    });
                    let model = ::entity::experience_state::Model {
                        entity_id: id,
                        skill_id: es.skill_id,
                        experience: new_skill.quantity,
                        region: database_name,
                    };

                    self.pending.upsert(model);

                    if category.is_some_and(|category| category != 0) {
                        let board = ranking.ensure_skill_leaderboard(i64::from(es.skill_id));
                        let rank = || board.get_rank_resolved(resolve_player());
                        let previous = debug_ranks.then(&rank);
                        board.update_resolved(resolve_player(), i64::from(new_skill.quantity));
                        let post = std::cell::LazyCell::new(rank);
                        if let Some(previous) = previous {
                            tracing::debug!(user_id = id, skill_id = es.skill_id, ?previous, current = ?*post, "Skill EXP rank");
                        }
                        if let Some(skill_name) = skill_name {
                            let _ = tx.send_if_interested(
                                BroadcastTopics::experience(id, skill_name),
                                || OutboundWebSocketMessages::Experience {
                                    level: new_level as u64,
                                    experience: new_skill.quantity as u64,
                                    rank: post.unwrap_or(0) as u64,
                                    skill_name: skill_name.to_owned(),
                                    user_id: id,
                                },
                            );
                        }
                    }
                }
            },
        );

        drop(skills);
        if let Some(new_total_level) = totals.level {
            let prev_rank = if debug_ranks {
                self.global_app_state
                    .ranking_system
                    .level_leaderboard
                    .get_rank_resolved(resolve_player())
            } else {
                None
            };
            self.global_app_state
                .ranking_system
                .level_leaderboard
                .update_resolved(resolve_player(), new_total_level);
            let post_rank = if debug_ranks {
                self.global_app_state
                    .ranking_system
                    .level_leaderboard
                    .get_rank_resolved(resolve_player())
            } else {
                None
            };

            match (prev_rank, post_rank) {
                (Some(prev_rank), Some(post_rank)) => {
                    if prev_rank != post_rank {
                        tracing::debug!("Level rank changed {prev_rank} to {post_rank}")
                    }
                }
                (Some(prev_rank), None) => {
                    tracing::debug!("Level rank changed {prev_rank} to no post_rank")
                }
                (None, Some(post_rank)) => {
                    tracing::debug!("Level rank changed no prev_rank to {post_rank}")
                }
                (None, None) => {
                    tracing::debug!(user_id = id, "Level rank not published yet")
                }
            }
        }

        if let Some(new_total_exp) = totals.xp {
            let prev_rank = if debug_ranks {
                self.global_app_state
                    .ranking_system
                    .global_leaderboard
                    .get_rank_resolved(resolve_player())
            } else {
                None
            };
            self.global_app_state
                .ranking_system
                .global_leaderboard
                .update_resolved(resolve_player(), new_total_exp);
            let mut xp_per_hour = 0;
            if let Some(player_state) = self
                .global_app_state
                .player_state
                .get(&(new.entity_id as i64))
                && player_state.time_signed_in >= 3600
            {
                xp_per_hour = new_total_exp / (player_state.time_signed_in as i64 / 3600);
            }
            self.global_app_state
                .ranking_system
                .xp_per_hour
                .update_resolved(resolve_player(), xp_per_hour);

            let post_rank = std::cell::LazyCell::new(|| {
                ranking
                    .global_leaderboard
                    .get_rank_resolved(resolve_player())
            });
            if debug_ranks {
                tracing::debug!(user_id = id, ?prev_rank, current = ?*post_rank, "Total EXP rank");
            }

            let _ = tx.send_if_interested(BroadcastTopics::total_experience(id), || {
                OutboundWebSocketMessages::TotalExperience {
                    experience: new_total_exp as u64,
                    user_id: id,
                    experience_per_hour: xp_per_hour as u64,
                    rank: post_rank.unwrap_or(0) as u64,
                }
            });
        }

        if let Some(new_adventure_exp) = totals.adventure {
            self.global_app_state
                .ranking_system
                .adventure_leaderboard
                .update_resolved(resolve_player(), new_adventure_exp);

            let _ = tx.send_if_interested(BroadcastTopics::total_adventure_experience(id), || {
                OutboundWebSocketMessages::TotalAdventureExperience {
                    experience: new_adventure_exp as u64,
                    user_id: id,
                    rank: ranking
                        .adventure_leaderboard
                        .get_rank_resolved(resolve_player())
                        .unwrap_or(0) as u64,
                }
            });
        }

        if let Some(new_profession_exp) = totals.profession {
            self.global_app_state
                .ranking_system
                .profession_leaderboard
                .update_resolved(resolve_player(), new_profession_exp);

            let _ = tx.send_if_interested(BroadcastTopics::total_profession_experience(id), || {
                OutboundWebSocketMessages::TotalProfessionExperience {
                    experience: new_profession_exp as u64,
                    user_id: id,
                    rank: ranking
                        .profession_leaderboard
                        .get_rank_resolved(resolve_player())
                        .unwrap_or(0) as u64,
                }
            });
        }
    }

    async fn handle_remove(
        &mut self,
        delete: ExperienceState,
        _database_name: entity::shared::Region,
    ) {
        let id = delete.entity_id as i64;
        for es in delete.experience_stacks {
            self.pending.delete((id, es.skill_id));
        }
    }

    async fn flush_messages(&mut self) {
        if self.pending.upserts.is_empty() && self.pending.claim_history.is_empty() {
            return;
        }

        let messages = self
            .pending
            .upserts
            .drain()
            .map(|(_, model)| model)
            .collect();
        let history = std::mem::take(&mut self.pending.claim_history);
        self.queue_upserts(messages, history).await;
    }

    async fn flush_deletes(&mut self) {
        if self.pending.deletes.is_empty() {
            return;
        }

        tracing::debug!("ExperienceState::Remove");
        let messages_delete = self.pending.deletes.drain().collect();
        self.queue_deletes(messages_delete).await;
    }
}

impl BatchedWorker for ExperienceStateWorker {
    type Message = SpacetimeUpdateMessages<ExperienceState>;

    fn rx(&mut self) -> &mut UnboundedReceiver<Self::Message> {
        &mut self.rx
    }

    fn tx(&self) -> UnboundedSender<Self::Message> {
        self.tx.clone()
    }

    fn worker_name(&self) -> &'static str {
        "experience_state"
    }

    fn batch_delay(&self) -> Duration {
        self.time_limit
    }

    fn should_flush(&self) -> bool {
        self.pending.upserts.len() >= self.batch_size
            || self.pending.claim_history.len() >= self.batch_size
            || self.pending.deletes.len() >= self.batch_size
    }

    fn is_idle(&self) -> bool {
        self.pending.upserts.is_empty()
            && self.pending.deletes.is_empty()
            && self.pending.claim_history.is_empty()
    }

    fn reset_batch(&mut self) {}

    async fn handle_message(&mut self, msg: SpacetimeUpdateMessages<ExperienceState>) {
        self.process_message(msg).await;
    }

    async fn flush(&mut self) {
        self.flush_messages().await;
        self.flush_deletes().await;
    }
}

async fn insert_multiple_experience_state(
    db: &sea_orm::DatabaseConnection,
    messages: Vec<::entity::experience_state::Model>,
    history: &[ObservedClaimExperience],
) -> Result<(), sea_orm::DbErr> {
    let txn = db.begin().await?;
    write_experience(&txn, &messages, history).await?;
    txn.commit().await
}

async fn write_experience(
    txn: &sea_orm::DatabaseTransaction,
    messages: &[entity::experience_state::Model],
    history: &[ObservedClaimExperience],
) -> Result<(), sea_orm::DbErr> {
    if !messages.is_empty() {
        txn.execute_raw(snapshot_write::experience(messages))
            .await?;
    }
    if !history.is_empty() {
        txn.execute_raw(history_statement(history)).await?;
    }
    Ok(())
}

fn history_statement(history: &[ObservedClaimExperience]) -> Statement {
    use crate::claims::claim_location::ClaimAtLocation;
    // The SQLx binder uses non-nullable bigint[] elements. The location tag,
    // not an ID sentinel, determines NULL, so every possible claim ID survives.
    let (statuses, claims): (Vec<_>, Vec<_>) = history
        .iter()
        .map(|event| match event.location {
            ClaimAtLocation::Claim(id) => (2i16, id as i64),
            ClaimAtLocation::Unclaimed => (1, 0),
            ClaimAtLocation::Unknown => (0, 0),
        })
        .unzip();
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO player_experience_history
            (recorded_at, player_id, skill_id, previous_experience, experience, region, location_status, claim_id)
         SELECT ts, player, skill, previous, xp, rgn,
                CASE status WHEN 2 THEN 'claim' WHEN 1 THEN 'unclaimed' ELSE 'unknown' END,
                CASE WHEN status = 2 THEN claim END
         FROM unnest($1::timestamptz[], $2::bigint[], $3::int[], $4::int[], $5::int[],
                     $6::smallint[], $7::smallint[], $8::bigint[]) AS batch(ts, player, skill, previous, xp, rgn, status, claim)",
        [
            history.iter().map(|e| e.recorded_at).collect::<Vec<_>>().into(),
            history.iter().map(|e| e.player_id).collect::<Vec<_>>().into(),
            history.iter().map(|e| e.skill_id).collect::<Vec<_>>().into(),
            history.iter().map(|e| e.previous_experience).collect::<Vec<_>>().into(),
            history.iter().map(|e| e.experience).collect::<Vec<_>>().into(),
            history.iter().map(|e| e.region).collect::<Vec<_>>().into(),
            statuses.into(), claims.into(),
        ],
    )
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../benches/live-xp-writes/replay.rs"]
mod live_write_replay;

#[cfg(test)]
#[path = "../../benches/xp-updates/replay.rs"]
mod xp_replay;

#[cfg(test)]
mod initial_tests {
    use super::*;
    use game_module::module_bindings::ExperienceStack;

    mod category_edges {
        include!("../../benches/xp-category-index/edges.rs");
    }

    async fn subscribe_xp(state: &AppState) -> kanal::AsyncReceiver<crate::QueuedMessage> {
        state
            .subscribe_test_client(&[
                ("level", Some(1)),
                ("experience", Some(1)),
                ("total_experience", Some(1)),
                ("total_adventure_experience", Some(1)),
                ("total_profession_experience", Some(1)),
            ])
            .await
    }

    fn experience(player: u64, skills: &[(i32, i32)]) -> ExperienceState {
        ExperienceState {
            entity_id: player,
            experience_stacks: skills
                .iter()
                .map(|&(skill_id, quantity)| ExperienceStack { skill_id, quantity })
                .collect(),
        }
    }

    #[tokio::test]
    async fn claim_history_preserves_location_for_each_update_before_batching() {
        use crate::claims::claim_location::ClaimAtLocation;
        use game_module::module_bindings::{ClaimTileState, LocationState};
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        state.claim_locations.reset(7);
        state.claim_locations.claims_initial(
            7,
            &[ClaimTileState {
                entity_id: 42,
                claim_id: 99,
            }],
        );
        state.claim_locations.locations_initial(
            7,
            &[LocationState {
                entity_id: 42,
                chunk_index: 5,
                x: 1,
                z: 2,
                dimension: 1,
            }],
        );
        state.claim_locations.finish_initial(7);
        state.mobile_entity_state.insert(
            1,
            entity::mobile_entity_state::Model {
                entity_id: 1,
                chunk_index: 5,
                timestamp: 0,
                location_x: 1000,
                location_z: 2000,
                destination_x: 1000,
                destination_z: 2000,
                dimension: 1,
                is_walking: false,
                region: 7,
            },
        );
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        worker
            .handle_update(experience(1, &[(10, 120)]), 7, experience(1, &[(10, 100)]))
            .await;
        state.mobile_entity_state.get_mut(&1).unwrap().location_x = 9000;
        worker
            .handle_update(experience(1, &[(10, 150)]), 7, experience(1, &[(10, 120)]))
            .await;
        state.mobile_entity_state.get_mut(&1).unwrap().region = 8;
        worker
            .handle_update(experience(1, &[(10, 160)]), 7, experience(1, &[(10, 150)]))
            .await;
        let history = &worker.pending.claim_history;
        assert_eq!(history.len(), 3);
        assert_eq!(
            (
                history[0].experience - history[0].previous_experience,
                history[0].location
            ),
            (20, ClaimAtLocation::Claim(99))
        );
        assert_eq!(
            (
                history[1].experience - history[1].previous_experience,
                history[1].location
            ),
            (30, ClaimAtLocation::Unclaimed)
        );
        assert_eq!(
            (
                history[2].experience - history[2].previous_experience,
                history[2].location
            ),
            (10, ClaimAtLocation::Unknown)
        );
        assert_eq!(worker.pending.upserts[&(1, 10)].experience, 160);

        // A retained tile remains readable but is no longer evidence for XP attribution.
        state.regions.disconnected(7, &state.tx);
        state.mobile_entity_state.get_mut(&1).unwrap().region = 7;
        state.mobile_entity_state.get_mut(&1).unwrap().location_x = 1000;
        worker
            .handle_update(experience(1, &[(10, 170)]), 7, experience(1, &[(10, 160)]))
            .await;
        assert_eq!(
            worker.pending.claim_history[3].location,
            ClaimAtLocation::Unknown
        );
        assert_eq!(
            state.claim_locations.lookup(7, 1, 1000, 2000),
            ClaimAtLocation::Claim(99)
        );
    }

    #[tokio::test]
    async fn excluded_experience_is_persisted_but_never_ranked() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        state.skill_desc.write().insert(
            10,
            ::entity::skill_desc::Model {
                id: 10,
                skill: 10,
                name: "skill-10".into(),
                skill_category: 1,
                description: String::new(),
                icon_asset_name: String::new(),
                title: String::new(),
            },
        );
        let skill = state.ranking_system.ensure_skill_leaderboard(10);
        let id = super::super::EXCLUDED_USERS_FROM_LEADERBOARD[0];
        let snapshot = experience(id as u64, &[(10, 1200)]);
        let rows: Vec<_> = initial_experience_rows(&state, vec![snapshot], 7).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].entity_id, id);
        assert_eq!(rows[0].experience, 1200);
        skill.update(rows[0].entity_id, i64::from(rows[0].experience));

        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        worker
            .handle_insert(experience(id as u64, &[(10, 1300)]), 7)
            .await;
        worker
            .handle_update(
                experience(id as u64, &[(10, 1400)]),
                7,
                experience(id as u64, &[(10, 1300)]),
            )
            .await;
        assert_eq!(
            worker.pending.upserts.get(&(id, 10)).unwrap().experience,
            1400
        );
        for board in [
            &state.ranking_system.global_leaderboard,
            &state.ranking_system.level_leaderboard,
            &state.ranking_system.profession_leaderboard,
            &state.ranking_system.adventure_leaderboard,
            &state.ranking_system.xp_per_hour,
            &state.ranking_system.time_played,
            &state.ranking_system.time_signed_in,
        ] {
            board.update(id, 500);
            assert_eq!(board.get_value(&id), None);
        }
        assert_eq!(skill.get_value(&id), None);
        assert_eq!(state.ranking_system.players.len(), 0);
    }

    #[test]
    fn level_conversion_matches_legacy_at_every_threshold_and_extreme() {
        use crate::leaderboard::EXPERIENCE_PER_LEVEL;
        assert!(
            EXPERIENCE_PER_LEVEL
                .windows(2)
                .all(|pair| pair[0].1 < pair[1].1)
        );
        // Exercise the bucket transitions between thresholds too. Each group
        // starts at a power of two and is divided into 16 equal intervals.
        let bucket_edges = (4..=EXPERIENCE_PER_LEVEL.last().unwrap().1.ilog2())
            .flat_map(|power| (16..32).map(move |n: i64| n << (power - 4)))
            .flat_map(|xp| [xp - 1, xp]);
        let values = [i64::MIN, -1, 0, 1, i64::MAX]
            .into_iter()
            .chain(
                EXPERIENCE_PER_LEVEL
                    .iter()
                    .flat_map(|(_, xp)| [xp - 1, *xp, xp + 1]),
            )
            .chain(bucket_edges);
        for xp in values {
            let legacy = EXPERIENCE_PER_LEVEL
                .iter()
                .rev()
                .find(|(_, threshold)| xp >= *threshold)
                .map_or(100, |(level, _)| *level);
            assert_eq!(experience_to_level(xp), legacy, "XP={xp}");
        }
    }

    #[test]
    fn pending_writes_keep_only_the_latest_operation_for_each_database_key() {
        let mut pending = PendingExperienceWrites::default();
        let row = |player, skill, xp, region| ::entity::experience_state::Model {
            entity_id: player,
            skill_id: skill,
            experience: xp,
            region,
        };
        pending.upsert(row(1, 10, 100, 7));
        pending.upsert(row(1, 11, 200, 7));
        pending.upsert(row(2, 10, 300, 7));
        for xp in 101..=1000 {
            pending.upsert(row(1, 10, xp, 8));
        }
        assert_eq!(pending.upserts.len(), 3);
        assert_eq!(pending.upserts[&(1, 10)], row(1, 10, 1000, 8));
        pending.delete((1, 10));
        pending.delete((1, 10));
        assert_eq!(pending.upserts.len(), 2);
        assert_eq!(pending.deletes.len(), 1);
        pending.upsert(row(1, 10, 1200, 9));
        assert!(pending.deletes.is_empty());
        assert_eq!(pending.upserts[&(1, 10)], row(1, 10, 1200, 9));
        assert_eq!(pending.upserts[&(1, 11)], row(1, 11, 200, 7));
        assert_eq!(pending.upserts[&(2, 10)], row(2, 10, 300, 7));
    }

    #[tokio::test]
    async fn flushes_preserve_operation_order_latest_xp_and_reusable_indexes() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let mut worker = ExperienceStateWorker::new(state, 2, Duration::from_secs(10));
        let (db_tx, mut operations) = channel(5);
        worker.db_tx = db_tx;
        worker
            .handle_insert(experience(1, &[(10, 100), (11, 100)]), 7)
            .await;
        assert!(worker.should_flush());
        worker
            .handle_update(
                experience(1, &[(10, 200), (11, 100)]),
                8,
                experience(1, &[(10, 100), (11, 100)]),
            )
            .await;
        worker
            .handle_update(
                experience(1, &[(10, 300), (11, 100)]),
                9,
                experience(1, &[(10, 200), (11, 100)]),
            )
            .await;
        worker
            .handle_remove(experience(1, &[(11, 100), (11, 100)]), 7)
            .await;
        let capacity = worker.pending.upserts.capacity();
        worker.flush().await;
        assert!(worker.is_idle());
        assert_eq!(worker.pending.upserts.capacity(), capacity);
        match operations.try_recv().unwrap() {
            ExperienceStateDbOperation::Upsert(rows, history) => {
                assert_eq!(rows.len(), 1);
                assert_eq!(history.len(), 2);
                assert_eq!(
                    rows[0],
                    ::entity::experience_state::Model {
                        entity_id: 1,
                        skill_id: 10,
                        experience: 300,
                        region: 9
                    }
                );
            }
            _ => panic!("upserts precede deletes"),
        }
        match operations.try_recv().unwrap() {
            ExperienceStateDbOperation::Delete(keys) => assert_eq!(keys, [(1, 11)]),
            _ => panic!("expected delete"),
        }
        worker.handle_insert(experience(1, &[(11, 400)]), 8).await;
        worker.flush().await;
        assert!(matches!(
            operations.try_recv().unwrap(),
            ExperienceStateDbOperation::Upsert(_, _)
        ));
        worker.flush().await;
        assert!(
            operations.try_recv().is_err(),
            "empty flushes do not queue operations"
        );
    }

    #[tokio::test]
    async fn snapshot_drains_indexed_pending_writes_before_staging() {
        let db = sea_orm::MockDatabase::new(sea_orm::DbBackend::Postgres)
            .append_exec_results(vec![sea_orm::MockExecResult::default(); 6])
            .into_connection();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        let mut worker = ExperienceStateWorker::new(state, 100, Duration::from_secs(10));
        worker
            .handle_update(experience(1, &[(10, 200)]), 7, experience(1, &[(10, 100)]))
            .await;
        worker.handle_initial(vec![], 7).await;
        assert!(worker.is_idle());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2);
        assert!(format!("{:?}", log[0]).contains("INSERT INTO"));
        assert!(format!("{:?}", log[1]).contains("CREATE TEMP TABLE"));
    }

    #[tokio::test]
    async fn initial_sync_populates_missing_boards_even_when_database_rows_are_unchanged() {
        use axum::extract::{Path, State};
        const ID: i64 = 1297036692699947659;
        let rows = [(10, 1200), (11, 700)].map(|(skill_id, experience)| {
            ::entity::experience_state::Model {
                entity_id: ID,
                skill_id,
                experience,
                region: 7,
            }
        });
        let db = sea_orm::MockDatabase::new(sea_orm::DbBackend::Postgres)
            .append_exec_results([
                sea_orm::MockExecResult::default(),
                sea_orm::MockExecResult {
                    rows_affected: 2,
                    ..Default::default()
                },
            ])
            .append_exec_results(vec![sea_orm::MockExecResult::default(); 4])
            .append_query_results([vec![::entity::player_username_state::Model {
                entity_id: ID,
                username: "Bris".into(),
                region: 7,
            }]])
            .append_query_results([vec![::entity::player_username_state::Model {
                entity_id: ID,
                username: "Bris".into(),
                region: 7,
            }]])
            .into_connection();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        for (id, category) in [(10, 1), (11, 2)] {
            state.skill_desc.write().insert(
                id,
                ::entity::skill_desc::Model {
                    id,
                    skill: id as i32,
                    name: format!("skill-{id}"),
                    skill_category: category,
                    description: String::new(),
                    icon_asset_name: String::new(),
                    title: String::new(),
                },
            );
            state.ranking_system.ensure_skill_leaderboard(id);
        }
        // A newly discovered skill may not have received any experience yet.
        state.skill_desc.write().insert(
            12,
            ::entity::skill_desc::Model {
                id: 12,
                skill: 12,
                name: "skill-12".into(),
                skill_category: 1,
                description: String::new(),
                icon_asset_name: String::new(),
                title: String::new(),
            },
        );
        state.player_state.insert(
            ID,
            ::entity::player_state::Model {
                entity_id: ID,
                region: 7,
                time_played: 7200,
                time_signed_in: 7200,
                session_start_timestamp: 0,
                sign_in_timestamp: 0,
                signed_in: false,
                traveler_tasks_expiration: 0,
                teleport_location: ::entity::player_state::TeleportLocation {
                    location: ::entity::player_state::OffsetCoordinatesSmallMessage {
                        x: 0,
                        z: 0,
                        dimension: 1,
                    },
                    location_type: ::entity::player_state::TeleportLocationType::BirthLocation,
                },
            },
        );
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        worker
            .handle_initial(vec![experience(ID as u64, &[(10, 1200), (11, 700)])], 7)
            .await;
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&ID),
            Some(1900)
        );
        assert_eq!(
            state.ranking_system.level_leaderboard.get_value(&ID),
            Some(5)
        );
        assert_eq!(
            state.ranking_system.profession_leaderboard.get_value(&ID),
            Some(1200)
        );
        assert_eq!(
            state.ranking_system.adventure_leaderboard.get_value(&ID),
            Some(700)
        );
        assert_eq!(state.ranking_system.xp_per_hour.get_value(&ID), Some(950));
        for row in rows {
            assert_eq!(
                state
                    .ranking_system
                    .skill_leaderboard(i64::from(row.skill_id))
                    .unwrap()
                    .get_value(&ID),
                Some(i64::from(row.experience))
            );
        }
        state.ranking_system.time_played.update(ID, 100);
        state.ranking_system.time_signed_in.update(ID, 7200);
        state.ranking_system.shutdown().await;
        let response = super::super::player_leaderboard(State(state.clone()), Path(ID))
            .await
            .unwrap()
            .0
            .0;
        assert!(
            matches!(&response["Experience"], super::super::RankType::Experience(value) if value.experience == 1900 && value.rank == 1)
        );
        assert!(
            matches!(&response["Level"], super::super::RankType::Level(value) if value.level == 5 && value.rank == 1)
        );
        assert!(!response.contains_key("skill-12"));
        let top = super::super::get_top_100(State(state)).await.unwrap().0;
        assert!(top.leaderboard["skill-12"].is_empty());
        assert!(
            matches!(&top.leaderboard["Time Online"][0], super::super::RankType::Time(value) if value.player_id == ID && value.time_played == 7200 && value.rank == 1)
        );
        assert!(
            matches!(&top.leaderboard["Time Played"][0], super::super::RankType::Time(value) if value.player_id == ID && value.time_played == 100 && value.rank == 1)
        );
        let queries = db.into_transaction_log();
        assert_eq!(queries.len(), 3);
        assert!(format!("{:?}", queries[0]).contains("IS DISTINCT FROM"));
        assert!(format!("{:?}", queries[0]).contains("COMMIT"));
    }

    #[tokio::test]
    async fn inserted_players_get_skill_and_total_level_boards_without_an_xp_update() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        let board = state.ranking_system.ensure_skill_leaderboard(10);
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        worker.handle_insert(experience(1, &[(10, 1200)]), 7).await;
        assert_eq!(board.get_value(&1), Some(1200));
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&1),
            Some(1200)
        );
        assert_eq!(
            state.ranking_system.level_leaderboard.get_value(&1),
            Some(3)
        );
    }

    #[tokio::test]
    async fn reordered_skills_keep_notification_order_and_fresh_description_data() {
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let _subscriber = subscribe_xp(&state).await;
        for (id, category) in [(10, 1), (11, 2), (12, 0)] {
            state.skill_desc.write().insert(
                id,
                ::entity::skill_desc::Model {
                    id,
                    skill: id as i32,
                    name: format!("skill-{id}"),
                    skill_category: category,
                    description: String::new(),
                    icon_asset_name: String::new(),
                    title: String::new(),
                },
            );
        }
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        let old = experience(1, &[(10, 500), (11, 600), (12, 20)]);
        let new = experience(1, &[(11, 700), (10, 600), (12, 20), (13, 25)]);
        worker.handle_update(new.clone(), 7, old).await;
        let mut events = Vec::new();
        while let Ok(event) = notifications.try_recv() {
            events.push(match event {
                OutboundWebSocketMessages::Level {
                    level, skill_name, ..
                } => {
                    assert_eq!(level, 2);
                    format!("level:{skill_name}")
                }
                OutboundWebSocketMessages::Experience {
                    experience,
                    skill_name,
                    ..
                } => format!("xp:{skill_name}:{experience}"),
                OutboundWebSocketMessages::TotalExperience { experience, .. } => {
                    format!("total:{experience}")
                }
                OutboundWebSocketMessages::TotalAdventureExperience { experience, .. } => {
                    format!("adventure:{experience}")
                }
                OutboundWebSocketMessages::TotalProfessionExperience { experience, .. } => {
                    format!("profession:{experience}")
                }
                _ => panic!("unexpected notification"),
            });
        }
        assert_eq!(
            events,
            [
                "level:skill-10",
                "xp:skill-10:600",
                "xp:skill-11:700",
                "total:1345",
                "adventure:700",
                "profession:600"
            ]
        );
        assert_eq!(
            state.ranking_system.level_leaderboard.get_value(&1),
            Some(6)
        );
        assert_eq!(worker.pending.upserts.len(), 2);
        assert!(
            !worker.pending.upserts.contains_key(&(1, 13)),
            "new/removed-skill persistence policy is not changed by this optimization"
        );

        {
            let mut skills = state.skill_desc.write();
            let mut skill = skills.get(&10).unwrap().clone();
            skill.name = "renamed".into();
            skill.skill_category = 2;
            skills.insert(skill.id, skill);
        }
        worker
            .handle_update(
                experience(1, &[(11, 700), (10, 1200), (12, 20), (13, 25)]),
                7,
                new,
            )
            .await;
        assert!(
            matches!(notifications.try_recv().unwrap(), OutboundWebSocketMessages::Level { level: 3, skill_name, .. } if skill_name == "renamed")
        );
        assert!(
            matches!(notifications.try_recv().unwrap(), OutboundWebSocketMessages::Experience { experience: 1200, skill_name, .. } if skill_name == "renamed")
        );
        assert_eq!(
            state.ranking_system.adventure_leaderboard.get_value(&1),
            Some(1900)
        );
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::TotalExperience {
                experience: 1945,
                ..
            }
        ));
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::TotalAdventureExperience {
                experience: 1900,
                ..
            }
        ));
        assert!(notifications.try_recv().is_err());

        worker
            .handle_update(experience(1, &[(10, 100)]), 7, experience(1, &[(10, 1200)]))
            .await;
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::Level { level: 1, .. }
        ));
        while let Ok(event) = notifications.try_recv() {
            assert!(
                !matches!(event, OutboundWebSocketMessages::Experience { .. }),
                "XP decreases do not add skill-XP notifications"
            );
        }

        // A removed skill has no new-side calculation. Its old XP/level must
        // still contribute to the aggregate comparison, without a new policy
        // for deleting skill rows as part of an Update event.
        worker
            .handle_update(
                experience(1, &[(11, 700)]),
                7,
                experience(1, &[(10, 100), (11, 700)]),
            )
            .await;
        assert_eq!(
            state.ranking_system.level_leaderboard.get_value(&1),
            Some(2)
        );
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::TotalExperience {
                experience: 700,
                ..
            }
        ));
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::TotalAdventureExperience {
                experience: 700,
                ..
            }
        ));
        assert!(notifications.try_recv().is_err());
        assert!(worker.pending.deletes.is_empty());
    }

    #[tokio::test]
    async fn combined_update_pass_handles_aligned_stacks_tails_and_equal_length_replacements() {
        type SkillExperience = (i32, i32);
        let cases: &[(&[SkillExperience], &[SkillExperience])] = &[
            (&[(10, 500), (11, 600)], &[(10, 600), (11, 700)]),
            (&[(10, 500)], &[(10, 600), (11, 700)]),
            (&[(10, 500), (11, 600)], &[(10, 600)]),
            (&[(10, 500), (11, 600)], &[(10, 600), (12, 700)]),
            (&[(10, 500), (11, 600)], &[(11, 700), (10, 600)]),
            (&[], &[(10, 600), (11, 700)]),
            (&[(10, 500), (11, 600)], &[]),
            (&[], &[]),
            (&[(10, 500), (11, 600)], &[(10, 500), (11, 600)]),
            (&[(10, 1200), (11, 600)], &[(10, 100), (11, 600)]),
            (&[(10, 600), (11, 800)], &[(10, 700), (11, 700)]),
            (
                &[(11, 600), (10, 800), (12, 500)],
                &[(11, 600), (10, 850), (12, 500)],
            ),
            (&[(10, 500), (12, 500)], &[(10, 500), (12, 600)]),
            (&[(10, 500), (99, 500)], &[(10, 500), (99, 600)]),
        ];
        for &(old, new) in cases {
            let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
            let state = AppState::new(Default::default(), tx, Default::default());
            let _subscriber = subscribe_xp(&state).await;
            for (id, category) in [(10, 1), (11, 2), (12, 0)] {
                state.skill_desc.write().insert(
                    id,
                    ::entity::skill_desc::Model {
                        id,
                        skill: id as i32,
                        name: format!("skill-{id}"),
                        skill_category: category,
                        description: String::new(),
                        icon_asset_name: String::new(),
                        title: String::new(),
                    },
                );
            }
            let totals = |skills: &[(i32, i32)]| {
                [
                    skills.iter().map(|(_, xp)| i64::from(*xp)).sum(),
                    skills
                        .iter()
                        .map(|(_, xp)| i64::from(experience_to_level(i64::from(*xp))))
                        .sum(),
                    skills
                        .iter()
                        .filter(|(skill, _)| *skill == 10)
                        .map(|(_, xp)| i64::from(*xp))
                        .sum(),
                    skills
                        .iter()
                        .filter(|(skill, _)| *skill == 11)
                        .map(|(_, xp)| i64::from(*xp))
                        .sum(),
                ]
            };
            let boards = [
                &state.ranking_system.global_leaderboard,
                &state.ranking_system.level_leaderboard,
                &state.ranking_system.profession_leaderboard,
                &state.ranking_system.adventure_leaderboard,
            ];
            // A stale board must neither be used as a delta base nor be
            // "repaired" by an event that didn't change that aggregate.
            const STALE: i64 = 12345;
            for board in &boards {
                board.update(1, STALE);
            }
            let mut worker =
                ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
            worker
                .handle_update(experience(1, new), 7, experience(1, old))
                .await;
            for ((board, before), after) in boards.iter().zip(totals(old)).zip(totals(new)) {
                let expected = if before != after { after } else { STALE };
                assert_eq!(
                    board.get_value(&1),
                    Some(expected),
                    "old={old:?}, new={new:?}"
                );
            }
            let mut expected = Vec::new();
            let mut expected_writes = HashMap::new();
            for &(skill, old_xp) in old {
                if let Some(&(_, xp)) = new.iter().find(|(id, _)| *id == skill) {
                    if skill != 99
                        && experience_to_level(i64::from(xp))
                            != experience_to_level(i64::from(old_xp))
                    {
                        expected.push(format!("level:skill-{skill}"));
                    }
                    if xp > old_xp {
                        expected_writes.insert((1, skill), xp);
                        if skill == 10 || skill == 11 {
                            expected.push(format!("xp:skill-{skill}"));
                        }
                    }
                }
            }
            let mut actual = Vec::new();
            while let Ok(event) = notifications.try_recv() {
                match event {
                    OutboundWebSocketMessages::Level { skill_name, .. } => {
                        actual.push(format!("level:{skill_name}"))
                    }
                    OutboundWebSocketMessages::Experience { skill_name, .. } => {
                        actual.push(format!("xp:{skill_name}"))
                    }
                    _ => {}
                }
            }
            assert_eq!(actual, expected, "old={old:?}, new={new:?}");
            assert_eq!(
                worker
                    .pending
                    .upserts
                    .iter()
                    .map(|(&key, row)| (key, row.experience))
                    .collect::<HashMap<_, _>>(),
                expected_writes
            );
            assert!(worker.pending.deletes.is_empty());
        }
    }

    #[test]
    fn experience_rows_are_flattened_lazily_without_losing_totals() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        state.ranking_system.global_leaderboard.update(1, 1);
        state.ranking_system.global_leaderboard.update(2, 1);
        let data = vec![
            ExperienceState {
                entity_id: 1,
                experience_stacks: vec![
                    ExperienceStack {
                        skill_id: 10,
                        quantity: 100,
                    },
                    ExperienceStack {
                        skill_id: 11,
                        quantity: 200,
                    },
                ],
            },
            ExperienceState {
                entity_id: 2,
                experience_stacks: vec![ExperienceStack {
                    skill_id: 10,
                    quantity: 400,
                }],
            },
        ];
        let mut rows = initial_experience_rows(&state, data, 7);
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&1),
            Some(1)
        );
        let first = rows.next().unwrap();
        assert_eq!(
            (
                first.entity_id,
                first.skill_id,
                first.experience,
                first.region
            ),
            (1, 10, 100, 7)
        );
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&1),
            Some(300)
        );
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&2),
            Some(1)
        );
        assert_eq!(rows.next().unwrap().skill_id, 11);
        assert_eq!(rows.next().unwrap().experience, 400);
        assert_eq!(
            state.ranking_system.global_leaderboard.get_value(&2),
            Some(400)
        );
        assert!(rows.next().is_none());
    }

    #[tokio::test]
    async fn unchanged_event_does_not_register_an_unused_player_handle() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        assert_eq!(state.ranking_system.players.len(), 0);
        worker
            .handle_update(experience(1, &[(10, 100)]), 7, experience(1, &[(10, 100)]))
            .await;
        assert_eq!(state.ranking_system.players.len(), 0);
    }

    #[tokio::test]
    async fn debug_rank_logging_does_not_change_notification_payloads_or_order() {
        let mut runs = Vec::new();
        for level in [tracing::Level::INFO, tracing::Level::DEBUG] {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(level)
                .with_writer(std::io::sink)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
            let state = AppState::new(
                sea_orm::DatabaseConnection::default(),
                tx,
                Default::default(),
            );
            let _subscriber = subscribe_xp(&state).await;
            state.skill_desc.write().insert(
                10,
                ::entity::skill_desc::Model {
                    id: 10,
                    skill: 10,
                    name: "Mining".into(),
                    skill_category: 1,
                    description: String::new(),
                    icon_asset_name: String::new(),
                    title: String::new(),
                },
            );
            let mut worker = ExperienceStateWorker::new(state, 100, Duration::from_secs(10));
            worker
                .handle_update(experience(1, &[(10, 600)]), 7, experience(1, &[(10, 500)]))
                .await;
            let mut events = Vec::new();
            while let Ok(event) = notifications.try_recv() {
                let mut event = serde_json::to_value(event).unwrap();
                // The asynchronous publisher may run at different instants in
                // the two runs; compare notification data independently of rank.
                if let Some(content) = event
                    .get_mut("c")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    content.remove("rank");
                }
                events.push(event);
            }
            assert_eq!(events.len(), 4);
            runs.push(events);
        }
        assert_eq!(runs[0], runs[1]);
    }

    #[tokio::test]
    async fn live_updates_keep_each_notification_and_immediate_scores() {
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let _subscriber = subscribe_xp(&state).await;
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        let row = |quantity| ExperienceState {
            entity_id: 1,
            experience_stacks: vec![ExperienceStack {
                skill_id: 10,
                quantity,
            }],
        };
        for (old, new) in [(100, 200), (200, 300)] {
            worker.handle_update(row(new), 7, row(old)).await;
            assert_eq!(
                state.ranking_system.global_leaderboard.get_value(&1),
                Some(i64::from(new))
            );
            match notifications
                .try_recv()
                .expect("notify without waiting for a batch or ranking publication")
            {
                OutboundWebSocketMessages::TotalExperience {
                    experience,
                    user_id,
                    ..
                } => {
                    assert_eq!(user_id, 1);
                    assert_eq!(experience, new as u64);
                }
                _ => panic!("expected total experience notification"),
            }
        }
        assert!(notifications.try_recv().is_err());
    }

    #[tokio::test]
    async fn insert_keeps_xp_per_hour_for_online_and_offline_players() {
        use entity::player_state::{
            Model, OffsetCoordinatesSmallMessage, TeleportLocation, TeleportLocationType,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let mut worker = ExperienceStateWorker::new(state.clone(), 100, Duration::from_secs(10));
        for (id, signed_in, previous) in
            [(1, true, None), (2, false, Some(50)), (3, true, Some(200))]
        {
            state.player_state.insert(
                id,
                Model {
                    teleport_location: TeleportLocation {
                        location: OffsetCoordinatesSmallMessage {
                            x: 0,
                            z: 0,
                            dimension: 0,
                        },
                        location_type: TeleportLocationType::BirthLocation,
                    },
                    entity_id: id,
                    time_played: 0,
                    session_start_timestamp: 0,
                    time_signed_in: 7200,
                    sign_in_timestamp: 0,
                    signed_in,
                    traveler_tasks_expiration: 0,
                    region: 7,
                },
            );
            if let Some(previous) = previous {
                state.ranking_system.global_leaderboard.update(id, previous);
            }
            worker
                .handle_insert(
                    ExperienceState {
                        entity_id: id as u64,
                        experience_stacks: vec![ExperienceStack {
                            skill_id: 10,
                            quantity: 100,
                        }],
                    },
                    7,
                )
                .await;
            assert_eq!(state.ranking_system.xp_per_hour.get_value(&id), Some(50));
            assert_eq!(
                state.ranking_system.global_leaderboard.get_value(&id),
                Some(std::cmp::max(previous.unwrap_or(0), 100))
            );
        }
    }

    #[tokio::test]
    async fn initial_sync_barrier_waits_for_preceding_live_writes() {
        let model = ::entity::experience_state::Model {
            entity_id: 1,
            skill_id: 10,
            experience: 100,
            region: 7,
        };
        let db = sea_orm::MockDatabase::new(sea_orm::DbBackend::Postgres)
            .append_exec_results([sea_orm::MockExecResult::default()])
            .into_connection();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        let worker = start_experience_state_db_worker(state);
        worker
            .send(ExperienceStateDbOperation::Upsert(vec![model], vec![]))
            .await
            .unwrap();
        let (done, drained) = tokio::sync::oneshot::channel();
        worker
            .send(ExperienceStateDbOperation::Barrier(done))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), drained)
            .await
            .unwrap()
            .unwrap();
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 1);
        assert!(format!("{:?}", log[0]).contains("INSERT INTO"));
    }

    #[tokio::test]
    async fn claim_history_and_xp_are_written_in_one_transaction() {
        let model = ::entity::experience_state::Model {
            entity_id: 1,
            skill_id: 10,
            experience: 120,
            region: 7,
        };
        let db = sea_orm::MockDatabase::new(sea_orm::DbBackend::Postgres)
            .append_exec_results(vec![sea_orm::MockExecResult::default(); 2])
            .into_connection();
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        let _subscriber = state
            .subscribe_test_client(&[
                ("experience_history", Some(1)),
                ("claim_experience_history", Some(99)),
            ])
            .await;
        let worker = start_experience_state_db_worker(state);
        let event = ObservedClaimExperience {
            recorded_at: chrono::Utc::now(),
            player_id: 1,
            skill_id: 10,
            previous_experience: 100,
            experience: 120,
            region: 7,
            location: crate::claims::claim_location::ClaimAtLocation::Claim(99),
        };
        worker
            .send(ExperienceStateDbOperation::Upsert(
                vec![model],
                vec![event.clone(), event],
            ))
            .await
            .unwrap();
        let (done, drained) = tokio::sync::oneshot::channel();
        worker
            .send(ExperienceStateDbOperation::Barrier(done))
            .await
            .unwrap();
        drained.await.unwrap();
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::ExperienceHistoryChanged { user_id: 1 }
        ));
        assert!(matches!(
            notifications.try_recv().unwrap(),
            OutboundWebSocketMessages::ClaimExperienceHistoryChanged { claim_id: 99 }
        ));
        assert!(notifications.try_recv().is_err());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 1);
        let transaction = format!("{:?}", log[0]);
        assert!(transaction.as_str().contains("experience_state"));
        assert!(transaction.as_str().contains("player_experience_history"));
        assert!(transaction.as_str().contains("COMMIT"));
    }

    #[tokio::test]
    async fn failed_history_write_does_not_notify_player_or_claim() {
        let db = sea_orm::MockDatabase::new(sea_orm::DbBackend::Postgres)
            .append_exec_results([sea_orm::MockExecResult::default()])
            .append_exec_errors([sea_orm::DbErr::Custom("history write failed".into())])
            .into_connection();
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db, tx, Default::default());
        let _subscriber = state
            .subscribe_test_client(&[
                ("experience_history", Some(1)),
                ("claim_experience_history", Some(99)),
            ])
            .await;
        let worker = start_experience_state_db_worker(state);
        let model = ::entity::experience_state::Model {
            entity_id: 1,
            skill_id: 10,
            experience: 120,
            region: 7,
        };
        worker
            .send(ExperienceStateDbOperation::Upsert(
                vec![model],
                vec![ObservedClaimExperience {
                    recorded_at: chrono::Utc::now(),
                    player_id: 1,
                    skill_id: 10,
                    previous_experience: 100,
                    experience: 120,
                    region: 7,
                    location: crate::claims::claim_location::ClaimAtLocation::Claim(99),
                }],
            ))
            .await
            .unwrap();
        let (done, drained) = tokio::sync::oneshot::channel();
        worker
            .send(ExperienceStateDbOperation::Barrier(done))
            .await
            .unwrap();
        drained.await.unwrap();
        assert!(notifications.try_recv().is_err());
    }
}
