//! Pauses input sharing on a Wayland receiver while its screen is locked or
//! off, and resumes it afterwards. The desktop allows no remote control then.
use super::*;
use crate::screen_lock::ScreenLock;

const PAUSED: &str =
    "Ubuntu 屏幕已锁定或关闭，键鼠共享已暂停；请用本机键盘唤醒或解锁，之后会自动恢复";
const RESUMING: &str = "Ubuntu 屏幕已可使用，正在恢复键鼠共享";
/// GNOME refuses remote control about 0.3 s before it reports the lock.
const LOCK_REPORT_DELAY: Duration = Duration::from_secs(1);
/// An engine that keeps failing is not checked again for every line.
const PORTAL_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The screen is only ever reported as locked in a Wayland session.
#[derive(Default)]
pub(super) struct LockPause {
    pub(super) screen: ScreenLock,
    /// The lock the user was told about, while its end is still unreported.
    announced: std::sync::Mutex<Option<u64>>,
}
impl LockPause {
    pub(super) fn locked(&self) -> bool {
        self.screen.state().locked
    }
    /// Drops a pause that ended while sharing was stopped.
    pub(super) fn forget_ended(&self) {
        if !self.locked() {
            self.announced.lock().unwrap().take();
        }
    }
    /// Whether the screen is locked, was locked after `locks` was counted, or
    /// is reported as locked in a moment.
    pub(super) async fn follows(&self, locks: u64) -> bool {
        let locked = self.screen.wait(|s| s.locked || s.locks != locks);
        tokio::time::timeout(LOCK_REPORT_DELAY, locked)
            .await
            .is_ok()
    }
}

/// Finds the engine lines that a lock causes: its portal session was closed,
/// or a new one was refused.
#[derive(Default)]
pub(super) struct PortalFailures(Option<std::time::Instant>);
impl PortalFailures {
    /// Whether `event` starts a series of failures.
    pub(super) fn begins(&mut self, event: &engine::Event) -> bool {
        let engine::Event::Output(line) = event else {
            return false;
        };
        if !line.contains("portal remote desktop session was closed")
            && !line.contains("failed to initialize remote desktop session")
        {
            return false;
        }
        let previous = self.0.replace(std::time::Instant::now());
        previous.is_none_or(|at| at.elapsed() >= PORTAL_CHECK_INTERVAL)
    }
}

impl Runtime {
    pub(super) fn start_screen_lock_watch(self: &Arc<Self>) {
        #[cfg(target_os = "linux")]
        if self.platform.wayland_session() {
            let this = self.clone();
            tokio::spawn(async move {
                let reported = AtomicBool::new(false);
                let screen = &this.lock_pause.screen;
                let following = screen.follow(|| async {
                    let mut was_read = false;
                    let result = crate::screen_lock::dbus::watch(screen, &mut was_read).await;
                    // Once until it works again: some desktops never report it.
                    if !reported.swap(!was_read, Ordering::AcqRel) || was_read {
                        let error = result.err().map(|error| format!("{error:#}"));
                        this.trace(
                            "screenLock.unavailable",
                            json!({"wasRead":was_read,"error":error}),
                        )
                        .await;
                    }
                    was_read
                });
                tokio::select! {
                    _ = this.shutdown.cancelled() => {},
                    _ = following => {},
                }
            });
        }
    }

    async fn announce_pause(&self, locks: u64) {
        let new = self.lock_pause.announced.lock().unwrap().replace(locks) != Some(locks);
        if new {
            self.log("info", PAUSED).await;
        }
    }

    /// Waits until the screen can be used and returns how often it was locked
    /// so far. Tells the user about the pause, and about its end.
    pub(super) async fn wait_unlocked(&self) -> u64 {
        let screen = &self.lock_pause.screen;
        let mut state = screen.state();
        while state.locked {
            self.announce_pause(state.locks).await;
            state = screen.wait(|s| !s.locked).await;
        }
        let announced = self.lock_pause.announced.lock().unwrap().take();
        if announced.is_some() {
            self.log("info", RESUMING).await;
        }
        state.locks
    }

    /// Runs the engine of one control session whenever the screen can be used.
    /// Only returns when the engine cannot be started or stopped.
    pub(super) async fn run_pausable_engine(
        self: &Arc<Self>,
        link: &Arc<Link>,
        peer: &Identity,
        address: std::net::IpAddr,
    ) -> Result<()> {
        loop {
            let locks = self.wait_unlocked().await;
            self.start_engine(link, peer, address).await?;
            let state = self.lock_pause.screen.wait(|s| s.locks != locks).await;
            self.announce_pause(state.locks).await;
            self.pause_engine(link).await?;
        }
    }

    /// Stops the engine but keeps the control session. The engine stays tracked
    /// until it is gone, so ending the session meanwhile still cleans it up.
    async fn pause_engine(self: &Arc<Self>, link: &Arc<Link>) -> Result<()> {
        // In its own task: an engine answers only one stop request, so one that
        // is dropped halfway, when the session ends, would make the next fail.
        let (this, session) = (self.clone(), link.clone());
        tokio::spawn(async move { this.stop_engine_of(&session).await })
            .await
            .context("停止键鼠引擎失败")??;
        self.engine_connection_changed(link, "connectionState=Disconnected")
            .await;
        let mut i = self.inner.lock().await;
        if self.current(link) {
            i.state.engine = "stopped".into();
        }
        drop(i);
        self.publish();
        Ok(())
    }

    async fn stop_engine_of(&self, link: &Link) -> Result<()> {
        let mut guard = self.engine.lock().await;
        ensure!(self.current(link), "共享会话已结束");
        if let Some(engine) = guard.as_mut() {
            let pid = engine.pid();
            engine.cancel_observers();
            engine.stop().await.context("停止键鼠引擎失败")?;
            self.trace("engine.stopped", json!({"pid":pid,"reason":"screenLocked"}))
                .await;
        }
        *guard = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::pointer_bridge::tests::{attach_with_requests, fixture};
    use super::super::remote_permission::tests::{exited, output, Watched, DENIED};
    use super::*;

    const REFUSED: &str = "[2026-12-30T10:00:00.123] ERROR: failed to initialize remote desktop session: CreateSession failed";
    const CLOSED: &str =
        "[2026-12-30T10:00:00.123] ERROR: portal remote desktop session was closed, reconnecting";

    fn provider() -> Identity {
        Identity {
            display_method: DisplayMethod::Ddc,
            output_protocol: crate::output_guard::PROTOCOL,
            file_protocol: 1,
            clipboard_file_protocol: crate::clipboard_files::PROTOCOL,
            lock_control: false,
            app_version: env!("CARGO_PKG_VERSION").into(),
            id: uuid::Uuid::new_v4(),
            name: "Provider".into(),
            platform: "darwin".into(),
            fingerprint: "b".repeat(64),
            role: "host".into(),
            local_input: 1,
            peer_input: 17,
            shortcut: PEER_SHORTCUT.into(),
            modifier_mapping: ModifierMapping::Original,
            clipboard: true,
            clipboard_megabytes: 1,
            deskflow_port: 24800,
            layout_version: 1,
            layout_side: "left".into(),
            cross_screen_video: "manual".into(),
            retained_display: true,
        }
    }

    /// A Wayland receiver whose engine starts without a process.
    async fn receiver(directory: &std::path::Path) -> Arc<Runtime> {
        let runtime = fixture(directory, "client");
        std::fs::create_dir_all(&runtime.platform.resources).unwrap();
        std::fs::write(runtime.platform.resources.join("wayland-session"), "").unwrap();
        engine::identity(directory).unwrap();
        let binary = directory.join("test-engine");
        std::fs::write(&binary, "").unwrap();
        {
            let mut i = runtime.inner.lock().await;
            let c = &mut i.state.config;
            c.deskflow_path = binary.to_string_lossy().into();
            c.display_id = "monitor".into();
            c.local_input = Some(17);
            c.peer_input = Some(1);
            c.retained_display_id = String::new();
        }
        runtime
    }

    async fn until(what: &str, mut reached: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !reached().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    async fn engine_runs(runtime: &Runtime) -> bool {
        runtime.engine.lock().await.is_some()
    }

    /// How often the pause and the resume were reported.
    async fn reports(runtime: &Runtime) -> (usize, usize) {
        let logs = runtime.snapshot().await.logs;
        let count = |text: &str| logs.iter().filter(|log| log.message == text).count();
        (count(PAUSED), count(RESUMING))
    }

    #[tokio::test]
    async fn a_lock_stops_only_the_engine_and_the_unlock_starts_it_again() {
        for locked_first in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let rt = receiver(directory.path()).await;
            let (_remote, _) = attach_with_requests(&rt).await;
            let link = rt.link.lock().await.clone().unwrap();
            rt.lock_pause.screen.set(locked_first);
            let (this, session) = (rt.clone(), link.clone());
            let task = tokio::spawn(async move {
                this.run_pausable_engine(&session, &provider(), session.address)
                    .await
                    .unwrap()
            });
            if !locked_first {
                until("first start", async || engine_runs(&rt).await).await;
                assert_eq!(reports(&rt).await, (0, 0));
                rt.lock_pause.screen.set(true);
                until("engine stopped", async || {
                    rt.snapshot().await.engine == "stopped"
                })
                .await;
            }
            until("pause reported", async || reports(&rt).await.0 == 1).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!engine_runs(&rt).await && rt.current(&link));

            rt.lock_pause.screen.set(false);
            until("started again", async || engine_runs(&rt).await).await;
            assert!(rt.current(&link) && !task.is_finished());
            assert_eq!(reports(&rt).await, (1, 1));
            assert!(rt.snapshot().await.last_error.is_none());
            task.abort();
        }
    }

    #[tokio::test]
    async fn sharing_stops_cleanly_while_a_pause_is_stopping_the_engine() {
        let directory = tempfile::tempdir().unwrap();
        let rt = receiver(directory.path()).await;
        let (_remote, _) = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        *rt.engine.lock().await = Some(engine::Engine::test_stopping_after(
            engine::ProviderEdges::default(),
            Some(Duration::from_millis(300)),
        ));
        // The session ends once the engine was asked to stop, but still runs.
        let pausing = tokio::time::timeout(Duration::from_millis(50), rt.pause_engine(&link));
        assert!(pausing.await.is_err());
        rt.stop().await.unwrap();
        assert!(!engine_runs(&rt).await);
    }

    #[tokio::test]
    async fn a_lock_right_before_the_start_keeps_the_engine_off() {
        let directory = tempfile::tempdir().unwrap();
        let rt = receiver(directory.path()).await;
        let (_remote, _) = attach_with_requests(&rt).await;
        let link = rt.link.lock().await.clone().unwrap();
        rt.lock_pause.screen.set(true);
        rt.start_engine(&link, &provider(), link.address)
            .await
            .unwrap();
        assert!(!engine_runs(&rt).await);
    }

    #[tokio::test]
    async fn an_engine_that_fails_just_before_the_lock_is_reported_is_no_failure() {
        for events in [
            vec![output(CLOSED), output(REFUSED)],
            vec![output(REFUSED), exited()],
            vec![exited()],
            // The lock closed the permission dialog, not the user.
            vec![output(DENIED), exited()],
        ] {
            let w = Watched::new("client", true).await;
            for event in events {
                w.send(event).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            w.runtime.lock_pause.screen.set(true);
            // Even a lock that is over again was the reason.
            w.runtime.lock_pause.screen.set(false);
            w.finished().await;
            let s = w.runtime.snapshot().await;
            assert!(s.running && s.logs.is_empty() && s.last_error.is_none());
            assert!(w.runtime.current(&w.link));
        }
    }

    #[tokio::test]
    async fn a_refused_session_without_a_lock_is_still_reported() {
        let w = Watched::new("client", true).await;
        w.send(output(REFUSED)).await;
        until("reported", async || {
            w.runtime.snapshot().await.last_error.as_deref() == Some(REFUSED)
        })
        .await;
    }

    #[tokio::test]
    async fn a_locked_receiver_connects_only_after_the_unlock_and_can_be_stopped() {
        for unlock in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let rt = receiver(directory.path()).await;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            {
                let mut i = rt.inner.lock().await;
                i.state.config.peer_address = "127.0.0.1".into();
                i.state.config.control_port = listener.local_addr().unwrap().port();
            }
            rt.active_session.store(0, Ordering::Release);
            rt.lock_pause.screen.set(true);
            let cancel = CancellationToken::new();
            let epoch = rt.epoch.load(Ordering::Acquire);
            let task = tokio::spawn(rt.clone().client_loop(epoch, cancel.clone()));
            *rt.network.lock().await = Some((cancel, task));

            let early = tokio::time::timeout(Duration::from_millis(1500), listener.accept()).await;
            assert!(early.is_err(), "connected while locked");
            assert_eq!(reports(&rt).await, (1, 0));
            if unlock {
                rt.lock_pause.screen.set(false);
                tokio::time::timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(reports(&rt).await, (1, 1));
            }
            tokio::time::timeout(Duration::from_secs(5), rt.stop())
                .await
                .expect("stopping hangs")
                .unwrap();
            assert!(!rt.snapshot().await.running && !engine_runs(&rt).await);
            assert!(rt.network.lock().await.is_none());
        }
    }

    #[tokio::test]
    async fn every_lock_is_reported_once() {
        let directory = tempfile::tempdir().unwrap();
        let rt = receiver(directory.path()).await;
        let pause = &rt.lock_pause;
        pause.screen.set(true);
        for _ in 0..3 {
            // The session, the reconnect and a restart all wait on this.
            pause.forget_ended();
            let waiting = tokio::time::timeout(Duration::from_millis(20), rt.wait_unlocked());
            assert!(waiting.await.is_err());
        }
        assert_eq!(reports(&rt).await, (1, 0));
        // Unlocked while sharing was stopped: a later start reports nothing.
        pause.screen.set(false);
        pause.forget_ended();
        rt.wait_unlocked().await;
        assert_eq!(reports(&rt).await, (1, 0));
        pause.screen.set(true);
        let waiting = tokio::time::timeout(Duration::from_millis(20), rt.wait_unlocked());
        assert!(waiting.await.is_err());
        pause.screen.set(false);
        rt.wait_unlocked().await;
        assert_eq!(reports(&rt).await, (2, 1));
    }
}
