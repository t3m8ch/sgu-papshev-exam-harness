use laravel::db::FromRow;
use serde::{Deserialize, Serialize};

pub const TOTAL_TICKETS: usize = 22;

/// Sentinel `question_id` stored in `acp_sessions` for global cross-course chats.
pub const GLOBAL_CHAT_QUESTION_ID: i64 = 0;

/// Canonical order of the 5 question types (matches `data/familiarity.json`).
pub const QUESTION_TYPES: [&str; 5] = [
    "паттерны",
    "термины",
    "диаграммы",
    "принципы",
    "формальные стандарты",
];

pub fn familiarity_label(level: i64) -> &'static str {
    match level {
        1 => "поверхностно",
        2 => "глубоко",
        _ => "не знаком",
    }
}

pub fn question_status_label(surf_count: usize, deep_count: usize, total: usize) -> &'static str {
    if total > 0 && deep_count == total {
        "глубоко"
    } else if surf_count > 0 {
        "поверхностно"
    } else {
        "не знаком"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct QuestionRow {
    pub id: i64,
    pub section: String,
    pub title: String,
    pub question_type: String,
    pub volume: String,
    pub grind: String,
    pub tickets_json: String,
    pub ticket_count: i64,
    pub structure_deducible: bool,
    pub source_files_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SubquestionRow {
    pub id: String,
    pub question_id: i64,
    pub sort_order: i64,
    pub global_order: i64,
    pub title: String,
    pub is_structure: bool,
    pub familiarity: i64,
    pub study_count: i64,
    pub last_studied_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionWithSubs {
    pub id: i64,
    pub section: String,
    pub title: String,
    pub question_type: String,
    pub volume: String,
    pub grind: String,
    pub tickets: Vec<i64>,
    pub ticket_count: usize,
    pub ticket_frequency_pct: f64,
    pub structure_deducible: bool,
    pub source_files: Vec<String>,
    pub subquestions: Vec<SubquestionRow>,
    pub total_subs: usize,
    pub surf_count: usize,
    pub deep_count: usize,
    pub surf_pct: usize,
    pub deep_pct: usize,
    pub status_label: String,
}

impl QuestionWithSubs {
    pub fn from_row_and_subs(row: QuestionRow, subquestions: Vec<SubquestionRow>) -> Self {
        let tickets: Vec<i64> = serde_json::from_str(&row.tickets_json).unwrap_or_default();
        let source_files: Vec<String> = serde_json::from_str(&row.source_files_json).unwrap_or_default();
        let ticket_count = tickets.len().max(row.ticket_count.max(0) as usize);
        let ticket_frequency_pct = (ticket_count as f64 / TOTAL_TICKETS as f64) * 100.0;
        let total_subs = subquestions.len();
        let surf_count = subquestions.iter().filter(|s| s.familiarity >= 1).count();
        let deep_count = subquestions.iter().filter(|s| s.familiarity == 2).count();
        let surf_pct = pct_rounded(surf_count, total_subs);
        let deep_pct = pct_rounded(deep_count, total_subs);
        let status_label = question_status_label(surf_count, deep_count, total_subs).to_string();

        Self {
            id: row.id,
            section: row.section,
            title: row.title,
            question_type: row.question_type,
            volume: row.volume,
            grind: row.grind,
            tickets,
            ticket_count,
            ticket_frequency_pct,
            structure_deducible: row.structure_deducible,
            source_files,
            subquestions,
            total_subs,
            surf_count,
            deep_count,
            surf_pct,
            deep_pct,
            status_label,
        }
    }

    pub fn unknown_count(&self) -> usize {
        self.total_subs.saturating_sub(self.surf_count)
    }
}

pub fn pct_rounded(num: usize, den: usize) -> usize {
    if den == 0 {
        0
    } else {
        ((num as f64 / den as f64) * 100.0).round() as usize
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct StudyEventRow {
    pub id: i64,
    pub question_id: i64,
    pub subquestion_id: Option<String>,
    pub event_type: String,
    pub old_level: Option<i64>,
    pub new_level: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AcpSessionRow {
    pub id: String,
    pub question_id: i64,
    pub subquestion_id: Option<String>,
    pub mode: String,
    pub acp_session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpSessionSummary {
    pub id: String,
    pub question_id: i64,
    pub subquestion_id: Option<String>,
    pub mode: String,
    pub mode_label: String,
    pub preview: String,
    pub message_count: usize,
    pub updated_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AcpMessageRow {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AcpMessageAttachmentRow {
    pub id: i64,
    pub message_id: i64,
    pub filename: String,
    pub mime_type: String,
    pub original_name: String,
    pub size_bytes: i64,
    pub created_at: String,
}

pub const MEMORY_CATEGORIES: [&str; 4] = ["mnemonic", "weak_spot", "preference", "bridge"];

pub fn memory_category_label(category: &str) -> &'static str {
    match category {
        "mnemonic" => "Мнемоника",
        "weak_spot" => "Пробел",
        "preference" => "Стиль обучения",
        "bridge" => "Связка",
        _ => "Заметка",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct TutorMemoryRow {
    pub id: i64,
    pub scope: String,
    pub question_id: Option<i64>,
    pub category: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}
