use super::*;

#[test]
fn a_pin_survives_archive_and_restart_without_spending_a_draft_or_sending_a_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    let original = ready(&mut h, 0);
    submit(&mut h, "Quarterly planning");
    ready(&mut h, 2);
    click(&mut h, "Chats");
    click(&mut h, "Pin Quarterly planning");
    click(&mut h, "Pinned");
    assert!(h
        .query_by_label("No pinned chats. Choose Pin beside an active chat.")
        .is_none());
    click(&mut h, "Archive Quarterly planning");
    until(&mut h, "empty pins", |h| {
        h.query_by_label("No pinned chats. Choose Pin beside an active chat.")
            .is_some()
    });
    drop(h);
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), served).await })
        .unwrap()
        .unwrap()
        .unwrap();

    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    ready(&mut h, 0);
    h.state_mut().state_mut().composer = "Unsent question".into();
    click(&mut h, "Chats");
    click(&mut h, "Archived");
    assert!(h.query_by_label("No archived chats.").is_none());
    click(&mut h, "Restore Quarterly planning");
    until(&mut h, "empty archive", |h| {
        h.query_by_label("No archived chats.").is_some()
    });
    click(&mut h, "Pinned");
    click(&mut h, "Unpin Quarterly planning");
    click(&mut h, "Active");
    until(&mut h, "the draft still blocks switching chats", |h| {
        h.query_by_label("Open Quarterly planning")
            .is_some_and(|node| node.accesskit_node().is_disabled())
    });
    assert_eq!(h.state_mut().state_mut().composer, "Unsent question");
    h.state_mut().state_mut().composer.clear();
    click(&mut h, "Open Quarterly planning");
    assert_eq!(ready(&mut h, 2), original);
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn a_stale_window_cannot_archive_a_chat_after_a_pin_change() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (listener, gateway) =
        runtime.block_on(super::super::configured_gateway(&home, requests.clone()));
    let addr = listener.local_addr().unwrap();
    let _served = runtime.spawn(hermes_desktop_gateway::serve_child(
        listener,
        secret(),
        gateway,
    ));
    let mut writer = window(addr);
    ready(&mut writer, 0);
    submit(&mut writer, "Latest outline");
    ready(&mut writer, 2);
    let mut reader = window(addr);
    ready(&mut reader, 0);
    click(&mut reader, "Chats");
    until(&mut reader, "original version", |h| {
        h.query_by_label("Pin Latest outline").is_some()
    });
    click(&mut writer, "Chats");
    click(&mut writer, "Pin Latest outline");
    until(&mut writer, "pin saved", |h| {
        h.query_by_label("Unpin Latest outline").is_some()
    });
    click(&mut reader, "Archive Latest outline");
    until(&mut reader, "stale edit refused", |h| {
        h.query_by_label("That saved chat changed. Refresh and choose it again.")
            .is_some()
    });
    click(&mut reader, "Refresh");
    until(&mut reader, "still active and pinned", |h| {
        h.query_by_label("Unpin Latest outline").is_some()
    });
    assert_eq!(requests.lock().unwrap().len(), 1);
}
