//! How a browser gets the credential without it crossing a URL, argv or output (upstream
//! hermes_cli/web_routers/webapp.py): one-use tickets, the 2 credential-free pages that spend
//! them, `POST /webapp/window-session` and the browser's socket tickets. Portable, so the
//! dashboard ([`crate::dashboard`]) signs in with the same tickets, page and origin check.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderMap};
use base64::Engine;

/// How long a launch link works (upstream `LAUNCH_TICKET_TTL_SECONDS`).
pub const LAUNCH_TTL: Duration = Duration::from_secs(60);
/// How long a child window's ticket works (upstream `WINDOW_TICKET_TTL_SECONDS`).
pub const WINDOW_TTL: Duration = Duration::from_secs(30);
/// How long a socket ticket works (upstream dashboard_auth/ws_tickets.py `TTL_SECONDS`).
pub const SOCKET_TTL: Duration = Duration::from_secs(30);
const MAX_HANDOFF: usize = 128;
const MAX_SOCKET: usize = 256;

/// 32 bytes from the OS in unpadded base64url (43 characters).
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Whether `headers` hold no `Origin`, or exactly one that is [`own_origin`].
pub fn origin_absent_or_own(headers: &HeaderMap, port: u16) -> bool {
    headers.get_all(header::ORIGIN).iter().next().is_none() || own_origin(headers, port)
}

/// Whether `headers` hold exactly one `Origin` naming this request's own `Host`, and that `Host`
/// is a loopback name on `port`, the listener's. The Host guard checks the same in front of every
/// route; this does not rely on it, so a rebinding page (its own name as `Host` and `Origin`) is
/// refused here too.
pub fn own_origin(headers: &HeaderMap, port: u16) -> bool {
    let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    match (origins.as_slice(), host) {
        ([origin], Some(host)) => {
            crate::is_loopback_authority(host, port)
                && origin
                    .to_str()
                    .is_ok_and(|o| o.eq_ignore_ascii_case(&format!("http://{host}")))
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Crossed a browser launcher's argv: spendable only by this user's connection (Linux).
    Launch,
    /// Printed for the user to open by hand where no connection's owner can be checked.
    Printed,
    /// A child window's, minted by an authorised tab.
    Window,
    /// One dial of `/api/ws`.
    Socket,
}

struct Entry {
    expires: Instant,
    generation: u64,
    kind: Kind,
}

/// The browser's tickets, apart from the native ones, so neither kind passes as the other.
#[derive(Default)]
pub struct Tickets {
    issued: Mutex<HashMap<String, Entry>>,
}

impl Tickets {
    /// A new ticket of `kind` for credential `generation`; drops expired and older entries first.
    pub fn mint(&self, kind: Kind, generation: u64) -> Result<String, &'static str> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        Self::insert(&mut issued, kind, generation)
    }

    /// [`Tickets::mint`] for a request admitted at `generation`, checked against `current` under
    /// the lock [`Tickets::rotate`] holds, so no sign-out lands between the check and the insert.
    /// None once `current` has moved past `generation`.
    pub fn mint_current(
        &self,
        kind: Kind,
        generation: u64,
        current: impl FnOnce() -> u64,
    ) -> Option<Result<String, &'static str>> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        (current() == generation).then(|| Self::insert(&mut issued, kind, generation))
    }

    /// [`Tickets::mint_current`] for `count` tickets under one lock: all of them, or none when the
    /// store cannot hold them all, so a refused batch leaves no unanswered ticket behind.
    pub fn mint_current_many(
        &self,
        kind: Kind,
        generation: u64,
        count: usize,
        current: impl FnOnce() -> u64,
    ) -> Option<Result<Vec<String>, &'static str>> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        (current() == generation).then(|| {
            let mut minted = Vec::with_capacity(count);
            for _ in 0..count {
                match Self::insert(&mut issued, kind, generation) {
                    Ok(ticket) => minted.push(ticket),
                    Err(e) => {
                        for ticket in &minted {
                            issued.remove(ticket);
                        }
                        return Err(e);
                    }
                }
            }
            Ok(minted)
        })
    }

    fn insert(
        issued: &mut HashMap<String, Entry>,
        kind: Kind,
        generation: u64,
    ) -> Result<String, &'static str> {
        let ttl = match kind {
            Kind::Launch | Kind::Printed => LAUNCH_TTL,
            Kind::Window => WINDOW_TTL,
            Kind::Socket => SOCKET_TTL,
        };
        let now = Instant::now();
        issued.retain(|_, e| e.expires > now && e.generation >= generation);
        let socket = kind == Kind::Socket;
        let held = issued
            .values()
            .filter(|e| (e.kind == Kind::Socket) == socket)
            .count();
        if held >= if socket { MAX_SOCKET } else { MAX_HANDOFF } {
            return Err("Too many pending Webapp tickets; try again shortly");
        }
        let ticket = random_token();
        issued.insert(
            ticket.clone(),
            Entry {
                expires: now + ttl,
                generation,
                kind,
            },
        );
        Ok(ticket)
    }

    /// Spends a handoff ticket (launch, printed or window), giving its generation. A launch ticket
    /// whose redeemer `launch_peer_ok` refuses is left unspent for the real browser.
    pub fn take_handoff(&self, ticket: &str, launch_peer_ok: impl FnOnce() -> bool) -> Option<u64> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        let entry = issued.get(ticket)?;
        match entry.kind {
            Kind::Socket => return None,
            Kind::Launch if !launch_peer_ok() => return None,
            _ => {}
        }
        let entry = issued.remove(ticket)?;
        (entry.expires > Instant::now()).then_some(entry.generation)
    }

    /// Spends a socket ticket, giving its generation.
    pub fn take_socket(&self, ticket: &str) -> Option<u64> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        if issued.get(ticket)?.kind != Kind::Socket {
            return None;
        }
        let entry = issued.remove(ticket)?;
        (entry.expires > Instant::now()).then_some(entry.generation)
    }

    /// Moves every ticket's expiry `by` earlier, as if it were minted that long ago.
    #[cfg(test)]
    pub(crate) fn backdate(&self, by: Duration) {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        for entry in issued.values_mut() {
            entry.expires -= by;
        }
    }

    /// Rotates the credential through `rotate` and drops every ticket of an older generation, all
    /// under the lock minting takes.
    pub fn rotate(&self, rotate: impl FnOnce() -> std::io::Result<u64>) -> std::io::Result<u64> {
        let mut issued = self.issued.lock().unwrap_or_else(|e| e.into_inner());
        let generation = rotate()?;
        issued.retain(|_, e| e.generation >= generation);
        Ok(generation)
    }
}

/// Whether a launch link opened by a browser launcher can be checked here: Linux, not WSL, where
/// the redeeming connection's owner is read from `/proc/net/tcp*`. Elsewhere the link is printed.
pub fn launch_links_checked() -> bool {
    cfg!(target_os = "linux") && !is_wsl()
}

fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|r| {
            let r = r.to_ascii_lowercase();
            r.contains("microsoft") || r.contains("wsl")
        })
        .unwrap_or(false)
}

/// The owner uid of the client end of a loopback TCP connection, from `/proc/net/tcp` and
/// `/proc/net/tcp6`: the row whose local address is `client` and remote address `server`.
pub fn loopback_peer_uid(client: SocketAddr, server: SocketAddr) -> Option<u32> {
    peer_uid_in_tables(&["/proc/net/tcp", "/proc/net/tcp6"], client, server)
}

fn peer_uid_in_tables(tables: &[&str], client: SocketAddr, server: SocketAddr) -> Option<u32> {
    let wanted = (normal(client), normal(server));
    for table in tables {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        if let Some(uid) = uid_in_table(&text, wanted) {
            return Some(uid);
        }
    }
    None
}

fn normal(addr: SocketAddr) -> (IpAddr, u16) {
    let ip = match addr.ip() {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    (ip, addr.port())
}

/// One `/proc/net/tcp*` table's uid for the row joining `wanted`'s 2 ends.
pub fn uid_in_table(text: &str, wanted: ((IpAddr, u16), (IpAddr, u16))) -> Option<u32> {
    text.lines().skip(1).find_map(|row| {
        let fields: Vec<&str> = row.split_whitespace().collect();
        let local = row_address(fields.get(1)?)?;
        let remote = row_address(fields.get(2)?)?;
        ((local, remote) == wanted)
            .then(|| fields.get(7)?.parse().ok())
            .flatten()
    })
}

/// A `/proc/net/tcp*` address field: each 32-bit word of the address in host byte order, in hex.
fn row_address(field: &str) -> Option<(IpAddr, u16)> {
    let (host, port) = field.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let mut bytes = Vec::with_capacity(16);
    for word in host.as_bytes().chunks(8) {
        let word = u32::from_str_radix(std::str::from_utf8(word).ok()?, 16).ok()?;
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    let ip = match bytes.len() {
        4 => IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?),
        16 => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
        _ => return None,
    };
    Some(normal(SocketAddr::new(ip, port)))
}

/// A credential-free, uncached page whose only script is `script` (upstream `_handoff_page`).
pub fn handoff_page(title: &str, status: &str, script: &str) -> (String, String) {
    let nonce = random_token();
    let script = script.replace("__BASE_PATH__", "\"\"");
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
         <title>{title}</title><p id=\"status\">{status}</p><script nonce=\"{nonce}\">{script}</script>"
    );
    let policy = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; connect-src 'self'; frame-ancestors 'none'; \
         base-uri 'none'; form-action 'none'"
    );
    (html, policy)
}

/// The launch page's script (upstream `_LAUNCH_SCRIPT`, unchanged): spends the fragment's ticket,
/// keeps the credential in this tab's sessionStorage and enters the Webapp at a clean address.
pub const LAUNCH_SCRIPT: &str = r#"
const basePath = __BASE_PATH__;
const params = new URLSearchParams(location.hash.slice(1));
history.replaceState(null, '', location.pathname);
const ticket = params.get('ticket') || '';
const show = message => { document.getElementById('status').textContent = message; };
const fail = () => show('This launch link was already used or has expired. Run reformed webapp again for a new one.');
if (!/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
  fail();
} else {
  fetch(`${basePath}/webapp/window-session`, {
    method: 'POST', credentials: 'same-origin', headers: {'X-Hermes-Window-Ticket': ticket}
  }).then(response => response.ok ? response.json() : Promise.reject()).then(({token}) => {
    if (typeof token !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(token)) throw new Error();
    try {
      sessionStorage.setItem(`hermes.webapp.session.v1:${JSON.stringify([location.origin, basePath])}`, token);
    } catch {
      show('This browser does not let the Webapp keep its sign-in in this tab. Allow site data for this '
        + 'address, then run reformed webapp again.');
      return;
    }
    const target = new URL(`${basePath}/`, location.origin);
    target.search = params.get('query') || '';
    location.replace(target.href);
  }).catch(fail);
}
"#;

/// The child window's script (upstream `_WINDOW_SCRIPT`, unchanged).
pub const WINDOW_SCRIPT: &str = r#"
const basePath = __BASE_PATH__;
const params = new URLSearchParams(location.hash.slice(1));
history.replaceState(null, '', location.pathname);
const id = params.get('channel') || '';
const status = document.getElementById('status');
if (!/^[a-f0-9-]{36}$/.test(id)) {
  status.textContent = 'Open this window from an authorized Hermes Webapp tab.';
} else {
  const channel = new BroadcastChannel(`hermes.webapp.window:${id}`);
  let receiving = false;
  let finished = false;
  const controller = new AbortController();
  const fail = message => {
    if (finished) return;
    finished = true;
    controller.abort();
    status.textContent = message;
    channel.postMessage({type: 'error'});
    channel.close();
    clearTimeout(timeout);
  };
  const timeout = setTimeout(() => fail('This window link expired. Open a new window from the original tab.'), 30000);
  channel.onmessage = async event => {
    if (receiving) return;
    if (event.data?.error) { fail(event.data.error); return; }
    const ticket = event.data?.ticket;
    if (typeof ticket !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(ticket)) return;
    receiving = true;
    try {
      const response = await fetch(`${basePath}/webapp/window-session`, {
        method: 'POST', credentials: 'same-origin',
        headers: {'X-Hermes-Window-Ticket': ticket}, signal: controller.signal
      });
      if (!response.ok) throw new Error('Window authorization expired. Open a new window from the original tab.');
      const {token} = await response.json();
      if (finished) return;
      if (typeof token !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(token)) throw new Error('Invalid window authorization.');
      sessionStorage.setItem(`hermes.webapp.session.v1:${JSON.stringify([location.origin, basePath])}`, token);
      const target = new URL(`${basePath}/`, location.origin);
      target.search = params.get('query') || '';
      target.hash = params.get('route') || '/';
      channel.postMessage({type: 'done'});
      finished = true;
      clearTimeout(timeout);
      channel.close();
      location.replace(target.href);
    } catch (error) { fail(error.message || 'Could not authorize this window. Open it again from the original tab.'); }
  };
  channel.postMessage({type: 'ready'});
}
"#;

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
