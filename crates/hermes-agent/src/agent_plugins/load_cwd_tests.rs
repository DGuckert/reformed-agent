// Working folder tests for loaded packages.
// Split from `load_tests.rs`; included into the same module.

fn with_cwd(cwd: &str) -> Value {
    json!({"type": "stdio", "command": "node", "cwd": cwd})
}

#[test]
fn a_working_folder_in_the_data_folder_is_created() {
    let home = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(json!({"srv": with_cwd("${PLUGIN_DATA}/work")})),
    );
    trusted(home.path(), &root, &["srv"]);
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(warnings.is_empty(), "{warnings:?}");
    let expected = data_dir(home.path(), "demo").join("work");
    assert!(expected.is_dir());
    match &servers[0].server.transport {
        Transport::Stdio { cwd, .. } => assert_eq!(cwd, &expected),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_working_folder_that_cannot_be_used_skips_the_server() {
    let home = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(
            json!({"gone": with_cwd("./missing"), "root": with_cwd("${PLUGIN_ROOT}"), "file": with_cwd("${PLUGIN_DATA}/f")}),
        ),
    );
    trusted(home.path(), &root, &["gone", "root", "file"]);
    let data = data_dir(home.path(), "demo");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("f"), "a file").unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert_eq!(names(&servers), vec![("demo".into(), "root".into())]);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].starts_with(&format!(
            "MCP server 'file' of plugin package 'demo' skipped: cannot create its working folder {}: ",
            data.join("f").display()
        )),
        "{warnings:?}"
    );
    assert!(
        warnings[1].starts_with(&format!(
            "MCP server 'gone' of plugin package 'demo' skipped: its working folder {} cannot be used: ",
            root.join("missing").display()
        )),
        "{warnings:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_working_folder_linked_out_of_the_data_folder_skips_the_server() {
    let home = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(json!({
            "srv": with_cwd("${PLUGIN_DATA}/out"),
            "nested": with_cwd("${PLUGIN_DATA}/out/new"),
        })),
    );
    trusted(home.path(), &root, &["srv", "nested"]);
    let data = data_dir(home.path(), "demo");
    fs::create_dir_all(&data).unwrap();
    std::os::unix::fs::symlink(outside.path(), data.join("out")).unwrap();

    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert!(!outside.path().join("new").exists());
    // O_DIRECTORY with O_NOFOLLOW reports ENOTDIR on Linux and can report
    // ELOOP elsewhere. Both must refuse the server before creating anything.
    assert_eq!(warnings.len(), 2);
    for (warning, name, suffix) in [
        (&warnings[0], "nested", "out/new"),
        (&warnings[1], "srv", "out"),
    ] {
        let prefix = format!("MCP server '{name}' of plugin package 'demo' skipped: ");
        let path = data.join(suffix);
        let path = path.display();
        assert!(warning == &format!("{prefix}its working folder {path} leads outside the plugin and its data folder")
            || warning.starts_with(&format!("{prefix}cannot create its working folder {path}: ")), "{warning}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_inside_the_package_is_refused_before_server_selection() {
    let home = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    trusted(home.path(), &root, &["srv"]);
    std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert!(warnings[0].contains("the plugin folder cannot be read safely"));
}

#[cfg(unix)]
#[test]
fn a_symlinked_plugin_data_root_is_refused_without_creating_external_dirs() {
    let home = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(json!({"srv": with_cwd("${PLUGIN_DATA}/work")})),
    );
    trusted(home.path(), &root, &["srv"]);
    std::os::unix::fs::symlink(outside.path(), home.path().join("plugin-data")).unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("not loaded: cannot create")),
        "{warnings:?}"
    );
}

#[test]
fn references_name_each_variable_a_server_would_read() {
    let stdio = env_of(&[("A", "${SET}"), ("B", "x${SET}"), ("C", "literal")]);
    assert_eq!(
        references(&stdio),
        vec![("A".to_string(), vec!["SET".to_string()])]
    );
    let remote = Transport::StreamableHttp {
        url: "https://h.test/".into(),
        headers: [
            ("Authorization", "Bearer ${TOKEN} ${ALSO} ${TOKEN}"),
            ("X-Plain", "plain ${1X}"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
    };
    assert_eq!(
        references(&remote),
        vec![(
            "Authorization".to_string(),
            vec!["ALSO".to_string(), "TOKEN".to_string()]
        )]
    );
}

#[test]
fn a_package_edited_after_it_is_hashed_reads_as_changed() {
    // The fingerprint taken by the load is the one compared, so the check
    // does not hash the folder a second time.
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    trusted(home.path(), &root, &["srv"]);
    let record = plugin_provenance::load(home.path());
    let package = super::super::load(&root, &data_dir(home.path(), "demo")).unwrap();
    let state = |found: &str| {
        plugin_provenance::check_hashed(&record, &root, "demo", || Some(found.to_string())).state
    };
    assert_eq!(state(&package.fingerprint), PluginState::Verified);
    assert_eq!(state("0"), PluginState::Changed);
}
