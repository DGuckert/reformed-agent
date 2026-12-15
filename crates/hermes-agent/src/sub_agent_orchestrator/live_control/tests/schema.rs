use super::*;

fn delegate_schema() -> ToolSchema {
    let mut props = JsonSchema::new("object").properties.unwrap_or_default();
    props.insert("task".to_string(), json!({"type": "string"}));
    props.insert("background".to_string(), json!({"type": "boolean"}));
    ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::object(props, vec!["task".into()]),
    )
}

#[test]
fn live_control_parameters_are_offered_only_with_an_orchestrator() {
    let base = vec![
        ToolSchema::new("read_file", "Read", JsonSchema::new("object")),
        delegate_schema(),
    ];

    let mut live = base.clone();
    fit_delegate_schema(&mut live, true);
    let params = &live[1].parameters;
    let names: Vec<_> = params
        .properties
        .as_ref()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        names,
        ["task", "background", "action", "subagent_id", "message"]
    );
    assert_eq!(params.required, None);
    let action = &params.properties.as_ref().unwrap()["action"];
    assert_eq!(
        action["enum"],
        json!(["spawn", "list", "steer", "stop", "continue"])
    );
    assert_eq!(action["default"], "spawn");
    assert_eq!(live[0], base[0]);

    // Offering twice changes nothing; removing restores the registered schema.
    let mut again = live.clone();
    fit_delegate_schema(&mut again, true);
    assert_eq!(again, live);
    fit_delegate_schema(&mut live, false);
    assert_eq!(live, base);
    let mut untouched = base.clone();
    fit_delegate_schema(&mut untouched, false);
    assert_eq!(untouched, base);
}

#[test]
fn fitting_leaves_other_and_opaque_schemas_alone() {
    let base = vec![ToolSchema::new(
        "read_file",
        "Read",
        JsonSchema::new("object"),
    )];
    // A schema without `task` keeps its own `required` when stripped.
    let mut bare = vec![ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::object(
            JsonSchema::new("object").properties.unwrap_or_default(),
            vec![],
        ),
    )];
    fit_delegate_schema(&mut bare, true);
    fit_delegate_schema(&mut bare, false);
    assert!(bare[0].parameters.properties.as_ref().unwrap().is_empty());
    assert_eq!(bare[0].parameters.required, None);

    // No delegate_task, or one with no properties: nothing to fit.
    let mut others = base.clone();
    fit_delegate_schema(&mut others, true);
    assert_eq!(others, base);
    let mut opaque = vec![ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::new("object"),
    )];
    let before = opaque.clone();
    fit_delegate_schema(&mut opaque, true);
    assert_eq!(opaque, before);
}
