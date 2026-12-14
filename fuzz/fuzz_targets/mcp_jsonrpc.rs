#![no_main]
//! MCP JSON-RPC HTTP / SSE reply parser fuzz target.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let body = String::from_utf8_lossy(data);
    hermes_mcp::transport::fuzz_http_reply_messages(&body, false);
    hermes_mcp::transport::fuzz_http_reply_messages(&body, true);
});
