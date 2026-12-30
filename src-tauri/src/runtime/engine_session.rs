use super::*;

pub(super) fn windows_provider_edges(s: &Snapshot) -> engine::ProviderEdges {
    if s.config.role != "host"
        || s.config.cross_screen_video != "manual"
        || s.config.layout_side == "off"
        || s.display_status == "uncertain"
    {
        return engine::ProviderEdges::default();
    }
    let Some(peer) = s.peer.as_ref() else {
        return engine::ProviderEdges::default();
    };
    let host_retained = !s.config.retained_display_id.is_empty();
    let display = s.display_device_id.as_deref();
    engine::ProviderEdges {
        outgoing: host_retained && !peer.retained_display && display == Some(peer.id.as_str()),
        incoming: !host_retained && peer.retained_display && display == Some(s.device_id.as_str()),
    }
}

/// The peer while it has the input and a screen the user can see. Restarting
/// the engine takes the input away, so it has to go back there afterwards.
fn visible_peer_owner(s: &Snapshot) -> Option<String> {
    let peer = s.peer.as_ref()?;
    let visible = peer.retained_display || s.display_device_id.as_ref() == Some(&peer.id);
    (visible && s.active_device_id.as_ref() == Some(&peer.id)).then(|| peer.id.clone())
}

/// What the engine's reports are checked against.
pub(super) struct EngineSide {
    pub(super) peer_fingerprint: String,
    pub(super) host: bool,
    pub(super) local_device_id: String,
}

impl Runtime {
    pub(super) async fn engine_provider_edges(&self) -> engine::ProviderEdges {
        self.engine
            .lock()
            .await
            .as_ref()
            .map(Engine::provider_edges)
            .unwrap_or_default()
    }

    pub(super) async fn start_engine(
        self: &Arc<Self>,
        link: &Arc<Link>,
        peer: &Identity,
        address: std::net::IpAddr,
    ) -> Result<()> {
        let _lifecycle = self.start_stop.lock().await;
        let mut guard = self.engine.lock().await;
        ensure!(self.current(link), "共享会话已结束");
        ensure!(guard.is_none(), "上一份引擎尚未退出");
        // Locked while waiting for the locks above; the unlock starts it.
        if self.lock_pause.locked() {
            return Ok(());
        }
        let open_edges = if cfg!(any(windows, target_os = "macos")) {
            windows_provider_edges(&self.snapshot().await)
        } else {
            engine::ProviderEdges::default()
        };
        self.spawn_engine_locked(&mut guard, link, peer, address, open_edges)
            .await
    }

    /// Reconcile the Windows provider's static outgoing/incoming edges when
    /// the shared display source changes in manual mode. Official Windows
    /// deskflow-core has no SIGHUP hot-reload, so changing server.conf
    /// restarts only the owned engine while keeping the encrypted control
    /// session alive.
    ///
    /// Lock order: may be called under `commands` / `effects`; never acquires
    /// `start_stop` so concurrent `stop()` cannot deadlock.
    pub(super) fn sync_windows_provider_edge<'a>(
        self: &'a Arc<Self>,
        link: &'a Arc<Link>,
        restore_owner: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        self.reconfigure_provider_edge(link, restore_owner, "error")
    }

    /// The same for a picture that moved outside a requested switch. Waits for
    /// a running one, which must not lose its engine. The picture is already
    /// where it belongs, so a failure here is not reported as an error.
    pub(super) async fn align_provider_edge(self: &Arc<Self>) {
        let Some(link) = self.link.lock().await.clone() else {
            return;
        };
        let _command = tokio::select! {
            biased;
            _ = link.session.closed.cancelled() => return,
            command = self.commands.lock() => command,
        };
        self.align_provider_edge_locked(&link).await;
    }

    /// Called with `commands` locked.
    pub(super) async fn align_provider_edge_locked(self: &Arc<Self>, link: &Arc<Link>) {
        // An emergency return does this itself once it is over.
        if self.switch_protection.emergency() {
            return;
        }
        let owner = visible_peer_owner(&self.snapshot().await);
        self.reconfigure_provider_edge(link, owner.as_deref(), "info")
            .await;
    }

    fn reconfigure_provider_edge<'a>(
        self: &'a Arc<Self>,
        link: &'a Arc<Link>,
        restore_owner: Option<&'a str>,
        failure_level: &'static str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if !cfg!(any(windows, target_os = "macos")) || !self.current(link) {
                return;
            }
            let state = self.snapshot().await;
            let desired = windows_provider_edges(&state);
            let input_was_away = state
                .active_device_id
                .as_ref()
                .is_some_and(|id| id != &state.device_id);
            let reconfigured = {
                let mut guard = self.engine.lock().await;
                if !self.current(link) {
                    return;
                }
                let Some(current) = guard.as_ref() else {
                    return;
                };
                let previous = current.provider_edges();
                if previous == desired {
                    return;
                }
                let Some(peer) = link.peer.borrow().clone() else {
                    return;
                };
                self.trace(
                    "engine.edgeReconfigureStarted",
                    json!({
                        "session":link.id,
                        "previous":{"outgoing":previous.outgoing,"incoming":previous.incoming},
                        "desired":{"outgoing":desired.outgoing,"incoming":desired.incoming},
                    }),
                )
                .await;
                let mut old = guard.take().unwrap();
                let old_pid = old.pid();
                old.cancel_observers();
                if let Err(error) = old.stop().await {
                    *guard = Some(old);
                    self.log(
                        failure_level,
                        &format!("更新跨屏边缘时停止引擎失败：{error:#}"),
                    )
                    .await;
                    link.session.close();
                    return;
                }
                self.trace(
                    "engine.stopped",
                    json!({"pid":old_pid,"reason":"edgeReconfigured"}),
                )
                .await;
                if !self.current(link) {
                    return;
                }
                // The new engine has the input on this computer, so it must not
                // start locked, unless the input goes back below.
                if input_was_away && restore_owner.is_none() {
                    self.edge_lock.input_returned();
                }
                match self
                    .spawn_engine_locked(&mut guard, link, &peer, link.address, desired)
                    .await
                {
                    Ok(()) => true,
                    Err(error) => {
                        self.log(
                            failure_level,
                            &format!("更新跨屏边缘时重启引擎失败：{error:#}"),
                        )
                        .await;
                        link.session.close();
                        false
                    }
                }
            };
            if !reconfigured {
                return;
            }
            let Some(target) = restore_owner else {
                return;
            };
            let mut updates = self.updates.subscribe();
            let ready = tokio::select! {
                biased;
                _ = link.session.closed.cancelled() => false,
                result = tokio::time::timeout(
                    Duration::from_secs(5),
                    updates.wait_for(|state| state.engine == "ready"),
                ) => result.is_ok_and(|wait| wait.is_ok()),
            };
            if !ready || !self.current(link) {
                if input_was_away {
                    self.input_returned();
                }
                self.trace(
                    "engine.edgeOwnerRestoreSkipped",
                    json!({"session":link.id,"target":target,"ready":ready}),
                )
                .await;
                return;
            }
            if self.snapshot().await.active_device_id.as_deref() == Some(target) {
                return;
            }
            let restored = self.inject_wait(link, target).await;
            if restored.is_err() && input_was_away {
                self.input_returned();
            }
            self.trace(
                "engine.edgeOwnerRestored",
                json!({
                    "session":link.id,
                    "target":target,
                    "ok":restored.is_ok(),
                    "error":restored.as_ref().err().map(|e|format!("{e:#}")),
                }),
            )
            .await;
        })
    }

    async fn spawn_engine_locked(
        self: &Arc<Self>,
        guard: &mut Option<Engine>,
        link: &Arc<Link>,
        peer: &Identity,
        address: std::net::IpAddr,
        open_edges: engine::ProviderEdges,
    ) -> Result<()> {
        ensure!(self.current(link), "共享会话已结束");
        ensure!(guard.is_none(), "上一份引擎尚未退出");
        let (mut c, dir, id) = {
            let i = self.inner.lock().await;
            (
                i.state.config.clone(),
                i.store.directory.clone(),
                i.state.device_id.clone(),
            )
        };
        if c.role == "client" {
            c.modifier_mapping = peer.modifier_mapping;
            c.clipboard = peer.clipboard;
            c.clipboard_megabytes = peer.clipboard_megabytes;
            c.deskflow_port = peer.deskflow_port;
            c.layout_side = peer.layout_side.clone();
            c.cross_screen_video = peer.cross_screen_video.clone();
        }
        self.update_receiver_route(&self.snapshot().await)?;
        let edge_locked = self.edge_lock_for_launch().await;
        let settings = engine::prepare_with_edges(
            &c,
            &id,
            peer,
            &dir,
            &address.to_string(),
            open_edges,
            edge_locked,
        )?;
        let binary = self.binary(&c)?;
        let (tx, rx) = mpsc::channel(64);
        let (transitions, mut changes) = mpsc::channel(32);
        let starting_at = std::time::Instant::now();
        let launch_mode = if cfg!(windows) && c.windows_secure_input && c.role == "client" {
            "windowsService"
        } else {
            "userProcess"
        };
        self.trace(
            "engine.startRequested",
            json!({
                "launchMode":launch_mode,
                "session":link.id,
                "peerEdgeOpen":open_edges.outgoing,
                "hostEdgeOpen":open_edges.incoming,
            }),
        )
        .await;
        #[cfg(windows)]
        let mut engine = if c.windows_secure_input && c.role == "client" {
            ensure!(c.deskflow_path.is_empty(), "安全桌面模式仅支持内置引擎");
            engine::assert_no_running_engine(&dir).await?;
            crate::windows_service::start(
                crate::windows_service::Launch {
                    protocol: crate::windows_service::PROTOCOL,
                    version: env!("CARGO_PKG_VERSION").into(),
                    local: uuid::Uuid::parse_str(&id)?,
                    host: peer.id,
                    address,
                    port: c.deskflow_port,
                    certificate: std::fs::read_to_string(dir.join("identity.pem"))?,
                    fingerprint: peer.fingerprint.clone(),
                    swap_modifiers: c.modifier_mapping.swaps_between(&peer.platform, "win32"),
                },
                tx,
            )
            .await?
        } else {
            Engine::start(binary.clone(), &c, &settings, &dir, tx).await?
        };
        #[cfg(not(windows))]
        let mut engine = Engine::start(binary.clone(), &c, &settings, &dir, tx).await?;
        engine.set_provider_edges(open_edges);
        let observers = engine.observer_token();
        if !self.current(link) {
            engine.cancel_observers();
            let _ = engine.stop().await;
            bail!("共享会话已结束");
        }
        self.trace("engine.started", json!({"pid":engine.pid(),"guardianPid":engine.guardian_pid(),"parentPid":std::process::id(),"binary":binary,"launchMode":launch_mode,"peerEdgeOpen":open_edges.outgoing,"hostEdgeOpen":open_edges.incoming,"startupElapsedMs":starting_at.elapsed().as_millis(),"session":link.id,"version":env!("CARGO_PKG_VERSION")})).await;
        *guard = Some(engine);
        {
            let mut i = self.inner.lock().await;
            if self.current(link) {
                i.state.engine = "starting".into();
            }
        }
        self.publish();
        let this = self.clone();
        let context = link.clone();
        let change_cancel = observers.clone();
        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = change_cancel.cancelled() => break,
                    next = changes.recv() => next,
                };
                let Some((generation, received, change)) = next else {
                    break;
                };
                if !this.current(&context) || change_cancel.is_cancelled() {
                    break;
                }
                this.observe_engine_transition_at(&context, change, received, generation)
                    .await;
            }
        });
        self.watch_engine_events(
            link,
            rx,
            transitions,
            observers.clone(),
            EngineSide {
                peer_fingerprint: peer.fingerprint.clone(),
                host: c.role == "host",
                local_device_id: id.clone(),
            },
        );
        let this = self.clone();
        let context = link.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = observers.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(25)) => {}
            }
            if this.current(&context)
                && !observers.is_cancelled()
                && this.snapshot().await.engine != "ready"
            {
                this.log("error", "引擎连接超时，请检查两端权限、端口和诊断日志")
                    .await;
                context.session.close();
            }
        });
        Ok(())
    }
    /// Acts on what the engine reports until it ends or its session does.
    pub(super) fn watch_engine_events(
        self: &Arc<Self>,
        link: &Arc<Link>,
        mut rx: mpsc::Receiver<engine::Event>,
        transitions: mpsc::Sender<(u64, std::time::Instant, Transition)>,
        event_cancel: CancellationToken,
        side: EngineSide,
    ) {
        let EngineSide {
            peer_fingerprint: expected,
            host,
            local_device_id,
        } = side;
        let this = self.clone();
        let context = link.clone();
        let asks_permission = !host && self.platform.wayland_session();
        let locks = self.lock_pause.screen.state().locks;
        let mut portal_failures = lock_pause::PortalFailures::default();
        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = event_cancel.cancelled() => break,
                    next = rx.recv() => next,
                };
                let Some(event) = next else {
                    break;
                };
                if !this.current(&context) || event_cancel.is_cancelled() {
                    break;
                }
                if asks_permission {
                    let ended = match &event {
                        engine::Event::Ipc(line) => line == "observerDisconnected",
                        engine::Event::Exited(_) => true,
                        _ => false,
                    };
                    let mut skipped = Vec::new();
                    let denied = remote_permission::reports_denial(&event)
                        || ended && remote_permission::denial_follows(&mut rx, &mut skipped).await;
                    if denied || ended || portal_failures.begins(&event) {
                        // A lock ends the permission too. The session's own task
                        // then stops this engine and starts one after the unlock.
                        let locked = tokio::select! {
                            biased;
                            _ = event_cancel.cancelled() => break,
                            locked = this.lock_pause.follows(locks) => locked,
                        };
                        if locked || !this.current(&context) {
                            break;
                        }
                    }
                    if denied {
                        this.stop_after_denied_permission(&context).await;
                        break;
                    }
                    for line in skipped.iter().filter(|line| is_error_line(line)) {
                        this.diagnostic_line(line).await;
                    }
                }
                match event {
                    engine::Event::EmergencyReturn => {
                        this.emergency_return(&context).await;
                    }
                    engine::Event::EdgeLockPressed(id) => {
                        // The peer's ID is the release; it only re-arms the engine.
                        if host && id == local_device_id {
                            let runtime = this.clone();
                            tokio::spawn(async move {
                                runtime
                                    .press_edge_lock(edge_lock::HotkeySource::Engine)
                                    .await;
                            });
                        }
                    }
                    engine::Event::Ipc(line) => {
                        if line == "observerDisconnected" {
                            this.log("error", "引擎状态通道已断开，已停止本次共享")
                                .await;
                            context.session.close();
                            break;
                        }
                        if let Some(actual) = line.strip_prefix("peerFingerprint=") {
                            if actual.replace(':', "").to_lowercase() != expected {
                                this.log("error", "引擎连接证书与配对身份不一致，已停止共享")
                                    .await;
                                context.session.close();
                                break;
                            }
                        }
                        if line.starts_with("connectionState=") || line.starts_with("retryIn=") {
                            this.engine_connection_changed(&context, &line).await;
                        }
                        this.trace("engine.ipc", json!({"line":line})).await;
                    }
                    engine::Event::Output(line) => {
                        let lower = line.to_lowercase();
                        // Keep input-capture lifecycle evidence without logging
                        // ordinary keystrokes or publishing every engine line.
                        if lower.contains("quartz event tap")
                            || lower.contains("hotkey")
                            || lower.contains("info: ddc receiver ")
                        {
                            this.trace("engine.inputDiagnostic", json!({"line":line}))
                                .await;
                        }
                        if lower.contains("fingerprint does not match")
                            || lower.contains("failed to verify") && lower.contains("fingerprint")
                        {
                            this.log("error", "引擎证书校验失败，已停止共享").await;
                            context.session.close();
                            break;
                        }
                        if engine::is_input_entry(&line) {
                            let sequence = context.input_entries.fetch_add(1, Ordering::AcqRel) + 1;
                            let s = this.snapshot().await;
                            let cursor_now = pointer::cursor().ok();
                            let receiver_panel = this.receiver_visible_panel(&s).cloned();
                            this.trace(
                                "input.entryObserved",
                                json!({
                                    "session": context.id,
                                    "sequence": sequence,
                                    "role": s.config.role,
                                    "cursor": cursor_now,
                                    "display": s.display_device_id,
                                    "displayStatus": s.display_status,
                                    "layout": s.session_layout,
                                    "retainedDisplayId": s.config.retained_display_id,
                                    "receiverVisiblePanel": receiver_panel.as_ref().map(|p| json!({"id": p.id, "bounds": p.bounds})),
                                    "displays": s.cursor_displays.iter().map(|p| json!({"id": p.id, "internal": p.internal, "bounds": p.bounds})).collect::<Vec<_>>(),
                                }),
                            )
                            .await;
                            let sample_rt = this.clone();
                            let sample_ctx = context.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                                if !sample_rt.current(&sample_ctx) {
                                    return;
                                }
                                let at_25ms = pointer::cursor().ok();
                                tokio::time::sleep(Duration::from_millis(55)).await;
                                if !sample_rt.current(&sample_ctx) {
                                    return;
                                }
                                let at_80ms = pointer::cursor().ok();
                                sample_rt
                                    .trace(
                                        "input.entrySettled",
                                        json!({
                                            "session": sample_ctx.id,
                                            "sequence": sequence,
                                            "at0ms": cursor_now,
                                            "at25ms": at_25ms,
                                            "at80ms": at_80ms,
                                        }),
                                    )
                                    .await;
                            });
                            this.spawn_clipboard_local_entry(&context);
                        }
                        if host {
                            this.observe_edge_lock(&line).await;
                            if engine::is_game_mode_press(&line) {
                                let runtime = this.clone();
                                tokio::spawn(async move { runtime.press_game_mode().await });
                            }
                            let returned = |change: &Transition| {
                                change.to == local_device_id && change.from != local_device_id
                            };
                            if let Some(change) = parse_engine_transition(&line, "jump") {
                                if returned(&change) {
                                    this.input_returned();
                                }
                                if change.to == local_device_id {
                                    this.spawn_clipboard_local_entry(&context);
                                }
                                this.engine_forced_return(&context, change).await;
                            }
                            if let Some(change) = parse_transition(&line) {
                                if returned(&change) {
                                    this.input_returned();
                                }
                                if change.to == local_device_id {
                                    this.spawn_clipboard_local_entry(&context);
                                }
                                let _ = this.observed.send((context.id, change.clone()));
                                if transitions
                                    .try_send((
                                        context.input_generation.load(Ordering::Acquire),
                                        std::time::Instant::now(),
                                        change,
                                    ))
                                    .is_err()
                                {
                                    context.session.close();
                                    break;
                                }
                            }
                        }
                        if engine::is_transport_diagnostic(&line) {
                            this.trace(
                                "engine.transport",
                                json!({"session":context.id,"line":line}),
                            )
                            .await;
                        }
                        if is_error_line(&line) {
                            this.diagnostic_line(&line).await;
                        }
                    }
                    engine::Event::Exited(reason) => {
                        {
                            let mut i = this.inner.lock().await;
                            if this.current(&context) {
                                i.state.engine = "error".into();
                            }
                        }
                        this.log("error", &format!("键鼠引擎已退出：{reason}"))
                            .await;
                        context.session.close();
                        break;
                    }
                }
            }
        });
    }
    pub(super) async fn diagnostic_line(&self, line: &str) {
        let mut i = self.inner.lock().await;
        let now = std::time::Instant::now();
        if let Some(last) = &mut i.diagnostic_line {
            let repeats = without_timestamp(&last.line) == without_timestamp(line)
                && now.duration_since(last.seen) < Duration::from_secs(5);
            if repeats {
                last.count += 1;
                last.seen = now;
                if now.duration_since(last.recorded) < REPEAT_RECORD_INTERVAL {
                    return;
                }
                last.recorded = now;
            }
            let summary = (last.count > 1).then(|| json!({"line":last.line,"count":last.count}));
            if let Some(summary) = summary {
                let _ = i.diagnostics.record("engine.repeated", summary);
            }
            if repeats {
                return;
            }
        }
        i.diagnostic_line = Some(RepeatedLine {
            line: line.into(),
            count: 1,
            seen: now,
            recorded: now,
        });
        drop(i);
        self.log("error", line).await;
    }
}

/// How often the diagnostics file notes that an engine error still repeats.
const REPEAT_RECORD_INTERVAL: Duration = Duration::from_secs(60);

/// The engine error logged last, which is not logged again while it repeats.
pub(super) struct RepeatedLine {
    line: String,
    count: u64,
    seen: std::time::Instant,
    recorded: std::time::Instant,
}

fn is_error_line(line: &str) -> bool {
    let lower = line.to_lowercase();
    (lower.contains("failed")
        || lower.contains("cannot")
        || lower.contains("error")
        || engine::is_socket_failure(line))
        && !lower.contains("screenbridge-probe")
}

/// An engine line without its leading `[2026-12-30T10:00:00.123]`, which
/// differs even when the engine repeats itself.
fn without_timestamp(line: &str) -> &str {
    line.strip_prefix('[')
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .and_then(|rest| rest.split_once("] "))
        .map_or(line, |(_, message)| message)
}

#[cfg(test)]
mod edge_policy_tests {
    use super::*;

    #[tokio::test]
    async fn repeated_engine_errors_with_new_timestamps_are_logged_once() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::pointer_bridge::tests::fixture(dir.path(), "client");
        let line = |second: u32, message: &str| {
            format!("[2026-12-30T10:00:0{second}.12{second}] ERROR: {message}")
        };
        for second in 0..4 {
            rt.diagnostic_line(&line(second, "CreateSession failed"))
                .await;
        }
        rt.diagnostic_line(&line(4, "cannot open clipboard")).await;

        let logs = rt.snapshot().await.logs;
        let count = |text: &str| logs.iter().filter(|l| l.message.contains(text)).count();
        assert_eq!(count("CreateSession failed"), 1);
        assert_eq!(count(&line(0, "CreateSession failed")), 1);
        assert_eq!(count("cannot open clipboard"), 1);
    }

    #[tokio::test]
    async fn an_engine_error_that_goes_on_after_a_restart_is_shown_again() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::pointer_bridge::tests::fixture(dir.path(), "client");
        rt.diagnostic_line("ERROR: a").await;
        rt.inner.lock().await.begin_run(false);
        assert!(rt.snapshot().await.last_error.is_none());
        rt.diagnostic_line("ERROR: a").await;
        assert_eq!(rt.snapshot().await.last_error.as_deref(), Some("ERROR: a"));
    }

    fn repeats_recorded(directory: &std::path::Path) -> usize {
        std::fs::read_to_string(directory.join("logs/deskflow-ddc.jsonl"))
            .unwrap()
            .matches("engine.repeated")
            .count()
    }

    #[tokio::test]
    async fn a_long_series_of_one_error_is_noted_in_the_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::pointer_bridge::tests::fixture(dir.path(), "client");
        for _ in 0..2 {
            rt.diagnostic_line("ERROR: a").await;
        }
        assert_eq!(repeats_recorded(dir.path()), 0);
        {
            let mut i = rt.inner.lock().await;
            let recorded = &mut i.diagnostic_line.as_mut().unwrap().recorded;
            *recorded = recorded.checked_sub(REPEAT_RECORD_INTERVAL).unwrap();
        }
        for _ in 0..2 {
            rt.diagnostic_line("ERROR: a").await;
        }
        assert_eq!(repeats_recorded(dir.path()), 1);
        assert_eq!(rt.snapshot().await.logs.len(), 1);
    }

    #[test]
    fn only_a_leading_timestamp_is_ignored() {
        assert_eq!(
            without_timestamp("[2026-12-30T10:00:00] ERROR: a"),
            "ERROR: a"
        );
        assert_eq!(without_timestamp("[tls] failed"), "[tls] failed");
        assert_eq!(without_timestamp("failed [1] a"), "failed [1] a");
    }

    #[tokio::test]
    async fn input_goes_back_only_to_a_peer_the_user_can_see() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::pointer_bridge::tests::fixture(dir.path(), "host");
        let mut s = rt.snapshot().await;
        for (on_peer, retained, shown) in [
            (true, true, false),
            (true, false, true),
            (true, false, false),
            (false, true, true),
        ] {
            s.peer = Some(Peer {
                id: "receiver".into(),
                name: "Windows".into(),
                platform: "win32".into(),
                fingerprint: "a".repeat(64),
                file_transfer: false,
                lock_control: false,
                input_configured: true,
                retained_display: retained,
                modifier_mapping: ModifierMapping::Original,
            });
            let place = |there: bool| if there { "receiver" } else { &*s.device_id };
            let (active, display) = (place(on_peer).to_owned(), place(shown).to_owned());
            s.active_device_id = Some(active);
            s.display_device_id = Some(display);
            assert_eq!(
                visible_peer_owner(&s).is_some(),
                on_peer && (retained || shown),
                "{on_peer}/{retained}/{shown}"
            );
        }
    }

    #[test]
    fn windows_peer_edge_policy_requires_visible_shared_peer_and_retained_host() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::pointer_bridge::tests::fixture(dir.path(), "host");
        let base = rt.inner.try_lock().unwrap().state.clone();
        let local = base.device_id.clone();
        let peer_id = uuid::Uuid::new_v4().to_string();
        for role in ["host", "client"] {
            for mode in ["manual", "follow"] {
                for side in ["off", "left", "right", "top", "bottom"] {
                    for host_retained in ["", "win-monitor-1"] {
                        for peer_retained in [false, true] {
                            for (display, status) in [
                                (None, "uninitialized"),
                                (Some(local.as_str()), "commanded"),
                                (Some(local.as_str()), "uncertain"),
                                (Some(peer_id.as_str()), "commanded"),
                                (Some(peer_id.as_str()), "uncertain"),
                            ] {
                                let mut s = base.clone();
                                s.config.role = role.into();
                                s.config.cross_screen_video = mode.into();
                                s.config.layout_side = side.into();
                                s.config.retained_display_id = host_retained.into();
                                s.display_device_id = display.map(Into::into);
                                s.display_status = status.into();
                                s.peer = Some(Peer {
                                    id: peer_id.clone(),
                                    name: "Mac".into(),
                                    platform: "darwin".into(),
                                    fingerprint: "a".repeat(64),
                                    file_transfer: false,
                                    lock_control: false,
                                    input_configured: true,
                                    retained_display: peer_retained,
                                    modifier_mapping: ModifierMapping::Original,
                                });
                                let eligible = role == "host"
                                    && mode == "manual"
                                    && side != "off"
                                    && status != "uncertain";
                                let expected = engine::ProviderEdges {
                                    outgoing: eligible
                                        && !host_retained.is_empty()
                                        && !peer_retained
                                        && display == Some(peer_id.as_str()),
                                    incoming: eligible
                                        && host_retained.is_empty()
                                        && peer_retained
                                        && display == Some(local.as_str()),
                                };
                                assert_eq!(
                                    windows_provider_edges(&s),
                                    expected,
                                    "{role}/{mode}/{side}/{host_retained}/{peer_retained}/{display:?}/{status}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn explicit_switches_round_trip_in_every_mode_and_stop_with_the_session() {
        for mode in ["manual", "follow"] {
            let directory = tempfile::tempdir().unwrap();
            let runtime = super::super::pointer_bridge::tests::fixture(directory.path(), "host");
            let local = runtime.snapshot().await.device_id;
            {
                let mut i = runtime.inner.lock().await;
                i.state.engine = "ready".into();
                i.state.session_layout = Some(Layout {
                    host_side: "left".into(),
                    video: mode.into(),
                });
                i.state.config.cross_screen_video = mode.into();
                i.state.config.display_id = "external".into();
                i.state.config.local_input = Some(3);
                i.state.config.peer_input = Some(1);
                i.state.active_device_id = Some(local.clone());
                i.state.display_device_id = Some(local.clone());
                i.state.peer = Some(Peer {
                    id: "receiver".into(),
                    name: "Receiver".into(),
                    platform: "darwin".into(),
                    fingerprint: "a".repeat(64),
                    file_transfer: false,
                    lock_control: false,
                    input_configured: true,
                    retained_display: true,
                    modifier_mapping: ModifierMapping::Common,
                });
            }
            let native = runtime.platform.resources.join("native/bin");
            std::fs::create_dir_all(&native).unwrap();
            let input = native.join("mac-hotkey");
            let ddc = runtime.platform.mac_ddc_helper();
            for (file, script) in [
                (&input, "#!/bin/sh\ncase \"$1\" in host|peer) echo \"$1\" >> \"$0.calls\"; echo sent ;; *) exit 9 ;; esac\n"),
                (&ddc, "#!/bin/sh\ntest \"$3\" = set || exit 9\necho \"$5\" >> \"$0.calls\"\n"),
            ] {
                std::fs::write(file, script).unwrap();
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let (remote, mut requests) =
                super::super::pointer_bridge::tests::attach_with_requests(&runtime).await;
            let link = runtime.link.lock().await.clone().unwrap();
            let replying = remote.clone();
            let writes = Arc::new(AtomicU64::new(0));
            let count = writes.clone();
            let provider = local.clone();
            let receiver = tokio::spawn(async move {
                while let Some(event) = requests.recv().await {
                    if let Incoming::Request {
                        id,
                        method,
                        payload,
                    } = event
                    {
                        assert_eq!(method, "set-input");
                        let next = count.fetch_add(1, Ordering::AcqRel);
                        assert_eq!(
                            payload,
                            json!(if next % 2 == 0 { "receiver" } else { &provider })
                        );
                        replying.reply(id, Ok(json!(true))).await.unwrap();
                    }
                }
            });
            for step in 0..8 {
                let target = if step % 2 == 0 {
                    "receiver".to_owned()
                } else {
                    local.clone()
                };
                let rt = runtime.clone();
                let context = link.clone();
                let calls = input.with_extension("calls");
                let to = target.clone();
                let observation = tokio::spawn(async move {
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while std::fs::read_to_string(&calls)
                            .unwrap_or_default()
                            .lines()
                            .count()
                            <= step
                        {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .unwrap();
                    let from = rt.snapshot().await.active_device_id.unwrap();
                    rt.observe_transition(
                        &context,
                        Transition {
                            from,
                            to,
                            position: None,
                        },
                    )
                    .await;
                });
                runtime.command_switch(&link, target.clone()).await.unwrap();
                observation.await.unwrap();
                let s = runtime.snapshot().await;
                assert_eq!(s.active_device_id.as_deref(), Some(target.as_str()));
                assert_eq!(s.display_device_id.as_deref(), Some(target.as_str()));
                assert!(!runtime.command_pending.load(Ordering::Acquire));
            }
            link.session.close();
            assert!(runtime
                .command_switch(&link, "receiver".into())
                .await
                .is_err());
            assert_eq!(writes.load(Ordering::Acquire), 8);
            assert_eq!(
                std::fs::read_to_string(input.with_extension("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                8
            );
            assert_eq!(
                std::fs::read_to_string(ddc.with_extension("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                8
            );
            remote.close();
            receiver.await.unwrap();
        }
    }
}
