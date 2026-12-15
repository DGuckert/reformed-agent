//! Search backend HTTP error sanitization and malformed-result validation.
//!
//! Ensures search providers never reflect raw upstream HTTP error bodies
//! (which may contain credentials, internal headers, HTML, or prompt-injection
//! content) and refuse malformed result payloads fail-closed instead of
//! silently returning empty search results.

use hermes_core::ToolError;
use reqwest::StatusCode;
use serde_json::Value;

/// Build a status-only error for non-success upstream search HTTP responses.
///
/// Upstream response bodies are intentionally omitted so secrets, internal
/// diagnostics, and untrusted markup are never reflected into tool output.
pub fn sanitize_search_http_error(backend: &str, status: StatusCode) -> ToolError {
    ToolError::ExecutionFailed(format!("{backend} API error (HTTP {})", status.as_u16()))
}

/// Extract a validated slice of JSON object search results from `response`.
///
/// Fails closed if `response` is not a JSON object, if none of `pointers`
/// resolves to a JSON array, or if any element inside the matched array is
/// not a JSON object.
pub fn extract_search_result_objects<'a>(
    backend: &str,
    response: &'a Value,
    pointers: &[&str],
) -> Result<&'a [Value], ToolError> {
    if !response.is_object() {
        return Err(ToolError::ExecutionFailed(format!(
            "{backend} returned malformed search response"
        )));
    }
    let Some(items) = pointers
        .iter()
        .find_map(|ptr| response.pointer(ptr).and_then(Value::as_array))
    else {
        return Err(ToolError::ExecutionFailed(format!(
            "{backend} returned malformed search results"
        )));
    };
    if items.iter().any(|item| !item.is_object()) {
        return Err(ToolError::ExecutionFailed(format!(
            "{backend} returned malformed search result entry"
        )));
    }
    Ok(items.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_search_http_error_reports_status_code_only() {
        let err = sanitize_search_http_error("Parallel", StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            err.to_string(),
            "Tool execution failed: Parallel API error (HTTP 429)"
        );
        let err500 = sanitize_search_http_error("Firecrawl search", StatusCode::BAD_GATEWAY);
        assert_eq!(
            err500.to_string(),
            "Tool execution failed: Firecrawl search API error (HTTP 502)"
        );
    }

    #[test]
    fn extract_search_result_objects_validates_root_array_and_items() {
        let pointers = &["/results", "/data/web"];

        let non_object = json!(["not", "an", "object"]);
        assert!(
            extract_search_result_objects("Parallel", &non_object, pointers)
                .unwrap_err()
                .to_string()
                .contains("malformed search response")
        );

        let missing_results = json!({"status": "ok"});
        assert!(
            extract_search_result_objects("Parallel", &missing_results, pointers)
                .unwrap_err()
                .to_string()
                .contains("malformed search results")
        );

        let wrong_type = json!({"results": "not-an-array"});
        assert!(
            extract_search_result_objects("Parallel", &wrong_type, pointers)
                .unwrap_err()
                .to_string()
                .contains("malformed search results")
        );

        let bad_entry = json!({"results": [{"title": "ok"}, "stray-string"]});
        assert!(
            extract_search_result_objects("Parallel", &bad_entry, pointers)
                .unwrap_err()
                .to_string()
                .contains("malformed search result entry")
        );

        let empty_ok = json!({"results": []});
        assert!(
            extract_search_result_objects("Parallel", &empty_ok, pointers)
                .unwrap()
                .is_empty()
        );

        let nested_ok = json!({"data": {"web": [{"url": "https://example.com", "title": "Hi"}]}});
        let rows = extract_search_result_objects("Parallel", &nested_ok, pointers).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["title"], "Hi");
    }
}
