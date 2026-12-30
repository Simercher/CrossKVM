//! GNOME asks before another computer may control a Wayland session. When the
//! user says no, sharing stops: a reconnect would only show the dialog again.
use super::*;

const PERMISSION_DENIED: &str =
    "已拒绝远程控制权限，共享已停止；如需使用，请重新开始共享并在系统弹窗中选择允许";
/// The engine's last lines can still be queued when its end is reported.
const LAST_LINES: Duration = Duration::from_millis(500);

/// Whether the engine quits because its permission dialog was denied or closed.
/// libportal words every other failure differently ("Remote desktop failed").
fn is_permission_denied(line: &str) -> bool {
    line.split_once("failed to start portal remote desktop session, quitting: ")
        .is_some_and(|(_, reason)| reason.trim() == "Remote desktop canceled")
}

pub(super) fn reports_denial(event: &engine::Event) -> bool {
    matches!(event, engine::Event::Output(line) if is_permission_denied(line))
}

/// Looks for the denial in what an engine that is already gone left behind.
/// Adds the lines it passes to `skipped`: they may say why the engine ended.
pub(super) async fn denial_follows(
    events: &mut mpsc::Receiver<engine::Event>,
    skipped: &mut Vec<String>,
) -> bool {
    tokio::time::timeout(LAST_LINES, async {
        while let Some(event) = events.recv().await {
            if reports_denial(&event) {
                return true;
            }
            if let engine::Event::Output(line) = event {
                skipped.push(line);
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

impl Runtime {
    /// Stops like the user would and leaves the reason on screen. Must not run
    /// inside the network task, which stopping waits for.
    pub(super) async fn stop_after_denied_permission(self: &Arc<Self>, link: &Link) {
        // The user may have stopped, or started again, in the meantime.
        let superseded = || self.epoch.load(Ordering::Acquire) != link.epoch;
        if superseded() {
            return;
        }
        self.interrupt_switch_wait();
        let _lifecycle = self.start_stop.lock().await;
        if superseded() {
            return;
        }
        self.trace("input.remotePermissionDenied", json!({"session":link.id}))
            .await;
        if let Err(error) = self.stop_locked().await {
            self.log_failure("停止共享时出错：", &error).await;
        }
        // Last, so that no message about the ended connection replaces it.
        self.log("error", PERMISSION_DENIED).await;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::pointer_bridge::tests::{attach_with_requests, fixture};
    use super::*;

    pub(in crate::runtime) const DENIED: &str = "[2026-12-30T10:00:00] ERROR: failed to start portal remote desktop session, quitting: Remote desktop canceled";
    const FAILED: &str = "[2026-12-30T10:00:00] ERROR: failed to start portal remote desktop session, quitting: Remote desktop failed";

    #[test]
    fn only_a_denied_or_closed_dialog_counts_as_denial() {
        assert!(is_permission_denied(DENIED));
        assert!(is_permission_denied(&format!("{DENIED}\r")));
        for line in [
            FAILED,
            "ERROR: failed to start portal remote desktop session, quitting: Screencast canceled",
            "ERROR: failed to start portal remote desktop session, quitting: GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown: canceled",
            "ERROR: failed to initialize remote desktop session: CreateSession failed",
            "ERROR: failed to initialize remote desktop session: CreateSession canceled",
            "ERROR: failed to initialize remote desktop session: Remote desktop SelectDevices() canceled",
            "ERROR: portal remote desktop session was closed, reconnecting",
            "Remote desktop canceled",
        ] {
            assert!(!is_permission_denied(line), "{line}");
        }
    }

    pub(in crate::runtime) struct Watched {
        _directory: tempfile::TempDir,
        pub(in crate::runtime) runtime: Arc<Runtime>,
        pub(in crate::runtime) link: Arc<Link>,
        events: mpsc::Sender<engine::Event>,
        _remote: Session,
    }
    impl Watched {
        /// A running session whose network task ends like the real one.
        pub(in crate::runtime) async fn new(role: &str, wayland: bool) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let runtime = fixture(directory.path(), role);
            if wayland {
                std::fs::create_dir_all(&runtime.platform.resources).unwrap();
                std::fs::write(runtime.platform.resources.join("wayland-session"), "").unwrap();
            }
            let (remote, _) = attach_with_requests(&runtime).await;
            let link = runtime.link.lock().await.clone().unwrap();
            let cancel = CancellationToken::new();
            let (rt, stopped) = (runtime.clone(), cancel.clone());
            let network = tokio::spawn(async move {
                stopped.cancelled().await;
                rt.log("error", "连接 127.0.0.1（test）结束：共享已停止")
                    .await;
            });
            *runtime.network.lock().await = Some((cancel, network));
            let (events, rx) = mpsc::channel(64);
            runtime.watch_engine_events(
                &link,
                rx,
                mpsc::channel(1).0,
                CancellationToken::new(),
                engine_session::EngineSide {
                    peer_fingerprint: "a".repeat(64),
                    host: role == "host",
                    local_device_id: runtime.snapshot().await.device_id,
                },
            );
            Self {
                _directory: directory,
                runtime,
                link,
                events,
                _remote: remote,
            }
        }
        pub(in crate::runtime) async fn send(&self, event: engine::Event) {
            self.events.send(event).await.unwrap();
        }
        /// The watcher ends once it has handled an engine that is gone.
        pub(in crate::runtime) async fn finished(&self) {
            tokio::time::timeout(Duration::from_secs(5), self.events.closed())
                .await
                .unwrap();
        }
    }
    pub(in crate::runtime) fn output(line: &str) -> engine::Event {
        engine::Event::Output(line.into())
    }
    pub(in crate::runtime) fn exited() -> engine::Event {
        engine::Event::Exited("exit status: 0".into())
    }

    #[tokio::test]
    async fn a_denied_permission_stops_sharing_and_keeps_the_reason() {
        // Separate tasks report the output, the closed channel and the exit.
        for order in [
            [output(DENIED), exited()],
            [exited(), output(DENIED)],
            [
                engine::Event::Ipc("observerDisconnected".into()),
                output(DENIED),
            ],
        ] {
            let w = Watched::new("client", true).await;
            for event in order {
                // The watcher may already be gone after the first one.
                let _ = w.events.send(event).await;
            }
            w.finished().await;
            let s = w.runtime.snapshot().await;
            assert!(!s.running && !s.connected);
            assert_eq!(s.last_error.as_deref(), Some(PERMISSION_DENIED));
            assert!(w.link.session.closed.is_cancelled());
            assert!(w.runtime.network.lock().await.is_none());
            assert!(!s.logs.iter().any(|log| log.message.contains("引擎已退出")));
        }
    }

    #[tokio::test]
    async fn every_other_engine_exit_still_reconnects() {
        for (role, wayland, line) in [
            ("client", true, FAILED),
            ("client", false, DENIED),
            ("host", true, DENIED),
        ] {
            let w = Watched::new(role, wayland).await;
            w.send(output(line)).await;
            w.send(exited()).await;
            tokio::time::timeout(Duration::from_secs(5), w.link.session.closed.cancelled())
                .await
                .unwrap();
            let s = w.runtime.snapshot().await;
            assert!(s.running, "{role}/{wayland}");
            assert_eq!(
                s.last_error.as_deref(),
                Some("键鼠引擎已退出：exit status: 0")
            );
            // The loop that reconnects was not cancelled.
            let network = w.runtime.network.lock().await;
            assert!(!network.as_ref().unwrap().0.is_cancelled());
        }
    }

    #[tokio::test]
    async fn the_last_error_of_an_engine_that_is_gone_is_still_logged() {
        let w = Watched::new("client", true).await;
        w.send(exited()).await;
        w.send(output(FAILED)).await;
        w.finished().await;
        let logs = w.runtime.snapshot().await.logs;
        assert!(logs.iter().any(|log| log.message == FAILED));
    }

    #[tokio::test]
    async fn a_late_denial_never_stops_sharing_that_was_started_again() {
        let w = Watched::new("client", true).await;
        let lifecycle = w.runtime.start_stop.lock().await;
        let (rt, link) = (w.runtime.clone(), w.link.clone());
        let stopping = tokio::spawn(async move { rt.stop_after_denied_permission(&link).await });
        tokio::task::yield_now().await;
        // The user's own stop and start finished first.
        w.runtime.epoch.fetch_add(2, Ordering::AcqRel);
        drop(lifecycle);
        stopping.await.unwrap();
        let s = w.runtime.snapshot().await;
        assert!(s.running && s.last_error.is_none());
    }
}
