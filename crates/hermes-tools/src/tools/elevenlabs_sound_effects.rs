//! `elevenlabs_sound_effect`: a text description to an audio file through the
//! ElevenLabs Sound Effects API (ported from the `elevenlabs-sound-effects`
//! Hermes Agent plugin).
//!
//! `POST {api_base_url}/v1/sound-generation?output_format=<fmt>` with
//! `{text, loop, model_id, duration_seconds?, prompt_influence?}` and the
//! `xi-api-key` header returns the audio bytes. The file is saved as a new
//! file under `<HERMES_HOME>/cache/audio/` and the result carries a
//! `MEDIA:<path>` line for the reply. Everything that could waste a billed
//! call (bad input, a setting outside its choices, a malformed key) is refused
//! before the request goes out.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use regex::Regex;
use reqwest::{redirect, Client, StatusCode};
use serde_json::{json, Map, Value};
use tokio::io::AsyncWriteExt;
use url::{Host, Url};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

mod text;

use text::{api_error, is_audio, slug};

pub const API_KEY_ENV: &str = "ELEVENLABS_API_KEY";
/// The config.yaml section holding `sound_model`, `output_format` and `api_base_url`.
const SETTINGS_KEY: &str = "elevenlabs_sound_effects";
const MODELS: [&str; 2] = ["eleven_text_to_sound_v2", "eleven_text_to_sound_v3"];
/// `output_format` choices and the file extension each is saved under
/// (ElevenLabs' opus is Ogg Opus).
const FORMATS: [(&str, &str); 6] = [
    ("mp3_44100_128", "mp3"),
    ("mp3_44100_192", "mp3"),
    ("opus_48000_128", "opus"),
    ("opus_48000_192", "opus"),
    ("wav_44100", "wav"),
    ("wav_48000", "wav"),
];
const DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
const MIN_SECONDS: f64 = 0.5;
const MAX_SECONDS: f64 = 30.0;
/// ElevenLabs answers a longer description with HTTP 400.
const MAX_PROMPT_CHARS: usize = 450;
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const DEADLINE: Duration = Duration::from_secs(180);
/// 30 s of 48 kHz WAV is about 6 MB; the cap only stops a misbehaving
/// endpoint from filling memory.
const MAX_AUDIO_BYTES: usize = 50 * 1024 * 1024;
const NO_RETRY: &str =
    "Retrying right away will not help: tell the user and let them decide when to try again.";
const KEYS_URL: &str = "https://elevenlabs.io/app/settings/api-keys";

/// A length written into the prompt, which ElevenLabs ignores.
static LENGTH_IN_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d+(?:\.\d+)?\s*-?\s*(?:secs?|seconds?)\b").expect("valid regex")
});
static NON_SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").expect("valid regex"));

/// Settings from config.yaml, read once when the tool is registered; a change
/// takes effect after a restart. They are checked on each call.
#[derive(Debug, Default, PartialEq)]
struct Settings {
    sound_model: Option<String>,
    output_format: Option<String>,
    api_base_url: Option<String>,
}

impl Settings {
    fn from_config_root(root: Option<&serde_yaml::Value>) -> Self {
        let section = root.and_then(|root| root.get(SETTINGS_KEY));
        let field = |key: &str| {
            let value = section?.get(key).filter(|value| !value.is_null())?;
            let text = match value.as_str() {
                Some(text) => text.to_string(),
                None => serde_yaml::to_string(value).unwrap_or_default(),
            };
            Some(text.trim().to_string()).filter(|text| !text.is_empty())
        };
        Self {
            sound_model: field("sound_model"),
            output_format: field("output_format"),
            api_base_url: field("api_base_url"),
        }
    }

    /// `(model, output_format, extension, base URL)`. A value outside the
    /// choices is refused: ElevenLabs would bill for audio saved under the
    /// wrong extension or rejected.
    fn resolve(&self) -> Result<(&'static str, &'static str, &'static str, Url), String> {
        let chosen = self.sound_model.as_deref().unwrap_or(MODELS[0]);
        let Some(model) = MODELS.iter().copied().find(|name| *name == chosen) else {
            return Err(format!(
                "{SETTINGS_KEY}.sound_model is {chosen:?}; use one of {}",
                MODELS.join(", ")
            ));
        };
        let format = self.output_format.as_deref().unwrap_or(FORMATS[0].0);
        let Some(&(format, extension)) = FORMATS.iter().find(|(name, _)| *name == format) else {
            let names: Vec<_> = FORMATS.iter().map(|(name, _)| *name).collect();
            return Err(format!(
                "{SETTINGS_KEY}.output_format is {format:?}; use one of {}",
                names.join(", ")
            ));
        };
        let base = self.api_base_url.as_deref().unwrap_or(DEFAULT_BASE_URL);
        let invalid = || format!("{SETTINGS_KEY}.api_base_url must be an https URL");
        let url = Url::parse(base)
            .ok()
            .filter(|url| matches!(url.scheme(), "https" | "http"))
            .ok_or_else(invalid)?;
        let loopback = match url.host().ok_or_else(invalid)? {
            Host::Domain(domain) => domain == "localhost",
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
        };
        // Plain http would send the key in cleartext; only a local stand-in may use it.
        if url.scheme() == "http" && !loopback {
            return Err(format!(
                "{SETTINGS_KEY}.api_base_url must use https (http is allowed only for localhost)"
            ));
        }
        Ok((model, format, extension, url))
    }
}

/// `url` without userinfo, for error text.
fn display_url(url: &Url) -> String {
    let mut shown = url.clone();
    let _ = shown.set_username("");
    let _ = shown.set_password(None);
    shown.as_str().trim_end_matches('/').to_string()
}

/// `params[key]` as a number in `low..=high`; `None` when absent, null or "".
fn number(params: &Value, key: &str, low: f64, high: f64) -> Result<Option<f64>, String> {
    let raw = match params.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(text)) if text.is_empty() => return Ok(None),
        Some(raw) => raw,
    };
    let value = match raw {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .ok_or_else(|| format!("{key} must be a number between {low} and {high}"))?;
    if (low..=high).contains(&value) {
        Ok(Some(value))
    } else {
        Err(format!(
            "{key} must be between {low} and {high} (got {raw})"
        ))
    }
}

/// `loop` as a boolean; a string like "yes" or "off" is accepted.
fn loop_flag(params: &Value) -> Result<bool, String> {
    let Some(raw) = params.get("loop").filter(|raw| !raw.is_null()) else {
        return Ok(false);
    };
    if let Some(flag) = raw.as_bool() {
        return Ok(flag);
    }
    match raw
        .as_str()
        .map(|text| text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("true" | "1" | "yes" | "on") => Ok(true),
        Some("false" | "0" | "no" | "off" | "") => Ok(false),
        _ => Err(format!("loop must be true or false (got {raw})")),
    }
}

/// The JSON body for one call, or a message the model can act on.
fn build_request(params: &Value, model: &str) -> Result<Value, String> {
    let prompt = params
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if prompt.is_empty() {
        return Err("prompt is required: describe the sound effect to generate".into());
    }
    let chars = prompt.chars().count();
    if chars > MAX_PROMPT_CHARS {
        return Err(format!(
            "prompt is {chars} characters long; shorten it to at most {MAX_PROMPT_CHARS} characters"
        ));
    }
    let mut body = Map::new();
    body.insert("text".into(), json!(prompt));
    body.insert("loop".into(), json!(loop_flag(params)?));
    body.insert("model_id".into(), json!(model));
    match number(params, "duration_seconds", MIN_SECONDS, MAX_SECONDS)? {
        Some(duration) => {
            body.insert("duration_seconds".into(), json!(duration));
        }
        None => {
            if let Some(named) = LENGTH_IN_PROMPT.find(prompt) {
                return Err(format!(
                    "the prompt names a length ({:?}) but duration_seconds is not set: ElevenLabs \
                     ignores lengths written in the prompt and bills an unset length at a higher \
                     flat rate. Pass duration_seconds ({MIN_SECONDS}-{MAX_SECONDS}) for the clip's \
                     total length; drop that length from the prompt, but keep timing that \
                     describes the sound itself (e.g. 'a beep every 2 seconds').",
                    named.as_str()
                ));
            }
        }
    }
    if let Some(influence) = number(params, "prompt_influence", 0.0, 1.0)? {
        body.insert("prompt_influence".into(), json!(influence));
    }
    Ok(Value::Object(body))
}

enum Failure {
    Transport(reqwest::Error),
    OverCap,
}

/// The `elevenlabs_sound_effect` tool.
pub struct ElevenLabsSoundEffectHandler {
    client: Client,
    api_key: Option<String>,
    settings: Settings,
    media_root: PathBuf,
    output_dir: PathBuf,
    read_timeout: Duration,
    deadline: Duration,
    max_audio_bytes: usize,
}

impl ElevenLabsSoundEffectHandler {
    /// Key from `ELEVENLABS_API_KEY`, settings from config.yaml, files under
    /// `<HERMES_HOME>/cache/audio/`, inside the gateway's media roots.
    pub fn from_env() -> Self {
        let home = hermes_config::hermes_home();
        let output_dir = home.join("cache").join("audio");
        Self::new(
            std::env::var(API_KEY_ENV).ok(),
            crate::backends::image_gen::load_config_yaml_root().as_ref(),
            output_dir,
            READ_TIMEOUT,
            DEADLINE,
        )
        .with_media_root(home)
    }

    fn with_media_root(mut self, media_root: PathBuf) -> Self {
        self.media_root = media_root;
        self
    }

    fn new(
        api_key: Option<String>,
        config_root: Option<&serde_yaml::Value>,
        output_dir: PathBuf,
        read_timeout: Duration,
        deadline: Duration,
    ) -> Self {
        // No redirects: the key goes to the configured base URL only. Like
        // `Client::new`, this panics only if the TLS backend cannot start.
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(read_timeout)
            .read_timeout(read_timeout)
            .timeout(deadline)
            .build()
            .expect("the HTTP client builds");
        Self {
            client,
            api_key: api_key
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty()),
            settings: Settings::from_config_root(config_root),
            media_root: output_dir.clone(),
            output_dir,
            read_timeout,
            deadline,
            max_audio_bytes: MAX_AUDIO_BYTES,
        }
    }

    /// True once a key is set; the tool is offered only then.
    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    async fn download(
        &self,
        base: &str,
        output_format: &str,
        body: &Value,
        api_key: &str,
    ) -> Result<(StatusCode, Vec<u8>, reqwest::header::HeaderMap), Failure> {
        let mut response = self
            .client
            .post(format!("{base}/v1/sound-generation"))
            .query(&[("output_format", output_format)])
            .header("xi-api-key", api_key)
            .header("accept", "audio/*")
            .json(body)
            .send()
            .await
            .map_err(Failure::Transport)?;
        // Refuse a declared length over the cap before reading any of it, and
        // a streamed body before the chunk that would take it over.
        let cap = self.max_audio_bytes;
        if response
            .content_length()
            .is_some_and(|length| length > cap as u64)
        {
            return Err(Failure::OverCap);
        }
        let mut audio = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Failure::Transport)? {
            if audio.len() + chunk.len() > cap {
                return Err(Failure::OverCap);
            }
            audio.extend_from_slice(&chunk);
        }
        Ok((response.status(), audio, response.headers().clone()))
    }

    async fn save(
        &self,
        audio: &[u8],
        prompt: &str,
        extension: &str,
    ) -> std::io::Result<(PathBuf, String)> {
        let stamp = jiff::Zoned::now().strftime("%Y%m%d_%H%M%S").to_string();
        let sound_id: String = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let filename = format!("sfx_{}_{stamp}_{sound_id}.{extension}", slug(prompt));
        let (file, path) = create_new_under_root(&self.media_root, &self.output_dir, &filename)?;
        let mut file = tokio::fs::File::from_std(file);
        file.write_all(audio).await?;
        file.flush().await?;
        Ok((path, sound_id))
    }
}

#[cfg(unix)]
fn checked_fd(fd: libc::c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // SAFETY: fd >= 0 is a freshly opened owned descriptor.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }
}

/// Opens `root` and every relative component of `output_dir` with
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` via `openat`, then creates `filename`
/// with `O_CREAT | O_EXCL | O_NOFOLLOW` on the pinned directory descriptor so
/// no path-based reopen or symlink swap can escape `root`.
#[cfg(unix)]
fn create_new_under_root(
    root: &Path,
    output_dir: &Path,
    filename: &str,
) -> std::io::Result<(std::fs::File, PathBuf)> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let denied = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "output directory escapes the configured media root",
        )
    };
    let c_str = |bytes: &[u8]| {
        CString::new(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
    };
    let rel = output_dir.strip_prefix(root).map_err(|_| denied())?;
    let _ = std::fs::create_dir_all(root);
    let c_root = c_str(root.as_os_str().as_bytes())?;
    let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: c_root is NUL-terminated; O_DIRECTORY | O_NOFOLLOW rejects symlinks.
    let mut dir = checked_fd(unsafe { libc::open(c_root.as_ptr(), dir_flags) })?;
    for component in rel.components() {
        let std::path::Component::Normal(part) = component else {
            return Err(denied());
        };
        let c_part = c_str(part.as_bytes())?;
        // SAFETY: dir is an open directory fd and c_part is NUL-terminated.
        let _ = unsafe { libc::mkdirat(dir.as_raw_fd(), c_part.as_ptr(), 0o700) };
        // SAFETY: dir is an open directory fd; O_DIRECTORY | O_NOFOLLOW rejects symlinks.
        dir = checked_fd(unsafe { libc::openat(dir.as_raw_fd(), c_part.as_ptr(), dir_flags) })?;
    }
    let c_name = c_str(filename.as_bytes())?;
    let file_flags =
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: dir is an open directory fd; O_CREAT | O_EXCL | O_NOFOLLOW creates a fresh file.
    let file_fd =
        checked_fd(unsafe { libc::openat(dir.as_raw_fd(), c_name.as_ptr(), file_flags, 0o600) })?;
    Ok((std::fs::File::from(file_fd), output_dir.join(filename)))
}

/// Non-Unix fallback (Windows): checks `symlink_metadata` along every relative
/// component before `create_dir_all`, verifies canonical containment inside
/// `root`, and opens with `create_new(true)`. Under the local same-user
/// `HERMES_HOME` trust model on Windows, symlink creation requires Developer
/// Mode or elevated privilege, so static reparse/symlink rejection plus
/// canonical containment protects against pre-existing link escapes.
#[cfg(not(unix))]
fn create_new_under_root(
    root: &Path,
    output_dir: &Path,
    filename: &str,
) -> std::io::Result<(std::fs::File, PathBuf)> {
    let denied = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "output directory escapes the configured media root",
        )
    };
    let rel = output_dir.strip_prefix(root).map_err(|_| denied())?;
    let mut cursor = root.to_path_buf();
    let mut parts = rel.components();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(denied()),
            Ok(_) => {}
            Err(_) => break,
        }
        let Some(part) = parts.next() else {
            break;
        };
        cursor.push(part);
    }
    std::fs::create_dir_all(output_dir)?;
    let root_canon = std::fs::canonicalize(root)?;
    let out_canon = std::fs::canonicalize(output_dir)?;
    let dir = out_canon
        .starts_with(&root_canon)
        .then_some(out_canon)
        .ok_or_else(denied)?;
    let path = dir.join(filename);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: never follow a reparse point at the leaf.
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(&path)?;
    Ok((file, path))
}

#[async_trait]
impl ToolHandler for ElevenLabsSoundEffectHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let Some(api_key) = self.api_key.as_deref() else {
            return Err(ToolError::ExecutionFailed(format!(
                "{API_KEY_ENV} is not set. Add your ElevenLabs API key to the .env file in your \
                 Hermes home and restart."
            )));
        };
        if !api_key.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return Err(ToolError::ExecutionFailed(format!(
                "{API_KEY_ENV} contains characters an API key cannot have; re-enter the key."
            )));
        }
        let (mut model, output_format, extension, base) = self
            .settings
            .resolve()
            .map_err(ToolError::ExecutionFailed)?;
        match params.get("model") {
            None | Some(Value::Null) => {}
            Some(Value::String(chosen)) if chosen.is_empty() => {}
            Some(chosen) => {
                model = chosen
                    .as_str()
                    .and_then(|chosen| MODELS.iter().copied().find(|name| *name == chosen))
                    .ok_or_else(|| {
                        ToolError::InvalidParams(format!(
                            "model must be one of {} (got {chosen})",
                            MODELS.join(", ")
                        ))
                    })?;
            }
        }
        let body = build_request(&params, model).map_err(ToolError::InvalidParams)?;
        let shown = display_url(&base);
        let (status, audio, headers) = match self
            .download(
                base.as_str().trim_end_matches('/'),
                output_format,
                &body,
                api_key,
            )
            .await
        {
            Ok(response) => response,
            Err(Failure::Transport(err)) => {
                let what = if err.is_timeout() {
                    format!(
                        "did not send a complete response in time ({} s per read, {} s in all)",
                        self.read_timeout.as_secs_f64(),
                        self.deadline.as_secs_f64()
                    )
                } else {
                    "could not be reached".to_string()
                };
                return Err(ToolError::ExecutionFailed(format!(
                    "ElevenLabs ({shown}) {what}. {NO_RETRY}"
                )));
            }
            Err(Failure::OverCap) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "ElevenLabs ({shown}) sent a response over the {} byte cap. {NO_RETRY}",
                    self.max_audio_bytes
                )));
            }
        };
        if status != StatusCode::OK {
            return Err(ToolError::ExecutionFailed(api_error(status, &audio)));
        }
        if audio.is_empty() {
            return Err(ToolError::ExecutionFailed(
                "ElevenLabs returned an empty audio response".into(),
            ));
        }
        if !is_audio(&audio, extension) {
            let content_type = headers
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("missing Content-Type");
            return Err(ToolError::ExecutionFailed(format!(
                "ElevenLabs returned HTTP 200 with {}, but the response is not recognisable \
                 {extension} audio",
                content_type.split(';').next().unwrap_or(content_type)
            )));
        }
        let prompt = body["text"].as_str().unwrap_or_default();
        let (path, sound_id) = self.save(&audio, prompt, extension).await.map_err(|err| {
            ToolError::ExecutionFailed(format!("Could not save the sound: {err}"))
        })?;
        let path = path.display().to_string();
        let mut result = json!({
            "success": true,
            "file_path": path,
            "media_tag": format!("MEDIA:{path}"),
            "sound_id": sound_id,
            "model": model,
            "output_format": output_format,
            "loop": body["loop"],
            "requested_duration_seconds": body.get("duration_seconds"),
            "bytes": audio.len(),
        });
        if let Some(cost) = headers
            .get("character-cost")
            .and_then(|value| value.to_str().ok())
        {
            result["billed_characters"] = json!(cost);
        }
        Ok(result.to_string())
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "prompt".into(),
            json!({"type": "string", "maxLength": MAX_PROMPT_CHARS, "description": "What the sound is."}),
        );
        props.insert(
            "duration_seconds".into(),
            json!({
                "type": "number", "minimum": MIN_SECONDS, "maximum": MAX_SECONDS,
                "description": "Length in seconds; omitted, ElevenLabs picks one at a higher flat price."
            }),
        );
        props.insert(
            "loop".into(),
            json!({"type": "boolean", "description": "Seamless loop (ambience, music beds)."}),
        );
        props.insert(
            "prompt_influence".into(),
            json!({
                "type": "number", "minimum": 0, "maximum": 1,
                "description": "Higher follows the prompt more literally. Default 0.3."
            }),
        );
        props.insert(
            "model".into(),
            json!({"type": "string", "enum": MODELS, "description": "Omit for the user's setting."}),
        );
        tool_schema(
            "elevenlabs_sound_effect",
            "Generate a sound effect with ElevenLabs (up to 30 s): foley, impacts, ambience, UI \
             sounds, creature noises, stingers, drum loops. Describe it concretely (source, \
             material, space, intensity), e.g. 'heavy wooden door creaking open in a stone hall'; \
             a length the user names goes in duration_seconds, never in the prompt. Put the \
             result's media_tag line on its own line in your reply to deliver the audio. Billed \
             to the user's ElevenLabs account.",
            JsonSchema::object(props, vec!["prompt".into()]),
        )
    }
}

#[cfg(test)]
#[path = "elevenlabs_sound_effects_tests.rs"]
mod tests;
