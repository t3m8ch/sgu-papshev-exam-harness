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

pub fn build_session_load_request(id: u64, session_id: &str, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/load",
        "params": {
            "sessionId": session_id,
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

pub fn build_session_cancel_notification(session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {
            "sessionId": session_id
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

fn split_shell_segments_quote_aware(cmd: &str) -> Result<Vec<String>, ()> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = cmd.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            current.push(ch);
            continue;
        }

        if ch == '\\' {
            current.push(ch);
            if let Some(next) = chars.next() {
                current.push(next);
            }
            continue;
        }

        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '`' || (ch == '$' && chars.peek() == Some(&'(')) {
                // Reject command substitution even inside double quotes
                return Err(());
            }
            current.push(ch);
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            '"' => {
                in_double = true;
                current.push(ch);
            }
            '`' => return Err(()),
            '$' if chars.peek() == Some(&'(') => return Err(()),
            '>' => return Err(()),
            ';' => {
                segments.push(std::mem::take(&mut current));
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                segments.push(std::mem::take(&mut current));
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                segments.push(std::mem::take(&mut current));
            }
            '&' => return Err(()),
            _ => current.push(ch),
        }
    }

    if in_single || in_double {
        return Err(());
    }
    if !current.trim().is_empty() {
        segments.push(current);
    }
    Ok(segments)
}

fn is_safe_readonly_command(cmd: &str) -> bool {
    let sanitized = cmd
        .trim()
        .replace("2>/dev/null", "")
        .replace("2>&1", "");
    if sanitized.trim().is_empty() {
        return false;
    }

    let Ok(segments) = split_shell_segments_quote_aware(&sanitized) else {
        return false;
    };
    if segments.is_empty() {
        return false;
    }

    let allowed_bins = [
        "ls", "find", "rg", "grep", "egrep", "fgrep", "cat", "head", "tail", "wc", "sed",
        "awk", "cut", "sort", "uniq", "tr", "tree", "file", "stat", "pwd", "echo", "printf",
    ];

    for seg in segments {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut words = trimmed.split_whitespace();
        let first = words.next().unwrap_or("");
        let bin = first.rsplit('/').next().unwrap_or(first);
        if !allowed_bins.contains(&bin) {
            return false;
        }
        if bin == "sed" && words.any(|w| w == "-i" || w.starts_with("-i")) {
            return false;
        }
        if bin == "find"
            && trimmed
                .split_whitespace()
                .any(|w| matches!(w, "-exec" | "-execdir" | "-ok" | "-delete"))
        {
            return false;
        }
    }

    true
}

/// Safely resolves a `session/request_permission` request from the ACP server:
/// allows read-only operations and safe read-only workspace inspection commands once,
/// otherwise rejects/cancels.
pub fn build_permission_response(id: &Value, params: &Value) -> Value {
    let tool_kind = params
        .pointer("/toolCall/kind")
        .and_then(|v| v.as_str())
        .unwrap_or("read");
    let tool_name = params
        .pointer("/toolCall/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let is_safe_read = match tool_kind {
        "read" | "search" | "fetch" | "think" | "other" => true,
        "execute" if tool_name == "run_command" => params
            .pointer("/toolCall/args/CommandLine")
            .or_else(|| params.pointer("/toolCall/rawInput/CommandLine"))
            .and_then(|v| v.as_str())
            .is_some_and(is_safe_readonly_command),
        _ => false,
    };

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
