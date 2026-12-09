use std::sync::Arc;

use laravel::http::sse::EventStream;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::view::View;
use uuid::Uuid;

use crate::acp::client::AcpManager;
use crate::acp::prompts::{
    TutorMode, build_followup_prompt, build_initial_prompt,
};
use crate::acp::protocol::AcpStatus;
use crate::acp::turns::{TurnRegistry, spawn_acp_turn, sse_for_turn};
use crate::db::repo;
use crate::domain::typst_render::extract_question_notes_text;
use crate::http::handlers::questions::render_ai_messages;

#[laravel::input]
pub struct StartAiInput {
    pub mode: Option<String>,
    pub subquestion_id: Option<String>,
}

#[laravel::input]
pub struct SendMessageInput {
    pub message: Option<String>,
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
        AcpStatus::Unavailable { reason } => (
            false,
            "ACP недоступен".to_string(),
            reason,
        ),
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
    let target_sub = sub_id_clean.and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));

    let base_path = laravel::config().app.base_path.clone();
    let notes_text = extract_question_notes_text(&question.source_files, &base_path);
    let (user_label, full_prompt) =
        build_initial_prompt(&question, target_sub, mode, &notes_text);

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

    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        None,
        full_prompt,
        question_id,
        true,
    );

    let sessions = repo::list_acp_sessions_for_question(question_id).await?;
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
        },
    ))
}

pub async fn load_session(
    Params((question_id, session_id)): Params<(i64, String)>,
) -> laravel::Result<View> {
    let question = repo::get_question_with_subs(question_id)
        .await?
        .or_abort(404)?;
    let sessions = repo::list_acp_sessions_for_question(question_id).await?;
    let active_session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let ai_messages = render_ai_messages(repo::list_acp_messages(&active_session.id).await?);

    Ok(view(
        "partials.ai_panel",
        data! {
            question,
            sessions,
            active_session => Some(active_session),
            ai_messages,
            active_turn_id => Option::<String>::None,
            selected_sub => "",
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

    let session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let question = repo::get_question_with_subs(session.question_id)
        .await?
        .or_abort(404)?;

    let saved_user = repo::append_acp_message(&session.id, "user", &user_msg).await?;
    let mode = TutorMode::from_param(&session.mode);

    let prompt_text = if session.acp_session_id.is_some() {
        build_followup_prompt(&question, &user_msg, mode)
    } else {
        let base_path = laravel::config().app.base_path.clone();
        let notes_text = extract_question_notes_text(&question.source_files, &base_path);
        let (_, base_ctx) = build_initial_prompt(&question, None, mode, &notes_text);
        format!("{base_ctx}\n\nРеплика студента:\n{user_msg}")
    };

    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        session.acp_session_id.clone(),
        prompt_text,
        question.id,
        false,
    );

    Ok(view(
        "partials.ai_turn",
        data! {
            user_message => saved_user,
            turn_id,
        },
    ))
}

pub async fn stream_turn(
    Params(turn_id): Params<String>,
    turns: Inject<TurnRegistry>,
) -> EventStream {
    sse_for_turn(Arc::from(turns), turn_id)
}
