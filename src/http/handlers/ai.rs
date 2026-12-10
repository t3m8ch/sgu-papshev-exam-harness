use std::sync::Arc;

use laravel::http::sse::EventStream;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::view::View;
use uuid::Uuid;

use crate::acp::client::AcpManager;
use crate::acp::prompts::{
    TutorMode, build_ask_followup_prompt, build_ask_prompt, build_followup_prompt,
    build_initial_prompt, build_recovery_prompt, decode_user_message_meta,
    encode_user_message_with_quote, encode_user_message_with_quote_ref,
};
use crate::acp::protocol::{AcpConfigCatalog, AcpSelectOption, AcpStatus};
use crate::acp::turns::{TurnRegistry, spawn_acp_turn, sse_for_turn};
use crate::db::models::AcpSessionRow;
use crate::db::repo;
use crate::domain::typst_render::extract_question_notes_text;
use crate::http::handlers::questions::{RenderedAiMessage, render_ai_message, render_ai_messages};

#[laravel::input]
pub struct StartAiInput {
    pub mode: Option<String>,
    pub subquestion_id: Option<String>,
}

#[laravel::input]
pub struct AskQuestionInput {
    pub message: Option<String>,
    pub quote: Option<String>,
    pub session_id: Option<String>,
}

#[laravel::input]
pub struct SendMessageInput {
    pub message: Option<String>,
    pub quote: Option<String>,
    pub quote_msg_id: Option<String>,
}

#[laravel::input]
pub struct EditMessageInput {
    pub message: Option<String>,
}

#[laravel::input]
pub struct UpdateAcpConfigInput {
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AcpConfigView {
    pub loaded: bool,
    pub available: bool,
    pub models: Vec<AcpSelectOption>,
    pub selected_model: String,
    pub efforts: Vec<AcpSelectOption>,
    pub selected_effort: String,
    pub error: Option<String>,
}

fn config_view_from_catalog(
    catalog: &AcpConfigCatalog,
    saved_model: Option<&str>,
    saved_effort: Option<&str>,
) -> AcpConfigView {
    let (model, effort) = catalog.resolve_selection(saved_model, saved_effort);
    let efforts = model
        .as_deref()
        .map(|m| catalog.efforts_for_model(m).to_vec())
        .unwrap_or_else(|| catalog.fallback_efforts.clone());
    AcpConfigView {
        loaded: true,
        available: !catalog.models.is_empty(),
        models: catalog.models.clone(),
        selected_model: model.unwrap_or_default(),
        efforts,
        selected_effort: effort.unwrap_or_default(),
        error: None,
    }
}

pub async fn build_cached_acp_config_view(acp: &AcpManager) -> AcpConfigView {
    let Some(catalog) = acp.cached_catalog() else {
        return AcpConfigView {
            loaded: false,
            available: false,
            models: Vec::new(),
            selected_model: String::new(),
            efforts: Vec::new(),
            selected_effort: String::new(),
            error: None,
        };
    };
    let (saved_model, saved_effort) = repo::get_acp_model_preferences()
        .await
        .unwrap_or((None, None));
    config_view_from_catalog(&catalog, saved_model.as_deref(), saved_effort.as_deref())
}

pub async fn get_config(acp: Inject<AcpManager>) -> laravel::Result<View> {
    let acp_config = match acp.discover_catalog().await {
        Ok(catalog) => {
            let (saved_model, saved_effort) = repo::get_acp_model_preferences()
                .await
                .unwrap_or((None, None));
            config_view_from_catalog(&catalog, saved_model.as_deref(), saved_effort.as_deref())
        }
        Err(err) => AcpConfigView {
            loaded: true,
            available: false,
            models: Vec::new(),
            selected_model: String::new(),
            efforts: Vec::new(),
            selected_effort: String::new(),
            error: Some(err),
        },
    };

    Ok(view(
        "partials.acp_config",
        data! {
            acp_config,
        },
    ))
}

pub async fn update_config(acp: Inject<AcpManager>, request: Request) -> laravel::Result<View> {
    let input: UpdateAcpConfigInput = request.parse()?;
    let req_model = input
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let req_effort = input
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let acp_config = match acp.discover_catalog().await {
        Ok(catalog) => {
            let (resolved_model, resolved_effort) =
                catalog.resolve_selection(req_model, req_effort);
            repo::set_acp_model_preferences(
                resolved_model.as_deref(),
                resolved_effort.as_deref(),
            )
            .await?;
            config_view_from_catalog(
                &catalog,
                resolved_model.as_deref(),
                resolved_effort.as_deref(),
            )
        }
        Err(_) => {
            repo::set_acp_model_preferences(req_model, req_effort).await?;
            AcpConfigView {
                loaded: true,
                available: false,
                models: Vec::new(),
                selected_model: req_model.unwrap_or("").to_string(),
                efforts: Vec::new(),
                selected_effort: req_effort.unwrap_or("").to_string(),
                error: Some("Не удалось обновить список моделей ACP".to_string()),
            }
        }
    };

    Ok(view(
        "partials.acp_config",
        data! {
            acp_config,
        },
    ))
}

pub async fn status(acp: Inject<AcpManager>) -> laravel::Result<View> {
    let status = acp.health().await;
    let (connected, label, detail) = match status {
        AcpStatus::Connected {
            server_name,
            server_version,
        } => (
            true,
            format!("ACP: {server_name}"),
            format!("v{server_version}"),
        ),
        AcpStatus::Unavailable { reason } => (false, "ACP недоступен".to_string(), reason),
    };

    Ok(view(
        "partials.acp_status",
        data! {
            connected,
            label,
            detail,
        },
    ))
}

pub async fn start_session(
    Params(question_id): Params<i64>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
    request: Request,
) -> laravel::Result<View> {
    let input: StartAiInput = request.parse()?;
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;

    let mode = TutorMode::from_param(input.mode.as_deref().unwrap_or("explain_surface"));
    let sub_id_clean = input
        .subquestion_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_sub =
        sub_id_clean.and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));

    let all_questions = repo::list_questions_with_subs().await?;
    let memories = repo::list_relevant_memories_for_question(question_id).await?;
    let base_path = laravel::config().app.base_path.clone();
    let notes_text =
        extract_question_notes_text(&question.title, &question.source_files, &base_path);
    let (user_label, full_prompt) = build_initial_prompt(
        &question,
        target_sub,
        mode,
        &notes_text,
        &all_questions,
        &memories,
    );

    let local_session_id = Uuid::new_v4().to_string();
    let session = repo::create_acp_session(
        &local_session_id,
        question_id,
        sub_id_clean,
        mode.as_str(),
        None,
    )
    .await?;

    repo::append_acp_message(&session.id, "user", &user_label).await?;

    let acp_config = build_cached_acp_config_view(&acp).await;
    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        None,
        full_prompt,
        None,
        question_id,
        true,
    );

    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let ai_messages = render_ai_messages(repo::list_acp_messages(&session.id).await?);

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Some(session),
            ai_messages,
            active_turn_id => Some(turn_id),
            selected_sub => sub_id_clean.unwrap_or(""),
            acp_config,
        },
    ))
}

pub async fn ask_question(
    Params(question_id): Params<i64>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
    request: Request,
) -> laravel::Result<View> {
    let input: AskQuestionInput = request.parse()?;
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;

    let quote_clean = input
        .quote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let message_clean = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let user_question = match (message_clean, quote_clean) {
        (Some(m), _) => m.to_string(),
        (None, Some(_)) => "Объясни этот фрагмент конспекта простыми словами.".to_string(),
        (None, None) => return Err(laravel::abort(422)),
    };

    // Reuse an active `ask` session on the same question when provided, otherwise create a fresh `ask` session
    let reusable_session = match input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(sid) => repo::get_acp_session(sid)
            .await?
            .filter(|s| s.question_id == question_id && s.mode == TutorMode::Ask.as_str()),
        None => None,
    };

    let (session, prompt_text, recovery_prompt, record_event) =
        if let Some(existing) = reusable_session {
            let prior_messages = repo::list_acp_messages(&existing.id).await?;
            let stored_msg = encode_user_message_with_quote(quote_clean, &user_question);
            repo::append_acp_message(&existing.id, "user", &stored_msg).await?;

            let all_questions = repo::list_questions_with_subs().await?;
            let memories = repo::list_relevant_memories_for_question(question_id).await?;
            let base_path = laravel::config().app.base_path.clone();
            let notes_text =
                extract_question_notes_text(&question.title, &question.source_files, &base_path);
            let rebuilt = build_recovery_prompt(
                &question,
                None,
                TutorMode::Ask,
                &notes_text,
                &all_questions,
                &memories,
                &prior_messages,
                &user_question,
                quote_clean,
            );

            if existing.acp_session_id.is_some() {
                let followup =
                    build_ask_followup_prompt(&question, &user_question, quote_clean, false);
                (existing, followup, Some(rebuilt), false)
            } else {
                (existing, rebuilt, None, false)
            }
        } else {
            let all_questions = repo::list_questions_with_subs().await?;
            let memories = repo::list_relevant_memories_for_question(question_id).await?;
            let base_path = laravel::config().app.base_path.clone();
            let notes_text =
                extract_question_notes_text(&question.title, &question.source_files, &base_path);
            let (stored_display, full_prompt) = build_ask_prompt(
                &question,
                &user_question,
                quote_clean,
                &notes_text,
                &all_questions,
                &memories,
            );

            let local_session_id = Uuid::new_v4().to_string();
            let created = repo::create_acp_session(
                &local_session_id,
                question_id,
                None,
                TutorMode::Ask.as_str(),
                None,
            )
            .await?;
            repo::append_acp_message(&created.id, "user", &stored_display).await?;
            (created, full_prompt, None, true)
        };

    let acp_config = build_cached_acp_config_view(&acp).await;
    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        session.acp_session_id.clone(),
        prompt_text,
        recovery_prompt,
        question_id,
        record_event,
    );

    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let ai_messages = render_ai_messages(repo::list_acp_messages(&session.id).await?);

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Some(session),
            ai_messages,
            active_turn_id => Some(turn_id),
            selected_sub => "",
            acp_config,
        },
    ))
}

pub async fn load_session(
    Params((question_id, session_id)): Params<(i64, String)>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;
    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let active_session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let ai_messages = render_ai_messages(repo::list_acp_messages(&active_session.id).await?);
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Some(active_session),
            ai_messages,
            active_turn_id => Option::<String>::None,
            selected_sub => "",
            acp_config,
        },
    ))
}

pub async fn clear_session(
    Params((question_id, _session_id)): Params<(i64, String)>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;

    // Preserve the previous chat in SQLite so the user can return to it from the chat history list
    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Option::<AcpSessionRow>::None,
            ai_messages => Vec::<RenderedAiMessage>::new(),
            active_turn_id => Option::<String>::None,
            selected_sub => "",
            acp_config,
        },
    ))
}

pub async fn delete_session(
    Params((question_id, session_id)): Params<(i64, String)>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;

    repo::delete_acp_session(question_id, &session_id).await?;
    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Option::<AcpSessionRow>::None,
            ai_messages => Vec::<RenderedAiMessage>::new(),
            active_turn_id => Option::<String>::None,
            selected_sub => "",
            acp_config,
        },
    ))
}

pub async fn send_message(
    Params(session_id): Params<String>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
    request: Request,
) -> laravel::Result<View> {
    let input: SendMessageInput = request.parse()?;
    let user_msg = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_abort(422)?
        .to_string();
    let quote_clean = input
        .quote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let quote_msg_id = input
        .quote_msg_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&id| id > 0);

    let session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let question = repo::get_question_with_subs(session.question_id)
        .await?
        .or_abort(404)?;

    let prior_messages = repo::list_acp_messages(&session.id).await?;
    let stored_msg = encode_user_message_with_quote_ref(quote_clean, quote_msg_id, &user_msg);
    let saved_user = repo::append_acp_message(&session.id, "user", &stored_msg).await?;
    let rendered_user = render_ai_message(saved_user);
    let mode = TutorMode::from_param(&session.mode);
    let quote_from_ai = quote_msg_id.is_some();

    let target_sub = session
        .subquestion_id
        .as_deref()
        .and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));
    let all_questions = repo::list_questions_with_subs().await?;
    let memories = repo::list_relevant_memories_for_question(question.id).await?;
    let base_path = laravel::config().app.base_path.clone();
    let notes_text =
        extract_question_notes_text(&question.title, &question.source_files, &base_path);
    let rebuilt = build_recovery_prompt(
        &question,
        target_sub,
        mode,
        &notes_text,
        &all_questions,
        &memories,
        &prior_messages,
        &user_msg,
        quote_clean,
    );

    let (prompt_text, recovery_prompt) = if session.acp_session_id.is_some() {
        let followup = if mode == TutorMode::Ask {
            build_ask_followup_prompt(&question, &user_msg, quote_clean, quote_from_ai)
        } else {
            build_followup_prompt(&question, &user_msg, quote_clean, quote_from_ai, mode)
        };
        (followup, Some(rebuilt))
    } else {
        (rebuilt, None)
    };

    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        session.acp_session_id.clone(),
        prompt_text,
        recovery_prompt,
        question.id,
        false,
    );

    Ok(view(
        "partials.ai_turn",
        data! {
            session_id => session.id,
            user_message => rendered_user,
            turn_id,
        },
    ))
}

pub async fn edit_message(
    Params((session_id, message_id)): Params<(String, i64)>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
    request: Request,
) -> laravel::Result<View> {
    let input: EditMessageInput = request.parse()?;
    let new_text = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_abort(422)?
        .to_string();

    let session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let question = repo::get_question_with_subs(session.question_id)
        .await?
        .or_abort(404)?;

    // Stop any currently streaming turn in this session before truncating and regenerating
    for active_acp_sid in turns.cancel_session_turns(&session.id) {
        acp.cancel_session(&active_acp_sid).await;
    }
    if let Some(ref old_acp_sid) = session.acp_session_id {
        acp.invalidate_session(old_acp_sid).await;
    }

    let existing_messages = repo::list_acp_messages(&session.id).await?;
    let target_msg = existing_messages
        .iter()
        .find(|m| m.id == message_id && m.role == "user")
        .or_abort(404)?;

    let decoded_orig = decode_user_message_meta(&target_msg.content);
    let orig_quote = decoded_orig.quote.as_deref();
    let new_stored =
        encode_user_message_with_quote_ref(orig_quote, decoded_orig.quote_msg_id, &new_text);

    let prior_messages: Vec<_> = existing_messages
        .iter()
        .filter(|m| m.id < message_id)
        .cloned()
        .collect();

    repo::edit_acp_user_message_and_truncate(&session.id, message_id, &new_stored)
        .await?
        .or_abort(404)?;

    let mode = TutorMode::from_param(&session.mode);
    let target_sub = session
        .subquestion_id
        .as_deref()
        .and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));
    let all_questions = repo::list_questions_with_subs().await?;
    let memories = repo::list_relevant_memories_for_question(question.id).await?;
    let base_path = laravel::config().app.base_path.clone();
    let notes_text =
        extract_question_notes_text(&question.title, &question.source_files, &base_path);

    let prompt_text = build_recovery_prompt(
        &question,
        target_sub,
        mode,
        &notes_text,
        &all_questions,
        &memories,
        &prior_messages,
        &new_text,
        orig_quote,
    );

    let acp_config = build_cached_acp_config_view(&acp).await;
    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        None,
        prompt_text,
        None,
        question.id,
        false,
    );

    let updated_session = repo::get_acp_session(&session.id).await?.or_abort(404)?;
    let sessions = repo::list_acp_session_summaries_for_question(question.id).await?;
    let ai_messages = render_ai_messages(repo::list_acp_messages(&session.id).await?);

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Some(updated_session),
            ai_messages,
            active_turn_id => Some(turn_id),
            selected_sub => session.subquestion_id.as_deref().unwrap_or(""),
            acp_config,
        },
    ))
}

pub async fn stream_turn(
    Params(turn_id): Params<String>,
    turns: Inject<TurnRegistry>,
) -> EventStream {
    sse_for_turn(Arc::from(turns), turn_id)
}

pub async fn cancel_turn(
    Params(turn_id): Params<String>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
) -> laravel::Result<laravel::http::Json<serde_json::Value>> {
    if let Some(Some(acp_sid)) = turns.cancel_turn(&turn_id) {
        acp.cancel_session(&acp_sid).await;
    }
    Ok(laravel::http::Json(serde_json::json!({ "ok": true })))
}
