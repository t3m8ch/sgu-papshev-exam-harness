use laravel::http::{Json, Response};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::db::models::{MEMORY_CATEGORIES, familiarity_label};
use crate::db::repo;

#[derive(Debug, Clone)]
pub struct McpAuthToken(pub String);

fn jsonrpc_ok(id: &Value, result: Value) -> Response {
    Response::new(Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })))
    .with_status(200)
}

fn jsonrpc_err(id: &Value, code: i64, message: &str) -> Response {
    Response::new(Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })))
    .with_status(200)
}

fn tool_ok(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text,
            }
        ],
        "isError": false
    })
}

fn tool_err(message: impl Into<String>) -> Value {
    let msg = message.into();
    json!({
        "content": [
            {
                "type": "text",
                "text": msg,
            }
        ],
        "isError": true
    })
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "memory_list",
                "description": "Прочитать сохранённые записи долговременной памяти о студенте (глобальные или по конкретному номеру вопроса 1..40).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "scope": {
                            "type": "string",
                            "enum": ["global", "question"],
                            "description": "Опциональный фильтр области: global или question."
                        },
                        "question_id": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 40,
                            "description": "Опциональный номер вопроса (1..40)."
                        }
                    }
                }
            },
            {
                "name": "memory_add",
                "description": "Сохранить новую запись в долговременную память о студенте: личную мнемонику/ментальную модель (mnemonic), устойчивый пробел/путаницу (weak_spot), предпочтение стиля обучения (preference) или кросс-билетную связку/договорённость (bridge). Не сохраняй пересказ конспекта, числовые оценки 0/1/2 или опечатки голосовой диктовки.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "scope": {
                            "type": "string",
                            "enum": ["global", "question"],
                            "description": "'global' — для стиля обучения и общих связок на весь курс; 'question' — для мнемоник и пробелов по конкретному вопросу."
                        },
                        "question_id": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 40,
                            "description": "Номер вопроса (1..40). Обязателен при scope='question', не указывается при scope='global'."
                        },
                        "category": {
                            "type": "string",
                            "enum": ["mnemonic", "weak_spot", "preference", "bridge"],
                            "description": "Категория записи."
                        },
                        "content": {
                            "type": "string",
                            "description": "Краткая, ёмкая формулировка (1–3 предложения, до 800 символов)."
                        }
                    },
                    "required": ["scope", "category", "content"]
                }
            },
            {
                "name": "memory_update",
                "description": "Обновить существующую запись памяти по её id (например, когда студент уточнил свою мнемонику или формулировку, чтобы не плодить дубликаты).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "ID существующей записи памяти."
                        },
                        "content": {
                            "type": "string",
                            "description": "Обновлённый текст записи (1–3 предложения)."
                        },
                        "category": {
                            "type": "string",
                            "enum": ["mnemonic", "weak_spot", "preference", "bridge"],
                            "description": "Опциональная новая категория."
                        }
                    },
                    "required": ["id", "content"]
                }
            },
            {
                "name": "memory_delete",
                "description": "Удалить устаревшую запись памяти по её id (например, когда устойчивый пробел weak_spot уверенно закрыт).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "ID записи памяти для удаления."
                        }
                    },
                    "required": ["id"]
                }
            },
            {
                "name": "subquestion_list",
                "description": "Получить актуальный список подвопросов указанного вопроса (1..40) и их текущую степень изученности (0 — не знаком, 1 — поверхностно, 2 — глубоко).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "question_id": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 40,
                            "description": "Номер вопроса (1..40)."
                        }
                    },
                    "required": ["question_id"]
                }
            },
            {
                "name": "subquestion_set_familiarity",
                "description": "Обновить степень изученности конкретного подвопроса (например '7.2' или '21.3') на уровень 0 (не знаком), 1 (поверхностно) или 2 (глубоко). Вызывай после реальной проверки ответа студента в квизе/тренировке или по прямой просьбе студента.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "subquestion_id": {
                            "type": "string",
                            "description": "ID подвопроса, например '7.1', '7.5', '21.3'."
                        },
                        "level": {
                            "type": "integer",
                            "enum": [0, 1, 2],
                            "description": "Новый уровень: 0 — не знаком, 1 — поверхностно, 2 — глубоко."
                        },
                        "reason": {
                            "type": "string",
                            "description": "Опциональное краткое обоснование оценки."
                        }
                    },
                    "required": ["subquestion_id", "level"]
                }
            }
        ]
    })
}

async fn execute_tool(name: &str, args: &Value) -> Value {
    match name {
        "memory_list" => {
            let scope = args.get("scope").and_then(|v| v.as_str());
            if let Some(sc) = scope
                && !matches!(sc, "global" | "question")
            {
                return tool_err("Invalid scope: expected 'global' or 'question'");
            }
            let question_id = args.get("question_id").and_then(|v| v.as_i64());
            match repo::list_tutor_memories_filtered(scope, question_id).await {
                Ok(rows) => tool_ok(json!({
                    "ok": true,
                    "count": rows.len(),
                    "memories": rows,
                })),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        "memory_add" => {
            let Some(scope) = args.get("scope").and_then(|v| v.as_str()) else {
                return tool_err("Missing required field 'scope' ('global' or 'question')");
            };
            if !matches!(scope, "global" | "question") {
                return tool_err("Invalid scope: expected 'global' or 'question'");
            }
            let Some(category) = args.get("category").and_then(|v| v.as_str()) else {
                return tool_err("Missing required field 'category'");
            };
            if !MEMORY_CATEGORIES.contains(&category) {
                return tool_err(format!(
                    "Invalid category '{category}': expected one of {:?}",
                    MEMORY_CATEGORIES
                ));
            }
            let Some(content_raw) = args.get("content").and_then(|v| v.as_str()) else {
                return tool_err("Missing required field 'content'");
            };
            let content = content_raw.trim();
            if content.is_empty() {
                return tool_err("Field 'content' must not be empty");
            }
            if content.chars().count() > 1_000 {
                return tool_err("Field 'content' is too long (max 1000 chars)");
            }

            let question_id = args.get("question_id").and_then(|v| v.as_i64());
            let resolved_qid = if scope == "question" {
                match question_id {
                    Some(qid) if (1..=40).contains(&qid) => Some(qid),
                    _ => {
                        return tool_err(
                            "Field 'question_id' (integer 1..40) is required when scope='question'",
                        );
                    }
                }
            } else {
                None
            };

            match repo::create_tutor_memory(scope, resolved_qid, category, content).await {
                Ok(created) => tool_ok(json!({
                    "ok": true,
                    "memory": created,
                })),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        "memory_update" => {
            let Some(id) = args.get("id").and_then(|v| v.as_i64()).filter(|&i| i > 0) else {
                return tool_err("Missing or invalid required field 'id'");
            };
            let Some(content_raw) = args.get("content").and_then(|v| v.as_str()) else {
                return tool_err("Missing required field 'content'");
            };
            let content = content_raw.trim();
            if content.is_empty() {
                return tool_err("Field 'content' must not be empty");
            }
            if content.chars().count() > 1_000 {
                return tool_err("Field 'content' is too long (max 1000 chars)");
            }
            let category = args.get("category").and_then(|v| v.as_str());
            if let Some(cat) = category
                && !MEMORY_CATEGORIES.contains(&cat)
            {
                return tool_err(format!(
                    "Invalid category '{cat}': expected one of {:?}",
                    MEMORY_CATEGORIES
                ));
            }

            match repo::update_tutor_memory(id, content, category).await {
                Ok(Some(updated)) => tool_ok(json!({
                    "ok": true,
                    "memory": updated,
                })),
                Ok(None) => tool_err(format!("Memory #{id} not found")),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        "memory_delete" => {
            let Some(id) = args.get("id").and_then(|v| v.as_i64()).filter(|&i| i > 0) else {
                return tool_err("Missing or invalid required field 'id'");
            };
            match repo::delete_tutor_memory(id).await {
                Ok(true) => tool_ok(json!({
                    "ok": true,
                    "deleted_id": id,
                })),
                Ok(false) => tool_err(format!("Memory #{id} not found")),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        "subquestion_list" => {
            let Some(qid) = args
                .get("question_id")
                .and_then(|v| v.as_i64())
                .filter(|id| (1..=40).contains(id))
            else {
                return tool_err("Missing or invalid required field 'question_id' (integer 1..40)");
            };
            match repo::get_question_with_subs(qid).await {
                Ok(Some(q)) => {
                    let subs: Vec<Value> = q
                        .subquestions
                        .iter()
                        .map(|s| {
                            json!({
                                "id": s.id,
                                "title": s.title,
                                "is_structure": s.is_structure,
                                "familiarity": s.familiarity,
                                "label": familiarity_label(s.familiarity),
                            })
                        })
                        .collect();
                    tool_ok(json!({
                        "ok": true,
                        "question_id": q.id,
                        "title": q.title,
                        "surf_pct": q.surf_pct,
                        "deep_pct": q.deep_pct,
                        "subquestions": subs,
                    }))
                }
                Ok(None) => tool_err(format!("Question #{qid} not found")),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        "subquestion_set_familiarity" => {
            let Some(sub_id) = args
                .get("subquestion_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return tool_err("Missing required field 'subquestion_id' (e.g. '7.2')");
            };
            let Some(level) = args
                .get("level")
                .and_then(|v| v.as_i64())
                .filter(|&l| (0..=2).contains(&l))
            else {
                return tool_err("Missing or invalid required field 'level' (must be 0, 1, or 2)");
            };
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            match repo::update_subquestion_familiarity(sub_id, level).await {
                Ok(Some(updated)) => {
                    let q_progress = repo::get_question_with_subs(updated.question_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|q| {
                            json!({
                                "question_id": q.id,
                                "surf_pct": q.surf_pct,
                                "deep_pct": q.deep_pct,
                            })
                        });
                    tool_ok(json!({
                        "ok": true,
                        "subquestion_id": updated.id,
                        "title": updated.title,
                        "level": updated.familiarity,
                        "label": familiarity_label(updated.familiarity),
                        "reason": reason,
                        "question_progress": q_progress,
                    }))
                }
                Ok(None) => tool_err(format!("Subquestion '{sub_id}' not found")),
                Err(err) => tool_err(format!("DB error: {err}")),
            }
        }
        other => tool_err(format!("Unknown tool: {other}")),
    }
}

pub async fn handle(token: Inject<McpAuthToken>, request: Request) -> laravel::Result<Response> {
    let provided = request.bearer_token().unwrap_or("");
    if provided.is_empty() || provided != token.0 {
        return Ok(Response::new(Json(json!({
            "error": "Unauthorized"
        })))
        .with_status(401));
    }

    let bytes = request.content().or_abort(400)?;
    let body: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(_) => return Ok(jsonrpc_err(&Value::Null, -32700, "Parse error")),
    };

    let id = body.get("id").cloned();
    let method = body
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let params = body.get("params").cloned().unwrap_or(Value::Null);

    // JSON-RPC notifications (no `id`) receive 202 Accepted
    let Some(req_id) = id.filter(|v| !v.is_null()) else {
        return Ok(Response::new("").with_status(202));
    };

    let resp = match method {
        "server/discover" => jsonrpc_ok(
            &req_id,
            json!({
                "serverInfo": {
                    "name": "tutor_memory",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "tools": {}
                }
            }),
        ),
        "initialize" => {
            let client_proto = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2025-03-26");
            jsonrpc_ok(
                &req_id,
                json!({
                    "protocolVersion": client_proto,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "tutor_memory",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
        }
        "ping" => jsonrpc_ok(&req_id, json!({})),
        "tools/list" => jsonrpc_ok(&req_id, tool_definitions()),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let result = execute_tool(tool_name, &args).await;
            jsonrpc_ok(&req_id, result)
        }
        _ => jsonrpc_err(&req_id, -32601, &format!("Method not found: {method}")),
    };

    Ok(resp)
}
