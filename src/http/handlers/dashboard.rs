use chrono::Utc;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::view::View;

use crate::db::repo;
use crate::domain::coverage::compute_coverage;
use crate::domain::scheduler::{PhaseMode, build_schedule};

#[laravel::query]
pub struct PhaseQuery {
    #[default]
    pub phase: String,
}

#[laravel::input]
pub struct PhaseInput {
    pub phase: Option<String>,
}

pub async fn index(Query(query): Query<PhaseQuery>) -> laravel::Result<View> {
    let mode = PhaseMode::from_param((!query.phase.is_empty()).then_some(query.phase.as_str()));
    let questions = repo::list_questions_with_subs().await?;
    let recent_events = repo::recent_study_events(40).await?;
    let coverage = compute_coverage(&questions);
    let schedule = build_schedule(&questions, &recent_events, &coverage, mode, Utc::now());

    Ok(view(
        "dashboard",
        data! {
            nav_active => "dashboard",
            coverage,
            schedule,
            phase_mode => mode.as_str(),
            context => "dashboard",
            oob => false,
        },
    ))
}

pub async fn queue_partial(Query(query): Query<PhaseQuery>) -> laravel::Result<View> {
    let mode = PhaseMode::from_param((!query.phase.is_empty()).then_some(query.phase.as_str()));
    let questions = repo::list_questions_with_subs().await?;
    let recent_events = repo::recent_study_events(40).await?;
    let coverage = compute_coverage(&questions);
    let schedule = build_schedule(&questions, &recent_events, &coverage, mode, Utc::now());

    Ok(view(
        "partials.queue_panel",
        data! {
            coverage,
            schedule,
            phase_mode => mode.as_str(),
            context => "dashboard",
            oob => false,
        },
    ))
}

pub async fn skip_question(Params(id): Params<i64>, request: Request) -> laravel::Result<View> {
    let input = request.parse::<PhaseInput>().ok();
    let mode = PhaseMode::from_param(input.as_ref().and_then(|i| i.phase.as_deref()));

    repo::record_study_event(id, None, "queue_skip", None, None).await?;

    let questions = repo::list_questions_with_subs().await?;
    let recent_events = repo::recent_study_events(40).await?;
    let coverage = compute_coverage(&questions);
    let schedule = build_schedule(&questions, &recent_events, &coverage, mode, Utc::now());

    Ok(view(
        "partials.queue_panel",
        data! {
            coverage,
            schedule,
            phase_mode => mode.as_str(),
            context => "dashboard",
            oob => false,
        },
    ))
}
