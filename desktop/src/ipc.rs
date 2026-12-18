//! Tauri v2 IPC command handlers and shared builder configuration.

use tauri::Builder;
use tauri::Runtime;
use tauri::State;
use tauri::WebviewWindow;

use crate::gateway;
use crate::gateway::GatewayStatus;
use crate::gateway::ValidatedGatewayUrl;
use crate::markdown;
use crate::markdown::MAX_INPUT_BYTES;
use crate::markdown::RenderedMarkdown;
use crate::state::AppInfo;
use crate::state::AppState;
use crate::state::FirstFrameAck;
use crate::state::RUNTIME_NAME;
use crate::state::ThemePreference;

/// Returns desktop version, licence, motto, and active launch metadata.
#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    state.app_info()
}

/// Parses and sanitises Markdown in Rust, rejecting oversized inputs.
#[tauri::command]
pub fn render_markdown(input: String) -> Result<RenderedMarkdown, String> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "markdown input exceeds {MAX_INPUT_BYTES} byte limit"
        ));
    }
    Ok(markdown::render_markdown(&input))
}

/// Returns the current loopback gateway status snapshot.
#[tauri::command]
pub fn gateway_status(state: State<'_, AppState>) -> GatewayStatus {
    state.gateway_status()
}

/// Validates that a candidate gateway URL is strictly loopback-only.
#[tauri::command]
pub fn validate_gateway_url(url: String) -> Result<ValidatedGatewayUrl, String> {
    gateway::validate_gateway_url(&url).map_err(|err| err.to_string())
}

/// Updates the session theme preference.
#[tauri::command]
pub fn set_theme(state: State<'_, AppState>, theme: ThemePreference) -> ThemePreference {
    state.set_theme(theme)
}

/// Records first-frame readiness and closes the window when `--exit-after-first-frame` is armed.
#[tauri::command]
pub fn first_frame_ready<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, AppState>,
) -> FirstFrameAck {
    let will_exit = state.mark_first_frame_ready();
    if will_exit {
        eprintln!("reformed-desktop: first frame ready ({RUNTIME_NAME})");
        let _ = window.close();
    }
    FirstFrameAck {
        acknowledged: true,
        will_exit,
        runtime: RUNTIME_NAME.to_owned(),
    }
}

/// Wires managed state and all Phase 1 IPC commands onto a real or mock Tauri builder.
#[must_use]
pub fn configure_builder<R: Runtime>(builder: Builder<R>, state: AppState) -> Builder<R> {
    builder
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_info,
            render_markdown,
            gateway_status,
            validate_gateway_url,
            set_theme,
            first_frame_ready,
        ])
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use serde_json::json;
    use tauri::Url;
    use tauri::WebviewWindowBuilder;
    use tauri::ipc::CallbackFn;
    use tauri::ipc::InvokeBody;
    use tauri::ipc::InvokeResponseBody;
    use tauri::test::INVOKE_KEY;
    use tauri::test::MockRuntime;
    use tauri::test::get_ipc_response;
    use tauri::test::mock_builder;
    use tauri::test::mock_context;
    use tauri::test::noop_assets;
    use tauri::webview::InvokeRequest;

    use crate::gateway::GatewayMode;
    use crate::gateway::ValidatedGatewayUrl;
    use crate::markdown::MAX_INPUT_BYTES;
    use crate::markdown::RenderedMarkdown;
    use crate::state::AppInfo;
    use crate::state::AppState;
    use crate::state::FirstFrameAck;
    use crate::state::ThemePreference;

    use super::configure_builder;

    fn build_mock_webview(state: AppState) -> tauri::WebviewWindow<MockRuntime> {
        let app = configure_builder(mock_builder(), state)
            .build(mock_context(noop_assets()))
            .expect("mock tauri app should build");
        WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("mock main webview should build")
    }

    fn invoke_with_url(
        webview: &tauri::WebviewWindow<MockRuntime>,
        cmd: &str,
        body: Value,
        url: Url,
    ) -> Result<InvokeResponseBody, Value> {
        let request = InvokeRequest {
            cmd: cmd.to_owned(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url,
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_owned(),
        };
        get_ipc_response(webview, request)
    }

    fn invoke_raw(
        webview: &tauri::WebviewWindow<MockRuntime>,
        cmd: &str,
        body: Value,
    ) -> Result<InvokeResponseBody, Value> {
        let url = webview.url().expect("mock webview should expose its url");
        invoke_with_url(webview, cmd, body, url)
    }

    fn invoke_ok<T: DeserializeOwned>(
        webview: &tauri::WebviewWindow<MockRuntime>,
        cmd: &str,
        body: Value,
    ) -> T {
        invoke_raw(webview, cmd, body)
            .expect("ipc command should succeed")
            .deserialize()
            .expect("ipc JSON response should deserialize")
    }

    #[test]
    fn mock_builder_dispatches_all_core_ipc_commands() {
        let webview = build_mock_webview(AppState::new(
            true,
            false,
            Some("ws://127.0.0.1:9120/ws".to_owned()),
        ));

        let info: AppInfo = invoke_ok(&webview, "app_info", json!({}));
        assert_eq!(info.binary, "reformed-desktop");
        assert_eq!(info.theme, ThemePreference::System);
        assert!(info.attach_gateway);

        let updated: ThemePreference = invoke_ok(&webview, "set_theme", json!({ "theme": "dark" }));
        assert_eq!(updated, ThemePreference::Dark);

        let status: crate::gateway::GatewayStatus =
            invoke_ok(&webview, "gateway_status", json!({}));
        assert_eq!(status.mode, GatewayMode::Attached);
        assert!(status.loopback_only);
        assert_eq!(status.endpoint.as_deref(), Some("ws://127.0.0.1:9120/ws"));

        let validated: ValidatedGatewayUrl = invoke_ok(
            &webview,
            "validate_gateway_url",
            json!({ "url": "http://[::1]:9120/api/health" }),
        );
        assert_eq!(validated.host, "[::1]");
        assert_eq!(validated.port, 9120);

        let rejected = invoke_raw(
            &webview,
            "validate_gateway_url",
            json!({ "url": "https://example.com" }),
        )
        .expect_err("non-loopback url must fail");
        assert!(rejected.to_string().contains("loopback"));
    }

    #[test]
    fn mock_builder_renders_markdown_and_enforces_size_limit() {
        let webview = build_mock_webview(AppState::new(false, false, None));

        let rendered: RenderedMarkdown = invoke_ok(
            &webview,
            "render_markdown",
            json!({ "input": "# Hi\n\n[x](javascript:alert(1)) <script>bad</script>" }),
        );
        assert!(rendered.html.contains("<h1>Hi</h1>"));
        assert!(!rendered.html.contains("javascript:"));
        assert!(!rendered.html.contains("<script>"));

        let oversized = "a".repeat(MAX_INPUT_BYTES + 1);
        let err = invoke_raw(&webview, "render_markdown", json!({ "input": oversized }))
            .expect_err("oversized markdown must fail");
        assert!(err.to_string().contains("byte limit"));
    }

    #[test]
    fn mock_builder_handles_first_frame_ready_with_and_without_exit() {
        let normal = build_mock_webview(AppState::new(false, false, None));
        let ack_normal: FirstFrameAck = invoke_ok(&normal, "first_frame_ready", json!({}));
        assert!(ack_normal.acknowledged);
        assert!(!ack_normal.will_exit);

        let smoke = build_mock_webview(AppState::new(false, true, None));
        let ack_first: FirstFrameAck = invoke_ok(&smoke, "first_frame_ready", json!({}));
        assert!(ack_first.acknowledged);
        assert!(ack_first.will_exit);

        let ack_second: FirstFrameAck = invoke_ok(&smoke, "first_frame_ready", json!({}));
        assert!(ack_second.acknowledged);
        assert!(!ack_second.will_exit);
    }

    #[test]
    fn mock_builder_rejects_ipc_from_remote_origin() {
        let webview = build_mock_webview(AppState::new(false, false, None));
        let remote_url = "https://example.com"
            .parse()
            .expect("remote test url should parse");
        let err = invoke_with_url(&webview, "app_info", json!({}), remote_url)
            .expect_err("remote origin must be rejected by Tauri ACL");
        assert!(
            err.to_string().contains("not allowed"),
            "expected ACL rejection for remote origin, got: {err}"
        );
    }
}
