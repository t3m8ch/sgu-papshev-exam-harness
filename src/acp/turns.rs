use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use laravel::http::Json;
use laravel::http::sse::{Event, EventStream};
use pulldown_cmark::{Event as MdEvent, Options, Parser, html as md_html};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

use crate::acp::client::AcpManager;
use crate::acp::protocol::StreamEvent;
use crate::db::repo;
use crate::domain::typst_render::html_escape;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnStatus {
    Streaming,
    Done,
    Error,
}

#[derive(Debug, Clone)]
pub struct TurnSnapshot {
    pub status: TurnStatus,
    pub raw_text: String,
    pub thought_text: String,
    pub tool_hint: Option<String>,
    pub final_html: Option<String>,
    pub error: Option<String>,
}

struct TurnState {
    snapshot: TurnSnapshot,
    notify: Arc<Notify>,
}

#[derive(Default)]
pub struct TurnRegistry {
    turns: Mutex<HashMap<String, TurnState>>,
}

impl std::fmt::Debug for TurnRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnRegistry").finish()
    }
}

impl TurnRegistry {
    pub fn create_turn(&self, turn_id: &str) {
        let mut guard = self.turns.lock().expect("turns lock");
        guard.insert(
            turn_id.to_string(),
            TurnState {
                snapshot: TurnSnapshot {
                    status: TurnStatus::Streaming,
                    raw_text: String::new(),
                    thought_text: String::new(),
                    tool_hint: None,
                    final_html: None,
                    error: None,
                },
                notify: Arc::new(Notify::new()),
            },
        );
    }

    pub fn append_chunk(&self, turn_id: &str, chunk: &str) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.raw_text.push_str(chunk);
            state.notify.notify_waiters();
        }
    }

    pub fn append_thought(&self, turn_id: &str, thought: &str) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.thought_text.push_str(thought);
            state.notify.notify_waiters();
        }
    }

    pub fn set_tool_hint(&self, turn_id: &str, tool: &str) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.tool_hint = Some(tool.to_string());
            state.notify.notify_waiters();
        }
    }

    pub fn mark_done(&self, turn_id: &str, final_html: String) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.status = TurnStatus::Done;
            state.snapshot.final_html = Some(final_html);
            state.notify.notify_waiters();
        }
    }

    pub fn mark_error(&self, turn_id: &str, error: String) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.status = TurnStatus::Error;
            state.snapshot.error = Some(error);
            state.notify.notify_waiters();
        }
    }

    pub fn snapshot(&self, turn_id: &str) -> Option<(TurnSnapshot, Arc<Notify>)> {
        let guard = self.turns.lock().expect("turns lock");
        guard
            .get(turn_id)
            .map(|s| (s.snapshot.clone(), Arc::clone(&s.notify)))
    }
}

pub fn markdown_to_html(md: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);

    let parser = Parser::new_ext(md, options).map(|event| match event {
        MdEvent::Html(raw) | MdEvent::InlineHtml(raw) => MdEvent::Text(raw),
        other => other,
    });

    let mut body = String::new();
    md_html::push_html(&mut body, parser);
    format!(r#"<div class="ai-markdown">{body}</div>"#)
}

pub fn spawn_acp_turn(
    acp: Arc<AcpManager>,
    turns: Arc<TurnRegistry>,
    turn_id: String,
    local_session_id: String,
    existing_acp_session_id: Option<String>,
    prompt_text: String,
    question_id: i64,
    record_study_event: bool,
) {
    turns.create_turn(&turn_id);

    laravel::task::spawn(async move {
        let acp_sid = match existing_acp_session_id {
            Some(sid) if !sid.is_empty() => sid,
            _ => match acp.create_session().await {
                Ok(sid) => {
                    let _ = repo::update_acp_external_session_id(&local_session_id, &sid).await;
                    sid
                }
                Err(err) => {
                    let msg = format!("Ошибка подключения к ACP Antigravity: {err}");
                    let _ = repo::append_acp_message(&local_session_id, "error", &msg).await;
                    turns.mark_error(&turn_id, msg);
                    return;
                }
            },
        };

        let mut rx: mpsc::UnboundedReceiver<StreamEvent> =
            match acp.send_prompt(&acp_sid, prompt_text).await {
                Ok(rx) => rx,
                Err(err) => {
                    let msg = format!("Не удалось отправить запрос в ACP: {err}");
                    let _ = repo::append_acp_message(&local_session_id, "error", &msg).await;
                    turns.mark_error(&turn_id, msg);
                    return;
                }
            };

        let mut full_text = String::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                StreamEvent::Chunk(chunk) => {
                    full_text.push_str(&chunk);
                    turns.append_chunk(&turn_id, &chunk);
                }
                StreamEvent::Thought(thought) => {
                    turns.append_thought(&turn_id, &thought);
                }
                StreamEvent::Tool(tool) => {
                    turns.set_tool_hint(&turn_id, &tool);
                }
                StreamEvent::Done(_) => {
                    let final_text = if full_text.trim().is_empty() {
                        "_(Агент завершил ответ без текста)_".to_string()
                    } else {
                        full_text.clone()
                    };
                    let _ = repo::append_acp_message(&local_session_id, "assistant", &final_text).await;
                    if record_study_event {
                        let _ = repo::record_study_event(question_id, None, "ai_session", None, None).await;
                    }
                    let rendered = markdown_to_html(&final_text);
                    turns.mark_done(&turn_id, rendered);
                    return;
                }
                StreamEvent::Error(err) => {
                    let msg = if full_text.trim().is_empty() {
                        format!("ACP ошибка: {err}")
                    } else {
                        format!("{full_text}\n\n_ACP прервано: {err}_")
                    };
                    let _ = repo::append_acp_message(&local_session_id, "error", &msg).await;
                    turns.mark_error(&turn_id, html_escape(&msg));
                    return;
                }
            }
        }
    });
}

pub fn sse_for_turn(turns: Arc<TurnRegistry>, turn_id: String) -> EventStream {
    EventStream::channel(async move |sse| {
        let mut sent_text_len = 0usize;
        let mut sent_thought_len = 0usize;
        let mut last_tool: Option<String> = None;

        loop {
            let Some((snap, notify)) = turns.snapshot(&turn_id) else {
                sse.send(Event::new(
                    "turn_error",
                    Json(json!({ "error": "Поток ответа не найден или устарел." })),
                ))
                .await?;
                break;
            };

            if snap.raw_text.len() > sent_text_len {
                let delta = &snap.raw_text[sent_text_len..];
                sent_text_len = snap.raw_text.len();
                sse.send(Event::new("chunk", Json(json!({ "text": delta }))))
                    .await?;
            }

            if snap.thought_text.len() > sent_thought_len {
                sent_thought_len = snap.thought_text.len();
                sse.send(Event::new(
                    "status",
                    Json(json!({ "label": "Анализирует конспект..." })),
                ))
                .await?;
            }

            if snap.tool_hint != last_tool
                && let Some(ref tool) = snap.tool_hint
            {
                last_tool = Some(tool.clone());
                sse.send(Event::new(
                    "status",
                    Json(json!({ "label": format!("Инструмент: {tool}") })),
                ))
                .await?;
            }

            match snap.status {
                TurnStatus::Done => {
                    let html = snap.final_html.unwrap_or_default();
                    let markdown = snap.raw_text;
                    sse.send(Event::new(
                        "done",
                        Json(json!({ "html": html, "markdown": markdown })),
                    ))
                    .await?;
                    break;
                }
                TurnStatus::Error => {
                    let err = snap.error.unwrap_or_else(|| "Неизвестная ошибка".to_string());
                    sse.send(Event::new("turn_error", Json(json!({ "error": err }))))
                        .await?;
                    break;
                }
                TurnStatus::Streaming => {
                    notify.notified().await;
                }
            }
        }
        Ok(())
    })
    .without_end_event()
}
