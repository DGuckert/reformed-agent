//! Running FFmpeg and `whisper-cli` as process trees with an empty environment and a
//! time limit, and reading back what they wrote.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use hermes_environments::local::process_tree::{self, ProcessTree};

/// The most of a helper's standard error quoted in an error.
const MAX_LOG_TAIL_BYTES: u64 = 2048;

/// The only variables a helper is given: `PATH` and, on Windows, what the C runtime needs.
pub(super) fn helper_env() -> Vec<(OsString, OsString)> {
    let names: &[&str] = if cfg!(windows) {
        &["PATH", "SYSTEMROOT", "TEMP", "TMP"]
    } else {
        &["PATH"]
    };
    names
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (OsString::from(*name), value)))
        .collect()
}

/// Ends the process tree when dropped, unless its root already exited.
struct TreeGuard(Option<ProcessTree>);

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if let Some(tree) = self.0.take() {
            let _ = tree.kill();
        }
    }
}

/// The last bytes a helper wrote to its log, for an error message.
pub(super) fn log_tail(path: &Path) -> String {
    let mut tail = Vec::new();
    if let Ok(mut file) = File::open(path) {
        let start = file
            .metadata()
            .map_or(0, |meta| meta.len().saturating_sub(MAX_LOG_TAIL_BYTES));
        let _ = file.seek(SeekFrom::Start(start));
        let _ = file.take(MAX_LOG_TAIL_BYTES).read_to_end(&mut tail);
    }
    String::from_utf8_lossy(&tail).trim().to_string()
}

/// Runs `program` in `cwd` with only `env`, no input, standard output discarded and
/// standard error written to `log`. The program and everything it starts run as one
/// process tree (a process group on Unix, a job object on Windows), which is ended when
/// `limit` passes or this future is dropped.
pub(super) async fn run_tree(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
    env: Vec<(OsString, OsString)>,
    limit: Duration,
    log: &Path,
) -> Result<ExitStatus, String> {
    let name = program.display();
    let log_file = tokio::fs::File::create(log)
        .await
        .map_err(|e| format!("cannot write {} ({e})", log.display()))?
        .into_std()
        .await;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .kill_on_drop(true);
    let (mut child, tree) = process_tree::spawn(&mut command).map_err(|e| {
        format!(
            "could not start {name} ({e}). If it cannot run on this host, set \
             stt.local.binary and stt.local.binary_sha256 to a whisper-cli built for it."
        )
    })?;
    let mut guard = TreeGuard(Some(tree));
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => {
            guard.0 = None;
            status.map_err(|e| format!("could not wait for {name} ({e})"))
        }
        Err(_) => {
            drop(guard);
            let _ = child.wait().await;
            Err(format!(
                "{name} did not finish within {} s and was stopped with everything it started",
                limit.as_secs_f64()
            ))
        }
    }
}

/// `audio` as a file `whisper-cli` reads: WAV as it is, anything else converted to 16 kHz
/// mono WAV by FFmpeg in `work`, as upstream does (`audio.py:143-155`).
pub(super) async fn prepare_audio(
    audio: &Path,
    work: &Path,
    limit: Duration,
    env: Vec<(OsString, OsString)>,
) -> Result<PathBuf, String> {
    let is_wav = audio
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"));
    if is_wav {
        return Ok(audio.to_path_buf());
    }
    let wav = work.join("input.wav");
    let log = work.join("ffmpeg.log");
    let args: Vec<OsString> = vec![
        "-nostdin".into(),
        "-y".into(),
        "-i".into(),
        audio.into(),
        "-ar".into(),
        "16000".into(),
        "-ac".into(),
        "1".into(),
        "-c:a".into(),
        "pcm_s16le".into(),
        wav.clone().into(),
    ];
    let status = run_tree(Path::new("ffmpeg"), &args, work, env, limit, &log)
        .await
        .map_err(|e| {
            format!(
                "FFmpeg is needed to convert {} to WAV: {e}",
                audio.display()
            )
        })?;
    if status.success() {
        Ok(wav)
    } else {
        Err(format!(
            "FFmpeg could not convert {} to WAV ({status}): {}",
            audio.display(),
            log_tail(&log)
        ))
    }
}

/// The transcript `whisper-cli` wrote, as one line; more than `limit` bytes refuses.
pub(super) fn read_transcript(path: &Path, limit: u64) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("whisper-cli wrote no transcript ({e})"))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read the transcript ({e})"))?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "whisper-cli wrote more than {limit} bytes of transcript; refusing it"
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    Ok(lines.join(" "))
}

#[cfg(test)]
mod tests;
