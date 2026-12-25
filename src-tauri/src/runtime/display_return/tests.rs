use super::super::switch_protection::{Protection, Timing};
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

pub(in crate::runtime) const PEER: &str = "receiver";
pub(in crate::runtime) const LOCAL_INPUT: &str = "17";
pub(in crate::runtime) const PEER_INPUT: &str = "15";
pub(in crate::runtime) const ATTEMPT: Duration = Duration::from_millis(400);

fn timing() -> Timing {
    Timing {
        minimum: Duration::from_millis(20),
        maximum: Duration::from_millis(800),
        poll: Duration::from_millis(10),
        attempt: ATTEMPT,
        stagger: Duration::from_millis(2),
        peer_write: Duration::from_millis(1500),
        dark_wait: Duration::from_millis(400),
    }
}

/// How the unmodified peer answers a display command.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::runtime) enum PeerDdc {
    Fails,
    /// Refuses commands, but claims that its own picture is on screen.
    Claims,
    Hangs,
    /// The first command reaches the monitor only after this delay.
    LandsLate(Duration),
}

pub(in crate::runtime) struct Fixture {
    _directory: tempfile::TempDir,
    pub(in crate::runtime) runtime: Arc<Runtime>,
    remote: Session,
    pub(in crate::runtime) local: String,
    pub(in crate::runtime) edges: mpsc::UnboundedSender<Transition>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.remote.close();
        self.runtime.shutdown.cancel();
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Fixture {
    pub(in crate::runtime) async fn new(peer: PeerDdc) -> Self {
        Self::with_timing(peer, timing()).await
    }

    async fn with_timing(peer: PeerDdc, timing: Timing) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut runtime = super::super::pointer_bridge::tests::fixture(directory.path(), "host");
        Arc::get_mut(&mut runtime).unwrap().switch_protection = Protection::with_timing(timing);
        let local = runtime.snapshot().await.device_id;
        {
            let mut i = runtime.inner.lock().await;
            i.state.engine = "ready".into();
            i.state.config.display_id = "external".into();
            i.state.config.local_input = Some(17);
            i.state.config.peer_input = Some(15);
            i.state.config.retained_display_id.clear();
            i.state.config.cross_screen_video = "follow".into();
            i.state.config.switch_delay_ms = 0;
            i.state.session_layout = Some(Layout {
                host_side: "left".into(),
                video: "follow".into(),
            });
            i.state.active_device_id = Some(local.clone());
            i.state.display_device_id = Some(local.clone());
            i.state.last_display_device_id = Some(local.clone());
        }
        identify(&runtime).await;
        let native = runtime.platform.resources.join("native/bin");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(native.join("current"), LOCAL_INPUT).unwrap();
        std::fs::write(native.join("writes"), "").unwrap();
        for (file, script) in [
            (
                runtime.platform.mac_ddc_helper(),
                r#"#!/bin/sh
base="$(dirname "$0")"
case "$3" in
set)
  echo set >> "$base/events"
  echo "$5" >> "$base/writes"
  test ! -f "$base/slow" || sleep "$(cat "$base/slow")"
  test ! -f "$base/fail" || exit 1
  test ! -f "$base/stuck" || exit 0
  if test -f "$base/ignore" && test "$(wc -l < "$base/writes")" -le "$(cat "$base/ignore")"; then exit 0; fi
  echo "$5" > "$base/current" ;;
get)
  echo get >> "$base/events"
  test ! -f "$base/slow-read" || sleep "$(cat "$base/slow-read")"
  if test -f "$base/unreadable-once"; then rm "$base/unreadable-once"; exit 1; fi
  test ! -f "$base/unreadable" || exit 1
  cat "$base/current" ;;
*) exit 9 ;;
esac
"#,
            ),
            (
                native.join("mac-hotkey"),
                "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\necho sent\n",
            ),
        ] {
            std::fs::write(&file, script).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
            // macOS checks a new executable once, which can take longer
            // than one shortened attempt.
            std::process::Command::new(&file)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
        }
        let (remote, task) = connect(&runtime, peer).await;
        let (edges, engine) = start_engine_double(&runtime);
        Self {
            _directory: directory,
            runtime,
            remote,
            local,
            edges,
            tasks: vec![task, engine.0, engine.1],
        }
    }

    pub(in crate::runtime) fn file(&self, name: &str) -> PathBuf {
        self.runtime
            .platform
            .resources
            .join("native/bin")
            .join(name)
    }

    pub(in crate::runtime) fn flag(&self, name: &str, value: &str) {
        std::fs::write(self.file(name), value).unwrap();
    }

    pub(in crate::runtime) fn writes(&self) -> Vec<String> {
        std::fs::read_to_string(self.file("writes"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(in crate::runtime) fn picture(&self) -> String {
        std::fs::read_to_string(self.file("current"))
            .unwrap()
            .trim()
            .into()
    }

    pub(in crate::runtime) fn injected(&self, target: &str) -> usize {
        std::fs::read_to_string(self.file("mac-hotkey.calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == target)
            .count()
    }

    pub(in crate::runtime) async fn link(&self) -> Arc<Link> {
        self.runtime.link.lock().await.clone().unwrap()
    }

    /// The user pushes the pointer through the edge and the engine reports it.
    pub(in crate::runtime) async fn push_edge(&self, to: &str) {
        let from = if to == PEER { &self.local } else { PEER };
        self.edges
            .send(Transition {
                from: from.to_owned(),
                to: to.into(),
                position: None,
            })
            .unwrap();
        until("edge handled", || async {
            self.runtime.switch_protection.busy()
                || self.runtime.snapshot().await.active_device_id.as_deref() == Some(to)
        })
        .await;
    }

    pub(in crate::runtime) async fn released(&self) {
        tokio::time::timeout(
            Duration::from_secs(8),
            self.runtime.switch_protection.wait_released(),
        )
        .await
        .unwrap();
    }

    pub(in crate::runtime) async fn wait_writes(&self, count: usize) {
        until("display commands", || async {
            self.writes().len() >= count
        })
        .await;
    }

    /// The order in which this computer commanded and read the display.
    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.file("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(in crate::runtime) async fn disconnect(&self) {
        self.link().await.session.close();
        self.runtime.cleanup_session(1, 1).await;
    }

    pub(in crate::runtime) async fn input_connection(&self, connected: bool) {
        let state = if connected { "Connected" } else { "Listening" };
        self.runtime
            .engine_connection_changed(&self.link().await, &format!("connectionState={state}"))
            .await;
    }

    pub(in crate::runtime) fn notice(&self) -> Option<ReturnNotice> {
        self.runtime.current_return_notice()
    }

    pub(in crate::runtime) async fn active(&self) -> Option<String> {
        self.runtime.snapshot().await.active_device_id
    }

    pub(in crate::runtime) async fn video(&self, video: &str) {
        let mut i = self.runtime.inner.lock().await;
        i.state.config.cross_screen_video = video.into();
        i.state.session_layout.as_mut().unwrap().video = video.into();
    }

    pub(in crate::runtime) async fn on_peer(&self) {
        self.flag("current", PEER_INPUT);
        let mut i = self.runtime.inner.lock().await;
        i.state.active_device_id = Some(PEER.into());
        i.state.display_device_id = Some(PEER.into());
        i.state.last_display_device_id = Some(PEER.into());
    }

    /// Input-only mode with a screen of its own only on this computer, and an
    /// engine whose edge to the peer is open. Restarting that engine always
    /// fails here, because the fixture has none.
    pub(in crate::runtime) async fn open_peer_edge(&self) {
        self.video("manual").await;
        let mut i = self.runtime.inner.lock().await;
        i.state.config.retained_display_id = "internal".into();
        i.state.config.layout_side = "left".into();
        drop(i);
        self.link()
            .await
            .peer
            .send_replace(Some(super::super::tests::peer()));
        *self.runtime.engine.lock().await =
            Some(Engine::test_with_provider_edges(engine::ProviderEdges {
                outgoing: true,
                incoming: false,
            }));
    }

    /// The details of every diagnostic record of this kind.
    pub(in crate::runtime) async fn traced(&self, event: &str) -> Vec<Value> {
        let directory = self
            .runtime
            .inner
            .lock()
            .await
            .diagnostics
            .directory
            .clone();
        std::fs::read_to_string(directory.join("deskflow-ddc.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["event"] == event)
            .map(|record| record["details"].clone())
            .collect()
    }

    /// The engine was told once to close the edge, and its failed restart did
    /// not turn the return into an error or a notice.
    pub(in crate::runtime) async fn assert_peer_edge_closed_quietly(&self) {
        until("edge update", || async {
            self.link().await.session.closed.is_cancelled()
        })
        .await;
        let updates = self.traced("engine.edgeReconfigureStarted").await;
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0]["desired"],
            json!({"outgoing":false,"incoming":false})
        );
        assert_eq!(self.runtime.snapshot().await.last_error, None);
    }

    pub(in crate::runtime) async fn assert_on_controller(&self) {
        let s = self.runtime.snapshot().await;
        assert_eq!(s.display_device_id.as_deref(), Some(self.local.as_str()));
        assert_eq!(s.display_status, "commanded");
        assert_eq!(self.picture(), LOCAL_INPUT);
        assert!(!s.switching && s.switch_progress.is_none());
        assert!(!self.runtime.switch_protection.busy());
    }

    pub(in crate::runtime) async fn log_count(&self, text: &str) -> usize {
        let logs = self.runtime.snapshot().await.logs;
        logs.iter().filter(|log| log.message.contains(text)).count()
    }

    pub(in crate::runtime) async fn has_log(&self, level: &str, text: &str) -> bool {
        self.runtime
            .snapshot()
            .await
            .logs
            .iter()
            .any(|log| log.level == level && log.message.contains(text))
    }
}

pub(in crate::runtime) async fn until<F, T>(what: &str, mut ready: F)
where
    F: FnMut() -> T,
    T: std::future::Future<Output = bool>,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

pub(in crate::runtime) async fn identify(runtime: &Runtime) {
    let mut i = runtime.inner.lock().await;
    let host = i.state.device_id.clone();
    i.state.control_connected(host);
    i.state.engine = "ready".into();
    i.state.session_layout = Some(Layout {
        host_side: "left".into(),
        video: i.state.config.cross_screen_video.clone(),
    });
    i.state.peer = Some(Peer {
        id: PEER.into(),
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

/// Attach an encrypted session whose far end behaves like upstream v0.5.0:
/// display commands run one at a time, in the order they arrive.
pub(in crate::runtime) async fn connect(
    runtime: &Arc<Runtime>,
    ddc: PeerDdc,
) -> (Session, tokio::task::JoinHandle<()>) {
    let (remote, mut requests) =
        super::super::pointer_bridge::tests::attach_with_requests(runtime).await;
    let replying = remote.clone();
    let current = runtime.platform.resources.join("native/bin/current");
    let task = tokio::spawn(async move {
        let (queue, mut commands) = mpsc::unbounded_channel::<(String, Value)>();
        let answering = replying.clone();
        tokio::spawn(async move {
            let mut first = true;
            while let Some((id, target)) = commands.recv().await {
                match ddc {
                    PeerDdc::Hangs => continue,
                    PeerDdc::LandsLate(delay) if std::mem::take(&mut first) => {
                        std::fs::write(current.with_file_name("peer-asked"), "").unwrap();
                        tokio::time::sleep(delay).await;
                        let value = if target == PEER {
                            PEER_INPUT
                        } else {
                            LOCAL_INPUT
                        };
                        std::fs::write(&current, value).unwrap();
                        let _ = answering.reply(id, Ok(json!(true))).await;
                    }
                    _ => {
                        let _ = answering
                            .reply(id, Err(anyhow::anyhow!("SetVCPFeature failed")))
                            .await;
                    }
                }
            }
        });
        while let Some(message) = requests.recv().await {
            let Incoming::Request {
                id,
                method,
                payload,
            } = message
            else {
                continue;
            };
            match method.as_str() {
                "set-input" => queue.send((id, payload)).unwrap(),
                "land-pointer" => {
                    let _ = replying.reply(id, Ok(json!(true))).await;
                }
                "get-input-source" if ddc == PeerDdc::Hangs => {}
                "get-input-source" if ddc == PeerDdc::Claims => {
                    let _ = replying.reply(id, Ok(json!(PEER))).await;
                }
                "get-input-source" => {
                    let _ = replying.reply(id, Err(anyhow::anyhow!("unreadable"))).await;
                }
                other => panic!("unexpected request {other}"),
            }
        }
    });
    (remote, task)
}

type EngineTasks = (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>);

/// Stands in for deskflow-core: a jump hotkey or a user edge moves input at
/// once, and the runtime then learns about it from the transition stream.
fn start_engine_double(runtime: &Arc<Runtime>) -> (mpsc::UnboundedSender<Transition>, EngineTasks) {
    let (edges, mut pushed) = mpsc::unbounded_channel::<Transition>();
    let (lines, mut transitions) = mpsc::unbounded_channel::<(Instant, Transition)>();
    let calls = runtime
        .platform
        .resources
        .join("native/bin/mac-hotkey.calls");
    let deaf = calls.with_file_name("deaf");
    let rt = runtime.clone();
    let moving = tokio::spawn(async move {
        let mut seen = 0;
        loop {
            let mut moves = vec![];
            while let Ok(edge) = pushed.try_recv() {
                moves.push(edge);
            }
            let log = std::fs::read_to_string(&calls).unwrap_or_default();
            for line in log.lines().skip(seen) {
                seen += 1;
                if std::fs::read_to_string(&deaf).is_ok_and(|target| target == line) {
                    continue;
                }
                let local = rt.snapshot().await.device_id;
                let (from, to) = match line {
                    "host" => (PEER.to_owned(), local),
                    "peer" => (local, PEER.to_owned()),
                    _ => continue,
                };
                moves.push(Transition {
                    from,
                    to,
                    position: None,
                });
            }
            for change in moves {
                let session = rt.active_session.load(Ordering::Acquire);
                let _ = rt.observed.send((session, change.clone()));
                let _ = lines.send((Instant::now(), change));
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    let rt = runtime.clone();
    let observing = tokio::spawn(async move {
        while let Some((received, change)) = transitions.recv().await {
            let link = rt.link.lock().await.clone();
            if let Some(link) = link {
                rt.observe_transition_at(&link, change, received).await;
            }
        }
    });
    (edges, (moving, observing))
}

#[tokio::test]
async fn a_first_confirmed_switch_sends_one_command_and_moves_input_before_the_display() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.push_edge(PEER).await;
    assert_eq!(
        f.runtime.snapshot().await.active_device_id.as_deref(),
        Some(PEER),
        "input does not wait for the display"
    );
    f.released().await;
    // The peer's own failed write is not a failed switch.
    assert_eq!(f.writes(), [PEER_INPUT]);
    let s = f.runtime.snapshot().await;
    assert_eq!(s.active_device_id.as_deref(), Some(PEER));
    assert_eq!(s.display_device_id.as_deref(), Some(PEER));
    assert_eq!(f.injected("host"), 0);
    assert!(s.last_error.is_none());
}

#[tokio::test]
async fn an_unconfirmed_command_is_sent_once_more_and_then_confirmed() {
    for command in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("ignore", "1");
        if command {
            f.runtime
                .command_switch(&f.link().await, PEER.into())
                .await
                .unwrap();
        } else {
            f.push_edge(PEER).await;
        }
        f.released().await;
        assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT]);
        let s = f.runtime.snapshot().await;
        assert_eq!(s.active_device_id.as_deref(), Some(PEER));
        assert_eq!(s.display_device_id.as_deref(), Some(PEER));
    }
}

#[tokio::test]
async fn a_display_that_never_moves_returns_input_and_display_with_a_notice() {
    for command in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("stuck", "");
        let started = Instant::now();
        if command {
            let error = f
                .runtime
                .command_switch(&f.link().await, PEER.into())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("已回到键鼠提供端"), "{error}");
        } else {
            f.push_edge(PEER).await;
            f.released().await;
            until("notice", || f.has_log("error", "已回到键鼠提供端")).await;
            assert!(f.runtime.snapshot().await.last_error.is_some());
        }
        assert!(started.elapsed() >= ATTEMPT * 2);
        assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT, LOCAL_INPUT]);
        assert_eq!(f.injected("host"), 1);
        assert_eq!(
            f.runtime.snapshot().await.active_device_id,
            Some(f.local.clone())
        );
        f.assert_on_controller().await;
    }
}

#[tokio::test]
async fn an_unreadable_display_returns_once_and_points_to_the_monitor_buttons() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("unreadable", "");
    f.push_edge(PEER).await;
    f.released().await;
    until("notice", || f.has_log("error", "显示器自身的按键")).await;
    assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT, LOCAL_INPUT]);
    tokio::time::sleep(ATTEMPT * 2).await;
    assert_eq!(f.writes().len(), 3, "an unconfirmed return never loops");
    let s = f.runtime.snapshot().await;
    assert_eq!(s.active_device_id, Some(f.local.clone()));
    assert!(s.display_device_id.is_none());
    assert_eq!(s.display_status, "uncertain");
    assert!(!s.switching);
}

#[tokio::test]
async fn a_failed_switch_back_keeps_input_on_the_controller_and_reports_it() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("stuck", "");
    let error = f
        .runtime
        .command_switch(&f.link().await, f.local.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("显示器自身的按键"), "{error}");
    assert_eq!(f.writes(), [LOCAL_INPUT, LOCAL_INPUT]);
    let s = f.runtime.snapshot().await;
    assert_eq!(s.active_device_id, Some(f.local.clone()));
    assert_eq!(f.injected("peer"), 0, "input never goes back to the peer");
    assert_eq!(s.display_status, "uncertain");
}

#[tokio::test]
async fn an_unconfirmed_return_allows_a_new_switch_at_once_without_reading() {
    for entry in ["edge", "command"] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("unreadable", "");
        f.push_edge(PEER).await;
        f.released().await;
        until("return", || async {
            f.active().await.as_ref() == Some(&f.local)
        })
        .await;
        assert_eq!(f.runtime.snapshot().await.display_status, "uncertain");
        assert_eq!(f.notice(), Some(ReturnNotice::CheckInput));
        let (writes, before) = (f.writes().len(), f.events().len());
        let link = f.link().await;
        let rt = f.runtime.clone();
        let command = match entry {
            "edge" => {
                f.push_edge(PEER).await;
                None
            }
            _ => Some(tokio::spawn(async move {
                rt.command_switch(&link, PEER.into()).await
            })),
        };
        f.wait_writes(writes + 1).await;
        assert_eq!(f.events()[before], "set", "{entry}: no reading comes first");
        assert_eq!(f.writes()[writes], PEER_INPUT, "{entry}");
        std::fs::remove_file(f.file("unreadable")).unwrap();
        f.released().await;
        if let Some(command) = command {
            command.await.unwrap().unwrap();
        }
        assert_eq!(f.active().await.as_deref(), Some(PEER), "{entry}");
        assert_eq!(f.picture(), PEER_INPUT);
    }
}

#[tokio::test]
async fn an_unconfirmed_return_after_waking_does_not_ask_for_a_reading_either() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.display_recovery.lock().await.mark();
    f.runtime.switch_protection.set_display_unsettled(true);
    f.runtime.inner.lock().await.state.display_device_id = None;
    f.runtime
        .command_switch(&f.link().await, PEER.into())
        .await
        .unwrap();
    assert_eq!(f.events()[0], "set");
    assert_eq!(f.active().await.as_deref(), Some(PEER));
}

#[tokio::test]
async fn a_peer_that_never_answers_cannot_delay_or_fail_a_confirmed_switch() {
    let f = Fixture::new(PeerDdc::Hangs).await;
    f.on_peer().await;
    // With the picture on the peer, the peer's endpoint is commanded first.
    f.runtime
        .command_switch(&f.link().await, f.local.clone())
        .await
        .unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    f.assert_on_controller().await;
}

#[tokio::test]
async fn disconnecting_on_the_peer_returns_the_display_without_a_later_switch_back() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.link().await.session.close();
    f.runtime.cleanup_session(1, 1).await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    f.assert_on_controller().await;
    assert!(!f.runtime.snapshot().await.connected);
    assert_eq!(f.runtime.active_session.load(Ordering::Acquire), 0);

    f.runtime.active_session.store(2, Ordering::Release);
    let (_remote, task) = connect(&f.runtime, PeerDdc::Fails).await;
    identify(&f.runtime).await;
    let link = f.link().await;
    f.runtime.initialize_display_source(&link).await.unwrap();
    tokio::time::sleep(ATTEMPT).await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    let s = f.runtime.snapshot().await;
    assert_eq!(s.active_device_id, Some(f.local.clone()));
    assert_eq!(s.display_device_id, Some(f.local.clone()));
    task.abort();
}

#[tokio::test]
async fn an_unconfirmed_disconnect_return_reports_the_monitor_buttons() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("stuck", "");
    f.link().await.session.close();
    f.runtime.cleanup_session(1, 1).await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    assert!(f.has_log("error", "显示器自身的按键").await);
    assert_eq!(f.runtime.snapshot().await.display_status, "uncertain");
    assert_eq!(f.runtime.active_session.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn disconnecting_during_a_switch_returns_exactly_once() {
    // 1: first command, 2: retry, 3: the return itself is already running.
    for at in [1, 2, 3] {
        for command in [false, true] {
            let f = Fixture::new(PeerDdc::Fails).await;
            f.flag("ignore", "2");
            let link = f.link().await;
            let switching = if command {
                let (rt, link) = (f.runtime.clone(), link.clone());
                Some(tokio::spawn(async move {
                    rt.command_switch(&link, PEER.into()).await
                }))
            } else {
                f.push_edge(PEER).await;
                None
            };
            f.wait_writes(at).await;
            link.session.close();
            f.runtime.cleanup_session(1, 1).await;
            if let Some(switching) = switching {
                assert!(switching.await.unwrap().is_err());
            }
            tokio::time::sleep(ATTEMPT).await;
            let writes = f.writes();
            assert_eq!(writes.last().unwrap(), LOCAL_INPUT, "{at} {writes:?}");
            assert_eq!(
                writes.iter().filter(|value| *value == LOCAL_INPUT).count(),
                1,
                "{at} {writes:?}"
            );
            let s = f.runtime.snapshot().await;
            assert!(!s.connected && !s.switching);
            assert_eq!(s.display_device_id, Some(f.local.clone()));
        }
    }
}

#[tokio::test]
async fn disconnecting_while_an_unconfirmed_return_runs_does_not_return_again() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("unreadable", "");
    f.push_edge(PEER).await;
    f.wait_writes(3).await;
    f.link().await.session.close();
    f.runtime.cleanup_session(1, 1).await;
    assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT, LOCAL_INPUT]);
}

#[tokio::test]
async fn disconnecting_leaves_a_display_that_is_already_on_the_controller_alone() {
    for role in ["host", "client"] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.runtime.inner.lock().await.state.config.role = role.into();
        if role == "client" {
            // Only the controller returns the display.
            f.on_peer().await;
        }
        f.link().await.session.close();
        f.runtime.cleanup_session(1, 1).await;
        assert!(f.writes().is_empty(), "{role}");
    }
}

#[tokio::test]
async fn disconnecting_with_an_unknown_picture_reads_before_commanding() {
    for (current, expected) in [(LOCAL_INPUT, 0), (PEER_INPUT, 1)] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("current", current);
        {
            let mut i = f.runtime.inner.lock().await;
            i.state.display_device_id = None;
            i.state.display_status = "uncertain".into();
        }
        f.link().await.session.close();
        f.runtime.cleanup_session(1, 1).await;
        assert_eq!(f.writes().len(), expected);
        f.assert_on_controller().await;
    }
}

#[tokio::test]
async fn input_only_edges_move_only_input_and_never_fail_unconfirmed() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.video("manual").await;
    {
        let mut i = f.runtime.inner.lock().await;
        // The picture is already there; the peer has a screen of its own.
        i.state.display_device_id = Some(PEER.into());
        i.state.last_display_device_id = None;
        i.state.peer.as_mut().unwrap().retained_display = true;
    }
    f.flag("current", PEER_INPUT);
    f.flag("unreadable", "");
    f.push_edge(PEER).await;
    tokio::time::sleep(ATTEMPT * 2 + Duration::from_millis(100)).await;
    let s = f.runtime.snapshot().await;
    assert_eq!(s.active_device_id.as_deref(), Some(PEER));
    assert!(s.last_error.is_none());
    assert_eq!(f.injected("host"), 0);
    assert!(f.writes().is_empty());
    // The end of the connection returns the display in every mode.
    std::fs::remove_file(f.file("unreadable")).unwrap();
    f.disconnect().await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    f.assert_on_controller().await;
}

#[tokio::test]
async fn an_explicit_switch_in_manual_mode_is_returned_on_disconnect() {
    let f = Fixture::new(PeerDdc::Fails).await;
    {
        let mut i = f.runtime.inner.lock().await;
        i.state.config.cross_screen_video = "manual".into();
        i.state.session_layout.as_mut().unwrap().video = "manual".into();
    }
    f.runtime
        .command_switch(&f.link().await, PEER.into())
        .await
        .unwrap();
    f.link().await.session.close();
    f.runtime.cleanup_session(1, 1).await;
    assert_eq!(f.writes(), [PEER_INPUT, LOCAL_INPUT]);
    f.assert_on_controller().await;
}

#[tokio::test]
async fn losing_the_peer_in_input_only_mode_leaves_the_display_alone_but_says_so() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.video("manual").await;
    f.runtime.inner.lock().await.state.active_device_id = Some(PEER.into());
    f.disconnect().await;
    assert!(f.writes().is_empty());
    assert_eq!(f.notice(), Some(ReturnNotice::Disconnected));
    assert!(f.has_log("error", "连接已断开").await);
}

#[tokio::test]
async fn a_late_peer_write_cannot_undo_a_return() {
    for disconnect in [false, true] {
        // Lands while the return is already confirmed, or after the disconnect.
        let f = Fixture::new(PeerDdc::LandsLate(if disconnect {
            ATTEMPT
        } else {
            ATTEMPT * 2 + Duration::from_millis(200)
        }))
        .await;
        f.flag("ignore", "2");
        f.push_edge(PEER).await;
        if disconnect {
            // Only a command the peer already has can still land afterwards.
            until("the peer's command", || async {
                f.file("peer-asked").exists()
            })
            .await;
            f.link().await.session.close();
            f.runtime.cleanup_session(1, 1).await;
        }
        f.released().await;
        let landed = f.writes().len();
        until("correction", || async { f.writes().len() > landed }).await;
        f.released().await;
        until("return", || async { f.picture() == LOCAL_INPUT }).await;
        f.assert_on_controller().await;
        assert_eq!(f.writes().last().unwrap(), LOCAL_INPUT);
    }
}

#[tokio::test]
async fn nothing_from_a_returned_switch_writes_after_a_newer_one() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("ignore", "2");
    f.push_edge(PEER).await;
    f.wait_writes(3).await;
    f.released().await;
    f.push_edge(PEER).await;
    f.wait_writes(4).await;
    f.released().await;
    f.push_edge(&f.local).await;
    f.wait_writes(5).await;
    f.released().await;
    tokio::time::sleep(ATTEMPT * 2).await;
    assert_eq!(
        f.writes(),
        [PEER_INPUT, PEER_INPUT, LOCAL_INPUT, PEER_INPUT, LOCAL_INPUT]
    );
    f.assert_on_controller().await;
}

#[tokio::test]
async fn stopping_brings_the_display_back_without_announcing_it() {
    for during_switch in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        if during_switch {
            f.flag("ignore", "1");
            f.push_edge(PEER).await;
            f.wait_writes(1).await;
        } else {
            f.on_peer().await;
        }
        f.runtime.stop().await.unwrap();
        assert_eq!(f.writes().last().unwrap(), LOCAL_INPUT);
        let returned = f.writes().len();
        f.assert_on_controller().await;
        assert_eq!(f.notice(), None);
        tokio::time::sleep(ATTEMPT * 2).await;
        assert_eq!(f.writes().len(), returned, "nothing is left behind");
    }
}

#[tokio::test]
async fn an_unconfirmed_stop_asks_to_check_the_display_and_stopping_again_retries() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("stuck", "");
    f.runtime.stop().await.unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    assert_eq!(f.notice(), Some(ReturnNotice::CheckInput));
    assert!(f.has_log("error", "共享已停止").await);
    std::fs::remove_file(f.file("stuck")).unwrap();
    f.runtime.stop().await.unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT, LOCAL_INPUT]);
    f.assert_on_controller().await;
}

#[tokio::test]
async fn stopping_with_everything_on_the_controller_sends_nothing() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.stop().await.unwrap();
    assert!(f.writes().is_empty());
    assert_eq!(f.notice(), None);
}

#[tokio::test]
async fn edges_during_a_switch_are_dropped_even_with_an_independent_screen() {
    for retained in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        if retained {
            f.runtime
                .inner
                .lock()
                .await
                .state
                .config
                .retained_display_id = "internal".into();
        }
        f.flag("stuck", "");
        f.push_edge(PEER).await;
        f.wait_writes(1).await;
        f.edges
            .send(Transition {
                from: PEER.into(),
                to: f.local.clone(),
                position: None,
            })
            .unwrap();
        until("input put back", || async { f.injected("peer") == 1 }).await;
        assert_eq!(
            f.runtime.snapshot().await.active_device_id.as_deref(),
            Some(PEER)
        );
        f.released().await;
        assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT, LOCAL_INPUT]);
    }
}

#[tokio::test]
async fn an_edge_wait_that_began_during_a_switch_is_not_remembered() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.inner.lock().await.state.config.switch_delay_ms = 300;
    f.push_edge(PEER).await;
    f.released().await;
    // The engine reports this push only now, but it began 0.3 s earlier.
    f.edges
        .send(Transition {
            from: PEER.into(),
            to: f.local.clone(),
            position: None,
        })
        .unwrap();
    until("input put back", || async { f.injected("peer") == 1 }).await;
    assert_eq!(f.writes(), [PEER_INPUT]);
    tokio::time::sleep(Duration::from_millis(350)).await;
    f.push_edge(&f.local).await;
    f.wait_writes(2).await;
    f.released().await;
    assert_eq!(f.writes(), [PEER_INPUT, LOCAL_INPUT]);
}

/// The marker that a return is due has to survive forgetting the picture.
#[tokio::test]
async fn sleeping_on_the_peer_picture_returns_the_display_only_after_the_user_wakes_the_mac() {
    use crate::system_events::Event;
    for (wake, native_wake_lost) in [(Event::Wake, false), (Event::PollGap, true)] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.on_peer().await;
        f.runtime.start_system_events();
        let link = f.link().await;
        let dark = f.runtime.platform.resources.join("screens-dark");
        std::fs::write(&dark, "").unwrap();
        if !native_wake_lost {
            f.runtime.system_events.emit(Event::Sleep);
        } else {
            f.runtime.system_events.emit(wake);
        }
        link.session.closed.cancelled().await;
        until("picture forgotten", || async {
            f.runtime.snapshot().await.display_device_id.is_none()
        })
        .await;
        let rt = f.runtime.clone();
        let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(f.writes().is_empty(), "no display command while asleep");
        // A background wake: the system runs, but its screens stay dark.
        f.runtime.system_events.emit(wake);
        until("system ready", || async { f.runtime.system_events.ready() }).await;
        f.runtime.topology_ready.send_replace(true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            f.writes().is_empty(),
            "no display command in the background"
        );
        assert_eq!(f.notice(), None);
        if native_wake_lost {
            std::fs::remove_file(&dark).unwrap();
        } else {
            f.runtime.system_events.emit(Event::ScreenWake);
        }
        tokio::time::timeout(Duration::from_secs(10), cleanup)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.writes(), [LOCAL_INPUT]);
        f.assert_on_controller().await;
        assert_eq!(f.notice(), Some(ReturnNotice::Disconnected));
    }
}

#[tokio::test]
async fn an_idle_dark_screen_does_not_hold_up_an_ordinary_disconnect() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    std::fs::write(f.runtime.platform.resources.join("screens-dark"), "").unwrap();
    f.disconnect().await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
}

#[tokio::test]
async fn notices_tell_a_failed_switch_a_disconnect_and_an_unknown_display_apart() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("ignore", "2");
    f.push_edge(PEER).await;
    f.released().await;
    until("notice", || async {
        f.notice() == Some(ReturnNotice::Returned)
    })
    .await;
    f.runtime.dismiss_return_notice();
    assert_eq!(f.notice(), None);

    for (away, stuck, expected) in [
        (true, false, Some(ReturnNotice::Disconnected)),
        (true, true, Some(ReturnNotice::CheckInput)),
        (false, false, None),
    ] {
        let f = Fixture::new(PeerDdc::Fails).await;
        if away {
            f.on_peer().await;
        }
        if stuck {
            f.flag("stuck", "");
        }
        f.disconnect().await;
        assert_eq!(f.notice(), expected);
        assert_eq!(f.runtime.snapshot().await.last_error.is_some(), away);
    }
}

#[tokio::test]
async fn the_connection_is_released_before_the_display_returns() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("slow", "0.2");
    f.link().await.session.close();
    let rt = f.runtime.clone();
    let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
    f.wait_writes(1).await;
    assert!(f.runtime.link.lock().await.is_none());
    assert!(!f.runtime.snapshot().await.connected);
    assert_ne!(
        f.runtime.active_session.load(Ordering::Acquire),
        0,
        "no new session before the display is back"
    );
    cleanup.await.unwrap();
    f.assert_on_controller().await;
}

#[tokio::test]
async fn a_single_good_reading_confirms_when_no_time_is_left_for_a_second_one() {
    let f = Fixture::with_timing(
        PeerDdc::Fails,
        Timing {
            poll: ATTEMPT,
            ..timing()
        },
    )
    .await;
    f.push_edge(PEER).await;
    f.released().await;
    assert_eq!(f.events(), ["set", "get"]);
    assert_eq!(f.active().await.as_deref(), Some(PEER));
    assert_eq!(f.picture(), PEER_INPUT);
}

#[tokio::test]
async fn a_slow_local_command_counts_towards_its_attempt_and_never_lands_later() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("slow", "1.5");
    let started = Instant::now();
    f.push_edge(PEER).await;
    f.wait_writes(3).await;
    assert!(
        started.elapsed() < ATTEMPT * 2 + Duration::from_millis(350),
        "the return began after {:?}",
        started.elapsed()
    );
    std::fs::remove_file(f.file("slow")).unwrap();
    f.released().await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(f.picture(), LOCAL_INPUT, "an ended command changes nothing");
}

#[tokio::test]
async fn an_ignored_crossing_that_cannot_be_undone_fails_the_switch() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("ignore", "1");
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    // The engine no longer goes to the peer, whatever the application asks.
    f.flag("deaf", "peer");
    f.edges
        .send(Transition {
            from: PEER.into(),
            to: f.local.clone(),
            position: None,
        })
        .unwrap();
    f.released().await;
    until("return", || async {
        f.notice() == Some(ReturnNotice::Returned)
    })
    .await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    f.assert_on_controller().await;
    assert!(f.has_log("error", "未能确认键鼠已到达另一台电脑").await);
    assert!(!f.has_log("success", "显示器输入指令已发送").await);
}

#[tokio::test]
async fn an_ignored_crossing_is_undone_before_the_switch_counts_as_done() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("ignore", "1");
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    f.flag("deaf", "peer");
    f.edges
        .send(Transition {
            from: PEER.into(),
            to: f.local.clone(),
            position: None,
        })
        .unwrap();
    until("failed undo", || async { f.active().await.is_none() }).await;
    std::fs::remove_file(f.file("deaf")).unwrap();
    f.released().await;
    assert_eq!(f.active().await.as_deref(), Some(PEER));
    assert_eq!(f.picture(), PEER_INPUT);
    assert_eq!(f.notice(), None);
}

#[tokio::test]
async fn a_peer_that_never_answered_does_not_hold_up_a_new_connection() {
    let f = Fixture::new(PeerDdc::Hangs).await;
    f.flag("ignore", "1");
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    until("command sent to the peer", || async {
        f.runtime
            .switch_protection
            .peer_may_still_leave(f.local.as_str())
    })
    .await;
    let started = Instant::now();
    f.disconnect().await;
    assert_eq!(f.runtime.active_session.load(Ordering::Acquire), 0);
    assert!(started.elapsed() < ATTEMPT * 2, "{:?}", started.elapsed());
    f.assert_on_controller().await;
}

#[tokio::test]
async fn the_peers_reading_never_confirms_a_switch_this_computer_cannot_see() {
    let f = Fixture::new(PeerDdc::Claims).await;
    f.flag("unreadable", "");
    f.push_edge(PEER).await;
    f.released().await;
    until("return", || async {
        f.notice() == Some(ReturnNotice::CheckInput)
    })
    .await;
    assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT, LOCAL_INPUT]);
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
}

#[test]
fn the_real_timing_and_number_of_attempts_are_the_agreed_ones() {
    let timing = Protection::default().timing;
    assert_eq!(timing.attempt, Duration::from_secs(4));
    assert_eq!(DISPLAY_ATTEMPTS, 2, "the command and one retry");
    assert_eq!(timing.minimum, Duration::from_secs(2));
    assert_eq!(timing.poll, Duration::from_millis(400));
    assert_eq!(timing.stagger, Duration::from_millis(250));
    // The peer gives up on its own command after this time.
    assert_eq!(timing.peer_write, Duration::from_secs(10));
    assert!(Protection::default().waits_for_display());
}

/// A switch failed and was returned, but its command still hangs on the peer
/// and reaches the monitor only a while later.
async fn returned_with_a_command_still_hanging() -> Fixture {
    let f = Fixture::new(PeerDdc::LandsLate(LANDS)).await;
    f.flag("ignore", "2");
    f.push_edge(PEER).await;
    f.wait_writes(3).await;
    f.released().await;
    f.assert_on_controller().await;
    assert!(f.runtime.switch_protection.peer_may_still_leave(&f.local));
    f
}
const LANDS: Duration = Duration::from_millis(1400);

#[tokio::test]
async fn a_newer_transaction_without_a_command_leaves_the_late_peer_write_guarded() {
    for newer in [
        "emergency",
        "failed switch",
        "stop",
        "restart",
        "disconnect",
    ] {
        let f = returned_with_a_command_still_hanging().await;
        let link = f.link().await;
        match newer {
            "emergency" => {
                f.runtime.emergency_return(&link).await;
                until("emergency return", || async {
                    !f.runtime.switch_protection.emergency()
                })
                .await;
            }
            "failed switch" => {
                f.runtime.inner.lock().await.state.engine = "connecting".into();
                let failed = f.runtime.command_switch(&link, PEER.into()).await;
                assert!(failed.is_err());
                f.runtime.inner.lock().await.state.engine = "ready".into();
            }
            "stop" => f.runtime.stop().await.unwrap(),
            "restart" => {
                f.runtime.stop().await.unwrap();
                // What starting does, without the network.
                let epoch = f.runtime.epoch.fetch_add(1, Ordering::AcqRel) + 1;
                f.runtime.keep_guarding(epoch, &f.local);
            }
            _ => f.disconnect().await,
        }
        assert_eq!(f.writes().len(), 3, "{newer} commands nothing itself");
        assert_eq!(f.picture(), LOCAL_INPUT, "{newer}: too late to test");
        until("late command", || async { f.picture() == PEER_INPUT }).await;
        until(newer, || async { f.picture() == LOCAL_INPUT }).await;
        f.released().await;
        tokio::time::sleep(ATTEMPT * 2).await;
        assert_eq!(f.writes().len(), 4, "{newer}: corrected exactly once");
        f.assert_on_controller().await;
    }
}

#[tokio::test]
async fn a_picture_found_on_the_controller_ends_the_guard_of_an_older_switch() {
    let f = Fixture::new(PeerDdc::LandsLate(Duration::from_millis(900))).await;
    f.on_peer().await;
    let link = f.link().await;
    f.runtime
        .command_switch(&link, f.local.clone())
        .await
        .unwrap();
    f.runtime.command_switch(&link, PEER.into()).await.unwrap();
    assert!(f.runtime.switch_protection.peer_may_still_leave(PEER));
    f.flag("current", LOCAL_INPUT);
    f.disconnect().await;
    let writes = f.writes();
    // A quick reconnect gives the old guard a peer to go to again.
    f.runtime.active_session.store(2, Ordering::Release);
    let (_remote, task) = connect(&f.runtime, PeerDdc::Fails).await;
    identify(&f.runtime).await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(f.writes(), writes, "the old switch is over");
    task.abort();
    f.assert_on_controller().await;
}

#[tokio::test]
async fn sleeping_with_everything_on_the_controller_needs_no_return() {
    use crate::system_events::Event;
    for wakes_first in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.runtime.start_system_events();
        f.runtime.system_events.emit(Event::Sleep);
        until("picture forgotten", || async {
            f.runtime.snapshot().await.display_device_id.is_none()
        })
        .await;
        // The monitor needs a while after waking before it can be read.
        f.flag("unreadable", "");
        let wake = || async {
            f.runtime.system_events.emit(Event::Wake);
            f.runtime.system_events.emit(Event::ScreenWake);
            until("system ready", || async { f.runtime.system_events.ready() }).await;
        };
        if wakes_first {
            wake().await;
        }
        let rt = f.runtime.clone();
        let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
        if !wakes_first {
            wake().await;
        }
        tokio::time::timeout(Duration::from_secs(10), cleanup)
            .await
            .unwrap()
            .unwrap();
        assert!(f.writes().is_empty(), "{wakes_first}");
        assert_eq!(f.notice(), None, "{wakes_first}");
        assert!(!f.has_log("error", "连接已断开").await);
        assert_eq!(f.runtime.active_session.load(Ordering::Acquire), 0);

        // It says nothing about the next session.
        f.runtime.active_session.store(2, Ordering::Release);
        let (_remote, task) = connect(&f.runtime, PeerDdc::Fails).await;
        identify(&f.runtime).await;
        std::fs::remove_file(f.file("unreadable")).unwrap();
        f.flag("current", PEER_INPUT);
        f.link().await.session.close();
        f.runtime.cleanup_session(1, 2).await;
        assert_eq!(f.writes(), [LOCAL_INPUT], "{wakes_first}");
        task.abort();
    }
}

#[tokio::test]
async fn a_good_reading_settles_an_unconfirmed_return() {
    for resumed in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("unreadable", "");
        f.push_edge(PEER).await;
        f.released().await;
        assert!(f.runtime.switch_protection.display_unsettled());
        std::fs::remove_file(f.file("unreadable")).unwrap();
        if resumed {
            f.runtime.display_recovery.lock().await.mark();
            f.runtime.refresh_display_after_resume().await;
        } else {
            f.runtime.detect_display_source().await.unwrap();
        }
        f.assert_on_controller().await;
        f.runtime.dismiss_return_notice();
        let writes = f.writes();
        f.flag("unreadable", "");
        f.disconnect().await;
        assert_eq!(f.writes(), writes, "{resumed}");
        assert_eq!(f.notice(), None, "{resumed}");
    }
}

#[tokio::test]
async fn a_long_wait_for_a_lit_screen_is_logged_once() {
    use crate::system_events::Event;
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.runtime.start_system_events();
    std::fs::write(f.runtime.platform.resources.join("screens-dark"), "").unwrap();
    f.runtime.system_events.emit(Event::Sleep);
    f.link().await.session.closed.cancelled().await;
    let rt = f.runtime.clone();
    let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(f.log_count(WAITING_FOR_SCREEN).await, 0, "still asleep");
    f.runtime.system_events.emit(Event::Wake);
    until("log entry", || async {
        f.log_count(WAITING_FOR_SCREEN).await == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(f.log_count(WAITING_FOR_SCREEN).await, 1);
    assert!(f.writes().is_empty(), "the log changes nothing else");
    f.runtime.system_events.emit(Event::ScreenWake);
    tokio::time::timeout(Duration::from_secs(10), cleanup)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT]);
}

/// Sleeps, lets `meanwhile` happen to the monitor, and wakes the Mac.
async fn sleep_and_wake(f: &Fixture, meanwhile: impl FnOnce()) {
    use crate::system_events::Event;
    f.runtime.start_system_events();
    let link = f.link().await;
    f.runtime.system_events.emit(Event::Sleep);
    link.session.closed.cancelled().await;
    until("picture forgotten", || async {
        f.runtime.snapshot().await.display_device_id.is_none()
    })
    .await;
    let rt = f.runtime.clone();
    let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
    meanwhile();
    f.runtime.system_events.emit(Event::Wake);
    f.runtime.system_events.emit(Event::ScreenWake);
    tokio::time::timeout(Duration::from_secs(10), cleanup)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_monitor_that_left_during_sleep_is_brought_back_in_every_mode() {
    for video in ["follow", "manual"] {
        for (input_away, stuck, notice) in [
            (false, false, None),
            (false, true, Some(ReturnNotice::CheckInput)),
            (true, false, Some(ReturnNotice::Disconnected)),
        ] {
            let f = Fixture::new(PeerDdc::Fails).await;
            f.video(video).await;
            if input_away {
                f.runtime.inner.lock().await.state.active_device_id = Some(PEER.into());
            }
            sleep_and_wake(&f, || {
                f.flag("current", PEER_INPUT);
                // The first reading after waking is often invalid.
                f.flag("unreadable-once", "");
                if stuck {
                    f.flag("stuck", "");
                }
            })
            .await;
            assert_eq!(f.writes(), [LOCAL_INPUT], "{video} {input_away} {stuck}");
            assert_eq!(f.notice(), notice, "{video} {input_away} {stuck}");
            if !stuck {
                f.assert_on_controller().await;
            }
            assert_eq!(f.runtime.active_session.load(Ordering::Acquire), 0);
        }
    }
}

#[tokio::test]
async fn a_monitor_that_stayed_during_sleep_is_left_alone() {
    for video in ["follow", "manual"] {
        for (unreadable, input_away) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let f = Fixture::new(PeerDdc::Fails).await;
            f.video(video).await;
            if input_away {
                f.runtime.inner.lock().await.state.active_device_id = Some(PEER.into());
            }
            sleep_and_wake(&f, || {
                if unreadable {
                    f.flag("unreadable", "");
                }
            })
            .await;
            assert!(f.writes().is_empty(), "{video} {unreadable}");
            // Losing the input is still worth a word.
            assert_eq!(
                f.notice(),
                input_away.then_some(ReturnNotice::Disconnected),
                "{video} {unreadable}"
            );
        }
    }
}

#[tokio::test]
async fn stopping_before_the_monitor_was_checked_still_checks_it() {
    use crate::system_events::Event;
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.start_system_events();
    std::fs::write(f.runtime.platform.resources.join("screens-dark"), "").unwrap();
    f.runtime.system_events.emit(Event::Sleep);
    f.link().await.session.closed.cancelled().await;
    until("picture forgotten", || async {
        f.runtime.snapshot().await.display_device_id.is_none()
    })
    .await;
    f.flag("current", PEER_INPUT);
    f.runtime.system_events.emit(Event::Wake);
    until("system ready", || async { f.runtime.system_events.ready() }).await;
    let rt = f.runtime.clone();
    let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.writes().is_empty());
    // Stopping first ends whatever still waits.
    f.runtime.epoch.fetch_add(1, Ordering::AcqRel);
    cleanup.await.unwrap();
    f.runtime.stop().await.unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    f.assert_on_controller().await;
    assert_eq!(f.notice(), None);
}

#[tokio::test]
async fn crossing_to_the_computer_already_shown_ends_an_older_guard() {
    for video in ["follow", "manual"] {
        let f = returned_with_a_command_still_hanging().await;
        f.video(video).await;
        // The picture went to the peer some other way, and a reading found it.
        f.flag("current", PEER_INPUT);
        f.runtime.detect_display_source().await.unwrap();
        f.push_edge(PEER).await;
        until("crossed", || async {
            f.active().await.as_deref() == Some(PEER)
        })
        .await;
        let (writes, injected) = (f.writes(), f.injected("host"));
        assert_eq!(writes.len(), 3, "{video}: {:?}", f.events());
        assert!(f.runtime.switch_protection.peer_may_still_leave(&f.local));
        tokio::time::sleep(LANDS + ATTEMPT).await;
        assert_eq!(f.writes(), writes, "{video}");
        assert_eq!(f.picture(), PEER_INPUT, "{video}");
        assert_eq!(f.injected("host"), injected, "{video}");
        assert_eq!(f.active().await.as_deref(), Some(PEER), "{video}");
    }
}

#[tokio::test]
async fn after_landing_on_the_peers_own_screen_only_the_picture_is_corrected() {
    let f = returned_with_a_command_still_hanging().await;
    f.video("manual").await;
    f.runtime
        .inner
        .lock()
        .await
        .state
        .peer
        .as_mut()
        .unwrap()
        .retained_display = true;
    f.push_edge(PEER).await;
    until("landed", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
    let injected = f.injected("host");
    assert_eq!(f.picture(), LOCAL_INPUT, "too late to test");
    until("late command", || async { f.picture() == PEER_INPUT }).await;
    until("correction", || async { f.picture() == LOCAL_INPUT }).await;
    f.released().await;
    tokio::time::sleep(ATTEMPT).await;
    assert_eq!(f.writes().len(), 4, "corrected exactly once");
    f.assert_on_controller().await;
    assert_eq!(f.injected("host"), injected);
    assert_eq!(f.active().await.as_deref(), Some(PEER));
    assert_eq!(f.notice(), Some(ReturnNotice::Returned), "nothing new");
}

#[tokio::test]
async fn correcting_a_late_picture_closes_the_edge_to_the_peer() {
    let f = returned_with_a_command_still_hanging().await;
    // The last error of the failed switch. Nothing more may follow.
    until("report", || async {
        f.runtime.snapshot().await.last_error.as_deref() == Some(RETURNED)
    })
    .await;
    f.runtime.inner.lock().await.state.last_error = None;
    f.open_peer_edge().await;
    until("late command", || async { f.picture() == PEER_INPUT }).await;
    until("correction", || async { f.picture() == LOCAL_INPUT }).await;
    f.released().await;
    f.assert_peer_edge_closed_quietly().await;
    f.assert_on_controller().await;
    assert_eq!(f.notice(), Some(ReturnNotice::Returned), "nothing new");
}

#[tokio::test]
async fn an_unreadable_display_is_explained_once_per_attempt() {
    for (value, flag, reason) in [
        (LOCAL_INPUT, Some("unreadable"), "原生调用失败"),
        ("99", None, "99"),
        ("garbage", None, "没有返回有效的输入源"),
    ] {
        let f = Fixture::new(PeerDdc::Fails).await;
        // Commands are accepted, but the monitor keeps its state.
        f.flag("stuck", "");
        f.flag("current", value);
        if let Some(flag) = flag {
            f.flag(flag, "");
        }
        f.push_edge(PEER).await;
        f.released().await;
        let attempts = f.traced("display.confirmCompleted").await;
        assert_eq!(attempts.len(), 3, "two attempts and the return: {value}");
        for attempt in attempts {
            assert_eq!(attempt["latest"], Value::Null);
            let error = attempt["readError"].as_str().unwrap();
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("external"), "names no monitor: {error}");
        }
        assert!(f.traced("display.readFailed").await.is_empty());
    }
}

#[tokio::test]
async fn a_reading_that_never_ends_is_explained_too() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("slow-read", "1");
    f.push_edge(PEER).await;
    f.released().await;
    let attempts = f.traced("display.confirmCompleted").await;
    assert_eq!(attempts[0]["readError"], UNREAD);
}

#[tokio::test]
async fn a_successful_reading_records_no_failure() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.push_edge(PEER).await;
    f.released().await;
    let attempts = f.traced("display.confirmCompleted").await;
    assert_eq!(attempts[0]["latest"], PEER);
    assert_eq!(attempts[0]["readError"], Value::Null);
}

#[tokio::test]
async fn a_failed_reading_before_a_return_is_recorded_once() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("unreadable", "");
    f.disconnect().await;
    let failures = f.traced("display.readFailed").await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0]["error"]
        .as_str()
        .unwrap()
        .contains("原生调用失败"));
}

#[tokio::test]
async fn a_reading_during_a_switch_settles_nothing() {
    for begins_during_the_reading in [false, true] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.runtime.display_recovery.lock().await.mark();
        let begin = || {
            let permit = f.runtime.switch_protection.enter(Some(PEER)).unwrap();
            f.runtime.switch_protection.set_display_unsettled(true);
            permit
        };
        let _permit = if begins_during_the_reading {
            f.flag("slow-read", "0.2");
            let refresh = f.runtime.refresh_display_after_resume();
            let begin = async {
                until("reading", || async { f.events() == ["get"] }).await;
                begin()
            };
            tokio::join!(refresh, begin).1
        } else {
            let permit = begin();
            f.runtime.refresh_display_after_resume().await;
            permit
        };
        assert!(f.runtime.switch_protection.display_unsettled());
        let recovery = f.runtime.display_recovery.lock().await;
        assert!(recovery.pending().is_some(), "read again later");
    }
}

#[tokio::test]
async fn a_return_nobody_can_command_ends_older_guards_too() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.inner.lock().await.state.config.display_method = DisplayMethod::PeerDdc;
    f.on_peer().await;
    let older = f.runtime.switch_protection.picture_decision();
    f.disconnect().await;
    assert_eq!(f.notice(), Some(ReturnNotice::CheckInput));
    assert_ne!(f.runtime.switch_protection.picture_decision(), older);
}

#[tokio::test]
async fn a_late_command_is_corrected_only_once_the_user_woke_the_mac() {
    use crate::system_events::Event;
    let f = returned_with_a_command_still_hanging().await;
    f.runtime.start_system_events();
    f.runtime.system_events.emit(Event::Sleep);
    // Nothing but the guard is left to act: the session is not cleaned up.
    f.link().await.session.closed.cancelled().await;
    until("late command", || async { f.picture() == PEER_INPUT }).await;
    until("no command left", || async {
        !f.runtime.switch_protection.peer_may_still_leave(&f.local)
    })
    .await;
    tokio::time::sleep(ATTEMPT).await;
    assert_eq!(f.writes().len(), 3, "asleep");
    std::fs::write(f.runtime.platform.resources.join("screens-dark"), "").unwrap();
    f.runtime.system_events.emit(Event::Wake);
    until("system ready", || async { f.runtime.system_events.ready() }).await;
    tokio::time::sleep(ATTEMPT).await;
    assert_eq!(f.writes().len(), 3, "a background wake");
    f.runtime.system_events.emit(Event::ScreenWake);
    until("correction", || async { f.picture() == LOCAL_INPUT }).await;
    f.released().await;
    assert_eq!(f.writes().len(), 4);
}

#[tokio::test]
async fn testing_an_input_after_stopping_is_not_undone() {
    let f = returned_with_a_command_still_hanging().await;
    f.runtime.stop().await.unwrap();
    f.runtime.test_input(15).await.unwrap();
    let writes = f.writes();
    assert_eq!(writes.last().unwrap(), PEER_INPUT);
    tokio::time::sleep(LANDS + ATTEMPT).await;
    assert_eq!(f.writes(), writes);
    assert_eq!(f.picture(), PEER_INPUT);
}
