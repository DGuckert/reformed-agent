use super::*;
use crate::agent_plugins::{MCP_SCHEMA_V1, PLUGIN_SCHEMA_V1};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn install(home: &Path, folder: &str, servers: Option<Value>) -> PathBuf {
    let root = home.join("plugins").join(folder);
    fs::create_dir_all(&root).unwrap();
    let manifest = json!({"$schema": PLUGIN_SCHEMA_V1, "name": folder});
    fs::write(root.join("plugin.json"), manifest.to_string()).unwrap();
    if let Some(servers) = servers {
        let mcp = json!({"$schema": MCP_SCHEMA_V1, "mcpServers": servers});
        fs::write(root.join("mcp.json"), mcp.to_string()).unwrap();
    }
    root
}

fn node() -> Value {
    json!({"type": "stdio", "command": "node"})
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// The MCP client's tool-name form, in short: `-` becomes `_`.
fn same(name: &str) -> String {
    name.trim().replace('-', "_")
}

fn enabled(home: &Path, config: &[&str], strict: bool) -> (Vec<EnabledServer>, Vec<String>) {
    let config: Vec<String> = config.iter().map(|name| name.to_string()).collect();
    enabled_servers_with(home, &config, &same, &no_env, strict)
}

fn names(servers: &[EnabledServer]) -> Vec<(String, String)> {
    servers
        .iter()
        .map(|s| (s.plugin.clone(), s.server.name.clone()))
        .collect()
}

fn not_started(plugin: &str, server: &str) -> String {
    format!("Plugin '{plugin}' server '{server}' not started: review it, then run 'reformed plugins trust {plugin} {server}'.")
}

fn record(home: &Path, root: &Path, commit: &str) {
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    plugin_provenance::record(
        home,
        root,
        &name,
        Some("https://github.com/example/demo.git"),
        Some(commit),
        None,
        false,
    )
    .unwrap();
}

/// Record the package at `root` at `COMMIT_A` and trust each of `servers`.
fn trusted(home: &Path, root: &Path, servers: &[&str]) {
    record(home, root, COMMIT_A);
    let plugin = root.file_name().unwrap().to_string_lossy();
    for server in servers {
        trust::grant(home, &plugin, server, COMMIT_A).unwrap();
    }
}

#[test]
fn nothing_installed_loads_nothing() {
    let home = TempDir::new().unwrap();
    assert_eq!(
        enabled_servers(home.path(), &[], &same),
        (Vec::new(), Vec::new())
    );
    fs::create_dir_all(home.path().join("plugins").join("native")).unwrap();
    fs::write(
        home.path()
            .join("plugins")
            .join("native")
            .join("plugin.yaml"),
        "name: native\n",
    )
    .unwrap();
    fs::write(home.path().join("plugins").join("loose.json"), "{}").unwrap();
    assert_eq!(enabled(home.path(), &[], false), (Vec::new(), Vec::new()));
}

#[test]
fn an_untrusted_server_is_not_started_and_nothing_of_it_is_resolved() {
    let home = TempDir::new().unwrap();
    let remote = json!({"type": "streamable-http", "url": "https://h.test/",
        "headers": {"Authorization": "Bearer ${DEMO_UNSET}"}});
    install(
        home.path(),
        "demo",
        Some(json!({"api": remote, "srv": node()})),
    );
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(
        warnings,
        vec![not_started("demo", "api"), not_started("demo", "srv")]
    );
    assert!(!data_dir(home.path(), "demo").exists());
}

#[test]
fn a_trusted_server_starts_with_its_data_folder() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    trusted(home.path(), &root, &["srv"]);
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(names(&servers), vec![("demo".into(), "srv".into())]);
    assert!(data_dir(home.path(), "demo").is_dir());
}

#[test]
fn disabled_packages_are_skipped_silently() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    fs::write(root.join(".disabled"), "").unwrap();
    assert_eq!(enabled(home.path(), &[], false), (Vec::new(), Vec::new()));
    assert!(!data_dir(home.path(), "demo").exists());
}

#[test]
fn unverified_packages_load_only_when_not_strict() {
    let home = TempDir::new().unwrap();
    install(home.path(), "demo", Some(json!({"srv": node()})));
    let (servers, warnings) = enabled(home.path(), &[], true);
    assert!(servers.is_empty());
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].starts_with("Plugin package 'demo' not loaded: unrecorded; not verified"),
        "{warnings:?}"
    );
}

#[test]
fn a_changed_package_never_loads() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    record(home.path(), &root, COMMIT_A);
    fs::write(root.join("extra.txt"), "edited").unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert!(
        warnings[0].starts_with("Plugin package 'demo' not loaded: changed"),
        "{warnings:?}"
    );
}

#[test]
fn an_invalid_package_is_reported() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", None);
    fs::write(root.join("plugin.json"), "{}").unwrap();
    assert_eq!(
        enabled(home.path(), &[], false).1,
        vec!["Plugin package 'demo' not loaded: plugin.json declares an unsupported or missing Agent Plugins schema".to_string()]
    );
}

#[test]
fn diagnostics_become_warnings_and_skills_only_packages_load_quietly() {
    let home = TempDir::new().unwrap();
    install(
        home.path(),
        "demo",
        Some(json!({"bad": {"type": "sse", "url": "https://h.test/"}})),
    );
    install(home.path(), "skills-only", None);
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(
        warnings,
        vec!["Plugin package 'demo': mcp:bad: portable sse transport is not supported".to_string()]
    );
    assert!(!data_dir(home.path(), "skills-only").exists());
    assert!(!data_dir(home.path(), "demo").exists());
}

#[test]
fn a_data_folder_that_cannot_be_made_skips_the_package() {
    let home = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(json!({"one": node(), "two": node()})),
    );
    trusted(home.path(), &root, &["one", "two"]);
    fs::write(home.path().join("plugin-data"), "a file").unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with(&format!(
            "Plugin package 'demo' not loaded: cannot create {}: ",
            data_dir(home.path(), "demo").display()
        )),
        "{warnings:?}"
    );
}

#[test]
fn config_servers_win_then_the_first_trusted_package_by_folder_name() {
    let home = TempDir::new().unwrap();
    let b = install(
        home.path(),
        "b-pkg",
        Some(json!({"my-shared": node(), "mine": node(), "free": node()})),
    );
    let a = install(
        home.path(),
        "a-pkg",
        Some(json!({"my_shared": node(), "my_taken": node(), "free": node()})),
    );
    trusted(home.path(), &a, &["my_shared", "my_taken"]);
    trusted(home.path(), &b, &["my-shared", "mine", "free"]);
    let (servers, warnings) = enabled(home.path(), &[" my-taken "], false);
    // Names clash in the client's form; an untrusted server claims none.
    assert_eq!(
        names(&servers),
        vec![
            ("a-pkg".into(), "my_shared".into()),
            ("b-pkg".into(), "free".into()),
            ("b-pkg".into(), "mine".into()),
        ]
    );
    assert_eq!(
        warnings,
        vec![
            not_started("a-pkg", "free"),
            "MCP server 'my_taken' of plugin package 'a-pkg' skipped: config.yaml has a server of that name, which wins; the package's costs, spend limit and trust request are not applied to it".to_string(),
            "MCP server 'my-shared' of plugin package 'b-pkg' skipped: plugin package 'a-pkg' already provides it".to_string(),
        ]
    );
}

#[test]
fn a_header_variable_that_is_not_set_skips_the_server() {
    let home = TempDir::new().unwrap();
    let remote = json!({"type": "streamable-http", "url": "https://h.test/",
        "headers": {"Authorization": "Bearer ${DEMO_TOKEN}", "X-Other": "${DEMO_OTHER}"}});
    let root = install(home.path(), "demo", Some(json!({"api": remote})));
    trusted(home.path(), &root, &["api"]);
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(
        warnings,
        vec!["MCP server 'api' of plugin package 'demo' skipped: header variables not set: DEMO_OTHER, DEMO_TOKEN".to_string()]
    );
    let lookup = |name: &str| Some(format!("value-of-{name}"));
    let (servers, warnings) = enabled_servers_with(home.path(), &[], &same, &lookup, false);
    assert!(warnings.is_empty());
    match &servers[0].server.transport {
        Transport::StreamableHttp { headers, .. } => {
            assert_eq!(headers["Authorization"], "Bearer value-of-DEMO_TOKEN");
            assert_eq!(headers["X-Other"], "value-of-DEMO_OTHER");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_trust_grant_is_bound_to_the_recorded_commit() {
    let home = TempDir::new().unwrap();
    let root = install(
        home.path(),
        "demo",
        Some(json!({"srv": node(), "other": node()})),
    );
    record(home.path(), &root, COMMIT_A);
    trust::grant(home.path(), "demo", "srv", COMMIT_A).unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert_eq!(warnings, vec![not_started("demo", "other")]);
    assert_eq!(names(&servers), vec![("demo".into(), "srv".into())]);
    // An update records another commit: the grant no longer holds.
    record(home.path(), &root, COMMIT_B);
    let (servers, _) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
}

#[test]
fn a_grant_needs_a_verified_plugin() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    plugin_provenance::record(home.path(), &root, "demo", None, Some(COMMIT_A), None, true)
        .unwrap();
    trust::grant(home.path(), "demo", "srv", COMMIT_A).unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(warnings, vec![not_started("demo", "srv")]);
}

#[test]
fn unreadable_grants_start_no_server() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", Some(json!({"srv": node()})));
    record(home.path(), &root, COMMIT_A);
    fs::write(home.path().join(trust::TRUST_FILE), "{").unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert!(
        warnings[0].starts_with(
            "Plugin trust grants not read, so no package server starts: cannot parse "
        ),
        "{warnings:?}"
    );
    assert_eq!(warnings[1], not_started("demo", "srv"));
}

fn env_of(env: &[(&str, &str)]) -> Transport {
    Transport::Stdio {
        command: "node".into(),
        args: Vec::new(),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        cwd: PathBuf::new(),
    }
}

#[test]
fn env_references_resolve_only_when_whole() {
    let lookup = |name: &str| match name {
        "SET" => Some("value".to_string()),
        "_lower1" => Some("low".to_string()),
        "EMPTY" => Some(String::new()),
        _ => None,
    };
    let mut transport = env_of(&[
        ("A", "${SET}"),
        ("B", "${UNSET}"),
        ("C", "${EMPTY}"),
        ("D", "${_lower1}"),
        ("E", "x${SET}"),
        ("F", "${1BAD}"),
        ("G", "${A-B}"),
        ("H", "$SET"),
        ("I", "${}"),
        ("J", "literal"),
    ]);
    assert_eq!(
        resolve(&mut transport, &lookup).unwrap(),
        vec!["A".to_string(), "D".to_string()]
    );
    assert_eq!(
        transport,
        env_of(&[
            ("A", "value"),
            ("D", "low"),
            ("E", "x${SET}"),
            ("F", "${1BAD}"),
            ("G", "${A-B}"),
            ("H", "$SET"),
            ("I", "${}"),
            ("J", "literal"),
        ])
    );
}

#[test]
fn header_references_resolve_anywhere_in_the_value() {
    let lookup = |name: &str| match name {
        "TOKEN" => Some("t0k".to_string()),
        "EMPTY" => Some(String::new()),
        _ => None,
    };
    let headers = |pairs: &[(&str, &str)]| Transport::StreamableHttp {
        url: "https://h.test/".into(),
        headers: pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let mut transport = headers(&[
        ("A", "Bearer ${TOKEN}"),
        ("B", "${TOKEN}-${TOKEN}"),
        ("C", "${not closed"),
        ("D", "${1X} and ${TOKEN}"),
        ("E", "plain"),
    ]);
    assert_eq!(
        resolve(&mut transport, &lookup).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        transport,
        headers(&[
            ("A", "Bearer t0k"),
            ("B", "t0k-t0k"),
            ("C", "${not closed"),
            ("D", "${1X} and t0k"),
            ("E", "plain"),
        ])
    );
    let mut missing = headers(&[("A", "${UNSET} ${EMPTY} ${TOKEN}")]);
    assert_eq!(resolve(&mut missing, &lookup).unwrap_err(), "EMPTY, UNSET");
    assert!(variable_name("_a1"));
    assert!(!variable_name(""));
    assert!(!variable_name("1a"));
    assert!(!variable_name("a-b"));
}

#[test]
fn whole_references_that_resolve_are_passed_through() {
    let home = TempDir::new().unwrap();
    let server = json!({"type": "stdio", "command": "node", "env": {
        "DEMO_API_KEY": "${DEMO_API_KEY}",
        "LITERAL_TOKEN": "written-in",
        "MISSING_KEY": "${DEMO_MISSING}",
    }});
    let root = install(home.path(), "demo", Some(json!({"srv": server})));
    trusted(home.path(), &root, &["srv"]);
    let lookup = |name: &str| (name == "DEMO_API_KEY").then(|| "secret".to_string());
    let (servers, warnings) = enabled_servers_with(home.path(), &[], &same, &lookup, false);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(servers[0].pass_env, vec!["DEMO_API_KEY".to_string()]);
    match &servers[0].server.transport {
        Transport::Stdio { env, .. } => {
            assert_eq!(env["DEMO_API_KEY"], "secret");
            assert_eq!(env["LITERAL_TOKEN"], "written-in");
            assert!(!env.contains_key("MISSING_KEY"));
        }
        other => panic!("{other:?}"),
    }
}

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
        Some(json!({"srv": with_cwd("${PLUGIN_DATA}/out")})),
    );
    trusted(home.path(), &root, &["srv"]);
    let data = data_dir(home.path(), "demo");
    fs::create_dir_all(&data).unwrap();
    std::os::unix::fs::symlink(outside.path(), data.join("out")).unwrap();
    let (servers, warnings) = enabled(home.path(), &[], false);
    assert!(servers.is_empty());
    assert_eq!(
        warnings,
        vec![format!(
            "MCP server 'srv' of plugin package 'demo' skipped: its working folder {} leads outside the plugin and its data folder",
            data.join("out").display()
        )]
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
