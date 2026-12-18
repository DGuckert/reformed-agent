//! Lock-free application state shared across Tauri IPC commands.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;

use serde::Deserialize;
use serde::Serialize;

use crate::gateway::GATEWAY_PROTOCOL;
use crate::gateway::GatewayMode;
use crate::gateway::GatewayStatus;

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

/// Shared Tauri managed state. Uses atomics so commands never contend or poison a mutex.
#[derive(Debug)]
pub struct AppState {
    theme: AtomicU8,
    first_frame_signaled: AtomicBool,
    attach_gateway: bool,
    exit_after_first_frame: bool,
    gateway_endpoint: Option<String>,
}

impl AppState {
    /// Creates initial application state from parsed CLI flags and optional validated endpoint.
    #[must_use]
    pub fn new(
        attach_gateway: bool,
        exit_after_first_frame: bool,
        gateway_endpoint: Option<String>,
    ) -> Self {
        Self {
            theme: AtomicU8::new(ThemePreference::System.to_u8()),
            first_frame_signaled: AtomicBool::new(false),
            attach_gateway,
            exit_after_first_frame,
            gateway_endpoint,
        }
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

    /// Builds the `gateway_status` snapshot.
    #[must_use]
    pub fn gateway_status(&self) -> GatewayStatus {
        let mode = if self.attach_gateway {
            GatewayMode::Attached
        } else {
            GatewayMode::Owned
        };
        GatewayStatus {
            mode,
            state: "standby".to_owned(),
            protocol: GATEWAY_PROTOCOL.to_owned(),
            loopback_only: true,
            endpoint: self.gateway_endpoint.clone(),
        }
    }

    /// Marks first-frame readiness; returns true only on the first call when auto-exit is armed.
    pub fn mark_first_frame_ready(&self) -> bool {
        let was_signaled = self.first_frame_signaled.swap(true, Ordering::SeqCst);
        self.exit_after_first_frame && !was_signaled
    }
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
    fn app_info_and_gateway_status_reflect_configuration() {
        let owned = AppState::new(false, false, None);
        let owned_info = owned.app_info();
        assert_eq!(owned_info.name, TITLE);
        assert_eq!(owned_info.motto, MOTTO);
        assert!(!owned_info.attach_gateway);
        assert_eq!(owned.gateway_status().mode, GatewayMode::Owned);

        let attached = AppState::new(true, true, Some("ws://127.0.0.1:9120/ws".to_owned()));
        let status = attached.gateway_status();
        assert_eq!(status.mode, GatewayMode::Attached);
        assert!(status.loopback_only);
        assert_eq!(status.endpoint.as_deref(), Some("ws://127.0.0.1:9120/ws"));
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
