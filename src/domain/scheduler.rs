use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::db::models::{QuestionWithSubs, StudyEventRow, SubquestionRow};
use crate::domain::coverage::{CoverageMetrics, StudyPhase};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseMode {
    Auto,
    Surface,
    Deep,
}

impl PhaseMode {
    pub fn from_param(value: Option<&str>) -> Self {
        match value.unwrap_or("auto") {
            "surface" | "1" => Self::Surface,
            "deep" | "2" => Self::Deep,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Surface => "surface",
            Self::Deep => "deep",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaceRole {
    Focus,
    Heavy,
    Recovery,
    Standard,
}

impl PaceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Heavy => "heavy",
            Self::Recovery => "recovery",
            Self::Standard => "standard",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Focus => "Частый / ключевой",
            Self::Heavy => "Нагрузка (зубрёжка)",
            Self::Recovery => "Разгрузка (фановый)",
            Self::Standard => "Стабильный темп",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendedSubquestion {
    pub id: String,
    pub title: String,
    pub is_structure: bool,
    pub familiarity: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledItem {
    pub question: QuestionWithSubs,
    pub base_score: f64,
    pub paced_score: f64,
    pub pace_role: PaceRole,
    pub pace_label: String,
    pub rationale: String,
    pub next_subquestion: Option<RecommendedSubquestion>,
    pub needs_structure_first: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulePlan {
    pub requested_mode: PhaseMode,
    pub effective_phase: StudyPhase,
    pub spotlight: Option<ScheduledItem>,
    pub queue: Vec<ScheduledItem>,
    pub total_candidates: usize,
    pub all_done: bool,
}

fn grind_weight(grind: &str) -> f64 {
    match grind {
        "гигадрочный" => 1.0,
        "среднедрочный" => 0.6,
        "фановый" => 0.2,
        _ => 0.5,
    }
}

fn is_heavy_grind(grind: &str) -> bool {
    grind == "гигадрочный"
}

fn is_fun_grind(grind: &str) -> bool {
    grind == "фановый"
}

fn pick_next_subquestion(question: &QuestionWithSubs, phase: StudyPhase) -> (Option<SubquestionRow>, bool) {
    let target_max_level = match phase {
        StudyPhase::Surface => 0,
        StudyPhase::Deep => 1,
    };

    if !question.structure_deducible
        && let Some(structure_sub) = question
            .subquestions
            .iter()
            .find(|s| s.is_structure && s.familiarity <= target_max_level)
    {
        return (Some(structure_sub.clone()), true);
    }

    let next = match phase {
        StudyPhase::Surface => question.subquestions.iter().find(|s| s.familiarity == 0),
        StudyPhase::Deep => question
            .subquestions
            .iter()
            .filter(|s| s.familiarity < 2)
            .min_by_key(|s| (s.familiarity, s.sort_order)),
    };

    (next.cloned(), false)
}

#[derive(Debug, Clone)]
struct Candidate<'a> {
    question: &'a QuestionWithSubs,
    base_score: f64,
    next_sub: Option<SubquestionRow>,
    needs_structure_first: bool,
}

pub fn build_schedule(
    questions: &[QuestionWithSubs],
    recent_events: &[StudyEventRow],
    coverage: &CoverageMetrics,
    mode: PhaseMode,
    now: DateTime<Utc>,
) -> SchedulePlan {
    let has_any_unknown = questions.iter().any(|q| q.unknown_count() > 0);
    let effective_phase = match mode {
        PhaseMode::Auto => {
            if !has_any_unknown {
                StudyPhase::Deep
            } else {
                coverage.active_phase
            }
        }
        PhaseMode::Surface => StudyPhase::Surface,
        PhaseMode::Deep => StudyPhase::Deep,
    };

    let max_freq = questions
        .iter()
        .map(|q| q.ticket_frequency_pct)
        .fold(1.0_f64, f64::max);

    let type_gap_map: HashMap<&str, f64> = coverage
        .by_type
        .iter()
        .map(|tc| {
            let ratio = match effective_phase {
                StudyPhase::Surface => tc.coverage.surf_pct_exact / 100.0,
                StudyPhase::Deep => tc.coverage.deep_pct_exact / 100.0,
            };
            (tc.key.as_str(), 1.0 - ratio)
        })
        .collect();

    let skip_cutoff = now - Duration::minutes(30);
    let recently_skipped: HashSet<i64> = recent_events
        .iter()
        .filter(|e| e.event_type == "queue_skip")
        .filter_map(|e| {
            DateTime::parse_from_rfc3339(&e.created_at)
                .ok()
                .map(|dt| (e.question_id, dt.with_timezone(&Utc)))
        })
        .filter(|(_, dt)| *dt >= skip_cutoff)
        .map(|(qid, _)| qid)
        .collect();

    let mut candidates: Vec<Candidate<'_>> = questions
        .iter()
        .filter(|q| match effective_phase {
            StudyPhase::Surface => q.unknown_count() > 0,
            StudyPhase::Deep => q.deep_count() < q.total_subs(),
        })
        .map(|q| {
            let total = q.total_subs().max(1) as f64;
            let freq_norm = (q.ticket_frequency_pct / max_freq).clamp(0.0, 1.0);
            let grind_norm = grind_weight(&q.grind);
            let unfam_norm = match effective_phase {
                StudyPhase::Surface => {
                    let unknown_ratio = q.unknown_count() as f64 / total;
                    let untouched_bonus = if q.surf_count() == 0 { 0.25 } else { 0.0 };
                    unknown_ratio * 0.75 + untouched_bonus
                }
                StudyPhase::Deep => {
                    let not_deep_ratio = (q.total_subs() - q.deep_count()) as f64 / total;
                    let zero_deep_bonus = if q.deep_count() == 0 { 0.25 } else { 0.0 };
                    not_deep_ratio * 0.75 + zero_deep_bonus
                }
            };
            let type_gap_boost = type_gap_map
                .get(q.question_type.as_str())
                .copied()
                .unwrap_or(0.0)
                * 0.08;
            let skip_penalty = if recently_skipped.contains(&q.id) {
                0.50
            } else {
                0.0
            };

            let base_score =
                0.38 * freq_norm + 0.32 * grind_norm + 0.30 * unfam_norm + type_gap_boost - skip_penalty;
            let (next_sub, needs_structure_first) = pick_next_subquestion(q, effective_phase);

            Candidate {
                question: q,
                base_score,
                next_sub,
                needs_structure_first,
            }
        })
        .collect();

    // Seed initial anti-burnout fatigue state from recent study history
    let q_by_id: HashMap<i64, &QuestionWithSubs> = questions.iter().map(|q| (q.id, q)).collect();
    let mut recent_q_ids: Vec<i64> = Vec::new();
    for ev in recent_events {
        if ev.event_type == "familiarity_change" || ev.event_type == "ai_session" {
            if recent_q_ids.last().copied() != Some(ev.question_id) {
                recent_q_ids.push(ev.question_id);
            }
            if recent_q_ids.len() >= 3 {
                break;
            }
        }
    }

    let mut last_was_heavy = recent_q_ids
        .first()
        .and_then(|id| q_by_id.get(id))
        .is_some_and(|q| is_heavy_grind(&q.grind));

    let mut consecutive_non_fun: usize = 0;
    for qid in &recent_q_ids {
        if let Some(q) = q_by_id.get(qid) {
            if is_fun_grind(&q.grind) {
                break;
            }
            consecutive_non_fun += 1;
        }
    }

    let mut last_volume: Option<String> = recent_q_ids
        .first()
        .and_then(|id| q_by_id.get(id))
        .map(|q| q.volume.clone());
    let mut last_type: Option<String> = recent_q_ids
        .first()
        .and_then(|id| q_by_id.get(id))
        .map(|q| q.question_type.clone());

    let total_candidates = candidates.len();
    let mut scheduled = Vec::with_capacity(total_candidates);

    while !candidates.is_empty() {
        let has_non_heavy = candidates.iter().any(|c| !is_heavy_grind(&c.question.grind));
        let has_fun = candidates.iter().any(|c| is_fun_grind(&c.question.grind));
        let recovery_needed = last_was_heavy || consecutive_non_fun >= 2;

        let mut best_idx = 0usize;
        let mut best_paced_score = f64::NEG_INFINITY;

        for (idx, cand) in candidates.iter().enumerate() {
            // Hard rule 1: Never schedule two гигадрочный questions back-to-back while alternatives exist
            if last_was_heavy && has_non_heavy && is_heavy_grind(&cand.question.grind) {
                continue;
            }

            let mut score = cand.base_score;

            // Hard/strong recovery pacing after heavy or 2+ non-fun questions
            if recovery_needed && has_fun {
                if is_fun_grind(&cand.question.grind) {
                    score += if last_was_heavy { 0.85 } else { 0.75 };
                } else {
                    score -= 0.40;
                }
            } else if last_was_heavy && !has_fun {
                // No fun left: prefer small/medium over large
                if cand.question.volume == "небольшой" {
                    score += 0.25;
                }
            }

            // Soft rule: avoid back-to-back large volume and identical topic type
            if last_volume.as_deref() == Some("большой") && cand.question.volume == "большой" {
                score -= 0.20;
            }
            if last_type.as_deref() == Some(cand.question.question_type.as_str()) {
                score -= 0.15;
            }

            if score > best_paced_score
                || ((score - best_paced_score).abs() < 1e-9
                    && cand.question.id < candidates[best_idx].question.id)
            {
                best_paced_score = score;
                best_idx = idx;
            }
        }

        let chosen = candidates.remove(best_idx);
        let q = chosen.question;

        let pace_role = if recovery_needed && is_fun_grind(&q.grind) {
            PaceRole::Recovery
        } else if is_heavy_grind(&q.grind) {
            PaceRole::Heavy
        } else if q.ticket_frequency_pct >= 8.0 {
            PaceRole::Focus
        } else {
            PaceRole::Standard
        };

        let rationale = build_rationale(
            q,
            effective_phase,
            pace_role,
            chosen.needs_structure_first,
            last_was_heavy,
            consecutive_non_fun,
        );

        last_was_heavy = is_heavy_grind(&q.grind);
        if is_fun_grind(&q.grind) {
            consecutive_non_fun = 0;
        } else {
            consecutive_non_fun += 1;
        }
        last_volume = Some(q.volume.clone());
        last_type = Some(q.question_type.clone());

        scheduled.push(ScheduledItem {
            question: q.clone(),
            base_score: chosen.base_score,
            paced_score: best_paced_score,
            pace_role,
            pace_label: pace_role.label().to_string(),
            rationale,
            next_subquestion: chosen.next_sub.map(|s| RecommendedSubquestion {
                id: s.id,
                title: s.title,
                is_structure: s.is_structure,
                familiarity: s.familiarity,
            }),
            needs_structure_first: chosen.needs_structure_first,
        });
    }

    let all_done = scheduled.is_empty();
    let spotlight = if scheduled.is_empty() {
        None
    } else {
        Some(scheduled[0].clone())
    };
    let queue = if scheduled.len() > 1 {
        scheduled[1..].to_vec()
    } else {
        Vec::new()
    };

    SchedulePlan {
        requested_mode: mode,
        effective_phase,
        spotlight,
        queue,
        total_candidates,
        all_done,
    }
}

fn build_rationale(
    q: &QuestionWithSubs,
    phase: StudyPhase,
    role: PaceRole,
    needs_structure_first: bool,
    last_was_heavy: bool,
    consecutive_non_fun: usize,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    if needs_structure_first {
        parts.push("Сначала выучи структуру ответа".to_string());
    }

    match role {
        PaceRole::Recovery => {
            if last_was_heavy {
                parts.push("Разгрузка после гигадрочной темы".to_string());
            } else if consecutive_non_fun >= 2 {
                parts.push("Ритм-брейк после плотных вопросов".to_string());
            } else {
                parts.push("Фановый вопрос для темпа".to_string());
            }
        }
        PaceRole::Heavy => {
            parts.push("Гигадрочный — лучше закрыть на свежую голову".to_string());
        }
        PaceRole::Focus => {
            parts.push(format!(
                "Встречается часто: {:.1}% билетов",
                q.ticket_frequency_pct
            ));
        }
        PaceRole::Standard => {
            if phase == StudyPhase::Surface && q.surf_count() == 0 {
                parts.push("Ещё не изучен (0%)".to_string());
            } else if phase == StudyPhase::Deep {
                parts.push("Доводим до глубокого уровня".to_string());
            } else {
                parts.push("Закрытие пробелов поверхностного слоя".to_string());
            }
        }
    }

    if q.ticket_frequency_pct >= 8.0 && role != PaceRole::Focus {
        parts.push(format!("{:.1}% билетов", q.ticket_frequency_pct));
    }

    parts.join(" • ")
}
