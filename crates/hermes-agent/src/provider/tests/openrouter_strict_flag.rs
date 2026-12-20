#[test]
fn test_openrouter_request_keeps_strict_flag_so_replayed_tool_calls_are_nested() {
    let extra = serde_json::json!({"strict_api": true});
    let merged = OpenRouterProvider::merge_extra_body_for_request(Some(&extra)).expect("merged");
    assert_eq!(merged["strict_api"], true);

    let provider = GenericProvider::new("https://example.invalid/v1", "key", "m");
    let messages = vec![
        Message::user("list files"),
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: "call_1".to_string(),
                function: FunctionCall {
                    name: "terminal".to_string(),
                    arguments: "{\"command\":\"ls\"}".to_string(),
                },
                extra_content: None,
            }],
        ),
        Message::tool_result_with_name("call_1", "terminal", "a.txt"),
    ];
    let body = provider.chat_request_body(ChatRequestParams {
        messages: &messages,
        tools: &[],
        max_tokens: None,
        temperature: None,
        effective_model: "m",
        extra_body: Some(&merged),
        stream: false,
    });
    let tc = &body["messages"][1]["tool_calls"][0];
    assert_eq!(tc["type"], "function");
    assert_eq!(tc["function"]["name"], "terminal");
    assert_eq!(tc["function"]["arguments"], "{\"command\":\"ls\"}");
    assert!(tc.get("name").is_none());
    assert!(tc.get("arguments").is_none());
    // The control flag itself must never reach the provider.
    assert!(body.get("strict_api").is_none());
}

#[test]
fn test_openrouter_request_without_strict_flag_stays_unchanged() {
    let extra = serde_json::json!({"route": "fallback"});
    let merged = OpenRouterProvider::merge_extra_body_for_request(Some(&extra)).expect("merged");
    assert!(merged.get("strict_api").is_none());
}
