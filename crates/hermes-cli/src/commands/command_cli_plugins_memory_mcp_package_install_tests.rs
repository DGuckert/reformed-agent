// Portable packages (plugin.json, no plugin.yaml) installed and updated from
// a repository, in the isolated worker of
// `command_cli_plugins_memory_mcp_coverage_gen.rs` with its mock git.

#[cfg(unix)]
#[test]
fn a_portable_package_installs_disabled_with_its_commit_and_updates() {
    let stdout = run_isolated("plugins-package");
    assert_output(
        &stdout,
        &[
            "Name:        mock-package",
            "Version:     1.0.0",
            "Description: Offline package",
            "Provenance recorded for 'mock-package': verified",
            "    commit:      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Plugin package 'mock-package' v1.0.0: 1 MCP server(s), 0 skill(s).",
            "  MCP server 'srv' (stdio, Not trusted): node",
            "  Installed disabled. Enable with: reformed plugins enable coverage-url-package",
            "  Installed disabled. Enable with: reformed plugins enable coverage-gh-package",
            "Trusted at commit aaaaaaaaaaaa: it starts from the next session.",
            "  Checking updates for 'coverage-url-package'...",
            "    Up to date (aaaaaaaa)",
        ],
    );
}

#[cfg(unix)]
async fn exercise_package_installs(root: &Path, home: &Path) {
    use hermes_agent::plugin_provenance;
    mock_git(root);
    let install = |source: &str| {
        handle_cli_plugins(
            Some("install".into()),
            Some(source.into()),
            None,
            false,
            false,
        )
    };
    install("https://github.com/example/coverage-url-package.git")
        .await
        .unwrap();
    install("example/coverage-gh-package").await.unwrap();
    let plugin_root = home.join("plugins");
    for folder in ["coverage-url-package", "coverage-gh-package"] {
        assert!(
            plugin_root.join(folder).join(".disabled").is_file(),
            "{folder}"
        );
    }
    let record = plugin_provenance::load(home).unwrap();
    assert_eq!(record.plugins.len(), 2);
    for entry in record.plugins.values() {
        assert_eq!(entry.name, "mock-package");
        assert_eq!(entry.commit.as_deref(), Some("a".repeat(40).as_str()));
    }
    // The commit recorded at install is what a grant is tied to.
    plugins("enable", Some("coverage-url-package"))
        .await
        .unwrap();
    super::handle_cli_plugin_package_trust(
        true,
        Some("coverage-url-package".into()),
        Some("srv".into()),
    )
    .unwrap();
    plugins("update", Some("coverage-url-package"))
        .await
        .unwrap();
}
