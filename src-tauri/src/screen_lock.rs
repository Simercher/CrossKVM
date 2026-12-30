//! Whether the desktop reports its screen as locked or off. GNOME ends remote
//! control in that state and refuses it until the user is back.
use std::{future::Future, sync::Arc, time::Duration};
use tokio::sync::watch;

/// How soon a lost connection to the desktop is tried again.
const RECONNECT: Duration = Duration::from_secs(1);
/// The same for a desktop that does not report its lock state at all.
const RETRY_UNAVAILABLE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct State {
    pub locked: bool,
    /// How often the screen was locked. Tells a lock that is already over.
    pub locks: u64,
}

#[derive(Clone)]
pub(crate) struct ScreenLock(Arc<watch::Sender<State>>);
impl Default for ScreenLock {
    fn default() -> Self {
        Self(Arc::new(watch::channel(State::default()).0))
    }
}
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl ScreenLock {
    pub fn set(&self, locked: bool) {
        self.0.send_if_modified(|state| {
            if state.locked == locked {
                return false;
            }
            state.locked = locked;
            state.locks += u64::from(locked);
            true
        });
    }
    pub fn state(&self) -> State {
        *self.0.borrow()
    }
    pub async fn wait(&self, reached: impl FnMut(&State) -> bool) -> State {
        // `self` holds the sender, so the channel cannot close.
        let mut changes = self.0.subscribe();
        let state = changes.wait_for(reached).await.map(|state| *state);
        state.unwrap_or_default()
    }

    /// Keeps `connect` running. It returns whether it could read the state
    /// before it failed. A state that cannot be read counts as unlocked, so
    /// that a lost connection never pauses for good.
    pub async fn follow<F: Future<Output = bool>>(&self, mut connect: impl FnMut() -> F) {
        loop {
            let was_read = connect().await;
            if !was_read {
                self.set(false);
            }
            let delay = if was_read {
                RECONNECT
            } else {
                RETRY_UNAVAILABLE
            };
            tokio::time::sleep(delay).await;
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod dbus {
    use super::*;
    use anyhow::{Context, Result};
    use futures_util::StreamExt;

    const ANSWER: Duration = Duration::from_secs(3);
    /// Reads the state again in case a signal was lost.
    const RECHECK: Duration = Duration::from_secs(5);
    /// Name, path and interface. GNOME also owns the second one, but answers
    /// `GetActive` there with an error. KDE only has the second one.
    const SERVICES: [(&str, &str, &str); 2] = [
        (
            "org.gnome.ScreenSaver",
            "/org/gnome/ScreenSaver",
            "org.gnome.ScreenSaver",
        ),
        (
            "org.freedesktop.ScreenSaver",
            "/org/freedesktop/ScreenSaver",
            "org.freedesktop.ScreenSaver",
        ),
    ];

    async fn active(proxy: &zbus::Proxy<'_>) -> Result<bool> {
        Ok(tokio::time::timeout(ANSWER, proxy.call("GetActive", &()))
            .await
            .context("GetActive timed out")??)
    }

    async fn find(connection: &zbus::Connection) -> Result<zbus::Proxy<'static>> {
        let mut failure = anyhow::anyhow!("no screen saver service");
        for (name, path, interface) in SERVICES {
            let proxy = zbus::Proxy::new(connection, name, path, interface).await?;
            match active(&proxy).await {
                Ok(_) => return Ok(proxy),
                Err(error) => failure = error.context(name),
            }
        }
        Err(failure)
    }

    /// Reports the lock state until the connection or the service is gone.
    pub(crate) async fn watch(lock: &ScreenLock, was_read: &mut bool) -> Result<()> {
        let connection = tokio::time::timeout(ANSWER, zbus::Connection::session())
            .await
            .context("session bus timed out")??;
        let proxy = find(&connection).await?;
        // Before the first reading, so that no change is missed in between.
        let mut changes = tokio::time::timeout(ANSWER, proxy.receive_signal("ActiveChanged"))
            .await
            .context("subscribing to the lock state timed out")??;
        loop {
            lock.set(active(&proxy).await?);
            *was_read = true;
            tokio::select! {
                change = changes.next() => {
                    let change = change.context("session bus connection closed")?;
                    lock.set(change.body().deserialize()?);
                }
                _ = tokio::time::sleep(RECHECK) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lost_connection_keeps_the_lock_only_until_reading_fails() {
        let lock = ScreenLock::default();
        let attempts = std::sync::atomic::AtomicU64::new(0);
        let following = lock.follow(|| async {
            // Reads "locked" and loses the connection, then cannot read at all.
            let first = attempts.fetch_add(1, std::sync::atomic::Ordering::AcqRel) == 0;
            if first {
                lock.set(true);
            }
            first
        });
        tokio::pin!(following);
        tokio::select! {
            _ = &mut following => unreachable!(),
            _ = tokio::time::sleep(RECONNECT / 2) => {}
        }
        assert!(lock.state().locked);
        tokio::select! {
            _ = &mut following => unreachable!(),
            state = tokio::time::timeout(RECONNECT * 3, lock.wait(|s| !s.locked)) => {
                assert_eq!(state.unwrap(), State { locked: false, locks: 1 });
            }
        }
    }
}
