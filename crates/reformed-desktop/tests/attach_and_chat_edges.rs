//! Edge paths of the shared-gateway attach loop and the chat submission state that the wider
//! suites leave unvisited: a permanent provider refusal, and resolving an outcome that was never
//! uncertain.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reformed_desktop::chat::{ChatState, SubmitState};
use reformed_desktop::engine::{
    AttachLoop, AttachState, Clock, Event, SharedProvider, SharedTarget,
};

/// A clock that never advances and records each back-off wait instead of sleeping.
struct StillClock {
    waits: Mutex<Vec<Duration>>,
}

impl Clock for StillClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    fn wait(&self, _events: &Receiver<Event>, delay: Duration) -> Option<Event> {
        self.waits.lock().unwrap().push(delay);
        Some(Event::Stop)
    }
}

struct PermanentRefusal {
    calls: AtomicU64,
}

impl SharedProvider for PermanentRefusal {
    fn resolve(&self) -> Result<SharedTarget, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Err("permanent: gateway process identity mismatch".to_owned())
    }
}

#[test]
fn a_permanent_refusal_stops_the_attach_loop_without_retrying() {
    let provider = Arc::new(PermanentRefusal {
        calls: AtomicU64::new(0),
    });
    let clock = Arc::new(StillClock {
        waits: Mutex::new(Vec::new()),
    });
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let attach = AttachLoop::start_with_clock(
        Arc::clone(&provider) as Arc<dyn SharedProvider>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::new(move |state: &AttachState, _target: Option<SharedTarget>| {
            let _ = tx.lock().unwrap().send(state.clone());
        }),
    );

    // The loop reports each state change; the bound only guards against a hung thread.
    let stopped = loop {
        let state = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the attach loop reports a state");
        if let AttachState::Stopped { reason } = state {
            break reason;
        }
    };
    drop(attach);

    assert_eq!(stopped, "gateway process identity mismatch");
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
    assert!(clock.waits.lock().unwrap().is_empty());
}

#[test]
fn resolving_an_outcome_that_was_never_uncertain_changes_nothing() {
    let mut chat = ChatState::new();
    assert!(matches!(chat.submit_state(), SubmitState::Idle));
    chat.resolve_uncertainty();
    assert!(matches!(chat.submit_state(), SubmitState::Idle));
}
