//! Confirms that the shared display followed the input, and brings both back to
//! the controller (the `host` role) when it did not or when the link is lost.
use super::return_notice::ReturnNotice;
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
const DISCONNECT_INPUT_RETURNED: &str = "连接已断开，键鼠已回到键鼠提供端";
const STOP_RETURN_UNCONFIRMED: &str = "共享已停止，无法确认画面是否已回到键鼠提供端；如果看不到画面，请使用显示器自身的按键选择键鼠提供端的输入源";
const INPUT_NOT_FOLLOWED: &str = "画面已切换，但未能确认键鼠已到达另一台电脑";
const STAYED_ON_PREVIOUS_INPUT: &str =
    "输入源指令已发送，但显示器仍停留在原画面（可能触发了显示器自动选源回弹或目标口暂无信号）";
const WAITING_FOR_SCREEN: &str =
    "电脑已唤醒，但没有检测到亮起的屏幕；屏幕亮起后才会切回画面并接受新连接";
/// Stands in for the peer when nothing remembers which one it was.
const UNKNOWN_PEER: &str = "peer";
const PICTURE_UNREADABLE: &str = "输入源指令已发送，稳定等待已超时；暂未确认实际画面，可稍后重试";

/// Why nothing is known about the picture while no reading has ended yet.
const UNREAD: &str = "时限内没有完成任何一次读取";

/// What one display transaction may use, fixed when it starts.
struct Route<'a> {
    link: Option<&'a Arc<Link>>,
    epoch: u64,
    peer: String,
    /// A switch to the peer ends with its connection. A return does not.
    needs_link: bool,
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

    fn link_lost(&self) -> bool {
        self.needs_link && self.open_link().is_none()
    }
}

enum Outcome {
    Confirmed,
    Unconfirmed(Option<anyhow::Error>),
    /// The connection to the peer is gone.
    LinkLost,
    /// Stopped, asleep or shutting down: nothing may be written any more.
    Cancelled,
}

/// How a display transaction ended for the one who asked for it.
pub(super) enum Followed {
    Done,
    /// It ended elsewhere. The text explains it to the user.
    Elsewhere(String),
    /// An emergency return took over, which is not a failure.
    Superseded,
}

/// A session that has ended and what it left behind.
pub(super) struct Ended<'a> {
    pub(super) before: &'a Snapshot,
    /// Input or picture was on the peer before the end.
    pub(super) away: bool,
    /// The user ended it, so there is nothing to wait for or to announce.
    pub(super) stopping: bool,
    /// The picture was on the controller before it slept. Command the display
    /// only if a reading shows that it has left since.
    pub(super) only_if_left: bool,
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
        route.link_lost().then_some(Outcome::LinkLost)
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

    /// Sends the local command. It is ended, never abandoned, when its time is
    /// over or the transaction no longer applies, so it cannot land later.
    async fn write_local_display(
        &self,
        route: &Route<'_>,
        target: &str,
        deadline: tokio::time::Instant,
    ) -> std::result::Result<Result<Value>, Outcome> {
        let source = self.snapshot().await.device_id;
        self.trace(
            "display.writeRequested",
            json!({"source":source,"target":target}),
        )
        .await;
        let cancel = CancellationToken::new();
        let write = self.write_local_input_until(target, deadline, &cancel);
        tokio::pin!(write);
        let (result, stop) = tokio::select! {
            result = &mut write => (result, None),
            stop = self.wait_display_stop(route) => {
                cancel.cancel();
                (write.await, Some(stop))
            }
        };
        self.trace_display_write(&source, target, &result).await;
        stop.map_or(Ok(result), Err)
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

    /// This computer's own reading decides. The peer is asked only while this
    /// computer cannot use DDC itself. The error is the reason for the log.
    pub(super) async fn read_shared_source(
        &self,
        link: Option<&Arc<Link>>,
        peer: &str,
    ) -> std::result::Result<String, String> {
        let s = self.snapshot().await;
        if s.config.display_method == DisplayMethod::Ddc {
            return self.read_known_display_source(peer).await.map_err(|error| {
                let reason = format!("{error:#}");
                if s.config.display_id.is_empty() {
                    return reason;
                }
                reason.replace(&s.config.display_id, "[MONITOR]")
            });
        }
        let link = link.ok_or("与能读取显示器的电脑没有连接")?;
        let limit = self.switch_protection.timing.attempt / PEER_SHARE;
        let value = tokio::time::timeout(
            limit,
            link.session.request("get-input-source", Value::Null, limit),
        )
        .await
        .map_err(|_| "对端读取显示器超时")?
        .map_err(|error| format!("对端读取显示器失败：{error:#}"))?;
        serde_json::from_value::<Option<String>>(value)
            .ok()
            .flatten()
            .filter(|source| source == &s.device_id || source == peer)
            .ok_or_else(|| "对端没有读到两台电脑中任何一台的输入源".into())
    }

    /// For a reading outside a display attempt, which records its own.
    pub(super) async fn trace_read_failure(&self, read: &std::result::Result<String, String>) {
        if let Err(error) = read {
            self.trace("display.readFailed", json!({"error":error}))
                .await;
        }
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
        self.switch_protection.decide_picture();
        if !by_local && by_peer.is_none() {
            // Only the unreachable peer could have commanded this display.
            return Outcome::Unconfirmed(None);
        }
        let mut local = None;
        let mut peer = None;
        let mut pending = None;
        // The display needs its time from the command on, not from the reply.
        let mut sent = tokio::time::Instant::now();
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
            sent = tokio::time::Instant::now();
            match self.write_local_display(route, target, deadline).await {
                Ok(result) => local = Some(result),
                Err(stop) => return stop,
            }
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

        let latest = SyncMutex::new(Err::<String, String>(UNREAD.into()));
        let confirm = async {
            tokio::time::sleep_until(sent + timing.minimum).await;
            let mut matches = 0;
            while matches < MATCHING_READS {
                let source = self
                    .read_shared_source(route.open_link(), &route.peer)
                    .await;
                matches = if source.as_deref() == Ok(target) {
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
        let (latest, read_error) = match latest.into_inner().unwrap() {
            Ok(source) => (Some(source), None),
            Err(error) => (None, Some(error)),
        };
        // The first read after a change is often invalid, which can leave time
        // for only one good read. The newest read still decides at the deadline.
        let confirmed = confirmed || latest.as_deref() == Some(target);
        self.trace(
            "display.confirmCompleted",
            json!({"target":target,"readbackConsistent":confirmed,"latest":latest,"readError":read_error,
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

    /// An older command can still be running on the peer. Once it cannot change
    /// the picture any more, look again and correct the picture once. Nothing
    /// waits for this. It gives way to a newer transaction only when that one
    /// decides about the picture itself.
    pub(super) fn guard_display(
        self: &Arc<Self>,
        decision: u64,
        epoch: u64,
        peer: String,
        target: String,
    ) {
        let protection = &self.switch_protection;
        if !protection.waits_for_display() || !protection.peer_may_still_leave(&target) {
            return;
        }
        let this = self.clone();
        let guard: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
            Box::pin(async move {
                this.correct_late_picture(decision, epoch, peer, target)
                    .await
            });
        tokio::spawn(guard);
    }

    /// The picture stays on `target` without a new command, but an older one
    /// can still be running on the peer.
    pub(super) fn keep_guarding(self: &Arc<Self>, epoch: u64, target: &str) {
        let decision = self.switch_protection.picture_decision();
        self.guard_display(decision, epoch, UNKNOWN_PEER.into(), target.to_owned());
    }

    async fn correct_late_picture(
        self: &Arc<Self>,
        decision: u64,
        epoch: u64,
        peer: String,
        target: String,
    ) {
        let protection = &self.switch_protection;
        let superseded = || {
            protection.picture_decision() != decision
                || self.shutdown.is_cancelled()
                || self.epoch.load(Ordering::Acquire) != epoch
        };
        let (permit, link, peer, source) = loop {
            while protection.peer_may_still_leave(&target)
                || protection.busy()
                || protection.emergency()
                || !self.system_events.ready()
                || !self.screen_came_on()
            {
                if superseded() {
                    return;
                }
                tokio::time::sleep(LIVENESS_POLL).await;
            }
            tokio::time::sleep(protection.timing.minimum).await;
            let s = self.snapshot().await;
            let link = self.link.lock().await.clone();
            let link = link.filter(|link| self.current(link) && s.peer.is_some());
            if !self.returns_display(&s) || link.is_none() && target != s.device_id {
                // The return after the lost connection takes over.
                return;
            }
            let peer = s.peer.map_or_else(|| peer.clone(), |peer| peer.id);
            let read = self.read_shared_source(link.as_ref(), &peer).await;
            self.trace_read_failure(&read).await;
            let source = match read {
                Ok(source) if source != target => source,
                _ => return,
            };
            if superseded() {
                return;
            }
            // Refused while another transaction runs: see what that one does.
            if let Ok(permit) = protection.enter_if(decision, &target) {
                break (permit, link, peer, source);
            }
        };
        let s = self.snapshot().await;
        // Outside follow mode the input goes its own way. Leave it alone.
        let follows = s
            .session_layout
            .is_some_and(|layout| layout.video == "follow");
        if let Some(link) = link.as_ref().filter(|_| follows) {
            let _ = self.follow_display(permit, link, &target).await;
            return;
        }
        permit.settling();
        let route = Route {
            link: link.as_ref(),
            epoch,
            peer,
            needs_link: target != s.device_id,
            disconnected: link.is_none(),
            previous: Some(source),
            interrupted: protection.interruption(),
        };
        // Whatever ends this early has to look after the picture.
        protection.set_display_unsettled(true);
        let outcome = self.display_attempt(&route, &target).await;
        if matches!(outcome, Outcome::Cancelled | Outcome::LinkLost) {
            return;
        }
        let confirmed = matches!(outcome, Outcome::Confirmed);
        self.finish_display(permit, &route, confirmed.then_some(target.as_str()))
            .await;
        if !confirmed {
            let text = if target == s.device_id {
                RETURN_UNCONFIRMED
            } else {
                PICTURE_UNREADABLE
            };
            self.log("error", text).await;
            self.show_return_notice(ReturnNotice::CheckInput);
        }
        match &link {
            Some(link) => self.publish_control(link, None).await,
            None => self.publish(),
        }
        // Also for a session that began meanwhile.
        self.align_provider_edge().await;
    }

    /// Records the result and ends the protection in one step, so a lost
    /// connection is seen either by this transaction or by the next one.
    /// Gives the permit back if a switch lost its connection meanwhile.
    async fn finish_display(
        &self,
        permit: Permit,
        route: &Route<'_>,
        shown: Option<&str>,
    ) -> Option<Permit> {
        let mut i = self.inner.lock().await;
        if route.link_lost() {
            return Some(permit);
        }
        if self.epoch.load(Ordering::Acquire) == route.epoch
            && (route.disconnected || !i.state.emergency_stopping)
        {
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
        if let Some(link) = route
            .link
            .filter(|_| !route.needs_link && (route.disconnected || route.open_link().is_none()))
        {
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

    /// Input is already on `target`; make the display follow. Reports to the
    /// user itself when it ends elsewhere. An error means cancelled.
    pub(super) async fn follow_display(
        self: &Arc<Self>,
        permit: Permit,
        link: &Arc<Link>,
        target: &str,
    ) -> Result<Followed> {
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
            needs_link: !returning,
            disconnected: false,
            previous: s.display_device_id.or(s.last_display_device_id),
            interrupted: self.switch_protection.interruption(),
        };
        if returning {
            self.switch_protection.clear_pending_resume();
        }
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
        let decision = self.switch_protection.picture_decision();
        let permit = match outcome {
            Outcome::Cancelled => return self.cancelled(),
            Outcome::Confirmed => {
                // No transition may move the input until the result is recorded.
                let (effects, placed) =
                    match self.place_input(link, &route, target, &mut observed).await {
                        Ok(placed) => placed,
                        Err(Outcome::Cancelled) => return self.cancelled(),
                        Err(_) => (None, true),
                    };
                if placed || returning {
                    match self.finish_display(permit, &route, Some(target)).await {
                        None => {
                            drop(effects);
                            self.guard_display(
                                decision,
                                route.epoch,
                                route.peer.clone(),
                                target.to_owned(),
                            );
                            if returning && route.open_link().is_none() {
                                self.show_return_notice(ReturnNotice::Disconnected);
                            }
                            if !placed {
                                return Ok(self
                                    .ended_elsewhere(link, INPUT_RETURN_UNCONFIRMED)
                                    .await);
                            }
                            self.publish_control(link, None).await;
                            return Ok(Followed::Done);
                        }
                        Some(permit) => permit,
                    }
                } else {
                    self.log("error", INPUT_NOT_FOLLOWED).await;
                    permit
                }
            }
            Outcome::Unconfirmed(reason) => {
                match reason {
                    Some(reason) => self.log("error", &format!("{reason:#}")).await,
                    None => self.log("info", PICTURE_UNREADABLE).await,
                }
                permit
            }
            Outcome::LinkLost => permit,
        };
        if returning {
            self.finish_display(permit, &route, None).await;
            self.guard_display(decision, route.epoch, route.peer.clone(), target.to_owned());
            self.show_return_notice(ReturnNotice::CheckInput);
            return Ok(self.ended_elsewhere(link, RETURN_UNCONFIRMED).await);
        }
        self.return_to_controller(permit, link, route, &mut observed)
            .await
    }

    fn cancelled(&self) -> Result<Followed> {
        if self.switch_protection.emergency() {
            return Ok(Followed::Superseded);
        }
        bail!("共享会话已结束")
    }

    async fn ended_elsewhere(&self, link: &Link, text: &str) -> Followed {
        self.log("error", text).await;
        self.publish_control(link, Some(text.to_owned())).await;
        Followed::Elsewhere(text.to_owned())
    }

    /// Makes sure the input is where the display went: an edge crossing that
    /// was ignored meanwhile may not have been undone. Losing only the input
    /// connection is different, that input comes back by itself.
    async fn place_input<'a>(
        &'a self,
        link: &Arc<Link>,
        route: &Route<'_>,
        target: &str,
        observed: &mut broadcast::Receiver<(u64, Transition)>,
    ) -> std::result::Result<(Option<tokio::sync::MutexGuard<'a, ()>>, bool), Outcome> {
        // Cleanup and stop hold this lock while they wait for our permit.
        let effects = tokio::select! {
            biased;
            stop = self.wait_display_stop(route) => return Err(stop),
            _ = link.session.closed.cancelled() => return Ok((None, true)),
            effects = self.effects.lock() => effects,
        };
        let s = self.snapshot().await;
        let last = last_transition(observed, link.id);
        let there =
            s.active_device_id.as_deref() == Some(target) && last.is_none_or(|last| last == target);
        let lost =
            || self.switch_protection.pending_resume() == Some(link.id) || !self.current(link);
        if there || s.engine != "ready" || lost() {
            return Ok((Some(effects), true));
        }
        let placed = self.inject_wait(link, target).await.is_ok();
        if placed && self.current(link) {
            self.inner.lock().await.state.active_device_id = Some(target.to_owned());
        }
        Ok((Some(effects), placed || lost()))
    }

    async fn return_to_controller(
        self: &Arc<Self>,
        permit: Permit,
        link: &Arc<Link>,
        route: Route<'_>,
        observed: &mut broadcast::Receiver<(u64, Transition)>,
    ) -> Result<Followed> {
        let host = self.snapshot().await.device_id;
        let disconnected = route.link_lost();
        permit.target(&host);
        self.switch_protection.clear_pending_resume();
        self.trace(
            "switch.returning",
            json!({"session":link.id,"disconnected":disconnected}),
        )
        .await;
        let input = self.return_input(link, &route, &host, observed).await;
        let route = Route {
            needs_link: false,
            disconnected,
            ..route
        };
        let outcome = self.display_attempt(&route, &host).await;
        if matches!(outcome, Outcome::Cancelled) {
            return self.cancelled();
        }
        let confirmed = matches!(outcome, Outcome::Confirmed);
        let decision = self.switch_protection.picture_decision();
        self.finish_display(permit, &route, confirmed.then_some(host.as_str()))
            .await;
        self.guard_display(decision, route.epoch, route.peer.clone(), host.clone());
        if confirmed && self.current(link) {
            let _effects = self.effects.lock().await;
            if self.snapshot().await.active_device_id.as_ref() == Some(&host) {
                let _ = self.recover_pointer(link.id).await;
            }
        }
        if !input && !confirmed {
            self.log("error", INPUT_RETURN_UNCONFIRMED).await;
        }
        self.show_return_notice(match (disconnected, confirmed) {
            (_, false) => ReturnNotice::CheckInput,
            (true, true) => ReturnNotice::Disconnected,
            (false, true) => ReturnNotice::Returned,
        });
        let text = match (disconnected, confirmed) {
            (true, false) => DISCONNECT_UNCONFIRMED,
            (false, false) => RETURN_UNCONFIRMED,
            (_, true) if !input => INPUT_RETURN_UNCONFIRMED,
            (true, true) => DISCONNECT_RETURNED,
            (false, true) => RETURNED,
        };
        Ok(self.ended_elsewhere(link, text).await)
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
            _ = link.session.closed.cancelled() => return true,
            effects = self.effects.lock() => effects,
        };
        if route.link_lost() || self.snapshot().await.active_device_id.as_deref() == Some(host) {
            return true;
        }
        // The engine can already be back while its line still waits in our
        // queue. It would not report a second move to the same computer.
        let returned = last_transition(observed, link.id).as_deref() == Some(host)
            || self.inject_wait(link, host).await.is_ok()
            || route.link_lost();
        let mut i = self.inner.lock().await;
        if self.current(link) {
            i.state.active_device_id = returned.then(|| host.to_owned());
        }
        returned
    }

    /// Whether this computer looks after the shared display at all.
    pub(super) fn returns_display(&self, s: &Snapshot) -> bool {
        s.config.role == "host"
            && s.config.mode == OperationMode::Sharing
            && s.config.display_method != DisplayMethod::Signal
            && s.peer_display_method != Some(DisplayMethod::Signal)
    }

    /// Whether a session that is over has to bring the display back.
    pub(super) fn display_return_due(&self, s: &Snapshot) -> bool {
        if !self.returns_display(s) {
            return false;
        }
        let follows = s.connected
            && s.session_layout
                .as_ref()
                .is_some_and(|layout| layout.video == "follow");
        self.switch_protection.display_unsettled()
            || s.shows_peer()
            || (follows && s.display_device_id.is_none() && !self.switch_protection.slept_here())
    }

    /// Whether losing the peer now takes the input or the picture from the user.
    pub(super) fn away(&self, s: &Snapshot) -> bool {
        s.config.role == "host"
            && s.connected
            && (s
                .active_device_id
                .as_ref()
                .is_some_and(|id| id != &s.device_id)
                || s.shows_peer()
                || self.switch_protection.pending_resume().is_some()
                || self
                    .switch_protection
                    .target()
                    .is_some_and(|target| target != s.device_id))
    }

    /// Tells the user about a disconnect that took only the input back.
    pub(super) async fn report_input_disconnect(&self) {
        self.log("error", DISCONNECT_INPUT_RETURNED).await;
        self.show_return_notice(ReturnNotice::Disconnected);
    }

    /// Brings the display back after a session ended. The caller keeps other
    /// switches out and has already released the input.
    pub(super) async fn return_after_disconnect(self: &Arc<Self>, epoch: u64, ended: Ended<'_>) {
        let s = ended.before;
        let host = &s.device_id;
        let elsewhere = |id: &Option<String>| id.clone().filter(|id| id != host);
        let peer = s
            .peer
            .as_ref()
            .map(|peer| peer.id.clone())
            .or_else(|| elsewhere(&s.display_device_id))
            .or_else(|| elsewhere(&s.last_display_device_id))
            .unwrap_or_else(|| UNKNOWN_PEER.into());
        loop {
            if !ended.stopping && !self.wait_display_access(epoch).await {
                return;
            }
            let power = self.system_events.state().power;
            let Ok(permit) = self.switch_protection.enter_return(Some(host)) else {
                self.switch_protection.wait_released().await;
                continue;
            };
            permit.settling();
            let route = Route {
                link: None,
                epoch,
                peer: peer.clone(),
                needs_link: false,
                disconnected: true,
                previous: s
                    .display_device_id
                    .clone()
                    .or_else(|| s.last_display_device_id.clone()),
                interrupted: self.switch_protection.interruption(),
            };
            // A command that was cut short may still be changing the picture,
            // so a reading taken right now would prove nothing.
            let settled = !self.switch_protection.display_unsettled();
            let shown = if !settled {
                None
            } else if ended.only_if_left {
                self.read_after_waking(&route).await
            } else {
                let read = self
                    .read_shared_source(route.open_link(), &route.peer)
                    .await;
                self.trace_read_failure(&read).await;
                read.ok()
            };
            let stayed =
                ended.only_if_left && settled && shown.as_ref().is_none_or(|shown| shown == host);
            if stayed && self.display_stop(&route).is_none() {
                self.switch_protection.set_slept_here(false);
                if shown.is_some() {
                    self.switch_protection.decide_picture();
                    self.finish_display(permit, &route, Some(host)).await;
                } else {
                    drop(permit);
                }
                self.keep_guarding(epoch, host);
                if ended.away && !ended.stopping {
                    self.report_input_disconnect().await;
                }
                self.publish();
                return;
            }
            // Interrupted while it only looked: nothing has become uncertain.
            if !stayed {
                self.switch_protection.set_display_unsettled(true);
            }
            let outcome = if stayed {
                Outcome::Cancelled
            } else if shown.as_ref() == Some(host) {
                self.switch_protection.decide_picture();
                Outcome::Confirmed
            } else {
                self.display_attempt(&route, host).await
            };
            if matches!(outcome, Outcome::Cancelled) {
                let asleep = !self.system_events.ready();
                drop(permit);
                if ended.stopping && asleep && !stayed && !self.shutdown.is_cancelled() {
                    self.report_ended(&ended, false, false).await;
                    return;
                }
                // Sleep only postpones the return. Stopping ends it.
                if !ended.stopping && self.system_events.state().power != power {
                    continue;
                }
                return;
            }
            let confirmed = matches!(outcome, Outcome::Confirmed);
            let decision = self.switch_protection.picture_decision();
            self.finish_display(permit, &route, confirmed.then_some(host.as_str()))
                .await;
            self.guard_display(decision, epoch, route.peer.clone(), host.clone());
            self.switch_protection.set_slept_here(false);
            // A monitor that left by itself took nothing from the user.
            let away =
                ended.away || !ended.only_if_left && shown.is_some_and(|shown| &shown != host);
            self.report_ended(&ended, confirmed, away).await;
            return;
        }
    }

    /// The first readings after waking are often invalid, so one of them
    /// decides nothing. `None` when the monitor stays unreadable.
    async fn read_after_waking(&self, route: &Route<'_>) -> Option<String> {
        let timing = self.switch_protection.timing;
        let deadline = Instant::now() + timing.attempt;
        let mut last = None;
        loop {
            let read = self
                .read_shared_source(route.open_link(), &route.peer)
                .await;
            let source = read.as_ref().ok().cloned();
            if source.is_some() && source == last {
                return source;
            }
            last = source.or(last);
            if self.display_stop(route).is_some() {
                return None;
            }
            if Instant::now() >= deadline {
                if last.is_none() {
                    self.trace_read_failure(&read).await;
                }
                return last;
            }
            tokio::time::sleep(timing.poll).await;
        }
    }

    async fn report_ended(&self, ended: &Ended<'_>, confirmed: bool, away: bool) {
        if !confirmed {
            let text = if ended.stopping {
                STOP_RETURN_UNCONFIRMED
            } else {
                DISCONNECT_UNCONFIRMED
            };
            self.log("error", text).await;
            self.show_return_notice(ReturnNotice::CheckInput);
        } else if away && !ended.stopping {
            self.log("error", DISCONNECT_RETURNED).await;
            self.show_return_notice(ReturnNotice::Disconnected);
        }
        self.publish();
    }

    async fn wait_display_access(&self, epoch: u64) -> bool {
        let mut awake_since = None;
        let mut dark_since = None;
        let mut logged = false;
        loop {
            if self.shutdown.is_cancelled() || self.epoch.load(Ordering::Acquire) != epoch {
                return false;
            }
            if self.system_events.ready() && self.screen_came_on() {
                let since = *awake_since.get_or_insert_with(Instant::now);
                if *self.topology_ready.borrow() || since.elapsed() >= WAKE_GRACE {
                    return true;
                }
            } else {
                awake_since = None;
            }
            if !self.system_events.ready() || self.screen_came_on() {
                dark_since = None;
            } else if !logged
                && dark_since.get_or_insert_with(Instant::now).elapsed()
                    >= self.switch_protection.timing.dark_wait
            {
                logged = true;
                self.log("info", WAITING_FOR_SCREEN).await;
            }
            tokio::time::sleep(LIVENESS_POLL).await;
        }
    }

    /// Whether the user woke this computer. A background wake leaves its screens
    /// dark. Without a sleep before, a dark screen is only an idle one.
    fn screen_came_on(&self) -> bool {
        !self.system_events.state().screen_dark || self.platform.screen_lit()
    }

    #[cfg(test)]
    pub(super) async fn write_display(self: &Arc<Self>, link: &Arc<Link>, target: &str) -> bool {
        let s = self.snapshot().await;
        let route = Route {
            link: Some(link),
            epoch: link.epoch,
            peer: s.peer.unwrap().id,
            needs_link: false,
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

pub(super) fn last_transition(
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
pub(super) mod tests;
