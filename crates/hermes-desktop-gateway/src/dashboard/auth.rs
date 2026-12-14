//! The dashboard's sign-in state: sessions a launch ticket buys, named by a cookie and held in
//! memory only, and the limit on failed redemptions.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderMap};
use subtle::ConstantTimeEq;

use crate::webapp::handoff::random_token;

/// The session cookie's name.
pub const COOKIE: &str = "ra_dashboard";
/// The `Set-Cookie` value that signs a browser out.
pub const CLEARED: &str = "ra_dashboard=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";
/// A session ends after this long without a request.
pub const IDLE: Duration = Duration::from_secs(30 * 60);
/// A session ends this long after sign-in, however often it is used.
pub const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
/// Most sessions held at once; a new one past it ends the oldest.
pub const MAX_SESSIONS: usize = 16;
/// Failed redemptions allowed in one [`WINDOW`]; the next attempt gets 429 unchecked.
pub const MAX_FAILURES: usize = 10;
pub const WINDOW: Duration = Duration::from_secs(60);

/// The `Set-Cookie` value for session `id`: no `Max-Age`, so the browser drops it on exit.
pub fn cookie(id: &str) -> String {
    format!("{COOKIE}={id}; HttpOnly; SameSite=Strict; Path=/")
}

/// The session id the request's `Cookie` headers carry.
pub fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn same(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

struct Session {
    id: String,
    started: Instant,
    seen: Instant,
}

impl Session {
    fn alive(&self, now: Instant) -> bool {
        now.duration_since(self.seen) < IDLE && now.duration_since(self.started) < LIFETIME
    }
}

/// Live sessions, oldest first.
#[derive(Default)]
pub struct Sessions {
    live: Mutex<Vec<Session>>,
}

impl Sessions {
    /// A new session's id.
    pub fn start(&self, now: Instant) -> String {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| s.alive(now));
        if live.len() >= MAX_SESSIONS {
            live.remove(0);
        }
        let id = random_token();
        live.push(Session {
            id: id.clone(),
            started: now,
            seen: now,
        });
        id
    }

    /// Whether `id` names a live session, compared in constant time; using it restarts its idle
    /// clock.
    pub fn check(&self, id: &str, now: Instant) -> bool {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| s.alive(now));
        match live.iter_mut().find(|s| same(&s.id, id)) {
            Some(session) => {
                session.seen = now;
                true
            }
            None => false,
        }
    }

    pub fn end(&self, id: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|s| !same(&s.id, id));
    }
}

/// When recent redemptions failed, newest last.
#[derive(Default)]
pub struct Failures {
    at: Mutex<VecDeque<Instant>>,
}

impl Failures {
    /// Runs `attempt` unless [`MAX_FAILURES`] attempts failed in the last [`WINDOW`] (None), and
    /// records its failure. The check and the record share one lock, so parallel attempts cannot
    /// pass the limit together.
    pub fn attempt(&self, now: Instant, attempt: impl FnOnce() -> bool) -> Option<bool> {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        while at.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
            at.pop_front();
        }
        if at.len() >= MAX_FAILURES {
            return None;
        }
        let spent = attempt();
        if !spent {
            at.push_back(now);
        }
        Some(spent)
    }
}
