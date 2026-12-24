//! Everything that ends the lock without the user asking for it, with and
//! without Game Mode.
use super::super::display_return::tests::{until, Fixture, PeerDdc, PEER};
use super::game_mode::tests::{Fake, Lock};
use super::tests::chosen;
use super::*;

const OFF: Lock = Lock {
    locked: false,
    game: false,
};

/// Locked before, and then with Game Mode as well.
async fn fake(game: bool) -> Fake {
    let f = Fake::new(true).await;
    if game {
        f.rt.set_game_mode(true).await.unwrap();
    }
    f.until("start", true, game).await;
    f.settle().await;
    f
}

fn assert_one_notice(f: &Fake, first: u64, game: bool) {
    let news = game.then_some(false);
    assert_eq!(f.notices(), first + 1);
    assert_eq!(f.rt.edge_lock_notices().borrow().game_mode, news);
    assert!(game || !f.rt.edge_lock_notices().borrow().locked);
}

#[tokio::test]
async fn a_return_ends_both_with_one_command_and_one_notice() {
    for game in [false, true] {
        for kind in ["switch", "jump"] {
            let f = fake(game).await;
            f.moved("switch", true).await;
            f.settle().await;
            f.until("on the other computer", true, game).await;
            let (first, sent) = (f.notices(), f.calls());
            f.moved(kind, false).await;
            f.until(kind, false, false).await;
            f.settle().await;
            f.rt.reconcile_edge_lock().await;
            assert_eq!(f.calls(), format!("{sent}lock-off\n"), "{kind}");
            assert_one_notice(&f, first, game);
            assert!(!chosen(&f.rt));
        }
    }
}

#[tokio::test]
async fn a_return_ends_a_request_from_before_it_but_not_one_from_after_it() {
    for game in [false, true] {
        for before in [false, true] {
            let f = Fake::new(false).await;
            let held = f.rt.edge_lock.changes.lock().await;
            if !before {
                f.rt.input_returned();
            }
            let rt = f.rt.clone();
            let request = tokio::spawn(async move {
                if game {
                    rt.set_game_mode(true).await
                } else {
                    rt.set_edge_lock(true).await
                }
            });
            f.settle().await;
            if before {
                f.rt.input_returned();
            }
            drop(held);
            request.await.unwrap().unwrap();
            f.settle().await;
            f.rt.reconcile_edge_lock().await;
            f.until("request", !before, game && !before).await;
        }
    }
}

/// The request is applied before the background task of the return runs.
#[tokio::test]
async fn a_return_leaves_a_lock_alone_that_was_already_turned_on_again() {
    for game in [false, true] {
        let f = fake(game).await;
        let held = f.rt.edge_lock.changes.lock().await;
        f.rt.input_returned();
        let asked = f.rt.edge_lock.choice.moment();
        if game {
            f.rt.change_game_mode(true, asked).await.unwrap();
        } else {
            f.rt.change_edge_lock(true, asked).await.unwrap();
        }
        let sent = f.calls();
        drop(held);
        f.settle().await;
        f.rt.reconcile_edge_lock().await;
        f.until("asked for again", true, game).await;
        assert_eq!(f.calls(), sent);
        assert!(chosen(&f.rt));
    }
}

#[tokio::test]
async fn a_return_also_ends_a_lock_that_was_never_confirmed() {
    let f = Fake::new(false).await;
    f.silent.store(true, Ordering::Release);
    assert!(f.rt.set_edge_lock(true).await.is_err());
    f.silent.store(false, Ordering::Release);
    f.moved("switch", false).await;
    f.until("unconfirmed", false, false).await;
}

#[tokio::test]
async fn an_unconfirmed_end_stays_shown_reports_one_error_and_can_be_repeated() {
    for game in [false, true] {
        let f = fake(game).await;
        f.silent.store(true, Ordering::Release);
        f.moved("switch", false).await;
        until("error", || async {
            f.rt.snapshot().await.last_error.is_some()
        })
        .await;
        assert_eq!(f.shown().await, Lock { locked: true, game });
        let sent = f.calls();
        f.rt.reconcile_edge_lock().await;
        assert_eq!(f.calls(), sent, "no retry by itself");
        f.silent.store(false, Ordering::Release);
        if game {
            f.rt.toggle_game_mode().await.unwrap();
        } else {
            f.rt.toggle_edge_lock().await.unwrap();
        }
        f.until("repeated", false, false).await;
    }
}

#[tokio::test]
async fn an_end_that_could_not_be_sent_changes_nothing_by_itself() {
    for game in [false, true] {
        let f = fake(game).await;
        let helper = f.rt.platform.resources.join("native/bin/mac-hotkey");
        std::fs::write(
            helper,
            "#!/bin/sh\necho x >> \"$0.tries\"\necho 需要辅助功能权限 >&2; exit 3\n",
        )
        .unwrap();
        f.moved("switch", false).await;
        until("error", || async {
            f.rt.snapshot().await.last_error.is_some()
        })
        .await;
        f.rt.reconcile_edge_lock().await;
        let tries = f.rt.platform.resources.join("native/bin/mac-hotkey.tries");
        assert_eq!(std::fs::read_to_string(tries).unwrap(), "x\n");
        f.until("still locked", true, game).await;
        // The next engine is not locked again.
        assert!(!f.rt.edge_lock_for_launch().await);
        assert_eq!(f.shown().await, OFF);
    }
}

#[tokio::test]
async fn a_disconnect_and_a_stop_end_both_with_one_notice() {
    for game in [false, true] {
        for end in ["disconnect", "lost input first", "exited", "stop"] {
            let f = fake(game).await;
            let (first, sent) = (f.notices(), f.calls());
            let link = f.rt.link.lock().await.clone().unwrap();
            match end {
                "stop" => f.rt.stop().await.unwrap(),
                _ => {
                    match end {
                        "lost input first" => {
                            f.rt.engine_connection_changed(&link, "retryIn=1").await;
                        }
                        "exited" => {
                            f.rt.inner.lock().await.state.engine = "error".into();
                            f.rt.reconcile_edge_lock().await;
                        }
                        _ => {}
                    }
                    link.session.close();
                    f.rt.cleanup_session(1, 1).await;
                }
            }
            f.rt.reconcile_edge_lock().await;
            assert_eq!(f.shown().await, OFF, "{end}");
            assert_one_notice(&f, first, game);
            assert_eq!(f.calls(), sent, "{end}: no engine to command");
            assert!(!f.rt.edge_lock_for_launch().await, "{end}");
        }
    }
}

#[tokio::test]
async fn a_connection_attempt_that_never_connected_keeps_the_lock() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.runtime.inner.lock().await.state.engine = "starting".into();
    f.runtime.set_edge_lock(true).await.unwrap();
    let first = f.runtime.edge_lock_notices().borrow().sequence;
    f.input_connection(false).await;
    f.disconnect().await;
    f.runtime.reconcile_edge_lock().await;
    assert!(f.runtime.snapshot().await.edge_locked);
    assert!(f.runtime.edge_lock_for_launch().await);
    assert_eq!(f.runtime.edge_lock_notices().borrow().sequence, first);
}

#[tokio::test]
async fn a_lock_without_effect_ends_without_a_notice() {
    for case in ["client", "display only"] {
        let f = Fake::new(true).await;
        {
            let config = &mut f.rt.inner.lock().await.state.config;
            match case {
                "client" => config.role = "client".into(),
                _ => config.mode = OperationMode::DisplayOnly,
            }
        }
        let first = f.notices();
        f.rt.stop().await.unwrap();
        assert_eq!(f.notices(), first, "{case}");
        assert_eq!(f.shown().await, OFF, "{case}");
    }
}

/// The engine that the app starts again fails here, but its settings are
/// written before that.
#[tokio::test]
async fn an_engine_restarted_by_the_app_is_locked_unless_the_input_returned() {
    for (away, goes_back, locked) in [
        (false, false, true),
        (true, true, true),
        (true, false, false),
    ] {
        let f = Fixture::new(PeerDdc::Fails).await;
        crate::engine::identity(&f.runtime.directory).unwrap();
        f.runtime.inner.lock().await.state.engine = "stopped".into();
        f.runtime.set_edge_lock(true).await.unwrap();
        assert!(f.runtime.edge_lock_for_launch().await);
        f.input_connection(true).await;
        f.open_peer_edge().await;
        if away {
            f.on_peer().await;
        }
        let first = f.runtime.edge_lock_notices().borrow().sequence;
        // The picture moved here, which closes the edge to the other computer.
        f.runtime.inner.lock().await.state.display_device_id = Some(f.local.clone());
        let link = f.link().await;
        f.runtime
            .sync_windows_provider_edge(&link, goes_back.then_some(PEER))
            .await;
        let case = format!("away {away}, goes back {goes_back}");
        let settings =
            std::fs::read_to_string(f.runtime.directory.join("deskflow/Deskflow.conf")).unwrap();
        assert!(
            settings.contains(&format!("defaultLockToComputerState={locked}\n")),
            "{case}"
        );
        assert_eq!(f.runtime.snapshot().await.edge_locked, locked, "{case}");
        let notices = f.runtime.edge_lock_notices().borrow().sequence;
        assert_eq!(notices, first + u64::from(!locked), "{case}");
    }
}

#[tokio::test]
async fn an_engine_that_starts_just_after_a_return_stays_unlocked() {
    for game in [false, true] {
        let f = fake(game).await;
        let first = f.notices();
        let sent = f.calls();
        let held = f.rt.edge_lock.changes.lock().await;
        f.rt.input_returned();
        assert!(!f.rt.edge_lock_for_launch().await);
        *f.state.lock().unwrap() = OFF;
        drop(held);
        f.settle().await;
        f.rt.reconcile_edge_lock().await;
        f.until("new engine", false, false).await;
        assert_eq!(f.calls(), sent);
        assert_one_notice(&f, first, game);
    }
}

#[tokio::test]
async fn a_return_while_the_engine_connects_ends_both_at_the_latest_when_it_is_connected() {
    for game in [false, true] {
        let f = fake(game).await;
        let first = f.notices();
        f.rt.inner.lock().await.state.engine = "starting".into();
        f.silent.store(true, Ordering::Release);
        f.rt.input_returned();
        f.rt.reconcile_edge_lock().await;
        assert_eq!(f.shown().await, Lock { locked: true, game });
        assert_eq!(f.rt.snapshot().await.last_error, None);
        f.silent.store(false, Ordering::Release);
        f.rt.inner.lock().await.state.engine = "ready".into();
        f.rt.reconcile_edge_lock().await;
        f.until("connected", false, false).await;
        assert_one_notice(&f, first, game);
    }
}

#[tokio::test]
async fn waking_up_ends_both_with_one_notice() {
    for game in [false, true] {
        let f = fake(game).await;
        let first = f.notices();
        // The engine creates its server again, locked as launched.
        *f.state.lock().unwrap() = Lock {
            locked: true,
            game: false,
        };
        f.line("resume").await;
        f.line("default computer lock is on, locking cursor to computer")
            .await;
        f.settle().await;
        f.rt.reconcile_edge_lock().await;
        f.until("resume", false, false).await;
        assert_one_notice(&f, first, game);
        assert!(!chosen(&f.rt));
    }
}
