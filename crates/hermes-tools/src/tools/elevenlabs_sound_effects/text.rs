//! Error text from ElevenLabs, audio recognition and file names.

use super::*;

fn json_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// ElevenLabs errors come as `{"detail": {"status", "message"}}` or
/// `{"detail": [{"loc", "msg"}]}`; anything else falls back to the raw body.
pub(super) fn api_error(status: StatusCode, body: &[u8]) -> String {
    let payload: Option<Value> = serde_json::from_slice(body).ok();
    let detail = payload.as_ref().and_then(|payload| payload.get("detail"));
    let non_empty = |key: &str, detail: &Map<String, Value>| {
        detail
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let message = match detail {
        Some(Value::Object(fields)) => non_empty("message", fields)
            .or_else(|| non_empty("status", fields))
            .unwrap_or_else(|| serde_json::to_string(fields).unwrap_or_default()),
        Some(Value::Array(items)) => {
            let parts: Vec<String> = items
                .iter()
                .filter(|item| item.is_object())
                .map(|item| {
                    let loc: Vec<String> = item
                        .get("loc")
                        .and_then(Value::as_array)
                        .map(|loc| loc.iter().skip(1).map(json_text).collect())
                        .unwrap_or_default();
                    let loc = if loc.is_empty() {
                        "request".to_string()
                    } else {
                        loc.join(".")
                    };
                    let msg = item.get("msg").map(json_text).unwrap_or_default();
                    format!("{loc}: {msg}")
                })
                .collect();
            if parts.is_empty() {
                serde_json::to_string(items).unwrap_or_default()
            } else {
                parts.join("; ")
            }
        }
        _ => {
            let text: String = String::from_utf8_lossy(body)
                .trim()
                .chars()
                .take(500)
                .collect();
            if text.is_empty() {
                status.canonical_reason().unwrap_or("").to_string()
            } else {
                text
            }
        }
    };
    let message: String = message.chars().take(500).collect();
    let detail_status = detail
        .and_then(|detail| detail.get("status"))
        .and_then(Value::as_str);
    let hint = match (detail_status, status.as_u16()) {
        (Some("invalid_api_key"), _) => {
            format!(" ({API_KEY_ENV} is not a valid ElevenLabs key; create one at {KEYS_URL})")
        }
        (Some("missing_permissions"), _) => {
            format!(" (enable Sound Effects access for this API key at {KEYS_URL})")
        }
        (Some("quota_exceeded"), _) => " (the ElevenLabs account is out of credits)".into(),
        (_, 401) => format!(" (check {API_KEY_ENV} and your plan's remaining credits)"),
        (_, 429) => " (rate limited or out of credits; try again later)".into(),
        _ => String::new(),
    };
    format!(
        "ElevenLabs returned HTTP {}: {message}{hint}",
        status.as_u16()
    )
}

/// Recognise the container requested without trusting the MIME header.
pub(super) fn is_audio(audio: &[u8], extension: &str) -> bool {
    match extension {
        "wav" => audio.len() >= 12 && audio.starts_with(b"RIFF") && &audio[8..12] == b"WAVE",
        "opus" => {
            audio.starts_with(b"OggS")
                && audio[..audio.len().min(512)]
                    .windows(8)
                    .any(|window| window == b"OpusHead")
        }
        _ => {
            audio.starts_with(b"ID3")
                || (audio.len() >= 2 && audio[0] == 0xff && audio[1] & 0xe0 == 0xe0)
        }
    }
}

pub(super) fn slug(text: &str) -> String {
    let slug: String = NON_SLUG
        .replace_all(&text.to_lowercase(), "-")
        .trim_matches('-')
        .chars()
        .take(40)
        .collect();
    if slug.is_empty() {
        "sound".into()
    } else {
        slug
    }
}
