use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use hermes_config::config::GatewayConfig;
use hermes_config::loader::strip_quotes;
use hermes_config::{dotenv_assignment, load_user_config_file};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Keyed, one-way credential fingerprints: HMAC-SHA256 under a random key, cut to 64 bits.
/// Equal credentials for one platform match under one key; nothing of a credential can be read
/// back from its fingerprint, and a fingerprint means nothing under another key.
pub struct Fingerprints {
    pub(super) key: [u8; 32],
}

impl Fingerprints {
    /// A fresh key from the operating system's random source.
    pub fn random() -> Self {
        let mut key = [0; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        Self { key }
    }

    /// The fingerprint of `platform`'s credential `secret`.
    pub fn of(&self, platform: &str, secret: &str) -> u64 {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC takes any key");
        mac.update(platform.as_bytes());
        mac.update(&[0]);
        mac.update(secret.as_bytes());
        let digest = mac.finalize().into_bytes();
        u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 gives 32 bytes"))
    }
}

/// A platform whose bot is one credential, which one gateway alone can use.
pub struct BotCredential {
    pub platform: &'static str,
    /// The `.env` key that sets the credential; it also turns the platform on.
    pub env_key: &'static str,
    /// A key under `platforms.<platform>` that holds the credential besides `token`.
    pub config_key: Option<&'static str>,
}

/// The platforms whose credentials the plan compares between profiles.
pub const BOT_CREDENTIALS: &[BotCredential] = &[
    BotCredential {
        platform: "telegram",
        env_key: "TELEGRAM_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "discord",
        env_key: "DISCORD_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "slack",
        env_key: "SLACK_BOT_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "mattermost",
        env_key: "MATTERMOST_TOKEN",
        config_key: None,
    },
    BotCredential {
        platform: "matrix",
        env_key: "MATRIX_ACCESS_TOKEN",
        config_key: Some("access_token"),
    },
    BotCredential {
        platform: "weixin",
        env_key: "WEIXIN_TOKEN",
        config_key: None,
    },
];

/// Platforms that listen on a port and hold no bot credential to share.
const LISTENERS: &[&str] = &["api-server", "api_server", "webhook"];

/// A profile's files as its gateway would read them.
pub(super) struct ProfileFiles {
    pub(super) config: GatewayConfig,
    pub(super) env: BTreeMap<String, String>,
}

/// The profile's `config.yaml` and `.env`, or `None` with a blocker for each that does not load.
pub(super) fn read_profile(
    name: &str,
    home: &Path,
    blockers: &mut Vec<String>,
) -> Option<ProfileFiles> {
    let config = load_user_config_file(&home.join("config.yaml"));
    let env = match std::fs::read_to_string(home.join(".env")) {
        Ok(text) => Some(
            text.lines()
                .filter_map(dotenv_assignment)
                .map(|(key, value)| (key.to_string(), strip_quotes(value.trim()).to_string()))
                .collect(),
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => Some(BTreeMap::new()),
        Err(_) => None,
    };
    if config.is_err() {
        blockers.push(format!(
            "{name}: config.yaml does not load, so its settings cannot be checked"
        ));
    }
    if env.is_none() {
        blockers.push(format!("{name}: .env cannot be read"));
    }
    Some(ProfileFiles {
        config: config.ok()?,
        env: env?,
    })
}

/// The bot credentials `name` would use, with a line in `unresolved` for each enabled platform
/// whose credential the files do not settle.
pub(super) fn credentials(
    name: &str,
    files: &ProfileFiles,
    unresolved: &mut Vec<String>,
) -> Vec<(&'static BotCredential, String)> {
    let mut found = Vec::new();
    for bot in BOT_CREDENTIALS {
        if let Some(secret) = bot_secret(bot, name, files, unresolved) {
            found.push((bot, secret));
        }
    }
    note_unlisted_platforms(name, files, unresolved);
    found
}

/// `bot`'s credential for `name`, or `None` when the platform is off or the files do not settle
/// it (the second case adds a line to `unresolved`).
fn bot_secret(
    bot: &BotCredential,
    name: &str,
    files: &ProfileFiles,
    unresolved: &mut Vec<String>,
) -> Option<String> {
    let platform = files.config.platforms.get(bot.platform);
    let from_env = files.env.get(bot.env_key).map(|value| value.trim());
    let from_env = from_env.filter(|value| !value.is_empty());
    if from_env.is_none() && !platform.is_some_and(|platform| platform.enabled) {
        return None;
    }
    let from_config = platform.and_then(|platform| {
        let extra = bot
            .config_key
            .and_then(|key| platform.extra.get(key)?.as_str());
        platform.token.as_deref().or(extra)
    });
    match (
        from_env,
        from_config.map(str::trim).filter(|v| !v.is_empty()),
    ) {
        (Some(value), _) => Some(value.to_string()),
        (None, Some(raw)) => match expand_env_refs(raw, &files.env) {
            Ok(value) => Some(value),
            Err(var) => {
                unresolved.push(format!(
                    "{name}: the {} credential in config.yaml names ${{{var}}}, which is \
                     not in {name}'s .env",
                    bot.platform
                ));
                None
            }
        },
        (None, None) => {
            unresolved.push(format!(
                "{name}: {} is enabled but {} is in neither its .env nor its config.yaml",
                bot.platform, bot.env_key
            ));
            None
        }
    }
}

/// A line in `unresolved` for each enabled platform whose credentials the plan cannot compare.
fn note_unlisted_platforms(name: &str, files: &ProfileFiles, unresolved: &mut Vec<String>) {
    let mut others: Vec<&str> = files
        .config
        .platforms
        .iter()
        .filter(|(platform, config)| {
            config.enabled
                && !LISTENERS.contains(&platform.as_str())
                && !BOT_CREDENTIALS.iter().any(|bot| bot.platform == *platform)
        })
        .map(|(platform, _)| platform.as_str())
        .collect();
    others.sort_unstable();
    unresolved.extend(others.into_iter().map(|platform| {
        format!(
            "{name}: {platform} is enabled, and the dry run cannot compare {platform} credentials \
             between profiles"
        )
    }));
}

/// `raw` with each `${VAR}` replaced from `env`, as `config.yaml` is read; `Err(VAR)` for the
/// first one `env` lacks.
pub(super) fn expand_env_refs(raw: &str, env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        let var = &rest[start + 2..start + 2 + len];
        let value = env.get(var).ok_or_else(|| var.to_string())?;
        out.push_str(&rest[..start]);
        out.push_str(value);
        rest = &rest[start + 3 + len..];
    }
    out.push_str(rest);
    Ok(out)
}
