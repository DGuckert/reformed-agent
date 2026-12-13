//! Start the desktop's private child and remember its endpoint for reconnects.

use std::sync::Arc;

use crate::client;
use crate::engine::{self, EngineState, Supervisor};

use super::dispatch::Dispatcher;
use super::{Bridge, BridgeState, Status, MAX_NOTIFICATIONS};

impl Bridge {
    /// Starts the supervisor, gateway client and off-paint consumer for `config`.
    pub fn start(config: engine::Config, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut state = BridgeState::new(Status::Starting, MAX_NOTIFICATIONS);
        state.recovery_path = Some(config.home.join("desktop-interrupted.json"));
        let (mut bridge, events) = Self::for_gateway(state, wake);
        let dispatcher = bridge.dispatcher.clone();
        let supervisor = Supervisor::start(
            config,
            Arc::new(move |state| dispatcher.on_engine_state(state)),
        );
        let on_lost = supervisor.lost_notifier();
        bridge.supervisor = Some(supervisor);
        bridge.with_consumer(events, on_lost)
    }
}

impl Dispatcher {
    fn on_engine_state(&self, state: &EngineState) {
        let target = {
            let mut guard = self.state.lock().unwrap();
            if guard.shutting_down {
                return;
            }
            match state {
                EngineState::Starting => {
                    guard.status = Status::Starting;
                    None
                }
                EngineState::Running(endpoint) => {
                    guard.select_run(endpoint.run);
                    guard.last_endpoint = Some((endpoint.addr, endpoint.token.clone()));
                    client::Token::new(endpoint.token.expose().to_owned())
                        .ok()
                        .map(|token| (endpoint.addr, token, endpoint.run))
                }
                EngineState::Restarting { retry_in, reason } => {
                    guard.status = Status::Restarting {
                        retry_in: *retry_in,
                        reason: reason.clone(),
                    };
                    None
                }
                EngineState::Stopped { reason } => {
                    guard.status = Status::Stopped {
                        reason: reason.clone(),
                    };
                    None
                }
            }
        };
        self.connect_and_wake(target);
    }
}
