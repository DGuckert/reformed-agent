//! One agent-loop turn end to end: the model reads a file, the agent's result
//! budget cuts what it is shown, and its next `write_file` of that file is
//! refused. With the whole file shown, the same write lands.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::stream::BoxStream;
use hermes_agent::agent_loop::ToolRegistry as AgentToolRegistry;
use hermes_agent::{AgentConfig, AgentLoop};
use hermes_core::{
    AgentError, BudgetConfig, FunctionCall, LlmProvider, LlmResponse, Message, StreamChunk,
    ToolCall, ToolHandler, ToolSchema,
};
use hermes_environments::local::LocalBackend;
use hermes_tools::registry::ToolRegistry;
use hermes_tools::tools::file::{ReadFileHandler, WriteFileHandler};
use serde_json::json;

/// Reads `path`, then writes it, then stops.
struct ReadThenWrite {
    path: PathBuf,
    turn: AtomicUsize,
    expect_context: bool,
}

fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> LlmResponse {
    LlmResponse {
        message: Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: id.to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: arguments.to_string(),
                },
                extra_content: None,
            }],
        ),
        usage: None,
        model: "mock:model".to_string(),
        finish_reason: Some("tool_calls".to_string()),
    }
}

impl ReadThenWrite {
    fn next_response(&self, messages: &[Message]) -> LlmResponse {
        let path = self.path.to_str().unwrap();
        let turn = self.turn.fetch_add(1, Ordering::SeqCst);
        let notes: Vec<_> = messages
            .iter()
            .filter(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|text| text.contains("NESTED_RULE_END"))
            })
            .collect();
        assert_eq!(notes.len(), usize::from(turn > 0 && self.expect_context));
        if let Some(note) = notes.first() {
            assert_eq!(note.role, hermes_core::MessageRole::System);
            assert!(note
                .content
                .as_deref()
                .unwrap()
                .contains("NESTED_RULE_START"));
        }
        match turn {
            0 => tool_call("agent-read", "read_file", json!({ "path": path })),
            1 => tool_call(
                "agent-write",
                "write_file",
                json!({ "path": path, "content": "replacement\n" }),
            ),
            _ => LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "mock:model".to_string(),
                finish_reason: Some("stop".to_string()),
            },
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for ReadThenWrite {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        Ok(self.next_response(messages))
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let response = self.next_response(messages);
        let calls = response.message.tool_calls.map(|calls| {
            calls
                .into_iter()
                .map(|call| hermes_core::ToolCallDelta {
                    index: 0,
                    id: Some(call.id),
                    function: Some(hermes_core::FunctionCallDelta {
                        name: Some(call.function.name),
                        arguments: Some(call.function.arguments),
                    }),
                })
                .collect()
        });
        Box::pin(futures::stream::iter([
            Ok(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: response.message.content,
                    tool_calls: calls,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                delta: None,
                finish_reason: response.finish_reason,
                usage: None,
            }),
        ]))
    }
}

/// The file tools as the agent sees them, through the tool registry.
fn agent_tools() -> AgentToolRegistry {
    let backend: Arc<dyn hermes_core::TerminalBackend> = Arc::new(LocalBackend::new(60, 1 << 20));
    let tools = ToolRegistry::new();
    let handlers: [Arc<dyn ToolHandler>; 2] = [
        Arc::new(ReadFileHandler::new(backend.clone())),
        Arc::new(WriteFileHandler::new(backend)),
    ];
    let mut agent = AgentToolRegistry::new();
    for handler in handlers {
        let schema = handler.schema();
        let name = schema.name.clone();
        tools.register(
            name.clone(),
            "file",
            schema.clone(),
            handler,
            Arc::new(|| true),
            vec![],
            true,
            "",
            "",
            None,
        );
        let tools = tools.clone();
        let tool = name.clone();
        agent.register(
            name,
            schema,
            Arc::new(move |params| Ok(tools.dispatch(&tool, params))),
        );
    }
    agent
}

/// Runs one session against `path` with results cut to `max_result_size_chars`;
/// returns the `read_file` and `write_file` results as the model saw them.
async fn read_then_write(
    path: &Path,
    max_result_size_chars: usize,
    stream: bool,
    skip_context_files: bool,
) -> (String, String) {
    let provider = Arc::new(ReadThenWrite {
        path: path.to_path_buf(),
        turn: AtomicUsize::new(0),
        expect_context: !skip_context_files,
    });
    let config = AgentConfig {
        max_turns: 5,
        session_id: Some(format!(
            "e2e-{max_result_size_chars}-{stream}-{skip_context_files}"
        )),
        workspace_dir: Some(path.parent().unwrap().parent().unwrap().to_owned()),
        skip_context_files,
        budget: BudgetConfig {
            max_result_size_chars,
            ..BudgetConfig::default()
        },
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config, Arc::new(agent_tools()), provider);
    let messages = vec![Message::user("rewrite the file")];
    let result = if stream {
        agent
            .run_stream(messages, None, Some(Box::new(|_| {})))
            .await
    } else {
        agent.run(messages, None).await
    }
    .expect("agent loop should succeed");
    let shown = |id: &str| {
        result
            .messages
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some(id))
            .and_then(|m| m.content.clone())
            .unwrap_or_else(|| panic!("{id} result"))
    };
    let read = shown("agent-read");
    assert!(!read.contains("Subfolder instructions"));
    (read, shown("agent-write"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_the_budget_cuts_does_not_bless_the_next_write() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    // About 5,000 bytes: over the 2,000-character cap, which leaves the
    // refusal whole.
    let content = "a line long enough for the result budget to cut it short\n".repeat(90);

    let nested = home.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(
        nested.join("AGENTS.md"),
        format!(
            "NESTED_RULE_START\n{}\nNESTED_RULE_END",
            "rule\n".repeat(500)
        ),
    )
    .unwrap();
    let cut = nested.join("cut.txt");
    std::fs::write(&cut, &content).unwrap();
    let (read, refused) = read_then_write(&cut, 2_000, false, false).await;
    assert!(read.contains("[... truncated "), "{read}");
    assert!(refused.contains("Refusing to overwrite"), "{refused}");
    assert_eq!(std::fs::read_to_string(&cut).unwrap(), content);

    for (stream, skip) in [(false, false), (true, false), (false, true)] {
        let whole = nested.join(format!("whole-{stream}-{skip}.txt"));
        std::fs::write(&whole, &content).unwrap();
        let (read, written) = read_then_write(&whole, 100_000, stream, skip).await;
        assert!(!read.contains("[... truncated "), "{read}");
        assert!(!written.contains("Refusing"), "{written}");
        assert_eq!(std::fs::read_to_string(&whole).unwrap(), "replacement\n");
    }
}
