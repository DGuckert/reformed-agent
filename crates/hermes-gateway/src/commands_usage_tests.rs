use super::*;

#[test]
fn model_refresh_keeps_an_explicit_provider_and_reports_incomplete_options() {
    let command = handle_command("/model survey-model --provider=fixture --refresh");
    let GatewayCommandResult::SwitchModel { request } = command else {
        panic!("expected a model switch, got {command:?}");
    };
    assert_eq!(request.model, "fixture:survey-model");
    assert_eq!(request.provider.as_deref(), Some("fixture"));
    assert!(request.force_refresh);
    assert_eq!(request.scope, ModelSwitchScope::Default);

    for (input, hint) in [
        ("/model --refresh", "refresh requires a model value"),
        ("/model --global", "Usage: /model <name>"),
        ("/model survey-model --provider", "Usage: /model <name>"),
        ("/model survey-model --provider=", "Usage: /model <name>"),
    ] {
        assert!(
            matches!(handle_command(input), GatewayCommandResult::Reply(text) if text.contains(hint)),
            "{input:?} should ask for the missing option value"
        );
    }
}

#[test]
fn informational_gateway_commands_return_guidance_without_dispatching_work() {
    for (input, hint) in [
        ("/model", "/model <name> --session"),
        ("/personality", "/personality <name>"),
        ("/sethome", "/sethome <path>"),
        ("/agents", "/background list"),
        ("/tasks", "/background list"),
        ("/voice", "platform-specific"),
        ("/resume", "configured session store"),
        ("/provider", "Current provider"),
        ("/profile", "Current profile"),
        ("/tools detailed report", "Usage: /tools"),
        ("/sessions find", "Usage: /sessions search"),
    ] {
        assert!(
            matches!(handle_command(input), GatewayCommandResult::Reply(text) if text.contains(hint)),
            "{input:?} should return guidance"
        );
    }
}

#[test]
fn gateway_command_recognition_skips_empty_input_and_uses_aliases() {
    assert_eq!(canonical_command_name(" /@fixturebot "), None);
    assert!(!is_registered_command_name("/"));
    assert!(is_registered_command_name("/MCP-RELOAD@fixturebot"));
    assert!(matches!(
        handle_command("/MCP-RELOAD@fixturebot"),
        GatewayCommandResult::Reply(text) if text == "`/mcp-reload` is now `/reload mcp`."
    ));
    assert!(matches!(
        handle_command("park survey"),
        GatewayCommandResult::Unknown(text) if text == "Not a command: park survey"
    ));
}

#[test]
fn reload_subcommands_dispatch_and_unknown_or_bare_print_usage() {
    for input in ["/reload mcp", "/RELOAD MCP", "/reload@fixturebot mcp"] {
        assert!(
            matches!(handle_command(input), GatewayCommandResult::ReloadMcp),
            "{input:?}"
        );
    }
    for input in ["/reload skills", "/reload Skills extra"] {
        assert!(
            matches!(handle_command(input), GatewayCommandResult::ReloadSkills),
            "{input:?}"
        );
    }
    for input in ["/reload", "/reload env", "/reload   "] {
        assert!(
            matches!(handle_command(input), GatewayCommandResult::Reply(text) if text == RELOAD_USAGE),
            "{input:?}"
        );
    }
}

#[test]
fn retired_reload_names_answer_one_line_hint_and_run_nothing() {
    for (input, notice) in [
        ("/reload-mcp", "`/reload-mcp` is now `/reload mcp`."),
        ("/reload_mcp", "`/reload-mcp` is now `/reload mcp`."),
        ("/mcp_reload now", "`/mcp-reload` is now `/reload mcp`."),
        (
            "/reload-skills",
            "`/reload-skills` is now `/reload skills`.",
        ),
        (
            "/Reload_Skills@fixturebot",
            "`/reload-skills` is now `/reload skills`.",
        ),
    ] {
        assert_eq!(retired_command_notice(input).as_deref(), Some(notice));
        assert!(is_registered_command_name(input), "{input:?}");
        assert!(
            matches!(handle_command(input), GatewayCommandResult::Reply(ref text) if text == notice),
            "{input:?}"
        );
    }
    assert_eq!(retired_command_notice("/reload"), None);
    assert_eq!(retired_command_notice("/"), None);
}
