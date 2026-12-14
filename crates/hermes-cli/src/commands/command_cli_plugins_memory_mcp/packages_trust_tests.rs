//! The enable report's trust and variable detail, the folder a grant names,
//! and how `reformed plugins` routes `trust` and `untrust`.

use super::*;
use hermes_agent::agent_plugins::trust::load_grants;

#[test]
fn report_shows_trust_variables_dropped_secrets_and_the_timeout_cap() {
    let home = TempDir::new().unwrap();
    let policy = json!({"extensions": {"com.nousresearch.hermes": {"servers": {
        "srv": {"timeout": 1000},
        "api": {"timeout": 900},
    }}}});
    let servers = json!({
        "srv": {"type": "stdio", "command": "node", "env": {
            "API_TOKEN": "literal",
            "FWD_API_KEY": "${DEMO_KEY}",
            "MODE": "x",
        }},
        "api": {"type": "streamable-http", "url": "https://h.test/mcp", "headers": {
            "Authorization": "Bearer ${TOKEN} ${ALSO}",
            "X-Api-Token": "literal",
        }},
    });
    let root = install(home.path(), "demo", policy, Some(servers));
    trust_all(home.path(), &root, &["srv"]);
    assert_eq!(
        enabled_package_report(home.path(), &root),
        vec![
            "Plugin package 'demo': 2 MCP server(s), 0 skill(s).".to_string(),
            "  Skills from packages are not loaded yet.".into(),
            "  MCP server 'api' (streamable-http, Not trusted): https://h.test/mcp".into(),
            "    headers (names only): Authorization <- ${ALSO} ${TOKEN}, X-Api-Token".into(),
            "    spend limit: none".into(),
            "    timeout: 900s".into(),
            "    Not started until you review it and run `reformed plugins trust demo api`.".into(),
            "  MCP server 'srv' (stdio, Trusted): node".into(),
            "    env (names only): API_TOKEN (dropped at start), FWD_API_KEY <- ${DEMO_KEY}, MODE, PLUGIN_DATA, PLUGIN_ROOT".into(),
            "    spend limit: none".into(),
            "    timeout: 900s (the package asks for 1000s; 900s is the most allowed)".into(),
        ]
    );
}

#[test]
fn a_grant_names_the_installed_folder_whatever_case_is_typed() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    let root = install(h, "demo", renders(), Some(renders_servers()));
    record(h, &root, Some(COMMIT));
    trust(h, true, "Demo", "web").unwrap();
    assert_eq!(
        trust(h, false, "DEMO", "web").unwrap(),
        vec!["Removed trust in MCP server 'web' of plugin package 'demo'; it does not start from the next session.".to_string()]
    );
    trust(h, true, "Demo", "web").unwrap();
    // Where the file system tells case apart, an exact match wins.
    let upper = h.join("plugins").join("DEMO");
    if !upper.exists() && fs::create_dir(&upper).is_ok() {
        trust(h, true, "demo", "renders").unwrap();
    }
    let grants = load_grants(h).unwrap();
    assert!(
        grants.iter().all(|grant| grant.plugin == "demo"),
        "{grants:?}"
    );
    assert!(grants.iter().any(|grant| grant.server == "web"));
}

#[test]
fn a_path_to_an_installed_package_is_not_a_plugin_name() {
    let home = TempDir::new().unwrap();
    let h = home.path();
    install(h, "demo", renders(), Some(renders_servers()));
    assert_eq!(
        trust(h, true, "../plugins/demo", "web").unwrap_err(),
        "No plugin package '../plugins/demo' is installed."
    );
}

#[tokio::test]
async fn the_plugins_command_routes_trust_and_untrust_and_refuses_a_stray_server() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_HOME"]);
    let home = TempDir::new().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    let run = |action: &str, server: Option<&str>| {
        handle_cli_plugins_command(
            Some(action.into()),
            Some("demo".into()),
            server.map(str::to_owned),
            None,
            false,
            false,
        )
    };
    // Untrusting a server never trusted succeeds; trusting needs the package.
    run("untrust", Some("srv")).await.unwrap();
    assert_eq!(
        run("trust", Some("srv")).await.unwrap_err().to_string(),
        "Configuration error: No plugin package 'demo' is installed."
    );
    assert_eq!(
        run("enable", Some("srv")).await.unwrap_err().to_string(),
        "Configuration error: Only `reformed plugins trust|untrust <plugin> <server>` takes a server name."
    );
    run("no-such-action", None).await.unwrap();
}
