//! Granola's MCP server (`mcp.granola.ai/mcp`) through `latchkey curl`,
//! which adds the credential latchkey's `granola-mcp` holds. The server
//! is stateless: a tool call is one JSON-RPC POST with no session
//! before it, answered as server-sent events. Every request is built
//! here, so a test's playback tape is keyed the way the download asks.

use std::time::Duration;

use serde_json::{json, Value};

use datalib_etl::upstream::Upstream;
use datalib_etl_web::http::{
    latchkey_curl, HttpError, HttpMethod, HttpRequest, HttpResponse, HttpService, LatchkeySettings,
    WhatFailed,
};

pub const URL: &str = "https://mcp.granola.ai/mcp";
pub const HTTP_SERVICE: HttpService = HttpService::Granola;
pub const LATCHKEY_SERVICE: &str = "granola-mcp";

/// The protocol revision the requests name. The server answered this
/// one when the source was written.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(thiserror::Error, Debug)]
pub enum McpError {
    /// No credential latchkey will send, or one Granola refused: nothing
    /// else this run asks will work.
    #[error("{0}")]
    Unauthorized(String),
    /// latchkey sends nothing, for a reason signing in does not mend.
    #[error(transparent)]
    Latchkey(HttpError),
    /// The shared retry guard gave up on the service.
    #[error("{0}")]
    GaveUp(String, Option<Upstream>),
    /// The request never got an answer to judge.
    #[error(transparent)]
    Transport(HttpError),
    /// The tool answered with an error about this one call.
    #[error("{0}")]
    Tool(String),
    /// An answer that is not what a tool call answers.
    #[error("{0}")]
    Malformed(String),
}

impl McpError {
    /// Going on would only fail every request left.
    pub fn ends_the_run(&self) -> bool {
        matches!(
            self,
            Self::Unauthorized(_) | Self::Latchkey(_) | Self::GaveUp(..)
        )
    }

    pub fn upstream(&self) -> Option<Upstream> {
        match self {
            Self::Unauthorized(_) => Some(Upstream::CredentialRefused),
            Self::GaveUp(_, why) => *why,
            Self::Latchkey(e) | Self::Transport(e) => e.upstream(),
            Self::Tool(_) | Self::Malformed(_) => None,
        }
    }
}

/// One `tools/call` of `tool` with `arguments`. The JSON-RPC id is fixed:
/// one request per POST, and a fixed body keys the same tape every time.
pub fn tool_request(tool: &str, arguments: Value) -> HttpRequest {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments},
    });
    let mut req = HttpRequest::get(HTTP_SERVICE, URL.to_string())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .timeout(TIMEOUT);
    req.method = HttpMethod::Post;
    req.body = Some(serde_json::to_vec(&body).expect("a JSON value serializes"));
    req
}

/// `req` sent, and the text its tool answered with.
pub async fn call(req: HttpRequest, latchkey: &LatchkeySettings) -> Result<String, McpError> {
    let req = req.latchkey(latchkey.clone());
    let resp = latchkey_curl(&req)
        .await
        .map_err(|e| transport_error(e, &req.url))?;
    if !(200..300).contains(&resp.status) {
        return Err(status_error(&req.url, &resp));
    }
    tool_text(&resp.body_str())
}

/// The text of a tool call's answer, which comes as one JSON-RPC message:
/// a server-sent event's `data:` line, or the body itself.
pub fn tool_text(body: &str) -> Result<String, McpError> {
    let message: Value = match body.trim_start().starts_with('{') {
        true => serde_json::from_str(body)
            .map_err(|e| McpError::Malformed(format!("the answer is not JSON: {e}")))?,
        false => body
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .find_map(|d| serde_json::from_str::<Value>(d).ok())
            .ok_or_else(|| McpError::Malformed("the answer carries no JSON-RPC message".into()))?,
    };
    if let Some(err) = message.get("error") {
        let said = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("(no message)");
        return Err(McpError::Tool(format!("Granola refused the call: {said}")));
    }
    let result = message
        .get("result")
        .ok_or_else(|| McpError::Malformed("the answer has no `result`".into()))?;
    let text: String = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(McpError::Tool(format!(
            "Granola's tool answered with an error: {}",
            text.chars().take(300).collect::<String>()
        )));
    }
    Ok(text)
}

fn transport_error(e: HttpError, url: &str) -> McpError {
    match e.what_failed() {
        WhatFailed::Credential => McpError::Unauthorized(format!("{url}: {e}. {}", sign_in())),
        WhatFailed::Latchkey => McpError::Latchkey(e),
        WhatFailed::Service => McpError::GaveUp(e.to_string(), e.upstream()),
        WhatFailed::Request => McpError::Transport(e),
    }
}

pub fn sign_in() -> String {
    datalib_etl_web::latchkey::sign_in_advice(&format!(
        "Sign in with `latchkey auth browser {LATCHKEY_SERVICE}`"
    ))
}

/// What a non-2xx answer means.
pub fn status_error(url: &str, resp: &HttpResponse) -> McpError {
    let body: String = resp.body_str().chars().take(300).collect();
    let said = format!("{url}: HTTP {}: {body}", resp.status);
    match resp.status {
        401 | 403 => McpError::Unauthorized(format!("{said}. {}", sign_in())),
        _ => McpError::Tool(said),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn resp(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        }
    }

    #[test]
    fn a_tool_call_is_one_json_rpc_post() {
        let req = tool_request("get_meetings", json!({"meeting_ids": ["m1"]}));
        assert_eq!(req.method, HttpMethod::Post);
        assert_eq!(req.url, URL);
        let body: Value = serde_json::from_slice(&req.body.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "get_meetings", "arguments": {"meeting_ids": ["m1"]}}})
        );
        assert_eq!(
            req.headers.get("Accept").map(String::as_str),
            Some("application/json, text/event-stream")
        );
    }

    #[test]
    fn the_text_comes_from_the_event_or_the_body() {
        let sse = "event: message\ndata: {\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]},\"jsonrpc\":\"2.0\",\"id\":1}\n\n";
        assert_eq!(tool_text(sse).unwrap(), "hi");
        let plain =
            r#"{"result":{"content":[{"type":"text","text":"yo"}]},"jsonrpc":"2.0","id":1}"#;
        assert_eq!(tool_text(plain).unwrap(), "yo");
    }

    #[test]
    fn a_tool_error_and_a_protocol_error_are_errors() {
        let tool = r#"data: {"result":{"isError":true,"content":[{"type":"text","text":"rate_limit"}]},"id":1}"#;
        let e = tool_text(tool).unwrap_err();
        assert!(matches!(e, McpError::Tool(_)), "{e}");
        assert!(e.to_string().contains("rate_limit"), "{e}");
        assert!(!e.ends_the_run());
        let rpc = r#"data: {"error":{"code":-32602,"message":"Unknown tool"},"id":1}"#;
        assert!(tool_text(rpc)
            .unwrap_err()
            .to_string()
            .contains("Unknown tool"));
        assert!(matches!(tool_text("").unwrap_err(), McpError::Malformed(_)));
    }

    #[test]
    fn a_refused_credential_ends_the_run_and_says_how_to_sign_in() {
        let e = status_error(URL, &resp(401, r#"{"error":"invalid_token"}"#));
        assert!(e.ends_the_run());
        assert_eq!(e.upstream(), Some(Upstream::CredentialRefused));
        assert!(
            e.to_string().contains("latchkey auth browser granola-mcp"),
            "{e}"
        );
        assert!(!status_error(URL, &resp(400, "bad")).ends_the_run());
    }
}
