use std::collections::HashMap;

use chrono::{DateTime, Local, Utc};
use laravel::db;

use crate::acp::prompts::{clean_user_message_for_prompt, decode_user_message_meta};
use crate::db::models::{
    AcpMessageAttachmentRow, AcpMessageRow, AcpSessionRow, AcpSessionSummary,
    GLOBAL_CHAT_QUESTION_ID, QuestionRow, QuestionWithSubs, StudyEventRow, SubquestionRow,
    TutorMemoryRow,
};

pub async fn list_questions_with_subs() -> laravel::Result<Vec<QuestionWithSubs>> {
    let q_rows: Vec<QuestionRow> = db::query!(
        "SELECT id, section, title, question_type, volume, grind, tickets_json, ticket_count, structure_deducible, source_files_json
         FROM questions
         ORDER BY id ASC"
    )
    .select_as()
    .await?;

    let s_rows: Vec<SubquestionRow> = db::query!(
        "SELECT id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at
         FROM subquestions
         ORDER BY question_id ASC, sort_order ASC"
    )
    .select_as()
    .await?;

    let mut subs_by_q: HashMap<i64, Vec<SubquestionRow>> = HashMap::new();
    for sub in s_rows {
        subs_by_q.entry(sub.question_id).or_default().push(sub);
    }

    Ok(q_rows
        .into_iter()
        .map(|row| {
            let subs = subs_by_q.remove(&row.id).unwrap_or_default();
            QuestionWithSubs::from_row_and_subs(row, subs)
        })
        .collect())
}

pub async fn get_question_with_subs(question_id: i64) -> laravel::Result<Option<QuestionWithSubs>> {
    let row: Option<QuestionRow> = db::query!(
        "SELECT id, section, title, question_type, volume, grind, tickets_json, ticket_count, structure_deducible, source_files_json
         FROM questions
         WHERE id = {question_id}"
    )
    .select_one_as()
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    let subs: Vec<SubquestionRow> = db::query!(
        "SELECT id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at
         FROM subquestions
         WHERE question_id = {question_id}
         ORDER BY sort_order ASC"
    )
    .select_as()
    .await?;

    Ok(Some(QuestionWithSubs::from_row_and_subs(row, subs)))
}

pub async fn update_subquestion_familiarity(
    subquestion_id: &str,
    new_level: i64,
) -> laravel::Result<Option<SubquestionRow>> {
    let clamped = new_level.clamp(0, 2);
    let now_str = Utc::now().to_rfc3339();

    db::transaction(async move |tx| {
        let existing: Option<SubquestionRow> = db::query!(
            tx,
            "SELECT id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at
             FROM subquestions
             WHERE id = {subquestion_id}"
        )
        .select_one_as()
        .await?;

        let Some(existing) = existing else {
            return Ok(None);
        };

        let old_level = existing.familiarity;
        let qid = existing.question_id;
        let new_count = if clamped > 0 {
            existing.study_count + 1
        } else {
            existing.study_count
        };

        db::query!(
            tx,
            "UPDATE subquestions
             SET familiarity = {clamped}, study_count = {new_count}, last_studied_at = {now_str}
             WHERE id = {subquestion_id}"
        )
        .update()
        .await?;

        let event_type = "familiarity_change";
        db::query!(
            tx,
            "INSERT INTO study_events (question_id, subquestion_id, event_type, old_level, new_level, created_at)
             VALUES ({qid}, {subquestion_id}, {event_type}, {old_level}, {clamped}, {now_str})"
        )
        .insert()
        .await?;

        let updated: Option<SubquestionRow> = db::query!(
            tx,
            "SELECT id, question_id, sort_order, global_order, title, is_structure, familiarity, study_count, last_studied_at
             FROM subquestions
             WHERE id = {subquestion_id}"
        )
        .select_one_as()
        .await?;

        Ok(updated)
    })
    .await
}

pub async fn record_study_event(
    question_id: i64,
    subquestion_id: Option<&str>,
    event_type: &str,
    old_level: Option<i64>,
    new_level: Option<i64>,
) -> laravel::Result<()> {
    let now_str = Utc::now().to_rfc3339();
    db::query!(
        "INSERT INTO study_events (question_id, subquestion_id, event_type, old_level, new_level, created_at)
         VALUES ({question_id}, {subquestion_id}, {event_type}, {old_level}, {new_level}, {now_str})"
    )
    .insert()
    .await?;
    Ok(())
}

pub async fn recent_study_events(limit: i64) -> laravel::Result<Vec<StudyEventRow>> {
    db::query!(
        "SELECT id, question_id, subquestion_id, event_type, old_level, new_level, created_at
         FROM study_events
         ORDER BY id DESC
         LIMIT {limit}"
    )
    .select_as()
    .await
}

pub async fn create_acp_session(
    id: &str,
    question_id: i64,
    subquestion_id: Option<&str>,
    mode: &str,
    acp_session_id: Option<&str>,
) -> laravel::Result<AcpSessionRow> {
    let now_str = Utc::now().to_rfc3339();
    db::query!(
        "INSERT INTO acp_sessions (id, question_id, subquestion_id, mode, acp_session_id, created_at, updated_at)
         VALUES ({id}, {question_id}, {subquestion_id}, {mode}, {acp_session_id}, {now_str}, {now_str})"
    )
    .insert()
    .await?;

    Ok(AcpSessionRow {
        id: id.to_string(),
        question_id,
        subquestion_id: subquestion_id.map(str::to_string),
        mode: mode.to_string(),
        acp_session_id: acp_session_id.map(str::to_string),
        created_at: now_str.clone(),
        updated_at: now_str,
    })
}

pub async fn update_acp_external_session_id(id: &str, acp_session_id: &str) -> laravel::Result<()> {
    let now_str = Utc::now().to_rfc3339();
    db::query!(
        "UPDATE acp_sessions
         SET acp_session_id = {acp_session_id}, updated_at = {now_str}
         WHERE id = {id}"
    )
    .update()
    .await?;
    Ok(())
}

pub async fn get_acp_session(id: &str) -> laravel::Result<Option<AcpSessionRow>> {
    db::query!(
        "SELECT id, question_id, subquestion_id, mode, acp_session_id, created_at, updated_at
         FROM acp_sessions
         WHERE id = {id}"
    )
    .select_one_as()
    .await
}

pub async fn list_acp_sessions_for_question(question_id: i64) -> laravel::Result<Vec<AcpSessionRow>> {
    db::query!(
        "SELECT id, question_id, subquestion_id, mode, acp_session_id, created_at, updated_at
         FROM acp_sessions
         WHERE question_id = {question_id}
         ORDER BY updated_at DESC
         LIMIT 50"
    )
    .select_as()
    .await
}

fn short_mode_label(mode: &str) -> &'static str {
    match mode {
        "explain_surface" => "Кратко",
        "explain_deep" => "Глубоко",
        "quiz" => "Квиз",
        "structure_drill" => "Структура",
        "ask" => "Вопрос",
        "global" => "Чат",
        _ => "Диалог",
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (idx, ch) in single_line.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn format_session_timestamp(rfc3339: &str) -> String {
    DateTime::parse_from_rfc3339(rfc3339)
        .map(|dt| dt.with_timezone(&Local).format("%d.%m %H:%M").to_string())
        .unwrap_or_else(|_| rfc3339.chars().take(16).collect())
}

pub async fn list_acp_session_summaries_for_question(
    question_id: i64,
) -> laravel::Result<Vec<AcpSessionSummary>> {
    let sessions = list_acp_sessions_for_question(question_id).await?;
    let mut summaries = Vec::with_capacity(sessions.len());

    for sess in sessions {
        let msgs = list_acp_messages(&sess.id).await?;
        let attachments_map = list_acp_attachments_for_session(&sess.id).await?;
        let message_count = msgs
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .count();

        let first_user_preview = msgs
            .iter()
            .find(|m| m.role == "user")
            .map(|m| {
                let decoded = decode_user_message_meta(&m.content);
                let img_count = attachments_map.get(&m.id).map_or(0, Vec::len);
                if !decoded.body.trim().is_empty() {
                    let clean = clean_user_message_for_prompt(&decoded.body)
                        .lines()
                        .map(|l| l.trim_start().trim_start_matches('>').trim())
                        .filter(|l| !l.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let prefixed = if img_count > 0 {
                        format!("📷 {clean}")
                    } else {
                        clean
                    };
                    truncate_preview(&prefixed, 72)
                } else if let Some(q) = decoded.quote {
                    truncate_preview(&q, 72)
                } else if img_count > 1 {
                    format!("📷 Фото ({img_count})")
                } else if img_count == 1 {
                    "📷 Фото".to_string()
                } else {
                    String::new()
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Пустой диалог".to_string());

        summaries.push(AcpSessionSummary {
            id: sess.id,
            question_id: sess.question_id,
            subquestion_id: sess.subquestion_id,
            mode_label: short_mode_label(&sess.mode).to_string(),
            mode: sess.mode,
            preview: first_user_preview,
            message_count,
            updated_label: format_session_timestamp(&sess.updated_at),
        });
    }

    Ok(summaries)
}

pub async fn list_global_acp_sessions() -> laravel::Result<Vec<AcpSessionRow>> {
    list_acp_sessions_for_question(GLOBAL_CHAT_QUESTION_ID).await
}

pub async fn list_global_acp_session_summaries() -> laravel::Result<Vec<AcpSessionSummary>> {
    list_acp_session_summaries_for_question(GLOBAL_CHAT_QUESTION_ID).await
}

pub async fn delete_global_acp_session(session_id: &str) -> laravel::Result<bool> {
    delete_acp_session(GLOBAL_CHAT_QUESTION_ID, session_id).await
}

pub async fn append_acp_message(
    session_id: &str,
    role: &str,
    content: &str,
) -> laravel::Result<AcpMessageRow> {
    let now_str = Utc::now().to_rfc3339();
    let session_id_owned = session_id.to_string();
    let role_owned = role.to_string();
    let content_owned = content.to_string();
    let now_clone = now_str.clone();

    let msg_id = db::transaction(async move |tx| {
        db::query!(
            tx,
            "INSERT INTO acp_messages (session_id, role, content, created_at)
             VALUES ({session_id_owned}, {role_owned}, {content_owned}, {now_clone})"
        )
        .insert()
        .await?;

        let id: i64 = db::query!(
            tx,
            "SELECT id FROM acp_messages WHERE session_id = {session_id_owned} ORDER BY id DESC LIMIT 1"
        )
        .scalar()
        .await?
        .unwrap_or(0);

        db::query!(
            tx,
            "UPDATE acp_sessions SET updated_at = {now_clone} WHERE id = {session_id_owned}"
        )
        .update()
        .await?;

        Ok(id)
    })
    .await?;

    Ok(AcpMessageRow {
        id: msg_id,
        session_id: session_id.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        created_at: now_str,
    })
}

pub async fn list_acp_messages(session_id: &str) -> laravel::Result<Vec<AcpMessageRow>> {
    db::query!(
        "SELECT id, session_id, role, content, created_at
         FROM acp_messages
         WHERE session_id = {session_id}
         ORDER BY id ASC"
    )
    .select_as()
    .await
}

pub async fn create_acp_message_attachment(
    message_id: i64,
    filename: &str,
    mime_type: &str,
    original_name: &str,
    size_bytes: i64,
) -> laravel::Result<AcpMessageAttachmentRow> {
    let now_str = Utc::now().to_rfc3339();
    let filename_owned = filename.to_string();
    let mime_owned = mime_type.to_string();
    let orig_owned = original_name.to_string();
    let now_clone = now_str.clone();

    let att_id = db::transaction(async move |tx| {
        db::query!(
            tx,
            "INSERT INTO acp_message_attachments (message_id, filename, mime_type, original_name, size_bytes, created_at)
             VALUES ({message_id}, {filename_owned}, {mime_owned}, {orig_owned}, {size_bytes}, {now_clone})"
        )
        .insert()
        .await?;

        let id: i64 = db::query!(
            tx,
            "SELECT id FROM acp_message_attachments WHERE message_id = {message_id} ORDER BY id DESC LIMIT 1"
        )
        .scalar()
        .await?
        .unwrap_or(0);

        Ok(id)
    })
    .await?;

    Ok(AcpMessageAttachmentRow {
        id: att_id,
        message_id,
        filename: filename.to_string(),
        mime_type: mime_type.to_string(),
        original_name: original_name.to_string(),
        size_bytes,
        created_at: now_str,
    })
}

pub async fn list_acp_attachments_for_message(
    message_id: i64,
) -> laravel::Result<Vec<AcpMessageAttachmentRow>> {
    db::query!(
        "SELECT id, message_id, filename, mime_type, original_name, size_bytes, created_at
         FROM acp_message_attachments
         WHERE message_id = {message_id}
         ORDER BY id ASC"
    )
    .select_as()
    .await
}

pub async fn list_acp_attachments_for_session(
    session_id: &str,
) -> laravel::Result<HashMap<i64, Vec<AcpMessageAttachmentRow>>> {
    let rows: Vec<AcpMessageAttachmentRow> = db::query!(
        "SELECT a.id, a.message_id, a.filename, a.mime_type, a.original_name, a.size_bytes, a.created_at
         FROM acp_message_attachments a
         INNER JOIN acp_messages m ON m.id = a.message_id
         WHERE m.session_id = {session_id}
         ORDER BY a.id ASC"
    )
    .select_as()
    .await?;

    let mut map: HashMap<i64, Vec<AcpMessageAttachmentRow>> = HashMap::new();
    for row in rows {
        map.entry(row.message_id).or_default().push(row);
    }
    Ok(map)
}

pub async fn list_acp_attachment_filenames_for_session(
    session_id: &str,
) -> laravel::Result<Vec<String>> {
    let rows: Vec<AcpMessageAttachmentRow> = db::query!(
        "SELECT a.id, a.message_id, a.filename, a.mime_type, a.original_name, a.size_bytes, a.created_at
         FROM acp_message_attachments a
         INNER JOIN acp_messages m ON m.id = a.message_id
         WHERE m.session_id = {session_id}"
    )
    .select_as()
    .await?;
    Ok(rows.into_iter().map(|r| r.filename).collect())
}

pub async fn list_acp_attachment_filenames_after_message(
    session_id: &str,
    message_id: i64,
) -> laravel::Result<Vec<String>> {
    let rows: Vec<AcpMessageAttachmentRow> = db::query!(
        "SELECT a.id, a.message_id, a.filename, a.mime_type, a.original_name, a.size_bytes, a.created_at
         FROM acp_message_attachments a
         INNER JOIN acp_messages m ON m.id = a.message_id
         WHERE m.session_id = {session_id} AND m.id > {message_id}"
    )
    .select_as()
    .await?;
    Ok(rows.into_iter().map(|r| r.filename).collect())
}

pub async fn delete_acp_session(question_id: i64, session_id: &str) -> laravel::Result<bool> {
    db::transaction(async move |tx| {
        let owns: i64 = db::query!(
            tx,
            "SELECT COUNT(*) AS cnt FROM acp_sessions WHERE id = {session_id} AND question_id = {question_id}"
        )
        .scalar()
        .await?
        .unwrap_or(0);

        if owns == 0 {
            return Ok(false);
        }

        db::query!(
            tx,
            "DELETE FROM acp_message_attachments
             WHERE message_id IN (SELECT id FROM acp_messages WHERE session_id = {session_id})"
        )
        .delete()
        .await?;

        db::query!(tx, "DELETE FROM acp_messages WHERE session_id = {session_id}")
            .delete()
            .await?;

        let deleted = db::query!(
            tx,
            "DELETE FROM acp_sessions WHERE id = {session_id} AND question_id = {question_id}"
        )
        .delete()
        .await?;

        Ok(deleted > 0)
    })
    .await
}

pub async fn edit_acp_user_message_and_truncate(
    session_id: &str,
    message_id: i64,
    new_content: &str,
) -> laravel::Result<Option<AcpMessageRow>> {
    let now_str = Utc::now().to_rfc3339();
    let session_id_owned = session_id.to_string();
    let new_content_owned = new_content.to_string();

    db::transaction(async move |tx| {
        let existing: Option<AcpMessageRow> = db::query!(
            tx,
            "SELECT id, session_id, role, content, created_at
             FROM acp_messages
             WHERE id = {message_id} AND session_id = {session_id_owned} AND role = 'user'"
        )
        .select_one_as()
        .await?;

        let Some(mut row) = existing else {
            return Ok(None);
        };

        db::query!(
            tx,
            "UPDATE acp_messages
             SET content = {new_content_owned}
             WHERE id = {message_id} AND session_id = {session_id_owned}"
        )
        .update()
        .await?;

        db::query!(
            tx,
            "DELETE FROM acp_message_attachments
             WHERE message_id IN (
                 SELECT id FROM acp_messages WHERE session_id = {session_id_owned} AND id > {message_id}
             )"
        )
        .delete()
        .await?;

        db::query!(
            tx,
            "DELETE FROM acp_messages
             WHERE session_id = {session_id_owned} AND id > {message_id}"
        )
        .delete()
        .await?;

        // Reset external ACP session ID so the regenerated response uses the edited history cleanly
        db::query!(
            tx,
            "UPDATE acp_sessions
             SET acp_session_id = NULL, updated_at = {now_str}
             WHERE id = {session_id_owned}"
        )
        .update()
        .await?;

        row.content = new_content_owned;
        Ok(Some(row))
    })
    .await
}

pub async fn get_app_setting(key: &str) -> laravel::Result<Option<String>> {
    let val: Option<String> = db::query!(
        "SELECT value FROM app_settings WHERE key = {key}"
    )
    .scalar()
    .await?;
    Ok(val.filter(|s| !s.trim().is_empty()))
}

pub async fn set_app_setting(key: &str, value: Option<&str>) -> laravel::Result<()> {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => {
            let now_str = Utc::now().to_rfc3339();
            db::query!(
                "INSERT INTO app_settings (key, value, updated_at)
                 VALUES ({key}, {v}, {now_str})
                 ON CONFLICT(key) DO UPDATE SET value = {v}, updated_at = {now_str}"
            )
            .insert()
            .await?;
        }
        None => {
            db::query!("DELETE FROM app_settings WHERE key = {key}")
                .delete()
                .await?;
        }
    }
    Ok(())
}

pub async fn get_acp_model_preferences() -> laravel::Result<(Option<String>, Option<String>)> {
    let model = get_app_setting("acp_model").await?;
    let effort = get_app_setting("acp_effort").await?;
    Ok((model, effort))
}

pub async fn set_acp_model_preferences(
    model: Option<&str>,
    effort: Option<&str>,
) -> laravel::Result<()> {
    set_app_setting("acp_model", model).await?;
    set_app_setting("acp_effort", effort).await?;
    Ok(())
}

pub async fn list_all_tutor_memories() -> laravel::Result<Vec<TutorMemoryRow>> {
    db::query!(
        "SELECT id, scope, question_id, category, content, created_at, updated_at
         FROM tutor_memories
         ORDER BY CASE WHEN scope = 'global' THEN 0 ELSE 1 END, question_id ASC, id ASC"
    )
    .select_as()
    .await
}

pub async fn list_tutor_memories_filtered(
    scope: Option<&str>,
    question_id: Option<i64>,
) -> laravel::Result<Vec<TutorMemoryRow>> {
    let all = list_all_tutor_memories().await?;
    Ok(all
        .into_iter()
        .filter(|m| {
            if let Some(sc) = scope
                && m.scope != sc
            {
                return false;
            }
            if let Some(qid) = question_id
                && m.question_id != Some(qid)
            {
                return false;
            }
            true
        })
        .collect())
}

pub async fn list_relevant_memories_for_question(
    question_id: i64,
) -> laravel::Result<Vec<TutorMemoryRow>> {
    db::query!(
        "SELECT id, scope, question_id, category, content, created_at, updated_at
         FROM tutor_memories
         WHERE scope = 'global' OR question_id = {question_id} OR category = 'bridge'
         ORDER BY CASE WHEN scope = 'global' THEN 0 ELSE 1 END, id ASC"
    )
    .select_as()
    .await
}

pub async fn get_tutor_memory(id: i64) -> laravel::Result<Option<TutorMemoryRow>> {
    db::query!(
        "SELECT id, scope, question_id, category, content, created_at, updated_at
         FROM tutor_memories
         WHERE id = {id}"
    )
    .select_one_as()
    .await
}

pub async fn create_tutor_memory(
    scope: &str,
    question_id: Option<i64>,
    category: &str,
    content: &str,
) -> laravel::Result<TutorMemoryRow> {
    let now_str = Utc::now().to_rfc3339();
    let scope_owned = scope.to_string();
    let category_owned = category.to_string();
    let content_owned = content.trim().to_string();
    let now_clone = now_str.clone();

    let id = db::transaction(async move |tx| {
        db::query!(
            tx,
            "INSERT INTO tutor_memories (scope, question_id, category, content, created_at, updated_at)
             VALUES ({scope_owned}, {question_id}, {category_owned}, {content_owned}, {now_clone}, {now_clone})"
        )
        .insert()
        .await?;

        let new_id: i64 = db::query!(tx, "SELECT id FROM tutor_memories ORDER BY id DESC LIMIT 1")
            .scalar()
            .await?
            .unwrap_or(0);

        Ok(new_id)
    })
    .await?;

    Ok(TutorMemoryRow {
        id,
        scope: scope.to_string(),
        question_id,
        category: category.to_string(),
        content: content.trim().to_string(),
        created_at: now_str.clone(),
        updated_at: now_str,
    })
}

pub async fn update_tutor_memory(
    id: i64,
    content: &str,
    category: Option<&str>,
) -> laravel::Result<Option<TutorMemoryRow>> {
    let now_str = Utc::now().to_rfc3339();
    let content_owned = content.trim().to_string();
    let category_owned = category.map(str::to_string);

    db::transaction(async move |tx| {
        let existing: Option<TutorMemoryRow> = db::query!(
            tx,
            "SELECT id, scope, question_id, category, content, created_at, updated_at
             FROM tutor_memories
             WHERE id = {id}"
        )
        .select_one_as()
        .await?;

        let Some(mut row) = existing else {
            return Ok(None);
        };

        let next_category = category_owned.unwrap_or_else(|| row.category.clone());
        db::query!(
            tx,
            "UPDATE tutor_memories
             SET content = {content_owned}, category = {next_category}, updated_at = {now_str}
             WHERE id = {id}"
        )
        .update()
        .await?;

        row.content = content_owned;
        row.category = next_category;
        row.updated_at = now_str;
        Ok(Some(row))
    })
    .await
}

pub async fn delete_tutor_memory(id: i64) -> laravel::Result<bool> {
    let deleted = db::query!("DELETE FROM tutor_memories WHERE id = {id}")
        .delete()
        .await?;
    Ok(deleted > 0)
}
