// ---------------------------------------------------------------------------
// ContextConfig (`context:` in config.yaml)
// ---------------------------------------------------------------------------

/// The `context:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextConfig {
    /// Compaction engine: `lossless` (or `lcm`, `lcm-x`) archives the turns
    /// each compaction replaces. Unset keeps the default compressor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
}

impl ContextConfig {
    /// True when nothing is set; a saved config then omits the section.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// True when `engine` names the lossless engine. `compressor` names the
    /// default; any other value means the default compressor, with a warning
    /// once a process (this runs for every request).
    pub fn lossless(&self) -> bool {
        static WARNED: std::sync::Once = std::sync::Once::new();
        match self.engine.as_deref().map(str::trim) {
            Some("lossless" | "lcm" | "lcm-x") => true,
            None | Some("" | "compressor") => false,
            Some(other) => {
                WARNED.call_once(|| {
                    tracing::warn!(
                        engine = other,
                        "unknown context.engine; using the default compressor"
                    );
                });
                false
            }
        }
    }
}
