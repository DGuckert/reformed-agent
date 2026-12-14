//! Opt-in local speech-to-text (`stt.provider: local`): whisper.cpp's `whisper-cli`, run
//! as a separate process with an empty environment, a time limit and its whole process
//! tree ended when that passes. Nothing is downloaded here; `reformed stt install` puts
//! the pinned files under `<home>/cache/stt`, and every run first checks them:
//!
//! - `whisper-cli` and every library it loads are hashed against their pins before each
//!   start, and a link or reparse point at any of them is refused;
//! - a model is hashed in full at install and by `stt status --verify`, and again
//!   whenever its size, modification time or file identity differs from when it was last
//!   hashed. Hashing a 3 GB model before every transcription would add seconds to each,
//!   and a change by the same user is outside the threat model (that user could replace
//!   `reformed` itself);
//! - install and removal take the install lock exclusively and a transcription takes it
//!   shared, so files are never changed under a running transcription.

mod config;
pub mod pins;
mod run;

use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;
use sha2::{Digest, Sha256};

use config::language_code;
pub use config::{arguments, load_stt_config, LocalConfig};
use hermes_core::ToolError;
use pins::{Download, Pins, Runtime};
use run::{helper_env, log_tail, prepare_audio, read_transcript, run_tree};

/// The most transcript text read back from `whisper-cli`.
pub const MAX_TRANSCRIPT_BYTES: u64 = 1 << 20;

/// Where `reformed stt install` keeps its files: `<home>/cache/stt`, owner-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("cache").join("stt"),
        }
    }

    pub fn lock_path(&self) -> PathBuf {
        self.root.join(".lock")
    }

    /// A private folder per release and host, so a newer pin never mixes files with an
    /// older install.
    pub fn runtime_dir(&self, runtime: &Runtime) -> PathBuf {
        self.root.join(format!(
            "whisper.cpp-{}-{}-{}",
            pins::RELEASE_TAG,
            runtime.os,
            runtime.arch
        ))
    }

    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn file(&self, download: &Download) -> PathBuf {
        self.models_dir().join(download.file)
    }

    /// Records the size, modification time and identity a model had when it last hashed
    /// correctly.
    pub fn stamp_path(&self, download: &Download) -> PathBuf {
        self.models_dir()
            .join(format!(".{}.verified", download.file))
    }
}

/// The host a transcription runs for: its `std::env::consts` OS and architecture, the
/// only variables helpers get, and the pins files are checked against. Tests substitute
/// each.
#[derive(Debug, Clone)]
pub struct Host {
    pub os: &'static str,
    pub arch: &'static str,
    pub env: Vec<(OsString, OsString)>,
    pub pins: Pins,
}

impl Host {
    pub fn this() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            env: helper_env(),
            pins: Pins::OFFICIAL,
        }
    }
}

/// Holds the install lock until dropped: shared for a transcription, exclusive for an
/// install or removal. A lock another process holds refuses at once rather than waits.
pub fn lock(layout: &Layout, exclusive: bool) -> Result<File, String> {
    let path = layout.lock_path();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {} ({e})", path.display()))?;
    let held = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match held {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) if exclusive => Err(
            "a transcription or another `reformed stt` command is using the local \
             speech-to-text files; try again when it has finished"
                .to_string(),
        ),
        Err(std::fs::TryLockError::WouldBlock) => Err(
            "`reformed stt install` or `reformed stt remove` is changing the local \
             speech-to-text files; try again when it has finished"
                .to_string(),
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(format!("cannot lock {} ({e})", path.display()))
        }
    }
}

/// The `whisper-cli` a transcription runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Engine {
    /// An official build `reformed stt install` put in `dir`.
    Pinned {
        dir: PathBuf,
        runtime: &'static Runtime,
    },
    /// `stt.local.binary`, accepted only with the SHA-256 in `stt.local.binary_sha256`.
    User { binary: PathBuf, sha256: String },
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The engine for `host`: `stt.local.binary` when set, else the official build.
pub fn engine(layout: &Layout, config: &LocalConfig, host: &Host) -> Result<Engine, String> {
    if !config.binary.is_empty() {
        if !Path::new(&config.binary).is_absolute() {
            return Err(format!(
                "stt.local.binary {:?} must be an absolute path; nothing was run",
                config.binary
            ));
        }
        if !is_sha256(&config.binary_sha256) {
            return Err(
                "stt.local.binary is set, so stt.local.binary_sha256 must be its SHA-256 \
                 (64 hexadecimal characters); nothing was run"
                    .to_string(),
            );
        }
        return Ok(Engine::User {
            binary: PathBuf::from(&config.binary),
            sha256: config.binary_sha256.clone(),
        });
    }
    match host.pins.runtime(host.os, host.arch) {
        Some(runtime) => Ok(Engine::Pinned {
            dir: layout.runtime_dir(runtime),
            runtime,
        }),
        None => Err(no_official_build(host.os, host.arch)),
    }
}

/// The error for a host with no official `whisper-cli`.
pub fn no_official_build(os: &str, arch: &str) -> String {
    let why = pins::user_pinned_reason(os, arch)
        .unwrap_or("whisper.cpp publishes no build for this host");
    format!(
        "there is no official whisper-cli for {os}-{arch} ({why}). Build whisper.cpp's \
         whisper-cli yourself or install a packaged one, then set stt.local.binary to its \
         path and stt.local.binary_sha256 to its SHA-256."
    )
}

fn install_hint(model: &str) -> String {
    format!(
        "local speech-to-text is not installed; run `reformed stt install --model {model}` \
         (it lists every download and asks first)"
    )
}

/// What a transcription needs, once each file is present; nothing is hashed here.
fn present(
    layout: &Layout,
    config: &LocalConfig,
    host: &Host,
) -> Result<(Engine, &'static pins::Model), String> {
    let model = host.pins.model(&config.model).ok_or_else(|| {
        format!(
            "stt.local.model {:?} is not one of {}",
            config.model,
            host.pins.model_names()
        )
    })?;
    let engine = engine(layout, config, host)?;
    let engine_present = match &engine {
        Engine::Pinned { dir, .. } => dir.is_dir(),
        Engine::User { binary, .. } => binary.exists(),
    };
    let vad_present = !config.vad || layout.file(&host.pins.vad).is_file();
    if engine_present && vad_present && layout.file(&model.download).is_file() {
        Ok((engine, model))
    } else {
        Err(install_hint(model.name))
    }
}

/// Whether autodetection may pick `local`: everything a transcription needs is on disk.
pub fn installed(home: &Path, stt: &Value) -> bool {
    let config = LocalConfig::from_stt(stt);
    present(&Layout::new(home), &config, &Host::this()).is_ok()
}

/// Whether `meta` is a symbolic link or, on Windows, any reparse point (a junction or a
/// mount point too).
fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Refuses unless `path` is a folder that is not a link.
pub fn check_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => Ok(()),
        Ok(_) => Err(format!(
            "{} is a link or not a folder; refusing to use it",
            path.display()
        )),
        Err(e) => Err(format!("cannot read {} ({e})", path.display())),
    }
}

/// The metadata of `path`, refusing anything but a regular file that is not a link.
fn regular_file(path: &Path) -> Result<Metadata, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(meta),
        Ok(_) => Err(format!(
            "{} is a link or not a regular file; point to the file itself",
            path.display()
        )),
        Err(e) => Err(format!("cannot read {} ({e})", path.display())),
    }
}

/// The lowercase hexadecimal SHA-256 of what `reader` yields.
pub fn sha256_of(reader: &mut impl Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(reader, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

/// Refuses unless `path` is a regular file, not a link, of `size` bytes when that is
/// given, whose SHA-256 is `sha256`.
pub fn check_file(path: &Path, size: Option<u64>, sha256: &str) -> Result<(), String> {
    let meta = regular_file(path)?;
    if let Some(size) = size.filter(|size| *size != meta.len()) {
        return Err(format!(
            "{} is {} bytes, not the pinned {size}; run `reformed stt install` to replace it",
            path.display(),
            meta.len()
        ));
    }
    let actual = File::open(path)
        .and_then(|mut file| sha256_of(&mut file))
        .map_err(|e| format!("cannot read {} ({e})", path.display()))?;
    if actual == sha256 {
        Ok(())
    } else {
        Err(format!(
            "{} does not match its pinned SHA-256 (expected {sha256}, found {actual}); \
             refusing to use it",
            path.display()
        ))
    }
}

/// Hashes every file of `runtime` in `dir` against its pin.
pub fn verify_runtime(dir: &Path, runtime: &Runtime) -> Result<(), String> {
    check_dir(dir)?;
    for member in runtime.members {
        check_file(&dir.join(member.name), Some(member.size), member.sha256)?;
    }
    Ok(())
}

/// The size, modification time and identity of the file at `path`.
fn stamp(path: &Path) -> Result<String, String> {
    let meta = regular_file(path)?;
    let file = File::open(path).map_err(|e| format!("cannot read {} ({e})", path.display()))?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let id = hermes_config::file_identity_from_file(&file);
    let (volume, number) = id.map_or((0, 0), |id| (id.volume, id.file));
    Ok(format!("{} {modified} {volume} {number}", meta.len()))
}

/// Notes that the model file was just hashed correctly, as it now stands.
pub fn record_verified(layout: &Layout, download: &Download) -> Result<(), String> {
    let path = layout.stamp_path(download);
    std::fs::write(&path, stamp(&layout.file(download))?)
        .map_err(|e| format!("cannot write {} ({e})", path.display()))
}

/// Checks a model or VAD file: hashed in full when `force` is set or when its size,
/// modification time or identity changed since it last hashed correctly, and otherwise
/// accepted on that record.
pub fn verify_model(layout: &Layout, download: &Download, force: bool) -> Result<(), String> {
    let path = layout.file(download);
    let current = stamp(&path)?;
    let recorded = std::fs::read_to_string(layout.stamp_path(download)).ok();
    if !force && recorded.as_deref() == Some(current.as_str()) {
        return Ok(());
    }
    check_file(&path, Some(download.size), download.sha256)?;
    record_verified(layout, download)
}

/// Checks every file a run needs against its pin: the engine and the libraries it loads,
/// the model and, with VAD on, the VAD model. Returns the executable and the VAD model.
fn checked_files(
    layout: &Layout,
    config: &LocalConfig,
    host: &Host,
    engine: &Engine,
    model: &Download,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    check_dir(&layout.root)?;
    check_dir(&layout.models_dir())?;
    let executable = match engine {
        Engine::Pinned { dir, runtime } => {
            verify_runtime(dir, runtime)?;
            dir.join(runtime.executable)
        }
        Engine::User { binary, sha256 } => {
            check_file(binary, None, sha256)?;
            binary.clone()
        }
    };
    verify_model(layout, model, false)?;
    let vad_model = if config.vad {
        verify_model(layout, &host.pins.vad, false)?;
        Some(layout.file(&host.pins.vad))
    } else {
        None
    };
    Ok((executable, vad_model))
}

/// Transcribes `audio` with the installed local engine. `language` (the tool's or the
/// gateway's) overrides `stt.local.language` and `stt.language`.
pub async fn transcribe(
    home: &Path,
    stt: &Value,
    audio: &Path,
    language: Option<&str>,
) -> Result<String, String> {
    transcribe_on(home, stt, audio, language, Host::this()).await
}

/// [`transcribe`] for `host`.
pub async fn transcribe_on(
    home: &Path,
    stt: &Value,
    audio: &Path,
    language: Option<&str>,
    host: Host,
) -> Result<String, String> {
    let mut config = LocalConfig::from_stt(stt);
    if let Some(language) = language.map(str::trim).filter(|l| !l.is_empty()) {
        config.language = language_code(language, &mut config.warnings);
    }
    for warning in &config.warnings {
        tracing::warn!("{warning}");
    }
    let layout = Layout::new(home);
    let (engine, model) = present(&layout, &config, &host)?;

    let _lock = lock(&layout, false)?;
    let (executable, vad_model) = checked_files(&layout, &config, &host, &engine, &model.download)?;
    let work = tempfile::Builder::new()
        .prefix("reformed-stt-")
        .tempdir()
        .map_err(|e| format!("cannot make a working folder ({e})"))?;
    let input = prepare_audio(audio, work.path(), config.timeout, host.env.clone()).await?;
    let args = arguments(
        &config,
        &layout.file(&model.download),
        vad_model.as_deref(),
        &input,
        &work.path().join("transcript"),
        &config.language,
    );
    let log = work.path().join("whisper-cli.log");
    let cwd = executable.parent().unwrap_or(work.path()).to_path_buf();
    let status = run_tree(&executable, &args, &cwd, host.env, config.timeout, &log).await?;
    if !status.success() {
        return Err(format!("whisper-cli failed ({status}): {}", log_tail(&log)));
    }
    read_transcript(&work.path().join("transcript.txt"), MAX_TRANSCRIPT_BYTES)
}

/// The `transcription` tool's result for the local engine.
pub async fn run_tool(
    home: &Path,
    stt: &Value,
    audio_path: &str,
    language: Option<&str>,
) -> Result<String, ToolError> {
    run_tool_on(home, stt, audio_path, language, Host::this()).await
}

/// [`run_tool`] for `host`.
pub async fn run_tool_on(
    home: &Path,
    stt: &Value,
    audio_path: &str,
    language: Option<&str>,
    host: Host,
) -> Result<String, ToolError> {
    let text = transcribe_on(home, stt, Path::new(audio_path), language, host)
        .await
        .map_err(ToolError::ExecutionFailed)?;
    Ok(serde_json::json!({
        "audio_path": audio_path,
        "model": LocalConfig::from_stt(stt).model,
        "provider": "local",
        "text": text,
        "transport": "local",
        "status": "transcribed",
    })
    .to_string())
}

#[cfg(test)]
mod tests;
