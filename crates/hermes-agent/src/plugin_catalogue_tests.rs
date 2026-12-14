use super::*;
use serde_json::json;

const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";

fn entry_json(name: &str) -> serde_json::Value {
    json!({
        "name": name,
        "repo": format!("https://github.com/example/{name}"),
        "sha": SHA_A,
        "description": "A fixture",
        "maintainer": "example",
    })
}

/// An entry as parsing `entry_json` gives it, less its description and
/// maintainer.
fn entry(name: &str) -> Entry {
    Entry {
        name: name.into(),
        repo: format!("https://github.com/example/{name}"),
        sha: SHA_A.into(),
        tier: "community".into(),
        category: "desktop".into(),
        ..Entry::default()
    }
}

fn with(changes: serde_json::Value) -> serde_json::Value {
    let mut value = entry_json("fixture");
    for (key, field) in changes.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

/// The fixture with `changes`, parsed; `None` when it is skipped.
fn parsed(changes: serde_json::Value) -> Option<Entry> {
    let body = json!({ "entries": [with(changes)] }).to_string();
    let catalogue = Catalogue::parse(&body).unwrap();
    assert_eq!(catalogue.entries.len() + catalogue.skipped, 1);
    catalogue.entries.into_iter().next()
}

fn parses(changes: serde_json::Value) -> bool {
    parsed(changes).is_some()
}

#[test]
fn parse_reads_every_field_and_ignores_unknown_keys() {
    let body = json!({
        "generated_at": "2026-12-14T05:08:26+00:00",
        "entries": [{
            "name": "notes",
            "repo": "https://github.com/example/notes",
            "sha": SHA_A,
            "description": "Notes tools",
            "maintainer": "example",
            "title": "Notes",
            "tier": "verified",
            "category": "tools",
            "version": "1.0.0",
            "docs_url": "https://example.com/docs",
            "requires_hermes": ">=1.0",
            "license": "MIT",
            "subdir": "plugins/notes",
            "platforms": ["linux"],
            "capabilities": {
                "provides_tools": ["notes_add"],
                "provides_hooks": ["on_start"],
                "provides_middleware": ["mw"],
                "requires_env": ["NOTES_KEY"],
                "provides_skills": ["x"]
            },
            "default": ">=1.0.0",
            "known_issues": [{"x": 1}, "text"],
            "readme": true
        }],
        "removed": [{
            "name": "old",
            "repo": "https://github.com/example/old",
            "reason": "Renamed",
            "date": "2026-09-28"
        }],
        "extra": 1
    })
    .to_string();
    let catalogue = Catalogue::parse(&body).unwrap();
    assert_eq!(catalogue.generated_at, "2026-12-14T05:08:26+00:00");
    assert_eq!(catalogue.skipped, 0);
    assert_eq!(
        catalogue.entries,
        vec![Entry {
            name: "notes".into(),
            repo: "https://github.com/example/notes".into(),
            sha: SHA_A.into(),
            description: "Notes tools".into(),
            maintainer: "example".into(),
            title: Some("Notes".into()),
            tier: "verified".into(),
            category: "tools".into(),
            version: Some("1.0.0".into()),
            docs_url: Some("https://example.com/docs".into()),
            requires_hermes: Some(">=1.0".into()),
            license: Some("MIT".into()),
            subdir: Some("plugins/notes".into()),
            platforms: vec!["linux".into()],
            capabilities: Capabilities {
                provides_tools: vec!["notes_add".into()],
                provides_hooks: vec!["on_start".into()],
                provides_middleware: vec!["mw".into()],
                requires_env: vec!["NOTES_KEY".into()],
            },
        }]
    );
    assert_eq!(
        catalogue.removed,
        vec![Removed {
            name: "old".into(),
            repo: Some("https://github.com/example/old".into()),
            reason: "Renamed".into(),
            date: "2026-09-28".into(),
        }]
    );
}

#[test]
fn parse_skips_and_counts_bad_entries_and_sorts_the_rest() {
    let body = json!({
        "entries": [
            entry_json("zeta"),
            {"name": "no-sha", "repo": "https://github.com/example/x"},
            {"repo": "https://github.com/example/x", "sha": SHA_A},
            entry_json("alpha"),
            7,
        ],
        "removed": [
            {"name": "gone"},
            {"name": "dated", "reason": null, "date": 20260928, "repo": ["x"]},
            {"reason": "no name"},
            {"name": null},
            "text",
        ],
    })
    .to_string();
    let catalogue = Catalogue::parse(&body).unwrap();
    let names: Vec<&str> = catalogue.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["alpha", "zeta"]);
    assert_eq!(catalogue.skipped, 6);
    assert_eq!(catalogue.generated_at, "");
    assert_eq!(
        catalogue.removed,
        vec![
            Removed {
                name: "gone".into(),
                ..Removed::default()
            },
            Removed {
                name: "dated".into(),
                date: "20260928".into(),
                ..Removed::default()
            },
        ]
    );
}

#[test]
fn parse_refuses_a_body_that_is_not_a_catalogue() {
    for body in [
        "",
        "[]",
        "{\"entries\": 3}",
        "{\"generated_at\": \"x\"}",
        "not json",
    ] {
        let error = Catalogue::parse(body).unwrap_err();
        assert!(
            error.starts_with("not a plugin catalogue: "),
            "{body}: {error}"
        );
    }
    assert_eq!(
        Catalogue::parse("{\"entries\": []}").unwrap(),
        Catalogue::default()
    );
}

#[test]
fn display_fields_are_read_leniently_with_upstream_defaults() {
    let entry = parsed(json!({
        "description": 42,
        "maintainer": null,
        "title": ["not", "text"],
        "tier": null,
        "category": "",
        "version": 1.5,
        "license": true,
        "platforms": "linux",
        "capabilities": {
            "provides_tools": "one_tool",
            "provides_hooks": [1, "hook", null],
            "provides_middleware": {"x": 1},
            "requires_env": null
        }
    }))
    .unwrap();
    assert_eq!(entry.description, "42");
    assert_eq!(entry.maintainer, "");
    assert_eq!(entry.title, None);
    assert_eq!(entry.tier, "community");
    assert_eq!(entry.category, "desktop");
    assert_eq!(entry.version.as_deref(), Some("1.5"));
    assert_eq!(entry.license.as_deref(), Some("true"));
    assert_eq!(entry.platforms, ["linux"]);
    assert_eq!(
        entry.capabilities,
        Capabilities {
            provides_tools: vec!["one_tool".into()],
            provides_hooks: vec!["hook".into()],
            ..Capabilities::default()
        }
    );
    // Capabilities that are not a map, and platforms that are not text, are none.
    let entry = parsed(json!({"capabilities": ["x"], "platforms": 3})).unwrap();
    assert_eq!(entry.capabilities, Capabilities::default());
    assert!(entry.platforms.is_empty());
    // Text is trimmed, and the commit lower-cased first.
    let entry = parsed(json!({
        "name": " fixture ",
        "description": "  spaced  ",
        "sha": format!(" {} ", SHA_A.to_uppercase()),
    }))
    .unwrap();
    assert_eq!(entry.name, "fixture");
    assert_eq!(entry.description, "spaced");
    assert_eq!(entry.sha, SHA_A);
}

#[test]
fn names_must_be_plain_lower_case() {
    let long = "a".repeat(64);
    for good in ["a", "0", "a_b-c", long.as_str()] {
        assert!(parses(json!({ "name": good })), "{good}");
    }
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "-a",
        "_a",
        "a.b",
        "Abc",
        "a b",
        "a/b",
        too_long.as_str(),
    ] {
        assert!(!parses(json!({ "name": bad })), "{bad}");
    }
    assert!(!parses(json!({ "name": null })));
    // A number is read as its text, as upstream reads it.
    assert!(parses(json!({ "name": 42 })));
}

#[test]
fn shas_must_be_40_hex() {
    assert!(parses(json!({ "sha": "f".repeat(40) })));
    for bad in [
        "f".repeat(39),
        "f".repeat(41),
        "g".repeat(40),
        String::new(),
    ] {
        assert!(!parses(json!({ "sha": bad })), "{bad}");
    }
}

#[test]
fn repos_must_be_https_on_an_allowed_git_host() {
    for good in [
        "https://github.com/Example/Repo",
        "https://gitlab.com/group/project",
        "https://codeberg.org/o/r.git",
    ] {
        assert!(parses(json!({ "repo": good })), "{good}");
    }
    for bad in [
        "http://github.com/o/r",
        "ssh://git@github.com/o/r",
        "git@github.com:o/r.git",
        "https://git.example.invalid/o/r",
        "https://github.com.example.invalid/o/r",
        "https://token@github.com/o/r",
        "https://github.com",
        "/srv/plugins/r",
    ] {
        assert!(!parses(json!({ "repo": bad })), "{bad}");
    }
}

#[test]
fn subdirs_must_be_plain_relative_folders() {
    for good in [
        "a",
        "a/b",
        "integrations/hermes-plugin-mem0",
        "x.y/z_1",
        "a/.github",
    ] {
        let entry = parsed(json!({ "subdir": good })).unwrap();
        assert_eq!(entry.subdir.as_deref(), Some(good));
    }
    // No folder, or a blank one, is the repository's root.
    for root in [json!(null), json!(""), json!("   ")] {
        assert_eq!(parsed(json!({ "subdir": root })).unwrap().subdir, None);
    }
    assert_eq!(
        parsed(json!({ "subdir": " a/b " }))
            .unwrap()
            .subdir
            .as_deref(),
        Some("a/b")
    );
    for bad in [
        "/a", "a/", "a//b", ".", "..", "a/../b", "a/./b", "a\\b", "C:/a", "c:a", ".git", "a/.GIT/b",
    ] {
        assert!(!parses(json!({ "subdir": bad })), "{bad:?}");
    }
    // A folder that is not text is refused, not taken as the root.
    for bad in [json!(3), json!(["a"]), json!({"a": 1})] {
        assert!(!parses(json!({ "subdir": bad })), "{bad}");
    }
}

#[test]
fn find_and_removed_match_ignore_case_and_repository_spelling() {
    let catalogue = Catalogue {
        entries: vec![entry("notes")],
        removed: vec![
            Removed {
                name: "old".into(),
                reason: "Renamed".into(),
                date: "2026-09-28".into(),
                repo: None,
            },
            Removed {
                name: "bad".into(),
                repo: Some("https://github.com/Evil/Bad".into()),
                ..Removed::default()
            },
        ],
        ..Catalogue::default()
    };
    assert_eq!(
        catalogue.find("NOTES").map(|e| e.name.as_str()),
        Some("notes")
    );
    assert_eq!(catalogue.find("other"), None);
    let removed = |name: &str, repo: Option<&str>| {
        catalogue.removed_match(name, repo).map(|r| r.name.as_str())
    };
    assert_eq!(removed("Old", None), Some("old"));
    assert_eq!(removed("notes", None), None);
    assert_eq!(
        removed("renamed", Some("git@github.com:evil/bad.git")),
        Some("bad")
    );
    assert_eq!(
        removed("renamed", Some("https://www.GitHub.com/evil/bad/")),
        Some("bad")
    );
    assert_eq!(
        removed("renamed", Some("https://github.com/evil/other")),
        None
    );
}

#[test]
fn repositories_normalise_to_host_and_path() {
    for spelling in [
        "https://github.com/Evil/Bad",
        "https://www.github.com/evil/bad.git",
        "ssh://git@github.com:22/evil/bad/",
        "git@github.com:Evil/Bad.git",
        "  https://user@GITHUB.com/evil/bad//  ",
    ] {
        assert_eq!(
            normalise_repo(spelling),
            "github.com/evil/bad",
            "{spelling}"
        );
    }
    assert_eq!(normalise_repo("/srv/Repo.git/"), "srv/repo");
    assert_eq!(normalise_repo("https://github.com"), "github.com/");
}

#[test]
fn search_matches_name_title_description_and_tools_in_catalogue_order() {
    let mut described = entry("alpha");
    described.description = "Reads the WEATHER".into();
    let mut titled = entry("bravo");
    titled.title = Some("Weather Station".into());
    let mut hooked = entry("charlie");
    hooked.capabilities.provides_hooks = vec!["weather_hook".into()];
    let mut tooled = entry("delta");
    tooled.capabilities.provides_tools = vec!["get_weather".into()];
    let mut named = entry("weather");
    named.description = "x".into();
    let catalogue = Catalogue {
        entries: vec![described, titled, hooked, tooled, named],
        ..Catalogue::default()
    };
    let names = |term: &str| -> Vec<String> {
        catalogue
            .search(term)
            .into_iter()
            .map(|e| e.name.clone())
            .collect()
    };
    assert_eq!(names(" Weather "), ["alpha", "bravo", "delta", "weather"]);
    assert_eq!(names("station"), ["bravo"]);
    assert_eq!(names(""), ["alpha", "bravo", "charlie", "delta", "weather"]);
    assert_eq!(
        names("  "),
        ["alpha", "bravo", "charlie", "delta", "weather"]
    );
    assert!(names("nothing-matches").is_empty());
}

#[test]
fn every_built_in_names_a_source_file_that_exists() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    for (name, _, source) in BUILT_IN {
        assert!(workspace.join(source).is_file(), "{name}: {source}");
    }
    let mut names: Vec<&str> = BUILT_IN.iter().map(|(name, ..)| *name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), BUILT_IN.len());
}

#[test]
fn runnable_reads_the_built_in_table_first() {
    let mut mem0 = entry("mem0");
    mem0.category = "memory".into();
    mem0.capabilities.provides_tools = vec!["t".into()];
    let built = runnable(&mem0);
    assert_eq!(built, Runnable::BuiltIn("the Mem0 memory provider"));
    assert_eq!(built.label(), "built in");
    assert_eq!(
        built.reason(),
        "Reformed Agent has the Mem0 memory provider built in"
    );
    assert_eq!(
        runnable(&entry("weixin")),
        Runnable::BuiltIn("the Weixin gateway platform")
    );
    // Only the exact name is built in.
    assert_eq!(runnable(&entry("mem0-extra")), Runnable::Unknown);
}

#[test]
fn runnable_guesses_python_from_declared_code_or_python_only_categories() {
    let declared: [fn(&mut Capabilities) -> &mut Vec<String>; 3] = [
        |caps| &mut caps.provides_tools,
        |caps| &mut caps.provides_hooks,
        |caps| &mut caps.provides_middleware,
    ];
    for field in declared {
        let mut plugin = entry("plugin");
        plugin.category = "voice".into();
        field(&mut plugin.capabilities).push("x".into());
        assert_eq!(runnable(&plugin), Runnable::DeclaresCode);
    }
    for category in ["models", "platform", "voice", "memory"] {
        let mut plugin = entry("plugin");
        plugin.category = category.into();
        let guess = runnable(&plugin);
        assert_eq!(guess, Runnable::PythonCategory(category), "{category}");
        assert_eq!(guess.label(), "unlikely");
        assert_eq!(
            guess.reason(),
            format!("{category} plugins are Python providers; Reformed Agent runs no Python (decision 0002)")
        );
    }
    assert_eq!(Runnable::DeclaresCode.label(), "unlikely");
    assert_eq!(
        Runnable::DeclaresCode.reason(),
        "declares Python tools, hooks or middleware; Reformed Agent runs no Python (decision 0002)"
    );
}

#[test]
fn runnable_trusts_a_portable_claim_and_otherwise_waits_for_install() {
    for description in [
        "A Portable Agent Plugins v1 package",
        "agent plugins V1 only",
        "ships an MCP.JSON and skills",
        "a portable tool",
    ] {
        let mut plugin = entry("plugin");
        plugin.description = description.into();
        plugin.category = "platform".into();
        plugin.capabilities.provides_tools = vec!["x".into()];
        assert_eq!(runnable(&plugin), Runnable::Portable, "{description}");
    }
    let mut plain = entry("plugin");
    plain.description = "mcp-json agent plugins v2".into();
    plain.category = "tools".into();
    plain.capabilities.requires_env = vec!["KEY".into()];
    assert_eq!(runnable(&plain), Runnable::Unknown);
    assert_eq!(Runnable::Portable.label(), "at install");
    assert_eq!(
        Runnable::Portable.reason(),
        "portable package; checked at install"
    );
    assert_eq!(Runnable::Unknown.label(), "at install");
    assert_eq!(Runnable::Unknown.reason(), "format checked at install");
}

#[test]
fn licence_is_the_catalogue_s_or_says_none_is_stated() {
    let mut plugin = entry("plugin");
    assert_eq!(plugin.stated_licence(), None);
    assert_eq!(plugin.licence(), "not stated in the catalogue");
    plugin.license = Some("  ".into());
    assert_eq!(plugin.stated_licence(), None);
    assert_eq!(plugin.licence(), "not stated in the catalogue");
    plugin.license = Some("AGPL-3.0".into());
    assert_eq!(plugin.stated_licence(), Some("AGPL-3.0"));
    assert_eq!(plugin.licence(), "AGPL-3.0");
}

#[test]
fn compare_url_is_for_github_repositories_only() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    let expected = format!("https://github.com/o/r/compare/{old}...{new}");
    for repo in [
        "https://github.com/o/r",
        "https://github.com/o/r/",
        "https://github.com/o/r.git",
    ] {
        assert_eq!(
            compare_url(repo, &old, &new).as_deref(),
            Some(expected.as_str())
        );
    }
    assert_eq!(compare_url("https://gitlab.com/o/r", &old, &new), None);
}

#[test]
fn git_hosts_are_the_default_list_and_its_subdomains() {
    assert_eq!(DEFAULT_GIT_HOSTS.len(), 9);
    assert!(git_host_allowed("https://github.com/o/r"));
    assert!(git_host_allowed("HTTPS://GitLab.com/o/r.git"));
    assert!(git_host_allowed("git@github.com:o/r.git"));
    assert!(git_host_allowed("ssh://git@codeberg.org:22/o/r"));
    assert!(git_host_allowed("https://foo.bitbucket.org/x"));
    assert!(!git_host_allowed("https://evil-unlisted.invalid/o/r"));
    assert!(!git_host_allowed(
        "https://github.com.evil-unlisted.invalid/x"
    ));
    assert!(!git_host_allowed("https://notgithub.com/x"));
    assert!(!git_host_allowed("o/r"));
}

#[test]
fn package_format_tells_portable_python_and_other_trees_apart() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(package_format(root), PackageFormat::Other(vec![]));
    assert_eq!(
        package_format(&root.join("missing")),
        PackageFormat::Other(vec![])
    );

    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join(".git").join("hook.py"), "x\n").unwrap();
    std::fs::write(root.join("plugin.yaml"), "name: x\n").unwrap();
    std::fs::write(root.join("README.md"), "x\n").unwrap();
    std::fs::write(root.join("notes.pyc"), "x\n").unwrap();
    // Python only inside `.git` does not count.
    assert_eq!(
        package_format(root),
        PackageFormat::Other(vec![
            "README.md".into(),
            "notes.pyc".into(),
            "plugin.yaml".into()
        ])
    );

    std::fs::create_dir_all(root.join("src").join("deep")).unwrap();
    std::fs::write(root.join("src").join("deep").join("tool.py"), "x\n").unwrap();
    assert_eq!(package_format(root), PackageFormat::NativePython);

    // Python files without a plugin.yaml are not a native plugin.
    std::fs::remove_file(root.join("plugin.yaml")).unwrap();
    assert_eq!(
        package_format(root),
        PackageFormat::Other(vec!["README.md".into(), "notes.pyc".into(), "src".into()])
    );

    std::fs::write(root.join("plugin.yaml"), "name: x\n").unwrap();
    std::fs::write(root.join("plugin.json"), "{}\n").unwrap();
    assert_eq!(package_format(root), PackageFormat::Portable);

    // A folder named plugin.json is not the manifest.
    std::fs::remove_file(root.join("plugin.json")).unwrap();
    std::fs::create_dir(root.join("plugin.json")).unwrap();
    assert_eq!(package_format(root), PackageFormat::NativePython);
}

#[test]
fn cache_path_is_in_the_home_s_cache_folder() {
    assert_eq!(
        cache_path(Path::new("home")),
        Path::new("home").join("cache").join("plugin-catalog.json")
    );
}

#[test]
fn load_cached_reads_the_cache_without_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    assert_eq!(load_cached(&cache), Ok(None));
    std::fs::write(
        &cache,
        json!({"entries": [entry_json("notes")]}).to_string(),
    )
    .unwrap();
    let loaded = load_cached(&cache).unwrap().unwrap();
    assert_eq!(
        loaded.entries,
        vec![Entry {
            description: "A fixture".into(),
            maintainer: "example".into(),
            ..entry("notes")
        }]
    );
    std::fs::write(&cache, "{").unwrap();
    let error = load_cached(&cache).unwrap_err();
    assert!(
        error.contains("plugin-catalog.json: not a plugin catalogue: "),
        "{error}"
    );
    // A folder where the file should be cannot be read.
    let error = load_cached(dir.path()).unwrap_err();
    assert!(error.starts_with("cannot read "), "{error}");
}

#[test]
fn provenance_records_and_keeps_a_catalogue_subfolder() {
    use crate::plugin_provenance::{load, record_subfolder, replace, replace_subfolder};
    let home = tempfile::tempdir().unwrap();
    let plugins = home.path().join("plugins");
    let plugin = plugins.join("notes");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.json"), "{}\n").unwrap();
    let source = "https://github.com/example/notes";
    let recorded = record_subfolder(
        home.path(),
        &plugin,
        "notes",
        source,
        SHA_A,
        Some("pkg/notes"),
    )
    .unwrap();
    assert_eq!(recorded.subfolder.as_deref(), Some("pkg/notes"));
    assert_eq!(recorded.commit.as_deref(), Some(SHA_A));
    assert_eq!(recorded.git_ref, None);
    assert!(!recorded.local);
    let stored = load(home.path()).unwrap();
    assert_eq!(stored.plugins.values().next(), Some(&recorded));

    let sha_b = "b".repeat(40);
    let fresh = home.path().join("fresh");
    std::fs::create_dir(&fresh).unwrap();
    std::fs::write(fresh.join("plugin.json"), "{\"v\": 2}\n").unwrap();
    let kept = replace_subfolder(home.path(), &fresh, &plugin, &recorded, Some(&sha_b)).unwrap();
    assert_eq!(kept.subfolder.as_deref(), Some("pkg/notes"));
    assert_eq!(kept.commit.as_deref(), Some(sha_b.as_str()));
    std::fs::remove_dir_all(home.path().join("fresh.old")).unwrap();

    // `replace` takes the fresh tree as the repository's root.
    std::fs::create_dir(&fresh).unwrap();
    std::fs::write(fresh.join("plugin.json"), "{\"v\": 3}\n").unwrap();
    let root = replace(home.path(), &fresh, &plugin, &kept, Some(SHA_A)).unwrap();
    assert_eq!(root.subfolder, None);
    assert_eq!(
        load(home.path()).unwrap().plugins.values().next(),
        Some(&root)
    );
}

#[path = "plugin_catalogue_refresh_tests.rs"]
mod refresh;
