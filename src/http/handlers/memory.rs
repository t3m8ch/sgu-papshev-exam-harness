use std::collections::HashMap;

use chrono::{DateTime, Local};
use laravel::http::Redirect;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::view::View;

use crate::db::models::{MEMORY_CATEGORIES, TutorMemoryRow, memory_category_label};
use crate::db::repo;

#[laravel::input]
pub struct CreateMemoryInput {
    pub scope: Option<String>,
    pub question_id: Option<String>,
    pub category: Option<String>,
    pub content: Option<String>,
}

#[laravel::input]
pub struct UpdateMemoryInput {
    pub category: Option<String>,
    pub content: Option<String>,
}

#[derive(serde::Serialize)]
pub struct MemoryItemView {
    pub id: i64,
    pub scope: String,
    pub question_id: Option<i64>,
    pub question_title: String,
    pub category: String,
    pub category_label: String,
    pub content: String,
    pub updated_label: String,
}

fn format_ts(rfc3339: &str) -> String {
    DateTime::parse_from_rfc3339(rfc3339)
        .map(|dt| dt.with_timezone(&Local).format("%d.%m %H:%M").to_string())
        .unwrap_or_else(|_| rfc3339.chars().take(16).collect())
}

fn to_item_view(row: TutorMemoryRow, titles: &HashMap<i64, String>) -> MemoryItemView {
    let question_title = row
        .question_id
        .and_then(|id| titles.get(&id).cloned())
        .unwrap_or_default();
    MemoryItemView {
        id: row.id,
        scope: row.scope,
        question_id: row.question_id,
        question_title,
        category_label: memory_category_label(&row.category).to_string(),
        category: row.category,
        content: row.content,
        updated_label: format_ts(&row.updated_at),
    }
}

pub async fn index() -> laravel::Result<View> {
    let all_questions = repo::list_questions_with_subs().await?;
    let titles: HashMap<i64, String> = all_questions
        .iter()
        .map(|q| (q.id, q.title.clone()))
        .collect();

    let rows = repo::list_all_tutor_memories().await?;
    let mut global_memories = Vec::new();
    let mut question_memories = Vec::new();

    for row in rows {
        let item = to_item_view(row, &titles);
        if item.scope == "global" {
            global_memories.push(item);
        } else {
            question_memories.push(item);
        }
    }

    let total_count = global_memories.len() + question_memories.len();

    Ok(view(
        "memory.index",
        data! {
            nav_active => "memory",
            global_memories,
            question_memories,
            total_count,
            questions => all_questions,
        },
    ))
}

pub async fn store(request: Request) -> laravel::Result<Redirect> {
    let input: CreateMemoryInput = request.parse()?;
    let content = input
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_abort(422)?;

    let scope = match input.scope.as_deref().map(str::trim) {
        Some("question") => "question",
        _ => "global",
    };

    let category = match input.category.as_deref().map(str::trim) {
        Some(c) if MEMORY_CATEGORIES.contains(&c) => c,
        _ => "mnemonic",
    };

    let question_id = if scope == "question" {
        let qid = input
            .question_id
            .as_deref()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|id| (1..=40).contains(id))
            .or_abort(422)?;
        Some(qid)
    } else {
        None
    };

    repo::create_tutor_memory(scope, question_id, category, content).await?;
    Ok(Redirect::to("/memory"))
}

pub async fn update(Params(id): Params<i64>, request: Request) -> laravel::Result<Redirect> {
    let input: UpdateMemoryInput = request.parse()?;
    let content = input
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_abort(422)?;
    let category = input
        .category
        .as_deref()
        .map(str::trim)
        .filter(|c| MEMORY_CATEGORIES.contains(c));

    repo::update_tutor_memory(id, content, category)
        .await?
        .or_abort(404)?;
    Ok(Redirect::to("/memory"))
}

pub async fn destroy(Params(id): Params<i64>) -> laravel::Result<Redirect> {
    repo::delete_tutor_memory(id).await?;
    Ok(Redirect::to("/memory"))
}
