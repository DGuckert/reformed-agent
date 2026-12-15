use std::collections::BTreeMap;

use serde_json::json;
use sha2::Digest;

use super::*;
use crate::multiplex::{PlanStatus, NOT_READ, PARKED_MARKER};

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

fn duplicate_token_fixture(root: &Path) {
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
}

#[test]
fn duplicate_tokens_are_blockers_that_name_profiles_and_keys_but_never_values() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    duplicate_token_fixture(root);

    let plan = plan(root);
    let blocker = |other: &str| {
        format!(
            "profiles 'default' and '{other}' hold the same telegram credential \
             (TELEGRAM_BOT_TOKEN). One bot answers one gateway: give '{other}' its own bot, or \
             remove TELEGRAM_BOT_TOKEN from the profile that should not answer"
        )
    };
    assert_eq!(plan.blockers, [blocker("solo"), blocker("work")]);
    assert_eq!(plan.colliding, ["solo", "work"]);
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

fn unresolved_fixture(root: &Path) {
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
}

fn expected_unresolved(managed: &Path) -> Vec<String> {
    vec![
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
}

#[test]
fn credentials_the_files_do_not_settle_are_unresolved_never_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    unresolved_fixture(root);
    let managed = tmp.path().join("managed");

    let plan = plan_migration(
        root,
        &["TELEGRAM_BOT_TOKEN", "DISCORD_BOT_TOKEN"],
        Some(managed.as_path()),
    )
    .unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert_eq!(plan.unresolved, expected_unresolved(&managed));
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
        plan.blockers,
        [
            "gateway.profile_routes entry 5: it needs both platform and profile, so it is skipped",
            "gateway.profile_routes sends slack chats to 'research', which would not be served, \
             so those chats would be refused",
            "gateway.profile_routes sends discord chats to 'ghost', which would not be served, so \
             those chats would be refused",
        ]
    );
    assert_eq!(
        plan.notices,
        [
            "default: gateway.parked is ignored on the default profile; stop its gateway instead",
            "default: gateway.standalone is ignored on the default profile, whose gateway is the \
             host",
            "work: gateway.profile_routes is read only from the default profile's config.yaml, \
             so these routes are ignored",
        ]
    );
    assert_eq!(plan.status(), PlanStatus::Blocked);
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
fn disabled_route_to_unserved_profile_stays_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.yaml"),
        "gateway:\n  multiplex_profiles: true\n  profile_routes:\n    - {platform: discord, profile: ghost, enabled: false}\n",
    )
    .unwrap();
    let p = plan(root);
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    assert_eq!(p.status(), PlanStatus::Clean);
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

#[test]
fn a_profile_sharing_two_credentials_is_listed_as_colliding_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let env = format!("TELEGRAM_BOT_TOKEN={TOKEN}\nDISCORD_BOT_TOKEN=shared-discord\n");
    fs::write(root.join(".env"), &env).unwrap();
    profile(root, "work", "", &env);
    profile(root, "own", "", "TELEGRAM_BOT_TOKEN=another-token\n");

    let plan = plan(root);
    assert_eq!(plan.blockers.len(), 2, "{:?}", plan.blockers);
    assert_eq!(plan.colliding, ["work"]);
}
