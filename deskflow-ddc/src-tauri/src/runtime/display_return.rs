//! Confirms that the shared display followed the input, and brings both back to
//! the controller (the `host` role) when it did not or when the link is lost.
use super::switch_protection::Permit;
use super::*;
use std::sync::Mutex as SyncMutex;
use std::time::Instant;

/// The first display command plus one retry.
const DISPLAY_ATTEMPTS: usize = 2;
/// An unresponsive peer may use at most this fraction of one attempt.
const PEER_SHARE: u32 = 4;
/// Matching reads required before a picture counts as confirmed.
const MATCHING_READS: u32 = 2;
/// How soon a running attempt notices that it no longer applies.
const LIVENESS_POLL: Duration = Duration::from_millis(50);
/// How long to wait for the screens to be enumerated again after waking.
const WAKE_GRACE: Duration = Duration::from_secs(5);

const RETURNED: &str = "未能确认外接屏已切换，键鼠和画面已回到键鼠提供端";
const RETURN_UNCONFIRMED: &str = "无法确认画面是否已回到键鼠提供端；如果看不到画面，请使用显示器自身的按键选择键鼠提供端的输入源";
const INPUT_RETURN_UNCONFIRMED: &str =
    "未能确认键鼠已回到键鼠提供端；若仍无法控制，请停止共享后重新连接";
const DISCONNECT_RETURNED: &str = "连接已断开，键鼠和画面已回到键鼠提供端";
const DISCONNECT_UNCONFIRMED: &str = "连接已断开，无法确认画面是否已回到键鼠提供端；如果看不到画面，请使用显示器自身的按键选择键鼠提供端的输入源";
const STAYED_ON_PREVIOUS_INPUT: &str = "输入源指令已发送，但显示器仍停留在原画面（可能触发了显示器自动选源回弹或目标口暂无信号），已校正当前画面来源";
const PICTURE_UNREADABLE: &str = "输入源指令已发送，稳定等待已超时；暂未确认实际画面，可稍后重试";

/// What one display transaction may use, fixed when it starts.
struct Route<'a> {
    link: Option<&'a Arc<Link>>,
    epoch: u64,
    peer: String,
    /// The input connection a switch depends on. A return depends on none.
    generation: Option<u64>,
    /// This return already answers the loss of `link`.
    disconnected: bool,
    /// The picture before the transaction.
    previous: Option<String>,
    interrupted: CancellationToken,
}

impl Route<'_> {
    fn open_link(&self) -> Option<&Arc<Link>> {
        self.link.filter(|link| !link.session.closed.is_cancelled())
    }

    fn input_lost(&self) -> bool {
        self.generation.is_some_and(|generation| {
            self.open_link()
                .is_none_or(|link| link.input_generation.load(Ordering::Acquire) != generation)
        })
    }
}

enum Outcome {
    Confirmed,
    Unconfirmed(Option<anyhow::Error>),
    /// The peer can no longer hold the input.
    InputLost,
    /// Stopped, asleep or shutting down: nothing may be written any more.
    Cancelled,
}

impl Runtime {
    fn display_stop(&self, route: &Route<'_>) -> Option<Outcome> {
        if route.interrupted.is_cancelled()
            || self.shutdown.is_cancelled()
            || self.epoch.load(Ordering::Acquire) != route.epoch
            || !self.system_events.ready()
        {
            return Some(Outcome::Cancelled);
        }
        route.input_lost().then_some(Outcome::InputLost)
    }

    async fn wait_display_stop(&self, route: &Route<'_>) -> Outcome {
        loop {
            if let Some(stop) = self.display_stop(route) {
                return stop;
            }
            tokio::select! {
                _ = route.interrupted.cancelled() => {}
                _ = tokio::time::sleep(LIVENESS_POLL) => {}
            }
        }
    }

    async fn write_local_display(&self, target: &str) -> Result<Value> {
        let source = self.snapshot().await.device_id;
        self.trace(
            "display.writeRequested",
            json!({"source":source,"target":target}),
        )
        .await;
        let result = self.write_local_input(target).await;
        self.trace_display_write(&source, target, &result).await;
        result
    }

    /// Runs on its own: a peer that never answers must not hold up the switch,
    /// but its command stays on record because it may still reach the monitor.
    fn write_peer_display(
        self: &Arc<Self>,
        link: &Arc<Link>,
        peer: &str,
        target: &str,
    ) -> tokio::task::JoinHandle<Result<Value>> {
        let ticket = self.switch_protection.peer_write_started(target);
        let limit = self.switch_protection.timing.peer_write;
        let (this, link) = (self.clone(), link.clone());
        let (peer, target) = (peer.to_owned(), target.to_owned());
        tokio::spawn(async move {
            this.trace(
                "display.writeRequested",
                json!({"source":peer,"target":target}),
            )
            .await;
            let started = Instant::now();
            let result = link
                .session
                .request("set-input", json!(target), limit)
                .await;
            if result.is_ok() || (!link.session.closed.is_cancelled() && started.elapsed() < limit)
            {
                ticket.answered();
            }
            this.trace_display_write(&peer, &target, &result).await;
            result
        })
    }

    /// This computer's own reading decides. The peer is asked only without one.
    async fn read_shared_source(&self, route: &Route<'_>) -> Option<String> {
        if let Ok(Some(source)) = self.read_display_source(&route.peer).await {
            return Some(source);
        }
        let link = route.open_link()?;
        let s = self.snapshot().await;
        if s.peer_ddc_owner().as_ref() == Some(&s.device_id) {
            return None;
        }
        let limit = self.switch_protection.timing.attempt / PEER_SHARE;
        let value = tokio::time::timeout(
            limit,
            link.session.request("get-input-source", Value::Null, limit),
        )
        .await
        .ok()?
        .ok()?;
        serde_json::from_value::<Option<String>>(value)
            .ok()?
            .filter(|source| source == &s.device_id || source == &route.peer)
    }

    /// Sends one command and waits until reads confirm it or its time is over.
    async fn display_attempt(self: &Arc<Self>, route: &Route<'_>, target: &str) -> Outcome {
        let timing = self.switch_protection.timing;
        let confirms = self.switch_protection.waits_for_display();
        let deadline = tokio::time::Instant::now() + timing.attempt;
        let s = self.snapshot().await;
        let owner = s.peer_ddc_owner();
        let by_local = s.config.display_method == DisplayMethod::Ddc;
        let by_peer = route
            .open_link()
            .filter(|_| owner.as_ref() != Some(&s.device_id));
        // The input that is on screen is the one most likely to accept DDC.
        let peer_first = !by_local || route.previous.as_ref() == Some(&route.peer);
        if let Some(stop) = self.display_stop(route) {
            return stop;
        }
        if !by_local && by_peer.is_none() {
            // Only the unreachable peer could have commanded this display.
            return Outcome::Unconfirmed(None);
        }
        let mut local = None;
        let mut peer = None;
        let mut pending = None;
        if let Some(link) = by_peer.filter(|_| peer_first) {
            let mut answer = self.write_peer_display(link, &route.peer, target);
            let head_start = if confirms {
                timing.attempt / PEER_SHARE
            } else {
                timing.attempt
            };
            match tokio::time::timeout(head_start, &mut answer).await {
                Ok(result) => peer = Some(flatten(result)),
                Err(_) => pending = Some(answer),
            }
        }
        if by_local {
            if peer.as_ref().is_some_and(Result::is_ok) {
                tokio::time::sleep(timing.stagger).await;
            }
            if let Some(stop) = self.display_stop(route) {
                return stop;
            }
            // Never dropped half way: an abandoned command could still land.
            local = Some(self.write_local_display(target).await);
        }
        if let Some(link) = by_peer.filter(|_| !peer_first) {
            // A successful call proves bus acceptance, not a visible picture.
            // Send the SAME target through the other endpoint as well.
            if local.as_ref().is_some_and(Result::is_ok) {
                tokio::time::sleep(timing.stagger).await;
            }
            if let Some(stop) = self.display_stop(route) {
                return stop;
            }
            let answer = self.write_peer_display(link, &route.peer, target);
            if confirms {
                pending = Some(answer);
            } else {
                peer = Some(flatten(answer.await));
            }
        }
        if [&local, &peer]
            .into_iter()
            .flatten()
            .any(|result| result.is_ok())
        {
            let mut i = self.inner.lock().await;
            if self.epoch.load(Ordering::Acquire) == route.epoch {
                i.state.display_source = None;
                i.state.display_device_id = Some(target.into());
                i.state.last_display_device_id = Some(target.into());
                i.state.display_status = "commanded".into();
            }
            drop(i);
            if !confirms {
                return Outcome::Confirmed;
            }
        } else if !confirms {
            return Outcome::Unconfirmed(write_failure(&s, &route.previous, local, peer));
        }

        let latest = SyncMutex::new(None::<String>);
        let confirm = async {
            tokio::time::sleep(timing.minimum).await;
            let mut matches = 0;
            while matches < MATCHING_READS {
                let source = self.read_shared_source(route).await;
                matches = if source.as_deref() == Some(target) {
                    matches + 1
                } else {
                    0
                };
                *latest.lock().unwrap() = source;
                tokio::time::sleep(timing.poll).await;
            }
        };
        let confirmed = tokio::select! {
            biased;
            stop = self.wait_display_stop(route) => return stop,
            result = tokio::time::timeout_at(deadline, confirm) => result.is_ok(),
        };
        let latest = latest.into_inner().unwrap();
        // The first read after a change is often invalid, which can leave time
        // for only one good read. The newest read still decides at the deadline.
        let confirmed = confirmed || latest.as_deref() == Some(target);
        self.trace(
            "display.confirmCompleted",
            json!({"target":target,"readbackConsistent":confirmed,"latest":latest,
                "localAccepted":local.as_ref().map(Result::is_ok)}),
        )
        .await;
        if confirmed {
            return Outcome::Confirmed;
        }
        if let Some(answer) = pending.take_if(|answer| answer.is_finished()) {
            peer = Some(flatten(answer.await));
        }
        let reason = match (&latest, pending) {
            (_, None) if !accepted(&local) && !accepted(&peer) => {
                write_failure(&s, &route.previous, local, peer)
            }
            (Some(_), _) => Some(anyhow::anyhow!(STAYED_ON_PREVIOUS_INPUT)),
            _ => None,
        };
        Outcome::Unconfirmed(reason)
    }

    /// An older command can still be running on the peer. Hold the protection
    /// until it cannot change the picture any more, then correct it once.
    async fn outlast_peer_write(
        self: &Arc<Self>,
        route: &Route<'_>,
        target: &str,
        outcome: Outcome,
    ) -> Outcome {
        let protection = &self.switch_protection;
        if matches!(outcome, Outcome::InputLost | Outcome::Cancelled)
            || !protection.waits_for_display()
            || !protection.peer_may_still_leave(target)
        {
            return outcome;
        }
        while protection.peer_may_still_leave(target) {
            if let Some(stop) = self.display_stop(route) {
                return stop;
            }
            tokio::time::sleep(LIVENESS_POLL).await;
        }
        tokio::time::sleep(protection.timing.minimum).await;
        match self.read_shared_source(route).await {
            Some(source) if source == target => Outcome::Confirmed,
            Some(_) => self.display_attempt(route, target).await,
            None => outcome,
        }
    }

    /// Records the result and ends the protection in one step, so a lost
    /// connection is seen either by this transaction or by the next one.
    /// Gives the permit back if the input connection was lost meanwhile.
    async fn finish_display(
        &self,
        permit: Permit,
        route: &Route<'_>,
        shown: Option<&str>,
    ) -> Option<Permit> {
        let mut i = self.inner.lock().await;
        if route.input_lost() {
            return Some(permit);
        }
        if self.epoch.load(Ordering::Acquire) == route.epoch && !i.state.emergency_stopping {
            i.state.display_source = None;
            i.state.display_device_id = shown.map(str::to_owned);
            i.state.last_display_device_id =
                shown.map(str::to_owned).or_else(|| route.previous.clone());
            i.state.display_status = if shown.is_some() {
                "commanded"
            } else {
                "uncertain"
            }
            .into();
            i.state.switching = false;
            i.state.switch_progress = None;
        }
        self.switch_protection
            .set_display_unsettled(shown.is_none());
        // Only returns outlive their connection. Do not answer its loss twice.
        if let Some(link) = route.link.filter(|_| {
            route.generation.is_none() && (route.disconnected || route.open_link().is_none())
        }) {
            self.switch_protection.set_returned_session(Some(link.id));
        }
        drop(permit);
        None
    }

    async fn show_display_wait(&self, link: &Link) {
        {
            let mut i = self.inner.lock().await;
            if !self.current(link) || i.state.emergency_stopping {
                return;
            }
            i.state.last_error = None;
            i.state.switching = true;
            i.state.switch_progress = Some(SwitchProgress {
                stage: SwitchStage::WaitingDisplay,
            });
        }
        self.publish_control(link, None).await;
    }

    /// Input is already on `target`; make the display follow. `Some` is the
    /// notice for the user when it ended elsewhere, an error means cancelled.
    pub(super) async fn follow_display(
        self: &Arc<Self>,
        permit: Permit,
        link: &Arc<Link>,
        target: &str,
        generation: u64,
    ) -> Result<Option<String>> {
        let mut observed = self.observed.subscribe();
        permit.settling();
        let s = self.snapshot().await;
        // A switch to the controller is itself the return: losing the peer does
        // not cancel it, and there is no further place to return to.
        let returning = target == s.device_id;
        let route = Route {
            link: Some(link),
            epoch: link.epoch,
            peer: s.peer.as_ref().context("对端未连接")?.id.clone(),
            generation: (!returning).then_some(generation),
            disconnected: false,
            previous: s.display_device_id.or(s.last_display_device_id),
            interrupted: self.switch_protection.interruption(),
        };
        self.show_display_wait(link).await;
        self.switch_protection.set_display_unsettled(true);
        self.switch_protection.set_returned_session(None);
        let attempts = if self.switch_protection.waits_for_display() {
            DISPLAY_ATTEMPTS
        } else {
            1
        };
        let mut outcome = Outcome::Unconfirmed(None);
        for _ in 0..attempts {
            outcome = self.display_attempt(&route, target).await;
            if !matches!(outcome, Outcome::Unconfirmed(_)) {
                break;
            }
        }
        if matches!(outcome, Outcome::Confirmed) || returning {
            outcome = self.outlast_peer_write(&route, target, outcome).await;
        }
        let permit = match outcome {
            Outcome::Cancelled => bail!("共享会话已结束"),
            Outcome::Confirmed => {
                let Some(permit) = self.finish_display(permit, &route, Some(target)).await else {
                    self.publish_control(link, None).await;
                    return Ok(None);
                };
                permit
            }
            Outcome::Unconfirmed(reason) => {
                match reason {
                    Some(reason) => self.log("error", &format!("{reason:#}")).await,
                    None => self.log("info", PICTURE_UNREADABLE).await,
                }
                permit
            }
            Outcome::InputLost => permit,
        };
        if returning {
            self.finish_display(permit, &route, None).await;
            let notice = RETURN_UNCONFIRMED.to_owned();
            self.publish_control(link, Some(notice.clone())).await;
            return Ok(Some(notice));
        }
        self.return_to_controller(permit, link, route, &mut observed)
            .await
            .map(Some)
    }

    async fn return_to_controller(
        self: &Arc<Self>,
        permit: Permit,
        link: &Arc<Link>,
        route: Route<'_>,
        observed: &mut broadcast::Receiver<(u64, Transition)>,
    ) -> Result<String> {
        let host = self.snapshot().await.device_id;
        let disconnected = route.input_lost();
        permit.target(&host);
        self.trace(
            "switch.returning",
            json!({"session":link.id,"disconnected":disconnected}),
        )
        .await;
        let input = self.return_input(link, &route, &host, observed).await;
        let route = Route {
            generation: None,
            disconnected,
            ..route
        };
        let outcome = self.display_attempt(&route, &host).await;
        let outcome = self.outlast_peer_write(&route, &host, outcome).await;
        if matches!(outcome, Outcome::Cancelled) {
            bail!("共享会话已结束");
        }
        let confirmed = matches!(outcome, Outcome::Confirmed);
        self.finish_display(permit, &route, confirmed.then_some(host.as_str()))
            .await;
        if confirmed && self.current(link) {
            let _effects = self.effects.lock().await;
            if self.snapshot().await.active_device_id.as_ref() == Some(&host) {
                let _ = self.recover_pointer(link.id).await;
            }
        }
        if !input && !confirmed {
            self.log("error", INPUT_RETURN_UNCONFIRMED).await;
        }
        let notice = match (disconnected, confirmed) {
            (true, false) => DISCONNECT_UNCONFIRMED,
            (false, false) => RETURN_UNCONFIRMED,
            (_, true) if !input => INPUT_RETURN_UNCONFIRMED,
            (true, true) => DISCONNECT_RETURNED,
            (false, true) => RETURNED,
        }
        .to_owned();
        self.publish_control(link, Some(notice.clone())).await;
        Ok(notice)
    }

    /// Whether the input is on the controller afterwards. A lost connection
    /// needs no command: Deskflow has already left the peer.
    async fn return_input(
        &self,
        link: &Arc<Link>,
        route: &Route<'_>,
        host: &str,
        observed: &mut broadcast::Receiver<(u64, Transition)>,
    ) -> bool {
        // Cleanup and stop hold this lock while they wait for our permit.
        let _effects = tokio::select! {
            biased;
            _ = self.wait_display_stop(route) => return true,
            effects = self.effects.lock() => effects,
        };
        if route.input_lost() || self.snapshot().await.active_device_id.as_deref() == Some(host) {
            return true;
        }
        // The engine can already be back while its line still waits in our
        // queue. It would not report a second move to the same computer.
        let returned = last_transition(observed, link.id).as_deref() == Some(host)
            || self.inject_wait(link, host).await.is_ok()
            || route.input_lost();
        let mut i = self.inner.lock().await;
        if self.current(link) {
            i.state.active_device_id = returned.then(|| host.to_owned());
        }
        returned
    }

    /// Whether the end of this connection has to bring the display back. Only a
    /// picture this application may have moved to the peer qualifies.
    pub(super) fn display_return_due(&self, s: &Snapshot) -> bool {
        let Some(peer) = &s.peer else { return false };
        if !s.connected
            || s.config.role != "host"
            || s.config.mode != OperationMode::Sharing
            || s.config.display_method == DisplayMethod::Signal
            || s.peer_display_method == Some(DisplayMethod::Signal)
        {
            return false;
        }
        let follows = s
            .session_layout
            .as_ref()
            .is_some_and(|layout| layout.video == "follow");
        let on_peer = s.display_device_id.as_ref() == Some(&peer.id);
        self.switch_protection.display_unsettled()
            || (follows && s.display_device_id.as_ref() != Some(&s.device_id))
            || (on_peer && s.last_display_device_id.as_ref() == Some(&peer.id))
    }

    /// Brings the display back after `s` lost its connection. The caller keeps
    /// other switches out and has already released the input.
    pub(super) async fn return_after_disconnect(
        self: &Arc<Self>,
        link: Option<&Arc<Link>>,
        epoch: u64,
        s: &Snapshot,
    ) {
        let Some(peer) = &s.peer else { return };
        loop {
            if !self.wait_display_access(epoch).await {
                return;
            }
            let power = self.system_events.state().power;
            let Ok(permit) = self.switch_protection.enter(Some(&s.device_id)) else {
                return;
            };
            permit.settling();
            let route = Route {
                link,
                epoch,
                peer: peer.id.clone(),
                generation: None,
                disconnected: true,
                previous: s
                    .display_device_id
                    .clone()
                    .or_else(|| s.last_display_device_id.clone()),
                interrupted: self.switch_protection.interruption(),
            };
            let present = self.read_shared_source(&route).await.as_ref() == Some(&s.device_id);
            let outcome = if present {
                Outcome::Confirmed
            } else {
                self.display_attempt(&route, &s.device_id).await
            };
            let outcome = self.outlast_peer_write(&route, &s.device_id, outcome).await;
            if matches!(outcome, Outcome::Cancelled) {
                drop(permit);
                // Sleep only postpones the return. Stopping ends it.
                if self.system_events.state().power != power {
                    continue;
                }
                return;
            }
            let confirmed = matches!(outcome, Outcome::Confirmed);
            self.finish_display(permit, &route, confirmed.then_some(s.device_id.as_str()))
                .await;
            if !confirmed {
                self.log("error", DISCONNECT_UNCONFIRMED).await;
            } else if !present {
                self.log("info", DISCONNECT_RETURNED).await;
            }
            self.publish();
            return;
        }
    }

    async fn wait_display_access(&self, epoch: u64) -> bool {
        let mut awake_since = None;
        loop {
            if self.shutdown.is_cancelled() || self.epoch.load(Ordering::Acquire) != epoch {
                return false;
            }
            if self.system_events.ready() {
                let since = *awake_since.get_or_insert_with(Instant::now);
                if *self.topology_ready.borrow() || since.elapsed() >= WAKE_GRACE {
                    return true;
                }
            } else {
                awake_since = None;
            }
            tokio::time::sleep(LIVENESS_POLL).await;
        }
    }

    /// Deskflow lost the peer while the control connection stayed up. A running
    /// switch notices that itself, so this handles only a settled one.
    pub(super) fn return_after_input_loss(self: &Arc<Self>, link: &Arc<Link>) {
        let (this, link) = (self.clone(), link.clone());
        tokio::spawn(async move {
            let _command = this.commands.lock().await;
            this.switch_protection.wait_released().await;
            let s = this.snapshot().await;
            // Session cleanup or a newer switch may have dealt with it already.
            if !this.current(&link)
                || this.switch_protection.returned_session() == Some(link.id)
                || s.active_device_id.as_ref() != Some(&s.device_id)
                || !this.display_return_due(&s)
            {
                return;
            }
            this.return_after_disconnect(Some(&link), link.epoch, &s)
                .await;
            this.publish_control(&link, None).await;
        });
    }

    /// Learns the picture again after a return that could not be confirmed.
    pub(super) async fn refresh_unknown_source(&self, link: &Arc<Link>) {
        let s = self.snapshot().await;
        let Some(peer) = &s.peer else { return };
        let route = Route {
            link: Some(link),
            epoch: link.epoch,
            peer: peer.id.clone(),
            generation: None,
            disconnected: false,
            previous: None,
            interrupted: CancellationToken::new(),
        };
        let Some(source) = self.read_shared_source(&route).await else {
            return;
        };
        let mut i = self.inner.lock().await;
        if self.current(link) {
            i.state.display_device_id = Some(source);
            i.state.display_status = "commanded".into();
        }
    }

    #[cfg(test)]
    pub(super) async fn write_display(self: &Arc<Self>, link: &Arc<Link>, target: &str) -> bool {
        let s = self.snapshot().await;
        let route = Route {
            link: Some(link),
            epoch: link.epoch,
            peer: s.peer.unwrap().id,
            generation: None,
            disconnected: false,
            previous: s.display_device_id,
            interrupted: CancellationToken::new(),
        };
        matches!(
            self.display_attempt(&route, target).await,
            Outcome::Confirmed
        )
    }
}

fn accepted(result: &Option<Result<Value>>) -> bool {
    result.as_ref().is_some_and(Result::is_ok)
}

fn flatten(result: Result<Result<Value>, tokio::task::JoinError>) -> Result<Value> {
    result.context("控制请求已中断")?
}

fn last_transition(
    observed: &mut broadcast::Receiver<(u64, Transition)>,
    session: u64,
) -> Option<String> {
    use broadcast::error::TryRecvError;
    let mut last = None;
    loop {
        match observed.try_recv() {
            Ok((id, change)) if id == session => last = Some(change.to),
            Ok(_) | Err(TryRecvError::Lagged(_)) => {}
            Err(_) => return last,
        }
    }
}

/// Explains a command that no endpoint accepted.
fn write_failure(
    s: &Snapshot,
    previous: &Option<String>,
    local: Option<Result<Value>>,
    peer: Option<Result<Value>>,
) -> Option<anyhow::Error> {
    let owner = s.peer_ddc_owner();
    let peer_first = previous.is_some() && previous.as_ref() != Some(&s.device_id);
    let (first, second) = if peer_first {
        (peer, local)
    } else {
        (local, peer)
    };
    let error = match (first.and_then(Result::err), second.and_then(Result::err)) {
        (Some(first), Some(second)) => {
            second.context(format!("首次输入源写入失败：{first}；另一端重试也失败"))
        }
        (Some(error), None) | (None, Some(error)) => error,
        (None, None) => return None,
    };
    let error = match owner {
        Some(owner) if previous.as_ref() != Some(&owner) => error.context("通过 DDC 端从非活动输入口代理切屏失败：当前显示器可能不支持从非活动口接收 DDC，可尝试关闭显示器 OSD 的 DP Deep Sleep，或将无 DDC 一端改为「Signal Switch 信号切屏」启用混合模式"),
        Some(_) => error.context("通过 DDC 端代理切屏失败：请检查 DDC 端显示器连接与输入源配置；若显示器不支持从非活动口切回，可尝试关闭显示器 OSD 的 DP Deep Sleep，或改用「Signal Switch 信号切屏」"),
        None => error,
    };
    Some(error)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::switch_protection::{Protection, Timing};
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    const PEER: &str = "receiver";
    const LOCAL_INPUT: &str = "17";
    const PEER_INPUT: &str = "15";
    const ATTEMPT: Duration = Duration::from_millis(400);

    /// How the unmodified peer answers a display command.
    #[derive(Clone, Copy, PartialEq)]
    enum PeerDdc {
        Fails,
        Hangs,
        /// The first command reaches the monitor only after this delay.
        LandsLate(Duration),
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        runtime: Arc<Runtime>,
        remote: Session,
        local: String,
        edges: mpsc::UnboundedSender<Transition>,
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
        async fn new(peer: PeerDdc) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let mut runtime =
                super::super::pointer_bridge::tests::fixture(directory.path(), "host");
            Arc::get_mut(&mut runtime).unwrap().switch_protection =
                Protection::with_timing(Timing {
                    minimum: Duration::from_millis(20),
                    maximum: Duration::from_millis(800),
                    poll: Duration::from_millis(10),
                    attempt: ATTEMPT,
                    stagger: Duration::from_millis(2),
                    peer_write: Duration::from_millis(1500),
                });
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
  echo "$5" >> "$base/writes"
  test ! -f "$base/fail" || exit 1
  test ! -f "$base/stuck" || exit 0
  if test -f "$base/ignore" && test "$(wc -l < "$base/writes")" -le "$(cat "$base/ignore")"; then exit 0; fi
  echo "$5" > "$base/current" ;;
get)
  echo read >> "$base/reads"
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

        fn file(&self, name: &str) -> PathBuf {
            self.runtime
                .platform
                .resources
                .join("native/bin")
                .join(name)
        }

        fn flag(&self, name: &str, value: &str) {
            std::fs::write(self.file(name), value).unwrap();
        }

        fn writes(&self) -> Vec<String> {
            std::fs::read_to_string(self.file("writes"))
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn picture(&self) -> String {
            std::fs::read_to_string(self.file("current"))
                .unwrap()
                .trim()
                .into()
        }

        fn injected(&self, target: &str) -> usize {
            std::fs::read_to_string(self.file("mac-hotkey.calls"))
                .unwrap_or_default()
                .lines()
                .filter(|line| *line == target)
                .count()
        }

        async fn link(&self) -> Arc<Link> {
            self.runtime.link.lock().await.clone().unwrap()
        }

        /// The user pushes the pointer through the edge and the engine reports it.
        async fn push_edge(&self, to: &str) {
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

        async fn released(&self) {
            tokio::time::timeout(
                Duration::from_secs(8),
                self.runtime.switch_protection.wait_released(),
            )
            .await
            .unwrap();
        }

        async fn wait_writes(&self, count: usize) {
            until("display commands", || async {
                self.writes().len() >= count
            })
            .await;
        }

        async fn on_peer(&self) {
            self.flag("current", PEER_INPUT);
            let mut i = self.runtime.inner.lock().await;
            i.state.active_device_id = Some(PEER.into());
            i.state.display_device_id = Some(PEER.into());
            i.state.last_display_device_id = Some(PEER.into());
        }

        async fn assert_on_controller(&self) {
            let s = self.runtime.snapshot().await;
            assert_eq!(s.display_device_id.as_deref(), Some(self.local.as_str()));
            assert_eq!(s.display_status, "commanded");
            assert_eq!(self.picture(), LOCAL_INPUT);
            assert!(!s.switching && s.switch_progress.is_none());
            assert!(!self.runtime.switch_protection.busy());
        }

        async fn has_log(&self, level: &str, text: &str) -> bool {
            self.runtime
                .snapshot()
                .await
                .logs
                .iter()
                .any(|log| log.level == level && log.message.contains(text))
        }
    }

    async fn until<F, T>(what: &str, mut ready: F)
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

    async fn identify(runtime: &Runtime) {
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
    async fn connect(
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
    fn start_engine_double(
        runtime: &Arc<Runtime>,
    ) -> (mpsc::UnboundedSender<Transition>, EngineTasks) {
        let (edges, mut pushed) = mpsc::unbounded_channel::<Transition>();
        let (lines, mut transitions) = mpsc::unbounded_channel::<(Instant, Transition)>();
        let calls = runtime
            .platform
            .resources
            .join("native/bin/mac-hotkey.calls");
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
    async fn an_unknown_picture_is_read_again_at_the_next_edge() {
        let f = Fixture::new(PeerDdc::Fails).await;
        {
            let mut i = f.runtime.inner.lock().await;
            i.state.display_device_id = None;
            i.state.display_status = "uncertain".into();
        }
        f.push_edge(PEER).await;
        f.released().await;
        assert_eq!(f.writes(), [PEER_INPUT]);
        assert_eq!(
            f.runtime.snapshot().await.display_device_id.as_deref(),
            Some(PEER)
        );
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
    async fn modes_without_display_control_move_only_input_and_never_fail_unconfirmed() {
        for video in ["manual", "keep"] {
            let f = Fixture::new(PeerDdc::Fails).await;
            {
                let mut i = f.runtime.inner.lock().await;
                i.state.config.cross_screen_video = video.into();
                i.state.session_layout.as_mut().unwrap().video = video.into();
                // The user picked this input on the monitor; the peer has a screen of its own.
                i.state.display_device_id = Some(PEER.into());
                i.state.last_display_device_id = None;
                i.state.peer.as_mut().unwrap().retained_display = true;
            }
            f.flag("current", PEER_INPUT);
            f.flag("unreadable", "");
            f.push_edge(PEER).await;
            tokio::time::sleep(ATTEMPT * 2 + Duration::from_millis(100)).await;
            let s = f.runtime.snapshot().await;
            assert_eq!(s.active_device_id.as_deref(), Some(PEER), "{video}");
            assert!(s.last_error.is_none());
            assert_eq!(f.injected("host"), 0);
            f.link().await.session.close();
            f.runtime.cleanup_session(1, 1).await;
            assert!(f.writes().is_empty(), "{video}");
        }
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
    async fn losing_only_the_input_connection_also_returns_the_display() {
        for during_switch in [false, true] {
            let f = Fixture::new(PeerDdc::Fails).await;
            let link = f.link().await;
            if during_switch {
                f.flag("ignore", "1");
                f.push_edge(PEER).await;
                f.wait_writes(1).await;
            } else {
                f.on_peer().await;
            }
            f.runtime
                .engine_connection_changed(&link, "connectionState=Listening")
                .await;
            until("return", || async {
                f.writes().iter().any(|value| value == LOCAL_INPUT)
            })
            .await;
            f.released().await;
            until("return finished", || async {
                !f.runtime.snapshot().await.switching
            })
            .await;
            assert_eq!(
                f.writes(),
                if during_switch {
                    vec![PEER_INPUT, LOCAL_INPUT]
                } else {
                    vec![LOCAL_INPUT]
                }
            );
            f.runtime
                .engine_connection_changed(&link, "connectionState=Connected")
                .await;
            tokio::time::sleep(ATTEMPT).await;
            f.assert_on_controller().await;
            assert_eq!(
                f.runtime.snapshot().await.active_device_id,
                Some(f.local.clone())
            );
        }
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
                f.wait_writes(1).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                f.link().await.session.close();
                f.runtime.cleanup_session(1, 1).await;
            }
            f.released().await;
            tokio::time::sleep(ATTEMPT * 2).await;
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
    async fn stopping_during_a_switch_leaves_no_command_behind() {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("stuck", "");
        f.push_edge(PEER).await;
        f.wait_writes(1).await;
        f.runtime.stop().await.unwrap();
        tokio::time::sleep(ATTEMPT * 3).await;
        assert_eq!(f.writes(), [PEER_INPUT]);
        assert_eq!(f.runtime.snapshot().await.display_status, "uncertain");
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

    #[tokio::test]
    async fn sleeping_on_the_peer_picture_returns_the_display_after_waking() {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.on_peer().await;
        f.runtime.start_system_events();
        f.runtime
            .system_events
            .emit(crate::system_events::Event::Sleep);
        let link = f.link().await;
        link.session.closed.cancelled().await;
        let rt = f.runtime.clone();
        let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(f.writes().is_empty(), "no display command while asleep");
        f.runtime
            .system_events
            .emit(crate::system_events::Event::Wake);
        tokio::time::timeout(Duration::from_secs(10), cleanup)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.writes(), [LOCAL_INPUT]);
        f.assert_on_controller().await;
    }
}
