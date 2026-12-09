use serde::{Deserialize, Serialize};

use crate::db::models::{QUESTION_TYPES, QuestionWithSubs, pct_rounded};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudyPhase {
    Surface,
    Deep,
}

impl StudyPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Surface => "surface",
            Self::Deep => "deep",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Surface => "Фаза 1: Поверхностное покрытие",
            Self::Deep => "Фаза 2: Глубокое погружение",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Surface => {
                "Приоритет — довести поверхностное знакомство со всеми вопросами и подвопросами близко к 100%."
            }
            Self::Deep => {
                "Базовое покрытие закрыто — углубляем знакомые темы до уверенного экзаменационного уровня."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeCoverage {
    pub total: usize,
    pub surf_count: usize,
    pub deep_count: usize,
    pub surf_pct: usize,
    pub deep_pct: usize,
    pub surf_pct_exact: f64,
    pub deep_pct_exact: f64,
}

impl TypeCoverage {
    pub fn from_counts(total: usize, surf_count: usize, deep_count: usize) -> Self {
        let surf_pct_exact = if total == 0 {
            0.0
        } else {
            (surf_count as f64 / total as f64) * 100.0
        };
        let deep_pct_exact = if total == 0 {
            0.0
        } else {
            (deep_count as f64 / total as f64) * 100.0
        };

        Self {
            total,
            surf_count,
            deep_count,
            surf_pct: pct_rounded(surf_count, total),
            deep_pct: pct_rounded(deep_count, total),
            surf_pct_exact,
            deep_pct_exact,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamedTypeCoverage {
    pub key: String,
    pub label: String,
    pub coverage: TypeCoverage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageMetrics {
    pub overall: TypeCoverage,
    pub by_type: Vec<NamedTypeCoverage>,
    pub active_phase: StudyPhase,
    pub unknown_count: usize,
    pub shallow_only_count: usize,
}

fn type_display_label(key: &str) -> String {
    match key {
        "паттерны" => "Паттерны".to_string(),
        "термины" => "Термины".to_string(),
        "диаграммы" => "Диаграммы".to_string(),
        "принципы" => "Принципы".to_string(),
        "формальные стандарты" => "Формальные стандарты".to_string(),
        other => other.to_string(),
    }
}

pub fn compute_coverage(questions: &[QuestionWithSubs]) -> CoverageMetrics {
    let mut total = 0usize;
    let mut surf = 0usize;
    let mut deep = 0usize;

    for q in questions {
        for sub in &q.subquestions {
            total += 1;
            if sub.familiarity >= 1 {
                surf += 1;
            }
            if sub.familiarity == 2 {
                deep += 1;
            }
        }
    }

    let overall = TypeCoverage::from_counts(total, surf, deep);

    let by_type = QUESTION_TYPES
        .iter()
        .map(|&t| {
            let mut t_total = 0usize;
            let mut t_surf = 0usize;
            let mut t_deep = 0usize;
            for q in questions.iter().filter(|q| q.question_type == t) {
                for sub in &q.subquestions {
                    t_total += 1;
                    if sub.familiarity >= 1 {
                        t_surf += 1;
                    }
                    if sub.familiarity == 2 {
                        t_deep += 1;
                    }
                }
            }
            NamedTypeCoverage {
                key: t.to_string(),
                label: type_display_label(t),
                coverage: TypeCoverage::from_counts(t_total, t_surf, t_deep),
            }
        })
        .collect();

    let unknown_count = total.saturating_sub(surf);
    let shallow_only_count = surf.saturating_sub(deep);

    // Phase 1 stays active until superficial+ coverage reaches 95% (or 0 unknown left if <20 items)
    let active_phase = if unknown_count > 0 && overall.surf_pct_exact < 95.0 {
        StudyPhase::Surface
    } else {
        StudyPhase::Deep
    };

    CoverageMetrics {
        overall,
        by_type,
        active_phase,
        unknown_count,
        shallow_only_count,
    }
}
