//! Input that only lost its own connection goes back to the peer by itself, as
//! long as the shared display still shows that computer.
use super::*;

const RESUME_READS: usize = 3;
const RESUME_FAILED: &str = "键鼠连接已恢复，但未能自动回到另一台电脑，请重新切换";

impl Runtime {
    pub(super) fn resume_input(self: &Arc<Self>, link: &Arc<Link>) {
        if self.switch_protection.pending_resume() != Some(link.id) {
            return;
        }
        let (this, link) = (self.clone(), link.clone());
        tokio::spawn(async move { this.try_resume_input(&link).await });
    }

    async fn try_resume_input(self: &Arc<Self>, link: &Arc<Link>) {
        loop {
            // A running switch decides first where input and display belong.
            self.switch_protection.wait_released().await;
            if !self.resume_wanted(link).await {
                return;
            }
            let peer = match self.shown_peer(link).await {
                Ok(Some(peer)) => peer,
                // Unreadable right now: rely on the last confirmed picture.
                Ok(None) => match self.snapshot().await {
                    s if s.display_status == "commanded" && s.shows_peer() => {
                        s.display_device_id.unwrap()
                    }
                    _ => return self.switch_protection.clear_pending_resume(),
                },
                Err(()) => return self.switch_protection.clear_pending_resume(),
            };
            let _effects = self.effects.lock().await;
            if self.switch_protection.busy() {
                continue;
            }
            if !self.resume_wanted(link).await {
                return;
            }
            let generation = link.input_generation.load(Ordering::Acquire);
            let moved = self.inject_wait(link, &peer).await;
            let lost_again = link.input_generation.load(Ordering::Acquire) != generation;
            if lost_again || !self.current(link) || self.switch_protection.emergency() {
                return;
            }
            self.switch_protection.clear_pending_resume();
            if let Err(error) = moved {
                self.trace("input.resumeFailed", json!({"error":format!("{error:#}")}))
                    .await;
                self.log("error", RESUME_FAILED).await;
                return;
            }
            self.inner.lock().await.state.active_device_id = Some(peer);
            self.trace("input.resumed", json!({"session":link.id}))
                .await;
            self.publish_control(link, None).await;
            return;
        }
    }

    async fn resume_wanted(&self, link: &Link) -> bool {
        self.switch_protection.pending_resume() == Some(link.id)
            && self.current(link)
            && !self.switch_protection.emergency()
            && self.snapshot().await.engine == "ready"
    }

    /// The peer when the shared display shows it, `None` when nobody can tell,
    /// an error when it shows this computer.
    async fn shown_peer(&self, link: &Arc<Link>) -> std::result::Result<Option<String>, ()> {
        let s = self.snapshot().await;
        let Some(peer) = &s.peer else { return Err(()) };
        let mut failed = None;
        for _ in 0..RESUME_READS {
            match self.read_shared_source(Some(link), &peer.id).await {
                Ok(source) if source == s.device_id => return Err(()),
                Ok(source) => return Ok(Some(source)),
                error => {
                    failed = Some(error);
                    tokio::time::sleep(self.switch_protection.timing.poll).await;
                }
            }
        }
        if let Some(failed) = failed {
            self.trace_read_failure(&failed).await;
        }
        Ok(None)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
