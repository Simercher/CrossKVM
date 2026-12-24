use super::*;

// No remote identity is available in standalone mode. Never store a made-up
// peer ID in display_device_id; it remains the full-sharing routing authority.
impl Runtime {
    // Called with the lifecycle lock held, before any engine or network setup.
    pub(super) async fn start_display_only(&self) -> Result<()> {
        let state = self.snapshot().await;
        ensure!(!state.emergency_stopping, "正在停止共享并恢复输出");
        ensure!(
            state.config.mode == OperationMode::DisplayOnly,
            "当前不是仅切换显示器模式"
        );
        state.config.ready()?;
        ensure!(
            self.platform.available().await,
            "原生显示器控制组件未准备，请检查安装包"
        );
        self.discovery.lock().await.take();
        self.transfers.suspend().await;
        self.ensure_system_awake()?;
        {
            let mut i = self.inner.lock().await;
            i.state.control_disconnected();
            i.state.listening = false;
            i.state.reset_display();
            i.state.running = true;
            i.state.last_error = None;
        }
        self.publish();
        self.log("info", "仅切换显示器已启用：不建立局域网连接，不启动 Deskflow，不同步键鼠。输入源指令由本机发送，能否往返切换取决于显示器和连接链路。实际画面未验证。" ).await;
        Ok(())
    }
    pub(super) async fn switch_display_only(&self, local: bool) -> Result<()> {
        // Button, tray and stop must share the same lifecycle guard. Repeated
        // requests while a DDC call is pending are discarded, not queued.
        let Ok(_lifecycle) = self.start_stop.try_lock() else {
            bail!("正在处理其他操作，请稍候再切换");
        };
        self.ensure_system_awake()?;
        let state = self.snapshot().await;
        ensure!(!state.emergency_stopping, "正在停止共享并恢复输出");
        let epoch = self.epoch.load(Ordering::Acquire);
        ensure!(
            state.config.mode == OperationMode::DisplayOnly && state.running,
            "请先启用仅切换显示器"
        );
        state.config.ready()?;
        let value = if local {
            state.config.local_input
        } else {
            state.config.peer_input
        }
        .context("输入源未配置")?;
        let target = if local { "local" } else { "peer" };
        self.ensure_system_awake()?;
        let protection = self.switch_protection.enter(Some(target))?;
        {
            let mut i = self.inner.lock().await;
            ensure!(self.epoch.load(Ordering::Acquire) == epoch, "切换已取消");
            i.state.switching = true;
            i.state.switch_progress = Some(SwitchProgress {
                stage: SwitchStage::WritingInput,
            });
            i.state.display_target = None;
            i.state.display_device_id = None;
            i.state.display_status = "uncertain".into();
            i.state.display_source = None;
        }
        self.publish();
        // The only device effect in this path. No network RPC, injection or
        // cursor movement, even if an old pairing/engine configuration exists.
        let result = self
            .platform
            .input_with_protocol(
                &state.config.display_id,
                value,
                state.config.input_protocol(),
            )
            .await
            .context("发送输入源指令失败");
        self.settle_display(&protection, None, target, result.is_ok())
            .await;
        ensure!(
            self.epoch.load(Ordering::Acquire) == epoch && self.system_events.ready(),
            "切换已取消，正在恢复输出"
        );
        {
            let mut i = self.inner.lock().await;
            i.state.switching = false;
            i.state.switch_progress = None;
            if result.is_ok() {
                i.state.display_target = Some(if local { "local" } else { "peer" }.into());
                i.state.display_status = "commanded".into();
                i.state.last_error = None;
            } else {
                i.state.last_error = result.as_ref().err().map(|e| e.to_string());
            }
            drop(protection);
        }
        self.publish();
        self.trace("displayOnly.input", json!({"local":local,"value":value,"accepted":result.is_ok(),"pictureVerified":false,"error":result.as_ref().err().map(|e|e.to_string())})).await;
        result?;
        self.log(
            "info",
            "输入源指令已从本机发送；键鼠未转移，画面请以显示器实际显示为准",
        )
        .await;
        Ok(())
    }
}
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    pub(in crate::runtime) async fn standalone_fixture() -> (tempfile::TempDir, Arc<Runtime>) {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let mut runtime = super::super::pointer_bridge::tests::fixture(directory.path(), "client");
        Arc::get_mut(&mut runtime).unwrap().switch_protection =
            super::super::switch_protection::Protection::short_readback_wait();
        runtime.stop().await.unwrap();
        {
            let mut i = runtime.inner.lock().await;
            // Deliberately leave stale full-sharing settings and no engine,
            // no permission, no peer, and an unavailable retained screen.
            let config = Config {
                mode: OperationMode::DisplayOnly,
                role: "client".into(),
                display_id: "fake-monitor".into(),
                local_input: Some(15),
                peer_input: Some(17),
                deskflow_path: "/definitely/missing/deskflow-core".into(),
                retained_display_id: "disconnected".into(),
                windows_secure_input: true,
                ..Config::default()
            };
            i.store.value.config = config.clone();
            i.state.config = config;
            i.state.dependencies.accessibility = false;
            i.state.dependencies.deskflow = false;
        }
        let helper = runtime.platform.mac_ddc_helper();
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        // Isolated mock executable: records DDC requests to this temporary
        // directory only. Never opens IOKit, USB or a real display.
        std::fs::write(
            &helper,
            r#"#!/bin/sh
base="$(dirname "$0")"
if [ "$3" = "get" ]; then
  if [ -f "$base/current" ]; then cat "$base/current"; else exit 1; fi
else
  echo "$*" >> "$base/writes"
  if [ -f "$base/fail" ]; then exit 1; fi
  echo "$5" > "$base/current"
fi
"#,
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        (directory, runtime)
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn standalone_start_never_needs_pairing_engine_permissions_or_an_available_network_port()
    {
        let (_directory, runtime) = standalone_fixture().await;
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = occupied.local_addr().unwrap().port();
        runtime.inner.lock().await.state.config.control_port = port;
        runtime.start(None).await.unwrap();
        let s = runtime.snapshot().await;
        assert!(s.running);
        assert!(!s.connected && !s.listening && s.peer.is_none());
        assert_eq!(s.engine, "stopped");
        assert!(s.active_device_id.is_none());
        assert!(runtime.network.lock().await.is_none());
        assert!(runtime.engine.lock().await.is_none());
        assert!(runtime.link.lock().await.is_none());
        assert!(runtime.discovery.lock().await.is_none());
        assert!(runtime.start(None).await.is_err());
        runtime.stop().await.unwrap();
        assert!(runtime.switch_to(true).await.is_err());
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn standalone_switches_only_write_ddc_and_failure_can_be_retried() {
        let (_directory, runtime) = standalone_fixture().await;
        runtime.start(None).await.unwrap();
        runtime.switch_to(false).await.unwrap();
        let s = runtime.snapshot().await;
        assert_eq!(s.display_target.as_deref(), Some("peer"));
        assert!(s.active_device_id.is_none() && s.display_device_id.is_none());
        runtime.switch_to(true).await.unwrap();
        assert_eq!(
            runtime.snapshot().await.display_target.as_deref(),
            Some("local")
        );
        let bin = runtime.platform.resources.join("native/bin");
        std::fs::write(bin.join("fail"), "").unwrap();
        assert!(runtime.switch_to(true).await.is_err());
        let failed = runtime.snapshot().await;
        assert_eq!(failed.display_status, "uncertain");
        assert!(
            failed.display_target.is_none() && !failed.switching && failed.last_error.is_some()
        );
        std::fs::remove_file(bin.join("fail")).unwrap();
        runtime.switch_to(true).await.unwrap();
        assert_eq!(runtime.snapshot().await.display_status, "commanded");
        assert!(runtime.snapshot().await.last_error.is_none());
        assert!(runtime.engine.lock().await.is_none() && runtime.link.lock().await.is_none());
        let writes = std::fs::read_to_string(bin.join("writes")).unwrap();
        assert_eq!(writes.lines().count(), 4);
        assert!(writes
            .lines()
            .all(|line| line.starts_with("display fake-monitor set input ")));
        runtime.stop().await.unwrap();
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn standalone_switches_are_sent_even_while_the_monitor_reports_the_old_input() {
        let (_directory, runtime) = standalone_fixture().await;
        let helper = runtime.platform.mac_ddc_helper();
        // Writes are accepted but every get keeps returning the old local input.
        std::fs::write(
            &helper,
            "#!/bin/sh\nif [ \"$3\" = get ]; then echo 15; else echo \"$5\" >> \"$0.writes\"; fi\n",
        )
        .unwrap();
        runtime.start(None).await.unwrap();
        for local in [false, true, false, true] {
            runtime.switch_to(local).await.unwrap();
        }
        let writes = std::fs::read_to_string(helper.with_extension("writes")).unwrap();
        assert_eq!(
            writes.lines().collect::<Vec<_>>(),
            vec!["17", "15", "17", "15"]
        );
        assert!(runtime.engine.lock().await.is_none() && runtime.link.lock().await.is_none());
        runtime.stop().await.unwrap();
    }
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn mode_change_is_blocked_while_running_and_keeps_full_sharing_settings() {
        let (_directory, runtime) = standalone_fixture().await;
        runtime.start(None).await.unwrap();
        let mut sharing = runtime.snapshot().await.config;
        sharing.mode = OperationMode::Sharing;
        assert!(runtime.save(sharing.clone()).await.is_err());
        runtime.switch_to(false).await.unwrap();
        runtime.stop().await.unwrap();
        runtime.save(sharing.clone()).await.unwrap();
        let s = runtime.snapshot().await;
        assert_eq!(s.config, sharing);
        assert!(s.display_target.is_none() && s.display_device_id.is_none());
        assert_eq!(s.display_status, "uninitialized");
        // Full sharing still validates the existing missing engine path rather
        // than accidentally entering the standalone path.
        assert!(runtime.start(None).await.is_err());
        assert!(!runtime.snapshot().await.running);
    }
}
