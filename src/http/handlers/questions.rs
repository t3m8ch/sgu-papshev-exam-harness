use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use chrono::Utc;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::view::{Html, View};

use crate::acp::client::AcpManager;
use crate::acp::turns::markdown_to_html;
use crate::db::models::{AcpMessageAttachmentRow, AcpMessageRow, QuestionWithSubs};
use crate::db::repo;
use crate::domain::coverage::compute_coverage;
use crate::domain::scheduler::{PhaseMode, build_schedule};
use crate::domain::typst_render::render_question_notes;
use crate::http::handlers::ai::build_cached_acp_config_view;

#[laravel::query]
#[derive(serde::Serialize)]
pub struct CatalogQuery {
    #[default]
    pub q: String,
    #[default]
    pub question_type: String,
    #[default]
    pub grind: String,
    #[default]
    pub volume: String,
    #[default]
    pub status: String,
    #[default]
    pub sort: String,
}

#[laravel::query]
pub struct ShowQuestionQuery {
    pub session: Option<String>,
    pub sub: Option<String>,
}

#[laravel::input]
pub struct FamiliarityInput {
    pub level: i64,
    pub context: Option<String>,
    pub phase: Option<String>,
}

#[derive(serde::Serialize)]
pub struct RenderedAiAttachment {
    pub id: i64,
    pub url: String,
    pub original_name: String,
    pub mime_type: String,
}

#[derive(serde::Serialize)]
pub struct RenderedAiMessage {
    pub id: i64,
    pub role: String,
    pub quote: Option<String>,
    pub quote_msg_id: Option<i64>,
    pub content: String,
    pub html: String,
    pub attachments: Vec<RenderedAiAttachment>,
    pub created_at: String,
}

pub fn render_ai_message(
    m: AcpMessageRow,
    attachments: Vec<AcpMessageAttachmentRow>,
) -> RenderedAiMessage {
    let (quote, quote_msg_id, content) = if m.role == "user" {
        let decoded = crate::acp::prompts::decode_user_message_meta(&m.content);
        (decoded.quote, decoded.quote_msg_id, decoded.body)
    } else {
        (None, None, m.content)
    };
    let html = if m.role == "assistant" {
        markdown_to_html(&content)
    } else if m.role == "user" {
        crate::acp::prompts::render_user_message_html(&content)
    } else {
        String::new()
    };
    let rendered_attachments = attachments
        .into_iter()
        .map(|a| RenderedAiAttachment {
            id: a.id,
            url: format!("/ai/uploads/{}", a.filename),
            original_name: a.original_name,
            mime_type: a.mime_type,
        })
        .collect();
    RenderedAiMessage {
        id: m.id,
        role: m.role,
        quote,
        quote_msg_id,
        content,
        html,
        attachments: rendered_attachments,
        created_at: m.created_at,
    }
}

pub fn render_ai_messages(
    msgs: Vec<AcpMessageRow>,
    mut attachments_by_msg: HashMap<i64, Vec<AcpMessageAttachmentRow>>,
) -> Vec<RenderedAiMessage> {
    msgs.into_iter()
        .map(|m| {
            let atts = attachments_by_msg.remove(&m.id).unwrap_or_default();
            render_ai_message(m, atts)
        })
        .collect()
}

pub async fn load_rendered_ai_messages(session_id: &str) -> laravel::Result<Vec<RenderedAiMessage>> {
    let msgs = repo::list_acp_messages(session_id).await?;
    let atts = repo::list_acp_attachments_for_session(session_id).await?;
    Ok(render_ai_messages(msgs, atts))
}

fn filter_and_sort(all: Vec<QuestionWithSubs>, f: &CatalogQuery) -> Vec<QuestionWithSubs> {
    let needle = f.q.trim().to_lowercase();

    let mut filtered: Vec<QuestionWithSubs> = all
        .into_iter()
        .filter(|q| {
            if !f.question_type.is_empty() && q.question_type != f.question_type {
                return false;
            }
            if !f.grind.is_empty() && q.grind != f.grind {
                return false;
            }
            if !f.volume.is_empty() && q.volume != f.volume {
                return false;
            }
            if !f.status.is_empty() && q.status_label != f.status {
                return false;
            }
            if !needle.is_empty() {
                let in_title = q.title.to_lowercase().contains(&needle);
                let in_section = q.section.to_lowercase().contains(&needle);
                let in_id = q.id.to_string() == needle;
                let in_subs = q
                    .subquestions
                    .iter()
                    .any(|s| s.title.to_lowercase().contains(&needle));
                if !(in_title || in_section || in_id || in_subs) {
                    return false;
                }
            }
            true
        })
        .collect();

    match f.sort.as_str() {
        "freq" => filtered.sort_by(|a, b| {
            b.ticket_frequency_pct
                .partial_cmp(&a.ticket_frequency_pct)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        }),
        "grind" => filtered.sort_by(|a, b| {
            let rank = |g: &str| match g {
                "гигадрочный" => 0,
                "среднедрочный" => 1,
                _ => 2,
            };
            rank(&a.grind)
                .cmp(&rank(&b.grind))
                .then_with(|| a.id.cmp(&b.id))
        }),
        "progress" => filtered.sort_by(|a, b| {
            a.surf_pct
                .cmp(&b.surf_pct)
                .then_with(|| a.deep_pct.cmp(&b.deep_pct))
                .then_with(|| a.id.cmp(&b.id))
        }),
        _ => filtered.sort_by_key(|q| q.id),
    }

    filtered
}

pub async fn index(Query(filter): Query<CatalogQuery>, request: Request) -> laravel::Result<View> {
    let all_questions = repo::list_questions_with_subs().await?;
    let total_all = all_questions.len();
    let coverage = compute_coverage(&all_questions);
    let questions = filter_and_sort(all_questions, &filter);
    let is_htmx = request.header("hx-request").is_some();

    let view_name = if is_htmx {
        "partials.catalog_list"
    } else {
        "questions.index"
    };

    Ok(view(
        view_name,
        data! {
            nav_active => "catalog",
            coverage,
            questions,
            total_all,
            filter,
            context => "catalog",
            oob => false,
        },
    ))
}

pub async fn show(
    Params(id): Params<i64>,
    Query(query): Query<ShowQuestionQuery>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let question = repo::get_question_with_subs(id).await?.or_abort(404)?;
    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);

    let base_path = laravel::config().app.base_path.clone();
    let notes_html = render_question_notes(&question.title, &question.source_files, &base_path);

    let raw_sessions = repo::list_acp_sessions_for_question(id).await?;
    let active_session = match query.session.as_deref() {
        Some(sid) => raw_sessions.iter().find(|s| s.id == sid).cloned(),
        None => raw_sessions.first().cloned(),
    };
    let sessions = repo::list_acp_session_summaries_for_question(id).await?;
    let ai_messages = match active_session {
        Some(ref sess) => load_rendered_ai_messages(&sess.id).await?,
        None => Vec::new(),
    };
    let acp_config = build_cached_acp_config_view(&acp).await;

    let selected_sub = query.sub.unwrap_or_default();

    Ok(view(
        "questions.show",
        data! {
            nav_active => "catalog",
            coverage,
            question,
            sessions,
            active_session,
            ai_messages,
            active_turn_id => Option::<String>::None,
            selected_sub,
            acp_config,
            context => "question",
            oob => false,
            compact => true,
        },
    )
    .with_html("notes_html", Html::raw(notes_html)))
}

pub async fn update_familiarity(
    Params(sub_id): Params<String>,
    request: Request,
) -> laravel::Result<Html> {
    let input: FamiliarityInput = request.parse()?;
    let updated_sub = repo::update_subquestion_familiarity(&sub_id, input.level)
        .await?
        .or_abort(404)?;

    let ctx_str = input.context.as_deref().unwrap_or("question");
    let phase_mode = PhaseMode::from_param(input.phase.as_deref());

    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let updated_question = all_questions
        .iter()
        .find(|q| q.id == updated_sub.question_id)
        .cloned()
        .or_abort(404)?;

    let mut html = view(
        "partials.subquestion_row",
        data! {
            sub => updated_sub,
            context => ctx_str,
            phase_mode => phase_mode.as_str(),
        },
    )
    .render()?
    .into_string();

    html.push_str(
        &view(
            "partials.coverage_bars",
            data! {
                coverage => &coverage,
                oob => true,
                compact => ctx_str == "question",
            },
        )
        .render()?
        .into_string(),
    );

    html.push_str(
        &view(
            "partials.question_progress",
            data! {
                question => &updated_question,
                oob => true,
            },
        )
        .render()?
        .into_string(),
    );

    if ctx_str == "dashboard" {
        let recent_events = repo::recent_study_events(40).await?;
        let schedule = build_schedule(&all_questions, &recent_events, &coverage, phase_mode, Utc::now());
        html.push_str(
            &view(
                "partials.queue_panel",
                data! {
                    coverage => &coverage,
                    schedule,
                    phase_mode => phase_mode.as_str(),
                    context => "dashboard",
                    oob => true,
                },
            )
            .render()?
            .into_string(),
        );
    }

    Ok(Html::raw(html))
}

pub async fn progress_sync(Params(id): Params<i64>) -> laravel::Result<Html> {
    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let question = all_questions
        .iter()
        .find(|q| q.id == id)
        .cloned()
        .or_abort(404)?;

    let mut html = String::new();
    for sub in &question.subquestions {
        html.push_str(
            &view(
                "partials.subquestion_row",
                data! {
                    sub,
                    context => "question",
                    phase_mode => "auto",
                    oob => true,
                },
            )
            .render()?
            .into_string(),
        );
    }

    html.push_str(
        &view(
            "partials.coverage_bars",
            data! {
                coverage => &coverage,
                oob => true,
                compact => true,
            },
        )
        .render()?
        .into_string(),
    );

    html.push_str(
        &view(
            "partials.question_progress",
            data! {
                question => &question,
                oob => true,
            },
        )
        .render()?
        .into_string(),
    );

    Ok(Html::raw(html))
}

pub async fn ticket_image(Params(filename): Params<String>) -> laravel::Result<laravel::http::File> {
    let invalid = filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.contains('\0');
    laravel::abort_if(invalid, 404)?;

    let path: PathBuf = laravel::config()
        .app
        .base_path
        .join("data")
        .join("tickets")
        .join("images")
        .join(&filename);

    laravel::abort_unless(path.is_file(), 404)?;

    Ok(laravel::http::File::new(path))
}
