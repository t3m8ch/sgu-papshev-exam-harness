use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcpStatus {
    Connected {
        server_name: String,
        server_version: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Chunk(String),
    Thought(String),
    Tool(String),
    Done(String),
    Error(String),
}

pub fn build_initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "sgu-papshev-exam-harness",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    })
}

pub fn build_session_new_request(id: u64, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    })
}

pub fn build_session_prompt_request(id: u64, session_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [
                {
                    "type": "text",
                    "text": text
                }
            ]
        }
    })
}

fn extract_text_content(update: &Value) -> String {
    let Some(content) = update.get("content") else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(s) = content.get("text").and_then(|v| v.as_str()) {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        return arr
            .iter()
            .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
            .collect::<String>();
    }
    String::new()
}

/// Parses `session/update` notification `params` into `(session_id, StreamEvent)`.
pub fn parse_session_update(params: &Value) -> Option<(String, StreamEvent)> {
    let session_id = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .and_then(|v| v.as_str())?
        .to_string();

    let update = params.get("update")?;
    let kind = update
        .get("sessionUpdate")
        .or_else(|| update.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    match kind {
        "agent_message_chunk" | "message_chunk" | "text" => {
            let text = extract_text_content(update);
            if text.is_empty() {
                None
            } else {
                Some((session_id, StreamEvent::Chunk(text)))
            }
        }
        "agent_thought_chunk" | "thought" => {
            let text = extract_text_content(update);
            if text.is_empty() {
                None
            } else {
                Some((session_id, StreamEvent::Thought(text)))
            }
        }
        "tool_call" | "tool_call_update" => {
            let title = update
                .get("title")
                .or_else(|| update.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("чтение материалов");
            Some((session_id, StreamEvent::Tool(title.to_string())))
        }
        _ => None,
    }
}

/// Safely resolves a `session/request_permission` request from the ACP server:
/// allows read-only operations once if offered, otherwise cancels.
pub fn build_permission_response(id: &Value, params: &Value) -> Value {
    let tool_kind = params
        .pointer("/toolCall/kind")
        .and_then(|v| v.as_str())
        .unwrap_or("read");

    let is_safe_read = matches!(tool_kind, "read" | "search" | "fetch" | "think" | "other");

    if is_safe_read
        && let Some(options) = params.get("options").and_then(|v| v.as_array())
        && let Some(opt_id) = options
            .iter()
            .find(|opt| {
                matches!(
                    opt.get("kind").and_then(|v| v.as_str()),
                    Some("allow_once" | "allow")
                )
            })
            .and_then(|opt| opt.get("optionId").and_then(|v| v.as_str()))
    {
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "outcome": {
                    "outcome": "selected",
                    "optionId": opt_id
                }
            }
        });
    }

    if let Some(options) = params.get("options").and_then(|v| v.as_array())
        && let Some(reject_id) = options
            .iter()
            .find(|opt| {
                matches!(
                    opt.get("kind").and_then(|v| v.as_str()),
                    Some("reject_once" | "reject_always" | "deny")
                )
            })
            .and_then(|opt| opt.get("optionId").and_then(|v| v.as_str()))
    {
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "outcome": {
                    "outcome": "selected",
                    "optionId": reject_id
                }
            }
        });
    }

    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "outcome": {
                "outcome": "cancelled"
            }
        }
    })
}
