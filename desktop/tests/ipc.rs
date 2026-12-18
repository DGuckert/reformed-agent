//! Headless Tauri v2 IPC integration tests using `tauri::test::mock_builder()`.

use serde_json::json;
use tauri::WebviewWindow;
use tauri::WebviewWindowBuilder;
use tauri::ipc::CallbackFn;
use tauri::ipc::InvokeBody;
use tauri::test::INVOKE_KEY;
use tauri::test::MockRuntime;
use tauri::test::get_ipc_response;
use tauri::test::mock_builder;
use tauri::test::mock_context;
use tauri::test::noop_assets;
use tauri::webview::InvokeRequest;

use reformed_desktop_tauri::gateway::ValidatedGatewayUrl;
use reformed_desktop_tauri::ipc;
use reformed_desktop_tauri::markdown::RenderedMarkdown;
use reformed_desktop_tauri::state::AppInfo;
use reformed_desktop_tauri::state::AppState;

fn make_request(
    webview: &WebviewWindow<MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> InvokeRequest {
    InvokeRequest {
        cmd: cmd.to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: webview.url().expect("mock webview should expose its url"),
        body: InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_owned(),
    }
}

#[test]
fn ipc_round_trip_enforces_markdown_sanitisation_and_loopback_pinning() {
    let app = ipc::configure_builder(mock_builder(), AppState::new(false, false, None))
        .build(mock_context(noop_assets()))
        .expect("mock tauri app should build");
    let webview = WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .expect("mock webview should build");

    let info: AppInfo = get_ipc_response(&webview, make_request(&webview, "app_info", json!({})))
        .expect("app_info must succeed")
        .deserialize()
        .expect("valid AppInfo");
    assert_eq!(info.license, "MIT");
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));

    let rendered: RenderedMarkdown = get_ipc_response(
        &webview,
        make_request(
            &webview,
            "render_markdown",
            json!({ "input": "[bad](vbscript:msgbox(1)) [ok](https://example.test)" }),
        ),
    )
    .expect("render_markdown must succeed")
    .deserialize()
    .expect("valid RenderedMarkdown");
    assert!(!rendered.html.contains("vbscript:"));
    assert!(rendered.html.contains("https://example.test"));

    let validated: ValidatedGatewayUrl = get_ipc_response(
        &webview,
        make_request(
            &webview,
            "validate_gateway_url",
            json!({ "url": "ws://localhost:9120/ws" }),
        ),
    )
    .expect("loopback localhost url must pass")
    .deserialize()
    .expect("valid ValidatedGatewayUrl");
    assert_eq!(validated.host, "localhost");
    assert_eq!(validated.port, 9120);
}
