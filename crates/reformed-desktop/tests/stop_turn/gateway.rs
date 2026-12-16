//! Stop against a scripted gateway: the interrupt the bridge sends and what the window shows.
use super::*;

fn turn_event(kind: &str, seq: u64, admission: &str, payload: Value) -> Message {
    event_frame(json!({
        "type": kind,
        "session_id": "s-stop",
        "seq": seq,
        "replay_epoch": "ep-stop",
        "admission_id": admission,
        "payload": payload,
    }))
}

/// Streams "Partial" for each prompt and holds it, except "finish", which completes at
/// once. `session.interrupt` ends the held turn as `interrupted`; the first one after the
/// prompt "refuse once" is refused, and after "end first" the turn's end goes out before the
/// interrupt's answer.
fn stop_script(mut ws: Ws, log: Log, _conn: usize) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        ws.send(ready_with_epoch("ep-stop")).await.unwrap();
        let (mut seq, mut turn, mut refuse, mut end_first) = (0, 0, false, false);
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = &req["id"];
            let method = req["method"].as_str().unwrap();
            log.push(format!("{method} {}", req["params"]));
            match method {
                "session.create" => {
                    ws.send(rpc_reply(id, json!({"session_id": "s-stop"})))
                        .await
                        .unwrap();
                }
                "prompt.submit" => {
                    turn += 1;
                    let admission = format!("adm-{turn}");
                    let text = req["params"]["text"].as_str().unwrap();
                    refuse = text == "refuse once";
                    end_first = text == "end first";
                    let receipt = json!({"admission_id": admission, "status": "started"});
                    ws.send(rpc_reply(id, receipt)).await.unwrap();
                    let frames = if text == "finish" {
                        vec![(
                            "message.complete",
                            json!({"text": "Done", "status": "complete"}),
                        )]
                    } else {
                        vec![
                            ("message.start", json!({})),
                            ("message.delta", json!({"text": "Partial"})),
                        ]
                    };
                    for (kind, payload) in frames {
                        seq += 1;
                        ws.send(turn_event(kind, seq, &admission, payload))
                            .await
                            .unwrap();
                    }
                }
                "session.interrupt" => {
                    if std::mem::take(&mut refuse) {
                        ws.send(rpc_error(id, 4004, "session not found"))
                            .await
                            .unwrap();
                        continue;
                    }
                    seq += 1;
                    let payload =
                        json!({"text": "Partial", "status": "interrupted", "partial": true});
                    let admission = format!("adm-{turn}");
                    let end = turn_event("message.complete", seq, &admission, payload);
                    let answer = rpc_reply(id, json!({"ok": true}));
                    let mut frames = [answer, end];
                    if end_first {
                        frames.reverse();
                    }
                    for frame in frames {
                        ws.send(frame).await.unwrap();
                    }
                }
                _ => ws.send(rpc_reply(id, json!({}))).await.unwrap(),
            }
        }
    })
}

fn connected(fake: &Fake) -> Bridge {
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = bridge_for(client, events);
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("the session is ready", || {
        bridge.chat_snapshot().can_submit()
    });
    bridge
}

fn interrupts(log: &Log) -> Vec<String> {
    log.lines()
        .into_iter()
        .filter(|line| line.starts_with("session.interrupt"))
        .collect()
}

fn expected_interrupt(log: &Log) -> String {
    let lines = log.lines();
    let submitted = lines
        .iter()
        .find_map(|line| line.strip_prefix("prompt.submit "))
        .unwrap();
    let prompt: Value = serde_json::from_str(submitted).unwrap();
    let id = prompt["submission_id"].as_str().unwrap();
    let target = json!({"session_id": "s-stop", "submission_id": id});
    format!("session.interrupt {target}")
}

#[test]
fn the_bridge_sends_one_interrupt_for_its_streaming_turn_and_none_after_it_ends() {
    let fake = Fake::start(Behaviour::default(), stop_script);
    let bridge = connected(&fake);
    assert!(!bridge.stop_turn(), "an idle chat has nothing to stop");
    bridge.submit_prompt("hold").unwrap();
    wait_until("the partial reply", || {
        let chat = bridge.chat_snapshot();
        matches!(chat.submit, SubmitState::Streaming { .. })
            && chat.transcript.iter().any(|m| m.content == "Partial")
    });
    assert!(bridge.stop_turn());
    assert!(
        !bridge.stop_turn(),
        "a pending or ended turn sends nothing more"
    );
    wait_until("the stopped turn", || {
        bridge.chat_snapshot().submit == SubmitState::Idle
    });
    let chat = bridge.chat_snapshot();
    assert!(!chat.stopping);
    assert_eq!(chat.last_error, None);
    let partial = chat
        .transcript
        .iter()
        .find(|m| m.role == Role::Assistant)
        .unwrap();
    assert_eq!(
        (partial.content.as_str(), partial.status),
        ("Partial", MessageStatus::Complete)
    );
    assert!(chat
        .transcript
        .iter()
        .any(|m| m.role == Role::System && m.content == "Stopped"));
    assert!(!bridge.stop_turn(), "the turn has ended");

    // Requests share one socket in order: any stop sent before this prompt is logged first.
    bridge.submit_prompt("finish").unwrap();
    fake.log.wait_for(r#""text":"finish""#);
    wait_until("the next reply", || {
        let chat = bridge.chat_snapshot();
        chat.submit == SubmitState::Idle && chat.transcript.iter().any(|m| m.content == "Done")
    });
    assert_eq!(interrupts(&fake.log), [expected_interrupt(&fake.log)]);
}

#[test]
fn a_turn_that_ends_before_its_interrupts_answer_settles_once_and_the_next_turn_runs() {
    let fake = Fake::start(Behaviour::default(), stop_script);
    let bridge = connected(&fake);
    bridge.submit_prompt("end first").unwrap();
    wait_until("the partial reply", || {
        let chat = bridge.chat_snapshot();
        matches!(chat.submit, SubmitState::Streaming { .. })
            && chat.transcript.iter().any(|m| m.content == "Partial")
    });
    assert!(bridge.stop_turn());
    wait_until("the stopped turn", || {
        bridge.chat_snapshot().submit == SubmitState::Idle
    });

    // The answer, behind the end on the socket, changes nothing and stops no later turn.
    bridge.submit_prompt("finish").unwrap();
    wait_until("the next reply", || {
        let chat = bridge.chat_snapshot();
        chat.submit == SubmitState::Idle && chat.transcript.iter().any(|m| m.content == "Done")
    });
    let chat = bridge.chat_snapshot();
    assert!(!chat.stopping);
    assert_eq!(chat.last_error, None);
    let stopped = |m: &&ChatMessage| m.role == Role::System && m.content == "Stopped";
    assert_eq!(chat.transcript.iter().filter(stopped).count(), 1);
    assert_eq!(interrupts(&fake.log), [expected_interrupt(&fake.log)]);
}

fn step_until(
    window: &mut Harness<'static, DesktopApp>,
    what: &str,
    done: impl Fn(&Harness<'static, DesktopApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        window.step();
        if done(window) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_refused_stop_leaves_the_reply_running_and_offers_stop_again() {
    let fake = Fake::start(Behaviour::default(), stop_script);
    let bridge = std::cell::RefCell::new(Some(connected(&fake)));
    let mut window = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::new(ui::setup(&cc.egui_ctx, None), false)
                .with_bridge(bridge.borrow_mut().take().unwrap())
        });
    window.step();
    window.state_mut().state_mut().composer = "refuse once".into();
    window.step();
    window.get_by_label("Send").click();
    step_until(&mut window, "the partial reply", |w| {
        w.query_by_label("Assistant: Partial ...").is_some()
    });

    window.get_by_label(STOP).click();
    let refused = "Error: Could not stop the reply. session not found";
    step_until(&mut window, "the refusal", |w| {
        w.query_by_label(refused).is_some()
    });
    let chat = window.state_mut().state_mut().chat.clone().unwrap();
    assert!(
        matches!(chat.submit, SubmitState::Streaming { .. }),
        "{chat:?}"
    );
    assert!(!chat.stopping);
    assert!(!window.get_by_label(STOP).accesskit_node().is_disabled());
    window.get_by_label("Assistant: Partial ...");

    window.get_by_label(STOP).click();
    step_until(&mut window, "the stopped turn", |w| {
        w.query_by_label("System: Stopped").is_some()
    });
    let chat = window.state_mut().state_mut().chat.clone().unwrap();
    assert!(chat.can_submit(), "{chat:?}");
    assert_eq!(chat.last_error, None);
    window.get_by_label("Assistant: Partial");
    assert!(window.query_by_label(refused).is_none());
    assert_eq!(
        interrupts(&fake.log),
        vec![expected_interrupt(&fake.log); 2]
    );
}
