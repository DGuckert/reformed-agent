//! `stt.local.*` read from `config.yaml`, and the `whisper-cli` arguments it gives.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// Upstream's command transcription allows 300 seconds (`local.py:362`).
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
/// Upstream runs `whisper-cli -t 4` (`whisper_cpp.py:53`).
const DEFAULT_THREADS: u64 = 4;

/// `stt.local.*` and `stt.language` as `whisper-cli` uses them. Upstream's
/// `unload_after_idle_seconds` is accepted and has no effect: each transcription is a new
/// process, so the model is never kept loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalConfig {
    pub model: String,
    /// A Whisper language code, or `auto`.
    pub language: String,
    pub initial_prompt: String,
    pub vad: bool,
    pub vad_min_silence_ms: u64,
    pub no_speech_prob_threshold: f64,
    pub logprob_threshold: f64,
    pub timeout: Duration,
    pub threads: u64,
    /// A user-built `whisper-cli`, for hosts with no official build.
    pub binary: String,
    pub binary_sha256: String,
    /// Settings that were replaced or ignored, for the log.
    pub warnings: Vec<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).map(str::trim)
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

/// A Whisper language code from `raw` (`en`, `en-AU` and `en_AU` give `en`), or `auto`
/// when it is blank or not a code.
pub(super) fn language_code(raw: &str, warnings: &mut Vec<String>) -> String {
    let folded = raw.trim().to_ascii_lowercase().replace('_', "-");
    let code = folded.split('-').next().unwrap_or_default();
    if code.is_empty() || code == "auto" {
        return "auto".to_string();
    }
    if (code.len() == 2 || code == "haw" || code == "yue")
        && code.bytes().all(|b| b.is_ascii_lowercase())
    {
        return code.to_string();
    }
    warnings.push(format!(
        "stt language {raw:?} is not a Whisper language code; detecting the language instead"
    ));
    "auto".to_string()
}

impl LocalConfig {
    /// Reads the `stt` block of `config.yaml`; anything missing takes upstream's default.
    pub fn from_stt(stt: &Value) -> Self {
        let local = stt.get("local").unwrap_or(&Value::Null);
        let mut warnings = Vec::new();

        let model = model_name(local, &mut warnings);

        // `stt.local.language` wins; blank inherits `stt.language`, whose default is `en`
        // and whose blank means detect the language.
        let language = text(local, "language")
            .filter(|l| !l.is_empty())
            .or_else(|| text(stt, "language"))
            .unwrap_or("en");
        let language = language_code(language, &mut warnings);

        warn_gpu_keys(local, &mut warnings);
        let timeout = number(local, "timeout_seconds")
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .filter(|limit| !limit.is_zero())
            .unwrap_or(DEFAULT_TIMEOUT);
        Self {
            model,
            language,
            initial_prompt: text(local, "initial_prompt")
                .unwrap_or_default()
                .to_string(),
            vad: local.get("vad").and_then(Value::as_bool).unwrap_or(true),
            vad_min_silence_ms: local
                .get("vad_min_silence_ms")
                .and_then(Value::as_u64)
                .unwrap_or(500),
            no_speech_prob_threshold: number(local, "no_speech_prob_threshold").unwrap_or(0.6),
            logprob_threshold: number(local, "logprob_threshold").unwrap_or(-1.0),
            timeout,
            threads: local
                .get("threads")
                .and_then(Value::as_u64)
                .filter(|t| *t > 0)
                .unwrap_or(DEFAULT_THREADS),
            binary: text(local, "binary").unwrap_or_default().to_string(),
            binary_sha256: text(local, "binary_sha256")
                .unwrap_or_default()
                .to_ascii_lowercase(),
            warnings,
        }
    }
}

/// `stt.local.model`, defaulting to `base`; a cloud model name falls back to `base` with a
/// warning, as upstream does.
fn model_name(local: &Value, warnings: &mut Vec<String>) -> String {
    let model = text(local, "model")
        .filter(|m| !m.is_empty())
        .unwrap_or("base");
    if crate::tools::transcription::is_cloud_model(model) {
        warnings.push(format!(
            "stt.local.model {model:?} is a cloud model name; using \"base\""
        ));
        return "base".to_string();
    }
    model.to_string()
}

/// Warns about GPU settings, which whisper-cli on the CPU ignores.
fn warn_gpu_keys(local: &Value, warnings: &mut Vec<String>) {
    for key in ["device", "compute_type"] {
        if let Some(value) = text(local, key).filter(|v| !matches!(*v, "" | "auto" | "cpu")) {
            warnings.push(format!(
                "stt.local.{key} {value:?} is ignored: whisper-cli runs on the CPU"
            ));
        }
    }
}

/// The `stt` block of `config.yaml`, or null when there is none.
pub fn load_stt_config() -> Value {
    hermes_config::load_config_keeping_env(None)
        .map(|config| config.stt)
        .unwrap_or(Value::Null)
}

/// The arguments upstream gives `whisper-cli` (`whisper_cpp.py:53-56`), with the
/// thresholds and prompt from `stt.local`.
pub fn arguments(
    config: &LocalConfig,
    model: &Path,
    vad_model: Option<&Path>,
    audio: &Path,
    output_base: &Path,
    language: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-m".into(),
        model.into(),
        "-f".into(),
        audio.into(),
        "-l".into(),
        language.into(),
        "-t".into(),
        config.threads.to_string().into(),
        "-bs".into(),
        "5".into(),
        "-bo".into(),
        "5".into(),
        "-ng".into(),
        "-nt".into(),
        "-otxt".into(),
        "-of".into(),
        output_base.into(),
        "-nth".into(),
        config.no_speech_prob_threshold.to_string().into(),
        "-lpt".into(),
        config.logprob_threshold.to_string().into(),
    ];
    if !config.initial_prompt.is_empty() {
        args.push("--prompt".into());
        args.push(config.initial_prompt.clone().into());
    }
    if let Some(vad_model) = vad_model {
        args.push("--vad".into());
        args.push("-vm".into());
        args.push(vad_model.into());
        args.push("-vsd".into());
        args.push(config.vad_min_silence_ms.to_string().into());
    }
    args
}

#[cfg(test)]
mod tests;
