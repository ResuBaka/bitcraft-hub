// Bench-only addition to db_connection.rs in BOTH private SDK builds.
// Exercise the generated bindings and SDK dispatch with no transport/task timing.
impl<M: SpacetimeModule> DbContextImpl<M> {
    pub fn offline_speed_context() -> Self {
        let (rt, handle) = enter_or_create_runtime().unwrap();
        let (pending, recv) = mpsc::unbounded();
        build_db_ctx(
            handle,
            build_db_ctx_inner(rt, None, None, None),
            mpsc::unbounded().0,
            Arc::new(TokioMutex::new(mpsc::unbounded().1)),
            pending,
            Arc::new(TokioMutex::new(recv)),
            None,
            true,
            None,
        )
    }

    pub fn offline_speed_register(&self) {
        self.apply_pending_mutations().unwrap();
    }

    pub fn offline_speed_apply(&self, mut update: M::DbUpdate, snapshot: bool) {
        if snapshot {
            update.mark_initial();
            self.apply_update(update, |_| Event::SubscribeApplied);
        } else {
            self.apply_update(update, |_| Event::Transaction);
        }
    }
}
