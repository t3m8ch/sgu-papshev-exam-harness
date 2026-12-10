use std::collections::HashMap;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSelectOption {
    pub value: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpConfigCatalog {
    pub models: Vec<AcpSelectOption>,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub efforts_by_model: HashMap<String, Vec<AcpSelectOption>>,
    pub fallback_efforts: Vec<AcpSelectOption>,
}

impl AcpConfigCatalog {
    pub fn efforts_for_model(&self, model: &str) -> &[AcpSelectOption] {
        if let Some(opts) = self.efforts_by_model.get(model) {
            opts.as_slice()
        } else {
            self.fallback_efforts.as_slice()
        }
    }

    pub fn resolve_selection(
        &self,
        saved_model: Option<&str>,
        saved_effort: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let model = saved_model
            .filter(|m| self.models.iter().any(|opt| opt.value == *m))
            .map(str::to_string)
            .or_else(|| self.default_model.clone())
            .or_else(|| self.models.first().map(|m| m.value.clone()));

        let effort = match model.as_deref() {
            Some(m) => {
                let valid = self.efforts_for_model(m);
                if valid.is_empty() {
                    None
                } else if let Some(e) = saved_effort.filter(|e| valid.iter().any(|o| o.value == *e))
                {
                    Some(e.to_string())
                } else if let Some(d) = self
                    .default_effort
                    .as_deref()
                    .filter(|e| valid.iter().any(|o| o.value == *e))
                {
                    Some(d.to_string())
                } else {
                    valid.last().map(|o| o.value.clone())
                }
            }
            None => saved_effort.map(str::to_string).or_else(|| self.default_effort.clone()),
        };

        (model, effort)
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub url: String,
    pub bearer_token: String,
}

impl McpServerConfig {
    pub fn to_acp_json(&self) -> Value {
        json!({
            "type": "http",
            "name": self.name,
            "url": self.url,
            "headers": [
                {
                    "name": "Authorization",
                    "value": format!("Bearer {}", self.bearer_token)
                }
            ]
        })
    }
}

pub fn build_session_new_request(
    id: u64,
    cwd: &str,
    mcp_server: Option<&McpServerConfig>,
) -> Value {
    let mcp_servers: Vec<Value> = mcp_server
        .map(|s| vec![s.to_acp_json()])
        .unwrap_or_default();
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": mcp_servers
        }
    })
}

pub fn build_session_load_request(
    id: u64,
    session_id: &str,
    cwd: &str,
    mcp_server: Option<&McpServerConfig>,
) -> Value {
    let mcp_servers: Vec<Value> = mcp_server
        .map(|s| vec![s.to_acp_json()])
        .unwrap_or_default();
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/load",
        "params": {
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": mcp_servers
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptImage {
    pub mime_type: String,
    pub data_base64: String,
}

pub fn build_session_prompt_request(id: u64, session_id: &str, text: &str) -> Value {
    build_session_prompt_request_with_images(id, session_id, text, &[])
}

pub fn build_session_prompt_request_with_images(
    id: u64,
    session_id: &str,
    text: &str,
    images: &[PromptImage],
) -> Value {
    let mut prompt_blocks: Vec<Value> = Vec::with_capacity(images.len() + 1);
    for img in images {
        prompt_blocks.push(json!({
            "type": "image",
            "data": img.data_base64,
            "mimeType": img.mime_type,
        }));
    }
    prompt_blocks.push(json!({
        "type": "text",
        "text": text,
    }));

    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": prompt_blocks,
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

pub fn build_session_close_request(id: u64, session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/close",
        "params": {
            "sessionId": session_id
        }
    })
}

pub fn build_session_set_config_option_request(
    id: u64,
    session_id: &str,
    config_id: &str,
    value: &str,
) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_config_option",
        "params": {
            "sessionId": session_id,
            "configId": config_id,
            "value": value
        }
    })
}

fn parse_select_options(arr: &[Value]) -> Vec<AcpSelectOption> {
    arr.iter()
        .filter_map(|item| {
            let value = item.get("value")?.as_str()?.to_string();
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&value)
                .to_string();
            Some(AcpSelectOption { value, name })
        })
        .collect()
}

fn effort_display_name(level: &str) -> &'static str {
    match level {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra",
        _ => "Default",
    }
}

/// Parses `configOptions` and `models.availableModels` from an ACP `session/new` response.
pub fn parse_config_catalog(session_new_result: &Value) -> AcpConfigCatalog {
    let mut catalog = AcpConfigCatalog::default();

    if let Some(config_opts) = session_new_result
        .get("configOptions")
        .or_else(|| session_new_result.get("config_options"))
        .and_then(|v| v.as_array())
    {
        for opt in config_opts {
            let id = opt.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let current = opt
                .get("currentValue")
                .or_else(|| opt.get("current_value"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let options = opt
                .get("options")
                .and_then(|v| v.as_array())
                .map(|a| parse_select_options(a))
                .unwrap_or_default();

            match id {
                "model" => {
                    catalog.models = options;
                    catalog.default_model = current;
                }
                "thought_level" | "effort" | "reasoning_effort" => {
                    catalog.fallback_efforts = options;
                    catalog.default_effort = current;
                }
                _ => {}
            }
        }
    }

    // Derive exact supported effort levels per model from `models.availableModels` when present
    if let Some(avail) = session_new_result
        .pointer("/models/availableModels")
        .and_then(|v| v.as_array())
    {
        let avail_ids: Vec<&str> = avail
            .iter()
            .filter_map(|m| m.get("modelId").and_then(|v| v.as_str()))
            .collect();

        if !avail_ids.is_empty() && !catalog.models.is_empty() {
            let ordered_levels = ["low", "medium", "high", "xhigh"];
            for model in &catalog.models {
                let mut supported = Vec::new();
                for level in ordered_levels {
                    let candidate = format!("{}-{level}", model.value);
                    if avail_ids.iter().any(|&id| id == candidate) {
                        let name = catalog
                            .fallback_efforts
                            .iter()
                            .find(|o| o.value == level)
                            .map(|o| o.name.clone())
                            .unwrap_or_else(|| effort_display_name(level).to_string());
                        supported.push(AcpSelectOption {
                            value: level.to_string(),
                            name,
                        });
                    }
                }
                catalog.efforts_by_model.insert(model.value.clone(), supported);
            }
        }
    }

    catalog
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

fn is_tutor_memory_mcp_tool(tool_name: &str, tool_title: &str) -> bool {
    let matches_token = |s: &str| {
        let lower = s.to_lowercase();
        let known = [
            "memory_list",
            "memory_add",
            "memory_update",
            "memory_delete",
            "subquestion_list",
            "subquestion_set_familiarity",
        ];
        lower.contains("tutor_memory") || known.iter().any(|k| lower == *k || lower.ends_with(k))
    };
    matches_token(tool_name) || matches_token(tool_title)
}

/// Safely resolves a `session/request_permission` request from the ACP server:
/// allows read-only operations, safe read-only workspace inspection commands, and calls to our
/// built-in `tutor_memory` MCP server; otherwise rejects/cancels.
pub fn build_permission_response(id: &Value, params: &Value) -> Value {
    let tool_kind = params
        .pointer("/toolCall/kind")
        .and_then(|v| v.as_str())
        .unwrap_or("read");
    let tool_name = params
        .pointer("/toolCall/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let tool_title = params
        .pointer("/toolCall/title")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let is_safe_read = if is_tutor_memory_mcp_tool(tool_name, tool_title) {
        true
    } else {
        match tool_kind {
            "read" | "search" | "fetch" | "think" | "other" => true,
            "execute" if tool_name == "run_command" => params
                .pointer("/toolCall/args/CommandLine")
                .or_else(|| params.pointer("/toolCall/rawInput/CommandLine"))
                .and_then(|v| v.as_str())
                .is_some_and(is_safe_readonly_command),
            _ => false,
        }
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
