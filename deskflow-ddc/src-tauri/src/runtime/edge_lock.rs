//! Edge lock: one state shared by the hotkey, the main window and the tray.
//! While an engine runs it owns the state and its log is the only confirmation.

use super::*;

const CONFIRM_TIMEOUT: Duration = Duration::from_millis(700);
const COMMAND_ATTEMPTS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineEvent {
    /// The lock changed while running, by the hotkey or by an injected command.
    Changed(bool),
    /// The engine locked itself at startup because Scroll Lock is on.
    ScrollLock,
    /// The engine's server began with this state from its launch settings, at
    /// launch or when it is created again in the same process after a sleep.
    Started(bool),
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
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeLockNotice {
    sequence: u64,
    pub locked: bool,
}

pub(crate) struct EdgeLock {
    /// Serializes requested changes; never held while an engine line is applied.
    changes: Mutex<()>,
    /// The state of the current engine. Written only while `inner` is locked.
    engine: watch::Sender<bool>,
    notices: watch::Sender<EdgeLockNotice>,
    announced_session: AtomicU64,
}
impl Default for EdgeLock {
    fn default() -> Self {
        Self {
            changes: Mutex::new(()),
            engine: watch::channel(false).0,
            notices: watch::channel(EdgeLockNotice::default()).0,
            announced_session: AtomicU64::new(0),
        }
    }
}
impl EdgeLock {
    fn notify(&self, locked: bool) {
        self.notices.send_modify(|notice| {
            notice.sequence += 1;
            notice.locked = locked;
        });
    }
}

impl Snapshot {
    /// The lock belongs to the provider; a saved choice is inert elsewhere.
    pub(crate) fn edges_locked(&self) -> bool {
        self.edge_locked && self.controls_edge_lock()
    }
    pub(crate) fn controls_edge_lock(&self) -> bool {
        self.config.role == "host" && self.config.mode == OperationMode::Sharing
    }
}

impl Inner {
    fn remember_edge_lock(&mut self, locked: bool) -> Result<()> {
        if self.store.value.edge_locked == locked {
            return Ok(());
        }
        self.store.value.edge_locked = locked;
        if let Err(error) = self.store.save() {
            self.store.value.edge_locked = !locked;
            return Err(error);
        }
        Ok(())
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

    pub async fn toggle_edge_lock(&self) -> Result<()> {
        let _changing = self.edge_lock.changes.lock().await;
        // Read only once it is this change's turn, or two toggles would agree.
        let locked = self.inner.lock().await.state.edge_locked;
        self.change_edge_lock(!locked).await
    }

    pub async fn set_edge_lock(&self, locked: bool) -> Result<()> {
        let _changing = self.edge_lock.changes.lock().await;
        self.change_edge_lock(locked).await
    }

    /// The caller holds `changes`.
    async fn change_edge_lock(&self, locked: bool) -> Result<()> {
        if self.edge_lock_engine_ready().await {
            if let Err(error) = self.command_edge_lock(locked).await {
                // Without its engine the saved choice applies at the next start.
                if self.edge_lock_engine_ready().await {
                    return Err(error);
                }
            }
        }
        // A starting engine gets the choice from reconcile_edge_lock.
        let mut i = self.inner.lock().await;
        i.remember_edge_lock(locked)?;
        self.show_edge_lock(&mut i.state, locked);
        Ok(())
    }

    async fn edge_lock_engine_ready(&self) -> bool {
        let i = self.inner.lock().await;
        i.state.config.role == "host" && i.state.engine == "ready"
    }

    /// Set an explicit state, so a lost confirmation can safely be retried.
    async fn command_edge_lock(&self, locked: bool) -> Result<()> {
        let mut engine = self.edge_lock.engine.subscribe();
        for _ in 0..COMMAND_ATTEMPTS {
            if *engine.borrow_and_update() == locked {
                return Ok(());
            }
            self.platform.inject_edge_lock(locked).await?;
            let confirmed =
                tokio::time::timeout(CONFIRM_TIMEOUT, engine.wait_for(|state| *state == locked));
            if confirmed.await.is_ok_and(|state| state.is_ok()) {
                return Ok(());
            }
        }
        bail!("键鼠引擎没有确认边界锁定的更改，请检查辅助功能权限后重试")
    }

    /// The state for a new engine, which also becomes the shown state.
    pub(super) async fn edge_lock_for_launch(&self) -> bool {
        let mut i = self.inner.lock().await;
        let locked = i.store.value.edge_locked;
        i.state.edge_locked = locked;
        self.edge_lock.engine.send_replace(locked);
        locked
    }

    pub(super) async fn observe_edge_lock(&self, line: &str) {
        let Some(event) = parse_event(line) else {
            return;
        };
        let locked = match event {
            EngineEvent::Changed(locked) | EngineEvent::Started(locked) => locked,
            EngineEvent::ScrollLock => true,
        };
        let saved = {
            let mut i = self.inner.lock().await;
            self.edge_lock.engine.send_replace(locked);
            match event {
                EngineEvent::Changed(_) => {
                    self.show_edge_lock(&mut i.state, locked);
                    i.remember_edge_lock(locked)
                }
                // Not the user's choice: keep the remembered one, and leave the
                // notice to the connection announcement.
                EngineEvent::ScrollLock => {
                    i.state.edge_locked = true;
                    self.publish();
                    Ok(())
                }
                // The launch settings may be older than the user's last choice.
                // Publishing lets reconcile_edge_lock restore that choice, or
                // show the engine's state if it cannot.
                EngineEvent::Started(_) => {
                    i.state.edge_locked = i.store.value.edge_locked;
                    self.publish();
                    Ok(())
                }
            }
        };
        self.trace(
            "edgeLock.engine",
            json!({"locked":locked,"event":format!("{event:?}")}),
        )
        .await;
        if let Err(error) = saved {
            self.log("error", &format!("保存边界锁定状态失败：{error:#}"))
                .await;
        }
    }

    /// Give the engine a choice made while it was starting, announce a lock that
    /// is still on once per connection, and show the saved choice with no engine.
    pub(super) async fn reconcile_edge_lock(&self) {
        let _changing = self.edge_lock.changes.lock().await;
        let (ready, wanted, actual) = {
            let mut i = self.inner.lock().await;
            let running = matches!(i.state.engine.as_str(), "starting" | "ready");
            if !running || i.state.config.role != "host" {
                if i.state.edge_locked != i.store.value.edge_locked {
                    i.state.edge_locked = i.store.value.edge_locked;
                    self.publish();
                }
                return;
            }
            (
                i.state.engine == "ready",
                i.state.edge_locked,
                *self.edge_lock.engine.borrow(),
            )
        };
        if wanted != actual {
            if let Err(error) = self.command_edge_lock(wanted).await {
                if !ready {
                    return;
                }
                {
                    let mut i = self.inner.lock().await;
                    let actual = *self.edge_lock.engine.borrow();
                    self.show_edge_lock(&mut i.state, actual);
                }
                self.log("error", &format!("{error:#}")).await;
            }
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

    /// The system hotkey, needed only while no engine handles the hotkey itself.
    pub async fn edge_lock_shortcut(&self) -> Option<String> {
        let i = self.inner.lock().await;
        let engine_running = matches!(i.state.engine.as_str(), "starting" | "ready");
        (i.state.controls_edge_lock() && !engine_running)
            .then(|| i.state.config.lock_shortcut.clone())
    }
}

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
    fn saved(directory: &std::path::Path) -> bool {
        let bytes = std::fs::read(directory.join("settings.json")).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["edgeLocked"] == true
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
    async fn a_choice_made_while_stopped_is_saved_shown_and_used_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let mut notices = rt.edge_lock_notices();
        rt.toggle_edge_lock().await.unwrap();
        assert!(shown(&rt).await && saved(dir.path()));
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
        rt.inner.lock().await.state.control_disconnected();
        rt.reconcile_edge_lock().await;
        assert!(shown(&rt).await && saved(dir.path()));
        rt.toggle_edge_lock().await.unwrap();
        assert!(!shown(&rt).await && !saved(dir.path()));
        assert!(!notices.borrow().locked);
    }

    #[tokio::test]
    async fn the_remembered_lock_is_shown_when_the_app_starts() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let mut i = rt.inner.lock().await;
        for locked in [true, false] {
            i.store.value.edge_locked = locked;
            assert_eq!(Snapshot::new(&i.store, &i.diagnostics).edge_locked, locked);
        }
    }

    #[tokio::test]
    async fn the_running_app_reconciles_the_lock_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        rt.start_background();
        tokio::task::yield_now().await;
        // Nothing runs, so a stale engine state must give way to the saved choice.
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
    async fn a_failed_save_keeps_the_previous_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        let notices = rt.edge_lock_notices();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "").unwrap();
        rt.inner.lock().await.store.directory = file;
        assert!(rt.set_edge_lock(true).await.is_err());
        assert!(!rt.inner.lock().await.store.value.edge_locked);
        assert!(!shown(&rt).await);
        assert!(!notices.has_changed().unwrap());
        rt.inner.lock().await.store.directory = dir.path().into();
        rt.set_edge_lock(true).await.unwrap();
        assert!(shown(&rt).await && saved(dir.path()));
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
        assert!(!shown(&rt).await && !saved(dir.path()));
        assert_eq!(rt.edge_lock_notices().borrow().sequence, first + 2);
    }

    #[tokio::test]
    async fn an_engine_starts_with_the_saved_lock_which_replaces_the_shown_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine::identity(dir.path()).unwrap();
        let _remote = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        for locked in [true, false] {
            {
                let mut i = rt.inner.lock().await;
                i.state.config.display_id = "1".into();
                i.state.config.local_input = Some(17);
                i.state.config.peer_input = Some(1);
                // The settings are written before this path is rejected.
                i.state.config.deskflow_path = "/definitely/missing/deskflow-core".into();
                i.store.value.edge_locked = locked;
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
    async fn engine_events(rt: &Arc<Runtime>) -> (Session, mpsc::Sender<engine::Event>) {
        let (remote, _) = attach_with_requests(rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        let (events, received) = mpsc::channel(8);
        rt.spawn_engine_events(
            &link,
            received,
            mpsc::channel(8).0,
            String::new(),
            (true, rt.snapshot().await.device_id),
            CancellationToken::new(),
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
                video: "keep".into(),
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
    async fn the_engine_hotkey_updates_the_shown_and_saved_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        engine_state(&rt, "ready").await;
        let mut notices = rt.edge_lock_notices();
        for (line, locked) in [(LOCKED, true), (UNLOCKED, false)] {
            rt.observe_edge_lock(line).await;
            assert_eq!(shown(&rt).await, locked);
            assert_eq!(saved(dir.path()), locked);
            assert!(notices.has_changed().unwrap());
            assert_eq!(notices.borrow_and_update().locked, locked);
        }
    }

    #[tokio::test]
    async fn scroll_lock_is_shown_without_replacing_the_remembered_choice() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        assert!(!rt.edge_lock_for_launch().await);
        engine_state(&rt, "starting").await;
        let notices = rt.edge_lock_notices();
        rt.observe_edge_lock(SCROLL_LOCK).await;
        rt.reconcile_edge_lock().await;
        assert!(shown(&rt).await);
        assert!(!rt.inner.lock().await.store.value.edge_locked);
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
    async fn the_system_hotkey_is_used_only_by_a_provider_without_a_running_engine() {
        let dir = tempfile::tempdir().unwrap();
        let rt = fixture(dir.path(), "host");
        for (engine, expected) in [
            ("stopped", Some("control+alt+L")),
            ("error", Some("control+alt+L")),
            ("starting", None),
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
                "layoutSide": "left", "crossScreenVideo": "keep", "retainedDisplay": true,
            }))
            .unwrap(),
        ));
        {
            let mut i = rt.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "keep".into(),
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

        /// Records each command; `answers` stands in for the engine's log.
        fn helper(rt: &Arc<Runtime>, answers: bool) -> PathBuf {
            let helper = rt.platform.resources.join("native/bin/mac-hotkey");
            std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
            std::fs::write(
                &helper,
                "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\necho sent\n",
            )
            .unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            let calls = helper.with_extension("calls");
            if answers {
                let (rt, calls) = (Arc::downgrade(rt), calls.clone());
                tokio::spawn(async move {
                    let mut seen = 0;
                    while let Some(rt) = rt.upgrade() {
                        let text = std::fs::read_to_string(&calls).unwrap_or_default();
                        for line in text.lines().skip(seen) {
                            seen += 1;
                            let locked = line == "lock-on";
                            rt.observe_edge_lock(if locked { LOCKED } else { UNLOCKED })
                                .await;
                        }
                        drop(rt);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                });
            }
            calls
        }

        #[tokio::test]
        async fn a_running_engine_is_changed_by_an_explicit_command_with_one_notice() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            let calls = helper(&rt, true);
            let first = rt.edge_lock_notices().borrow().sequence;
            rt.set_edge_lock(true).await.unwrap();
            assert!(shown(&rt).await && saved(dir.path()));
            rt.set_edge_lock(true).await.unwrap();
            rt.toggle_edge_lock().await.unwrap();
            assert!(!shown(&rt).await && !saved(dir.path()));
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
        async fn a_server_created_again_gets_the_last_choice_back() {
            for (line, remembered, command) in [
                (DEFAULT_LOCK, false, "lock-off\n"),
                (RESUME, true, "lock-on\n"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.set_edge_lock(remembered).await.unwrap();
                rt.edge_lock.engine.send_replace(remembered);
                engine_state(&rt, "ready").await;
                let calls = helper(&rt, true);
                rt.observe_edge_lock(line).await;
                rt.reconcile_edge_lock().await;
                assert_eq!(std::fs::read_to_string(calls).unwrap(), command);
                assert_eq!(shown(&rt).await, remembered);
                assert_eq!(*rt.edge_lock.engine.borrow(), remembered);
            }
        }

        #[tokio::test]
        async fn a_server_created_again_shows_its_real_state_if_it_cannot_be_changed() {
            for (line, actual) in [(DEFAULT_LOCK, true), (RESUME, false)] {
                let dir = tempfile::tempdir().unwrap();
                let rt = fixture(dir.path(), "host");
                rt.set_edge_lock(!actual).await.unwrap();
                rt.edge_lock.engine.send_replace(!actual);
                engine_state(&rt, "ready").await;
                helper(&rt, false);
                rt.observe_edge_lock(line).await;
                rt.reconcile_edge_lock().await;
                assert_eq!(shown(&rt).await, actual);
                assert_eq!(rt.inner.lock().await.store.value.edge_locked, !actual);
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
            tokio::time::timeout(Duration::from_secs(2), async {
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
            let calls = helper(&rt, true);
            rt.observe_edge_lock(SCROLL_LOCK).await;
            rt.set_edge_lock(false).await.unwrap();
            assert!(!shown(&rt).await);
            assert_eq!(std::fs::read_to_string(calls).unwrap(), "lock-off\n");
        }

        #[tokio::test]
        async fn an_unconfirmed_change_is_an_error_and_keeps_the_real_state() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            engine_state(&rt, "ready").await;
            helper(&rt, false);
            let error = rt.set_edge_lock(true).await.unwrap_err();
            assert!(error.to_string().contains("没有确认边界锁定"), "{error:#}");
            assert!(!shown(&rt).await);
            assert!(!rt.inner.lock().await.store.value.edge_locked);
        }

        #[tokio::test]
        async fn a_choice_made_while_starting_reaches_the_engine_when_it_connects() {
            let dir = tempfile::tempdir().unwrap();
            let rt = fixture(dir.path(), "host");
            rt.edge_lock_for_launch().await;
            engine_state(&rt, "starting").await;
            rt.set_edge_lock(true).await.unwrap();
            assert!(shown(&rt).await && saved(dir.path()));
            let calls = helper(&rt, true);
            engine_state(&rt, "ready").await;
            rt.reconcile_edge_lock().await;
            assert!(*rt.edge_lock.engine.borrow() && shown(&rt).await);
            assert_eq!(std::fs::read_to_string(calls).unwrap(), "lock-on\n");
        }
    }
}
