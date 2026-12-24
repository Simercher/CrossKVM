use super::super::display_return::tests::*;
use super::*;

/// The engine reports the key and then moves the input by itself.
async fn press(f: &Fixture) {
    f.runtime.emergency_return(&f.link().await).await;
    f.edges
        .send(Transition {
            from: PEER.into(),
            to: f.local.clone(),
            position: None,
        })
        .unwrap();
}

async fn finished(f: &Fixture) {
    until("emergency return", || async {
        !f.runtime.switch_protection.emergency() && !f.runtime.switch_protection.busy()
    })
    .await;
    // Give a wrong late reaction the chance to show up.
    tokio::time::sleep(ATTEMPT).await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    f.assert_on_controller().await;
    assert_eq!(f.injected("peer"), 0, "never sent back to the peer");
    assert_eq!(f.notice(), None, "the user asked for it");
}

#[tokio::test]
async fn it_returns_both_during_a_switch_and_right_after_one() {
    for during in [true, false] {
        let f = Fixture::new(PeerDdc::Fails).await;
        // An edge push needs its dwell time again after a switch. This does not.
        f.runtime.inner.lock().await.state.config.switch_delay_ms = 300;
        if during {
            f.flag("ignore", "1");
        }
        f.push_edge(PEER).await;
        f.wait_writes(1).await;
        if !during {
            f.released().await;
        }
        press(&f).await;
        finished(&f).await;
        assert_eq!(f.writes(), [PEER_INPUT, LOCAL_INPUT], "{during}");
    }
}

#[tokio::test]
async fn it_ends_a_requested_switch_quietly_even_before_the_input_moved() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("deaf", "peer");
    let (rt, link) = (f.runtime.clone(), f.link().await);
    let switching = tokio::spawn(async move { rt.command_switch(&link, PEER.into()).await });
    until("transfer requested", || async { f.injected("peer") == 1 }).await;
    press(&f).await;
    switching.await.unwrap().unwrap();
    until("emergency return", || async {
        !f.runtime.switch_protection.emergency()
    })
    .await;
    assert_eq!(
        f.injected("host"),
        1,
        "outlasts the transfer still under way"
    );
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    assert!(!f.writes().contains(&PEER_INPUT.to_owned()));
    f.assert_on_controller().await;
}

#[tokio::test]
async fn it_takes_input_back_when_an_older_transfer_arrives_late() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    f.flag("slow", "0.2");
    f.runtime.emergency_return(&f.link().await).await;
    f.edges
        .send(Transition {
            from: f.local.clone(),
            to: PEER.into(),
            position: None,
        })
        .unwrap();
    until("input taken back", || async { f.injected("host") >= 1 }).await;
    finished(&f).await;
}

#[tokio::test]
async fn it_brings_the_picture_home_in_input_only_mode_too() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.video("manual").await;
    f.on_peer().await;
    press(&f).await;
    finished(&f).await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
}

#[tokio::test]
async fn it_closes_the_edge_to_the_peer_once_the_picture_is_home() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.open_peer_edge().await;
    press(&f).await;
    finished(&f).await;
    f.assert_peer_edge_closed_quietly().await;
}

#[tokio::test]
async fn a_switch_it_ends_never_opens_the_edge_to_the_peer() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.open_peer_edge().await;
    *f.runtime.engine.lock().await = Some(Engine::test_with_provider_edges(Default::default()));
    f.flag("ignore", "1");
    let (rt, link) = (f.runtime.clone(), f.link().await);
    let switching = tokio::spawn(async move { rt.command_switch(&link, PEER.into()).await });
    until("command accepted", || async {
        f.runtime.snapshot().await.display_device_id.as_deref() == Some(PEER)
    })
    .await;
    press(&f).await;
    switching.await.unwrap().unwrap();
    until("emergency return", || async {
        !f.runtime.switch_protection.emergency()
    })
    .await;
    f.assert_on_controller().await;
    assert!(f.traced("engine.edgeReconfigureStarted").await.is_empty());
    assert!(!f.link().await.session.closed.is_cancelled());
}

#[tokio::test]
async fn it_sends_nothing_when_everything_is_already_here() {
    let f = Fixture::new(PeerDdc::Fails).await;
    press(&f).await;
    finished(&f).await;
    assert!(f.writes().is_empty());
}

#[tokio::test]
async fn an_unconfirmed_display_asks_the_user_to_check_it() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.flag("stuck", "");
    press(&f).await;
    until("notice", || async {
        f.notice() == Some(ReturnNotice::CheckInput)
    })
    .await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
}

#[tokio::test]
async fn a_disconnect_meanwhile_still_returns_the_display() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.push_edge(PEER).await;
    f.released().await;
    f.flag("slow", "0.1");
    f.runtime.emergency_return(&f.link().await).await;
    f.disconnect().await;
    until("emergency return", || async {
        !f.runtime.switch_protection.emergency()
    })
    .await;
    f.assert_on_controller().await;
}

#[tokio::test]
async fn the_engines_own_line_starts_it() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    let (events, rx) = mpsc::channel(4);
    let (transitions, _changes) = mpsc::channel(4);
    f.runtime.watch_engine_events(
        &f.link().await,
        rx,
        transitions,
        CancellationToken::new(),
        engine_session::EngineSide {
            peer_fingerprint: "a".repeat(64),
            host: true,
            local_device_id: f.local.clone(),
        },
    );
    let [host, peer] = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
    let line =
        format!("[2026-12-23T10:00:00] DEBUG: keyboard broadcasting off: :sb-{host}:sb-{peer}:");
    events
        .send(engine::output_event(line).unwrap())
        .await
        .unwrap();
    f.wait_writes(1).await;
    finished(&f).await;
    assert_eq!(f.writes(), [LOCAL_INPUT]);
}

#[tokio::test]
async fn a_crossing_still_queued_from_before_the_key_does_not_undo_it() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.video("manual").await;
    // With a screen of its own the peer accepts the input at any time.
    f.runtime
        .inner
        .lock()
        .await
        .state
        .peer
        .as_mut()
        .unwrap()
        .retained_display = true;
    f.on_peer().await;
    let crossed = std::time::Instant::now();
    press(&f).await;
    finished(&f).await;
    let older = Transition {
        from: f.local.clone(),
        to: PEER.into(),
        position: None,
    };
    f.runtime
        .observe_transition_at(&f.link().await, older, crossed)
        .await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
}

#[tokio::test]
async fn it_commands_the_display_unless_a_reading_shows_it_here() {
    let f = Fixture::new(PeerDdc::Fails).await;
    // Somebody used the buttons on the monitor, and it cannot be read now.
    f.flag("current", PEER_INPUT);
    f.flag("unreadable", "");
    press(&f).await;
    f.wait_writes(1).await;
    assert_eq!(f.writes()[0], LOCAL_INPUT);
    until("picture", || async { f.picture() == LOCAL_INPUT }).await;
}
