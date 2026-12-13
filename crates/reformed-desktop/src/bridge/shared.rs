//! Shared persistent gateway attachment wiring for [`super::Bridge`].

use std::sync::{Arc, Mutex};

use crate::client::{Client, Options};
use crate::engine::{AttachLoop, AttachState, GatewayOwnership, SharedProvider};

use super::dispatch::Dispatcher;
use super::{spawn_consumer, Bridge, BridgeState, Status, MAX_NOTIFICATIONS};

pub(super) fn attach_shared_bridge(
    provider: Arc<dyn SharedProvider>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Bridge {
    let (client, events) = Client::with_options(Options::default(), || {});
    let mut shared = BridgeState::new_with_ownership(
        Status::Starting,
        MAX_NOTIFICATIONS,
        GatewayOwnership::SharedPersistent,
    );
    shared.recovery_path = provider
        .profile_home()
        .map(|home| home.join("desktop-detached.json"));
    let state = Arc::new(Mutex::new(shared));
    let client_slot = Arc::new(Mutex::new(Some(client)));
    let waiters = Arc::new(Mutex::new(Vec::new()));
    let dispatcher = Dispatcher {
        state: Arc::clone(&state),
        client: Arc::clone(&client_slot),
        wake: Arc::clone(&wake),
        waiters,
    };

    let att_state = Arc::clone(&state);
    let att_client = Arc::clone(&client_slot);
    let att_wake = Arc::clone(&wake);
    let attach = AttachLoop::start(
        provider,
        Arc::new(move |attach_state, target| {
            let connect_target = {
                let mut guard = att_state.lock().unwrap();
                if guard.shutting_down {
                    return;
                }
                match attach_state {
                    AttachState::Starting => {
                        guard.status = Status::Starting;
                        None
                    }
                    AttachState::Ready { run, .. } => {
                        guard.select_run(*run);
                        target.map(|t| (t.addr, t.token, *run))
                    }
                    AttachState::Reconnecting { retry_in, reason } => {
                        guard.status = Status::Restarting {
                            retry_in: *retry_in,
                            reason: reason.clone(),
                        };
                        None
                    }
                    AttachState::Stopped { reason } => {
                        guard.status = Status::Stopped {
                            reason: reason.clone(),
                        };
                        None
                    }
                }
            };
            if let Some((addr, token, run)) = connect_target {
                let active = att_client.lock().unwrap().clone();
                if let Some(client) = active {
                    client.connect(addr, token, run);
                }
            }
            (att_wake)();
        }),
    );

    let on_lost = attach.lost_notifier();
    let consumer = spawn_consumer(
        events,
        Arc::clone(&state),
        Arc::clone(&on_lost),
        dispatcher.clone(),
        wake,
    );

    Bridge {
        state,
        supervisor: None,
        attach: Some(attach),
        client: client_slot,
        consumer: Some(consumer),
        dispatcher,
        on_lost: Some(on_lost),
    }
}
