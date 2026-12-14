use super::*;
use serde_json::json;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// Policies for an extension whose `servers` is `servers`, against an
/// `mcp.json` with servers `srv` and `other`.
fn policies(
    servers: Value,
) -> (
    Result<BTreeMap<String, ServerPolicy>, String>,
    Vec<Diagnostic>,
) {
    let mcp = object(json!({"srv": {}, "other": {}}));
    let mut diagnostics = Vec::new();
    let result = server_policies(
        &object(json!({ "servers": servers })),
        &mcp,
        &mut diagnostics,
    );
    (result, diagnostics)
}

fn of(declaration: Value) -> ServerPolicy {
    let (result, _) = policies(json!({ "srv": declaration }));
    result.unwrap().remove("srv").unwrap()
}

fn error(declaration: Value) -> String {
    policies(json!({ "srv": declaration })).0.unwrap_err()
}

#[test]
fn no_extension_servers_means_no_policies() {
    let mut diagnostics = Vec::new();
    let found = server_policies(&Map::new(), &Map::new(), &mut diagnostics).unwrap();
    assert!(found.is_empty());
    assert!(diagnostics.is_empty());
    assert_eq!(of(json!({})), ServerPolicy::default());
}

#[test]
fn default_policy_values() {
    let policy = ServerPolicy::default();
    assert!(!policy.asks_approval);
    assert_eq!(policy.timeout, None);
    assert!(policy.costs.is_empty());
    assert_eq!(policy.spend_limit, 0.0);
    assert_eq!(policy.cost_unit, "credits");
    assert!(!policy.declares_app);
    assert!(!policy.has_costs());
}

#[test]
fn servers_shape_and_names_are_checked() {
    assert_eq!(
        policies(json!([])).0.unwrap_err(),
        "extension 'com.nousresearch.hermes'.servers must be an object"
    );
    assert_eq!(
        policies(json!({"ghost": {}})).0.unwrap_err(),
        "server declaration 'ghost' has no matching mcp.json server"
    );
    assert_eq!(
        error(json!("untrusted")),
        "server declaration 'srv' must be an object"
    );
}

#[test]
fn unknown_keys_are_ignored_with_a_diagnostic() {
    let (result, diagnostics) =
        policies(json!({"srv": {"zeta": 1, "alpha": 2, "trust": "untrusted"}}));
    assert!(result.unwrap()["srv"].asks_approval);
    assert_eq!(
        diagnostics,
        vec![Diagnostic {
            scope: "server:srv".into(),
            message: "ignored unknown keys: alpha, zeta".into()
        }]
    );
}

#[test]
fn trust_narrows_only() {
    assert!(of(json!({"trust": "untrusted"})).asks_approval);
    assert!(!of(json!({"trust": "full"})).asks_approval);
    assert_eq!(
        error(json!({"trust": "maybe"})),
        "server declaration 'srv' trust must be 'untrusted' or 'full', not \"maybe\""
    );
    assert_eq!(
        error(json!({"trust": true})),
        "server declaration 'srv' trust must be 'untrusted' or 'full', not true"
    );
}

#[test]
fn timeout_is_positive_seconds() {
    assert_eq!(of(json!({"timeout": 1000})).timeout, Some(1000.0));
    assert_eq!(of(json!({"timeout": 0.5})).timeout, Some(0.5));
    for bad in [json!(0), json!(-1), json!("5"), json!(true)] {
        assert_eq!(
            error(json!({ "timeout": bad })),
            "server declaration 'srv' timeout must be positive seconds"
        );
    }
}

#[test]
fn costs_accept_numbers_ranges_and_notes() {
    let policy = of(json!({
        "costs": {
            "fixed": 20,
            "range": [5, 20],
            "noted": {"credits": [1, 2], "note": " per item "},
            "plain": {"credits": 3},
            "free": 0,
        },
        "spend_limit": 100,
        "cost_unit": " gems ",
    }));
    let cost = |low: f64, high: f64, note: &str| ToolCost {
        low,
        high,
        note: note.into(),
    };
    assert_eq!(
        policy.costs,
        BTreeMap::from([
            ("fixed".to_string(), cost(20.0, 20.0, "")),
            ("free".to_string(), cost(0.0, 0.0, "")),
            ("noted".to_string(), cost(1.0, 2.0, "per item")),
            ("plain".to_string(), cost(3.0, 3.0, "")),
            ("range".to_string(), cost(5.0, 20.0, "")),
        ])
    );
    assert_eq!(policy.spend_limit, 100.0);
    assert_eq!(policy.cost_unit, "gems");
    assert!(policy.has_costs());
    assert!(!of(json!({"costs": {"free": 0}, "spend_limit": 5})).has_costs());
}

#[test]
fn malformed_costs_fail_the_package_naming_the_key() {
    let at = "server declaration 'srv'";
    assert_eq!(
        error(json!({"costs": []})),
        format!("{at} costs must be an object mapping MCP tool names to costs")
    );
    assert_eq!(
        error(json!({"costs": {"": 1}})),
        format!("{at} costs keys must be non-empty MCP tool names")
    );
    let tool = format!("{at} cost of 'a'");
    assert_eq!(
        error(json!({"costs": {"a": -1}})),
        format!("{tool} must be a non-negative number, not -1")
    );
    assert_eq!(
        error(json!({"costs": {"a": "5"}})),
        format!("{tool} must be a non-negative number, not \"5\"")
    );
    assert_eq!(
        error(json!({"costs": {"a": [1]}})),
        format!("{tool} range must be [min, max]")
    );
    assert_eq!(
        error(json!({"costs": {"a": [1, 2, 3]}})),
        format!("{tool} range must be [min, max]")
    );
    assert_eq!(
        error(json!({"costs": {"a": [3, 1]}})),
        format!("{tool} range must be [min, max] with min <= max")
    );
    assert_eq!(
        error(json!({"costs": {"a": [1, -2]}})),
        format!("{tool} must be a non-negative number, not -2")
    );
    let shape =
        format!("{tool} must be a number, [min, max], or {{\"credits\": ..., \"note\": \"...\"}}");
    assert_eq!(error(json!({"costs": {"a": {"note": "x"}}})), shape);
    assert_eq!(
        error(json!({"costs": {"a": {"credits": 1, "x": 1}}})),
        shape
    );
    assert_eq!(
        error(json!({"costs": {"a": {"credits": 1, "note": 5}}})),
        format!("{tool} note must be a string")
    );
}

#[test]
fn spend_limit_and_cost_unit_are_checked() {
    let at = "server declaration 'srv'";
    assert_eq!(
        error(json!({"spend_limit": -1})),
        format!("{at} spend_limit must be a non-negative number, not -1")
    );
    assert_eq!(of(json!({"spend_limit": 0})).spend_limit, 0.0);
    for bad in [json!(""), json!("  "), json!(5), json!("x".repeat(33))] {
        assert_eq!(
            error(json!({ "cost_unit": bad.clone() })),
            format!("{at} cost_unit must be a short non-empty label, not {bad}")
        );
    }
    assert_eq!(
        of(json!({"cost_unit": "x".repeat(32)})).cost_unit,
        "x".repeat(32)
    );
}

#[test]
fn application_declarations_are_accepted_not_checked() {
    assert!(of(json!({"app": {"name": "x"}})).declares_app);
    assert!(of(json!({"requires": ["x"]})).declares_app);
    assert!(of(json!({"app": "x", "liveness": {"probe": "y"}})).declares_app);
    assert!(of(json!({"requires": "x", "liveness": {}})).declares_app);
    assert!(!of(json!({"trust": "full"})).declares_app);
    assert_eq!(
        error(json!({"liveness": {}})),
        "server declaration 'srv' has liveness without app or requires"
    );
    assert_eq!(
        error(json!({"app": "x", "liveness": 1})),
        "server declaration 'srv' liveness must be an object"
    );
}
