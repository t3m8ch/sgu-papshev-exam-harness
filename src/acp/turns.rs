use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use laravel::http::Json;
use laravel::http::sse::{Event, EventStream};
use pulldown_cmark::{Event as MdEvent, Options, Parser, html as md_html};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

use crate::acp::client::AcpManager;
use crate::acp::protocol::{PromptImage, StreamEvent};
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
    pub message_id: Option<i64>,
    pub error: Option<String>,
}

struct TurnState {
    snapshot: TurnSnapshot,
    notify: Arc<Notify>,
    cancel_notify: Arc<Notify>,
    cancelled: bool,
    local_session_id: String,
    acp_session_id: Option<String>,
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
    pub fn create_turn(&self, turn_id: &str, local_session_id: &str) {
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
                    message_id: None,
                    error: None,
                },
                notify: Arc::new(Notify::new()),
                cancel_notify: Arc::new(Notify::new()),
                cancelled: false,
                local_session_id: local_session_id.to_string(),
                acp_session_id: None,
            },
        );
    }

    pub fn cancel_handle(&self, turn_id: &str) -> Option<Arc<Notify>> {
        let guard = self.turns.lock().expect("turns lock");
        guard.get(turn_id).map(|s| Arc::clone(&s.cancel_notify))
    }

    pub fn is_cancelled(&self, turn_id: &str) -> bool {
        let guard = self.turns.lock().expect("turns lock");
        guard.get(turn_id).is_some_and(|s| s.cancelled)
    }

    pub fn set_acp_session_id(&self, turn_id: &str, acp_session_id: &str) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.acp_session_id = Some(acp_session_id.to_string());
        }
    }

    /// Marks the turn cancelled, wakes any awaiting task, and returns the attached ACP session ID (if any).
    pub fn cancel_turn(&self, turn_id: &str) -> Option<Option<String>> {
        let mut guard = self.turns.lock().expect("turns lock");
        let state = guard.get_mut(turn_id)?;
        state.cancelled = true;
        state.cancel_notify.notify_waiters();
        Some(state.acp_session_id.clone())
    }

    /// Cancels all currently streaming turns for a given local session ID and returns their ACP session IDs.
    pub fn cancel_session_turns(&self, local_session_id: &str) -> Vec<String> {
        let mut guard = self.turns.lock().expect("turns lock");
        let mut acp_sids = Vec::new();
        for state in guard.values_mut() {
            if state.local_session_id == local_session_id
                && state.snapshot.status == TurnStatus::Streaming
            {
                state.cancelled = true;
                state.cancel_notify.notify_waiters();
                if let Some(ref sid) = state.acp_session_id {
                    acp_sids.push(sid.clone());
                }
            }
        }
        acp_sids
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

    pub fn mark_done(
        &self,
        turn_id: &str,
        final_markdown: String,
        final_html: String,
        message_id: Option<i64>,
    ) {
        let mut guard = self.turns.lock().expect("turns lock");
        if let Some(state) = guard.get_mut(turn_id) {
            state.snapshot.status = TurnStatus::Done;
            state.snapshot.raw_text = final_markdown;
            state.snapshot.final_html = Some(final_html);
            state.snapshot.message_id = message_id;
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

fn is_session_not_found_error(err: &str) -> bool {
    let lower = err.to_lowercase();
    lower.contains("session not found") || lower.contains("unknown session")
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_acp_turn(
    acp: Arc<AcpManager>,
    turns: Arc<TurnRegistry>,
    turn_id: String,
    local_session_id: String,
    existing_acp_session_id: Option<String>,
    prompt_text: String,
    prompt_images: Vec<PromptImage>,
    mut recovery_prompt: Option<String>,
    question_id: i64,
    record_study_event: bool,
) {
    turns.create_turn(&turn_id, &local_session_id);
    let cancel_notify = turns
        .cancel_handle(&turn_id)
        .unwrap_or_else(|| Arc::new(Notify::new()));

    laravel::task::spawn(async move {
        let finish_cancelled = |full_text: String,
                                acp: Arc<AcpManager>,
                                turns: Arc<TurnRegistry>,
                                turn_id: String,
                                local_session_id: String,
                                acp_sid: Option<String>| async move {
            if let Some(sid) = acp_sid {
                acp.cancel_session(&sid).await;
            }
            let final_text = if full_text.trim().is_empty() {
                "_(Генерация остановлена)_".to_string()
            } else {
                format!("{}\n\n_(Генерация остановлена)_", full_text.trim_end())
            };
            let saved_id = repo::append_acp_message(&local_session_id, "assistant", &final_text)
                .await
                .ok()
                .map(|m| m.id);
            let rendered = markdown_to_html(&final_text);
            turns.mark_done(&turn_id, final_text, rendered, saved_id);
        };

        if turns.is_cancelled(&turn_id) {
            finish_cancelled(
                String::new(),
                acp,
                turns,
                turn_id,
                local_session_id,
                existing_acp_session_id,
            )
            .await;
            return;
        }

        let (mut acp_sid, mut active_prompt, mut used_recovery) = match existing_acp_session_id {
            Some(sid) if !sid.is_empty() => {
                if acp.is_session_loaded(&sid).await {
                    (sid, prompt_text, false)
                } else {
                    match acp.load_session(&sid).await {
                        Ok(()) => (sid, prompt_text, false),
                        Err(load_err) => {
                            if turns.is_cancelled(&turn_id) {
                                finish_cancelled(
                                    String::new(),
                                    acp,
                                    turns,
                                    turn_id,
                                    local_session_id,
                                    None,
                                )
                                .await;
                                return;
                            }
                            tracing::info!(
                                target: "acp::turns",
                                "ACP session/load failed for {sid} ({load_err}); creating a fresh session with SQLite history"
                            );
                            match acp.create_session().await {
                                Ok(new_sid) => {
                                    let _ = repo::update_acp_external_session_id(
                                        &local_session_id,
                                        &new_sid,
                                    )
                                    .await;
                                    let fallback = recovery_prompt.take().unwrap_or(prompt_text);
                                    (new_sid, fallback, true)
                                }
                                Err(err) => {
                                    let msg =
                                        format!("Ошибка подключения к ACP Antigravity: {err}");
                                    let _ = repo::append_acp_message(
                                        &local_session_id,
                                        "error",
                                        &msg,
                                    )
                                    .await;
                                    turns.mark_error(&turn_id, html_escape(&msg));
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            _ => match acp.create_session().await {
                Ok(sid) => {
                    let _ = repo::update_acp_external_session_id(&local_session_id, &sid).await;
                    (sid, prompt_text, true)
                }
                Err(err) => {
                    let msg = format!("Ошибка подключения к ACP Antigravity: {err}");
                    let _ = repo::append_acp_message(&local_session_id, "error", &msg).await;
                    turns.mark_error(&turn_id, html_escape(&msg));
                    return;
                }
            },
        };

        turns.set_acp_session_id(&turn_id, &acp_sid);
        if turns.is_cancelled(&turn_id) {
            finish_cancelled(
                String::new(),
                acp,
                turns,
                turn_id,
                local_session_id,
                Some(acp_sid),
            )
            .await;
            return;
        }

        loop {
            turns.set_acp_session_id(&turn_id, &acp_sid);
            if let Ok((saved_model, saved_effort)) = repo::get_acp_model_preferences().await
                && (saved_model.is_some() || saved_effort.is_some())
            {
                let (eff_model, eff_effort) = match acp.cached_catalog() {
                    Some(cat) => {
                        cat.resolve_selection(saved_model.as_deref(), saved_effort.as_deref())
                    }
                    None => (saved_model, saved_effort),
                };
                acp.apply_session_config(&acp_sid, eff_model.as_deref(), eff_effort.as_deref())
                    .await;
            }
            let mut rx: mpsc::UnboundedReceiver<StreamEvent> = match acp
                .send_prompt_with_images(&acp_sid, active_prompt.clone(), prompt_images.clone())
                .await
            {
                    Ok(rx) => rx,
                    Err(err) => {
                        let msg = format!("Не удалось отправить запрос в ACP: {err}");
                        let _ = repo::append_acp_message(&local_session_id, "error", &msg).await;
                        turns.mark_error(&turn_id, html_escape(&msg));
                        return;
                    }
                };

            let mut full_text = String::new();
            let mut should_retry_with_new_session = false;

            loop {
                let notified = cancel_notify.notified();
                tokio::pin!(notified);
                if turns.is_cancelled(&turn_id) {
                    drop(rx);
                    finish_cancelled(
                        full_text,
                        acp,
                        turns,
                        turn_id,
                        local_session_id,
                        Some(acp_sid),
                    )
                    .await;
                    return;
                }

                let next_ev = tokio::select! {
                    biased;
                    _ = &mut notified => {
                        drop(rx);
                        finish_cancelled(
                            full_text,
                            acp,
                            turns,
                            turn_id,
                            local_session_id,
                            Some(acp_sid),
                        )
                        .await;
                        return;
                    }
                    ev = rx.recv() => ev,
                };

                let Some(ev) = next_ev else {
                    break;
                };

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
                        let saved_id =
                            repo::append_acp_message(&local_session_id, "assistant", &final_text)
                                .await
                                .ok()
                                .map(|m| m.id);
                        if record_study_event {
                            let _ = repo::record_study_event(
                                question_id,
                                None,
                                "ai_session",
                                None,
                                None,
                            )
                            .await;
                        }
                        let rendered = markdown_to_html(&final_text);
                        turns.mark_done(&turn_id, final_text, rendered, saved_id);
                        return;
                    }
                    StreamEvent::Error(err) => {
                        if turns.is_cancelled(&turn_id) {
                            finish_cancelled(
                                full_text,
                                acp,
                                turns,
                                turn_id,
                                local_session_id,
                                Some(acp_sid),
                            )
                            .await;
                            return;
                        }
                        if full_text.is_empty()
                            && !used_recovery
                            && is_session_not_found_error(&err)
                        {
                            tracing::info!(
                                target: "acp::turns",
                                "ACP returned Session not found for {acp_sid}; recreating session with SQLite history"
                            );
                            acp.invalidate_session(&acp_sid).await;
                            match acp.create_session().await {
                                Ok(new_sid) => {
                                    let _ = repo::update_acp_external_session_id(
                                        &local_session_id,
                                        &new_sid,
                                    )
                                    .await;
                                    acp_sid = new_sid;
                                    if let Some(fallback) = recovery_prompt.take() {
                                        active_prompt = fallback;
                                    }
                                    used_recovery = true;
                                    should_retry_with_new_session = true;
                                    break;
                                }
                                Err(create_err) => {
                                    let msg = format!(
                                        "Не удалось пересоздать сессию ACP: {create_err}"
                                    );
                                    let _ = repo::append_acp_message(
                                        &local_session_id,
                                        "error",
                                        &msg,
                                    )
                                    .await;
                                    turns.mark_error(&turn_id, html_escape(&msg));
                                    return;
                                }
                            }
                        }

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

            if !should_retry_with_new_session {
                return;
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
                    let message_id = snap.message_id;
                    sse.send(Event::new(
                        "done",
                        Json(json!({ "html": html, "markdown": markdown, "message_id": message_id })),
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
