//! Game Mode: the engine sends pointer motion instead of positions and keeps the
//! edges locked. It is never saved, and it never touches the saved edge lock, so
//! the lock from before is always the saved one, also after a crash.

use super::*;

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[derive(Clone, Copy, Debug, Default)]
struct State {
    /// Identifies the user's current request; 0 while Game Mode is not wanted.
    request: u64,
    last_request: u64,
    /// The running engine confirmed that it is on.
    engine: bool,
}

/// Written only while `inner` is locked.
#[derive(Default)]
pub(super) struct GameMode(std::sync::Mutex<State>);
impl GameMode {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn request(&self) -> u64 {
        self.state().request
    }
    fn begin(&self) {
        let mut state = self.state();
        if state.request == 0 {
            state.last_request += 1;
            state.request = state.last_request;
        }
    }
    fn withdraw(&self) {
        self.state().request = 0;
    }
    pub(super) fn wanted(&self) -> bool {
        self.request() != 0
    }
    pub(super) fn in_engine(&self) -> bool {
        self.state().engine
    }
    /// A new engine, or a new server inside it, always starts without it.
    pub(super) fn engine_restarted(&self) {
        self.state().engine = false;
    }
}

impl Snapshot {
    pub(crate) fn can_change_game_mode(&self) -> bool {
        self.config.offers_game_mode()
            && self.config.engine_has_game_mode()
            && (self.engine == "ready" || self.game_mode)
    }
}

impl Runtime {
    pub async fn set_game_mode(&self, on: bool) -> Result<()> {
        let _changing = self.edge_lock.changes.lock().await;
        self.change_game_mode(on).await
    }

    pub async fn toggle_game_mode(&self) -> Result<()> {
        let _changing = self.edge_lock.changes.lock().await;
        // Read only once it is this change's turn, or two toggles would agree.
        let on = self.inner.lock().await.state.game_mode;
        self.change_game_mode(!on).await
    }

    /// Reports a failure in the main window, which the caller then opens.
    pub async fn toggle_game_mode_from_tray(&self) -> bool {
        let result = self.toggle_game_mode().await;
        if let Err(error) = &result {
            self.log("error", &format!("托盘操作失败：{error:#}")).await;
        }
        result.is_ok()
    }

    /// A press of the hotkey, which only the engine reports.
    pub(crate) async fn press_game_mode(&self) {
        if !self.snapshot().await.can_change_game_mode() {
            return;
        }
        if let Err(error) = self.toggle_game_mode().await {
            self.log("error", &format!("{error:#}")).await;
        }
    }

    /// The caller holds `changes`.
    async fn change_game_mode(&self, on: bool) -> Result<()> {
        if !on {
            return self.leave_game_mode().await;
        }
        {
            let i = self.inner.lock().await;
            let config = &i.state.config;
            ensure!(
                config.offers_game_mode(),
                "只有作为键鼠提供端的 Mac 支持游戏模式"
            );
            ensure!(
                config.engine_has_game_mode(),
                "外部引擎不支持游戏模式，请改用内置引擎"
            );
            ensure!(
                i.state.engine == "ready",
                "请先开始共享，连接后再开启游戏模式"
            );
            self.edge_lock.game.begin();
        }
        let result = self.command_engine(Command::GameMode).await;
        if result.is_err() {
            if self.edge_lock.game.in_engine() {
                self.show_unchanged_edge_lock().await;
            } else {
                self.abandon_game_mode().await;
            }
        }
        result
    }

    /// Ends Game Mode with the edge lock as it was before. The caller holds
    /// `changes`.
    async fn leave_game_mode(&self) -> Result<()> {
        if !self.edge_lock.game.wanted() {
            return Ok(());
        }
        let locked = self.inner.lock().await.store.value.edge_locked;
        if self.edge_lock_engine_ready().await {
            if let Err(error) = self.command_engine(Command::Lock(locked)).await {
                // Without its engine there is nothing left to end.
                if self.edge_lock_engine_ready().await {
                    self.show_unchanged_edge_lock().await;
                    return Err(error);
                }
            }
        }
        let mut i = self.inner.lock().await;
        if self.edge_lock.game.wanted() {
            // reconcile_edge_lock gives this to an engine that is still running.
            self.show_game_mode_ended(&mut i.state, locked);
        }
        Ok(())
    }

    /// The input came back from the other computer, which ends Game Mode. Runs in
    /// the background: the confirmation arrives through the caller's event loop.
    pub(in crate::runtime) fn input_returned(self: &Arc<Self>) {
        let request = self.edge_lock.game.request();
        if request == 0 {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let _changing = this.edge_lock.changes.lock().await;
            // The user may have turned it off and on again meanwhile.
            if this.edge_lock.game.request() != request {
                return;
            }
            if let Err(error) = this.leave_game_mode().await {
                this.log("error", &format!("{error:#}")).await;
            }
        });
    }

    pub(super) fn show_game_mode_ended(&self, state: &mut Snapshot, locked: bool) {
        self.edge_lock.game.withdraw();
        state.edge_locked = locked;
        if std::mem::take(&mut state.game_mode) {
            self.edge_lock.notify_game_mode(false);
        }
        self.publish();
    }

    /// The engine is gone, and Game Mode with it.
    pub(super) fn forget_game_mode(&self, i: &mut Inner) {
        self.edge_lock.game.engine_restarted();
        if self.edge_lock.game.wanted() {
            let locked = i.store.value.edge_locked;
            self.show_game_mode_ended(&mut i.state, locked);
        }
    }

    /// A new session starts without Game Mode.
    pub(in crate::runtime) async fn reset_game_mode(&self) {
        self.forget_game_mode(&mut *self.inner.lock().await);
    }

    pub(super) async fn observe_game_mode(&self, on: bool) {
        let mut i = self.inner.lock().await;
        self.edge_lock.game.state().engine = on;
        if on {
            self.edge_lock.game.begin();
            self.edge_lock.engine.send_replace(EngineLock::Known(true));
            i.state.edge_locked = true;
            if !std::mem::replace(&mut i.state.game_mode, true) {
                self.edge_lock.notify_game_mode(true);
            }
            self.publish();
        } else {
            // The engine unlocks now; a running command may lock it again.
            let locked = *self.edge_lock.engine.borrow() == EngineLock::Changing(true);
            self.show_game_mode_ended(&mut i.state, locked);
        }
        drop(i);
        self.trace("gameMode.engine", json!({"on":on})).await;
    }

    /// The engine did not take Game Mode, also when it was restarted on purpose
    /// and should have it back. The caller holds `changes`.
    pub(super) async fn abandon_game_mode(&self) {
        let known = {
            let mut i = self.inner.lock().await;
            let locked = i.store.value.edge_locked;
            self.show_game_mode_ended(&mut i.state, locked);
            matches!(*self.edge_lock.engine.borrow(), EngineLock::Known(_))
        };
        // With a known state, reconcile_edge_lock restores the lock from before.
        if !known {
            self.show_unchanged_edge_lock().await;
        }
    }
}
