//! Application state shared across Tauri IPC commands without poisoning mutexes.

use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::hash::BuildHasher;
use std::hash::Hasher;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::sync::watch;

use crate::gateway::GATEWAY_PROTOCOL;
use crate::gateway::GatewayMode;
use crate::gateway::GatewayStatus;
use crate::onboarding;
use crate::onboarding::OnboardingStatus;
use crate::rpc::GatewayToken;
use crate::rpc::RpcClient;

/// Window title matching the existing desktop identity.
pub const TITLE: &str = "Reformed Agent Desktop";
/// Easter egg shown on the About view once 'semper' is typed.
pub const MOTTO: &str = "Semper reformanda: always reforming.";
/// Active runtime identifier printed for smoke diagnostics.
pub const RUNTIME_NAME: &str = "tauri-v2-wry";

/// User-selected UI colour theme preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    fn to_u8(self) -> u8 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }
}

/// Application metadata returned by the `app_info` IPC command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub binary: String,
    pub version: String,
    pub license: String,
    pub repository: String,
    pub motto: String,
    pub theme: ThemePreference,
    pub attach_gateway: bool,
    pub exit_after_first_frame: bool,
}

/// Acknowledgement returned by the `first_frame_ready` IPC command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstFrameAck {
    pub acknowledged: bool,
    pub will_exit: bool,
    pub runtime: String,
}

/// Shared Tauri managed state using atomics, `watch`, and async `Mutex` (zero lock poisoning).
pub struct AppState {
    theme: AtomicU8,
    first_frame_signaled: AtomicBool,
    attach_gateway: bool,
    exit_after_first_frame: bool,
    home_dir: Option<PathBuf>,
    gateway_status: watch::Sender<GatewayStatus>,
    onboarding: watch::Sender<OnboardingStatus>,
    connection_gen: AtomicU64,
    live_client: Mutex<Option<(u64, RpcClient)>>,
    pending_ticket: Box<Mutex<Option<GatewayToken>>>,
    launch_id: Box<str>,
    op_counter: AtomicU64,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("theme", &self.theme())
            .field("attach_gateway", &self.attach_gateway)
            .field("exit_after_first_frame", &self.exit_after_first_frame)
            .finish()
    }
}

impl AppState {
    /// Creates initial application state without a home directory override.
    #[must_use]
    pub fn new(
        attach_gateway: bool,
        exit_after_first_frame: bool,
        gateway_endpoint: Option<String>,
    ) -> Self {
        Self::with_home(
            attach_gateway,
            exit_after_first_frame,
            gateway_endpoint,
            None,
        )
    }

    /// Creates initial application state anchored to an optional Hermes home directory.
    #[must_use]
    pub fn with_home(
        attach_gateway: bool,
        exit_after_first_frame: bool,
        gateway_endpoint: Option<String>,
        home_dir: Option<PathBuf>,
    ) -> Self {
        let mode = if attach_gateway {
            GatewayMode::Attached
        } else {
            GatewayMode::Owned
        };
        let initial_gateway = GatewayStatus {
            mode,
            state: "standby".to_owned(),
            protocol: GATEWAY_PROTOCOL.to_owned(),
            loopback_only: true,
            endpoint: gateway_endpoint,
        };
        let initial_onboarding = onboarding::detect_local_onboarding(home_dir.as_deref());
        let (gateway_status, _) = watch::channel(initial_gateway);
        let (onboarding_tx, _) = watch::channel(initial_onboarding);
        Self {
            theme: AtomicU8::new(ThemePreference::System.to_u8()),
            first_frame_signaled: AtomicBool::new(false),
            attach_gateway,
            exit_after_first_frame,
            home_dir,
            gateway_status,
            onboarding: onboarding_tx,
            connection_gen: AtomicU64::new(0),
            live_client: Mutex::new(None),
            pending_ticket: Box::new(Mutex::new(None)),
            launch_id: generate_launch_id().into_boxed_str(),
            op_counter: AtomicU64::new(1),
        }
    }

    /// Stores a one-use local-mode ticket in Rust memory for the next `connect_gateway` dial.
    pub async fn set_pending_ticket(&self, ticket: GatewayToken) {
        *self.pending_ticket.lock().await = Some(ticket);
    }

    /// Takes and consumes any pending one-use ticket stored for the next dial.
    pub async fn take_pending_ticket(&self) -> Option<GatewayToken> {
        self.pending_ticket.lock().await.take()
    }

    /// Returns the configured Hermes home directory, if known.
    #[must_use]
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.clone()
    }

    /// Returns the currently active theme preference.
    #[must_use]
    pub fn theme(&self) -> ThemePreference {
        ThemePreference::from_u8(self.theme.load(Ordering::Relaxed))
    }

    /// Updates and returns the theme preference.
    pub fn set_theme(&self, theme: ThemePreference) -> ThemePreference {
        self.theme.store(theme.to_u8(), Ordering::Relaxed);
        theme
    }

    /// Builds the `app_info` snapshot.
    #[must_use]
    pub fn app_info(&self) -> AppInfo {
        AppInfo {
            name: TITLE.to_owned(),
            binary: "reformed-desktop".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            license: env!("CARGO_PKG_LICENSE").to_owned(),
            repository: env!("CARGO_PKG_REPOSITORY").to_owned(),
            motto: MOTTO.to_owned(),
            theme: self.theme(),
            attach_gateway: self.attach_gateway,
            exit_after_first_frame: self.exit_after_first_frame,
        }
    }

    /// Returns the live `gateway_status` snapshot.
    #[must_use]
    pub fn gateway_status(&self) -> GatewayStatus {
        self.gateway_status.borrow().clone()
    }

    /// Installs a new live RPC client, marks the gateway connected, and closes any prior socket.
    pub async fn install_client(
        &self,
        client: RpcClient,
        endpoint: String,
    ) -> (u64, GatewayStatus) {
        let protocol = client.protocol_name().to_owned();
        let (generation, previous, status) = {
            let mut guard = self.live_client.lock().await;
            let generation = self.connection_gen.fetch_add(1, Ordering::AcqRel) + 1;
            let previous = guard.replace((generation, client));
            self.gateway_status.send_modify(|st| {
                st.state = "connected".to_owned();
                st.protocol = protocol;
                st.endpoint = Some(endpoint);
            });
            (generation, previous, self.gateway_status())
        };
        if let Some((_, old)) = previous {
            old.close();
        }
        (generation, status)
    }

    /// Returns whether `generation` still matches the currently active gateway connection.
    #[must_use]
    pub fn is_current_connection(&self, generation: u64) -> bool {
        self.connection_gen.load(Ordering::Acquire) == generation
    }

    /// Returns the live gateway status only when `generation` is still installed and active.
    pub async fn live_status_for(&self, generation: u64) -> Option<GatewayStatus> {
        let guard = self.live_client.lock().await;
        let (active_gen, _) = guard.as_ref()?;
        if *active_gen != generation {
            return None;
        }
        Some(self.gateway_status())
    }

    /// Runs `emit` while holding the connection lock only if `generation` is still current.
    pub async fn with_current_connection(&self, generation: u64, emit: impl FnOnce()) -> bool {
        let guard = self.live_client.lock().await;
        if guard
            .as_ref()
            .is_none_or(|(active_gen, _)| *active_gen != generation)
        {
            return false;
        }
        emit();
        true
    }

    /// Clears the live client, updates status to disconnected, and invokes `emit` while holding
    /// the connection lock, only when `generation` is still current.
    pub async fn disconnect_and_emit(&self, generation: u64, emit: impl FnOnce()) -> bool {
        let mut guard = self.live_client.lock().await;
        if guard
            .as_ref()
            .is_none_or(|(active_gen, _)| *active_gen != generation)
        {
            return false;
        }
        guard.take();
        self.gateway_status.send_modify(|status| {
            status.state = "disconnected".to_owned();
        });
        emit();
        true
    }

    /// Returns a clone of the active RPC client or an actionable error when disconnected.
    pub async fn active_client(&self) -> Result<RpcClient, String> {
        self.live_client
            .lock()
            .await
            .as_ref()
            .map(|(_, client)| client.clone())
            .ok_or_else(|| {
                "Gateway is not connected. Connect to a loopback gateway first.".to_owned()
            })
    }

    /// Allocates a canonical client operation identifier (`>= 16` ASCII characters) scoped to
    /// this launch's random namespace so sequence numbers never collide across restarts.
    #[must_use]
    pub fn next_op_id(&self, prefix: &str) -> String {
        let seq = self.op_counter.fetch_add(1, Ordering::Relaxed);
        format!("desktop-{prefix}-{}-{seq:08x}", self.launch_id)
    }

    /// Returns the current non-blocking onboarding status snapshot.
    #[must_use]
    pub fn onboarding_status(&self) -> OnboardingStatus {
        self.onboarding.borrow().clone()
    }

    /// Dismisses the non-blocking onboarding banner and returns the updated snapshot.
    pub fn dismiss_onboarding(&self) -> OnboardingStatus {
        self.onboarding.send_modify(|status| {
            *status = status.dismiss();
        });
        self.onboarding_status()
    }

    /// Updates onboarding state from an authoritative live gateway `setup.status` reply.
    pub fn apply_gateway_setup(
        &self,
        ready: bool,
        reason: &str,
        provider_configured: bool,
    ) -> OnboardingStatus {
        self.onboarding.send_modify(|status| {
            *status = status.with_gateway_setup(ready, reason, provider_configured);
        });
        self.onboarding_status()
    }

    /// Updates onboarding state from an authoritative live gateway `setup.status` reply
    /// only while `generation` remains the active connection under the connection lock.
    pub async fn apply_gateway_setup_for(
        &self,
        generation: u64,
        ready: bool,
        reason: &str,
        provider_configured: bool,
    ) -> OnboardingStatus {
        let guard = self.live_client.lock().await;
        if guard
            .as_ref()
            .is_some_and(|(active_gen, _)| *active_gen == generation)
        {
            self.onboarding.send_modify(|status| {
                *status = status.with_gateway_setup(ready, reason, provider_configured);
            });
        }
        self.onboarding_status()
    }

    /// Marks first-frame readiness; returns true only on the first call when auto-exit is armed.
    pub fn mark_first_frame_ready(&self) -> bool {
        let was_signaled = self.first_frame_signaled.swap(true, Ordering::SeqCst);
        self.exit_after_first_frame && !was_signaled
    }
}

fn generate_launch_id() -> String {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut parts = [0_u64; 2];
    for (idx, slot) in parts.iter_mut().enumerate() {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(pid);
        hasher.write_u128(nanos);
        hasher.write_usize(idx);
        *slot = hasher.finish();
    }
    format!("{:016x}{:016x}", parts[0], parts[1])
}

/// Resolves the active Hermes home directory from an explicit override or user home fallback.
pub fn resolve_home_dir(
    env_override: Option<OsString>,
    fallback_home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(raw) = env_override {
        let trimmed = raw.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    fallback_home
        .map(|home| home.join(".hermes"))
        .ok_or_else(|| "could not determine home directory; set HERMES_HOME".to_owned())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use crate::gateway::GatewayMode;

    use super::AppState;
    use super::MOTTO;
    use super::TITLE;
    use super::ThemePreference;
    use super::resolve_home_dir;

    #[test]
    fn theme_round_trips_across_all_variants() {
        let state = AppState::new(false, false, None);
        assert_eq!(state.theme(), ThemePreference::System);
        assert_eq!(
            state.set_theme(ThemePreference::Light),
            ThemePreference::Light
        );
        assert_eq!(state.theme(), ThemePreference::Light);
        assert_eq!(
            state.set_theme(ThemePreference::Dark),
            ThemePreference::Dark
        );
        assert_eq!(state.theme(), ThemePreference::Dark);
        assert_eq!(
            state.set_theme(ThemePreference::System),
            ThemePreference::System
        );
        assert_eq!(state.theme(), ThemePreference::System);
    }

    #[test]
    fn app_info_gateway_status_and_onboarding_reflect_configuration() {
        let owned = AppState::new(false, false, None);
        let owned_info = owned.app_info();
        assert_eq!(owned_info.name, TITLE);
        assert_eq!(owned_info.motto, MOTTO);
        assert!(!owned_info.attach_gateway);
        assert_eq!(owned.gateway_status().mode, GatewayMode::Owned);
        assert!(format!("{owned:?}").contains("AppState"));

        let attached = AppState::with_home(
            true,
            true,
            Some("ws://127.0.0.1:9120/ws".to_owned()),
            Some(PathBuf::from("nonexistent-test-home")),
        );
        assert_eq!(
            attached.home_dir(),
            Some(PathBuf::from("nonexistent-test-home"))
        );
        let status = attached.gateway_status();
        assert_eq!(status.mode, GatewayMode::Attached);
        assert!(status.loopback_only);
        assert_eq!(status.endpoint.as_deref(), Some("ws://127.0.0.1:9120/ws"));
        assert!(attached.is_current_connection(0));
        assert!(!attached.is_current_connection(1));
        let op1 = attached.next_op_id("req");
        let op2 = owned.next_op_id("req");
        assert!(op1.len() >= 16 && op1.len() <= 128);
        assert_ne!(
            op1, op2,
            "separate launches must use distinct random operation namespaces"
        );

        let initial_ob = attached.onboarding_status();
        assert!(initial_ob.visible);
        assert!(!initial_ob.blocking);
        let dismissed = attached.dismiss_onboarding();
        assert!(!dismissed.visible);
        let ready = attached.apply_gateway_setup(true, "ready", true);
        assert!(!ready.needs_setup);
    }

    #[test]
    fn first_frame_exit_triggers_at_most_once() {
        let armed = AppState::new(false, true, None);
        assert!(armed.mark_first_frame_ready(), "first call should trigger");
        assert!(
            !armed.mark_first_frame_ready(),
            "second call must not re-trigger"
        );

        let unarmed = AppState::new(false, false, None);
        assert!(!unarmed.mark_first_frame_ready());
    }

    #[test]
    fn resolve_home_dir_prefers_non_empty_override_then_fallback() {
        let explicit = resolve_home_dir(
            Some(OsString::from("  custom-home  ")),
            Some(PathBuf::from("ignored")),
        )
        .expect("explicit override should win");
        assert_eq!(explicit, PathBuf::from("custom-home"));

        let fallback = resolve_home_dir(Some(OsString::from("   ")), Some(PathBuf::from("user")))
            .expect("blank override should fall back");
        assert_eq!(fallback, PathBuf::from("user").join(".hermes"));

        let missing = resolve_home_dir(None, None).expect_err("missing both must fail");
        assert!(missing.contains("HERMES_HOME"));
    }
}
