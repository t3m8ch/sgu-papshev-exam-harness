use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use laravel::http::{Response, UploadedFile};
use laravel::http::sse::EventStream;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::validation::ValidationError;
use laravel::view::{Html, View};
use uuid::Uuid;

use crate::acp::client::AcpManager;
use crate::acp::prompts::{
    TutorMode, build_ask_followup_prompt, build_ask_prompt, build_followup_prompt,
    build_global_followup_prompt, build_global_initial_prompt, build_global_recovery_prompt,
    build_initial_prompt, build_recovery_prompt, decode_user_message_meta,
    encode_user_message_with_quote, encode_user_message_with_quote_ref,
};
use crate::acp::protocol::{AcpConfigCatalog, AcpSelectOption, AcpStatus, PromptImage};
use crate::acp::turns::{TurnRegistry, spawn_acp_turn, sse_for_turn};
use crate::db::models::{
    AcpMessageAttachmentRow, AcpSessionRow, GLOBAL_CHAT_QUESTION_ID, QuestionWithSubs,
};
use crate::db::repo;
use crate::domain::coverage::compute_coverage;
use crate::domain::typst_render::extract_question_notes_text;
use crate::http::handlers::questions::{
    RenderedAiMessage, load_rendered_ai_messages, render_ai_message,
};

const MAX_IMAGES_PER_MESSAGE: usize = 6;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

#[laravel::input]
pub struct StartAiInput {
    pub mode: Option<String>,
    pub subquestion_id: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
pub struct AskQuestionInput {
    pub message: Option<String>,
    pub quote: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)]
    pub images: Vec<UploadedFile>,
}

#[laravel::input]
#[validate(anyone)]
pub struct SendMessageInput {
    pub message: Option<String>,
    pub quote: Option<String>,
    pub quote_msg_id: Option<String>,
    #[serde(default)]
    pub images: Vec<UploadedFile>,
}

#[laravel::input]
pub struct EditMessageInput {
    pub message: Option<String>,
}

#[laravel::query]
pub struct GlobalChatQuery {
    pub session: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
pub struct GlobalStartInput {
    pub message: Option<String>,
    #[serde(default)]
    pub images: Vec<UploadedFile>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct GlobalChatStarter {
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub prompt: String,
}

struct PreparedUpload {
    filename: String,
    mime_type: String,
    original_name: String,
    size_bytes: i64,
    prompt_image: PromptImage,
}

fn ai_uploads_dir(base_path: &Path) -> PathBuf {
    base_path.join("storage").join("app").join("ai_uploads")
}

fn allowed_image_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

async fn validate_input<T: serde::de::DeserializeOwned + laravel::validation::ValidatesRequest + Send>(
    request: &Request,
) -> laravel::Result<T> {
    match request.validate::<T>().await {
        Ok(val) => Ok(val),
        Err(ValidationError::Invalid(_)) => Err(laravel::abort(422)),
        Err(ValidationError::Failed(err)) => Err(err),
    }
}

async fn persist_uploaded_images(
    files: &[UploadedFile],
    base_path: &Path,
) -> laravel::Result<Vec<PreparedUpload>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    if files.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(laravel::abort(422));
    }

    let dir = ai_uploads_dir(base_path);
    tokio::fs::create_dir_all(&dir).await?;

    let mut prepared = Vec::with_capacity(files.len());
    for file in files {
        if file.size() == 0 || file.size() as usize > MAX_IMAGE_BYTES {
            return Err(laravel::abort(422));
        }

        let detected_mime = file.content_type().map(|s| s.to_ascii_lowercase());
        let client_mime = file.client_content_type().map(|s| s.to_ascii_lowercase());
        let mime = detected_mime
            .as_deref()
            .filter(|m| allowed_image_extension(m).is_some())
            .or_else(|| {
                client_mime
                    .as_deref()
                    .filter(|m| allowed_image_extension(m).is_some())
            })
            .or_abort(422)?
            .to_string();
        let ext = allowed_image_extension(&mime).or_abort(422)?;

        let bytes = file.bytes().await?;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err(laravel::abort(422));
        }

        let filename = format!("{}.{ext}", Uuid::new_v4());
        let target_path = dir.join(&filename);
        tokio::fs::write(&target_path, &bytes).await?;

        let orig = file.client_name().trim();
        let original_name = if orig.is_empty() {
            format!("photo.{ext}")
        } else {
            orig.chars().take(120).collect()
        };

        let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        prepared.push(PreparedUpload {
            filename,
            mime_type: mime.clone(),
            original_name,
            size_bytes: bytes.len() as i64,
            prompt_image: PromptImage {
                mime_type: mime,
                data_base64,
            },
        });
    }

    Ok(prepared)
}

async fn save_attachments_for_message(
    message_id: i64,
    uploads: &[PreparedUpload],
) -> laravel::Result<Vec<AcpMessageAttachmentRow>> {
    let mut rows = Vec::with_capacity(uploads.len());
    for u in uploads {
        let row = repo::create_acp_message_attachment(
            message_id,
            &u.filename,
            &u.mime_type,
            &u.original_name,
            u.size_bytes,
        )
        .await?;
        rows.push(row);
    }
    Ok(rows)
}

async fn load_prompt_images_from_attachments(
    attachments: &[AcpMessageAttachmentRow],
    base_path: &Path,
) -> Vec<PromptImage> {
    let dir = ai_uploads_dir(base_path);
    let mut images = Vec::new();
    for att in attachments {
        let path = dir.join(&att.filename);
        if let Ok(bytes) = tokio::fs::read(&path).await
            && !bytes.is_empty()
        {
            images.push(PromptImage {
                mime_type: att.mime_type.clone(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            });
        }
    }
    images
}

async fn remove_upload_files(filenames: &[String], base_path: &Path) {
    let dir = ai_uploads_dir(base_path);
    for name in filenames {
        if !name.is_empty()
            && !name.contains('/')
            && !name.contains('\\')
            && !name.contains("..")
        {
            let _ = tokio::fs::remove_file(dir.join(name)).await;
        }
    }
}

fn default_photo_prompt(count: usize) -> String {
    if count > 1 {
        "Посмотри прикреплённые изображения и помоги по ним в контексте этого билета.".to_string()
    } else {
        "Посмотри прикреплённое изображение и помоги по нему в контексте этого билета.".to_string()
    }
}

fn default_global_photo_prompt(count: usize) -> String {
    if count > 1 {
        "Посмотри прикреплённые изображения и помоги разобраться с ними в контексте курса.".to_string()
    } else {
        "Посмотри прикреплённое изображение и помоги разобраться с ним в контексте курса.".to_string()
    }
}

fn build_global_starters(all_questions: &[QuestionWithSubs]) -> Vec<GlobalChatStarter> {
    let cluster_starter = |question_type: &str, title: &str, prompt_body: &str| {
        let qs: Vec<&QuestionWithSubs> = all_questions
            .iter()
            .filter(|q| q.question_type == question_type)
            .collect();
        let q_ids = qs
            .iter()
            .map(|q| format!("№{}", q.id))
            .collect::<Vec<_>>()
            .join(", ");
        let total_subs: usize = qs.iter().map(|q| q.total_subs).sum();
        let deep_subs: usize = qs.iter().map(|q| q.deep_count).sum();
        let remaining = total_subs.saturating_sub(deep_subs);

        GlobalChatStarter {
            title: title.to_string(),
            subtitle: format!("Вопросы {q_ids}"),
            badge: format!("до глубокого: {remaining} из {total_subs}"),
            prompt: format!("{prompt_body} (вопросы {q_ids})."),
        }
    };

    let total_subs: usize = all_questions.iter().map(|q| q.total_subs).sum();
    let unknown_subs: usize = all_questions.iter().map(|q| q.unknown_count()).sum();
    let non_deep_subs: usize = all_questions
        .iter()
        .map(|q| q.total_subs.saturating_sub(q.deep_count))
        .sum();

    vec![
        cluster_starter(
            "формальные стандарты",
            "Все стандарты разом",
            "Давай системно заучим сразу все стандарты курса, чтобы покрыть несколько билетов за один заход: сначала покажи общую карту пересечений и различий между ними, а потом пойдём по шагам с короткой проверкой и обновлением оценок подвопросов",
        ),
        cluster_starter(
            "паттерны",
            "Сравнение паттернов",
            "Давай разберём и сравним паттерны проектирования из курса, чтобы не путать похожие. Покажи сначала карту моих пробелов среди паттернов и предложи порядок разбора",
        ),
        cluster_starter(
            "диаграммы",
            "Все диаграммы и нотации",
            "Давай соберём в единую схему все диаграммы и модели курса (IDEF0, DFD, ER, UML и др.): чем они отличаются, где пересекаются в билетах и какие подвопросы мне лучше закрыть в первую очередь",
        ),
        GlobalChatStarter {
            title: "Сквозной квиз по пробелам".to_string(),
            subtitle: format!("Не знакомо: {unknown_subs}, не глубоко: {non_deep_subs} из {total_subs}"),
            badge: "Активная проверка".to_string(),
            prompt: "Проведи сквозной экзаменационный квиз по моим слабым подвопросам (уровень 0 и 1) из разных билетов. Задавай по одному вопросу за раз, а после моего ответа оценивай и сразу обновляй изученность подвопросов через subquestion_set_familiarity.".to_string(),
        },
    ]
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
        Vec::new(),
        None,
        question_id,
        true,
    );

    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let ai_messages = load_rendered_ai_messages(&session.id).await?;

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
    let input: AskQuestionInput = validate_input(&request).await?;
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

    let base_path = laravel::config().app.base_path.clone();
    let prepared_uploads = persist_uploaded_images(&input.images, &base_path).await?;
    let prompt_images: Vec<PromptImage> = prepared_uploads
        .iter()
        .map(|u| u.prompt_image.clone())
        .collect();

    let (display_question, prompt_question) = match (message_clean, quote_clean) {
        (Some(m), _) => (m.to_string(), m.to_string()),
        (None, Some(_)) => {
            let fallback = "Объясни этот фрагмент конспекта простыми словами.".to_string();
            (fallback.clone(), fallback)
        }
        (None, None) if !prepared_uploads.is_empty() => {
            (String::new(), default_photo_prompt(prepared_uploads.len()))
        }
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
            let stored_msg = encode_user_message_with_quote(quote_clean, &display_question);
            let saved_msg = repo::append_acp_message(&existing.id, "user", &stored_msg).await?;
            save_attachments_for_message(saved_msg.id, &prepared_uploads).await?;

            let all_questions = repo::list_questions_with_subs().await?;
            let memories = repo::list_relevant_memories_for_question(question_id).await?;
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
                &prompt_question,
                quote_clean,
            );

            if existing.acp_session_id.is_some() {
                let followup =
                    build_ask_followup_prompt(&question, &prompt_question, quote_clean, false);
                (existing, followup, Some(rebuilt), false)
            } else {
                (existing, rebuilt, None, false)
            }
        } else {
            let all_questions = repo::list_questions_with_subs().await?;
            let memories = repo::list_relevant_memories_for_question(question_id).await?;
            let notes_text =
                extract_question_notes_text(&question.title, &question.source_files, &base_path);
            let (_, full_prompt) = build_ask_prompt(
                &question,
                &prompt_question,
                quote_clean,
                &notes_text,
                &all_questions,
                &memories,
            );
            let stored_display = encode_user_message_with_quote(quote_clean, &display_question);

            let local_session_id = Uuid::new_v4().to_string();
            let created = repo::create_acp_session(
                &local_session_id,
                question_id,
                None,
                TutorMode::Ask.as_str(),
                None,
            )
            .await?;
            let saved_msg = repo::append_acp_message(&created.id, "user", &stored_display).await?;
            save_attachments_for_message(saved_msg.id, &prepared_uploads).await?;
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
        prompt_images,
        recovery_prompt,
        question_id,
        record_event,
    );

    let sessions = repo::list_acp_session_summaries_for_question(question_id).await?;
    let ai_messages = load_rendered_ai_messages(&session.id).await?;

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
    let active_session = repo::get_acp_session(&session_id)
        .await?
        .filter(|s| s.question_id == question_id)
        .or_abort(404)?;
    let ai_messages = load_rendered_ai_messages(&active_session.id).await?;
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

    let upload_files = repo::list_acp_attachment_filenames_for_session(&session_id).await?;
    let deleted = repo::delete_acp_session(question_id, &session_id).await?;
    if deleted {
        let base_path = laravel::config().app.base_path.clone();
        remove_upload_files(&upload_files, &base_path).await;
    }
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
    let input: SendMessageInput = validate_input(&request).await?;
    let message_clean = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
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
    let is_global = session.question_id == GLOBAL_CHAT_QUESTION_ID;
    let question = if is_global {
        None
    } else {
        Some(
            repo::get_question_with_subs(session.question_id)
                .await?
                .or_abort(404)?,
        )
    };

    let base_path = laravel::config().app.base_path.clone();
    let prepared_uploads = persist_uploaded_images(&input.images, &base_path).await?;
    let prompt_images: Vec<PromptImage> = prepared_uploads
        .iter()
        .map(|u| u.prompt_image.clone())
        .collect();

    let (display_msg, prompt_msg) = match message_clean {
        Some(m) => (m.to_string(), m.to_string()),
        None if !prepared_uploads.is_empty() => {
            let fallback = if is_global {
                default_global_photo_prompt(prepared_uploads.len())
            } else {
                default_photo_prompt(prepared_uploads.len())
            };
            (String::new(), fallback)
        }
        None => return Err(laravel::abort(422)),
    };

    let prior_messages = repo::list_acp_messages(&session.id).await?;
    let stored_msg = encode_user_message_with_quote_ref(quote_clean, quote_msg_id, &display_msg);
    let saved_user = repo::append_acp_message(&session.id, "user", &stored_msg).await?;
    let saved_atts = save_attachments_for_message(saved_user.id, &prepared_uploads).await?;
    let rendered_user = render_ai_message(saved_user, saved_atts);
    let mode = TutorMode::from_param(&session.mode);
    let quote_from_ai = quote_msg_id.is_some();

    let all_questions = repo::list_questions_with_subs().await?;
    let (prompt_text, recovery_prompt) = if let Some(ref question) = question {
        let target_sub = session
            .subquestion_id
            .as_deref()
            .and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));
        let memories = repo::list_relevant_memories_for_question(question.id).await?;
        let notes_text =
            extract_question_notes_text(&question.title, &question.source_files, &base_path);
        let rebuilt = build_recovery_prompt(
            question,
            target_sub,
            mode,
            &notes_text,
            &all_questions,
            &memories,
            &prior_messages,
            &prompt_msg,
            quote_clean,
        );

        if session.acp_session_id.is_some() {
            let followup = if mode == TutorMode::Ask {
                build_ask_followup_prompt(question, &prompt_msg, quote_clean, quote_from_ai)
            } else {
                build_followup_prompt(question, &prompt_msg, quote_clean, quote_from_ai, mode)
            };
            (followup, Some(rebuilt))
        } else {
            (rebuilt, None)
        }
    } else {
        let memories = repo::list_all_tutor_memories().await?;
        let rebuilt = build_global_recovery_prompt(
            &all_questions,
            &memories,
            &prior_messages,
            &prompt_msg,
            quote_clean,
        );
        if session.acp_session_id.is_some() {
            let followup = build_global_followup_prompt(&prompt_msg, quote_clean, quote_from_ai);
            (followup, Some(rebuilt))
        } else {
            (rebuilt, None)
        }
    };

    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        session.acp_session_id.clone(),
        prompt_text,
        prompt_images,
        recovery_prompt,
        session.question_id,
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
    let new_text_clean = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let session = repo::get_acp_session(&session_id).await?.or_abort(404)?;
    let is_global = session.question_id == GLOBAL_CHAT_QUESTION_ID;
    let question = if is_global {
        None
    } else {
        Some(
            repo::get_question_with_subs(session.question_id)
                .await?
                .or_abort(404)?,
        )
    };

    let existing_attachments = repo::list_acp_attachments_for_message(message_id).await?;
    let (display_text, prompt_text_body) = match new_text_clean {
        Some(t) => (t.clone(), t),
        None if !existing_attachments.is_empty() => {
            let fallback = if is_global {
                default_global_photo_prompt(existing_attachments.len())
            } else {
                default_photo_prompt(existing_attachments.len())
            };
            (String::new(), fallback)
        }
        None => return Err(laravel::abort(422)),
    };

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
        encode_user_message_with_quote_ref(orig_quote, decoded_orig.quote_msg_id, &display_text);

    let prior_messages: Vec<_> = existing_messages
        .iter()
        .filter(|m| m.id < message_id)
        .cloned()
        .collect();

    let obsolete_files =
        repo::list_acp_attachment_filenames_after_message(&session.id, message_id).await?;
    repo::edit_acp_user_message_and_truncate(&session.id, message_id, &new_stored)
        .await?
        .or_abort(404)?;

    let base_path = laravel::config().app.base_path.clone();
    remove_upload_files(&obsolete_files, &base_path).await;
    let prompt_images =
        load_prompt_images_from_attachments(&existing_attachments, &base_path).await;

    let all_questions = repo::list_questions_with_subs().await?;
    let prompt_text = if let Some(ref question) = question {
        let mode = TutorMode::from_param(&session.mode);
        let target_sub = session
            .subquestion_id
            .as_deref()
            .and_then(|sid| question.subquestions.iter().find(|s| s.id == sid));
        let memories = repo::list_relevant_memories_for_question(question.id).await?;
        let notes_text =
            extract_question_notes_text(&question.title, &question.source_files, &base_path);

        build_recovery_prompt(
            question,
            target_sub,
            mode,
            &notes_text,
            &all_questions,
            &memories,
            &prior_messages,
            &prompt_text_body,
            orig_quote,
        )
    } else {
        let memories = repo::list_all_tutor_memories().await?;
        build_global_recovery_prompt(
            &all_questions,
            &memories,
            &prior_messages,
            &prompt_text_body,
            orig_quote,
        )
    };

    let acp_config = build_cached_acp_config_view(&acp).await;
    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        None,
        prompt_text,
        prompt_images,
        None,
        session.question_id,
        false,
    );

    let updated_session = repo::get_acp_session(&session.id).await?.or_abort(404)?;
    let ai_messages = load_rendered_ai_messages(&session.id).await?;

    if let Some(question) = question {
        let sessions = repo::list_acp_session_summaries_for_question(question.id).await?;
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
    } else {
        let starters = build_global_starters(&all_questions);
        let sessions = repo::list_global_acp_session_summaries().await?;
        Ok(view(
            "partials.global_chat_panel",
            data! {
                starters,
                sessions,
                active_session => Some(updated_session),
                ai_messages,
                active_turn_id => Some(turn_id),
                acp_config,
            },
        ))
    }
}

pub async fn global_chat_index(
    Query(query): Query<GlobalChatQuery>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let starters = build_global_starters(&all_questions);

    let raw_sessions = repo::list_global_acp_sessions().await?;
    let active_session = match query.session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(sid) => raw_sessions.iter().find(|s| s.id == sid).cloned(),
        None => raw_sessions.first().cloned(),
    };
    let sessions = repo::list_global_acp_session_summaries().await?;
    let ai_messages = match active_session {
        Some(ref sess) => load_rendered_ai_messages(&sess.id).await?,
        None => Vec::new(),
    };
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "chat.index",
        data! {
            nav_active => "chat",
            coverage,
            starters,
            sessions,
            active_session,
            ai_messages,
            active_turn_id => Option::<String>::None,
            acp_config,
            oob => false,
        },
    ))
}

pub async fn global_chat_new(acp: Inject<AcpManager>) -> laravel::Result<View> {
    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let starters = build_global_starters(&all_questions);
    let sessions = repo::list_global_acp_session_summaries().await?;
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.global_chat_shell",
        data! {
            coverage,
            starters,
            sessions,
            active_session => Option::<AcpSessionRow>::None,
            ai_messages => Vec::<RenderedAiMessage>::new(),
            active_turn_id => Option::<String>::None,
            acp_config,
            oob => false,
        },
    ))
}

pub async fn global_chat_load(
    Params(session_id): Params<String>,
    acp: Inject<AcpManager>,
) -> laravel::Result<View> {
    let active_session = repo::get_acp_session(&session_id)
        .await?
        .filter(|s| s.question_id == GLOBAL_CHAT_QUESTION_ID)
        .or_abort(404)?;

    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let starters = build_global_starters(&all_questions);
    let sessions = repo::list_global_acp_session_summaries().await?;
    let ai_messages = load_rendered_ai_messages(&active_session.id).await?;
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.global_chat_shell",
        data! {
            coverage,
            starters,
            sessions,
            active_session => Some(active_session),
            ai_messages,
            active_turn_id => Option::<String>::None,
            acp_config,
            oob => false,
        },
    ))
}

pub async fn global_chat_start(
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
    request: Request,
) -> laravel::Result<Response> {
    let input: GlobalStartInput = validate_input(&request).await?;
    let message_clean = input
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let base_path = laravel::config().app.base_path.clone();
    let prepared_uploads = persist_uploaded_images(&input.images, &base_path).await?;
    let prompt_images: Vec<PromptImage> = prepared_uploads
        .iter()
        .map(|u| u.prompt_image.clone())
        .collect();

    let (display_msg, prompt_msg) = match message_clean {
        Some(m) => (m.to_string(), m.to_string()),
        None if !prepared_uploads.is_empty() => {
            (String::new(), default_global_photo_prompt(prepared_uploads.len()))
        }
        None => return Err(laravel::abort(422)),
    };

    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let starters = build_global_starters(&all_questions);
    let memories = repo::list_all_tutor_memories().await?;
    let full_prompt = build_global_initial_prompt(&prompt_msg, &all_questions, &memories);

    let local_session_id = Uuid::new_v4().to_string();
    let session = repo::create_acp_session(
        &local_session_id,
        GLOBAL_CHAT_QUESTION_ID,
        None,
        TutorMode::Global.as_str(),
        None,
    )
    .await?;

    let saved_msg = repo::append_acp_message(&session.id, "user", &display_msg).await?;
    save_attachments_for_message(saved_msg.id, &prepared_uploads).await?;

    let acp_config = build_cached_acp_config_view(&acp).await;
    let turn_id = Uuid::new_v4().to_string();
    spawn_acp_turn(
        Arc::from(acp),
        Arc::from(turns),
        turn_id.clone(),
        session.id.clone(),
        None,
        full_prompt,
        prompt_images,
        None,
        GLOBAL_CHAT_QUESTION_ID,
        false,
    );

    let sessions = repo::list_global_acp_session_summaries().await?;
    let ai_messages = load_rendered_ai_messages(&session.id).await?;
    let push_url = format!("/chat?session={}", session.id);

    let html = view(
        "partials.global_chat_shell",
        data! {
            coverage,
            starters,
            sessions,
            active_session => Some(session),
            ai_messages,
            active_turn_id => Some(turn_id),
            acp_config,
            oob => false,
        },
    )
    .render()?;

    Ok(Response::new(html).with_header("HX-Push-Url", &push_url))
}

pub async fn global_chat_delete(
    Params(session_id): Params<String>,
    acp: Inject<AcpManager>,
    turns: Inject<TurnRegistry>,
) -> laravel::Result<View> {
    for active_acp_sid in turns.cancel_session_turns(&session_id) {
        acp.cancel_session(&active_acp_sid).await;
    }

    let upload_files = repo::list_acp_attachment_filenames_for_session(&session_id).await?;
    let deleted = repo::delete_global_acp_session(&session_id).await?;
    if deleted {
        let base_path = laravel::config().app.base_path.clone();
        remove_upload_files(&upload_files, &base_path).await;
    }

    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);
    let starters = build_global_starters(&all_questions);
    let sessions = repo::list_global_acp_session_summaries().await?;
    let acp_config = build_cached_acp_config_view(&acp).await;

    Ok(view(
        "partials.global_chat_shell",
        data! {
            coverage,
            starters,
            sessions,
            active_session => Option::<AcpSessionRow>::None,
            ai_messages => Vec::<RenderedAiMessage>::new(),
            active_turn_id => Option::<String>::None,
            acp_config,
            oob => false,
        },
    ))
}

pub async fn global_chat_progress_sync() -> laravel::Result<Html> {
    let all_questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&all_questions);

    let html = view(
        "partials.global_chat_progress",
        data! {
            coverage => &coverage,
            oob => true,
        },
    )
    .render()?;

    Ok(html)
}

pub async fn uploaded_image(Params(filename): Params<String>) -> laravel::Result<laravel::http::File> {
    let invalid = filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.contains('\0');
    laravel::abort_if(invalid, 404)?;

    let path = ai_uploads_dir(&laravel::config().app.base_path).join(&filename);
    laravel::abort_unless(path.is_file(), 404)?;

    Ok(laravel::http::File::new(path))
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
