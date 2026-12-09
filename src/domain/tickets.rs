use serde::{Deserialize, Serialize};

use crate::db::models::{QuestionWithSubs, TOTAL_TICKETS, pct_rounded, question_status_label};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketQuestionBrief {
    pub id: i64,
    pub title: String,
    pub question_type: String,
    pub grind: String,
    pub surf_pct: usize,
    pub deep_pct: usize,
    pub status_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketSummary {
    pub number: i64,
    pub questions: Vec<TicketQuestionBrief>,
    pub total_subs: usize,
    pub surf_count: usize,
    pub deep_count: usize,
    pub surf_pct: usize,
    pub deep_pct: usize,
    pub status_label: String,
}

pub fn build_tickets(questions: &[QuestionWithSubs]) -> Vec<TicketSummary> {
    (1..=TOTAL_TICKETS as i64)
        .map(|ticket_num| {
            let matching: Vec<&QuestionWithSubs> = questions
                .iter()
                .filter(|q| q.tickets.contains(&ticket_num))
                .collect();

            let mut total_subs = 0usize;
            let mut surf_count = 0usize;
            let mut deep_count = 0usize;

            let briefs = matching
                .into_iter()
                .map(|q| {
                    total_subs += q.total_subs();
                    surf_count += q.surf_count();
                    deep_count += q.deep_count();
                    TicketQuestionBrief {
                        id: q.id,
                        title: q.title.clone(),
                        question_type: q.question_type.clone(),
                        grind: q.grind.clone(),
                        surf_pct: q.surf_pct(),
                        deep_pct: q.deep_pct(),
                        status_label: q.status_label().to_string(),
                    }
                })
                .collect();

            TicketSummary {
                number: ticket_num,
                questions: briefs,
                total_subs,
                surf_count,
                deep_count,
                surf_pct: pct_rounded(surf_count, total_subs),
                deep_pct: pct_rounded(deep_count, total_subs),
                status_label: question_status_label(surf_count, deep_count, total_subs).to_string(),
            }
        })
        .collect()
}
