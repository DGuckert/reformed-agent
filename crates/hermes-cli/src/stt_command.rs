//! `reformed stt install | status | remove`: the opt-in local speech-to-text engine.
//! Only `install` downloads anything, and only after listing every file, host and size
//! and asking. Downloads are pinned by size and SHA-256 (see
//! `hermes_tools::tools::transcription_local::pins`).

use std::io::{BufRead, Write};
use std::path::Path;

use hermes_core::AgentError;
use hermes_tools::tools::transcription_local::pins::{Download, Pins, Runtime};
use hermes_tools::tools::transcription_local::{self as local, Layout, LocalConfig};
use serde_json::Value;

use crate::cli::SttAction;
use crate::update::download;
use archive::extract;

mod archive;

/// Where `install` fetches from and how it checks space: the compiled-in pins, or test
/// fixtures served over plain HTTP.
pub(crate) struct Sources {
    pub pins: Pins,
    pub os: &'static str,
    pub arch: &'static str,
    pub hosts: Vec<String>,
    pub https_only: bool,
    pub free_space: fn(&Path) -> Option<u64>,
}

impl Sources {
    fn official() -> Self {
        Self {
            pins: Pins::OFFICIAL,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            hosts: local::pins::HOSTS.iter().map(|h| h.to_string()).collect(),
            https_only: true,
            free_space: crate::app::available_disk_space_bytes,
        }
    }

    fn runtime(&self) -> Option<&'static Runtime> {
        self.pins.runtime(self.os, self.arch)
    }
}

fn failed(why: impl std::fmt::Display) -> AgentError {
    AgentError::Io(why.to_string())
}

/// Runs `reformed stt <action>` against the current home.
pub async fn run(action: SttAction) -> Result<(), AgentError> {
    let layout = Layout::new(&hermes_config::hermes_home());
    let sources = Sources::official();
    let report = match action {
        SttAction::Install { model, no_vad, yes } => {
            let mut input = std::io::stdin().lock();
            let request = Request {
                model: &model,
                vad: !no_vad,
                yes,
            };
            install(
                &layout,
                &sources,
                request,
                &mut input,
                &mut std::io::stdout(),
            )
            .await?
        }
        SttAction::Status { verify } => {
            status(&layout, &sources, &local::load_stt_config(), verify)?
        }
        SttAction::Remove { model, all } => remove(&layout, &sources, model.as_deref(), all)?,
    };
    println!("{report}");
    Ok(())
}

/// What `install` was asked for.
pub(crate) struct Request<'a> {
    pub model: &'a str,
    pub vad: bool,
    pub yes: bool,
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

/// The percentage of `size` that `received` is, once it is at least 10 points past `shown`.
fn progress_step(shown: u64, received: u64, size: u64) -> Option<u64> {
    let percent = received * 100 / size;
    (percent >= shown + 10).then_some(percent)
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

fn terminal(e: std::io::Error) -> AgentError {
    failed(format!("cannot write to the terminal ({e})"))
}

/// Lists what is missing or fails its pin, asks (unless `yes`), then downloads, verifies
/// and installs it under the exclusive install lock.
pub(crate) async fn install(
    layout: &Layout,
    sources: &Sources,
    request: Request<'_>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<String, AgentError> {
    let (runtime, plan) = plan_install(layout, sources, &request, out)?;
    if plan.is_empty() {
        return Ok("Local speech-to-text is already installed and matches its pins.".into());
    }
    let total = describe_plan(layout, &plan, out).map_err(terminal)?;
    check_space(layout, sources, total)?;
    if !request.yes && !confirm(input, out)? {
        return Ok("Nothing was downloaded.".into());
    }
    for dir in [&layout.root, &layout.models_dir()] {
        hermes_config::create_dir_owner_only(dir)
            .map_err(|e| failed(format!("cannot create {} ({e})", dir.display())))?;
        local::check_dir(dir).map_err(failed)?;
    }
    let _lock = local::lock(layout, true).map_err(failed)?;
    let client = download::streaming_client(&sources.hosts, sources.https_only)?;
    for d in &plan {
        fetch_one(layout, &client, runtime, d, out).await?;
        writeln!(out, "  {} verified", d.file).map_err(terminal)?;
    }
    Ok(format!(
        "Installed into {}. Set stt.provider: local in config.yaml (or \
         HERMES_STT_PROVIDER=local) to use it; nothing in config.yaml was changed.",
        layout.root.display()
    ))
}

/// The engine archive when the engine is missing or fails its pin, then each requested
/// model file that is missing or fails its pin. Notes when this host has no official build.
fn plan_install(
    layout: &Layout,
    sources: &Sources,
    request: &Request<'_>,
    out: &mut dyn Write,
) -> Result<(Option<&'static Runtime>, Vec<Download>), AgentError> {
    let pins = sources.pins;
    let model = pins.model(request.model).ok_or_else(|| {
        failed(format!(
            "there is no model {:?}; choose one of {}",
            request.model,
            pins.model_names()
        ))
    })?;
    let mut runtime = None;
    match sources.runtime() {
        Some(rt) if local::verify_runtime(&layout.runtime_dir(rt), rt).is_err() => {
            runtime = Some(rt)
        }
        Some(_) => {}
        None => writeln!(
            out,
            "Note: {}",
            local::no_official_build(sources.os, sources.arch)
        )
        .map_err(terminal)?,
    }
    let mut files = vec![model.download];
    if request.vad {
        files.push(pins.vad);
    }
    files.retain(|file| local::verify_model(layout, file, false).is_err());
    let mut plan: Vec<Download> = runtime.iter().map(|rt| rt.archive).collect();
    plan.extend(files);
    Ok((runtime, plan))
}

/// Prints each file with its size and host, and returns the total size.
fn describe_plan(layout: &Layout, plan: &[Download], out: &mut dyn Write) -> std::io::Result<u64> {
    let total: u64 = plan.iter().map(|d| d.size).sum();
    writeln!(out, "reformed stt install will download:")?;
    for d in plan {
        writeln!(
            out,
            "  {}  {}  from {}",
            d.file,
            megabytes(d.size),
            host_of(d.url)
        )?;
    }
    writeln!(
        out,
        "  total {} into {}",
        megabytes(total),
        layout.root.display()
    )?;
    Ok(total)
}

/// Refuses when the nearest existing folder above the install has less than `total` free.
fn check_space(layout: &Layout, sources: &Sources, total: u64) -> Result<(), AgentError> {
    let probe = layout
        .root
        .ancestors()
        .find(|dir| dir.exists())
        .unwrap_or(Path::new("."));
    match (sources.free_space)(probe).filter(|free| *free < total) {
        Some(free) => Err(failed(format!(
            "only {} is free at {}; {} is needed. Nothing was downloaded.",
            megabytes(free),
            probe.display(),
            megabytes(total)
        ))),
        None => Ok(()),
    }
}

/// Asks before downloading; only `y` or `yes` agrees.
fn confirm(input: &mut dyn BufRead, out: &mut dyn Write) -> Result<bool, AgentError> {
    write!(out, "Download and install these? [y/N] ").map_err(terminal)?;
    out.flush().map_err(terminal)?;
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| failed(format!("cannot read the answer ({e})")))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Downloads and verifies `d`, printing progress every 10%: the engine archive is
/// extracted into place and deleted, and a model is recorded as verified.
async fn fetch_one(
    layout: &Layout,
    client: &reqwest::Client,
    runtime: Option<&Runtime>,
    d: &Download,
    out: &mut dyn Write,
) -> Result<(), AgentError> {
    let mut shown = 0;
    let mut progress = |received: u64| {
        if let Some(percent) = progress_step(shown, received, d.size) {
            shown = percent;
            let _ = writeln!(out, "  {} {percent}%", d.file);
        }
    };
    let pin = (d.size, d.sha256);
    match runtime.filter(|rt| rt.archive == *d) {
        Some(rt) => {
            let archive = layout.root.join(d.file);
            download::fetch_to_file(client, d.url, &archive, pin, &mut progress).await?;
            let placed = place_runtime(layout, rt, &archive);
            let _ = tokio::fs::remove_file(&archive).await;
            placed
        }
        None => {
            download::fetch_to_file(client, d.url, &layout.file(d), pin, &mut progress).await?;
            local::record_verified(layout, d).map_err(failed)
        }
    }
}

/// Extracts `rt`'s pinned files from the verified `archive` into a fresh folder, then
/// puts that folder in place of any earlier install.
fn place_runtime(layout: &Layout, rt: &Runtime, archive: &Path) -> Result<(), AgentError> {
    let dir = layout.runtime_dir(rt);
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let staging = layout.root.join(format!(".{name}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    hermes_config::create_dir_owner_only(&staging)
        .map_err(|e| failed(format!("cannot create {} ({e})", staging.display())))?;
    if let Err(e) = extract(rt, archive, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&staging, &dir).map_err(|e| {
        failed(format!(
            "cannot move the engine into {} ({e})",
            dir.display()
        ))
    })
}

/// One line per installed file; with `verify`, each is hashed again.
pub(crate) fn status(
    layout: &Layout,
    sources: &Sources,
    stt: &Value,
    verify: bool,
) -> Result<String, AgentError> {
    let config = LocalConfig::from_stt(stt);
    let pins = sources.pins;
    let provider = stt
        .get("provider")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .unwrap_or("not set (local is picked once it is installed)");
    let mut lines = vec![
        format!(
            "Local speech-to-text: whisper.cpp {} in {}",
            local::pins::RELEASE_TAG,
            layout.root.display()
        ),
        format!(
            "stt.provider: {provider}; stt.local.model: {}",
            config.model
        ),
    ];
    let _lock = if verify && layout.root.is_dir() {
        Some(local::lock(layout, false).map_err(failed)?)
    } else {
        None
    };
    let mut checks: Vec<Check> = engine_check(layout, sources, &config, verify, &mut lines)
        .into_iter()
        .collect();
    let mut files: Vec<Download> = pins.models.iter().map(|m| m.download).collect();
    files.push(pins.vad);
    for d in files.iter().filter(|d| layout.file(d).exists()) {
        checks.push((
            format!("Model: {} ({})", d.file, megabytes(d.size)),
            verify.then(|| local::verify_model(layout, d, true)),
        ));
    }
    report(lines, checks)
}

/// What was checked, and with `verify` the result.
type Check = (String, Option<Result<(), String>>);

/// The engine to check: a user-pinned binary or an installed official build. Otherwise
/// adds a line saying why there is none.
fn engine_check(
    layout: &Layout,
    sources: &Sources,
    config: &LocalConfig,
    verify: bool,
    lines: &mut Vec<String>,
) -> Option<Check> {
    if !config.binary.is_empty() {
        let binary = Path::new(&config.binary);
        return Some((
            format!("Engine: stt.local.binary {}", config.binary),
            verify.then(|| local::check_file(binary, None, &config.binary_sha256)),
        ));
    }
    let Some(rt) = sources.runtime() else {
        lines.push(format!(
            "Engine: {}",
            local::no_official_build(sources.os, sources.arch)
        ));
        return None;
    };
    let dir = layout.runtime_dir(rt);
    if !dir.exists() {
        lines.push(format!("Engine: {} is not installed", rt.archive.file));
        return None;
    }
    Some((
        format!("Engine: {} ({})", rt.archive.file, dir.display()),
        verify.then(|| local::verify_runtime(&dir, rt)),
    ))
}

/// Appends a line per check; an error when any failed.
fn report(mut lines: Vec<String>, checks: Vec<Check>) -> Result<String, AgentError> {
    let mut bad = false;
    for (what, result) in checks {
        lines.push(match result {
            None => format!("{what}: installed"),
            Some(Ok(())) => format!("{what}: verified"),
            Some(Err(e)) => {
                bad = true;
                format!("{what}: FAILED ({e})")
            }
        });
    }
    if bad {
        Err(failed(lines.join("\n")))
    } else {
        Ok(lines.join("\n"))
    }
}

/// Deletes one model and its record, or with `all` everything but the lock file.
pub(crate) fn remove(
    layout: &Layout,
    sources: &Sources,
    model: Option<&str>,
    all: bool,
) -> Result<String, AgentError> {
    if !layout.root.exists() {
        return Ok("Nothing to remove: local speech-to-text is not installed.".into());
    }
    local::check_dir(&layout.root).map_err(failed)?;
    let _lock = local::lock(layout, true).map_err(failed)?;
    if all {
        return remove_all(layout);
    }
    let name = model.ok_or_else(|| failed("give --model <name> or --all"))?;
    let model = sources.pins.model(name).ok_or_else(|| {
        failed(format!(
            "there is no model {name:?}; choose one of {}",
            sources.pins.model_names()
        ))
    })?;
    let path = layout.file(&model.download);
    if !path.exists() {
        return Ok(format!("Model {} is not installed.", model.name));
    }
    gone(&path, std::fs::remove_file(&path))?;
    let _ = std::fs::remove_file(layout.stamp_path(&model.download));
    Ok(format!(
        "Removed model {} ({}).",
        model.name,
        path.display()
    ))
}

fn gone(path: &Path, result: std::io::Result<()>) -> Result<(), AgentError> {
    result.map_err(|e| failed(format!("cannot remove {} ({e})", path.display())))
}

/// Deletes everything under the install folder but the lock file.
fn remove_all(layout: &Layout) -> Result<String, AgentError> {
    let entries = std::fs::read_dir(&layout.root)
        .map_err(|e| failed(format!("cannot read {} ({e})", layout.root.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path == layout.lock_path() {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        gone(
            &path,
            if is_dir {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            },
        )?;
    }
    Ok(format!(
        "Removed the local speech-to-text engine and models from {}.",
        layout.root.display()
    ))
}

#[cfg(test)]
mod tests;
