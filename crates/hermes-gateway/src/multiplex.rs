//! One gateway serving several profiles (`gateway.multiplex_profiles`): which profiles the default
//! profile's gateway would serve, the `gateway.profile_routes` that send chats to another profile,
//! and the read-only plan `reformed gateway migrate --multiplex --dry-run` prints.
//!
//! Nothing here changes how the gateway runs: it still serves one profile a process. Everything
//! reads files only. No `.env` is loaded into the process environment, and credentials are
//! compared by keyed fingerprint and never printed.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_config::config::GatewayConfig;
use hermes_config::loader::strip_quotes;
use hermes_config::paths::is_profile_name;
use hermes_config::{dotenv_assignment, load_user_config_file};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::session_control::SessionSource;

/// A named profile's `<home>/gateway.parked`: the default profile's gateway leaves that profile
/// alone. Ignored on the default profile, whose own gateway is the host.
pub const PARKED_MARKER: &str = "gateway.parked";

/// The profiles under a root home, by what the default profile's gateway would do with each.
/// Each list holds `(name, home)` pairs in name order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServedSet {
    /// `default` first, then the named profiles it would serve.
    pub served: Vec<(String, PathBuf)>,
    /// `gateway.standalone: true`: each keeps its own gateway.
    pub standalone: Vec<(String, PathBuf)>,
    /// Carrying [`PARKED_MARKER`].
    pub parked: Vec<(String, PathBuf)>,
    /// Folders whose name `--profile` cannot select, so they are never served.
    pub invalid: Vec<String>,
}

/// Which profiles under `root` (the default profile's home) its gateway would serve.
///
/// Only folders count: `profiles/` also holds `/profile` overlay files such as `aliases.json`
/// and `<name>.yaml`. A folder counts once it has a `config.yaml` or `.env`. A missing
/// `profiles/` leaves `default` alone; any other read error is returned, so no caller takes an
/// unreadable folder for an empty one.
pub fn profiles_to_serve(root: &Path) -> std::io::Result<ServedSet> {
    let mut set = ServedSet {
        served: vec![("default".to_string(), root.to_path_buf())],
        ..ServedSet::default()
    };
    let entries = match std::fs::read_dir(root.join("profiles")) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(set),
        Err(err) => return Err(err),
    };
    let mut named = Vec::new();
    for entry in entries {
        let entry = entry?;
        let home = entry.path();
        if !home.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "default" || !is_profile_name(&name) {
            set.invalid.push(name);
        } else if home.join("config.yaml").exists() || home.join(".env").exists() {
            named.push((name, home));
        }
    }
    named.sort();
    set.invalid.sort();
    for (name, home) in named {
        let list = if profile_is_standalone(&home) {
            &mut set.standalone
        } else if profile_is_parked(&home) {
            &mut set.parked
        } else {
            &mut set.served
        };
        list.push((name, home));
    }
    Ok(set)
}

/// `gateway.standalone: true` in `home`'s `config.yaml`. A file that does not load reads as
/// not standalone, so the profile stays in the served set, where the plan reports the file.
pub fn profile_is_standalone(home: &Path) -> bool {
    load_user_config_file(&home.join("config.yaml")).is_ok_and(|config| config.gateway.standalone)
}

/// `home` carries [`PARKED_MARKER`].
pub fn profile_is_parked(home: &Path) -> bool {
    home.join(PARKED_MARKER).exists()
}

/// One `gateway.profile_routes` rule: a chat reaching the named bot that matches every
/// discriminator the rule sets goes to `profile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRoute {
    pub name: String,
    pub platform: String,
    pub profile: String,
    pub guild_id: Option<String>,
    pub chat_id: Option<String>,
    pub thread_id: Option<String>,
    pub user_id: Option<String>,
    pub enabled: bool,
    /// The profile whose bot received the message; `None` is the default profile's bot, so a
    /// route written for it never takes a message sent to another profile's bot.
    pub bot_profile: Option<String>,
}

impl ProfileRoute {
    /// `user_id` 16, `thread_id` 8, `chat_id` 4, `guild_id` 2: each field outranks every
    /// combination of the less specific ones.
    pub fn specificity(&self) -> u32 {
        2 * u32::from(self.guild_id.is_some())
            + 4 * u32::from(self.chat_id.is_some())
            + 8 * u32::from(self.thread_id.is_some())
            + 16 * u32::from(self.user_id.is_some())
    }

    /// The rule is enabled, names the source's platform and bot, and every discriminator it sets
    /// holds. `chat_id` compares the source's own chat only: sources carry no parent chat, so
    /// where a platform gives a thread its own chat ID, the thread does not match its channel's
    /// rule and stays with the default profile.
    pub fn matches(&self, source: &SessionSource, bot_profile: Option<&str>) -> bool {
        fn holds(want: Option<&str>, have: Option<&str>) -> bool {
            want.is_none_or(|want| have == Some(want))
        }
        self.enabled
            && self.platform == source.platform
            && self.bot_profile == bot_profile_key(bot_profile)
            && holds(self.user_id.as_deref(), source.user_id.as_deref())
            && holds(self.thread_id.as_deref(), source.thread_id.as_deref())
            && holds(self.chat_id.as_deref(), Some(source.chat_id.as_str()))
            && holds(self.guild_id.as_deref(), source.guild_id.as_deref())
    }
}

/// `None` for the default profile's bot, however it is written.
fn bot_profile_key(name: Option<&str>) -> Option<String> {
    let name = name.unwrap_or_default().trim().to_ascii_lowercase();
    (!name.is_empty() && name != "default").then_some(name)
}

/// The valid rules of `gateway.profile_routes`, most specific first (ties keep their order in
/// the file), and one problem line for each entry skipped.
pub fn parse_profile_routes(raw: &[Value]) -> (Vec<ProfileRoute>, Vec<String>) {
    let mut routes = Vec::new();
    let mut problems = Vec::new();
    for (index, entry) in raw.iter().enumerate() {
        match parse_route(entry) {
            Ok(route) => routes.push(route),
            Err(why) => problems.push(format!(
                "gateway.profile_routes entry {}: {why}, so it is skipped",
                index + 1
            )),
        }
    }
    routes.sort_by_key(|route| std::cmp::Reverse(route.specificity()));
    (routes, problems)
}

fn parse_route(entry: &Value) -> Result<ProfileRoute, String> {
    let entry = entry.as_object().ok_or("it is not a mapping")?;
    let text = |key: &str| {
        route_text(entry.get(key)).ok_or_else(|| format!("{key} is not text or a whole number"))
    };
    let lower = |key: &str| -> Result<String, String> {
        Ok(text(key)?.unwrap_or_default().trim().to_ascii_lowercase())
    };
    let (platform, profile) = (lower("platform")?, lower("profile")?);
    if platform.is_empty() || profile.is_empty() {
        return Err("it needs both platform and profile".into());
    }
    if profile != "default" && !is_profile_name(&profile) {
        return Err(format!("{profile:?} is not a profile name"));
    }
    let user_id = text("user_id")?;
    if matches!(entry.get("user_id"), Some(Value::Null))
        || user_id
            .as_deref()
            .is_some_and(|user| user.trim().is_empty())
    {
        return Err("user_id is empty".into());
    }
    let enabled = match entry.get("enabled") {
        None => true,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err("enabled is not true or false".into()),
    };
    Ok(ProfileRoute {
        name: text("name")?.unwrap_or_default(),
        platform,
        profile,
        guild_id: text("guild_id")?,
        chat_id: text("chat_id")?,
        thread_id: text("thread_id")?,
        user_id,
        enabled,
        bot_profile: bot_profile_key(text("bot_profile")?.as_deref()),
    })
}

/// A discriminator as text: YAML writes numeric IDs unquoted. `None` (the outer one) for any
/// other type, which no inbound ID could equal.
fn route_text(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Some(Some(number.to_string()))
        }
        Some(_) => None,
    }
}

/// The first rule of `routes` (as [`parse_profile_routes`] sorts them) that matches.
pub fn match_profile_route<'a>(
    routes: &'a [ProfileRoute],
    source: &SessionSource,
    bot_profile: Option<&str>,
) -> Option<&'a ProfileRoute> {
    routes
        .iter()
        .find(|route| route.matches(source, bot_profile))
}

/// Keyed, one-way credential fingerprints: HMAC-SHA256 under a random key, cut to 64 bits.
/// Equal credentials for one platform match under one key; nothing of a credential can be read
/// back from its fingerprint, and a fingerprint means nothing under another key.
pub struct Fingerprints {
    key: [u8; 32],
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

/// What the plan cannot see, printed with every result.
pub const NOT_READ: &str = "Read: each profile's config.yaml and .env. Not read: service units, \
the environment a gateway starts in and a .env in the folder it starts from, so a credential set \
only there is not compared.";

/// How the plan ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanStatus {
    /// No blockers and nothing unresolved in the files read.
    Clean,
    /// No blockers, but a credential could not be checked.
    Unresolved,
    /// At least one blocker.
    Blocked,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Unresolved => "unresolved",
            Self::Blocked => "blocked",
        }
    }

    /// The command's exit status: 0 clean, 3 unresolved, 4 blocked.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Clean => 0,
            Self::Unresolved => 3,
            Self::Blocked => 4,
        }
    }
}

/// `reformed gateway migrate --multiplex --dry-run`: what serving every profile from the default
/// profile's gateway would do. Profiles are named and credentials are named by key, never value.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// `gateway.multiplex_profiles` in the default profile's `config.yaml`.
    pub multiplex_profiles: bool,
    pub served: Vec<String>,
    pub standalone: Vec<String>,
    pub parked: Vec<String>,
    /// Faults that would break a profile's bots after migrating.
    pub blockers: Vec<String>,
    /// Credentials the plan could not compare.
    pub unresolved: Vec<String>,
    pub notices: Vec<String>,
}

impl MigrationPlan {
    pub fn status(&self) -> PlanStatus {
        if !self.blockers.is_empty() {
            PlanStatus::Blocked
        } else if !self.unresolved.is_empty() {
            PlanStatus::Unresolved
        } else {
            PlanStatus::Clean
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "dry_run": true,
            "status": self.status().as_str(),
            "multiplex_profiles": self.multiplex_profiles,
            "served": self.served,
            "standalone": self.standalone,
            "parked": self.parked,
            "blockers": self.blockers,
            "unresolved": self.unresolved,
            "notices": self.notices,
            "not_read": NOT_READ,
        })
    }

    pub fn render(&self) -> String {
        let names = |list: &[String]| {
            if list.is_empty() {
                "none".to_string()
            } else {
                list.join(", ")
            }
        };
        let mut out = format!(
            "Multi-profile gateway plan (dry run: nothing was changed)\n\
             gateway.multiplex_profiles: {}\n\
             Served by the default profile's gateway: {}\n\
             Standalone (keep their own gateway): {}\n\
             Parked: {}\n",
            if self.multiplex_profiles { "on" } else { "off" },
            names(&self.served),
            names(&self.standalone),
            names(&self.parked),
        );
        for (title, items) in [
            ("Blockers", &self.blockers),
            ("Unresolved", &self.unresolved),
            ("Notices", &self.notices),
        ] {
            if !items.is_empty() {
                out.push_str(&format!("\n{title}:\n"));
                for item in items {
                    out.push_str(&format!("  - {item}\n"));
                }
            }
        }
        let status = self.status();
        out.push_str(&format!(
            "\nResult: {} (exit {})\n{NOT_READ}\n",
            status.as_str(),
            status.exit_code()
        ));
        out
    }
}

/// A profile's files as its gateway would read them.
struct ProfileFiles {
    config: GatewayConfig,
    env: BTreeMap<String, String>,
}

/// Plans migrating the profiles under `root` (the default profile's home), writing nothing.
///
/// `launch_keys` names the [`BOT_CREDENTIALS`] keys set in the environment the caller runs in,
/// and `managed` the administrator-managed settings folder, if there is one. The plan reads
/// neither, so each is listed as unresolved. An error is returned only when `profiles/` exists
/// but cannot be listed.
pub fn plan_migration(
    root: &Path,
    launch_keys: &[&str],
    managed: Option<&Path>,
) -> std::io::Result<MigrationPlan> {
    let set = profiles_to_serve(root)?;
    let names = |list: &[(String, PathBuf)]| -> Vec<String> {
        list.iter().map(|(name, _)| name.clone()).collect()
    };
    let mut plan = MigrationPlan {
        served: names(&set.served),
        standalone: names(&set.standalone),
        parked: names(&set.parked),
        ..MigrationPlan::default()
    };
    plan.notices.extend(set.invalid.iter().map(|name| {
        format!("profiles/{name} is not a name --profile can select, so it is not served")
    }));

    let (default, named) = set.served.split_first().expect("default is always served");
    let mut named: Vec<&(String, PathBuf)> = named
        .iter()
        .chain(&set.standalone)
        .chain(&set.parked)
        .collect();
    named.sort();
    let fingerprints = Fingerprints::random();
    let mut holders: BTreeMap<(&str, u64), &str> = BTreeMap::new();
    for (name, home) in std::iter::once(default).chain(named) {
        for other in ["cli-config.yaml", "gateway.json"] {
            if home.join(other).exists() {
                plan.unresolved.push(format!(
                    "{name}: {other} can set credentials, and the dry run does not read it"
                ));
            }
        }
        let Some(files) = read_profile(name, home, &mut plan.blockers) else {
            continue;
        };
        if name == "default" {
            check_default(home, &files, launch_keys, &mut plan);
        } else if !files.config.gateway.profile_routes.is_empty() {
            plan.notices.push(format!(
                "{name}: gateway.profile_routes is read only from the default profile's \
                 config.yaml, so these routes are ignored"
            ));
        }
        for (bot, secret) in credentials(name, &files, &mut plan.unresolved) {
            match holders.entry((bot.platform, fingerprints.of(bot.platform, &secret))) {
                Entry::Vacant(slot) => {
                    slot.insert(name);
                }
                Entry::Occupied(owner) => plan.blockers.push(format!(
                    "profiles '{}' and '{name}' hold the same {} credential ({}). One bot \
                     answers one gateway: give '{name}' its own bot, or remove {} from the \
                     profile that should not answer",
                    owner.get(),
                    bot.platform,
                    bot.env_key,
                    bot.env_key,
                )),
            }
        }
    }
    if let Some(managed) = managed {
        plan.unresolved.push(format!(
            "administrator-managed settings in {} can set credentials for every profile, and \
             the dry run does not read them",
            managed.display()
        ));
    }
    Ok(plan)
}

/// The profile's `config.yaml` and `.env`, or `None` with a blocker for each that does not load.
fn read_profile(name: &str, home: &Path, blockers: &mut Vec<String>) -> Option<ProfileFiles> {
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

/// What only the default profile can say: markers it ignores, its routes, and launch
/// credentials its `.env` does not set.
fn check_default(
    home: &Path,
    files: &ProfileFiles,
    launch_keys: &[&str],
    plan: &mut MigrationPlan,
) {
    if profile_is_parked(home) {
        plan.notices.push(format!(
            "default: {PARKED_MARKER} is ignored on the default profile; stop its gateway instead"
        ));
    }
    let hosting = &files.config.gateway;
    if hosting.standalone {
        plan.notices.push(
            "default: gateway.standalone is ignored on the default profile, whose gateway is \
             the host"
                .into(),
        );
    }
    let (routes, problems) = parse_profile_routes(&hosting.profile_routes);
    plan.notices.extend(problems);
    for route in routes {
        if route.profile != "default" && !plan.served.contains(&route.profile) {
            plan.notices.push(format!(
                "gateway.profile_routes sends {} chats to '{}', which would not be served, so \
                 those chats would be refused",
                route.platform, route.profile
            ));
        }
    }
    for key in launch_keys {
        if !files.env.contains_key(*key) {
            plan.unresolved.push(format!(
                "{key} is set in the environment this command runs in but not in the default \
                 profile's .env; a gateway started from that environment uses it, and the dry \
                 run does not read it"
            ));
        }
    }
}

/// The bot credentials `name` would use, with a line in `unresolved` for each enabled platform
/// whose credential the files do not settle.
fn credentials(
    name: &str,
    files: &ProfileFiles,
    unresolved: &mut Vec<String>,
) -> Vec<(&'static BotCredential, String)> {
    let mut found = Vec::new();
    for bot in BOT_CREDENTIALS {
        let platform = files.config.platforms.get(bot.platform);
        let from_env = files.env.get(bot.env_key).map(|value| value.trim());
        let from_env = from_env.filter(|value| !value.is_empty());
        if from_env.is_none() && !platform.is_some_and(|platform| platform.enabled) {
            continue;
        }
        let from_config = platform.and_then(|platform| {
            let extra = bot
                .config_key
                .and_then(|key| platform.extra.get(key)?.as_str());
            platform.token.as_deref().or(extra)
        });
        let secret = match (
            from_env,
            from_config.map(str::trim).filter(|v| !v.is_empty()),
        ) {
            (Some(value), _) => value.to_string(),
            (None, Some(raw)) => match expand_env_refs(raw, &files.env) {
                Ok(value) => value,
                Err(var) => {
                    unresolved.push(format!(
                        "{name}: the {} credential in config.yaml names ${{{var}}}, which is \
                         not in {name}'s .env",
                        bot.platform
                    ));
                    continue;
                }
            },
            (None, None) => {
                unresolved.push(format!(
                    "{name}: {} is enabled but {} is in neither its .env nor its config.yaml",
                    bot.platform, bot.env_key
                ));
                continue;
            }
        };
        found.push((bot, secret));
    }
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
    found
}

/// `raw` with each `${VAR}` replaced from `env`, as `config.yaml` is read; `Err(VAR)` for the
/// first one `env` lacks.
fn expand_env_refs(raw: &str, env: &BTreeMap<String, String>) -> Result<String, String> {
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

#[cfg(test)]
#[path = "multiplex_tests.rs"]
mod tests;
