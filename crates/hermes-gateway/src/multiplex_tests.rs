use super::*;
use serde_json::json;
use sha2::Digest;
use std::fs;

/// A Telegram-shaped token whose 6-character pieces appear in no word the plan prints.
const TOKEN: &str = "8841920077:QzXv-KpWj_RtYmLs9";

fn profile(root: &Path, name: &str, config: &str, env: &str) -> PathBuf {
    let home = root.join("profiles").join(name);
    fs::create_dir_all(&home).unwrap();
    if !config.is_empty() {
        fs::write(home.join("config.yaml"), config).unwrap();
    }
    if !env.is_empty() {
        fs::write(home.join(".env"), env).unwrap();
    }
    home
}

fn plan(root: &Path) -> MigrationPlan {
    plan_migration(root, &[], None).unwrap()
}

fn names(list: &[(String, PathBuf)]) -> Vec<&str> {
    list.iter().map(|(name, _)| name.as_str()).collect()
}

fn assert_no_piece_of(token: &str, out: &str) {
    for start in 0..=token.len() - 6 {
        let piece = &token[start..start + 6];
        assert!(!out.contains(piece), "{piece:?} leaked into:\n{out}");
    }
}

/// Every path under `root`, with a SHA-256 of each file's bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path.clone());
                out.insert(path, None);
            } else {
                let digest = sha2::Sha256::digest(fs::read(&path).unwrap()).to_vec();
                out.insert(path, Some(digest));
            }
        }
    }
    out
}

#[test]
fn served_set_takes_valid_profile_folders_and_sorts_out_parked_and_standalone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "zeta", "model: {}\n", "");
    profile(root, "alpha", "", "TELEGRAM_BOT_TOKEN=x\n");
    let parked = profile(root, "parked", "model: {}\n", "");
    fs::write(parked.join(PARKED_MARKER), "").unwrap();
    profile(root, "solo", "gateway:\n  standalone: true\n", "");
    let both = profile(root, "both", "gateway: {standalone: yes}\n", "");
    fs::write(both.join(PARKED_MARKER), "").unwrap();
    fs::create_dir_all(root.join("profiles/empty")).unwrap();
    profile(root, "Upper", "model: {}\n", "");
    profile(root, "default", "model: {}\n", "");
    profile(root, "dot.ted", "model: {}\n", "");

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "alpha", "zeta"]);
    assert_eq!(set.served[0].1, root);
    assert_eq!(set.served[1].1, root.join("profiles").join("alpha"));
    assert_eq!(names(&set.standalone), ["both", "solo"]);
    assert_eq!(names(&set.parked), ["parked"]);
    assert_eq!(set.invalid, ["Upper", "default", "dot.ted"]);
}

#[test]
fn overlay_files_such_as_aliases_json_are_not_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "work", "model: {}\n", "");
    fs::write(root.join("profiles/aliases.json"), "{}").unwrap();
    fs::write(root.join("profiles/work.yaml"), "model: {}\n").unwrap();
    fs::write(root.join("profiles/review.yaml"), "model: {}\n").unwrap();

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "work"]);
    assert!(set.invalid.is_empty());
    assert!(set.standalone.is_empty() && set.parked.is_empty());
}

#[test]
fn a_missing_profiles_folder_serves_default_alone_and_an_unreadable_one_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(
        profiles_to_serve(root).unwrap(),
        ServedSet {
            served: vec![("default".into(), root.to_path_buf())],
            ..ServedSet::default()
        }
    );
    fs::write(root.join("profiles"), "not a folder").unwrap();
    assert!(profiles_to_serve(root).is_err());
    assert!(plan_migration(root, &[], None).is_err());
}

#[test]
fn markers_come_from_the_profiles_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    assert!(!profile_is_standalone(home));
    assert!(!profile_is_parked(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: true}\n").unwrap();
    assert!(profile_is_standalone(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: false}\n").unwrap();
    assert!(!profile_is_standalone(home));
    // A config that does not load keeps the profile served, where the plan reports it.
    fs::write(
        home.join("config.yaml"),
        "gateway: {standalone: true}\nmax_turns: 0\n",
    )
    .unwrap();
    assert!(!profile_is_standalone(home));
    fs::write(home.join(PARKED_MARKER), "").unwrap();
    assert!(profile_is_parked(home));
}

fn route(fields: Value) -> ProfileRoute {
    let (mut routes, problems) = parse_profile_routes(&[fields]);
    assert!(problems.is_empty(), "{problems:?}");
    routes.remove(0)
}

fn discord(chat: &str, user: &str) -> SessionSource {
    SessionSource::new("discord", chat, "group").with_user(user)
}

#[test]
fn routes_sort_by_specificity_and_match_conjunctively() {
    let raw = [
        json!({"name": "chan", "platform": "discord", "profile": "work", "chat_id": 42}),
        json!({"name": "me", "platform": "Discord", "profile": " Personal ", "chat_id": "42", "user_id": 7}),
        json!({"name": "guild", "platform": "discord", "profile": "work", "guild_id": "g1"}),
        json!({"name": "off", "platform": "discord", "profile": "work", "enabled": false}),
    ];
    let (routes, problems) = parse_profile_routes(&raw);
    assert!(problems.is_empty(), "{problems:?}");
    let order: Vec<&str> = routes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(order, ["me", "chan", "guild", "off"]);
    assert_eq!(routes[0].platform, "discord");
    assert_eq!(routes[0].profile, "personal");
    assert_eq!(routes[0].user_id.as_deref(), Some("7"));
    assert_eq!(routes[1].chat_id.as_deref(), Some("42"));

    let pick =
        |source: &SessionSource| match_profile_route(&routes, source, None).map(|r| r.name.clone());
    assert_eq!(pick(&discord("42", "7")).as_deref(), Some("me"));
    assert_eq!(pick(&discord("42", "8")).as_deref(), Some("chan"));
    assert_eq!(
        pick(&discord("9", "8").with_guild_id("g1")).as_deref(),
        Some("guild")
    );
    assert_eq!(pick(&discord("9", "8")), None);
    let slack = SessionSource::new("slack", "42", "group").with_user("7");
    assert_eq!(pick(&slack), None);
}

#[test]
fn specificity_weights_each_field_above_all_lesser_ones() {
    let base = route(json!({"platform": "telegram", "profile": "work"}));
    assert_eq!(base.specificity(), 0);
    let with = |field: &str| {
        route(json!({"platform": "telegram", "profile": "work", field: "1"})).specificity()
    };
    assert_eq!(
        [
            with("guild_id"),
            with("chat_id"),
            with("thread_id"),
            with("user_id")
        ],
        [2, 4, 8, 16]
    );
    let all = route(json!({
        "platform": "telegram", "profile": "work",
        "guild_id": "1", "chat_id": "1", "thread_id": "1", "user_id": "1"
    }));
    assert_eq!(all.specificity(), 30);
}

#[test]
fn every_discriminator_a_route_sets_must_hold() {
    let rule = route(json!({
        "platform": "discord", "profile": "work",
        "guild_id": "g", "chat_id": "c", "thread_id": "t", "user_id": "u"
    }));
    let hit = SessionSource::new("discord", "c", "thread")
        .with_user("u")
        .with_thread("t")
        .with_guild_id("g");
    assert!(rule.matches(&hit, None));
    let mut miss = hit.clone();
    miss.user_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.user_id = None;
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.thread_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.chat_id = "x".into();
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.guild_id = Some("x".into());
    assert!(!rule.matches(&miss, None));
    let mut miss = hit.clone();
    miss.platform = "slack".into();
    assert!(!rule.matches(&miss, None));
    let disabled = ProfileRoute {
        enabled: false,
        ..rule
    };
    assert!(!disabled.matches(&hit, None));
}

#[test]
fn a_route_for_the_default_bot_never_takes_a_message_sent_to_another_bot() {
    // In a Telegram DM the chat ID is the user's ID for every bot, so a DM route written for the
    // default profile's bot must not re-home what the user sends to another profile's bot.
    let dm = route(json!({"platform": "telegram", "profile": "work", "chat_id": "42"}));
    let source = SessionSource::new("telegram", "42", "dm").with_user("42");
    for default_bot in [None, Some(""), Some("default"), Some(" Default ")] {
        assert!(dm.matches(&source, default_bot), "{default_bot:?}");
    }
    assert!(!dm.matches(&source, Some("personal")));

    let bound = route(json!({
        "platform": "telegram", "profile": "work", "chat_id": "42", "bot_profile": "Personal"
    }));
    assert_eq!(bound.bot_profile.as_deref(), Some("personal"));
    assert!(bound.matches(&source, Some("personal")));
    assert!(!bound.matches(&source, None));
    let default_bound = route(json!({
        "platform": "telegram", "profile": "work", "bot_profile": "default"
    }));
    assert_eq!(default_bound.bot_profile, None);
}

#[test]
fn invalid_route_entries_are_reported_and_skipped() {
    let raw = [
        json!("telegram -> work"),
        json!({"platform": "telegram"}),
        json!({"profile": "work"}),
        json!({"platform": "telegram", "profile": "../default"}),
        json!({"platform": "telegram", "profile": "my work"}),
        json!({"platform": "telegram", "profile": "work", "user_id": null}),
        json!({"platform": "telegram", "profile": "work", "user_id": "  "}),
        json!({"platform": "telegram", "profile": "work", "enabled": "no"}),
        json!({"platform": "telegram", "profile": "work", "chat_id": 1.5}),
        json!({"platform": "telegram", "profile": "work", "chat_id": [1]}),
        json!({"platform": ["telegram"], "profile": "work"}),
        json!({"platform": "telegram", "profile": "default", "name": "home", "thread_id": -3}),
    ];
    let (routes, problems) = parse_profile_routes(&raw);
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].profile, "default");
    assert_eq!(routes[0].name, "home");
    assert_eq!(routes[0].thread_id.as_deref(), Some("-3"));
    let skipped =
        |n: usize, why: &str| format!("gateway.profile_routes entry {n}: {why}, so it is skipped");
    assert_eq!(
        problems,
        [
            skipped(1, "it is not a mapping"),
            skipped(2, "it needs both platform and profile"),
            skipped(3, "it needs both platform and profile"),
            skipped(4, "\"../default\" is not a profile name"),
            skipped(5, "\"my work\" is not a profile name"),
            skipped(6, "user_id is empty"),
            skipped(7, "user_id is empty"),
            skipped(8, "enabled is not true or false"),
            skipped(9, "chat_id is not text or a whole number"),
            skipped(10, "chat_id is not text or a whole number"),
            skipped(11, "platform is not text or a whole number"),
        ]
    );
}

#[test]
fn fingerprints_are_keyed_one_way_and_keep_platform_and_secret_apart() {
    let one = Fingerprints { key: [7; 32] };
    let other = Fingerprints { key: [8; 32] };
    assert_eq!(one.of("telegram", TOKEN), one.of("telegram", TOKEN));
    assert_ne!(one.of("telegram", TOKEN), one.of("discord", TOKEN));
    assert_ne!(one.of("telegram", TOKEN), one.of("telegram", "another"));
    assert_ne!(one.of("ab", "c"), one.of("a", "bc"));
    assert_ne!(one.of("telegram", TOKEN), other.of("telegram", TOKEN));
    assert_ne!(
        Fingerprints::random().of("telegram", TOKEN),
        Fingerprints::random().of("telegram", TOKEN)
    );
}

#[test]
fn a_clean_plan_lists_each_profile_and_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join(".env"), "TELEGRAM_BOT_TOKEN=default-bot\n").unwrap();
    profile(root, "work", "", "TELEGRAM_BOT_TOKEN=work-bot\n");
    profile(root, "research", "gateway: {standalone: true}\n", "");
    let old = profile(root, "old", "model: {}\n", "");
    fs::write(old.join(PARKED_MARKER), "").unwrap();

    let plan = plan(root);
    assert_eq!(plan.status(), PlanStatus::Clean);
    assert_eq!(plan.status().exit_code(), 0);
    assert_eq!(
        plan.render(),
        format!(
            "Multi-profile gateway plan (dry run: nothing was changed)\n\
             gateway.multiplex_profiles: off\n\
             Served by the default profile's gateway: default, work\n\
             Standalone (keep their own gateway): research\n\
             Parked: old\n\
             \n\
             Result: clean (exit 0)\n\
             {NOT_READ}\n"
        )
    );
    assert_eq!(
        plan.to_json(),
        json!({
            "dry_run": true,
            "status": "clean",
            "multiplex_profiles": false,
            "served": ["default", "work"],
            "standalone": ["research"],
            "parked": ["old"],
            "blockers": [],
            "unresolved": [],
            "notices": [],
            "not_read": NOT_READ,
        })
    );
}

#[test]
fn a_root_without_profiles_or_credentials_is_clean_and_lists_none() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = plan(tmp.path());
    assert_eq!(plan.served, ["default"]);
    let text = plan.render();
    assert!(
        text.contains("Standalone (keep their own gateway): none\nParked: none\n"),
        "{text}"
    );
}

#[test]
fn duplicate_tokens_are_blockers_that_name_profiles_and_keys_but_never_values() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join(".env"),
        format!("export TELEGRAM_BOT_TOKEN=\"{TOKEN}\"\n"),
    )
    .unwrap();
    // The same token from config.yaml, through a ${VAR} reference, and in a standalone profile.
    profile(
        root,
        "work",
        "platforms:\n  telegram:\n    enabled: true\n    token: '${WORK_TG}'\n",
        &format!("WORK_TG={TOKEN}\n"),
    );
    profile(
        root,
        "solo",
        &format!("gateway: {{standalone: true}}\nplatforms:\n  telegram: {{enabled: true, token: ' {TOKEN} '}}\n"),
        "",
    );
    // One token on another platform is a different bot.
    profile(root, "chat", "", &format!("DISCORD_BOT_TOKEN={TOKEN}\n"));
    // A disabled platform with no credential in .env claims nothing.
    profile(
        root,
        "quiet",
        &format!("platforms:\n  telegram: {{enabled: false, token: '{TOKEN}'}}\n"),
        "",
    );

    let plan = plan(root);
    let blocker = |other: &str| {
        format!(
            "profiles 'default' and '{other}' hold the same telegram credential \
             (TELEGRAM_BOT_TOKEN). One bot answers one gateway: give '{other}' its own bot, or \
             remove TELEGRAM_BOT_TOKEN from the profile that should not answer"
        )
    };
    assert_eq!(plan.blockers, [blocker("solo"), blocker("work")]);
    assert!(plan.unresolved.is_empty(), "{:?}", plan.unresolved);
    assert_eq!(plan.status(), PlanStatus::Blocked);
    assert_eq!(plan.status().exit_code(), 4);
    let text = plan.render();
    assert!(
        text.contains("\nBlockers:\n  - profiles 'default' and 'solo'"),
        "{text}"
    );
    assert!(text.contains("Result: blocked (exit 4)"), "{text}");
    assert_no_piece_of(TOKEN, &text);
    assert_no_piece_of(TOKEN, &plan.to_json().to_string());
}

#[test]
fn credentials_the_files_do_not_settle_are_unresolved_never_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join(".env"),
        "DISCORD_BOT_TOKEN=in-default-env\nSLACK_BOT_TOKEN=\n",
    )
    .unwrap();
    profile(
        root,
        "work",
        "platforms:\n  telegram: {enabled: true}\n  slack: {enabled: true, token: '${SLACK_FOR_WORK}'}\n  signal: {enabled: true}\n  api-server: {enabled: true}\n  webhook: {enabled: true}\n  matrix: {enabled: true, access_token: m-token}\n  zulip: {enabled: false}\n",
        "",
    );
    let legacy = profile(root, "legacy", "model: {}\n", "");
    fs::write(legacy.join("cli-config.yaml"), "model: {}\n").unwrap();
    fs::write(legacy.join("gateway.json"), "{}").unwrap();
    let managed = tmp.path().join("managed");

    let plan = plan_migration(
        root,
        &["TELEGRAM_BOT_TOKEN", "DISCORD_BOT_TOKEN"],
        Some(managed.as_path()),
    )
    .unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert_eq!(
        plan.unresolved,
        [
            "TELEGRAM_BOT_TOKEN is set in the environment this command runs in but not in the \
             default profile's .env; a gateway started from that environment uses it, and the dry \
             run does not read it"
                .to_string(),
            "legacy: cli-config.yaml can set credentials, and the dry run does not read it".into(),
            "legacy: gateway.json can set credentials, and the dry run does not read it".into(),
            "work: telegram is enabled but TELEGRAM_BOT_TOKEN is in neither its .env nor its \
             config.yaml"
                .into(),
            "work: the slack credential in config.yaml names ${SLACK_FOR_WORK}, which is not in \
             work's .env"
                .into(),
            "work: signal is enabled, and the dry run cannot compare signal credentials between \
             profiles"
                .into(),
            format!(
                "administrator-managed settings in {} can set credentials for every profile, and \
                 the dry run does not read them",
                managed.display()
            ),
        ]
    );
    assert_eq!(plan.status(), PlanStatus::Unresolved);
    assert_eq!(plan.status().exit_code(), 3);
    let text = plan.render();
    assert!(
        text.contains("\nUnresolved:\n  - TELEGRAM_BOT_TOKEN is set"),
        "{text}"
    );
    assert!(text.contains("Result: unresolved (exit 3)"), "{text}");
    assert_eq!(plan.to_json()["status"], "unresolved");

    // A blocker outranks anything unresolved.
    profile(root, "twin", "", "DISCORD_BOT_TOKEN=in-default-env\n");
    assert_eq!(
        plan_migration(root, &[], None).unwrap().status(),
        PlanStatus::Blocked
    );
}

#[test]
fn files_that_do_not_load_are_blockers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway: {multiplex_profiles: true}\nmax_turns: 0\n",
    )
    .unwrap();
    profile(root, "broken", "platforms: [\n", "");
    let unreadable = profile(root, "unreadable", "model: {}\n", "");
    fs::create_dir(unreadable.join(".env")).unwrap();
    let both = profile(root, "both", "max_turns: 0\n", "");
    fs::create_dir(both.join(".env")).unwrap();

    let plan = plan(root);
    let unloadable = |name: &str| {
        format!("{name}: config.yaml does not load, so its settings cannot be checked")
    };
    assert_eq!(
        plan.blockers,
        [
            unloadable("default"),
            unloadable("both"),
            "both: .env cannot be read".to_string(),
            unloadable("broken"),
            "unreadable: .env cannot be read".to_string(),
        ]
    );
    // Without a loadable config the default profile's flag reads as off.
    assert!(!plan.multiplex_profiles);
}

#[test]
fn the_default_profile_reports_its_flag_routes_and_ignored_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway:\n  multiplex_profiles: true\n  standalone: true\n  profile_routes:\n    - {platform: telegram, profile: work, chat_id: 1}\n    - {platform: telegram, profile: default, chat_id: 2}\n    - {platform: slack, profile: research}\n    - {platform: discord, profile: ghost}\n    - {platform: telegram}\n",
    )
    .unwrap();
    fs::write(root.join(PARKED_MARKER), "").unwrap();
    profile(
        root,
        "work",
        "gateway:\n  profile_routes: [{platform: telegram, profile: default}]\n",
        "",
    );
    profile(root, "research", "gateway: {standalone: true}\n", "");

    let plan = plan(root);
    assert!(plan.multiplex_profiles);
    assert_eq!(
        plan.notices,
        [
            "default: gateway.parked is ignored on the default profile; stop its gateway instead",
            "default: gateway.standalone is ignored on the default profile, whose gateway is the \
             host",
            "gateway.profile_routes entry 5: it needs both platform and profile, so it is skipped",
            "gateway.profile_routes sends slack chats to 'research', which would not be served, \
             so those chats would be refused",
            "gateway.profile_routes sends discord chats to 'ghost', which would not be served, so \
             those chats would be refused",
            "work: gateway.profile_routes is read only from the default profile's config.yaml, \
             so these routes are ignored",
        ]
    );
    assert_eq!(plan.status(), PlanStatus::Clean);
    let text = plan.render();
    assert!(text.contains("gateway.multiplex_profiles: on\n"), "{text}");
    assert!(
        text.contains("\nNotices:\n  - default: gateway.parked"),
        "{text}"
    );
}

#[test]
fn invalid_profile_folders_are_noticed() {
    let tmp = tempfile::tempdir().unwrap();
    profile(tmp.path(), "Work", "model: {}\n", "");
    assert_eq!(
        plan(tmp.path()).notices,
        ["profiles/Work is not a name --profile can select, so it is not served"]
    );
}

#[test]
fn env_references_expand_from_the_profiles_own_env_only() {
    let env: BTreeMap<String, String> = [
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "2".to_string()),
    ]
    .into();
    assert_eq!(expand_env_refs("plain", &env), Ok("plain".into()));
    assert_eq!(expand_env_refs("${A}:${B}!", &env), Ok("1:2!".into()));
    assert_eq!(expand_env_refs("x${A}y${C", &env), Ok("x1y${C".into()));
    assert_eq!(
        expand_env_refs("${A}${MISSING}", &env),
        Err("MISSING".into())
    );
}

#[test]
fn planning_writes_nothing_under_the_home() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join(".env"), format!("TELEGRAM_BOT_TOKEN={TOKEN}\n")).unwrap();
    fs::write(
        root.join("config.yaml"),
        "gateway: {multiplex_profiles: false}\n",
    )
    .unwrap();
    profile(
        root,
        "work",
        "platforms: {telegram: {enabled: true}}\n",
        &format!("TELEGRAM_BOT_TOKEN={TOKEN}\nexport X=1\n"),
    );
    profile(root, "solo", "gateway: {standalone: true}\n", "");
    fs::write(root.join("profiles/aliases.json"), "{}").unwrap();
    let before = snapshot(root);

    let plan = plan(root);
    assert_eq!(plan.status(), PlanStatus::Blocked);
    let _ = (plan.render(), plan.to_json());
    assert_eq!(snapshot(root), before);
}
