use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{VisionFrameSamplingVideoBackend, VIDEO_DOWNLOAD_MAX_BYTES};
use crate::tools::url_safety::{CheckedFetchPolicy, SafeFetchClient, DEFAULT_CONNECT_TIMEOUT};
use crate::tools::vision::VisionBackend;
use hermes_core::ToolError;

struct UnusedVision;

#[async_trait]
impl VisionBackend for UnusedVision {
    async fn analyze(&self, _image_url: &str, _question: &str) -> Result<String, ToolError> {
        Err(ToolError::ExecutionFailed(
            "unused in download tests".into(),
        ))
    }
}

struct StaticAddrResolver(SocketAddr);

impl Resolve for StaticAddrResolver {
    fn resolve(&self, _name: Name) -> Resolving {
        let addr = self.0;
        Box::pin(async move {
            let addrs: Addrs = Box::new(std::iter::once(addr));
            Ok(addrs)
        })
    }
}

pub(super) fn static_client(addr: SocketAddr) -> SafeFetchClient {
    SafeFetchClient::with_test_resolver(
        CheckedFetchPolicy::StrictPublic,
        Arc::new(StaticAddrResolver(addr)),
        DEFAULT_CONNECT_TIMEOUT,
    )
    .expect("build static test fetch client")
}

fn default_backend() -> VisionFrameSamplingVideoBackend {
    VisionFrameSamplingVideoBackend::new(Arc::new(UnusedVision))
}

#[tokio::test]
async fn remote_video_blocks_metadata_private_and_rfc2765_addresses() {
    let work_dir = tempfile::tempdir().unwrap();
    let backend = default_backend();
    assert!(backend.vision_backend.analyze("", "").await.is_err());
    let userinfo_url = format!("https://{}:{}@93.184.216.34/clip.mp4", "u", "p");
    for blocked in [
        "http://169.254.169.254/latest/meta-data/",
        "HTTP://169.254.169.254/latest/meta-data/",
        "http://[::ffff:0:169.254.169.254]/latest/",
        "http://127.0.0.1:8080/clip.mp4",
        userinfo_url.as_str(),
    ] {
        let err = backend
            .materialize_source(blocked, work_dir.path())
            .await
            .expect_err(blocked);
        assert!(
            err.to_string().contains("Blocked:"),
            "expected blocked error for {blocked}, got: {err}"
        );
    }
    assert!(!work_dir.path().join("input_video.bin").exists());
}

#[tokio::test]
async fn remote_video_blocks_redirects_to_metadata_and_private_targets() {
    let server = MockServer::start().await;
    for (hop, location) in [
        ("/to-imds", "http://169.254.169.254/latest/meta-data/"),
        ("/to-rfc2765", "http://[::ffff:0:169.254.169.254]/latest/"),
        ("/to-loopback", "http://127.0.0.1:8080/internal.mp4"),
    ] {
        Mock::given(method("GET"))
            .and(path(hop))
            .respond_with(ResponseTemplate::new(302).insert_header("location", location))
            .mount(&server)
            .await;
    }

    let addr = *server.address();
    let backend =
        default_backend().with_test_fetch_client(static_client(addr), VIDEO_DOWNLOAD_MAX_BYTES);
    let work_dir = tempfile::tempdir().unwrap();

    for hop in ["/to-imds", "/to-rfc2765", "/to-loopback"] {
        let url = format!("http://media.example:{}{hop}", addr.port());
        let err = backend
            .materialize_source(&url, work_dir.path())
            .await
            .expect_err(hop);
        assert!(
            err.to_string().contains("Blocked:"),
            "redirect {hop} must be blocked: {err}"
        );
    }
    assert!(!work_dir.path().join("input_video.bin").exists());
}

#[tokio::test]
async fn remote_video_follows_safe_redirect_and_enforces_size_limit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start.mp4"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/final.mp4"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/final.mp4"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1_u8, 2, 3, 4, 5]))
        .mount(&server)
        .await;

    let addr = *server.address();
    let url = format!("http://media.example:{}/start.mp4", addr.port());
    let work_dir = tempfile::tempdir().unwrap();

    let ok_backend = default_backend().with_test_fetch_client(static_client(addr), 16);
    let saved = ok_backend
        .materialize_source(&url, work_dir.path())
        .await
        .expect("safe redirect under cap succeeds");
    assert_eq!(std::fs::read(&saved).unwrap(), vec![1, 2, 3, 4, 5]);

    let capped_dir = tempfile::tempdir().unwrap();
    let capped_backend = default_backend().with_test_fetch_client(static_client(addr), 4);
    let err = capped_backend
        .materialize_source(&url, capped_dir.path())
        .await
        .expect_err("oversized video must fail");
    assert!(
        err.to_string().contains("exceeds limit 4"),
        "expected size limit error, got: {err}"
    );
    assert!(!capped_dir.path().join("input_video.bin").exists());
}
