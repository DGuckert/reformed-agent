use super::*;

fn configured() -> HashMap<String, String> {
    HashMap::from([
        ("DEMO_API_KEY".to_string(), "forwarded".to_string()),
        ("LITERAL_TOKEN".to_string(), "written-in".to_string()),
        ("MODE".to_string(), "fast".to_string()),
    ])
}

#[test]
fn a_passed_secret_key_reaches_the_child_and_a_literal_one_does_not() {
    let transport = StdioTransport::new("echo", &[], &configured(), false)
        .with_pass_env(&["DEMO_API_KEY".to_string()]);
    let env = transport.effective_child_env(McpSandboxProfile::Balanced);
    assert_eq!(
        env.get("DEMO_API_KEY").map(String::as_str),
        Some("forwarded")
    );
    assert!(!env.contains_key("LITERAL_TOKEN"));
    assert_eq!(env.get("MODE").map(String::as_str), Some("fast"));
}

#[test]
fn servers_without_pass_env_keep_stripping_secret_keys() {
    let transport = StdioTransport::new("echo", &[], &configured(), false);
    let env = transport.effective_child_env(McpSandboxProfile::Balanced);
    assert!(!env.contains_key("DEMO_API_KEY"));
    assert!(!env.contains_key("LITERAL_TOKEN"));
    assert_eq!(
        sanitize_child_env(&configured(), McpSandboxProfile::Balanced),
        sanitize_child_env_passing(&configured(), McpSandboxProfile::Balanced, &[])
    );
}

#[test]
fn the_strict_allow_list_still_applies_to_passed_keys() {
    let pass = ["DEMO_API_KEY".to_string(), "MCP_TOKEN".to_string()];
    let mut env = configured();
    env.insert("MCP_TOKEN".to_string(), "t".to_string());
    let strict = sanitize_child_env_passing(&env, McpSandboxProfile::Strict, &pass);
    assert!(!strict.contains_key("DEMO_API_KEY"));
    assert!(!strict.contains_key("MODE"));
    assert_eq!(strict.get("MCP_TOKEN").map(String::as_str), Some("t"));
    let relaxed = sanitize_child_env_passing(&env, McpSandboxProfile::Relaxed, &pass);
    assert_eq!(relaxed, env);
}

#[test]
fn the_sandbox_folder_wins_over_the_server_folder() {
    let own = PathBuf::from("plugin-root");
    let sandbox = PathBuf::from("sandbox");
    let plain = StdioTransport::new("echo", &[], &HashMap::new(), false);
    assert_eq!(plain.child_cwd(None), None);
    assert_eq!(
        plain.child_cwd(Some(sandbox.clone())),
        Some(sandbox.clone())
    );
    let with_own = plain.with_cwd(Some(own.clone()));
    assert_eq!(with_own.child_cwd(None), Some(own));
    assert_eq!(with_own.child_cwd(Some(sandbox.clone())), Some(sandbox));
}
