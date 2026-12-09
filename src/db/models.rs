use laravel::db::FromRow;
use serde::{Deserialize, Serialize};

pub const TOTAL_TICKETS: usize = 22;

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
}

impl QuestionWithSubs {
    pub fn from_row_and_subs(row: QuestionRow, subquestions: Vec<SubquestionRow>) -> Self {
        let tickets: Vec<i64> = serde_json::from_str(&row.tickets_json).unwrap_or_default();
        let source_files: Vec<String> = serde_json::from_str(&row.source_files_json).unwrap_or_default();
        let ticket_count = tickets.len().max(row.ticket_count.max(0) as usize);
        let ticket_frequency_pct = (ticket_count as f64 / TOTAL_TICKETS as f64) * 100.0;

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
        }
    }

    pub fn surf_count(&self) -> usize {
        self.subquestions.iter().filter(|s| s.familiarity >= 1).count()
    }

    pub fn deep_count(&self) -> usize {
        self.subquestions.iter().filter(|s| s.familiarity == 2).count()
    }

    pub fn unknown_count(&self) -> usize {
        self.subquestions.iter().filter(|s| s.familiarity == 0).count()
    }

    pub fn total_subs(&self) -> usize {
        self.subquestions.len()
    }

    pub fn surf_pct(&self) -> usize {
        pct_rounded(self.surf_count(), self.total_subs())
    }

    pub fn deep_pct(&self) -> usize {
        pct_rounded(self.deep_count(), self.total_subs())
    }

    pub fn status_label(&self) -> &'static str {
        question_status_label(self.surf_count(), self.deep_count(), self.total_subs())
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

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AcpMessageRow {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}
