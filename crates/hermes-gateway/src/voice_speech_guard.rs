//! Speech-output readiness guard for interactive voice conversations.
//!
//! Interactive full-duplex voice conversations require a configured and
//! reachable text-to-speech (TTS) backend before starting so users receive an
//! immediate, actionable error instead of starting a silent conversation loop.

use hermes_config::managed_gateway::resolve_openai_audio_api_key;
use hermes_core::AgentError;

use crate::voice::{TtsProvider, VoiceConfig, VoiceState};

/// Result of checking whether a voice configuration can start a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechOutputReadiness {
    /// Interactive full-duplex conversation has a configured TTS backend.
    Ready { provider: &'static str },
    /// Listen-only voice mode does not require speech output.
    ListenOnly,
}

/// Snapshot of speech-output credentials used to validate TTS availability.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpeechOutputCredentials {
    pub openai_api_key: Option<String>,
    pub elevenlabs_api_key: Option<String>,
}

impl SpeechOutputCredentials {
    /// Capture speech-output credentials from the current process environment.
    pub fn from_env() -> Self {
        Self {
            openai_api_key: non_empty_trimmed(Some(resolve_openai_audio_api_key())),
            elevenlabs_api_key: non_empty_trimmed(std::env::var("ELEVENLABS_API_KEY").ok()),
        }
    }
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn has_non_empty(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty())
}

fn is_valid_custom_tts_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.bytes().any(|b| b.is_ascii_control())
        && reqwest::Url::parse(trimmed)
            .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

/// Verify that interactive voice conversation has a configured speech output
/// using the supplied credential snapshot.
pub fn require_speech_output_with_credentials(
    config: &VoiceConfig,
    creds: &SpeechOutputCredentials,
) -> Result<SpeechOutputReadiness, AgentError> {
    match config.state {
        VoiceState::Disabled => Err(AgentError::Config(
            "Cannot start interactive voice conversation: voice mode is disabled. Enable full-duplex voice mode with a configured speech output backend (OpenAI, ElevenLabs, or custom TTS URL)."
                .to_string(),
        )),
        VoiceState::ListenOnly => Ok(SpeechOutputReadiness::ListenOnly),
        VoiceState::FullDuplex => validate_tts_provider(&config.tts_provider, creds),
    }
}

fn validate_tts_provider(
    provider: &TtsProvider,
    creds: &SpeechOutputCredentials,
) -> Result<SpeechOutputReadiness, AgentError> {
    match provider {
        TtsProvider::OpenAi => {
            if has_non_empty(creds.openai_api_key.as_deref()) {
                Ok(SpeechOutputReadiness::Ready { provider: "openai" })
            } else {
                Err(AgentError::Config(
                    "Cannot start interactive voice conversation: speech output (OpenAI TTS) is not configured. Set OPENAI_API_KEY or configure another TTS provider."
                        .to_string(),
                ))
            }
        }
        TtsProvider::ElevenLabs => {
            if has_non_empty(creds.elevenlabs_api_key.as_deref()) {
                Ok(SpeechOutputReadiness::Ready {
                    provider: "elevenlabs",
                })
            } else {
                Err(AgentError::Config(
                    "Cannot start interactive voice conversation: speech output (ElevenLabs TTS) is not configured. Set ELEVENLABS_API_KEY or configure another TTS provider."
                        .to_string(),
                ))
            }
        }
        TtsProvider::Custom(url) => {
            if is_valid_custom_tts_url(url) {
                Ok(SpeechOutputReadiness::Ready { provider: "custom" })
            } else {
                Err(AgentError::Config(
                    "Cannot start interactive voice conversation: custom TTS speech output URL is missing or invalid. Configure a valid http:// or https:// endpoint."
                        .to_string(),
                ))
            }
        }
    }
}

/// Verify that interactive voice conversation has a configured speech output
/// using the current environment credentials.
pub fn require_speech_output_for_conversation(
    config: &VoiceConfig,
) -> Result<SpeechOutputReadiness, AgentError> {
    require_speech_output_with_credentials(config, &SpeechOutputCredentials::from_env())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_duplex_config(tts_provider: TtsProvider) -> VoiceConfig {
        VoiceConfig {
            state: VoiceState::FullDuplex,
            tts_provider,
            ..VoiceConfig::default()
        }
    }

    #[test]
    fn disabled_and_listen_only_states_behave_as_expected() {
        let disabled = VoiceConfig::default();
        let err =
            require_speech_output_with_credentials(&disabled, &SpeechOutputCredentials::default())
                .unwrap_err();
        assert!(err.to_string().contains("voice mode is disabled"));

        let listen_only = VoiceConfig {
            state: VoiceState::ListenOnly,
            ..VoiceConfig::default()
        };
        assert_eq!(
            require_speech_output_for_conversation(&listen_only).unwrap(),
            SpeechOutputReadiness::ListenOnly
        );
        assert_eq!(
            non_empty_trimmed(Some("  key-1  ".to_string())),
            Some("key-1".to_string())
        );
        assert_eq!(non_empty_trimmed(Some("   ".to_string())), None);
        assert_eq!(non_empty_trimmed(None), None);
    }

    #[test]
    fn openai_and_elevenlabs_require_non_empty_credentials() {
        let blank_creds = SpeechOutputCredentials {
            openai_api_key: Some("   ".to_string()),
            elevenlabs_api_key: Some("\t".to_string()),
        };

        let openai_cfg = full_duplex_config(TtsProvider::OpenAi);
        let err = require_speech_output_with_credentials(&openai_cfg, &blank_creds).unwrap_err();
        assert!(err.to_string().contains("OPENAI_API_KEY"));

        let eleven_cfg = full_duplex_config(TtsProvider::ElevenLabs);
        let err = require_speech_output_with_credentials(&eleven_cfg, &blank_creds).unwrap_err();
        assert!(err.to_string().contains("ELEVENLABS_API_KEY"));

        let valid_creds = SpeechOutputCredentials {
            openai_api_key: Some("sk-fixture-openai".to_string()),
            elevenlabs_api_key: Some("el-fixture-key".to_string()),
        };
        assert_eq!(
            require_speech_output_with_credentials(&openai_cfg, &valid_creds).unwrap(),
            SpeechOutputReadiness::Ready { provider: "openai" }
        );
        assert_eq!(
            require_speech_output_with_credentials(&eleven_cfg, &valid_creds).unwrap(),
            SpeechOutputReadiness::Ready {
                provider: "elevenlabs"
            }
        );
    }

    #[test]
    fn custom_tts_validates_url_and_never_echoes_secret_values() {
        let creds = SpeechOutputCredentials::default();
        for invalid in [
            "",
            "   ",
            "https://tts.example.com/speak\nX-Injected: 1",
            "ftp://tts.example.com/speak",
            "not-a-url?token=super-secret-value",
            "http://",
        ] {
            let cfg = full_duplex_config(TtsProvider::Custom(invalid.to_string()));
            let err = require_speech_output_with_credentials(&cfg, &creds).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("custom TTS speech output URL is missing or invalid"));
            assert!(!msg.contains("super-secret-value"));
        }

        for valid in [
            "http://127.0.0.1:8080/tts",
            "https://tts.example.com/v1/speak",
        ] {
            let cfg = full_duplex_config(TtsProvider::Custom(valid.to_string()));
            assert_eq!(
                require_speech_output_with_credentials(&cfg, &creds).unwrap(),
                SpeechOutputReadiness::Ready { provider: "custom" }
            );
        }
    }
}
