//! A stand-in for whisper.cpp's `whisper-cli`, and for FFmpeg when its file is named
//! `ffmpeg`, for the local speech-to-text tests. It runs with an empty environment, so
//! it takes its instructions from `fake-mode.txt` beside its own file and writes what it
//! was given there too.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn beside_me(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("own path");
    exe.parent().expect("own folder").join(name)
}

fn value_after(args: &[String], flag: &str) -> Option<String> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).cloned()
}

/// Appends a line to `path` every 50 ms for a minute, so a test can tell whether this
/// process is still running.
fn heartbeat(path: &Path) {
    for _ in 0..1200 {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("heartbeat file");
        let _ = writeln!(file, "beat");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(path) = value_after(&args, "--heartbeat") {
        heartbeat(Path::new(&path));
        return;
    }
    let exe = std::env::current_exe().expect("own path");
    let stem = exe
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();
    record(&stem, &args);
    if stem == "ffmpeg" {
        fake_ffmpeg(&args);
    } else {
        fake_whisper_cli(&exe, &args);
    }
}

/// Writes the arguments and the names of the environment variables beside this file.
fn record(stem: &str, args: &[String]) {
    std::fs::write(beside_me(&format!("{stem}-args.txt")), args.join("\n")).expect("args");
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    std::fs::write(beside_me(&format!("{stem}-env.txt")), names.join("\n")).expect("env");
}

fn fake_ffmpeg(args: &[String]) {
    if std::fs::read_to_string(beside_me("ffmpeg-mode.txt")).is_ok_and(|m| m.trim() == "fail") {
        eprintln!("fake ffmpeg failure");
        std::process::exit(1);
    }
    let output = args.last().expect("output path");
    std::fs::write(output, b"RIFF fake wav").expect("converted audio");
}

/// Does what `fake-mode.txt` says: fail, crash, hang (alone or with a child), write no
/// transcript, an oversized one or a normal one.
fn fake_whisper_cli(exe: &Path, args: &[String]) {
    let mode = std::fs::read_to_string(beside_me("fake-mode.txt")).unwrap_or_default();
    let output = value_after(args, "-of").map(|base| format!("{base}.txt"));
    match mode.trim() {
        "fail" => {
            eprintln!("fake engine failure");
            std::process::exit(3);
        }
        "crash" => std::process::abort(),
        "sleep" => std::thread::sleep(Duration::from_secs(60)),
        "sleep-with-child" => {
            let beat = beside_me("heartbeat.txt");
            let mut child = std::process::Command::new(exe)
                .arg("--heartbeat")
                .arg(&beat)
                .spawn()
                .expect("child");
            std::thread::sleep(Duration::from_secs(60));
            let _ = child.kill();
            let _ = child.wait();
        }
        "no-output" => {}
        "big-output" => {
            let text = "a".repeat((1 << 20) + 1);
            std::fs::write(output.expect("-of"), text).expect("transcript");
        }
        _ => {
            std::fs::write(
                output.expect("-of"),
                " Hello from the fake engine. \n\n second line \n",
            )
            .expect("transcript");
        }
    }
}
