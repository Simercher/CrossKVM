//! Game Mode: the engine sends pointer motion instead of positions and keeps the
//! edges locked. It is never saved. It ends with the lock, but the lock stays when
//! the user turns it off.

use super::*;

#[cfg(all(test, target_os = "macos"))]
pub(super) mod tests;

impl Snapshot {
    pub(crate) fn can_change_game_mode(&self) -> bool {
        self.config.offers_game_mode()
            && self.config.engine_has_game_mode()
            && (self.engine == "ready" || self.game_mode)
    }
}

impl Runtime {
    pub async fn set_game_mode(&self, on: bool) -> Result<()> {
        let asked = self.edge_lock.choice.moment();
        let _changing = self.edge_lock.changes.lock().await;
        self.change_game_mode(on, asked).await
    }

    pub async fn toggle_game_mode(&self) -> Result<()> {
        let asked = self.edge_lock.choice.moment();
        let _changing = self.edge_lock.changes.lock().await;
        // Read only once it is this change's turn, or two toggles would agree.
        let on = self.inner.lock().await.state.game_mode;
        self.change_game_mode(!on, asked).await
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
    pub(super) async fn change_game_mode(&self, on: bool, asked: u64) -> Result<()> {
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
        }
        if self.edge_lock.choice.ended_since(asked) {
            return Ok(());
        }
        let result = self.command_engine(Command::GameMode).await;
        if result.is_ok() {
            // Includes the lock. If that ended meanwhile, reconcile_edge_lock
            // ends both in the engine.
            self.edge_lock.choice.set(true, asked);
        } else if self.edge_lock.game_in_engine() {
            self.show_unchanged_edge_lock().await;
        } else {
            self.abandon_game_mode().await;
        }
        result
    }

    /// Ends only Game Mode. The lock stays, unless it should have ended with the
    /// input's return and that failed. The caller holds `changes`.
    async fn leave_game_mode(&self) -> Result<()> {
        if !self.inner.lock().await.state.game_mode {
            return Ok(());
        }
        let locked = self.edge_lock.choice.locked();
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
        if i.state.game_mode {
            // reconcile_edge_lock gives this to an engine that is still running.
            self.show_game_mode_ended(&mut i.state, locked);
        }
        Ok(())
    }

    pub(super) fn show_game_mode_ended(&self, state: &mut Snapshot, locked: bool) {
        state.edge_locked = locked;
        if std::mem::take(&mut state.game_mode) {
            self.edge_lock.notify_game_mode(false);
        }
        self.publish();
    }

    pub(super) async fn observe_game_mode(&self, on: bool) {
        let mut i = self.inner.lock().await;
        self.edge_lock.set_game_in_engine(on);
        if on {
            let before = self.edge_lock.engine.send_replace(EngineLock::Known(true));
            // Whoever sent a command knows whether it is still wanted.
            if before != EngineLock::Changing(true) {
                let choice = &self.edge_lock.choice;
                choice.set(true, choice.moment());
            }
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
            let locked = self.edge_lock.choice.locked();
            self.show_game_mode_ended(&mut i.state, locked);
            matches!(*self.edge_lock.engine.borrow(), EngineLock::Known(_))
        };
        // With a known state, reconcile_edge_lock gives the engine the choice.
        if !known {
            self.show_unchanged_edge_lock().await;
        }
    }
}
