use hermes_core::ToolSchema;
use serde_json::{json, Value};

pub(super) const DELEGATE_TASK: &str = "delegate_task";

/// Offer `delegate_task`'s live-control parameters only where children can
/// still be running when the model next calls it: an agent with a sub-agent
/// orchestrator. Elsewhere (a one-shot query, the gateway, ACP, a delegated
/// child) its children finish inside the call or never run here, so the
/// parameters are removed and the schema is the registered one again.
pub(crate) fn fit_delegate_schema(schemas: &mut [ToolSchema], live: bool) {
    let Some(schema) = schemas
        .iter_mut()
        .find(|schema| schema.name == DELEGATE_TASK)
    else {
        return;
    };
    let parameters = &mut schema.parameters;
    let Some(properties) = parameters.properties.as_mut() else {
        return;
    };
    if live {
        if properties.contains_key("action") {
            return;
        }
        properties.extend(live_parameters());
        parameters.required = None;
    } else if properties.shift_remove("action").is_some() {
        properties.shift_remove("subagent_id");
        properties.shift_remove("message");
        if properties.contains_key("task") {
            parameters.required = Some(vec!["task".into()]);
        }
    }
}

/// `action`, `subagent_id` and `message`, described for the model.
fn live_parameters() -> [(String, Value); 3] {
    [
        (
            "action".into(),
            json!({
                "type": "string",
                "enum": ["spawn", "list", "steer", "stop", "continue"],
                "default": "spawn",
                "description": "Live control of your sub-agents: 'list' = ids, tasks and status \
                    of running children; 'steer' = queue course-correction text into one \
                    running child without stopping it; 'stop' = end one running child early \
                    (its partial result still returns); 'continue' = give a FINISHED child a \
                    follow-up: it resumes its own conversation and returns like a spawn \
                    (honouring 'background'). The other control actions return immediately. \
                    'task' is needed only when spawning.",
            }),
        ),
        (
            "subagent_id".into(),
            json!({
                "type": "string",
                "description": "Required for action='steer'/'stop'/'continue' (the \
                    sub_agent_id from the spawn response or action='list').",
            }),
        ),
        (
            "message".into(),
            json!({
                "type": "string",
                "description": "Required for action='steer': the course correction, delivered \
                    to the child as a user message after its current tool calls. Be directive \
                    and specific. For 'continue': the child's next instruction.",
            }),
        ),
    ]
}
