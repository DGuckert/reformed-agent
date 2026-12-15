//! The local speech-to-text engine against a fake `whisper-cli` (`fake-whisper-cli`, a
//! Rust test binary): argument mapping, the empty environment, time limits that end the
//! whole process tree, bounded output, failures, and the checks made before every start.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hermes_tools::tools::transcription_local::pins::{
    Archive, Download, Member, Model, Pins, Runtime,
};
use hermes_tools::tools::transcription_local::{self as local, Host, Layout};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const FAKE: &str = env!("CARGO_BIN_EXE_fake-whisper-cli");
const EXE: &str = if cfg!(windows) {
    "whisper-cli.exe"
} else {
    "whisper-cli"
};
const FFMPEG: &str = if cfg!(windows) {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};

fn sha(bytes: &[u8]) -> &'static str {
    hex::encode(Sha256::digest(bytes)).leak()
}

fn pin(file: &str, bytes: &[u8]) -> Download {
    Download {
        file: file.to_string().leak(),
        url: "https://huggingface.co/fixture",
        size: bytes.len() as u64,
        sha256: sha(bytes),
    }
}

fn leak<T>(items: Vec<T>) -> &'static [T] {
    Box::leak(items.into_boxed_slice())
}

/// The fake engine pinned as the official build of a made-up host.
fn fake_runtime() -> Runtime {
    let engine = std::fs::read(FAKE).unwrap();
    Runtime {
        os: "testos",
        arch: "testarch",
        archive: pin("fake.zip", b"archive"),
        kind: Archive::Zip,
        executable: EXE,
        members: leak(vec![Member {
            path: "Release/whisper-cli",
            name: EXE,
            size: engine.len() as u64,
            sha256: sha(&engine),
        }]),
    }
}

/// A home with the fake engine installed as the official build of a made-up host, a
/// pinned model and VAD file, a WAV clip, and an empty folder for `PATH`.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    layout: Layout,
    runtime_dir: PathBuf,
    bin_dir: PathBuf,
    audio: PathBuf,
    pins: Pins,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let home = root.join("home");
        let layout = Layout::new(&home);
        std::fs::create_dir_all(layout.models_dir()).unwrap();
        let model = pin("ggml-base.bin", b"fake model");
        let vad = pin("ggml-silero-v6.2.0.bin", b"fake vad");
        std::fs::write(layout.file(&model), b"fake model").unwrap();
        std::fs::write(layout.file(&vad), b"fake vad").unwrap();

        let runtime = fake_runtime();
        let runtime_dir = layout.runtime_dir(&runtime);
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::copy(FAKE, runtime_dir.join(EXE)).unwrap();
        std::fs::write(runtime_dir.join("fake-mode.txt"), mode).unwrap();

        let bin_dir = root.join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let audio = root.join("clip.wav");
        std::fs::write(&audio, b"RIFF").unwrap();
        let pins = Pins {
            runtimes: leak(vec![runtime]),
            models: leak(vec![Model {
                name: "base",
                download: model,
            }]),
            vad,
        };
        Self {
            _tmp: tmp,
            root,
            home,
            layout,
            runtime_dir,
            bin_dir,
            audio,
            pins,
        }
    }

    fn host(&self) -> Host {
        Host {
            os: "testos",
            arch: "testarch",
            env: vec![(
                OsString::from("PATH"),
                self.bin_dir.clone().into_os_string(),
            )],
            pins: self.pins,
        }
    }

    async fn run(
        &self,
        stt: Value,
        audio: &Path,
        language: Option<&str>,
    ) -> Result<String, String> {
        local::transcribe_on(&self.home, &stt, audio, language, self.host()).await
    }

    fn recorded(&self, dir: &Path, what: &str) -> Vec<String> {
        std::fs::read_to_string(dir.join(what))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Recorded environment variable names, ignoring instrumentation variables the
    /// LLVM coverage runtime injects inside the fake Rust test binary at startup.
    fn recorded_env(&self, dir: &Path, what: &str) -> Vec<String> {
        self.recorded(dir, what)
            .into_iter()
            .filter(|name| !name.starts_with("__LLVM_") && !name.starts_with("LLVM_PROFILE_"))
            .collect()
    }

    fn engine_ran(&self) -> bool {
        self.runtime_dir.join("whisper-cli-args.txt").exists()
    }
}

#[tokio::test]
async fn the_pinned_engine_gets_upstreams_arguments_and_no_environment() {
    let f = Fixture::new("ok");
    let stt =
        json!({"language": "en", "local": {"initial_prompt": "Aroha", "vad_min_silence_ms": 300}});
    let text = f.run(stt, &f.audio, Some("de")).await.unwrap();
    assert_eq!(text, "Hello from the fake engine. second line");

    let args = f.recorded(&f.runtime_dir, "whisper-cli-args.txt");
    let model = f.layout.models_dir().join("ggml-base.bin");
    let vad = f.layout.models_dir().join("ggml-silero-v6.2.0.bin");
    assert_eq!(
        args[..4],
        [
            "-m".to_string(),
            model.display().to_string(),
            "-f".into(),
            f.audio.display().to_string()
        ]
    );
    assert_eq!(
        args[4..16],
        ["-l", "de", "-t", "4", "-bs", "5", "-bo", "5", "-ng", "-nt", "-otxt", "-of"]
    );
    // The working folder is private to the run and gone once it ends.
    let output = PathBuf::from(&args[16]);
    assert!(output.ends_with("transcript"));
    assert!(!output.parent().unwrap().exists());
    assert_eq!(
        args[17..],
        [
            "-nth".to_string(),
            "0.6".into(),
            "-lpt".into(),
            "-1".into(),
            "--prompt".into(),
            "Aroha".into(),
            "--vad".into(),
            "-vm".into(),
            vad.display().to_string(),
            "-vsd".into(),
            "300".into()
        ]
    );
    // Only what the host passes reaches the engine: none of this process's variables.
    assert_eq!(
        f.recorded_env(&f.runtime_dir, "whisper-cli-env.txt"),
        ["PATH"]
    );
}

#[tokio::test]
async fn the_tool_result_names_the_local_provider() {
    let f = Fixture::new("ok");
    let out = local::run_tool_on(
        &f.home,
        &json!({"local": {"vad": false}}),
        &f.audio.to_string_lossy(),
        None,
        f.host(),
    )
    .await
    .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["provider"], "local");
    assert_eq!(out["transport"], "local");
    assert_eq!(out["model"], "base");
    assert_eq!(out["status"], "transcribed");
    assert_eq!(out["text"], "Hello from the fake engine. second line");
    let args = f.recorded(&f.runtime_dir, "whisper-cli-args.txt");
    assert!(!args.contains(&"--vad".to_string()));
    assert!(args.contains(&"en".to_string()));
}

#[tokio::test]
async fn a_user_pinned_binary_runs_when_its_hash_matches() {
    let f = Fixture::new("ok");
    let own = f.root.join("own");
    std::fs::create_dir(&own).unwrap();
    let binary = own.join(EXE);
    std::fs::copy(FAKE, &binary).unwrap();
    let hash = sha(&std::fs::read(&binary).unwrap());
    let stt = json!({"local": {"binary": binary.to_string_lossy(), "binary_sha256": hash.to_ascii_uppercase()}});
    // The official folder is not needed, and not used.
    std::fs::remove_dir_all(&f.runtime_dir).unwrap();
    assert_eq!(
        f.run(stt.clone(), &f.audio, None).await.unwrap(),
        "Hello from the fake engine. second line"
    );
    assert!(own.join("whisper-cli-args.txt").exists());

    let stt =
        json!({"local": {"binary": binary.to_string_lossy(), "binary_sha256": "0".repeat(64)}});
    let err = f.run(stt, &f.audio, None).await.unwrap_err();
    assert!(err.contains("does not match its pinned SHA-256"), "{err}");
}

#[tokio::test]
async fn a_time_limit_ends_the_engine_and_everything_it_started() {
    let f = Fixture::new("sleep-with-child");
    let started = Instant::now();
    let err = f
        .run(json!({"local": {"timeout_seconds": 2}}), &f.audio, None)
        .await
        .unwrap_err();
    assert!(err.contains("did not finish within 2 s"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(30));

    // The engine's own child wrote a heartbeat until the tree was ended, and no longer.
    let beat = f.runtime_dir.join("heartbeat.txt");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = std::fs::metadata(&beat).unwrap().len();
    assert!(before > 0);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(std::fs::metadata(&beat).unwrap().len(), before);
}

#[tokio::test]
async fn engine_failures_are_reported() {
    let f = Fixture::new("fail");
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.starts_with("whisper-cli failed"), "{err}");
    assert!(err.contains("fake engine failure"), "{err}");

    let f = Fixture::new("crash");
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.starts_with("whisper-cli failed"), "{err}");

    let f = Fixture::new("no-output");
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.starts_with("whisper-cli wrote no transcript"), "{err}");
}

#[tokio::test]
async fn output_past_the_bound_is_refused() {
    let f = Fixture::new("big-output");
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.contains("more than 1048576 bytes"), "{err}");
}

#[tokio::test]
async fn an_engine_changed_after_install_is_refused_before_it_starts() {
    let f = Fixture::new("ok");
    let exe = f.runtime_dir.join(EXE);
    let mut bytes = std::fs::read(&exe).unwrap();
    *bytes.last_mut().unwrap() ^= 0xff;
    std::fs::write(&exe, &bytes).unwrap();
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.contains("does not match its pinned SHA-256"), "{err}");
    assert!(!f.engine_ran());

    // A model whose size changed is hashed, and refused, before anything starts.
    let f = Fixture::new("ok");
    std::fs::write(
        f.layout.models_dir().join("ggml-base.bin"),
        b"fake model, longer",
    )
    .unwrap();
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.contains("not the pinned 10"), "{err}");
    assert!(!f.engine_ran());
}

#[cfg(unix)]
#[tokio::test]
async fn links_to_an_engine_are_refused() {
    let f = Fixture::new("ok");
    let link = f.root.join("linked-whisper-cli");
    std::os::unix::fs::symlink(f.runtime_dir.join(EXE), &link).unwrap();
    let hash = sha(&std::fs::read(&link).unwrap());
    let stt = json!({"local": {"binary": link.to_string_lossy(), "binary_sha256": hash}});
    let err = f.run(stt, &f.audio, None).await.unwrap_err();
    assert!(err.contains("is a link"), "{err}");

    // A link in place of the install folder is refused too.
    let moved = f.root.join("moved");
    std::fs::rename(&f.runtime_dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &f.runtime_dir).unwrap();
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(err.contains("is a link"), "{err}");
    assert!(!moved.join("whisper-cli-args.txt").exists());
}

#[tokio::test]
async fn a_transcription_does_not_start_whilst_files_are_being_changed() {
    let f = Fixture::new("ok");
    let installing = local::lock(&f.layout, true).unwrap();
    let err = f.run(Value::Null, &f.audio, None).await.unwrap_err();
    assert!(
        err.contains("is changing the local speech-to-text files"),
        "{err}"
    );
    assert!(!f.engine_ran());
    drop(installing);
    assert!(f.run(Value::Null, &f.audio, None).await.is_ok());
}

#[tokio::test]
async fn other_audio_is_converted_by_ffmpeg_first() {
    let f = Fixture::new("ok");
    std::fs::copy(FAKE, f.bin_dir.join(FFMPEG)).unwrap();
    let ogg = f.root.join("voice.ogg");
    std::fs::write(&ogg, b"OggS").unwrap();
    f.run(Value::Null, &ogg, None).await.unwrap();

    let ffmpeg = f.recorded(&f.bin_dir, "ffmpeg-args.txt");
    assert_eq!(
        ffmpeg[..6],
        [
            "-nostdin".to_string(),
            "-y".into(),
            "-protocol_whitelist".into(),
            "file".into(),
            "-i".into(),
            ogg.display().to_string()
        ]
    );
    assert_eq!(
        ffmpeg[6..14],
        [
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            "-fs",
            "134217728"
        ]
    );
    assert!(ffmpeg[14].ends_with("input.wav"));
    assert_eq!(f.recorded_env(&f.bin_dir, "ffmpeg-env.txt"), ["PATH"]);
    let args = f.recorded(&f.runtime_dir, "whisper-cli-args.txt");
    assert_eq!(args[3], ffmpeg[14]);

    std::fs::write(f.bin_dir.join("ffmpeg-mode.txt"), "fail").unwrap();
    std::fs::remove_file(f.runtime_dir.join("whisper-cli-args.txt")).unwrap();
    let err = f.run(Value::Null, &ogg, None).await.unwrap_err();
    assert!(err.starts_with("FFmpeg could not convert"), "{err}");
    assert!(err.contains("fake ffmpeg failure"), "{err}");
    assert!(!f.engine_ran());
}

#[tokio::test]
async fn an_engine_that_cannot_start_points_to_stt_local_binary() {
    let f = Fixture::new("ok");
    let not_an_engine = f.root.join(if cfg!(windows) {
        "not-an-engine.exe"
    } else {
        "not-an-engine"
    });
    std::fs::write(&not_an_engine, b"plain text, not a program").unwrap();
    let hash = sha(b"plain text, not a program");
    let stt = json!({"local": {"binary": not_an_engine.to_string_lossy(), "binary_sha256": hash}});
    let err = f.run(stt, &f.audio, None).await.unwrap_err();
    assert!(err.starts_with("could not start"), "{err}");
    assert!(
        err.contains("stt.local.binary and stt.local.binary_sha256"),
        "{err}"
    );
}
