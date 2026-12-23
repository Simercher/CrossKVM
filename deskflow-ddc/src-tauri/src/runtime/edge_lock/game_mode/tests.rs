//! Game Mode against an engine that behaves like the patched one: its lines go
//! through the real event loop, and only they confirm anything.
use super::super::super::pointer_bridge::tests::fixture;
use super::super::tests::engine_events;
use super::*;
use std::os::unix::fs::PermissionsExt;

const PRESS: &str = "ddc game mode hotkey pressed";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Lock {
    locked: bool,
    game: bool,
}

struct Fake {
    rt: Arc<Runtime>,
    directory: tempfile::TempDir,
    calls: PathBuf,
    events: mpsc::Sender<engine::Event>,
    state: Arc<std::sync::Mutex<Lock>>,
    /// The engine acts but its lines never arrive.
    silent: Arc<AtomicBool>,
    _remote: Session,
}

/// What the patched engine does for one injected chord (see engine.rs and
/// scripts/patch-engine.mjs), with the lines it logs.
fn apply(state: &mut Lock, command: &str) -> Vec<&'static str> {
    let mut lines = vec![];
    let mut set = |state: &mut Lock, locked: bool| {
        if !locked && std::mem::take(&mut state.game) {
            lines.push("ddc game mode off");
        }
        if std::mem::replace(&mut state.locked, locked) != locked {
            lines.push(if locked {
                "cursor locked to current computer"
            } else {
                "cursor unlocked from current computer"
            });
        }
    };
    match command {
        "lock-on" => {
            set(state, false);
            set(state, true);
        }
        "lock-off" => {
            set(state, true);
            set(state, false);
        }
        "game-on" => {
            set(state, true);
            state.game = true;
            lines.insert(0, "ddc game mode on");
        }
        other => panic!("{other}"),
    }
    lines
}

impl Fake {
    /// A connected provider whose engine started with the saved lock.
    async fn new(saved: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let rt = fixture(directory.path(), "host");
        rt.set_edge_lock(saved).await.unwrap();
        assert_eq!(rt.edge_lock_for_launch().await, saved);
        rt.inner.lock().await.state.engine = "ready".into();
        let helper = rt.platform.resources.join("native/bin/mac-hotkey");
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(&helper, "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (remote, events) = engine_events(&rt).await;
        let fake = Self {
            rt,
            calls: helper.with_extension("calls"),
            directory,
            events,
            state: Arc::new(std::sync::Mutex::new(Lock {
                locked: saved,
                game: false,
            })),
            silent: Arc::default(),
            _remote: remote,
        };
        fake.run();
        fake
    }

    fn run(&self) {
        let (calls, events) = (self.calls.clone(), self.events.clone());
        let (state, silent) = (self.state.clone(), self.silent.clone());
        let stopped = self.rt.shutdown.clone();
        tokio::spawn(async move {
            let mut seen = 0;
            while !stopped.is_cancelled() {
                let text = std::fs::read_to_string(&calls).unwrap_or_default();
                for command in text.lines().skip(seen) {
                    seen += 1;
                    let lines = apply(&mut state.lock().unwrap(), command);
                    if silent.load(Ordering::Acquire) {
                        continue;
                    }
                    for line in lines {
                        let line = format!("[t] INFO: {line}");
                        let _ = events.send(engine::Event::Output(line)).await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
    }

    async fn line(&self, line: &str) {
        let line = format!("[t] INFO: {line}");
        self.events.send(engine::Event::Output(line)).await.unwrap();
    }

    async fn moved(&self, kind: &str, to_peer: bool) {
        let (local, peer) = (self.rt.snapshot().await.device_id, uuid::Uuid::nil());
        let (from, to) = if to_peer {
            (local, peer.to_string())
        } else {
            (peer.to_string(), local)
        };
        self.line(&format!("{kind} from \"sb-{from}\" to \"sb-{to}\" at 1,2"))
            .await;
    }

    async fn until(&self, what: &str, locked: bool, game: bool) {
        let wanted = Lock { locked, game };
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            while self.shown().await != wanted || *self.state.lock().unwrap() != wanted {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        if result.await.is_err() {
            let engine = *self.state.lock().unwrap();
            panic!("{what}: shown {:?}, engine {engine:?}", self.shown().await);
        }
    }

    async fn shown(&self) -> Lock {
        let s = self.rt.snapshot().await;
        Lock {
            locked: s.edge_locked,
            game: s.game_mode,
        }
    }

    /// The edge lock in the settings file, which knows nothing of Game Mode.
    fn saved(&self) -> bool {
        let file = self.directory.path().join("settings.json");
        let Ok(text) = std::fs::read_to_string(file) else {
            return false;
        };
        assert!(!text.contains("gameMode"));
        serde_json::from_str::<Value>(&text).unwrap()["edgeLocked"] == true
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(&self.calls).unwrap_or_default()
    }

    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.rt.shutdown.cancel();
    }
}

#[tokio::test]
async fn turning_it_off_restores_the_lock_from_before_with_one_notice_each_way() {
    for before in [false, true] {
        let f = Fake::new(before).await;
        let notices = f.rt.edge_lock_notices();
        let first = notices.borrow().sequence;
        f.rt.set_game_mode(true).await.unwrap();
        f.until("on", true, true).await;
        f.settle().await;
        assert_eq!(f.saved(), before, "a crash now must not leave a lock");
        assert_eq!(notices.borrow().game_mode, Some(true));
        assert_eq!(notices.borrow().sequence, first + 1);
        // Repeating the same choice sends nothing.
        f.rt.set_game_mode(true).await.unwrap();
        assert_eq!(f.calls(), "game-on\n");

        assert!(f.rt.toggle_game_mode_from_tray().await);
        f.until("off", before, false).await;
        f.settle().await;
        assert_eq!(f.saved(), before);
        assert_eq!(notices.borrow().game_mode, Some(false));
        assert_eq!(notices.borrow().sequence, first + 2);
        f.rt.reconcile_edge_lock().await;
        assert_eq!(f.calls().lines().count(), 2, "{}", f.calls());
    }
}

#[tokio::test]
async fn unlocking_the_edges_in_any_way_ends_it_and_leaves_them_unlocked() {
    for way in ["window", "tray", "hotkey"] {
        for before in [false, true] {
            let f = Fake::new(before).await;
            f.rt.set_game_mode(true).await.unwrap();
            // Asking for the lock it already includes changes nothing.
            f.rt.set_edge_lock(true).await.unwrap();
            f.until("still on", true, true).await;
            match way {
                "window" => f.rt.set_edge_lock(false).await.unwrap(),
                "tray" => assert!(f.rt.toggle_edge_lock_from_tray().await),
                _ => {
                    let id = f.rt.snapshot().await.device_id;
                    let press = engine::Event::EdgeLockPressed(id);
                    f.events.send(press).await.unwrap();
                }
            }
            f.until(way, false, false).await;
            f.settle().await;
            f.rt.reconcile_edge_lock().await;
            f.until(way, false, false).await;
            assert!(!f.saved(), "{way} {before}");
            assert_eq!(f.rt.edge_lock_notices().borrow().game_mode, Some(false));
        }
    }
}

#[tokio::test]
async fn it_survives_the_way_to_the_other_computer_and_ends_on_the_way_back() {
    for before in [false, true] {
        for kind in ["switch", "jump"] {
            let f = Fake::new(before).await;
            f.rt.set_game_mode(true).await.unwrap();
            f.moved("switch", true).await;
            f.settle().await;
            f.until("on the other computer", true, true).await;
            f.moved(kind, false).await;
            f.until(kind, before, false).await;
            assert_eq!(f.saved(), before);
            // A return without Game Mode sends nothing.
            let sent = f.calls();
            f.moved(kind, false).await;
            f.settle().await;
            assert_eq!(f.calls(), sent);
        }
    }
}

#[tokio::test]
async fn a_return_does_not_end_a_game_mode_that_was_turned_on_after_it() {
    let f = Fake::new(false).await;
    f.rt.set_game_mode(true).await.unwrap();
    let held = f.rt.edge_lock.changes.lock().await;
    f.rt.input_returned();
    f.settle().await;
    f.rt.leave_game_mode().await.unwrap();
    f.rt.change_game_mode(true).await.unwrap();
    drop(held);
    f.settle().await;
    f.until("new request", true, true).await;
}

#[tokio::test]
async fn each_press_of_the_hotkey_toggles_it() {
    let f = Fake::new(false).await;
    f.line(PRESS).await;
    f.until("first press", true, true).await;
    f.line(PRESS).await;
    f.until("second press", false, false).await;
    f.line(PRESS).await;
    f.line(PRESS).await;
    f.settle().await;
    f.until("two quick presses", false, false).await;
    assert_eq!(f.calls().lines().count(), 4);
}

#[tokio::test]
async fn it_is_off_and_the_saved_lock_shown_once_its_engine_is_gone() {
    for before in [false, true] {
        for end in ["stopped", "error", "new session", "resume"] {
            let f = Fake::new(before).await;
            f.rt.set_game_mode(true).await.unwrap();
            match end {
                "new session" => f.rt.reset_game_mode().await,
                "resume" => {
                    // The engine creates its server again, locked as launched.
                    *f.state.lock().unwrap() = Lock {
                        locked: before,
                        game: false,
                    };
                    f.line("resume").await;
                    if before {
                        f.line("default computer lock is on, locking cursor to computer")
                            .await;
                    }
                    f.settle().await;
                }
                state => {
                    f.rt.inner.lock().await.state.engine = state.into();
                    f.rt.reconcile_edge_lock().await;
                }
            }
            let expected = Lock {
                locked: before,
                game: false,
            };
            assert_eq!(f.shown().await, expected, "{end}");
            assert_eq!(f.saved(), before, "{end}");
            assert_eq!(f.rt.edge_lock_for_launch().await, before, "{end}");
            assert_eq!(f.rt.edge_lock_notices().borrow().game_mode, Some(false));
        }
    }
}

#[tokio::test]
async fn an_engine_restarted_on_purpose_starts_locked_and_gets_it_back() {
    let f = Fake::new(false).await;
    f.rt.set_game_mode(true).await.unwrap();
    // The old engine was "ready" until this moment.
    assert!(f.rt.edge_lock_for_launch().await);
    *f.state.lock().unwrap() = Lock {
        locked: true,
        game: false,
    };
    f.line("default computer lock is on, locking cursor to computer")
        .await;
    f.settle().await;
    f.rt.reconcile_edge_lock().await;
    assert_eq!(f.calls(), "game-on\n", "not before it is connected");
    f.rt.inner.lock().await.state.engine = "ready".into();
    f.rt.reconcile_edge_lock().await;
    f.until("restarted", true, true).await;
    assert!(!f.saved());
    f.rt.set_game_mode(false).await.unwrap();
    f.until("off", false, false).await;
}

#[tokio::test]
async fn turning_it_off_while_the_engine_reconnects_reaches_the_engine() {
    for before in [false, true] {
        let f = Fake::new(before).await;
        f.rt.set_game_mode(true).await.unwrap();
        f.rt.inner.lock().await.state.engine = "starting".into();
        f.rt.set_game_mode(false).await.unwrap();
        assert_eq!(f.shown().await.locked, before);
        f.rt.inner.lock().await.state.engine = "ready".into();
        f.rt.reconcile_edge_lock().await;
        f.until("reconnected", before, false).await;
        assert_eq!(f.saved(), before);
    }
}

#[tokio::test]
async fn it_is_refused_with_a_reason_where_it_cannot_work() {
    for (case, reason) in [
        ("stopped", "请先开始共享"),
        ("client", "只有作为键鼠提供端的 Mac"),
        ("external", "外部引擎不支持"),
    ] {
        let f = Fake::new(false).await;
        {
            let state = &mut f.rt.inner.lock().await.state;
            match case {
                "client" => state.config.role = "client".into(),
                "external" => state.config.deskflow_path = "/opt/deskflow-core".into(),
                engine => state.engine = engine.into(),
            }
        }
        assert!(!f.rt.snapshot().await.can_change_game_mode(), "{case}");
        let error = f.rt.set_game_mode(true).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{case}: {error}");
        f.rt.press_game_mode().await;
        assert_eq!(f.shown().await, Lock::default(), "{case}");
        assert_eq!(f.calls(), "", "{case}");
    }
}

#[tokio::test]
async fn it_is_never_shown_as_on_or_off_without_the_engines_word() {
    let f = Fake::new(false).await;
    f.silent.store(true, Ordering::Release);
    let error = f.rt.set_game_mode(true).await.unwrap_err().to_string();
    assert!(error.contains("没有确认游戏模式"), "{error}");
    // The edges may be locked, so the user can always ask for an unlock.
    let unknown = Lock {
        locked: true,
        game: false,
    };
    assert_eq!(f.shown().await, unknown);
    f.silent.store(false, Ordering::Release);
    f.rt.set_edge_lock(false).await.unwrap();
    f.until("unlocked", false, false).await;

    f.rt.set_game_mode(true).await.unwrap();
    f.silent.store(true, Ordering::Release);
    assert!(f.rt.set_game_mode(false).await.is_err());
    assert!(f.shown().await.game, "not confirmed as off");
    f.silent.store(false, Ordering::Release);
    f.rt.set_game_mode(false).await.unwrap();
    f.until("off after a retry", false, false).await;
    assert!(!f.saved());
}

#[tokio::test]
async fn a_command_that_cannot_be_sent_changes_nothing() {
    for before in [false, true] {
        let f = Fake::new(before).await;
        let helper = f.rt.platform.resources.join("native/bin/mac-hotkey");
        std::fs::write(&helper, "#!/bin/sh\necho 需要辅助功能权限 >&2; exit 3\n").unwrap();
        let error = f.rt.set_game_mode(true).await.unwrap_err().to_string();
        assert!(error.contains("需要辅助功能权限"), "{error}");
        f.rt.reconcile_edge_lock().await;
        f.until("unchanged", before, false).await;
        assert_eq!(f.saved(), before);
    }
}
