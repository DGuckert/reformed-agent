struct ApprovalGrantCleanup {
    session_manager: Arc<SessionManager>,
    generation: SessionGeneration,
    grant_cutoff: std::time::Instant,
}

struct CancelledTurnCleanup {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    active_cleared: bool,
    approval: Option<ApprovalGrantCleanup>,
    permit: Option<SessionFencePermit>,
}

impl CancelledTurnCleanup {
    async fn run(self) {
        if !self.active_cleared {
            let mut busy = self.busy_sessions.write().await;
            busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
        }
        if let Some(cleanup) = self.approval {
            cleanup
                .session_manager
                .with_current_generation(&self.session_key, Some(cleanup.generation), || {
                    hermes_tools::gateway_approval::end_turn(
                        &self.session_key,
                        cleanup.grant_cutoff,
                    );
                })
                .await;
        }
        drop(self.permit);
    }
}

/// RAII guard that clears active turn state, revokes any unused approval grant,
/// and releases the fence permit if a caller cancels `route_message` mid-turn.
struct ActiveTurnGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    permit: Option<SessionFencePermit>,
    approval_cleanup: Option<ApprovalGrantCleanup>,
    active: bool,
}

impl ActiveTurnGuard {
    fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        permit: SessionFencePermit,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            permit: Some(permit),
            approval_cleanup: None,
            active: true,
        }
    }

    fn permit_lease(&self) -> SessionFenceLease {
        self.permit
            .as_ref()
            .expect("active turn guard holds permit until completion")
            .lease()
    }

    fn mark_approval_granted(
        &mut self,
        session_manager: Arc<SessionManager>,
        generation: SessionGeneration,
    ) {
        self.approval_cleanup = Some(ApprovalGrantCleanup {
            session_manager,
            generation,
            grant_cutoff: std::time::Instant::now(),
        });
    }

    fn clear_approval_grant(&mut self) {
        self.approval_cleanup = None;
    }

    async fn complete(mut self, outcome: ProcessingOutcome) -> SessionFencePermit {
        let mut busy = self.busy_sessions.write().await;
        busy.complete_active(&self.session_key, outcome);
        self.active = false;
        self.approval_cleanup = None;
        self.permit
            .take()
            .expect("active turn guard holds permit until completion")
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let permit = self.permit.take();
        let approval = self.approval_cleanup.take();
        let (active_cleared, pending_approval) =
            if let Ok(mut busy) = self.busy_sessions.try_write() {
                busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
                let pending = approval.filter(|cleanup| {
                    cleanup
                        .session_manager
                        .try_with_current_generation(&self.session_key, &cleanup.generation, || {
                            hermes_tools::gateway_approval::end_turn(
                                &self.session_key,
                                cleanup.grant_cutoff,
                            );
                        })
                        .is_err()
                });
                (true, pending)
            } else {
                (false, approval)
            };
        if active_cleared && pending_approval.is_none() {
            drop(permit);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let cleanup = CancelledTurnCleanup {
                busy_sessions: Arc::clone(&self.busy_sessions),
                session_key: self.session_key.clone(),
                active_cleared,
                approval: pending_approval,
                permit,
            };
            handle.spawn(cleanup.run());
        }
    }
}

/// RAII guard that releases an uncommitted replay-head reservation on task
/// cancellation without popping the message from `pending`.
struct PendingHeadGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    token: u64,
    origin_generation: Option<SessionGeneration>,
    armed: bool,
}

impl PendingHeadGuard {
    fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        token: u64,
        origin_generation: Option<SessionGeneration>,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            token,
            origin_generation,
            armed: true,
        }
    }

    fn token(&self) -> u64 {
        self.token
    }

    fn origin_generation(&self) -> Option<&SessionGeneration> {
        self.origin_generation.as_ref()
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn consume(mut self) {
        let mut busy = self.busy_sessions.write().await;
        let _ = busy.consume_reserved_head(&self.session_key, self.token);
        self.armed = false;
    }
}

impl Drop for PendingHeadGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(mut busy) = self.busy_sessions.try_write() {
            let _ = busy.release_reserved_head(&self.session_key, self.token);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let busy_sessions = Arc::clone(&self.busy_sessions);
            let session_key = self.session_key.clone();
            let token = self.token;
            handle.spawn(async move {
                let mut busy = busy_sessions.write().await;
                let _ = busy.release_reserved_head(&session_key, token);
            });
        }
    }
}

/// Per-task drain state; field order ensures `active_reservation` releases before
/// `owned_permit` drops on task cancellation.
struct DrainState {
    active_reservation: Option<PendingHeadGuard>,
    owned_permit: Option<SessionFencePermit>,
}

struct ReservedReplay {
    incoming: IncomingMessage,
    sender: IncomingSender,
    guard: PendingHeadGuard,
}

enum RouteStep {
    Done,
    SwapReplay(ReservedReplay),
    CompletedTurn { error: Option<GatewayError> },
}

enum ClaimedTurn {
    Handled,
    SwapReplay(ReservedReplay),
    Active(ActiveTurnGuard),
}

#[derive(Clone, Copy)]
struct TurnClaimRequest<'a> {
    incoming: &'a IncomingMessage,
    session_key: &'a str,
    turn_text: &'a str,
    sender: IncomingSender,
    approval_request_id: Option<u64>,
}

#[derive(Clone, Copy)]
struct ApprovalTurnRequest<'a> {
    incoming: &'a IncomingMessage,
    session_key: &'a str,
    generation: &'a SessionGeneration,
    expected_request_id: u64,
}
