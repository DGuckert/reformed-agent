//! The web dashboard (`reformed dashboard`): read-only pages rendered on the server, on their own
//! loopback listener (default 127.0.0.1:9119). Decision record 0003 says why it is built this way.
//!
//! Sign-in: the command mints a one-use launch ticket ([`Tickets`], as the Webapp's) and prints or
//! opens `/launch#ticket=…`. The launch page posts the fragment's ticket to `/launch/redeem`,
//! which needs this listener's exact `Origin` and, for a link handed to a browser launcher (Linux
//! only), a connection owned by this user. It answers with a session cookie,
//! `HttpOnly; SameSite=Strict`, whose session lives in this process's memory only ([`auth`]).
//!
//! Every request needs a `Host` naming loopback and this port (DNS rebinding). Every method but
//! `GET` and `HEAD` needs exactly this listener's `Origin` and, when the browser sends one,
//! `Sec-Fetch-Site: same-origin`. A body over [`MAX_BODY`], or of unstated length, is refused
//! unread. No response carries CORS headers; every one carries a strict policy. Nothing is served
//! from the filesystem: the templates and stylesheet are compiled in.
//!
//! Threat model: browsers do not keep cookies apart by port, so any other listener on this
//! machine's loopback receives the session cookie. A hostile local process is out of scope, as it
//! is for the Webapp; the session is short-lived ([`auth::IDLE`], [`auth::LIFETIME`]) and ends
//! with the process.

mod auth;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use minijinja::{context, Environment, Value};

use crate::webapp::handoff::{self, own_origin, Kind, Tickets};
use auth::{Failures, Sessions};

/// Largest request body, in bytes, on any route.
pub const MAX_BODY: u64 = 16 << 10;
/// Header the launch page sends the ticket in.
const TICKET_HEADER: &str = "x-dashboard-ticket";
/// The dashboard has no sign-out of every browser, so its tickets share one generation.
const GENERATION: u64 = 1;
/// The policy on every response but the launch page's, which allows its one script by nonce.
const POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
                      form-action 'self'; frame-ancestors 'none'; base-uri 'none'";
const HTML: &str = "text/html; charset=utf-8";
const STYLESHEET: &str = include_str!("static/dashboard.css");
/// Every template, each named `*.html` so minijinja escapes what it renders.
const TEMPLATES: [(&str, &str); 3] = [
    ("base.html", include_str!("templates/base.html")),
    ("expired.html", include_str!("templates/expired.html")),
    ("status.html", include_str!("templates/status.html")),
];

/// The launch page's script: spends the fragment's ticket, then enters the dashboard at a clean
/// address. The cookie it earns is `HttpOnly`, so no script ever holds a credential.
const LAUNCH_SCRIPT: &str = r#"
const params = new URLSearchParams(location.hash.slice(1));
history.replaceState(null, '', location.pathname);
const ticket = params.get('ticket') || '';
const fail = () => {
  document.getElementById('status').textContent =
    'This link was already used or has expired. Stop reformed dashboard and run it again for a new one.';
};
if (!/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
  fail();
} else {
  fetch('/launch/redeem', {method: 'POST', credentials: 'same-origin', headers: {'X-Dashboard-Ticket': ticket}})
    .then(response => { if (!response.ok) throw new Error(); location.replace('/'); })
    .catch(fail);
}
"#;

/// Finds the pid of the gateway running for a home, as `reformed gateway status` does.
pub type GatewayProbe = fn(&Path) -> Option<u32>;

pub struct Dashboard {
    home: PathBuf,
    local: SocketAddr,
    gateway: GatewayProbe,
    tickets: Tickets,
    sessions: Sessions,
    failures: Failures,
    templates: Environment<'static>,
}

/// A listener on `host`:`port`. Only loopback is served (`127.0.0.1`, `::1` or `localhost`):
/// any other host is refused before anything binds.
pub fn bind(host: &str, port: u16) -> Result<std::net::TcpListener, String> {
    let ip: IpAddr = match host.trim() {
        "127.0.0.1" | "localhost" => Ipv4Addr::LOCALHOST.into(),
        "::1" | "[::1]" => Ipv6Addr::LOCALHOST.into(),
        other => {
            return Err(format!(
                "the dashboard serves loopback only: use --host 127.0.0.1, ::1 or localhost, \
                 not {other} (--insecure does not apply until the dashboard has a password sign-in)"
            ))
        }
    };
    let address = SocketAddr::new(ip, port);
    std::net::TcpListener::bind(address)
        .map_err(|e| format!("cannot bind the dashboard to {address}: {e}"))
}

impl Dashboard {
    /// The dashboard of `home`, served on `local` (the bound address).
    pub fn new(home: PathBuf, local: SocketAddr, gateway: GatewayProbe) -> Self {
        let mut templates = Environment::new();
        for (name, source) in TEMPLATES {
            templates
                .add_template(name, source)
                .expect("the dashboard's templates parse");
        }
        Dashboard {
            home,
            local,
            gateway,
            tickets: Tickets::default(),
            sessions: Sessions::default(),
            failures: Failures::default(),
            templates,
        }
    }

    /// A one-use sign-in link. `checked`: it goes to a browser launcher, so only a connection
    /// owned by this user may spend it, which [`handoff::launch_links_checked`] says is testable.
    pub fn launch_link(&self, checked: bool) -> Result<String, String> {
        let kind = if checked { Kind::Launch } else { Kind::Printed };
        let ticket = self.tickets.mint(kind, GENERATION)?;
        Ok(format!("http://{}/launch#ticket={ticket}", self.local))
    }

    fn signed_in(&self, headers: &HeaderMap) -> bool {
        auth::session_cookie(headers).is_some_and(|id| self.sessions.check(id, Instant::now()))
    }

    fn page(&self, status: StatusCode, name: &str, context: Value) -> Response {
        match self
            .templates
            .get_template(name)
            .and_then(|template| template.render(context))
        {
            Ok(html) => (status, [(header::CONTENT_TYPE, HTML)], html).into_response(),
            Err(_) => plain(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }

    fn expired(&self) -> Response {
        self.page(
            StatusCode::UNAUTHORIZED,
            "expired.html",
            context! { title => "Sign in again" },
        )
    }
}

/// Serves `dashboard` on `listener` until `shutdown` completes.
pub async fn serve(
    listener: std::net::TcpListener,
    dashboard: Arc<Dashboard>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let app = router(dashboard).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

fn router(dashboard: Arc<Dashboard>) -> Router {
    Router::new()
        .route("/", get(status_page))
        .route("/launch", get(launch_page))
        .route("/launch/redeem", post(redeem))
        .route("/logout", post(logout))
        .route("/static/dashboard.css", get(stylesheet))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&dashboard),
            origin_guard,
        ))
        .layer(middleware::from_fn(body_guard))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&dashboard),
            host_guard,
        ))
        .layer(middleware::from_fn(hardened))
        .with_state(dashboard)
}

fn plain(status: StatusCode) -> Response {
    let reason = status.canonical_reason().unwrap_or_default();
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        reason,
    )
        .into_response()
}

/// The policy, `nosniff`, no referrer and no caching on every response, refusals included.
async fn hardened(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(POLICY));
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn host_guard(
    State(dashboard): State<Arc<Dashboard>>,
    request: Request,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    if host.is_some_and(|host| crate::is_loopback_authority(host, dashboard.local.port())) {
        next.run(request).await
    } else {
        plain(StatusCode::FORBIDDEN)
    }
}

/// Whether a request's body is over [`MAX_BODY`] or of unstated length (chunked).
fn unbounded_body(headers: &HeaderMap) -> bool {
    headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get(header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse::<u64>().ok())
            .is_some_and(|length| length > MAX_BODY)
}

/// Refuses an unbounded body before any handler runs. No handler reads a body, so a bounded one
/// is left for the server to discard.
async fn body_guard(request: Request, next: Next) -> Response {
    if unbounded_body(request.headers()) {
        plain(StatusCode::PAYLOAD_TOO_LARGE)
    } else {
        next.run(request).await
    }
}

/// Whether `headers` carry exactly this listener's own `Origin` and, when the browser sends it,
/// `Sec-Fetch-Site: same-origin`. `SameSite` cookies count any port of this host as the same
/// site, so only this exact check stops a page on another loopback port.
fn same_origin(headers: &HeaderMap, port: u16) -> bool {
    own_origin(headers, port)
        && headers
            .get_all("sec-fetch-site")
            .iter()
            .all(|site| site == "same-origin")
}

/// Lets `GET` and `HEAD` through, which change nothing, and any other method only from
/// [`same_origin`], before routing, so a route added later is guarded too.
async fn origin_guard(
    State(dashboard): State<Arc<Dashboard>>,
    request: Request,
    next: Next,
) -> Response {
    let safe = [Method::GET, Method::HEAD].contains(request.method());
    if safe || same_origin(request.headers(), dashboard.local.port()) {
        next.run(request).await
    } else {
        plain(StatusCode::FORBIDDEN)
    }
}

async fn launch_page() -> Response {
    let (html, policy) = handoff::handoff_page(
        "Opening the dashboard",
        "Opening the Reformed Agent dashboard…",
        LAUNCH_SCRIPT,
    );
    let policy = HeaderValue::try_from(policy).expect("a nonce policy is a valid header");
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(HTML)),
            (header::CONTENT_SECURITY_POLICY, policy),
        ],
        html,
    )
        .into_response()
}

/// Spends a launch ticket for a session cookie. The origin guard has checked `Origin`.
async fn redeem(
    State(dashboard): State<Arc<Dashboard>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ticket = headers
        .get(TICKET_HEADER)
        .and_then(|t| t.to_str().ok())
        .unwrap_or_default();
    let spent = dashboard.failures.attempt(Instant::now(), || {
        dashboard
            .tickets
            .take_handoff(ticket, || same_user(client, dashboard.local))
            .is_some()
    });
    match spent {
        None => plain(StatusCode::TOO_MANY_REQUESTS),
        Some(false) => plain(StatusCode::FORBIDDEN),
        Some(true) => {
            let session = dashboard.sessions.start(Instant::now());
            (
                StatusCode::NO_CONTENT,
                [(header::SET_COOKIE, auth::cookie(&session))],
            )
                .into_response()
        }
    }
}

/// Whether the client end of a loopback connection belongs to this user (Linux's
/// `/proc/net/tcp*`); false where that cannot be read, where launch links are never minted.
fn same_user(client: SocketAddr, server: SocketAddr) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and cannot fail.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let uid = unsafe { libc::getuid() };
        handoff::loopback_peer_uid(client, server) == Some(uid)
    }
    #[cfg(not(unix))]
    {
        let _ = (client, server);
        false
    }
}

async fn logout(State(dashboard): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    if let Some(id) = auth::session_cookie(&headers) {
        dashboard.sessions.end(id);
    }
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, "/"), (header::SET_COOKIE, auth::CLEARED)],
    )
        .into_response()
}

async fn stylesheet() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLESHEET,
    )
        .into_response()
}

async fn not_found() -> Response {
    plain(StatusCode::NOT_FOUND)
}

/// Maximum `config.yaml` size the dashboard `/status` page will read (1 MiB).
const MAX_CONFIG_BYTES: u64 = 1 << 20;

/// Status: the version, the gateway and what `config.yaml` sets. Nothing secret is read into
/// the page: no key, token or `.env` value, and no config error text (it can quote the file).
async fn status_page(State(dashboard): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    if !dashboard.signed_in(&headers) {
        return dashboard.expired();
    }
    let config_path = dashboard.home.join("config.yaml");
    let config = match tokio::fs::metadata(&config_path).await {
        Ok(meta) if meta.len() <= MAX_CONFIG_BYTES => {
            hermes_config::load_user_config_file(&config_path).ok()
        }
        _ => None,
    };
    let (model, platforms) = match &config {
        Some(config) => {
            let mut enabled: Vec<&str> = config
                .platforms
                .iter()
                .filter(|(_, platform)| platform.enabled)
                .map(|(name, _)| name.as_str())
                .collect();
            enabled.sort_unstable();
            (config.model.as_deref(), enabled)
        }
        None => (None, Vec::new()),
    };
    dashboard.page(
        StatusCode::OK,
        "status.html",
        context! {
            title => "Status",
            signed_in => true,
            version => env!("CARGO_PKG_VERSION"),
            home => dashboard.home.display().to_string(),
            gateway_pid => (dashboard.gateway)(&dashboard.home),
            config_read => config.is_some(),
            model => model,
            platforms => platforms,
        },
    )
}
