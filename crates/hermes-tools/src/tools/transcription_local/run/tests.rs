use super::super::{pins::Pins, Host};
use super::*;

#[test]
fn transcripts_are_joined_and_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("transcript.txt");
    assert!(read_transcript(&path, 10)
        .unwrap_err()
        .contains("wrote no transcript"));
    std::fs::write(&path, " one \n\n two\r\n").unwrap();
    assert_eq!(read_transcript(&path, 13).unwrap(), "one two");
    let err = read_transcript(&path, 12).unwrap_err();
    assert!(err.contains("more than 12 bytes"), "{err}");
    std::fs::create_dir(tmp.path().join("dir.txt")).unwrap();
    let err = read_transcript(&tmp.path().join("dir.txt"), 10).unwrap_err();
    assert!(err.starts_with("whisper-cli wrote no transcript") || err.starts_with("cannot read"));
}

#[test]
fn log_tails_keep_the_last_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("log");
    assert_eq!(log_tail(&path), "");
    let mut text = "x".repeat(5000);
    text.push_str(" end of log \n");
    std::fs::write(&path, &text).unwrap();
    let tail = log_tail(&path);
    // The last 2048 bytes, less the trailing space and newline trimmed off.
    assert_eq!(tail.len(), 2048 - 2);
    assert!(tail.ends_with("end of log"));
    std::fs::write(&path, " short \n").unwrap();
    assert_eq!(log_tail(&path), "short");
}

#[test]
fn helpers_get_only_the_variables_they_need() {
    let host = Host::this();
    assert_eq!(host.os, std::env::consts::OS);
    assert_eq!(host.arch, std::env::consts::ARCH);
    assert_eq!(host.pins, Pins::OFFICIAL);
    for (name, _) in &host.env {
        assert!(
            ["PATH", "SYSTEMROOT", "TEMP", "TMP"].contains(&name.to_str().unwrap()),
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn wav_input_needs_no_conversion_and_other_input_needs_ffmpeg() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("clip.WAV");
    std::fs::write(&wav, b"RIFF").unwrap();
    let limit = Duration::from_secs(30);
    assert_eq!(
        prepare_audio(&wav, tmp.path(), limit, Vec::new())
            .await
            .unwrap(),
        wav
    );
    // Network URLs and directories are refused before FFmpeg is invoked.
    let url_err = prepare_audio(
        Path::new("http://127.0.0.1:9/clip.ogg"),
        tmp.path(),
        limit,
        Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(url_err.contains("cannot be read"), "{url_err}");
    let dir_err = prepare_audio(tmp.path(), tmp.path(), limit, Vec::new())
        .await
        .unwrap_err();
    assert!(dir_err.contains("not a regular file"), "{dir_err}");
    // An empty PATH finds no FFmpeg.
    let empty = tmp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let ogg = tmp.path().join("clip.ogg");
    std::fs::write(&ogg, b"OggS").unwrap();
    let env = vec![(OsString::from("PATH"), empty.into_os_string())];
    let err = prepare_audio(&ogg, tmp.path(), limit, env)
        .await
        .unwrap_err();
    assert!(err.starts_with("FFmpeg is needed to convert"), "{err}");
    assert!(err.contains("could not start ffmpeg"), "{err}");
}

#[tokio::test]
async fn helper_stderr_capture_is_capped_at_max_log_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("capped.log");
    #[cfg(unix)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![
            "-c".into(),
            "head -c 100000 /dev/zero | tr '\\0' 'x' >&2".into(),
        ],
    );
    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("cmd"),
        vec![
            "/C".into(),
            "for /L %i in (1,1,1000) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx 1>&2".into(),
        ],
    );
    let status = run_tree(
        prog,
        &args,
        tmp.path(),
        helper_env(),
        Duration::from_secs(15),
        &log,
    )
    .await
    .unwrap();
    assert!(status.success());
    let len = std::fs::metadata(&log).unwrap().len() as usize;
    assert_eq!(len, MAX_LOG_BYTES);
}

#[tokio::test]
async fn a_log_that_cannot_be_written_stops_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let err = run_tree(
        Path::new("whisper-cli"),
        &[],
        tmp.path(),
        Vec::new(),
        Duration::from_secs(1),
        &tmp.path().join("missing").join("log"),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("cannot write"), "{err}");
}
