// Runnable, licence, package format and cache tests, split from
// `plugin_catalogue_tests.rs`; included into the same module.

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
    let git_host_allowed = |url| git_host_allowed_with(url, "");
    assert!(git_host_allowed_with(
        "https://git.example.test/o/r",
        " , git.example.test "
    ));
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
    // Invalid JSON or missing required "name" is rejected, not portable.
    std::fs::write(root.join("plugin.json"), "{bad json\n").unwrap();
    assert!(matches!(
        package_format(root),
        PackageFormat::InvalidManifest(msg) if msg.contains("not valid JSON")
    ));
    std::fs::write(root.join("plugin.json"), "{}\n").unwrap();
    assert!(matches!(
        package_format(root),
        PackageFormat::InvalidManifest(msg) if msg.contains("non-empty \"name\"")
    ));
    std::fs::write(root.join("plugin.json"), "{\"name\": \"demo\"}\n").unwrap();
    assert!(matches!(
        package_format(root),
        PackageFormat::InvalidManifest(_)
    ));
    let manifest = serde_json::json!({"$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name":"demo"});
    for key in ["version", "keywords", "author", "extensions"] {
        let mut invalid = manifest.clone();
        invalid[key] = serde_json::json!(42);
        std::fs::write(root.join("plugin.json"), invalid.to_string()).unwrap();
        assert!(matches!(
            package_format(root),
            PackageFormat::InvalidManifest(_)
        ));
    }
    std::fs::write(root.join("plugin.json"), manifest.to_string()).unwrap();
    assert_eq!(package_format(root), PackageFormat::Portable);

    // A folder named plugin.json is not the manifest.
    std::fs::remove_file(root.join("plugin.json")).unwrap();
    std::fs::create_dir(root.join("plugin.json")).unwrap();
    assert_eq!(package_format(root), PackageFormat::NativePython);
}

#[test]
fn parse_rejects_conflicting_duplicate_names_and_deduplicates_identical_ones() {
    let sha_b = "b".repeat(40);
    let mut conflict = entry_json("dup");
    conflict["sha"] = json!(sha_b);
    let body = json!({
        "entries": [
            entry_json("dup"),
            conflict,
            entry_json("same"),
            entry_json("same"),
        ]
    })
    .to_string();
    let parsed = Catalogue::parse(&body).unwrap();
    assert_eq!(parsed.find("dup"), None);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].name, "same");
    assert_eq!(parsed.skipped, 2);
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
