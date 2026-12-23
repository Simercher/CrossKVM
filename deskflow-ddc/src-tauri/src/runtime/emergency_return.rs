//! The emergency return hotkey. The engine moves the input by itself and reports
//! the key, so this never mistakes it for a push through a screen edge.
use super::display_return::Followed;
use super::switch_protection::Emergency;
use super::*;

impl Runtime {
    /// Runs inside the engine event loop, before the transition that the same
    /// key press caused is looked at.
    pub(super) async fn emergency_return(self: &Arc<Self>, link: &Arc<Link>) {
        let s = self.snapshot().await;
        if !self.current(link)
            || s.config.role != "host"
            || s.config.display_method == DisplayMethod::Signal
            || s.peer_display_method == Some(DisplayMethod::Signal)
        {
            return;
        }
        let Some(emergency) = self.switch_protection.begin_emergency(&s.device_id) else {
            return;
        };
        let observed = self.observed.subscribe();
        // Whatever moves input right now may still reach the engine later.
        let moving = self.effects.try_lock().is_err()
            || self.keyboard_pending.load(Ordering::Acquire) != 0
            || self.command_pending.load(Ordering::Acquire);
        self.fail_input_waiter(link, s.peer.as_ref().map(|peer| peer.id.clone()));
        self.inner.lock().await.state.active_device_id = Some(s.device_id.clone());
        self.trace(
            "switch.emergencyReturn",
            json!({"session":link.id,"moving":moving}),
        )
        .await;
        self.publish_control(link, None).await;
        let (this, link) = (self.clone(), link.clone());
        tokio::spawn(async move {
            tokio::join!(
                this.hold_input_here(&link, &s.device_id, moving, observed),
                this.emergency_display(&link, &s.device_id)
            );
            this.end_emergency(emergency).await;
            this.publish_control(&link, None).await;
            // Restarts the engine, so only once both are back.
            this.align_provider_edge().await;
        });
    }

    async fn end_emergency(&self, emergency: Emergency) {
        let mut i = self.inner.lock().await;
        drop(emergency);
        if !self.switch_protection.busy() && !i.state.emergency_stopping {
            i.state.switching = false;
            i.state.switch_progress = None;
        }
    }

    /// The engine has already moved the input. Do it again only when something
    /// could have taken it away since.
    async fn hold_input_here(
        &self,
        link: &Link,
        host: &str,
        moving: bool,
        mut observed: broadcast::Receiver<(u64, Transition)>,
    ) {
        let _effects = tokio::select! {
            _ = link.session.closed.cancelled() => return,
            effects = self.effects.lock() => effects,
        };
        let s = self.snapshot().await;
        let left = display_return::last_transition(&mut observed, link.id)
            .is_some_and(|last| last != host)
            || s.active_device_id.as_deref() != Some(host);
        if !(moving || left) || s.engine != "ready" || !self.current(link) {
            return;
        }
        if let Err(error) = self.inject_wait(link, host).await {
            self.log("error", &format!("{error:#}")).await;
        }
        if self.current(link) {
            self.inner.lock().await.state.active_device_id = Some(host.to_owned());
        }
    }

    async fn emergency_display(self: &Arc<Self>, link: &Arc<Link>, host: &str) {
        let permit = loop {
            self.switch_protection.wait_released().await;
            if !self.current(link) {
                return;
            }
            if let Ok(permit) = self.switch_protection.enter_return(Some(host)) {
                break permit;
            }
        };
        let s = self.snapshot().await;
        let believed_here = s.display_status == "commanded"
            && s.display_device_id.as_deref() == Some(host)
            && !self.switch_protection.display_unsettled();
        if let Some(peer) = s.peer.filter(|_| believed_here) {
            // Only a reading proves it: the monitor has buttons of its own.
            let shown = self.read_shared_source(Some(link), &peer.id).await;
            self.trace_read_failure(&shown).await;
            if shown.is_ok_and(|shown| shown == host) {
                self.switch_protection.decide_picture();
                drop(permit);
                self.keep_guarding(link.epoch, host);
                return;
            }
        }
        if let Ok(Followed::Done) = self.follow_display(permit, link, host).await {
            self.log("success", "键鼠和画面已返回键鼠提供端").await;
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
