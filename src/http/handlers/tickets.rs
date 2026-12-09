use std::time::{SystemTime, UNIX_EPOCH};

use laravel::prelude::*;
use laravel::view::View;

use crate::db::repo;
use crate::domain::coverage::compute_coverage;
use crate::domain::tickets::build_tickets;

pub async fn index() -> laravel::Result<View> {
    let questions = repo::list_questions_with_subs().await?;
    let coverage = compute_coverage(&questions);
    let tickets = build_tickets(&questions);

    Ok(view(
        "tickets.index",
        data! {
            nav_active => "tickets",
            coverage,
            tickets,
            oob => false,
        },
    ))
}

pub async fn random_ticket() -> laravel::Result<View> {
    let questions = repo::list_questions_with_subs().await?;
    let tickets = build_tickets(&questions);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0);

    // Prefer tickets with <100% superficial readiness if any exist, else pick across all 22
    let unready: Vec<_> = tickets.iter().filter(|t| t.surf_pct < 100).collect();
    let chosen = if !unready.is_empty() {
        unready[nanos % unready.len()].clone()
    } else {
        tickets[nanos % tickets.len().max(1)].clone()
    };

    Ok(view("partials.random_ticket", data! { ticket => chosen }))
}
