//! Edge lock: one state shared by the hotkey, the main window and the tray.
//! While an engine runs it owns the state and its log is the only confirmation.

use super::*;

mod choice;
mod game_mode;
use choice::Choice;

const CONFIRM_TIMEOUT: Duration = Duration::from_millis(700);
const COMMAND_ATTEMPTS: usize = 2;
/// How late the second report of one hotkey press may still arrive.
const SAME_PRESS_WINDOW: Duration = Duration::from_secs(2);
/// The report of a crossing that the engine made just before it locked may
/// still be on its way.
pub(super) const LOCKED_CROSSING_GRACE: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineEvent {
    /// The lock changed while running, by the hotkey or by an injected command.
    Changed(bool),
    /// The engine locked itself at startup because Scroll Lock is on.
    ScrollLock,
    /// The engine's server began with this state from its launch settings, at
    /// launch or when it is created again in the same process after a sleep.
    Started(bool),
    /// Logged just before the lock change that belongs to it, if there is one.
    GameMode(bool),
}

fn parse_event(line: &str) -> Option<EngineEvent> {
    let (_, message) = line.split_once("INFO: ")?;
    match message.trim() {
        "cursor locked to current computer" => Some(EngineEvent::Changed(true)),
        "cursor unlocked from current computer" => Some(EngineEvent::Changed(false)),
        "scroll lock is on, locking cursor to computer" => Some(EngineEvent::ScrollLock),
        "default computer lock is on, locking cursor to computer" => {
            Some(EngineEvent::Started(true))
        }
        // An unlocked start logs nothing itself. This line precedes the new
        // server, whose own line follows if it starts locked.
        "resume" => Some(EngineEvent::Started(false)),
        "ddc game mode on" => Some(EngineEvent::GameMode(true)),
        "ddc game mode off" => Some(EngineEvent::GameMode(false)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeLockNotice {
    sequence: u64,
    pub locked: bool,
    /// Set when Game Mode changed, which is the news instead of the lock.
    pub game_mode: Option<bool>,
}

/// What a running engine is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    /// An explicit lock state, without Game Mode.
    Lock(bool),
    /// Game Mode, which includes the lock.
    GameMode,
}
impl Command {
    fn locks(self) -> bool {
        self != Self::Lock(false)
    }
}

/// What is known about the lock inside the current engine. Anything other than
/// `Known(false)` may be locked and must never be shown as unlocked for long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineLock {
    Known(bool),
    /// This state has to reach the engine, or was sent and is not confirmed yet.
    Changing(bool),
    /// The engine confirmed nothing. Only a new choice sends a command again.
    Unconfirmed,
}

/// Who reported a press of the edge lock hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HotkeySource {
    Engine,
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    System,
}

pub(crate) struct EdgeLock {
    /// Serializes requested changes; never held while an engine line is applied.
    changes: Mutex<()>,
    /// Written only while `inner` is locked.
    engine: watch::Sender<EngineLock>,
    /// The running engine confirmed that Game Mode is on. Written only while
    /// `inner` is locked.
    game_in_engine: AtomicBool,
    choice: Choice,
    /// Recent presses that only one source has reported, all from that source.
    presses: std::sync::Mutex<Vec<(HotkeySource, std::time::Instant)>>,
    notices: watch::Sender<EdgeLockNotice>,
    announced_session: AtomicU64,
    /// The last session whose engine connected.
    connected_session: AtomicU64,
}
impl Default for EdgeLock {
    fn default() -> Self {
        Self {
            changes: Mutex::new(()),
            engine: watch::channel(EngineLock::Known(false)).0,
            game_in_engine: AtomicBool::new(false),
            choice: Choice::default(),
            presses: std::sync::Mutex::default(),
            notices: watch::channel(EdgeLockNotice::default()).0,
            announced_session: AtomicU64::new(0),
            connected_session: AtomicU64::new(0),
        }
    }
}
impl EdgeLock {
    fn notify(&self, locked: bool) {
        self.notices.send_modify(|notice| {
            notice.sequence += 1;
            notice.locked = locked;
            notice.game_mode = None;
        });
    }

    fn notify_game_mode(&self, on: bool) {
        self.notices.send_modify(|notice| {
            notice.sequence += 1;
            notice.game_mode = Some(on);
        });
    }

    /// Whether the engine confirmed exactly this state.
    fn confirmed(&self, state: EngineLock, command: Command) -> bool {
        state == EngineLock::Known(command.locks())
            && self.game_in_engine() == (command == Command::GameMode)
    }

    fn game_in_engine(&self) -> bool {
        self.game_in_engine.load(Ordering::Acquire)
    }

    /// A new engine, or a new server inside it, always starts without it.
    fn set_game_in_engine(&self, on: bool) {
        self.game_in_engine.store(on, Ordering::Release);
    }

    pub(super) fn engine_connected(&self, session: u64) {
        self.connected_session.store(session, Ordering::Release);
    }

    pub(super) fn was_connected(&self, session: u64) -> bool {
        self.connected_session.load(Ordering::Acquire) == session
    }

    /// The input is back on this computer, which ends the lock and Game Mode.
    /// They stay shown until reconcile_edge_lock or the next engine applies it.
    pub(super) fn input_returned(&self) {
        self.choice.end();
    }

    /// While the engine starts, macOS may report one press both to it and to the
    /// application, in either order. The second report is not another press.
    fn is_new_press(&self, source: HotkeySource) -> bool {
        let mut presses = self
            .presses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        presses.retain(|(_, at)| at.elapsed() < SAME_PRESS_WINDOW);
        if presses.first().is_some_and(|(first, _)| *first != source) {
            presses.remove(0);
            return false;
        }
        presses.push((source, std::time::Instant::now()));
        true
    }
}

impl Snapshot {
    /// The lock belongs to the provider; the choice is inert elsewhere.
    pub(crate) fn edges_locked(&self) -> bool {
        self.edge_locked && self.controls_edge_lock()
    }
    pub(crate) fn controls_edge_lock(&self) -> bool {
        self.config.role == "host" && self.config.mode == OperationMode::Sharing
    }
}

impl Runtime {
    pub(crate) fn edge_lock_notices(&self) -> watch::Receiver<EdgeLockNotice> {
        self.edge_lock.notices.subscribe()
    }

    fn show_edge_lock(&self, state: &mut Snapshot, locked: bool) {
        if state.edge_locked != locked {
            state.edge_locked = locked;
            self.publish();
            self.edge_lock.notify(locked);
        }
    }

    /// Without a lock or Game Mode this changes nothing.
    fn show_ended(&self, state: &mut Snapshot) {
        if state.game_mode {
            self.show_game_mode_ended(state, false);
        }
        self.show_edge_lock(state, false);
    }

    pub async fn toggle_edge_lock(&self) -> Result<()> {
        let asked = self.edge_lock.choice.moment();
        let _changing = self.edge_lock.changes.lock().await;
        // Read only once it is this change's turn, or two toggles would agree.
        let locked = self.inner.lock().await.state.edge_locked;
        self.change_edge_lock(!locked, asked).await
    }

    /// Reports a failure in the main window, which the caller then opens.
    pub async fn toggle_edge_lock_from_tray(&self) -> bool {
        let result = self.toggle_edge_lock().await;
        if let Err(error) = &result {
            self.log("error", &format!("托盘操作失败：{error:#}")).await;
        }
        result.is_ok()
    }

    pub async fn set_edge_lock(&self, locked: bool) -> Result<()> {
        let asked = self.edge_lock.choice.moment();
        let _changing = self.edge_lock.changes.lock().await;
        self.change_edge_lock(locked, asked).await
    }

    /// The caller holds `changes`.
    async fn change_edge_lock(&self, locked: bool, asked: u64) -> Result<()> {
        let choice = &self.edge_lock.choice;
        if locked && choice.ended_since(asked) {
            return Ok(());
        }
        if locked && choice.locked() && self.inner.lock().await.state.game_mode {
            // Game Mode holds the lock already; an unlock is what ends it.
            return Ok(());
        }
        if self.edge_lock_engine_ready().await {
            if let Err(error) = self.command_engine(Command::Lock(locked)).await {
                // Without its engine the choice applies at the next start.
                if self.edge_lock_engine_ready().await {
                    self.show_unchanged_edge_lock().await;
                    return Err(error);
                }
            }
        }
        // A starting engine gets the choice from reconcile_edge_lock.
        let mut i = self.inner.lock().await;
        if !choice.set(locked, asked) {
            return Ok(());
        }
        self.edge_lock.engine.send_if_modified(|state| {
            let unsettled = !matches!(state, EngineLock::Known(_));
            if unsettled {
                *state = EngineLock::Changing(locked);
            }
            unsettled
        });
        if i.state.game_mode {
            self.show_game_mode_ended(&mut i.state, locked);
        }
        self.show_edge_lock(&mut i.state, locked);
        Ok(())
    }

    async fn edge_lock_engine_ready(&self) -> bool {
        let i = self.inner.lock().await;
        i.state.config.role == "host" && i.state.engine == "ready"
    }

    /// The caller holds `changes`. The engine logs only real changes, so its rule
    /// for each command first sets the opposite state (see server_config). Every
    /// command that arrives is therefore confirmed, also when it is repeated.
    async fn command_engine(&self, command: Command) -> Result<()> {
        let changing = EngineLock::Changing(command.locks());
        let mut engine = self.edge_lock.engine.subscribe();
        for _ in 0..COMMAND_ATTEMPTS {
            let before = {
                let _inner = self.inner.lock().await;
                let before = *engine.borrow_and_update();
                if self.edge_lock.confirmed(before, command) {
                    return Ok(());
                }
                self.edge_lock.engine.send_replace(changing);
                before
            };
            let sent = match command {
                Command::Lock(locked) => self.platform.inject_edge_lock(locked).await,
                Command::GameMode => self.platform.inject_game_mode().await,
            };
            if let Err(error) = sent {
                // The helper fails before it sends anything, unless it hangs.
                if !error.is::<tokio::time::error::Elapsed>() {
                    let _inner = self.inner.lock().await;
                    self.edge_lock.engine.send_if_modified(|state| {
                        let unchanged = *state == changing;
                        if unchanged {
                            *state = before;
                        }
                        unchanged
                    });
                }
                return Err(error);
            }
            let confirmed = tokio::time::timeout(
                CONFIRM_TIMEOUT,
                engine.wait_for(|state| self.edge_lock.confirmed(*state, command)),
            );
            if confirmed.await.is_ok_and(|state| state.is_ok()) {
                return Ok(());
            }
        }
        if command == Command::GameMode || self.edge_lock.game_in_engine() {
            bail!(
                "键鼠引擎没有确认游戏模式的更改，边界可能仍被锁定；请重试，若仍失败请重新开始共享"
            )
        }
        bail!("键鼠引擎没有确认边界锁定的更改，边界可能仍被锁定；请重试，若仍失败请重新开始共享")
    }

    /// After a failed command: show the engine's state, or locked if it is not
    /// known, so that the user can always ask for an unlock.
    async fn show_unchanged_edge_lock(&self) {
        let mut i = self.inner.lock().await;
        let state = *self.edge_lock.engine.borrow();
        if let EngineLock::Known(actual) = state {
            self.show_edge_lock(&mut i.state, actual);
            return;
        }
        self.edge_lock.engine.send_replace(EngineLock::Unconfirmed);
        // No notice: the error is reported instead.
        i.state.edge_locked = true;
        self.publish();
    }

    /// Resolves once the engine is, or may be, locked.
    pub(super) async fn edges_may_be_locked(&self) {
        let mut engine = self.edge_lock.engine.subscribe();
        // The sender lives as long as this runtime, so this cannot fail.
        let _ = engine
            .wait_for(|state| *state != EngineLock::Known(false))
            .await;
    }

    /// A press of the hotkey, reported by the engine or by the system.
    pub(crate) async fn press_edge_lock(&self, source: HotkeySource) {
        if !self.edge_lock.is_new_press(source) || !self.snapshot().await.controls_edge_lock() {
            return;
        }
        if let Err(error) = self.toggle_edge_lock().await {
            self.log("error", &format!("{error:#}")).await;
        }
    }

    /// The state for a new engine, which also becomes the shown state.
    pub(super) async fn edge_lock_for_launch(&self) -> bool {
        let mut i = self.inner.lock().await;
        self.edge_lock.set_game_in_engine(false);
        let end = self.edge_lock.choice.unsettled_end();
        let locked = self.edge_lock.choice.locked();
        if !locked && (end.is_some() || i.state.game_mode) {
            self.show_ended(&mut i.state);
        }
        if let Some(end) = end {
            self.edge_lock.choice.settle(end);
        }
        if i.state.game_mode {
            // reconcile_edge_lock gives Game Mode back to an engine that was
            // restarted on purpose; until then its lock must hold.
            // Still "ready" from the old engine, which would send it to nobody.
            i.state.engine = "starting".into();
        }
        i.state.edge_locked = locked;
        self.edge_lock
            .engine
            .send_replace(EngineLock::Known(locked));
        locked
    }

    pub(super) async fn observe_edge_lock(&self, line: &str) {
        let Some(event) = parse_event(line) else {
            return;
        };
        let locked = match event {
            EngineEvent::Changed(locked) | EngineEvent::Started(locked) => locked,
            EngineEvent::ScrollLock => true,
            EngineEvent::GameMode(on) => return self.observe_game_mode(on).await,
        };
        if event == EngineEvent::Changed(false)
            && (self.edge_lock.game_in_engine() || self.inner.lock().await.state.game_mode)
        {
            // The engine has no Game Mode without the lock. Its line was lost, or
            // it was restarted and did not get Game Mode back yet.
            self.observe_game_mode(false).await;
        }
        {
            let mut i = self.inner.lock().await;
            // The first half of a command (see command_edge_lock) is no news.
            let before = *self.edge_lock.engine.borrow();
            if event == EngineEvent::Changed(locked) && before == EngineLock::Changing(!locked) {
                return;
            }
            self.edge_lock
                .engine
                .send_replace(EngineLock::Known(locked));
            match event {
                EngineEvent::Changed(_) => {
                    self.show_edge_lock(&mut i.state, locked);
                    // Whoever sent a command knows whether it is still wanted.
                    if before != EngineLock::Changing(locked) {
                        let choice = &self.edge_lock.choice;
                        choice.set(locked, choice.moment());
                    }
                }
                // Not the user's choice: keep that one, and leave the
                // notice to the connection announcement.
                EngineEvent::ScrollLock => {
                    i.state.edge_locked = true;
                    self.publish();
                }
                // The launch settings may be older than the user's last choice.
                // Publishing lets reconcile_edge_lock restore that choice, or
                // show the engine's state if it cannot.
                EngineEvent::Started(_) => {
                    self.edge_lock.set_game_in_engine(false);
                    if event == EngineEvent::Started(false) {
                        // After a sleep the input is back on this computer.
                        self.edge_lock.input_returned();
                        self.show_ended(&mut i.state);
                    }
                    i.state.edge_locked = self.edge_lock.choice.locked();
                    self.publish();
                }
                EngineEvent::GameMode(_) => {}
            }
        }
        self.trace(
            "edgeLock.engine",
            json!({"locked":locked,"event":format!("{event:?}")}),
        )
        .await;
    }

    /// The input came back from the other computer. Runs in the background: the
    /// confirmation arrives through the caller's event loop.
    pub(super) fn input_returned(self: &Arc<Self>) {
        self.edge_lock.input_returned();
        let this = self.clone();
        tokio::spawn(async move { this.reconcile_edge_lock().await });
    }

    /// The connection or the sharing ended, and its engine is gone.
    pub(super) fn end_edge_lock(&self, state: &mut Snapshot) {
        let choice = &self.edge_lock.choice;
        choice.end();
        choice.settle(choice.moment());
        if state.controls_edge_lock() {
            self.show_ended(state);
        } else {
            // It had no effect here, so its end is no news.
            state.edge_locked = false;
        }
    }

    /// Give the engine a choice made while it was starting, or an end of the lock
    /// that it does not know of. Announce a lock that is still on once per
    /// connection, and show the choice with no engine.
    pub(super) async fn reconcile_edge_lock(&self) {
        let _changing = self.edge_lock.changes.lock().await;
        let choice = &self.edge_lock.choice;
        let end = choice.unsettled_end();
        // The user may have asked for the lock again meanwhile.
        let ending = end.is_some() && !choice.locked();
        let (ready, command, actual) = {
            let mut i = self.inner.lock().await;
            let running = matches!(i.state.engine.as_str(), "starting" | "ready");
            if !running || i.state.config.role != "host" {
                // The session of this engine still has to end Game Mode.
                if !i.state.game_mode && i.state.edge_locked != choice.locked() {
                    i.state.edge_locked = choice.locked();
                    self.publish();
                }
                return;
            }
            (
                i.state.engine == "ready",
                if ending {
                    Command::Lock(false)
                } else if i.state.game_mode {
                    Command::GameMode
                } else {
                    Command::Lock(i.state.edge_locked)
                },
                *self.edge_lock.engine.borrow(),
            )
        };
        let game_mode = command == Command::GameMode;
        // Only a connected engine gets Game Mode, as when the user turns it on.
        let settled = self.edge_lock.confirmed(actual, command) || game_mode && !ready;
        if (ending || actual != EngineLock::Unconfirmed) && !settled {
            if let Err(error) = self.command_engine(command).await {
                if !ready {
                    return;
                }
                if game_mode {
                    self.abandon_game_mode().await;
                } else {
                    self.show_unchanged_edge_lock().await;
                }
                self.log("error", &format!("{error:#}")).await;
            }
        }
        if let Some(end) = end {
            // Also after a reported failure: only the user repeats that one.
            choice.settle(end);
        }
        if ready {
            let session = self.active_session.load(Ordering::Acquire);
            let announced = self
                .edge_lock
                .announced_session
                .swap(session, Ordering::AcqRel);
            if announced != session && self.inner.lock().await.state.edge_locked {
                self.edge_lock.notify(true);
            }
        }
    }

    pub(super) fn start_edge_lock(self: &Arc<Self>) {
        let this = self.clone();
        let mut updates = this.updates.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = this.shutdown.cancelled() => break,
                    changed = updates.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                this.reconcile_edge_lock().await;
            }
        });
    }

    /// The system hotkey, needed until the engine certainly handles the hotkey
    /// itself. Both do for a moment; press_edge_lock counts such a press once.
    pub async fn edge_lock_shortcut(&self) -> Option<String> {
        let i = self.inner.lock().await;
        (i.state.controls_edge_lock() && i.state.engine != "ready")
            .then(|| i.state.config.lock_shortcut.clone())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod automatic_end_tests;
#[cfg(all(test, target_os = "macos"))]
mod return_tests;

#[cfg(test)]
mod tests {
    use super::super::pointer_bridge::tests::{attach_with_requests, fixture};
    use super::*;

    const LOCKED: &str = "[2026-12-23T00:00:00] INFO: cursor locked to current computer";
    const UNLOCKED: &str = "[2026-12-23T00:00:00] INFO: cursor unlocked from current computer";
    const SCROLL_LOCK: &str =
        "[2026-12-23T00:00:00] INFO: scroll lock is on, locking cursor to computer";
    const DEFAULT_LOCK: &str =
        "[2026-12-23T00:00:00] INFO: default computer lock is on, locking cursor to computer";
    const RESUME: &str = "[2026-12-23T00:00:00] INFO: resume";

    async fn engine_state(rt: &Runtime, engine: &str) {
        rt.inner.lock().await.state.engine = engine.into();
    }
    async fn shown(rt: &Runtime) -> bool {
        rt.snapshot().await.edge_locked
    }
    /// What a new engine would start with.
    pub(super) fn chosen(rt: &Runtime) -> bool {
        rt.edge_lock.choice.locked()
    }

    #[test]
    fn only_real_lock_changes_are_recognized() {
        assert_eq!(parse_event(LOCKED), Some(EngineEvent::Changed(true)));
        assert_eq!(parse_event(UNLOCKED), Some(EngineEvent::Changed(false)));
        assert_eq!(parse_event(SCROLL_LOCK), Some(EngineEvent::ScrollLock));
        assert_eq!(parse_event(DEFAULT_LOCK), Some(EngineEvent::Started(true)));
        assert_eq!(parse_event(RESUME), Some(EngineEvent::Started(false)));
        for other in [
            "[t] INFO: cursor is locked to computer, check scroll lock key",
            "[t] INFO: entering computer",
            "cursor locked to current computer",
        ] {
            assert_eq!(parse_event(other), None, "{other}");
        }
    }

    #[tokio::test]
    async fn a_choice_made_while_stopped_is_shown_used_at_the_next_start_and_never_saved() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let mut notices = rt.edge_lock_notices();
        rt.toggle_edge_lock().await.unwrap();
        assert!(shown(&rt).await && chosen(&rt));
        assert!(notices.has_changed().unwrap());
        assert!(notices.borrow_and_update().locked);
        // Repeating the same choice is not a change.
        rt.set_edge_lock(true).await.unwrap();
        assert!(!notices.has_changed().unwrap());
        assert!(rt.edge_lock_for_launch().await);
        // Saving a settings draft must not revert it, nor may stopping.
        rt.inner.lock().await.state.running = false;
        let config = rt.snapshot().await.config;
        rt.save(config).await.unwrap();
        let settings = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!settings.contains("edgeLocked"), "{settings}");
        rt.inner.lock().await.state.control_disconnected();
        rt.reconcile_edge_lock().await;
        assert!(shown(&rt).await && chosen(&rt));
        rt.toggle_edge_lock().await.unwrap();
        assert!(!shown(&rt).await && !chosen(&rt));
        assert!(!notices.borrow().locked);
    }

    #[tokio::test]
    async fn the_running_app_reconciles_the_lock_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        rt.start_background();
        tokio::task::yield_now().await;
        // Nothing runs, so a stale engine state must give way to the user's choice.
        rt.inner.lock().await.state.edge_locked = true;
        rt.updates.send_replace(rt.snapshot().await);
        tokio::time::timeout(Duration::from_secs(2), async {
            while shown(&rt).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn overlapping_toggles_are_applied_one_after_another() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let first = rt.edge_lock_notices().borrow().sequence;
        let held = rt.edge_lock.changes.lock().await;
        let toggles = [rt.clone(), rt.clone()]
            .map(|rt| tokio::spawn(async move { rt.toggle_edge_lock().await }));
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        drop(held);
        for toggle in toggles {
            toggle.await.unwrap().unwrap();
        }
        assert!(!shown(&rt).await && !chosen(&rt));
        assert_eq!(rt.edge_lock_notices().borrow().sequence, first + 2);
    }

    #[tokio::test]
    async fn an_engine_starts_with_the_chosen_lock_which_replaces_the_shown_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine::identity(dir.path()).unwrap();
        let _remote = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        for locked in [true, false] {
            rt.set_edge_lock(locked).await.unwrap();
            {
                let mut i = rt.inner.lock().await;
                i.state.config.display_id = "1".into();
                i.state.config.local_input = Some(17);
                i.state.config.peer_input = Some(1);
                // The settings are written before this path is rejected.
                i.state.config.deskflow_path = "/definitely/missing/deskflow-core".into();
                // Left over from an engine that locked itself, for example.
                i.state.edge_locked = !locked;
            }
            let peer = super::super::tests::peer();
            let started = rt
                .start_engine(&link, &peer, "127.0.0.1".parse().unwrap())
                .await;
            assert!(started
                .unwrap_err()
                .to_string()
                .contains("外部引擎路径无效"));
            let settings =
                std::fs::read_to_string(dir.path().join("deskflow/Deskflow.conf")).unwrap();
            assert!(settings.contains(&format!("defaultLockToComputerState={locked}\n")));
            assert_eq!(shown(&rt).await, locked);
        }
    }

    /// Feeds engine output through the same task as a real engine.
    pub(super) async fn engine_events(rt: &Arc<Runtime>) -> (Session, mpsc::Sender<engine::Event>) {
        let (remote, mut requests) = attach_with_requests(rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        let (events, received) = mpsc::channel(8);
        // A session whose messages or transitions nobody takes is closed.
        tokio::spawn(async move { while requests.recv().await.is_some() {} });
        let (transitions, mut taken) = mpsc::channel(8);
        tokio::spawn(async move { while taken.recv().await.is_some() {} });
        rt.watch_engine_events(
            &link,
            received,
            transitions,
            CancellationToken::new(),
            engine_session::EngineSide {
                peer_fingerprint: String::new(),
                host: true,
                local_device_id: rt.snapshot().await.device_id,
            },
        );
        (remote, events)
    }

    #[tokio::test]
    async fn engine_output_reaches_the_shown_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine_state(&rt, "ready").await;
        let (_remote, events) = engine_events(&rt).await;
        for (line, locked) in [(LOCKED, true), (UNLOCKED, false)] {
            events
                .send(engine::Event::Output(line.into()))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while shown(&rt).await != locked {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_pointer_poll_does_not_start_a_crossing_while_locked() {
        use crate::pointer::{mac::TEST_CURSOR, Point};
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        {
            let mut i = rt.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "manual".into(),
            });
            i.state.active_device_id = Some(i.state.device_id.clone());
            i.state.peer = Some(Peer {
                id: "receiver".into(),
                name: "Windows".into(),
                platform: "win32".into(),
                fingerprint: "a".repeat(64),
                file_transfer: false,
                lock_control: false,
                input_configured: true,
                retained_display: false,
                modifier_mapping: ModifierMapping::Original,
            });
        }
        let [inside, edge] = [1300.0, 1439.0].map(|x| Point { x, y: 450.0 });
        TEST_CURSOR.set(Some(inside));
        rt.start_pointer_poll();
        // There is no session, so a started crossing is logged as an error.
        let crossings = || async {
            let logs = rt.snapshot().await.logs;
            serde_json::to_string(&logs)
                .unwrap()
                .matches("共享会话已结束")
                .count()
        };
        for (locked, expected) in [(true, 0), (false, 1)] {
            rt.inner.lock().await.state.edge_locked = locked;
            for point in [inside, edge] {
                TEST_CURSOR.set(Some(point));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(crossings().await, expected, "locked: {locked}");
        }
        rt.shutdown.cancel();
        TEST_CURSOR.set(None);
    }

    #[tokio::test]
    async fn the_engine_hotkey_updates_the_shown_state_and_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine_state(&rt, "ready").await;
        let mut notices = rt.edge_lock_notices();
        for (line, locked) in [(LOCKED, true), (UNLOCKED, false)] {
            rt.observe_edge_lock(line).await;
            assert_eq!(shown(&rt).await, locked);
            assert_eq!(chosen(&rt), locked);
            assert!(notices.has_changed().unwrap());
            assert_eq!(notices.borrow_and_update().locked, locked);
        }
    }

    #[tokio::test]
    async fn scroll_lock_is_shown_without_replacing_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        assert!(!rt.edge_lock_for_launch().await);
        engine_state(&rt, "starting").await;
        let notices = rt.edge_lock_notices();
        rt.observe_edge_lock(SCROLL_LOCK).await;
        rt.reconcile_edge_lock().await;
        assert!(shown(&rt).await);
        assert!(!chosen(&rt));
        assert!(!notices.has_changed().unwrap(), "announced on connecting");
        engine_state(&rt, "ready").await;
        rt.reconcile_edge_lock().await;
        assert_eq!(notices.borrow().sequence, 1);
        engine_state(&rt, "stopped").await;
        rt.reconcile_edge_lock().await;
        assert!(!shown(&rt).await);
        // An explicit unlock is a user choice and works like any other change.
        rt.edge_lock_for_launch().await;
        engine_state(&rt, "ready").await;
        rt.observe_edge_lock(SCROLL_LOCK).await;
        rt.observe_edge_lock(UNLOCKED).await;
        assert!(!shown(&rt).await);
    }

    #[tokio::test]
    async fn a_lock_that_is_still_on_is_announced_once_per_connection() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        rt.set_edge_lock(true).await.unwrap();
        let mut notices = rt.edge_lock_notices();
        rt.edge_lock_for_launch().await;
        engine_state(&rt, "starting").await;
        rt.reconcile_edge_lock().await;
        assert!(!notices.has_changed().unwrap(), "not connected yet");
        engine_state(&rt, "ready").await;
        rt.reconcile_edge_lock().await;
        assert!(notices.has_changed().unwrap());
        assert!(notices.borrow_and_update().locked);
        // Neither an engine reconnect nor a restart is a new connection.
        engine_state(&rt, "starting").await;
        rt.reconcile_edge_lock().await;
        engine_state(&rt, "ready").await;
        rt.reconcile_edge_lock().await;
        assert!(!notices.has_changed().unwrap());
        rt.active_session.store(2, Ordering::Release);
        rt.reconcile_edge_lock().await;
        assert!(notices.has_changed().unwrap());
    }

    #[tokio::test]
    async fn locking_after_an_unlocked_connection_is_announced_once() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine_state(&rt, "ready").await;
        let mut notices = rt.edge_lock_notices();
        rt.reconcile_edge_lock().await;
        assert!(!notices.has_changed().unwrap());
        rt.observe_edge_lock(LOCKED).await;
        notices.borrow_and_update();
        rt.reconcile_edge_lock().await;
        assert!(!notices.has_changed().unwrap());
    }

    #[tokio::test]
    async fn the_system_hotkey_is_used_only_by_a_provider_until_its_engine_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        for (engine, expected) in [
            ("stopped", Some("control+alt+L")),
            ("error", Some("control+alt+L")),
            // The engine registers its own hotkey only some time after this.
            ("starting", Some("control+alt+L")),
            ("ready", None),
        ] {
            engine_state(&rt, engine).await;
            assert_eq!(
                rt.edge_lock_shortcut().await.as_deref(),
                expected,
                "{engine}"
            );
        }
        engine_state(&rt, "stopped").await;
        rt.inner.lock().await.state.config.role = "client".into();
        assert_eq!(rt.edge_lock_shortcut().await, None);
    }

    #[tokio::test]
    async fn a_press_reported_by_the_system_and_the_engine_toggles_once() {
        use HotkeySource::{Engine, System};
        for (reports, locked) in [
            (vec![System], true),
            (vec![Engine], true),
            (vec![System, Engine], true),
            (vec![Engine, System], true),
            // Two presses, also when the engine's reports lag behind.
            (vec![System, Engine, Engine, System], false),
            (vec![System, System, Engine, Engine], false),
            // Two presses before or after the engine takes over the hotkey.
            (vec![System, System], false),
            (vec![Engine, Engine], false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "starting").await;
            for source in &reports {
                rt.press_edge_lock(*source).await;
            }
            assert_eq!(shown(&rt).await, locked, "{reports:?}");
        }
    }

    #[tokio::test]
    async fn a_press_long_after_an_unmatched_one_is_a_new_press() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        rt.press_edge_lock(HotkeySource::System).await;
        for (_, at) in rt.edge_lock.presses.lock().unwrap().iter_mut() {
            *at -= SAME_PRESS_WINDOW;
        }
        rt.press_edge_lock(HotkeySource::Engine).await;
        assert!(!shown(&rt).await);
        // A receiver has no lock of its own to change.
        rt.inner.lock().await.state.config.role = "client".into();
        rt.press_edge_lock(HotkeySource::System).await;
        assert!(!rt.snapshot().await.edge_locked);
    }

    #[tokio::test]
    async fn the_application_edge_detection_does_not_switch_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let (_remote, mut requests) = attach_with_requests(&rt).await;
        // This fixture has no peer, so an accepted crossing must fail.
        assert!(rt.poll_effect(Some(0.5)).await.is_err());
        rt.inner.lock().await.state.edge_locked = true;
        rt.poll_effect(Some(0.5)).await.unwrap();
        assert_eq!(rt.keyboard_pending.load(Ordering::Acquire), 0);
        assert!(requests.try_recv().is_err());
        // The provider's choice has no effect on a receiver's own polling.
        rt.inner.lock().await.state.config.role = "client".into();
        assert!(!rt.snapshot().await.edges_locked());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_input_comes_back_while_the_engine_is_still_locked() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let (_remote, _requests) = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        rt.set_edge_lock(true).await.unwrap();
        rt.edge_lock_for_launch().await;
        let peer = uuid::Uuid::new_v4().to_string();
        let local = {
            let mut i = rt.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "manual".into(),
            });
            i.state.active_device_id = Some(peer.clone());
            i.state.peer = Some(Peer {
                id: peer.clone(),
                name: "Windows".into(),
                platform: "win32".into(),
                fingerprint: "a".repeat(64),
                file_transfer: false,
                lock_control: false,
                input_configured: true,
                retained_display: false,
                modifier_mapping: ModifierMapping::Original,
            });
            i.state.device_id.clone()
        };
        // What the engine logs for switchToScreen while it is locked.
        let line = format!("[t] INFO: switch from \"sb-{peer}\" to \"sb-{local}\" at 10,20");
        rt.observe_edge_lock(&line).await;
        let change = parse_transition(&line).unwrap();
        rt.observe_transition(&link, change).await;
        assert_eq!(rt.snapshot().await.active_device_id, Some(local));
        assert!(shown(&rt).await && chosen(&rt));
        assert_eq!(*rt.edge_lock.engine.borrow(), EngineLock::Known(true));
    }

    #[tokio::test]
    async fn a_crossing_that_waited_while_the_edges_were_locked_does_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let (_remote, _requests) = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        engine_state(&rt, "ready").await;
        rt.inner.lock().await.state.edge_locked = true;
        // This fixture has no peer, so a crossing that starts must fail.
        let cross = |at| rt.keyboard_switch(&link, "receiver".into(), at);
        cross(Some(0.5)).await.unwrap();
        assert!(cross(None).await.is_err(), "a deliberate switch is tried");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_lock_during_a_push_through_an_open_edge_ends_it_without_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let (_remote, _requests) = attach_with_requests(&rt).await;
        let peer = uuid::Uuid::new_v4().to_string();
        {
            let mut i = rt.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "manual".into(),
            });
            i.state.active_device_id = Some(i.state.device_id.clone());
            i.state.peer = Some(Peer {
                id: peer.clone(),
                name: "Windows".into(),
                platform: "win32".into(),
                fingerprint: "a".repeat(64),
                file_transfer: false,
                lock_control: false,
                input_configured: true,
                retained_display: true,
                modifier_mapping: ModifierMapping::Original,
            });
        }
        let helper = rt.platform.resources.join("native/bin/mac-hotkey");
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(&helper, "#!/bin/sh\necho pushed >> \"$0.calls\"\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = rt.link.lock().await.clone().unwrap();
        let crossing = {
            let (rt, link) = (rt.clone(), link.clone());
            tokio::spawn(async move { rt.keyboard_switch(&link, peer, Some(0.5)).await })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !helper.with_extension("calls").exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            rt.observe_edge_lock(LOCKED).await;
            crossing.await.unwrap().unwrap();
        })
        .await
        .unwrap();
        assert!(!link.session.closed.is_cancelled());
        assert_eq!(rt.keyboard_pending.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn a_receivers_edge_request_is_ignored_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let (_remote, mut requests) = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        let peer = uuid::Uuid::new_v4();
        link.peer.send_replace(Some(
            serde_json::from_value(json!({
                "id": peer, "name": "Receiver", "platform": "win32",
                "fingerprint": "a".repeat(64), "role": "client",
                "localInput": 1, "peerInput": 17,
                "shortcut": "control+alt+F10", "clipboard": true,
                "clipboardMegabytes": 4, "deskflowPort": 24801, "layoutVersion": 1,
                "layoutSide": "left", "crossScreenVideo": "manual", "retainedDisplay": true,
            }))
            .unwrap(),
        ));
        {
            let mut i = rt.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "manual".into(),
            });
            i.state.active_device_id = Some(peer.to_string());
            i.state.edge_locked = true;
        }
        let reply = rt.request(&link, "cross-screen", json!(0.5)).await;
        assert_eq!(reply.unwrap(), json!(true));
        assert_eq!(
            rt.snapshot().await.active_device_id,
            Some(peer.to_string()),
            "input stays on the receiver"
        );
        assert_eq!(rt.keyboard_pending.load(Ordering::Acquire), 0);
        assert!(requests.try_recv().is_err());
    }

    #[cfg(target_os = "macos")]
    mod injected {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn write_helper(rt: &Runtime, script: &str) -> PathBuf {
            let helper = rt.platform.resources.join("native/bin/mac-hotkey");
            std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
            std::fs::write(&helper, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            helper.with_extension("calls")
        }

        /// The states that the generated configuration sets for a command.
        fn states_set_by(command: &str) -> Vec<bool> {
            let key = match command {
                "lock-on" => "control+super+shift+F20",
                "lock-off" => "control+super+F20",
                _ => return Vec::new(),
            };
            let id = || uuid::Uuid::new_v4().to_string();
            let c = Config {
                role: "host".into(),
                ..Config::default()
            };
            let config = engine::server_config(&c, &id(), &id(), false).unwrap();
            let rule = format!("\tkeystroke({key}) = ");
            let actions = config.lines().find_map(|l| l.strip_prefix(&rule)).unwrap();
            actions
                .split(',')
                .map(|action| match action {
                    "lockCursorToScreen(on)" => true,
                    "lockCursorToScreen(off)" => false,
                    other => panic!("{other}"),
                })
                .collect()
        }

        /// Applies recorded commands like the engine: a line only for a real change.
        struct FakeEngine {
            calls: PathBuf,
            locked: AtomicBool,
            /// How many of the next log lines never reach the application.
            lost: AtomicU64,
        }
        impl FakeEngine {
            fn start(rt: &Arc<Runtime>, locked: bool, lost: u64) -> Arc<Self> {
                let fake = Arc::new(Self {
                    calls: write_helper(rt, "echo \"$*\" >> \"$0.calls\"\necho sent"),
                    locked: AtomicBool::new(locked),
                    lost: AtomicU64::new(lost),
                });
                let (rt, engine) = (Arc::downgrade(rt), fake.clone());
                tokio::spawn(async move {
                    let mut seen = 0;
                    while let Some(rt) = rt.upgrade() {
                        for command in engine.calls().lines().skip(seen) {
                            seen += 1;
                            engine.apply(&rt, command).await;
                        }
                        drop(rt);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                });
                fake
            }
            async fn apply(&self, rt: &Runtime, command: &str) {
                for state in states_set_by(command) {
                    if self.locked.swap(state, Ordering::AcqRel) == state {
                        continue;
                    }
                    let lost = self
                        .lost
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
                    if lost.is_err() {
                        rt.observe_edge_lock(if state { LOCKED } else { UNLOCKED })
                            .await;
                    }
                }
            }
            fn calls(&self) -> String {
                std::fs::read_to_string(&self.calls).unwrap_or_default()
            }
            fn locked(&self) -> bool {
                self.locked.load(Ordering::Acquire)
            }
        }

        /// An engine that starts unlocked; without `answers` its log is lost.
        fn helper(rt: &Arc<Runtime>, answers: bool) -> PathBuf {
            let lost = if answers { 0 } else { u64::MAX };
            FakeEngine::start(rt, false, lost).calls.clone()
        }

        #[tokio::test]
        async fn a_lost_confirmation_is_recovered_by_repeating_the_command() {
            for locked in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.set_edge_lock(!locked).await.unwrap();
                rt.edge_lock_for_launch().await;
                engine_state(&rt, "ready").await;
                let fake = FakeEngine::start(&rt, !locked, 1);
                let first = rt.edge_lock_notices().borrow().sequence;
                rt.set_edge_lock(locked).await.unwrap();
                assert_eq!(fake.calls().lines().count(), 2);
                assert_eq!(fake.locked(), locked);
                assert_eq!(shown(&rt).await, locked);
                assert_eq!(chosen(&rt), locked);
                // Forcing the engine to report must not look like more changes.
                assert_eq!(rt.edge_lock_notices().borrow().sequence, first + 1);
            }
        }

        #[tokio::test]
        async fn a_lock_that_was_never_confirmed_is_shown_and_can_be_unlocked() {
            for toggle in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                engine_state(&rt, "ready").await;
                let fake = FakeEngine::start(&rt, false, u64::MAX);
                assert!(rt.set_edge_lock(true).await.is_err());
                assert!(fake.locked(), "only the confirmation is lost");
                assert!(shown(&rt).await);
                // Neither a retry nor a second error without a new choice.
                let sent = fake.calls();
                rt.reconcile_edge_lock().await;
                assert_eq!(fake.calls(), sent);
                fake.lost.store(0, Ordering::Release);
                if toggle {
                    rt.toggle_edge_lock().await.unwrap();
                } else {
                    rt.set_edge_lock(false).await.unwrap();
                }
                assert!(!fake.locked() && !shown(&rt).await && !chosen(&rt));
            }
        }

        #[tokio::test]
        async fn an_unlock_that_was_never_confirmed_stays_shown_as_locked() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            rt.set_edge_lock(true).await.unwrap();
            rt.edge_lock_for_launch().await;
            engine_state(&rt, "ready").await;
            let fake = FakeEngine::start(&rt, true, u64::MAX);
            assert!(rt.set_edge_lock(false).await.is_err());
            assert!(shown(&rt).await && chosen(&rt));
            fake.lost.store(0, Ordering::Release);
            // The user can still ask for either state.
            rt.set_edge_lock(true).await.unwrap();
            assert!(fake.locked() && shown(&rt).await);
        }

        #[tokio::test]
        async fn a_command_that_was_never_sent_keeps_the_known_state() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            write_helper(&rt, "echo 需要辅助功能权限才能发送切换快捷键 >&2; exit 3");
            let error = rt.set_edge_lock(true).await.unwrap_err();
            assert!(error.to_string().contains("需要辅助功能权限"), "{error:#}");
            assert!(rt.snapshot().await.last_error.is_none());
            assert!(!rt.toggle_edge_lock_from_tray().await);
            let error = rt.snapshot().await.last_error.unwrap();
            assert!(error.starts_with("托盘操作失败："), "{error}");
            assert!(!shown(&rt).await);
            assert!(!chosen(&rt));
        }

        #[tokio::test]
        async fn a_choice_made_while_reconnecting_settles_an_unconfirmed_state() {
            for locked in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                engine_state(&rt, "ready").await;
                let fake = FakeEngine::start(&rt, false, u64::MAX);
                assert!(rt.set_edge_lock(true).await.is_err());
                engine_state(&rt, "starting").await;
                rt.set_edge_lock(locked).await.unwrap();
                fake.lost.store(0, Ordering::Release);
                engine_state(&rt, "ready").await;
                rt.reconcile_edge_lock().await;
                assert_eq!((fake.locked(), shown(&rt).await), (locked, locked));
            }
        }

        #[tokio::test]
        async fn a_running_engine_is_changed_by_an_explicit_command_with_one_notice() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            let calls = helper(&rt, true);
            let first = rt.edge_lock_notices().borrow().sequence;
            rt.set_edge_lock(true).await.unwrap();
            assert!(shown(&rt).await && chosen(&rt));
            rt.set_edge_lock(true).await.unwrap();
            rt.toggle_edge_lock().await.unwrap();
            assert!(!shown(&rt).await && !chosen(&rt));
            assert_eq!(
                std::fs::read_to_string(calls).unwrap(),
                "lock-on\nlock-off\n"
            );
            assert_eq!(rt.edge_lock_notices().borrow().sequence, first + 2);
        }

        async fn commands(calls: &std::path::Path, count: usize) -> String {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let text = std::fs::read_to_string(calls).unwrap_or_default();
                    if text.lines().count() >= count {
                        return text;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn each_hotkey_press_sends_one_explicit_command_and_a_release_sends_none() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            let calls = helper(&rt, true);
            let (_remote, events) = engine_events(&rt).await;
            let local = rt.snapshot().await.device_id;
            let press = || events.send(engine::Event::EdgeLockPressed(local.clone()));
            let release = || events.send(engine::Event::EdgeLockPressed("peer".into()));
            release().await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(commands(&calls, 0).await, "");
            // The second press arrives while the first is still being applied.
            press().await.unwrap();
            press().await.unwrap();
            assert_eq!(commands(&calls, 2).await, "lock-on\nlock-off\n");
            press().await.unwrap();
            assert_eq!(commands(&calls, 3).await, "lock-on\nlock-off\nlock-on\n");
            tokio::time::timeout(Duration::from_secs(2), async {
                while !shown(&rt).await {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn a_server_that_starts_locked_gets_the_last_choice_back() {
            for unlocked_meanwhile in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.set_edge_lock(true).await.unwrap();
                rt.edge_lock_for_launch().await;
                engine_state(&rt, "starting").await;
                if unlocked_meanwhile {
                    rt.set_edge_lock(false).await.unwrap();
                }
                engine_state(&rt, "ready").await;
                let fake = FakeEngine::start(&rt, true, 0);
                rt.observe_edge_lock(DEFAULT_LOCK).await;
                rt.reconcile_edge_lock().await;
                let command = if unlocked_meanwhile { "lock-off\n" } else { "" };
                assert_eq!(fake.calls(), command);
                assert_eq!(shown(&rt).await, !unlocked_meanwhile);
                assert_eq!(fake.locked(), !unlocked_meanwhile);
            }
        }

        #[tokio::test]
        async fn a_server_created_again_after_a_sleep_ends_the_lock() {
            for launched_locked in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.set_edge_lock(true).await.unwrap();
                rt.edge_lock_for_launch().await;
                engine_state(&rt, "ready").await;
                rt.reconcile_edge_lock().await;
                let first = rt.edge_lock_notices().borrow().sequence;
                let fake = FakeEngine::start(&rt, launched_locked, 0);
                rt.observe_edge_lock(RESUME).await;
                if launched_locked {
                    rt.observe_edge_lock(DEFAULT_LOCK).await;
                }
                rt.reconcile_edge_lock().await;
                let command = if launched_locked { "lock-off\n" } else { "" };
                assert_eq!(fake.calls(), command);
                assert!(!shown(&rt).await && !chosen(&rt) && !fake.locked());
                assert_eq!(rt.edge_lock_notices().borrow().sequence, first + 1);
            }
        }

        #[tokio::test]
        async fn a_server_that_starts_locked_stays_shown_as_locked_if_it_cannot_be_unlocked() {
            for sent in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.edge_lock_for_launch().await;
                engine_state(&rt, "ready").await;
                if sent {
                    FakeEngine::start(&rt, true, u64::MAX);
                } else {
                    write_helper(&rt, "exit 3");
                }
                rt.observe_edge_lock(DEFAULT_LOCK).await;
                rt.reconcile_edge_lock().await;
                assert!(shown(&rt).await);
                assert!(!chosen(&rt));
            }
        }

        #[tokio::test]
        async fn a_deliberate_switch_still_reaches_the_engine_and_keeps_the_lock() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            let (_remote, _requests) = attach_with_requests(&rt).await;
            {
                let mut i = rt.inner.lock().await;
                i.state.engine = "ready".into();
                i.state.edge_locked = true;
                i.state.active_device_id = Some(i.state.device_id.clone());
                i.state.peer = Some(Peer {
                    id: "receiver".into(),
                    name: "Windows".into(),
                    platform: "win32".into(),
                    fingerprint: "a".repeat(64),
                    file_transfer: false,
                    lock_control: false,
                    input_configured: true,
                    retained_display: false,
                    modifier_mapping: ModifierMapping::Original,
                });
            }
            let calls = helper(&rt, false);
            let link = rt.link.lock().await.clone().unwrap();
            let switching = {
                let rt = rt.clone();
                tokio::spawn(
                    async move { rt.keyboard_switch(&link, "receiver".into(), None).await },
                )
            };
            // A busy Mac can take seconds to start a newly written script.
            tokio::time::timeout(Duration::from_secs(10), async {
                while !std::fs::read_to_string(&calls).is_ok_and(|s| s == "peer\n") {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
            assert!(shown(&rt).await);
            switching.abort();
        }

        #[tokio::test]
        async fn the_user_can_unlock_an_engine_that_scroll_lock_locked() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            let fake = FakeEngine::start(&rt, true, 0);
            rt.observe_edge_lock(SCROLL_LOCK).await;
            rt.set_edge_lock(false).await.unwrap();
            assert!(!shown(&rt).await);
            assert_eq!(fake.calls(), "lock-off\n");
        }

        #[tokio::test]
        async fn an_unconfirmed_change_is_an_error_that_does_not_blame_the_permission() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            helper(&rt, false);
            let error = rt.set_edge_lock(true).await.unwrap_err();
            assert!(error.to_string().contains("没有确认边界锁定"), "{error:#}");
            assert!(!error.to_string().contains("权限"), "{error:#}");
            assert!(!chosen(&rt));
        }

        #[tokio::test]
        async fn a_choice_made_while_starting_reaches_the_engine_when_it_connects() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            rt.edge_lock_for_launch().await;
            engine_state(&rt, "starting").await;
            rt.set_edge_lock(true).await.unwrap();
            assert!(shown(&rt).await && chosen(&rt));
            let calls = helper(&rt, true);
            engine_state(&rt, "ready").await;
            rt.reconcile_edge_lock().await;
            assert!(shown(&rt).await);
            assert_eq!(std::fs::read_to_string(calls).unwrap(), "lock-on\n");
        }
    }
}
