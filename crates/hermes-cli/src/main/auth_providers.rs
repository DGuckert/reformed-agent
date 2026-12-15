/// Default auth provider: CLI arg, then `HERMES_AUTH_DEFAULT_PROVIDER`, then `nous`.
///
/// Set `HERMES_AUTH_DEFAULT_PROVIDER=telegram` if you primarily use the Telegram gateway.
fn resolve_auth_provider(provider: Option<String>) -> String {
    if let Some(raw) = provider.filter(|s| !s.trim().is_empty()) {
        return normalize_auth_provider(&raw);
    }

    if let Ok(pool) = std::env::var("HERMES_AUTH_PROVIDER_POOL") {
        for item in pool.split(',') {
            let item = item.trim();
            if !item.is_empty() {
                return normalize_auth_provider(item);
            }
        }
    }

    let raw = std::env::var("HERMES_AUTH_DEFAULT_PROVIDER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(infer_default_auth_provider_from_config)
        .unwrap_or_else(|| "nous".to_string());
    normalize_auth_provider(&raw)
}

fn infer_default_auth_provider_from_config() -> Option<String> {
    let cfg = load_config(None).ok()?;
    let model = cfg.model?;
    let provider = model
        .split_once(':')
        .map(|(provider, _)| provider.trim())
        .filter(|provider| !provider.is_empty())?;
    Some(provider.to_string())
}

fn normalize_auth_provider(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "wechat" | "wx" => "weixin".to_string(),
        "qq" => "qqbot".to_string(),
        "tg" => "telegram".to_string(),
        "claude" | "claude-code" => "anthropic".to_string(),
        "codex" => "openai-codex".to_string(),
        "openai-oauth" | "openai-cli" => "openai".to_string(),
        "nous_api" | "nousapi" | "nous-portal-api" => "nous-api".to_string(),
        "qwen-cli" | "qwen-portal" => "qwen-oauth".to_string(),
        "gemini-cli" | "gemini-oauth" => "google-gemini-cli".to_string(),
        "google" | "google-gemini" | "google-ai-studio" => "gemini".to_string(),
        "step" | "step-plan" => "stepfun".to_string(),
        "moonshot" | "kimi" => "kimi-coding".to_string(),
        "minimax-cn" | "minimax_cn" | "minimax-china" => "minimax-cn".to_string(),
        "dashscope" | "aliyun" | "alibaba-cloud" => "alibaba".to_string(),
        "alibaba_coding" | "alibaba-coding" | "alibaba_coding_plan" => {
            "alibaba-coding-plan".to_string()
        }
        "kilo" | "kilo-code" | "kilo-gateway" => "kilocode".to_string(),
        "opencode" | "zen" => "opencode-zen".to_string(),
        "ollama" => "ollama-local".to_string(),
        "llama.cpp" | "llamacpp" | "llamafile" => "llama-cpp".to_string(),
        "ollvm" | "llvm" => "vllm".to_string(),
        "mlx-lm" | "apple-mlx" | "vmlx" | "omlx" | "mlx-vlm" | "mlxvlm" | "mlx-openai-server" => {
            "mlx".to_string()
        }
        "ane" | "apple-neural-engine" | "neural-engine" => "apple-ane".to_string(),
        "text-generation-inference" => "tgi".to_string(),
        "lm-studio" | "lm_studio" | "lm studio" => "lmstudio".to_string(),
        "lm-deploy" | "lm_deploy" => "lmdeploy".to_string(),
        "local-ai" | "local_ai" => "localai".to_string(),
        "kobold-cpp" | "kobold" => "koboldcpp".to_string(),
        "oobabooga" | "textgen-webui" | "textgen_webui" | "text-generation-web-ui" => {
            "text-generation-webui".to_string()
        }
        "tabby-api" | "tabby_api" | "exllama" | "exllamav2" => "tabbyapi".to_string(),
        "aigateway" | "vercel" | "vercel-ai-gateway" => "ai-gateway".to_string(),
        "x-ai" | "x.ai" | "grok" => "xai".to_string(),
        "glm" | "z-ai" | "z.ai" | "zhipu" => "zai".to_string(),
        "nim" | "nvidia-nim" | "build-nvidia" | "nemotron" => "nvidia".to_string(),
        "hf" | "hugging-face" | "huggingface-hub" => "huggingface".to_string(),
        "gmi-cloud" | "gmicloud" => "gmi".to_string(),
        "arcee-ai" | "arceeai" => "arcee".to_string(),
        "mimo" | "xiaomi-mimo" => "xiaomi".to_string(),
        "tencent" | "tokenhub" | "tencent-cloud" | "tencentmaas" => "tencent-tokenhub".to_string(),
        "api-server" => "api_server".to_string(),
        "home-assistant" => "homeassistant".to_string(),
        "wecom-callback" => "wecom_callback".to_string(),
        "mm" => "mattermost".to_string(),
        "github-copilot" | "github-models" => "copilot".to_string(),
        "github-copilot-acp" | "copilot-acp-agent" => "copilot-acp".to_string(),
        other => hermes_core::providers::provider_for_alias(other)
            .unwrap_or(other)
            .to_string(),
    }
}

fn gateway_platform_provider_key(provider: &str) -> Option<&'static str> {
    match provider {
        "discord" => Some("discord"),
        "slack" => Some("slack"),
        "matrix" => Some("matrix"),
        "mattermost" => Some("mattermost"),
        "signal" => Some("signal"),
        "whatsapp" => Some("whatsapp"),
        "dingtalk" => Some("dingtalk"),
        "feishu" => Some("feishu"),
        "wecom" => Some("wecom"),
        "wecom_callback" => Some("wecom_callback"),
        "qqbot" | "qq" => Some("qqbot"),
        "bluebubbles" => Some("bluebubbles"),
        "email" => Some("email"),
        "sms" => Some("sms"),
        "homeassistant" => Some("homeassistant"),
        "ntfy" => Some("ntfy"),
        "webhook" => Some("webhook"),
        "api_server" => Some("api_server"),
        _ => None,
    }
}

fn normalize_secret_provider(provider: &str) -> String {
    let p = provider.trim().to_ascii_lowercase();
    match p.as_str() {
        "github-copilot" | "github-models" => "copilot".to_string(),
        "github-copilot-acp" | "copilot-acp-agent" => "copilot-acp".to_string(),
        "claude" | "claude-code" => "anthropic".to_string(),
        "codex" => "openai-codex".to_string(),
        "openai-oauth" | "openai-cli" => "openai".to_string(),
        "nous_api" | "nousapi" | "nous-portal-api" => "nous-api".to_string(),
        "gemini-cli" | "gemini-oauth" => "google-gemini-cli".to_string(),
        "google" | "google-gemini" | "google-ai-studio" => "gemini".to_string(),
        "moonshot" | "kimi" => "kimi-coding".to_string(),
        "aigateway" | "vercel" | "vercel-ai-gateway" => "ai-gateway".to_string(),
        "opencode" | "zen" => "opencode-zen".to_string(),
        "ollama" => "ollama-local".to_string(),
        "llama.cpp" | "llamacpp" | "llamafile" => "llama-cpp".to_string(),
        "ollvm" | "llvm" => "vllm".to_string(),
        "mlx-lm" | "apple-mlx" | "vmlx" | "omlx" | "mlx-vlm" | "mlxvlm" | "mlx-openai-server" => {
            "mlx".to_string()
        }
        "ane" | "apple-neural-engine" | "neural-engine" => "apple-ane".to_string(),
        "text-generation-inference" => "tgi".to_string(),
        "lm-studio" | "lm_studio" | "lm studio" => "lmstudio".to_string(),
        "lm-deploy" | "lm_deploy" => "lmdeploy".to_string(),
        "local-ai" | "local_ai" => "localai".to_string(),
        "kobold-cpp" | "kobold" => "koboldcpp".to_string(),
        "oobabooga" | "textgen-webui" | "textgen_webui" | "text-generation-web-ui" => {
            "text-generation-webui".to_string()
        }
        "tabby-api" | "tabby_api" | "exllama" | "exllamav2" => "tabbyapi".to_string(),
        "kilo" | "kilo-code" | "kilo-gateway" => "kilocode".to_string(),
        "x-ai" | "x.ai" | "grok" => "xai".to_string(),
        "glm" | "z-ai" | "z.ai" | "zhipu" => "zai".to_string(),
        "nim" | "nvidia-nim" | "build-nvidia" | "nemotron" => "nvidia".to_string(),
        "hf" | "hugging-face" | "huggingface-hub" => "huggingface".to_string(),
        "gmi-cloud" | "gmicloud" => "gmi".to_string(),
        "arcee-ai" | "arceeai" => "arcee".to_string(),
        "mimo" | "xiaomi-mimo" => "xiaomi".to_string(),
        "tencent" | "tokenhub" | "tencent-cloud" | "tencentmaas" => "tencent-tokenhub".to_string(),
        "aws" | "aws-bedrock" | "amazon-bedrock" | "amazon" => "bedrock".to_string(),
        "google-vertex" | "vertex-ai" | "gcp-vertex" | "vertexai" => "vertex".to_string(),
        "dashscope" | "aliyun" | "alibaba-cloud" => "alibaba".to_string(),
        "alibaba_coding" | "alibaba-coding" | "alibaba_coding_plan" => {
            "alibaba-coding-plan".to_string()
        }
        _ => hermes_core::providers::provider_for_alias(&p).map_or(p, str::to_string),
    }
}

fn secret_provider_aliases(provider: &str) -> Vec<String> {
    match normalize_secret_provider(provider).as_str() {
        "anthropic" => vec![
            "anthropic".to_string(),
            "claude".to_string(),
            "claude-code".to_string(),
        ],
        "moonshot" | "kimi" | "kimi-coding" => vec![
            "kimi-coding".to_string(),
            "kimi".to_string(),
            "moonshot".to_string(),
        ],
        "kimi-coding-cn" => vec!["kimi-coding-cn".to_string()],
        "stepfun" => vec!["stepfun".to_string(), "step".to_string()],
        "nous-api" => vec![
            "nous-api".to_string(),
            "nous_api".to_string(),
            "nousapi".to_string(),
            "nous-portal-api".to_string(),
        ],
        "copilot" => vec![
            "copilot".to_string(),
            "github-copilot".to_string(),
            "github-models".to_string(),
        ],
        "openai-codex" => vec!["openai-codex".to_string(), "codex".to_string()],
        "google-gemini-cli" => vec![
            "google-gemini-cli".to_string(),
            "gemini-cli".to_string(),
            "gemini-oauth".to_string(),
        ],
        "zai" => vec![
            "zai".to_string(),
            "glm".to_string(),
            "z-ai".to_string(),
            "z.ai".to_string(),
        ],
        "xai" => vec![
            "xai".to_string(),
            "x-ai".to_string(),
            "x.ai".to_string(),
            "grok".to_string(),
        ],
        "nvidia" => vec![
            "nvidia".to_string(),
            "nvidia-nim".to_string(),
            "nim".to_string(),
        ],
        "huggingface" => vec!["huggingface".to_string(), "hf".to_string()],
        "gmi" => vec![
            "gmi".to_string(),
            "gmi-cloud".to_string(),
            "gmicloud".to_string(),
        ],
        "arcee" => vec![
            "arcee".to_string(),
            "arcee-ai".to_string(),
            "arceeai".to_string(),
        ],
        "xiaomi" => vec![
            "xiaomi".to_string(),
            "mimo".to_string(),
            "xiaomi-mimo".to_string(),
        ],
        "tencent-tokenhub" => vec![
            "tencent-tokenhub".to_string(),
            "tencent".to_string(),
            "tokenhub".to_string(),
            "tencent-cloud".to_string(),
            "tencentmaas".to_string(),
        ],
        "bedrock" => vec![
            "bedrock".to_string(),
            "aws".to_string(),
            "aws-bedrock".to_string(),
            "amazon-bedrock".to_string(),
            "amazon".to_string(),
        ],
        "vertex" => vec![
            "vertex".to_string(),
            "google-vertex".to_string(),
            "vertex-ai".to_string(),
            "gcp-vertex".to_string(),
            "vertexai".to_string(),
        ],
        "ai-gateway" => vec!["ai-gateway".to_string(), "aigateway".to_string()],
        "opencode-zen" => vec!["opencode-zen".to_string(), "opencode".to_string()],
        "kilocode" => vec!["kilocode".to_string(), "kilo".to_string()],
        "ollama-local" => vec!["ollama-local".to_string(), "ollama".to_string()],
        "llama-cpp" => vec![
            "llama-cpp".to_string(),
            "llama.cpp".to_string(),
            "llamacpp".to_string(),
        ],
        "vllm" => vec!["vllm".to_string(), "ollvm".to_string(), "llvm".to_string()],
        "mlx" => vec![
            "mlx".to_string(),
            "mlx-lm".to_string(),
            "apple-mlx".to_string(),
            "vmlx".to_string(),
            "omlx".to_string(),
            "mlx-vlm".to_string(),
        ],
        "apple-ane" => vec![
            "apple-ane".to_string(),
            "ane".to_string(),
            "apple-neural-engine".to_string(),
        ],
        "sglang" => vec!["sglang".to_string()],
        "tgi" => vec!["tgi".to_string(), "text-generation-inference".to_string()],
        "lmstudio" => vec!["lmstudio".to_string(), "lm-studio".to_string()],
        "lmdeploy" => vec!["lmdeploy".to_string(), "lm-deploy".to_string()],
        "localai" => vec!["localai".to_string(), "local-ai".to_string()],
        "koboldcpp" => vec!["koboldcpp".to_string(), "kobold-cpp".to_string()],
        "text-generation-webui" => vec![
            "text-generation-webui".to_string(),
            "textgen-webui".to_string(),
            "oobabooga".to_string(),
        ],
        "tabbyapi" => vec![
            "tabbyapi".to_string(),
            "tabby-api".to_string(),
            "exllama".to_string(),
            "exllamav2".to_string(),
        ],
        p => std::iter::once(p)
            .chain(hermes_core::providers::provider_aliases(p).iter().copied())
            .map(str::to_string)
            .collect(),
    }
}

fn provider_env_var(provider: &str) -> Option<&'static str> {
    let raw_provider = provider.trim().to_ascii_lowercase();
    match raw_provider.as_str() {
        "kimi-coding" => return Some("KIMI_CODING_API_KEY"),
        "moonshot" | "kimi" => return Some("KIMI_API_KEY"),
        _ => {}
    }

    match normalize_secret_provider(provider).as_str() {
        "openai" => Some("HERMES_OPENAI_API_KEY"),
        "openai-codex" => Some("HERMES_OPENAI_CODEX_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "bedrock" | "vertex" => None,
        "google-gemini-cli" => Some("HERMES_GEMINI_OAUTH_API_KEY"),
        "gemini" => Some("GOOGLE_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "qwen" | "alibaba" => Some("DASHSCOPE_API_KEY"),
        "alibaba-coding-plan" => Some("ALIBABA_CODING_PLAN_API_KEY"),
        "qwen-oauth" => Some("HERMES_QWEN_OAUTH_API_KEY"),
        "kimi-coding" => Some("KIMI_CODING_API_KEY"),
        "kimi-coding-cn" => Some("KIMI_CN_API_KEY"),
        "minimax" => Some("MINIMAX_API_KEY"),
        "minimax-cn" => Some("MINIMAX_CN_API_KEY"),
        "stepfun" => Some("STEPFUN_API_KEY"),
        "nous" | "nous-api" => Some("NOUS_API_KEY"),
        "copilot" => Some("COPILOT_GITHUB_TOKEN"),
        "ai-gateway" => Some("AI_GATEWAY_API_KEY"),
        "arcee" => Some("ARCEEAI_API_KEY"),
        "deepinfra" => Some("DEEPINFRA_API_KEY"),
        "fireworks" => Some("FIREWORKS_API_KEY"),
        "upstage" => Some("UPSTAGE_API_KEY"),
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "huggingface" => Some("HF_TOKEN"),
        "gmi" => Some("GMI_API_KEY"),
        "kilocode" => Some("KILOCODE_API_KEY"),
        "nvidia" => Some("NVIDIA_API_KEY"),
        "ollama-cloud" => Some("OLLAMA_API_KEY"),
        "ollama-local" => Some("OLLAMA_LOCAL_API_KEY"),
        "llama-cpp" => Some("LLAMA_CPP_API_KEY"),
        "vllm" => Some("VLLM_API_KEY"),
        "mlx" => Some("MLX_API_KEY"),
        "apple-ane" => Some("APPLE_ANE_API_KEY"),
        "sglang" => Some("SGLANG_API_KEY"),
        "tgi" => Some("TGI_API_KEY"),
        "lmstudio" => Some("LMSTUDIO_API_KEY"),
        "lmdeploy" => Some("LMDEPLOY_API_KEY"),
        "localai" => Some("LOCALAI_API_KEY"),
        "koboldcpp" => Some("KOBOLDCPP_API_KEY"),
        "text-generation-webui" => Some("TEXT_GENERATION_WEBUI_API_KEY"),
        "tabbyapi" => Some("TABBYAPI_API_KEY"),
        "opencode-go" => Some("OPENCODE_GO_API_KEY"),
        "opencode-zen" => Some("OPENCODE_ZEN_API_KEY"),
        "xai" => Some("XAI_API_KEY"),
        "xiaomi" => Some("XIAOMI_API_KEY"),
        "tencent-tokenhub" => Some("TOKENHUB_API_KEY"),
        "zai" => Some("GLM_API_KEY"),
        _ => None,
    }
}

fn provider_supports_oauth(provider: &str) -> bool {
    let normalized = normalize_auth_provider(provider);
    hermes_cli::providers::OAUTH_CAPABLE_PROVIDERS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(normalized.as_str()))
}

fn resolve_auth_type_for_provider(provider: &str, requested: Option<&str>) -> String {
    if let Some(raw) = requested.map(str::trim).filter(|v| !v.is_empty()) {
        return raw.replace('-', "_").to_ascii_lowercase();
    }
    if provider_supports_oauth(provider) {
        "oauth".to_string()
    } else {
        "api_key".to_string()
    }
}

fn parse_rfc3339_utc(value: Option<&str>) -> Option<jiff::Timestamp> {
    value.and_then(hermes_core::time::parse_rfc3339)
}

fn parse_unix_millis_utc(value: Option<i64>) -> Option<jiff::Timestamp> {
    value.and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
}

fn secret_vault_path_for_cli(cli: &Cli) -> PathBuf {
    hermes_state_root(cli).join("auth").join("tokens.json")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AuthPoolEntry {
    id: String,
    label: String,
    auth_type: String,
    source: String,
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_status_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error_code: Option<u16>,
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct AuthPoolStore {
    #[serde(default)]
    providers: std::collections::BTreeMap<String, Vec<AuthPoolEntry>>,
}

fn auth_pool_path_for_cli(cli: &Cli) -> PathBuf {
    hermes_state_root(cli).join("auth").join("pool.json")
}

fn load_auth_pool_store(path: &Path) -> Result<AuthPoolStore, AgentError> {
    if !path.exists() {
        return Ok(AuthPoolStore::default());
    }
    // A pool saved before saves were owner-only may still be open to other
    // accounts; narrow it as the next save would. Best effort: a pool this
    // account may not change is still read, with a warning.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let narrowed = std::fs::metadata(path)
            .ok()
            .filter(|meta| meta.is_file() && meta.permissions().mode() & 0o077 != 0)
            .map(|_| std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)));
        if let Some(Err(error)) = narrowed {
            let path = path.display();
            tracing::warn!(
                %path,
                %error,
                "credential pool is open to other accounts and could not be narrowed"
            );
        }
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| AgentError::Io(format!("read {}: {}", path.display(), e)))?;
    // From the whole file, as `AuthPoolEntry` drops fields it does not know.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
        hermes_core::secret_values::register_credential_json("auth.pool", &value);
    }
    // serde's own message would quote a token it could not use.
    serde_json::from_str(&raw).map_err(|e| {
        let at = hermes_core::secret_values::json_error_at(&e);
        AgentError::Config(format!("parse pool: {at}"))
    })
}

/// Writes the pool owner-only, as it holds credentials.
fn save_auth_pool_store(path: &Path, store: &AuthPoolStore) -> Result<(), AgentError> {
    if let Ok(value) = serde_json::to_value(store) {
        hermes_core::secret_values::register_credential_json("auth.pool", &value);
    }
    let raw = serde_json::to_string_pretty(store).map_err(|e| AgentError::Config(e.to_string()))?;
    hermes_config::atomic_write_owner_only(path, raw.as_bytes()).map_err(|e| {
        // The writer reports I/O failures as `ParseError`; keep the message.
        let message = e.to_string();
        let message = message.strip_prefix("Parse error: ").unwrap_or(&message);
        AgentError::Io(format!("write {}: {message}", path.display()))
    })
}

fn resolve_pool_target(entries: &[AuthPoolEntry], target: &str) -> Option<usize> {
    if let Ok(index) = target.parse::<usize>() {
        if index >= 1 && index <= entries.len() {
            return Some(index - 1);
        }
    }
    if let Some((idx, _)) = entries.iter().enumerate().find(|(_, e)| e.id == target) {
        return Some(idx);
    }
    entries.iter().position(|e| e.label == target)
}

async fn lookup_secret_from_vault(
    token_store: &FileTokenStore,
    provider: &str,
) -> Option<(String, String)> {
    for candidate in secret_provider_aliases(provider) {
        if let Some(cred) = token_store
            .get(&candidate)
            .await
            .filter(|c| !c.access_token.trim().is_empty())
        {
            return Some((candidate, cred.access_token));
        }
    }
    None
}

async fn hydrate_provider_env_from_vault_for_cli(cli: &Cli) -> Result<(), AgentError> {
    hydrate_provider_env_from_vault_for_cli_with_options(cli, true).await
}

fn scrub_unusable_nous_api_key_for_oauth_state() -> Result<(), AgentError> {
    if read_nous_auth_state()?.is_some() && read_valid_nous_auth_state()?.is_none() {
        std::env::remove_var("NOUS_API_KEY");
    }
    Ok(())
}

async fn hydrate_provider_env_from_vault_for_cli_with_options(
    cli: &Cli,
    prefer_nous_runtime_credentials: bool,
) -> Result<(), AgentError> {
    let path = secret_vault_path_for_cli(cli);
    let nous_oauth_state_present =
        prefer_nous_runtime_credentials && read_nous_auth_state()?.is_some();
    if !path.exists() {
        if nous_oauth_state_present {
            std::env::remove_var("NOUS_API_KEY");
        }
        return Ok(());
    }
    let store = FileTokenStore::new(&path).await?;
    let manager = AuthManager::new(store.clone());

    if !prefer_nous_runtime_credentials {
        if let Some((_provider, token)) = lookup_secret_from_vault(&store, "nous").await {
            hydrate_vault_env_var("NOUS_API_KEY", &path, "nous", &token);
        }
    } else {
        match resolve_nous_runtime_credentials(
            false,
            true,
            NOUS_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
            DEFAULT_NOUS_AGENT_KEY_MIN_TTL_SECONDS,
        )
        .await
        {
            Ok(creds) => {
                hydrate_vault_env_var("NOUS_API_KEY", &path, "nous", &creds.api_key);
                if !creds.base_url.trim().is_empty() {
                    std::env::set_var("NOUS_INFERENCE_BASE_URL", creds.base_url.clone());
                }
                let expires_at = parse_rfc3339_utc(creds.expires_at.as_deref());
                let _ = manager
                    .save_credential(OAuthCredential {
                        provider: "nous".to_string(),
                        access_token: creds.api_key,
                        refresh_token: creds.refresh_token,
                        token_type: creds.token_type,
                        scope: creds.scope,
                        expires_at,
                    })
                    .await;
            }
            Err(err) => {
                tracing::debug!("Nous runtime credential refresh skipped: {}", err);
                if nous_oauth_state_present {
                    std::env::remove_var("NOUS_API_KEY");
                } else if let Some((_provider, token)) =
                    lookup_secret_from_vault(&store, "nous").await
                {
                    hydrate_vault_env_var("NOUS_API_KEY", &path, "nous", &token);
                }
            }
        }
    }

    let env_bindings = [
        ("HERMES_OPENAI_API_KEY", "openai"),
        ("OPENAI_API_KEY", "openai"),
        ("HERMES_OPENAI_CODEX_API_KEY", "openai-codex"),
        ("ANTHROPIC_API_KEY", "anthropic"),
        ("ANTHROPIC_TOKEN", "anthropic"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "anthropic"),
        ("HERMES_GEMINI_OAUTH_API_KEY", "google-gemini-cli"),
        ("GOOGLE_API_KEY", "gemini"),
        ("GEMINI_API_KEY", "gemini"),
        ("OPENROUTER_API_KEY", "openrouter"),
        ("DASHSCOPE_API_KEY", "qwen"),
        ("ALIBABA_CODING_PLAN_API_KEY", "alibaba-coding-plan"),
        ("HERMES_QWEN_OAUTH_API_KEY", "qwen-oauth"),
        ("KIMI_API_KEY", "kimi-coding"),
        ("KIMI_CODING_API_KEY", "kimi-coding"),
        ("KIMI_CN_API_KEY", "kimi-coding-cn"),
        ("MOONSHOT_API_KEY", "kimi-coding"),
        ("MINIMAX_API_KEY", "minimax"),
        ("MINIMAX_CN_API_KEY", "minimax-cn"),
        ("STEPFUN_API_KEY", "stepfun"),
        ("NOUS_API_KEY", "nous"),
        ("COPILOT_GITHUB_TOKEN", "copilot"),
        ("GITHUB_COPILOT_TOKEN", "copilot"),
        ("AI_GATEWAY_API_KEY", "ai-gateway"),
        ("ARCEEAI_API_KEY", "arcee"),
        ("ARCEE_API_KEY", "arcee"),
        ("DEEPINFRA_API_KEY", "deepinfra"),
        ("FIREWORKS_API_KEY", "fireworks"),
        ("UPSTAGE_API_KEY", "upstage"),
        ("DEEPSEEK_API_KEY", "deepseek"),
        ("HF_TOKEN", "huggingface"),
        ("KILOCODE_API_KEY", "kilocode"),
        ("NVIDIA_API_KEY", "nvidia"),
        ("OLLAMA_API_KEY", "ollama-cloud"),
        ("OLLAMA_LOCAL_API_KEY", "ollama-local"),
        ("LLAMA_CPP_API_KEY", "llama-cpp"),
        ("VLLM_API_KEY", "vllm"),
        ("MLX_API_KEY", "mlx"),
        ("APPLE_ANE_API_KEY", "apple-ane"),
        ("SGLANG_API_KEY", "sglang"),
        ("TGI_API_KEY", "tgi"),
        ("LMSTUDIO_API_KEY", "lmstudio"),
        ("LMDEPLOY_API_KEY", "lmdeploy"),
        ("LOCALAI_API_KEY", "localai"),
        ("KOBOLDCPP_API_KEY", "koboldcpp"),
        ("TEXT_GENERATION_WEBUI_API_KEY", "text-generation-webui"),
        ("TABBYAPI_API_KEY", "tabbyapi"),
        ("OPENCODE_GO_API_KEY", "opencode-go"),
        ("OPENCODE_ZEN_API_KEY", "opencode-zen"),
        ("XAI_API_KEY", "xai"),
        ("XIAOMI_API_KEY", "xiaomi"),
        ("TOKENHUB_API_KEY", "tencent-tokenhub"),
        ("GLM_API_KEY", "zai"),
        ("ZAI_API_KEY", "zai"),
        ("Z_AI_API_KEY", "zai"),
    ];

    for (env_var, provider) in env_bindings {
        if prefer_nous_runtime_credentials && provider == "nous" && nous_oauth_state_present {
            continue;
        }
        let env_present = std::env::var(env_var).ok().filter(|v| !v.trim().is_empty());
        if let Some(current) = env_present {
            if provider_supports_oauth(provider) {
                if let Some((_provider, secret)) = lookup_secret_from_vault(&store, provider).await
                {
                    if secret.trim() != current.trim() {
                        hydrate_vault_env_var(env_var, &path, provider, &secret);
                    }
                }
            }
            continue;
        }
        if let Some((_provider, secret)) = lookup_secret_from_vault(&store, provider).await {
            hydrate_vault_env_var(env_var, &path, provider, &secret);
        }
    }
    Ok(())
}

fn hydrate_vault_env_var(env_var: &str, store_path: &Path, provider: &str, secret: &str) {
    let already_same = std::env::var(env_var)
        .ok()
        .is_some_and(|current| current.trim() == secret.trim());
    std::env::set_var(env_var, secret);
    if !already_same && provider_supports_oauth(provider) {
        hermes_agent::provider_profiles::record_hydrated_oauth_env_token_for_store(
            env_var, store_path, provider, secret,
        );
    }
}

fn mask_secret(secret: &str) -> String {
    hermes_core::secret_values::mask_secret(secret)
}

fn is_weixin_provider(provider: &str) -> bool {
    provider == "weixin"
}

fn is_truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn secret_stdout_allowed() -> bool {
    std::env::var("HERMES_ALLOW_SECRET_STDOUT")
        .ok()
        .is_some_and(|v| is_truthy(&v))
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .and_then(|v| non_empty_trimmed(Some(&v)))
}

fn raw_non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

async fn telegram_bot_token_from_env_or_prompt() -> Result<String, AgentError> {
    if let Some(t) = non_empty_env("TELEGRAM_BOT_TOKEN") {
        return Ok(t);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Telegram bot token (from @BotFather): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("telegram token prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let t = line.trim().to_string();
    if t.is_empty() {
        return Err(AgentError::Config(
            "Telegram bot token cannot be empty (set TELEGRAM_BOT_TOKEN or paste token)".into(),
        ));
    }
    Ok(t)
}

async fn weixin_account_id_from_env_or_prompt() -> Result<String, AgentError> {
    if let Some(v) = non_empty_env("WEIXIN_ACCOUNT_ID") {
        return Ok(v);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Weixin account_id (个人号 wxid/账号标识): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("weixin account_id prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let v = line.trim().to_string();
    if v.is_empty() {
        return Err(AgentError::Config(
            "Weixin account_id cannot be empty (set WEIXIN_ACCOUNT_ID or input manually)".into(),
        ));
    }
    Ok(v)
}

async fn weixin_token_from_env_or_prompt(account_id: &str) -> Result<String, AgentError> {
    if let Some(v) = non_empty_env("WEIXIN_TOKEN") {
        return Ok(v);
    }
    if let Some(v) = load_persisted_weixin_token(account_id) {
        return Ok(v);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Weixin iLink token (WEIXIN_TOKEN): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("weixin token prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let v = line.trim().to_string();
    if v.is_empty() {
        return Err(AgentError::Config(
            "Weixin token cannot be empty (set WEIXIN_TOKEN / saved account file / input manually)"
                .into(),
        ));
    }
    Ok(v)
}

async fn qqbot_app_id_from_env_or_prompt(existing: Option<&str>) -> Result<String, AgentError> {
    if let Some(v) = non_empty_env("QQ_APP_ID").or_else(|| non_empty_trimmed(existing)) {
        return Ok(v);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter QQBot app_id (QQ_APP_ID): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("qqbot app_id prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let app_id = line.trim().to_string();
    if app_id.is_empty() {
        return Err(AgentError::Config(
            "QQBot app_id cannot be empty (set QQ_APP_ID or input manually)".to_string(),
        ));
    }
    Ok(app_id)
}

async fn qqbot_client_secret_from_env_or_prompt(
    existing: Option<&str>,
) -> Result<String, AgentError> {
    if let Some(v) = non_empty_env("QQ_CLIENT_SECRET").or_else(|| non_empty_trimmed(existing)) {
        return Ok(v);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter QQBot client_secret (QQ_CLIENT_SECRET): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("qqbot client_secret prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let secret = line.trim().to_string();
    if secret.is_empty() {
        return Err(AgentError::Config(
            "QQBot client_secret cannot be empty (set QQ_CLIENT_SECRET or input manually)"
                .to_string(),
        ));
    }
    Ok(secret)
}

fn platform_extra_first_non_empty(
    disk: &hermes_config::GatewayConfig,
    platform: &str,
    keys: &[&str],
) -> Option<String> {
    let cfg = disk.platforms.get(platform)?;
    keys.iter().find_map(|key| {
        cfg.extra
            .get(*key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

include!("auth_providers/qqbot_qr.rs");
include!("auth_providers/weixin_qr.rs");

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "auth_providers_coverage_gen.rs"]
mod coverage_gen_main_auth_providers;

#[cfg(test)]
#[path = "auth_providers/qqbot_qr_tests.rs"]
mod qqbot_qr_tests;

#[cfg(test)]
#[path = "auth_providers/weixin_qr_tests.rs"]
mod weixin_qr_tests;

#[cfg(test)]
#[path = "auth_providers/weixin_qr_proxy_tests.rs"]
mod weixin_qr_proxy_tests;

#[cfg(test)]
mod vault_hydration_tests {
    use super::hydrate_vault_env_var;
    #[cfg(unix)]
    use super::{hydrate_provider_env_from_vault_for_cli_with_options, Cli};
    #[cfg(unix)]
    use clap::Parser;
    #[cfg(unix)]
    use std::path::PathBuf;

    fn no_oauth_fallback(_: &str) -> Option<String> {
        None
    }

    fn resolve_env_key(provider: &str, env_var: &str) -> Option<(String, bool)> {
        hermes_agent::provider_profiles::resolve_provider_api_key_with_source(
            &[provider],
            None,
            Some(env_var),
            no_oauth_fallback,
        )
    }

    #[test]
    fn hydrate_vault_env_var_records_oauth_providers_only() {
        const OAUTH_VAR: &str = "HERMES_TEST_CLI_HYDRATED_ANTHROPIC_KEY";
        const STATIC_VAR: &str = "HERMES_TEST_CLI_HYDRATED_OPENROUTER_KEY";
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("tokens.json");
        std::fs::write(&store, "{}").unwrap();
        assert!(no_oauth_fallback("anthropic").is_none());
        hydrate_vault_env_var(OAUTH_VAR, &store, "anthropic", "cli-oauth-secret");
        hydrate_vault_env_var(STATIC_VAR, &store, "openrouter", "cli-static-secret");
        let oauth = resolve_env_key("anthropic", OAUTH_VAR);
        let static_key = resolve_env_key("openrouter", STATIC_VAR);
        std::env::remove_var(OAUTH_VAR);
        std::env::remove_var(STATIC_VAR);
        assert_eq!(oauth, Some(("cli-oauth-secret".to_string(), true)));
        assert_eq!(static_key, Some(("cli-static-secret".to_string(), false)));
    }

    #[cfg(unix)]
    #[test]
    fn hydrate_provider_env_marks_oauth_provenance_for_nous_and_anthropic() {
        if !crate::isolated_test_profile::enter(
            "vault_hydration_tests::hydrate_provider_env_marks_oauth_provenance_for_nous_and_anthropic",
        ) {
            return;
        }
        let home = PathBuf::from(std::env::var_os("HERMES_HOME").expect("isolated HERMES_HOME"));
        let auth_dir = home.join("auth");
        std::fs::create_dir_all(&auth_dir).unwrap();
        std::fs::write(
            auth_dir.join("tokens.json"),
            serde_json::json!({
                "anthropic": { "provider": "anthropic", "access_token": "vault-anthropic-token", "token_type": "Bearer" },
                "nous": { "provider": "nous", "access_token": "vault-nous-token", "token_type": "Bearer" }
            })
            .to_string(),
        )
        .unwrap();
        std::env::set_var("ANTHROPIC_API_KEY", "stale-anthropic-token");
        std::env::set_var("OPENROUTER_API_KEY", "existing-openrouter-key");
        std::env::remove_var("ANTHROPIC_TOKEN");
        std::env::remove_var("NOUS_API_KEY");

        let cli = Cli::parse_from(["reformed"]);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(hydrate_provider_env_from_vault_for_cli_with_options(
            &cli, false,
        ))
        .unwrap();
        assert_eq!(
            resolve_env_key("anthropic", "ANTHROPIC_API_KEY"),
            Some(("vault-anthropic-token".to_string(), true))
        );
        assert_eq!(
            resolve_env_key("anthropic", "ANTHROPIC_TOKEN"),
            Some(("vault-anthropic-token".to_string(), true))
        );
        assert_eq!(
            resolve_env_key("nous", "NOUS_API_KEY"),
            Some(("vault-nous-token".to_string(), true))
        );

        std::env::remove_var("NOUS_API_KEY");
        rt.block_on(hydrate_provider_env_from_vault_for_cli_with_options(
            &cli, true,
        ))
        .unwrap();
        assert_eq!(
            resolve_env_key("nous", "NOUS_API_KEY"),
            Some(("vault-nous-token".to_string(), true))
        );
    }
}
