//! Drive the same DesktopApp as the window, with the real local gateway and a
//! scripted provider. Opening history must never call the provider.
use super::{secret, start_gateway, Arc, Client, Duration, Instant, Mutex, Token};
use egui_kittest::{kittest::Queryable, Harness};
use reformed_desktop::{
    app::DesktopApp,
    bridge::{Bridge, MAX_NOTIFICATIONS},
    chat::{ChatSnapshot, SessionLifecycle},
    ui::{Screen, UiAction},
};
use serde_json::Value;

fn window(addr: std::net::SocketAddr) -> Harness<'static, DesktopApp> {
    let (client, events) = Client::new(|| {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(addr, Token::new(secret()).unwrap(), 1);
    let mut slot = Some(bridge);
    Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::build_from(&cc.egui_ctx, None, None, false)
                .with_bridge(slot.take().unwrap())
        })
}

fn until(
    h: &mut Harness<'_, DesktopApp>,
    what: &str,
    mut done: impl FnMut(&mut Harness<'_, DesktopApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        h.step();
        if done(h) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn chat(h: &mut Harness<'_, DesktopApp>) -> ChatSnapshot {
    h.state_mut().state_mut().chat.clone().unwrap()
}

fn ready(h: &mut Harness<'_, DesktopApp>, n: usize) -> String {
    until(h, "settled chat", |h| {
        let snapshot = chat(h);
        h.state_mut().state_mut().screen == Screen::Home
            && snapshot.can_submit()
            && snapshot.transcript.len() == n
            && snapshot
                .transcript
                .iter()
                .all(|m| m.status == reformed_desktop::chat::MessageStatus::Complete)
    });
    let SessionLifecycle::Ready { session_id, .. } = chat(h).lifecycle else {
        unreachable!()
    };
    session_id
}

fn click(h: &mut Harness<'_, DesktopApp>, label: &str) {
    until(h, label, |h| h.query_by_label(label).is_some());
    h.get_by_label(label).click();
    h.step();
}

fn submit(h: &mut Harness<'_, DesktopApp>, text: &str) {
    let state = h.state_mut().state_mut();
    state.composer = text.to_owned();
    state.actions.push(UiAction::Submit(text.to_owned()));
    h.step();
}

#[test]
fn a_saved_chat_reopens_in_a_fresh_window_and_continues_without_repeating_a_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let start = || runtime.block_on(start_gateway(&home, requests.clone()));
    let (addr, served) = start();
    let mut h = window(addr);
    let first = ready(&mut h, 0);
    submit(&mut h, "Wexler McGill case notes");
    assert_eq!(ready(&mut h, 2), first);
    click(&mut h, "Chats");
    until(&mut h, "saved row", |h| {
        h.query_by_label("Current chat").is_some()
    });
    click(&mut h, "New chat");
    assert_ne!(ready(&mut h, 0), first);
    assert_eq!(requests.lock().unwrap().len(), 1);
    drop(h);
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), served).await })
        .unwrap()
        .unwrap()
        .unwrap();

    let (addr, _served) = start();
    let mut h = window(addr);
    assert_ne!(ready(&mut h, 0), first);
    click(&mut h, "Chats");
    click(&mut h, "Open");
    assert_eq!(ready(&mut h, 2), first);
    let previous = chat(&mut h).transcript;
    assert_eq!(previous[0].content, "Wexler McGill case notes");
    assert_eq!(previous[1].content, "Hello wörld!");
    assert_eq!(requests.lock().unwrap().len(), 1);
    submit(&mut h, "Add a date");
    assert_eq!(ready(&mut h, 4), first);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let context = requests[1]["messages"].to_string();
    assert_eq!(context.matches("Wexler McGill case notes").count(), 1);
    assert_eq!(context.matches("Add a date").count(), 1);
}
