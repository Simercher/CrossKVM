use super::super::display_return::tests::*;
use super::*;

async fn settled(f: &Fixture) {
    f.released().await;
    tokio::time::sleep(ATTEMPT).await;
}

#[tokio::test]
async fn losing_only_the_input_keeps_the_display_and_input_goes_back_by_itself() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.input_connection(false).await;
    settled(&f).await;
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    assert!(f.writes().is_empty());
    assert_eq!(f.notice(), None);
    f.input_connection(true).await;
    until("input back on the peer", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
    settled(&f).await;
    assert_eq!(f.injected("peer"), 1);
    assert_eq!(f.active().await.as_deref(), Some(PEER));
    assert!(f.writes().is_empty());
}

#[tokio::test]
async fn an_unreadable_display_relies_on_the_last_confirmed_picture() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.on_peer().await;
    f.input_connection(false).await;
    f.flag("unreadable", "");
    f.input_connection(true).await;
    until("input back on the peer", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
    let failures = f.traced("display.readFailed").await;
    assert_eq!(failures.len(), 1, "once, not once per reading");
}

#[tokio::test]
async fn losing_only_the_input_during_a_switch_does_not_stop_the_display() {
    for (command, back_during_switch) in [(false, false), (false, true), (true, false)] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.flag("ignore", "1");
        let switching = if command {
            let (rt, link) = (f.runtime.clone(), f.link().await);
            Some(tokio::spawn(async move {
                rt.command_switch(&link, PEER.into()).await
            }))
        } else {
            f.push_edge(PEER).await;
            None
        };
        f.wait_writes(1).await;
        f.input_connection(false).await;
        if back_during_switch {
            f.input_connection(true).await;
        }
        f.released().await;
        if let Some(switching) = switching {
            switching.await.unwrap().unwrap();
        }
        assert_eq!(f.writes(), [PEER_INPUT, PEER_INPUT]);
        assert_eq!(f.picture(), PEER_INPUT);
        assert_eq!(f.notice(), None);
        if !back_during_switch {
            assert_eq!(f.active().await.as_ref(), Some(&f.local));
            f.input_connection(true).await;
        }
        until("input back on the peer", || async {
            f.active().await.as_deref() == Some(PEER)
        })
        .await;
    }
}

#[tokio::test]
async fn losing_the_input_before_it_arrived_still_moves_the_display() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("deaf", "peer");
    let (rt, link) = (f.runtime.clone(), f.link().await);
    let switching = tokio::spawn(async move { rt.command_switch(&link, PEER.into()).await });
    until("transfer requested", || async { f.injected("peer") == 1 }).await;
    f.input_connection(false).await;
    switching.await.unwrap().unwrap();
    assert_eq!(f.picture(), PEER_INPUT);
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
    std::fs::remove_file(f.file("deaf")).unwrap();
    f.input_connection(true).await;
    until("input on the peer", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
}

#[tokio::test]
async fn a_display_that_fails_meanwhile_returns_both_and_nothing_resumes() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.flag("ignore", "2");
    f.push_edge(PEER).await;
    f.wait_writes(1).await;
    f.input_connection(false).await;
    f.released().await;
    until("return", || async {
        f.notice() == Some(ReturnNotice::Returned)
    })
    .await;
    f.assert_on_controller().await;
    f.input_connection(true).await;
    settled(&f).await;
    assert_eq!(f.injected("peer"), 0);
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
}

#[tokio::test]
async fn a_pending_resume_ends_when_the_situation_changes() {
    for reason in [
        "monitor buttons",
        "switch home",
        "emergency",
        "stop",
        "disconnect",
    ] {
        let f = Fixture::new(PeerDdc::Fails).await;
        f.on_peer().await;
        let link = f.link().await;
        f.input_connection(false).await;
        assert!(f.runtime.switch_protection.pending_resume().is_some());
        match reason {
            "monitor buttons" => f.flag("current", LOCAL_INPUT),
            // Bringing the picture home works while the input is away.
            "switch home" => f
                .runtime
                .command_switch(&link, f.local.clone())
                .await
                .unwrap(),
            "emergency" => {
                f.runtime.emergency_return(&link).await;
                until("return", || async { f.picture() == LOCAL_INPUT }).await;
            }
            "stop" => f.runtime.stop().await.unwrap(),
            _ => f.disconnect().await,
        }
        f.runtime
            .engine_connection_changed(&link, "connectionState=Connected")
            .await;
        settled(&f).await;
        assert!(
            f.runtime.switch_protection.pending_resume().is_none(),
            "{reason}"
        );
        assert_eq!(f.injected("peer"), 0, "{reason}");
        assert_eq!(f.picture(), LOCAL_INPUT, "{reason}");
    }
}

#[tokio::test]
async fn a_crossing_by_the_user_ends_a_pending_resume() {
    let f = Fixture::new(PeerDdc::Fails).await;
    f.video("manual").await;
    {
        let mut i = f.runtime.inner.lock().await;
        i.state.config.retained_display_id = "internal".into();
        i.state.peer.as_mut().unwrap().retained_display = true;
    }
    f.on_peer().await;
    f.input_connection(false).await;
    f.flag("slow-read", "0.5");
    f.input_connection(true).await;
    f.push_edge(PEER).await;
    until("crossed", || async {
        f.active().await.as_deref() == Some(PEER)
    })
    .await;
    f.push_edge(&f.local).await;
    until("crossed back", || async {
        f.active().await.as_ref() == Some(&f.local)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(f.injected("peer"), 0);
    assert_eq!(f.active().await.as_ref(), Some(&f.local));
}
