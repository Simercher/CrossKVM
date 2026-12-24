//! Whether the user wants the lock. This lives only in memory. The lock ends by
//! itself when the input returns, on a disconnect and when sharing stops.

#[derive(Default)]
struct State {
    locked: bool,
    /// Counts how often the lock ended by itself.
    ends: u64,
    /// The last end that the engine knows of, or that left no engine.
    settled: u64,
}

#[derive(Default)]
pub(super) struct Choice(std::sync::Mutex<State>);
impl Choice {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(super) fn locked(&self) -> bool {
        self.state().locked
    }
    /// A request keeps this from when the user made it, because it may have to
    /// wait. An end after that moment also ends what was asked for.
    pub(super) fn moment(&self) -> u64 {
        self.state().ends
    }
    pub(super) fn ended_since(&self, moment: u64) -> bool {
        self.state().ends != moment
    }
    /// Returns false for a lock that ended since the user asked for it.
    pub(super) fn set(&self, locked: bool, asked: u64) -> bool {
        let mut state = self.state();
        let valid = !locked || state.ends == asked;
        if valid {
            state.locked = locked;
        }
        valid
    }
    /// The lock ended, but the engine may still have it.
    pub(super) fn end(&self) {
        let mut state = self.state();
        state.ends += 1;
        state.locked = false;
    }
    /// An end that the engine may not know of yet.
    pub(super) fn unsettled_end(&self) -> Option<u64> {
        let state = self.state();
        (state.ends != state.settled).then_some(state.ends)
    }
    pub(super) fn settle(&self, end: u64) {
        self.state().settled = end;
    }
}
