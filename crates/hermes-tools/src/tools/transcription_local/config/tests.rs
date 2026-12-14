use super::*;
use serde_json::json;

fn arg_strings(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn defaults_follow_upstream() {
    let config = LocalConfig::from_stt(&Value::Null);
    assert_eq!(
        config,
        LocalConfig {
            model: "base".into(),
            language: "en".into(),
            initial_prompt: String::new(),
            vad: true,
            vad_min_silence_ms: 500,
            no_speech_prob_threshold: 0.6,
            logprob_threshold: -1.0,
            timeout: Duration::from_secs(300),
            threads: 4,
            binary: String::new(),
            binary_sha256: String::new(),
            warnings: Vec::new(),
        }
    );
}

#[test]
fn every_knob_is_read() {
    let config = LocalConfig::from_stt(&json!({
        "language": "de",
        "local": {
            "model": "small",
            "language": "en_AU",
            "initial_prompt": " Kia ora ",
            "vad": false,
            "vad_min_silence_ms": 250,
            "no_speech_prob_threshold": 0.4,
            "logprob_threshold": -0.5,
            "timeout_seconds": 12.5,
            "threads": 2,
            "binary": "/opt/whisper/whisper-cli",
            "binary_sha256": "ABCDEF",
            "unload_after_idle_seconds": 300,
            "device": "cpu",
            "compute_type": "auto"
        }
    }));
    assert_eq!(config.model, "small");
    assert_eq!(config.language, "en");
    assert_eq!(config.initial_prompt, "Kia ora");
    assert!(!config.vad);
    assert_eq!(config.vad_min_silence_ms, 250);
    assert_eq!(config.no_speech_prob_threshold, 0.4);
    assert_eq!(config.logprob_threshold, -0.5);
    assert_eq!(config.timeout, Duration::from_millis(12_500));
    assert_eq!(config.threads, 2);
    assert_eq!(config.binary, "/opt/whisper/whisper-cli");
    assert_eq!(config.binary_sha256, "abcdef");
    // `unload_after_idle_seconds` is accepted and changes nothing; `cpu` and `auto` need
    // no warning.
    assert!(config.warnings.is_empty());
}

#[test]
fn language_falls_back_from_local_to_global_to_english() {
    let language = |stt: Value| LocalConfig::from_stt(&stt).language;
    assert_eq!(
        language(json!({"language": "fr", "local": {"language": ""}})),
        "fr"
    );
    assert_eq!(
        language(json!({"language": "fr", "local": {"language": "es"}})),
        "es"
    );
    assert_eq!(language(json!({"language": ""})), "auto");
    assert_eq!(language(json!({"local": {}})), "en");
    assert_eq!(language(json!({"language": "AUTO"})), "auto");
    assert_eq!(language(json!({"language": "yue"})), "yue");
    assert_eq!(language(json!({"language": "haw-US"})), "haw");

    let config = LocalConfig::from_stt(&json!({"language": "english"}));
    assert_eq!(config.language, "auto");
    assert_eq!(config.warnings.len(), 1);
    assert!(config.warnings[0].contains("\"english\""));
    for odd in ["e1", "eng", "ÉÉ"] {
        assert_eq!(language(json!({"language": odd})), "auto", "{odd}");
    }
}

#[test]
fn cloud_model_names_fall_back_to_base_with_a_warning() {
    for cloud in [
        "whisper-1",
        "gpt-4o-transcribe",
        "whisper-large-v3-turbo",
        "voxtral-mini-latest",
    ] {
        let config = LocalConfig::from_stt(&json!({"local": {"model": cloud}}));
        assert_eq!(config.model, "base", "{cloud}");
        assert!(config.warnings[0].contains(cloud));
    }
    let config = LocalConfig::from_stt(&json!({"local": {"model": "turbo"}}));
    assert_eq!(config.model, "turbo");
    assert!(config.warnings.is_empty());
}

#[test]
fn device_and_compute_type_are_ignored_with_a_warning() {
    let config =
        LocalConfig::from_stt(&json!({"local": {"device": "cuda", "compute_type": "float16"}}));
    assert_eq!(config.warnings.len(), 2);
    assert!(config.warnings[0].contains("stt.local.device \"cuda\""));
    assert!(config.warnings[1].contains("stt.local.compute_type \"float16\""));
    let config = LocalConfig::from_stt(&json!({"local": {"device": "", "compute_type": "cpu"}}));
    assert!(config.warnings.is_empty());
}

#[test]
fn unusable_limits_take_the_defaults() {
    for timeout in [json!(0), json!(-1), json!(1e30), json!("60")] {
        let config = LocalConfig::from_stt(&json!({"local": {"timeout_seconds": timeout}}));
        assert_eq!(config.timeout, Duration::from_secs(300), "{timeout}");
    }
    let config = LocalConfig::from_stt(&json!({"local": {"threads": 0, "vad_min_silence_ms": -5}}));
    assert_eq!(config.threads, 4);
    assert_eq!(config.vad_min_silence_ms, 500);
}

#[test]
fn arguments_map_each_knob_to_its_whisper_cli_flag() {
    let config = LocalConfig::from_stt(&Value::Null);
    let args = arguments(
        &config,
        Path::new("m.bin"),
        None,
        Path::new("a.wav"),
        Path::new("out/transcript"),
        "en",
    );
    assert_eq!(
        arg_strings(&args),
        [
            "-m",
            "m.bin",
            "-f",
            "a.wav",
            "-l",
            "en",
            "-t",
            "4",
            "-bs",
            "5",
            "-bo",
            "5",
            "-ng",
            "-nt",
            "-otxt",
            "-of",
            "out/transcript",
            "-nth",
            "0.6",
            "-lpt",
            "-1"
        ]
    );
}

#[test]
fn arguments_carry_the_prompt_vad_and_changed_thresholds() {
    let mut config = LocalConfig::from_stt(&Value::Null);
    config.initial_prompt = "Names: Aroha".into();
    config.threads = 8;
    config.vad_min_silence_ms = 250;
    config.no_speech_prob_threshold = 0.45;
    config.logprob_threshold = -0.75;
    let args = arguments(
        &config,
        Path::new("m.bin"),
        Some(Path::new("vad.bin")),
        Path::new("a.wav"),
        Path::new("t"),
        "auto",
    );
    let args = arg_strings(&args);
    assert_eq!(&args[4..8], ["-l", "auto", "-t", "8"]);
    assert_eq!(&args[17..21], ["-nth", "0.45", "-lpt", "-0.75"]);
    assert_eq!(
        &args[21..],
        [
            "--prompt",
            "Names: Aroha",
            "--vad",
            "-vm",
            "vad.bin",
            "-vsd",
            "250"
        ]
    );
}
