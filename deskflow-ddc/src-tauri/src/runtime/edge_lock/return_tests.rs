//! The lock together with everything that brings input and display back.
use super::super::display_return::tests::*;
use super::tests::chosen;
use super::*;
use crate::system_events::Event;

const LOCKED_LINE: &str = "[t] INFO: cursor locked to current computer";

const UNLOCKED_LINE: &str = "[t] INFO: cursor unlocked from current computer";

/// A connected session whose engine started with the lock.
async fn locked() -> Fixture {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.inner.lock().await.state.engine = "stopped".into();
    f.runtime.set_edge_lock(true).await.unwrap();
    assert!(f.runtime.edge_lock_for_launch().await);
    f.input_connection(true).await;
    f.runtime.start_edge_lock();
    f
}

/// Shown, wanted and known to the engine as locked, without any lock command.
async fn assert_still_locked(f: &Fixture) {
    assert!(f.runtime.snapshot().await.edge_locked && chosen(&f.runtime));
    assert_eq!(
        *f.runtime.edge_lock.engine.borrow(),
        EngineLock::Known(true)
    );
    assert_eq!(f.injected("lock-on") + f.injected("lock-off"), 0);
}

/// The engine is gone and the lock with it, so there was nothing to command.
async fn assert_ended_with_the_engine(f: &Fixture) {
    assert!(!f.runtime.snapshot().await.edge_locked && !chosen(&f.runtime));
    assert_eq!(f.injected("lock-on") + f.injected("lock-off"), 0);
}

/// The engine double moves the input without a log line, so report it here.
async fn report_the_return(f: &Fixture) {
    assert_still_locked(f).await;
    f.runtime.input_returned();
    until("unlock command", || async { f.injected("lock-off") == 1 }).await;
    assert!(f.runtime.snapshot().await.edge_locked, "not confirmed yet");
    f.runtime.observe_edge_lock(UNLOCKED_LINE).await;
    assert!(!f.runtime.snapshot().await.edge_locked && !chosen(&f.runtime));
}

#[tokio::test]
async fn the_emergency_return_works_while_locked_and_only_then_ends_the_lock() {
    for during_switch in [false, true] {
        let f = locked().await;
        let link = f.link().await;
        let switching = if during_switch {
            f.flag("ignore", "1");
            let (rt, link) = (f.runtime.clone(), link.clone());
            let task = tokio::spawn(async move { rt.command_switch(&link, PEER.into()).await });
            f.wait_writes(1).await;
            Some(task)
        } else {
            f.on_peer().await;
            None
        };
        f.runtime.emergency_return(&link).await;
        f.edges
            .send(Transition {
                from: PEER.into(),
                to: f.local.clone(),
                position: None,
            })
            .unwrap();
        until("emergency return", || async {
            !f.runtime.switch_protection.emergency() && !f.runtime.switch_protection.busy()
        })
        .await;
        if let Some(switching) = switching {
            switching.await.unwrap().unwrap();
        }
        assert_eq!(f.active().await.as_ref(), Some(&f.local));
        f.assert_on_controller().await;
        report_the_return(&f).await;
    }
}

#[tokio::test]
async fn a_failed_switch_a_disconnect_and_a_stop_return_both_and_end_the_lock() {
    for end in ["failed switch", "disconnect", "stop"] {
        let f = locked().await;
        match end {
            "failed switch" => {
                f.flag("ignore", "2");
                let link = f.link().await;
                assert!(f.runtime.command_switch(&link, PEER.into()).await.is_err());
                assert_eq!(f.active().await.as_ref(), Some(&f.local));
            }
            "disconnect" => {
                f.on_peer().await;
                f.disconnect().await;
            }
            _ => {
                f.on_peer().await;
                f.runtime.stop().await.unwrap();
            }
        }
        assert_eq!(f.writes().last().unwrap(), LOCAL_INPUT, "{end}");
        f.assert_on_controller().await;
        if end == "failed switch" {
            report_the_return(&f).await;
        } else {
            assert_ended_with_the_engine(&f).await;
        }
    }
}

#[tokio::test]
async fn sleeping_while_locked_returns_the_display_after_waking_and_ends_the_lock() {
    let f = locked().await;
    f.on_peer().await;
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
    f.runtime.system_events.emit(Event::Wake);
    f.runtime.topology_ready.send_replace(true);
    f.runtime.system_events.emit(Event::ScreenWake);
    tokio::time::timeout(Duration::from_secs(10), cleanup)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.writes(), [LOCAL_INPUT]);
    f.assert_on_controller().await;
    assert_ended_with_the_engine(&f).await;
}

#[tokio::test]
async fn input_that_only_lost_its_connection_ends_the_lock_and_still_goes_back_by_itself() {
    let f = locked().await;
    f.on_peer().await;
    f.input_connection(false).await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    report_the_return(&f).await;
    f.input_connection(true).await;
    until("input back on the peer", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
    assert_eq!(f.injected("peer"), 1);
    assert!(f.writes().is_empty());
    assert!(!f.runtime.snapshot().await.edge_locked);
}

#[tokio::test]
async fn a_crossing_cancelled_by_the_lock_changes_nothing_else() {
    for locked_before in [true, false] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.video("manual").await;
        // Input-only edges are open towards a peer with a screen of its own.
        let mut state = f.runtime.inner.lock().await;
        state.state.peer.as_mut().unwrap().retained_display = true;
        drop(state);
        let link = f.link().await;
        let protection = &f.runtime.switch_protection;
        // Input waits for its way back, and the peer may still run an old command.
        protection.set_pending_resume(link.id);
        let _unanswered = protection.peer_write_started(PEER);
        let decision = protection.picture_decision();
        if locked_before {
            f.runtime.observe_edge_lock(LOCKED_LINE).await;
        }
        let crossing = {
            let (rt, link) = (f.runtime.clone(), link.clone());
            tokio::spawn(async move { rt.keyboard_switch(&link, PEER.into(), Some(0.5)).await })
        };
        if !locked_before {
            until("pointer pushed", || async {
                std::fs::read_to_string(f.file("mac-hotkey.calls"))
                    .is_ok_and(|calls| calls.contains("pointer"))
            })
            .await;
            f.runtime.observe_edge_lock(LOCKED_LINE).await;
        }
        crossing.await.unwrap().unwrap();
        assert!(!protection.busy() && !protection.settling());
        assert_eq!(protection.pending_resume(), Some(link.id));
        assert_eq!(protection.picture_decision(), decision);
        assert!(protection.peer_may_still_leave(&f.local));
        assert_eq!(f.runtime.keyboard_pending.load(Ordering::Acquire), 0);
        assert!(!f.runtime.snapshot().await.switching);
        assert_eq!(f.active().await.as_ref(), Some(&f.local));
        assert!(f.writes().is_empty());
        // A deliberate switch is not held up by what the crossing left behind.
        f.runtime.command_switch(&link, PEER.into()).await.unwrap();
        assert_eq!(f.active().await.as_deref(), Some(PEER));
        assert_eq!(f.picture(), PEER_INPUT);
    }
}

/// The engine is stopped first, while a running switch still returns the display.
#[tokio::test]
async fn the_lock_can_be_changed_while_a_lost_connection_is_cleaned_up() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.input_connection(true).await;
    f.runtime.start_edge_lock();
    f.flag("ignore", "9");
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    f.link().await.session.close();
    let rt = f.runtime.clone();
    let cleanup = tokio::spawn(async move { rt.cleanup_session(1, 1).await });
    f.wait_writes(2).await;
    assert!(f.runtime.snapshot().await.connected, "still cleaning up");
    assert!(f.runtime.edge_lock_shortcut().await.is_some());
    f.runtime.set_edge_lock(true).await.unwrap();
    assert!(f.runtime.snapshot().await.connected, "still cleaning up");
    cleanup.await.unwrap();
    assert!(f.runtime.snapshot().await.edge_locked && chosen(&f.runtime));
    assert_eq!(f.injected("lock-on"), 0, "there is no engine to command");
}
