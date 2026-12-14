use super::*;
use hermes_agent::agent_plugins::{MCP_SCHEMA_V1, PLUGIN_SCHEMA_V1};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

const COMMIT: &str = "abcdefabcdef0123456789abcdef0123456789ab";

fn install(home: &Path, folder: &str, extra: Value, servers: Option<Value>) -> PathBuf {
    let root = home.join("plugins").join(folder);
    fs::create_dir_all(&root).unwrap();
    let mut manifest = json!({"$schema": PLUGIN_SCHEMA_V1, "name": folder});
    for (key, value) in extra.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    fs::write(root.join("plugin.json"), manifest.to_string()).unwrap();
    if let Some(servers) = servers {
        let mcp = json!({"$schema": MCP_SCHEMA_V1, "mcpServers": servers});
        fs::write(root.join("mcp.json"), mcp.to_string()).unwrap();
    }
    root
}

fn record(home: &Path, root: &Path, commit: Option<&str>) {
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    hermes_agent::plugin_provenance::record(
        home,
        root,
        &name,
        Some("https://github.com/example/demo.git"),
        commit,
        None,
        false,
    )
    .unwrap();
}

/// Record the package at `root` at `COMMIT` and trust each of `servers`.
fn trust_all(home: &Path, root: &Path, servers: &[&str]) {
    record(home, root, Some(COMMIT));
    let plugin = root.file_name().unwrap().to_string_lossy();
    for server in servers {
        hermes_agent::agent_plugins::trust::grant(home, &plugin, server, COMMIT).unwrap();
    }
}

fn renders() -> Value {
    json!({"extensions": {"com.nousresearch.hermes": {"servers": {"renders": {
        "trust": "untrusted",
        "timeout": 1.5,
        "costs": {"draw": 20, "animate": {"credits": [5, 20], "note": "per clip"}},
        "spend_limit": 30,
        "app": {"name": "renderer"},
    }}}}})
}

fn renders_servers() -> Value {
    json!({
        "renders": {"type": "stdio", "command": "npx", "args": ["-y", "renderer"], "env": {"MODE": "fast"}},
        "web": {"type": "streamable-http", "url": "https://h.test/mcp", "headers": {"X-Key": "literal"}},
    })
}

#[test]
fn trusted_package_servers_become_mcp_configs_with_their_policy() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", renders(), Some(renders_servers()));
    trust_all(home.path(), &root, &["renders", "web"]);
    let (configs, warnings) = enabled_package_servers(home.path(), &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(configs.len(), 2);
    let (name, stdio) = &configs[0];
    assert_eq!(name, "renders");
    assert_eq!(stdio.cwd.as_deref(), Some(root.as_path()));
    assert!(stdio.pass_env.is_empty());
    assert_eq!(stdio.command.as_deref(), Some("npx"));
    assert_eq!(stdio.args, vec!["-y".to_string(), "renderer".to_string()]);
    assert_eq!(stdio.env["MODE"], "fast");
    assert!(stdio.env.contains_key("PLUGIN_ROOT"));
    assert!(stdio.env.contains_key("PLUGIN_DATA"));
    // It asks for approval on every call, which a grant does not lift.
    assert!(stdio.untrusted);
    assert_eq!(stdio.timeout, Some(2));
    let budget = stdio.spend_budget.as_ref().unwrap();
    assert_eq!(budget.check("renders", "draw").unwrap(), 20.0);
    assert_eq!(budget.check("renders", "animate").unwrap(), 20.0);
    budget.add(20.0);
    assert!(budget.check("renders", "draw").is_err());
    let (name, http) = &configs[1];
    assert_eq!(name, "web");
    assert_eq!(http.url.as_deref(), Some("https://h.test/mcp"));
    assert_eq!(http.headers["X-Key"], "literal");
    assert_eq!(http.modern_http, Some(true));
    assert!(!http.untrusted);
    assert_eq!(http.timeout, None);
    assert!(http.spend_budget.is_none());
}

#[test]
fn only_granted_servers_start_and_config_names_win_as_the_client_reads_them() {
    let home = TempDir::new().unwrap();
    let mut servers = renders_servers();
    servers["other"] = json!({"type": "stdio", "command": "node"});
    servers["my-srv"] = json!({"type": "stdio", "command": "node"});
    let root = install(home.path(), "demo", renders(), Some(servers));
    trust_all(home.path(), &root, &["renders", "web", "my-srv"]);
    let started = |config: &str| {
        let (configs, warnings) = enabled_package_servers(home.path(), &[config.to_string()]);
        let names: Vec<String> = configs.into_iter().map(|(name, _)| name).collect();
        (names, warnings)
    };
    let (names, warnings) = started(" web ");
    assert_eq!(names, vec!["my-srv".to_string(), "renders".to_string()]);
    assert_eq!(
        warnings,
        vec![
            "Plugin 'demo' server 'other' not started: review it, then run 'reformed plugins trust demo other'.".to_string(),
            "MCP server 'web' of plugin package 'demo' skipped: config.yaml has a server of that name, which wins; the package's costs, spend limit and trust request are not applied to it".to_string(),
        ]
    );
    // `my.srv` and `my-srv` are both `my_srv` to the client; `we-b` is not `web`.
    assert_eq!(
        started("my.srv").0,
        vec!["renders".to_string(), "web".to_string()]
    );
    assert_eq!(started("we-b").0.len(), 3);
}

#[test]
fn costs_without_any_amount_set_no_budget() {
    let home = TempDir::new().unwrap();
    let extra = json!({"extensions": {"com.nousresearch.hermes": {"servers": {"srv": {"costs": {"free": 0}, "spend_limit": 5}}}}});
    let root = install(
        home.path(),
        "demo",
        extra,
        Some(json!({"srv": {"type": "stdio", "command": "node"}})),
    );
    trust_all(home.path(), &root, &["srv"]);
    let (configs, _) = enabled_package_servers(home.path(), &[]);
    assert!(configs[0].1.spend_budget.is_none());
}

const APPROVAL: &str = "    The package asks for approval on every call to it (`trust: untrusted`): each call is refused where none can be given, even once you trust it.";

#[test]
fn enable_report_describes_each_server_without_env_values() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "demo", renders(), Some(renders_servers()));
    fs::create_dir_all(root.join("skills").join("one")).unwrap();
    fs::write(root.join("skills").join("one").join("SKILL.md"), "---\n").unwrap();
    let mut mcp: Value =
        serde_json::from_str(&fs::read_to_string(root.join("mcp.json")).unwrap()).unwrap();
    mcp["mcpServers"]["old"] = json!({"type": "sse", "url": "https://h.test/sse"});
    fs::write(root.join("mcp.json"), mcp.to_string()).unwrap();
    let lines = enabled_package_report(home.path(), &root);
    let fetch = "    \u{26a0} `npx` can download code each time the server starts, so what runs can differ from what you reviewed";
    assert_eq!(
        lines,
        vec![
            "Plugin package 'demo': 2 MCP server(s), 1 skill(s).".to_string(),
            "  Skills from packages are not loaded yet.".into(),
            "  MCP server 'renders' (stdio, Not trusted): npx -y renderer".into(),
            "    env (names only): MODE, PLUGIN_DATA, PLUGIN_ROOT".into(),
            fetch.into(),
            "    costs: animate 5-20 credits (per clip); draw 20 credits".into(),
            "    spend limit: 30 credits".into(),
            "    timeout: 2s".into(),
            "    It declares app, requires or liveness checks, which Reformed Agent does not run."
                .into(),
            APPROVAL.into(),
            "    Not started until you review it and run `reformed plugins trust demo renders`."
                .into(),
            "  MCP server 'web' (streamable-http, Not trusted): https://h.test/mcp".into(),
            "    headers (names only): X-Key".into(),
            "    spend limit: none".into(),
            "    timeout: default".into(),
            "    Not started until you review it and run `reformed plugins trust demo web`.".into(),
            "  note: mcp:old: portable sse transport is not supported".into(),
        ]
    );
    assert!(!lines.iter().any(|line| line.contains("fast")));
}

#[test]
fn enable_report_for_skills_only_invalid_and_native_plugins() {
    let home = TempDir::new().unwrap();
    let root = install(home.path(), "skills", json!({"version": "2.0"}), None);
    assert_eq!(
        enabled_package_report(home.path(), &root),
        vec![
            "Plugin package 'skills' v2.0: 0 MCP server(s), 0 skill(s).".to_string(),
            "  Skills from packages are not loaded yet.".into(),
        ]
    );
    let bad = install(home.path(), "bad", json!({"$schema": "x"}), None);
    assert_eq!(
        enabled_package_report(home.path(), &bad),
        vec!["Plugin package 'bad' is not valid and will not load: plugin.json declares an unsupported or missing Agent Plugins schema".to_string()]
    );
    let native = home.path().join("plugins").join("native");
    fs::create_dir_all(&native).unwrap();
    fs::write(native.join("plugin.yaml"), "name: native\n").unwrap();
    assert!(enabled_package_report(home.path(), &native).is_empty());
    // The CLI hook prints the same report for the marker's folder.
    print_enabled_package(&native.join(".disabled"));
}

#[test]
fn list_rows_show_user_packages_as_portable_packages() {
    let home = TempDir::new().unwrap();
    let demo = install(
        home.path(),
        "demo",
        json!({"version": "1.0", "description": "Demo"}),
        None,
    );
    let bad = install(home.path(), "bad", json!({"$schema": "x"}), None);
    fs::write(bad.join(".disabled"), "").unwrap();
    let both = install(home.path(), "both", json!({}), None);
    fs::write(both.join("plugin.yaml"), "name: both\n").unwrap();
    let loose = home.path().join("plugins").join("loose");
    fs::write(&loose, "x").unwrap();
    let entries = vec![bad.clone(), both, demo.clone(), loose];
    let listings: Vec<Listing> = vec![
        (
            home.path().join("plugins"),
            PluginSurfaceSource::User,
            (entries.clone(), None),
        ),
        (
            home.path().join("project"),
            PluginSurfaceSource::Project,
            (entries, None),
        ),
    ];
    let record = hermes_agent::plugin_provenance::load(home.path());
    let rows = package_surface_rows(&record, &listings);
    let summary: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.name.as_str(),
                row.version.as_str(),
                row.description.as_str(),
                row.kind.as_deref(),
                row.source,
                row.path.clone(),
                row.enabled,
                row.provenance.state.label(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "bad",
                "",
                "not valid: plugin.json declares an unsupported or missing Agent Plugins schema",
                Some("portable package"),
                PluginSurfaceSource::User,
                Some(bad),
                false,
                "unrecorded",
            ),
            (
                "demo",
                "1.0",
                "Demo",
                Some("portable package"),
                PluginSurfaceSource::User,
                Some(demo),
                true,
                "unrecorded",
            ),
        ]
    );
    let table = render_plugin_surface_table(&rows);
    assert!(
        table.contains("  • demo v1.0 [enabled; source=user, kind=portable package; path="),
        "{table}"
    );
}

fn trust(home: &Path, grant: bool, plugin: &str, server: &str) -> Result<Vec<String>, String> {
    package_trust_lines(home, grant, Some(plugin.into()), Some(server.into())).map_err(
        |e| match e {
            hermes_core::AgentError::Config(why) => why,
            other => panic!("{other:?}"),
        },
    )
}

#[test]
fn trust_refuses_what_cannot_be_tied_to_a_reviewed_commit() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    assert_eq!(
        package_trust_lines(h, true, Some("demo".into()), None)
            .unwrap_err()
            .to_string(),
        "Configuration error: Usage: reformed plugins trust <plugin> <server>"
    );
    assert_eq!(
        package_trust_lines(h, false, None, None)
            .unwrap_err()
            .to_string(),
        "Configuration error: Usage: reformed plugins untrust <plugin> <server>"
    );
    let missing = "No plugin package 'demo' is installed.";
    assert_eq!(trust(h, true, "demo", "renders").unwrap_err(), missing);
    assert_eq!(
        trust(h, true, "../demo", "renders").unwrap_err(),
        "No plugin package '../demo' is installed."
    );
    let root = install(h, "demo", renders(), Some(renders_servers()));
    fs::write(root.join(".disabled"), "").unwrap();
    assert_eq!(
        trust(h, true, "demo", "renders").unwrap_err(),
        "Plugin package 'demo' is disabled; run `reformed plugins enable demo` first."
    );
    fs::remove_file(root.join(".disabled")).unwrap();
    assert_eq!(
        trust(h, true, "demo", "ghost").unwrap_err(),
        "Plugin package 'demo' has no MCP server 'ghost' that can start."
    );
    assert!(trust(h, true, "demo", "renders")
        .unwrap_err()
        .starts_with("Plugin package 'demo' cannot be trusted until it is verified: unrecorded"));
    record(h, &root, None);
    assert_eq!(
        trust(h, true, "demo", "renders").unwrap_err(),
        "Plugin package 'demo' has no recorded commit, so a grant could not be tied to the version you reviewed; reinstall it from its source."
    );
    let bad = install(h, "bad", json!({"$schema": "x"}), None);
    assert!(bad.is_dir());
    assert_eq!(
        trust(h, true, "bad", "srv").unwrap_err(),
        "Plugin package 'bad' is not valid: plugin.json declares an unsupported or missing Agent Plugins schema"
    );
    assert!(!h.join("plugin-trust.json").exists());
}

#[test]
fn trust_shows_what_it_grants_and_untrust_removes_it() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    let root = install(h, "demo", renders(), Some(renders_servers()));
    record(h, &root, Some(COMMIT));
    let lines = trust(h, true, "demo", "renders").unwrap();
    assert_eq!(
        lines[0],
        "Trusting MCP server 'renders' of plugin package 'demo':"
    );
    assert_eq!(
        lines[1],
        "  MCP server 'renders' (stdio, Not trusted): npx -y renderer"
    );
    assert!(
        lines.contains(&"    costs: animate 5-20 credits (per clip); draw 20 credits".to_string())
    );
    assert!(lines.contains(&"    spend limit: 30 credits".to_string()));
    assert!(lines
        .iter()
        .any(|line| line.contains("`npx` can download code")));
    assert_eq!(lines[lines.len() - 2], APPROVAL);
    assert_eq!(
        lines[lines.len() - 1],
        "Trusted at commit abcdefabcdef: it starts from the next session. An update to the plugin drops this grant; `reformed plugins untrust demo renders` removes it. Edits made after a session starts take effect only in a new session and are not checked until then."
    );
    let grants = hermes_agent::agent_plugins::trust::load_grants(h).unwrap();
    assert!(hermes_agent::agent_plugins::trust::is_granted(
        &grants,
        "demo",
        "renders",
        Some(COMMIT)
    ));

    // Trusting it again shows it trusted already.
    let lines = trust(h, true, "demo", "renders").unwrap();
    assert_eq!(
        lines[1],
        "  MCP server 'renders' (stdio, Trusted): npx -y renderer"
    );

    // A server the package does not ask to gate has no approval warning.
    let lines = trust(h, true, "demo", "web").unwrap();
    assert!(!lines.iter().any(|line| line.contains("asks for approval")));

    assert_eq!(
        trust(h, false, "demo", "renders").unwrap(),
        vec!["Removed trust in MCP server 'renders' of plugin package 'demo'; it does not start from the next session.".to_string()]
    );
    assert_eq!(
        trust(h, false, "demo", "renders").unwrap(),
        vec!["MCP server 'renders' of plugin package 'demo' was not trusted.".to_string()]
    );
    fs::write(h.join("plugin-trust.json"), "{").unwrap();
    assert!(trust(h, false, "demo", "web")
        .unwrap_err()
        .starts_with("cannot parse "));
    assert!(trust(h, true, "demo", "web")
        .unwrap_err()
        .starts_with("cannot parse "));
}

#[test]
fn a_forwarded_variable_is_passed_even_with_a_secret_name() {
    let home = TempDir::new().unwrap();
    let server = json!({"type": "stdio", "command": "node", "cwd": "${PLUGIN_DATA}", "env": {
        "PKG_DEMO_API_KEY": "${RA_PACKAGES_TEST_API_KEY}",
        "PKG_LITERAL_TOKEN": "written-in",
    }});
    let root = install(home.path(), "demo", json!({}), Some(json!({"srv": server})));
    trust_all(home.path(), &root, &["srv"]);
    std::env::set_var("RA_PACKAGES_TEST_API_KEY", "from-the-shell");
    let (configs, warnings) = enabled_package_servers(home.path(), &[]);
    std::env::remove_var("RA_PACKAGES_TEST_API_KEY");
    assert!(warnings.is_empty(), "{warnings:?}");
    let config = &configs[0].1;
    assert_eq!(config.pass_env, vec!["PKG_DEMO_API_KEY".to_string()]);
    assert_eq!(config.env["PKG_DEMO_API_KEY"], "from-the-shell");
    assert_eq!(config.env["PKG_LITERAL_TOKEN"], "written-in");
    assert_eq!(
        config.cwd.as_deref(),
        Some(hermes_agent::agent_plugins::data_dir(home.path(), "demo").as_path())
    );
}

#[path = "packages_trust_tests.rs"]
mod trust_tests;
