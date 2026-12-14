use super::*;
use std::path::Path;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "local-elevenlabs-fixture-key";
const MP3: &[u8] = b"ID3\x04\x00\x00\x00\x00\x00\x00fixture-audio";
const WAV: &[u8] = b"RIFF\x00\x00\x00\x00WAVEfmt fixture";

fn handler_with(
    key: Option<&str>,
    yaml: &str,
    dir: &Path,
    timeout: Duration,
) -> ElevenLabsSoundEffectHandler {
    let root: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    ElevenLabsSoundEffectHandler::new(
        key.map(str::to_string),
        Some(&root),
        dir.to_path_buf(),
        timeout,
        timeout + Duration::from_millis(200),
    )
}

fn base_yaml(base: &str, extra: &str) -> String {
    format!("elevenlabs_sound_effects: {{api_base_url: '{base}'{extra}}}")
}

fn handler(server: &MockServer, dir: &Path) -> ElevenLabsSoundEffectHandler {
    handler_with(
        Some(KEY),
        &base_yaml(&server.uri(), ""),
        dir,
        Duration::from_millis(300),
    )
}

async fn failure(handler: &ElevenLabsSoundEffectHandler, params: Value) -> String {
    match handler.execute(params).await {
        Err(ToolError::ExecutionFailed(message) | ToolError::InvalidParams(message)) => message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn sound_mock(status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status)
}

#[tokio::test]
async fn sound_effect_posts_the_request_and_saves_the_audio() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .and(path("/v1/sound-generation"))
        .and(query_param("output_format", "mp3_44100_128"))
        .and(header("xi-api-key", KEY))
        .and(header("accept", "audio/*"))
        .and(body_json(json!({
            "text": "Glass shattering on tile",
            "loop": true,
            "model_id": "eleven_text_to_sound_v3",
            "duration_seconds": 1.5,
            "prompt_influence": 0.4,
        })))
        .respond_with(
            sound_mock(200)
                .set_body_raw(MP3, "audio/mpeg")
                .insert_header("character-cost", "30"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let output = handler(&server, dir.path())
        .execute(json!({
            "prompt": "  Glass shattering on tile ",
            "duration_seconds": "1.5",
            "loop": "yes",
            "prompt_influence": 0.4,
            "model": "eleven_text_to_sound_v3",
        }))
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output).unwrap();
    let file = result["file_path"].as_str().unwrap();
    assert_eq!(std::fs::read(file).unwrap(), MP3);
    let name = Path::new(file).file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("sfx_glass-shattering-on-tile_"), "{name}");
    assert!(name.ends_with(".mp3"), "{name}");
    assert!(Path::new(file).starts_with(dir.path()));
    assert_eq!(result["media_tag"], format!("MEDIA:{file}"));
    assert_eq!(result["sound_id"].as_str().unwrap().len(), 12);
    assert!(name.contains(result["sound_id"].as_str().unwrap()));
    assert_eq!(result["success"], true);
    assert_eq!(result["model"], "eleven_text_to_sound_v3");
    assert_eq!(result["output_format"], "mp3_44100_128");
    assert_eq!(result["loop"], true);
    assert_eq!(result["requested_duration_seconds"], 1.5);
    assert_eq!(result["bytes"], MP3.len());
    assert_eq!(result["billed_characters"], "30");
    server.verify().await;
}

#[tokio::test]
async fn sound_effect_uses_the_configured_format_and_default_model() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .and(query_param("output_format", "wav_48000"))
        .and(body_json(json!({
            "text": "rain on a tin roof",
            "loop": false,
            "model_id": "eleven_text_to_sound_v2",
        })))
        .respond_with(sound_mock(200).set_body_raw(WAV, "audio/wav"))
        .expect(2)
        .mount(&server)
        .await;
    let tool = handler_with(
        Some(KEY),
        &base_yaml(&format!("{}/", server.uri()), ", output_format: wav_48000"),
        dir.path(),
        Duration::from_millis(300),
    );
    for model in [Value::Null, json!("")] {
        let output = tool
            .execute(
                json!({"prompt": "rain on a tin roof", "model": model, "duration_seconds": ""}),
            )
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&output).unwrap();
        assert!(result["file_path"].as_str().unwrap().ends_with(".wav"));
        assert_eq!(result["model"], "eleven_text_to_sound_v2");
        assert_eq!(result["loop"], false);
        assert_eq!(result["requested_duration_seconds"], Value::Null);
        assert!(result.get("billed_characters").is_none(), "{result}");
    }
    server.verify().await;
}

#[test]
fn request_bodies_check_the_prompt_and_numbers_at_their_limits() {
    let body = |params: Value| build_request(&params, "m");
    let at_limit = "a".repeat(MAX_PROMPT_CHARS);
    assert_eq!(body(json!({"prompt": at_limit})).unwrap()["text"], at_limit);
    let over = body(json!({"prompt": "é".repeat(MAX_PROMPT_CHARS + 1)})).unwrap_err();
    assert!(over.starts_with("prompt is 451 characters long"), "{over}");
    for params in [json!({}), json!({"prompt": "   "}), json!({"prompt": 3})] {
        assert!(body(params).unwrap_err().starts_with("prompt is required"));
    }

    let duration = |value: Value| body(json!({"prompt": "thud", "duration_seconds": value}));
    assert_eq!(duration(json!(0.5)).unwrap()["duration_seconds"], 0.5);
    assert_eq!(duration(json!(30)).unwrap()["duration_seconds"], 30.0);
    assert_eq!(duration(json!(" 2 ")).unwrap()["duration_seconds"], 2.0);
    assert_eq!(
        duration(json!(0.4)).unwrap_err(),
        "duration_seconds must be between 0.5 and 30 (got 0.4)"
    );
    assert!(duration(json!(30.5)).is_err());
    for bad in [json!(true), json!("long"), json!([1])] {
        assert_eq!(
            duration(bad).unwrap_err(),
            "duration_seconds must be a number between 0.5 and 30"
        );
    }

    let influence = |value: Value| body(json!({"prompt": "thud", "prompt_influence": value}));
    assert_eq!(influence(json!(0)).unwrap()["prompt_influence"], 0.0);
    assert_eq!(influence(json!(1)).unwrap()["prompt_influence"], 1.0);
    assert!(influence(json!(-0.1)).is_err());
    assert!(influence(json!(1.1)).is_err());
    assert!(body(json!({"prompt": "thud"}))
        .unwrap()
        .get("prompt_influence")
        .is_none());

    let named = body(json!({"prompt": "door slam, 2 seconds"})).unwrap_err();
    assert!(named.contains("(\"2 seconds\")"), "{named}");
    assert!(body(json!({"prompt": "a 1.5-sec beep"})).is_err());
    assert!(body(json!({"prompt": "door slam", "loop": "maybe"})).is_err());
    let timed = body(json!({"prompt": "a beep every 2 seconds", "duration_seconds": 6}));
    assert_eq!(timed.unwrap()["text"], "a beep every 2 seconds");
    assert!(body(json!({"prompt": "the 2secondsish mark"})).is_ok());
}

#[test]
fn loop_accepts_booleans_and_their_spellings() {
    let flag = |value: Value| loop_flag(&json!({"loop": value}));
    assert_eq!(loop_flag(&json!({})), Ok(false));
    for (value, expected) in [
        (Value::Null, false),
        (json!(true), true),
        (json!(false), false),
        (json!(" On "), true),
        (json!("1"), true),
        (json!("OFF"), false),
        (json!(""), false),
    ] {
        assert_eq!(flag(value.clone()), Ok(expected), "{value}");
    }
    assert_eq!(
        flag(json!("maybe")).unwrap_err(),
        "loop must be true or false (got \"maybe\")"
    );
    assert!(flag(json!(1)).is_err());
}

#[tokio::test]
async fn arguments_and_keys_are_refused_before_any_request() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .respond_with(sound_mock(200).set_body_raw(MP3, "audio/mpeg"))
        .expect(0)
        .mount(&server)
        .await;
    let tool = handler(&server, dir.path());
    for (params, expected) in [
        (json!({"prompt": "thud", "model": "eleven_v9"}), "model must be one of eleven_text_to_sound_v2, eleven_text_to_sound_v3 (got \"eleven_v9\")"),
        (json!({"prompt": "thud", "model": 3}), "(got 3)"),
        (json!({"prompt": ""}), "prompt is required"),
    ] {
        assert!(matches!(
            tool.execute(params).await,
            Err(ToolError::InvalidParams(message)) if message.contains(expected)
        ));
    }

    let base = base_yaml(&server.uri(), "");
    let timeout = Duration::from_millis(300);
    for key in [None, Some("   ")] {
        let unset = handler_with(key, &base, dir.path(), timeout);
        assert!(!unset.is_configured());
        let message = failure(&unset, json!({"prompt": "thud"})).await;
        assert!(
            message.starts_with("ELEVENLABS_API_KEY is not set"),
            "{message}"
        );
    }
    let garbled = handler_with(Some("key\u{e9}"), &base, dir.path(), timeout);
    assert!(garbled.is_configured());
    let message = failure(&garbled, json!({"prompt": "thud"})).await;
    assert!(
        message.contains("characters an API key cannot have"),
        "{message}"
    );

    let refused = handler_with(
        Some(KEY),
        "elevenlabs_sound_effects: {sound_model: x}",
        dir.path(),
        timeout,
    );
    let message = failure(&refused, json!({"prompt": "thud"})).await;
    assert!(message.contains("sound_model is \"x\""), "{message}");
    server.verify().await;
}

#[test]
fn settings_are_read_from_config_and_refused_outside_their_choices() {
    let settings =
        |yaml: &str| Settings::from_config_root(Some(&serde_yaml::from_str(yaml).unwrap()));
    assert_eq!(Settings::from_config_root(None), Settings::default());
    assert_eq!(settings("other: 1"), Settings::default());
    assert_eq!(
        settings("elevenlabs_sound_effects: {sound_model: ~, output_format: '  '}"),
        Settings::default()
    );
    let (model, format, extension, url) = Settings::default().resolve().unwrap();
    assert_eq!(
        (model, format, extension, url.as_str()),
        (
            "eleven_text_to_sound_v2",
            "mp3_44100_128",
            "mp3",
            "https://api.elevenlabs.io/"
        )
    );
    let opus = settings("elevenlabs_sound_effects: {output_format: opus_48000_192, sound_model: eleven_text_to_sound_v3}");
    let (model, _, extension, _) = opus.resolve().unwrap();
    assert_eq!((model, extension), ("eleven_text_to_sound_v3", "opus"));

    let error = |yaml: &str| settings(yaml).resolve().unwrap_err();
    assert!(error("elevenlabs_sound_effects: {sound_model: 3}").contains("sound_model is \"3\""));
    assert!(error("elevenlabs_sound_effects: {output_format: flac}")
        .contains("output_format is \"flac\"; use one of mp3_44100_128, mp3_44100_192"));
    for base in ["ftp://api.example.test", "not a url", "https://"] {
        assert_eq!(
            error(&base_yaml(base, "")),
            "elevenlabs_sound_effects.api_base_url must be an https URL"
        );
    }
    assert!(error(&base_yaml("http://api.example.test", ""))
        .contains("http is allowed only for localhost"));
    for base in [
        "http://localhost:8080",
        "http://127.0.0.2",
        "http://[::1]:1",
        "https://api.eu.residency.elevenlabs.io/",
    ] {
        assert!(settings(&base_yaml(base, "")).resolve().is_ok(), "{base}");
    }

    let url = Url::parse(&format!("https://user:{}@api.example.test/", "secret")).unwrap();
    assert_eq!(display_url(&url), "https://api.example.test");
}

#[test]
fn api_errors_carry_the_elevenlabs_detail_and_a_hint() {
    let error =
        |status: u16, body: &str| api_error(StatusCode::from_u16(status).unwrap(), body.as_bytes());
    assert_eq!(
        error(
            401,
            r#"{"detail":{"status":"invalid_api_key","message":"Invalid key"}}"#
        ),
        "ElevenLabs returned HTTP 401: Invalid key (ELEVENLABS_API_KEY is not a valid \
         ElevenLabs key; create one at https://elevenlabs.io/app/settings/api-keys)"
    );
    assert_eq!(
        error(
            403,
            r#"{"detail":{"status":"missing_permissions","message":""}}"#
        ),
        "ElevenLabs returned HTTP 403: missing_permissions (enable Sound Effects access for \
         this API key at https://elevenlabs.io/app/settings/api-keys)"
    );
    assert!(error(401, r#"{"detail":{"status":"quota_exceeded"}}"#)
        .ends_with("quota_exceeded (the ElevenLabs account is out of credits)"));
    assert_eq!(
        error(401, r#"{"detail":{"other":1}}"#),
        "ElevenLabs returned HTTP 401: {\"other\":1} (check ELEVENLABS_API_KEY and your plan's \
         remaining credits)"
    );
    assert_eq!(
        error(429, " slow down "),
        "ElevenLabs returned HTTP 429: slow down (rate limited or out of credits; try again later)"
    );
    assert_eq!(
        error(
            422,
            r#"{"detail":[{"loc":["body","text"],"msg":"too long"},{"loc":["body"],"msg":"bad"},{"loc":["body",0]},3]}"#
        ),
        "ElevenLabs returned HTTP 422: text: too long; request: bad; 0: "
    );
    assert_eq!(
        error(422, r#"{"detail":[3]}"#),
        "ElevenLabs returned HTTP 422: [3]"
    );
    assert_eq!(
        error(500, ""),
        "ElevenLabs returned HTTP 500: Internal Server Error"
    );
    assert_eq!(
        error(400, &"x".repeat(600)).len(),
        "ElevenLabs returned HTTP 400: ".len() + 500
    );
}

#[test]
fn audio_is_recognised_by_its_container() {
    let mut opus = b"OggS".to_vec();
    opus.extend_from_slice(&[0; 20]);
    opus.extend_from_slice(b"OpusHead");
    let mut late_opus = b"OggS".to_vec();
    late_opus.extend_from_slice(&[0; 600]);
    late_opus.extend_from_slice(b"OpusHead");
    let cases: &[(&[u8], &str, bool)] = &[
        (b"RIFF\0\0\0\0WAVE", "wav", true),
        (b"RIFF\0\0\0\0WAV", "wav", false),
        (b"RIFF\0\0\0\0AVI ", "wav", false),
        (b"RIFX\0\0\0\0WAVE", "wav", false),
        (&opus, "opus", true),
        (&opus[1..], "opus", false),
        (&late_opus, "opus", false),
        (b"OggS", "opus", false),
        (b"ID3", "mp3", true),
        (&[0xff, 0xfb], "mp3", true),
        (&[0xff, 0x00], "mp3", false),
        (&[0xfe, 0xe0], "mp3", false),
        (&[0xff], "mp3", false),
        (b"<html>", "mp3", false),
    ];
    for &(audio, extension, expected) in cases {
        assert_eq!(
            is_audio(audio, extension),
            expected,
            "{audio:?} as {extension}"
        );
    }
    assert_eq!(
        slug("  Glass Shattering!! on tile "),
        "glass-shattering-on-tile"
    );
    assert_eq!(slug("!!!"), "sound");
    assert_eq!(slug(&"ab".repeat(30)).len(), 40);
}

#[tokio::test]
async fn unusable_responses_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    for (response, expected) in [
        (
            sound_mock(401).set_body_json(json!({"detail": {"status": "invalid_api_key", "message": "bad"}})),
            "ElevenLabs returned HTTP 401: bad",
        ),
        (sound_mock(200), "ElevenLabs returned an empty audio response"),
        (
            sound_mock(200).set_body_raw("<html>", "text/html; charset=utf-8"),
            "ElevenLabs returned HTTP 200 with text/html, but the response is not recognisable mp3 audio",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(response).mount(&server).await;
        let message = failure(&handler(&server, dir.path()), json!({"prompt": "thud"})).await;
        assert!(message.starts_with(expected), "{message}");
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sound_mock(200).set_body_raw(MP3, "audio/mpeg"))
        .mount(&server)
        .await;
    let mut small = handler(&server, dir.path());
    small.max_audio_bytes = MP3.len() - 1;
    let message = failure(&small, json!({"prompt": "thud"})).await;
    assert!(
        message.contains(&format!("over the {} byte cap. {NO_RETRY}", MP3.len() - 1)),
        "{message}"
    );

    let blocked = dir.path().join("a-file");
    std::fs::write(&blocked, "").unwrap();
    let unwritable = handler(&server, &blocked.join("audio"));
    let message = failure(&unwritable, json!({"prompt": "thud"})).await;
    assert!(
        message.starts_with("Could not save the sound: "),
        "{message}"
    );
}

#[tokio::test]
async fn transport_failures_name_the_endpoint_and_ask_for_no_retry() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            sound_mock(200)
                .set_body_raw(MP3, "audio/mpeg")
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let message = failure(&handler(&server, dir.path()), json!({"prompt": "thud"})).await;
    assert_eq!(
        message,
        format!(
            "ElevenLabs ({}) did not send a complete response in time (0.3 s per read, 0.5 s in \
             all). {NO_RETRY}",
            server.uri()
        )
    );

    // A closed port, with a timeout long enough that the refusal arrives first.
    let closed = handler_with(
        Some(KEY),
        &base_yaml(&format!("http://user:{}@127.0.0.1:9", "secret"), ""),
        dir.path(),
        Duration::from_secs(20),
    );
    let message = failure(&closed, json!({"prompt": "thud"})).await;
    assert_eq!(
        message,
        format!("ElevenLabs (http://127.0.0.1:9) could not be reached. {NO_RETRY}")
    );
}

#[test]
fn schema_lists_the_arguments_and_requires_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let schema = handler_with(None, "{}", dir.path(), Duration::from_secs(1)).schema();
    assert_eq!(schema.name, "elevenlabs_sound_effect");
    let parameters = serde_json::to_value(&schema.parameters).unwrap();
    assert_eq!(parameters["required"], json!(["prompt"]));
    assert_eq!(parameters["properties"]["prompt"]["maxLength"], 450);
    assert_eq!(
        parameters["properties"]["duration_seconds"]["maximum"],
        30.0
    );
    assert_eq!(parameters["properties"]["model"]["enum"], json!(MODELS));
}
