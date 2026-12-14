//! One test per control at least: each asserts the exact status and headers, so a mutant that
//! loosens a check fails here. Requests go over a real socket, so `Host`, `Origin` and lengths are
//! exactly what a browser or an attacker could send.

mod host_and_origin;
mod limits;
mod pages_and_secrets;
mod sessions_and_tickets;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// Planted in `config.yaml` and `.env`; no page may ever show it.
const CANARY: &str = "canary-secret-6b1d0c9e";

fn running(_home: &Path) -> Option<u32> {
    Some(4242)
}

fn stopped(_home: &Path) -> Option<u32> {
    None
}

struct Served {
    home: tempfile::TempDir,
    dashboard: Arc<Dashboard>,
    addr: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Served {
    async fn start(config: &str, gateway: GatewayProbe) -> Served {
        let home = tempfile::tempdir().unwrap();
        tokio::fs::write(home.path().join("config.yaml"), config)
            .await
            .unwrap();
        let listener = bind("127.0.0.1", 0).unwrap();
        let addr = listener.local_addr().unwrap();
        let dashboard = Arc::new(Dashboard::new(home.path().to_path_buf(), addr, gateway));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve(listener, Arc::clone(&dashboard), async move {
            let _ = stopped.await;
        }));
        Served {
            home,
            dashboard,
            addr,
            stop,
            task,
        }
    }

    fn host(&self) -> String {
        self.addr.to_string()
    }

    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn ticket(&self, checked: bool) -> String {
        let link = self.dashboard.launch_link(checked).unwrap();
        link.split_once("#ticket=").unwrap().1.to_string()
    }

    /// A request with this listener's `Host` and the given extra headers.
    async fn call(&self, method: &str, path: &str, extra: &[(&str, &str)]) -> Reply {
        let host = self.host();
        let mut headers = vec![("Host", host.as_str())];
        headers.extend_from_slice(extra);
        send(self.addr, method, path, &headers).await
    }

    /// A same-origin `POST`, as the launch page or the sign-out form sends it.
    async fn post(&self, path: &str, extra: &[(&str, &str)]) -> Reply {
        let origin = self.origin();
        let mut headers = vec![("Origin", origin.as_str())];
        headers.extend_from_slice(extra);
        self.call("POST", path, &headers).await
    }

    async fn redeem(&self, ticket: &str) -> Reply {
        self.post("/launch/redeem", &[("X-Dashboard-Ticket", ticket)])
            .await
    }

    /// Signs in with a fresh printed ticket; the `Cookie` header value.
    async fn sign_in(&self) -> String {
        let reply = self.redeem(&self.ticket(false)).await;
        assert_eq!(reply.status, 204, "{}", reply.head);
        let cookie = reply.header("set-cookie").unwrap();
        cookie.split(';').next().unwrap().to_string()
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    /// The headers every response carries, refusals included.
    fn assert_hardened(&self) {
        assert_eq!(
            self.header("x-content-type-options").as_deref(),
            Some("nosniff")
        );
        assert_eq!(
            self.header("referrer-policy").as_deref(),
            Some("no-referrer")
        );
        assert_eq!(self.header("cache-control").as_deref(), Some("no-store"));
        assert!(
            !self.head.to_ascii_lowercase().contains("access-control-"),
            "no CORS header: {}",
            self.head
        );
    }

    /// [`Reply::assert_hardened`] with the strict policy (every page but the launch page).
    fn assert_strict(&self) {
        self.assert_hardened();
        assert_eq!(
            self.header("content-security-policy").as_deref(),
            Some(POLICY)
        );
    }
}

async fn send(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    send_raw(addr, &request).await
}

async fn send_raw(addr: SocketAddr, request: &str) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head: head.to_string(),
        body: body.to_string(),
    }
}

const PLAIN_CONFIG: &str = "model: status-model\n";
