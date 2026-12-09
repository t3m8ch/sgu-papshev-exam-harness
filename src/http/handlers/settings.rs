use laravel::prelude::*;

use crate::app::data_dir;
use crate::db::{repo, seeder};

pub async fn export_familiarity() -> laravel::Result<Response> {
    let questions = repo::list_questions_with_subs().await?;
    let payload = seeder::export_familiarity_json(&questions);

    Ok(Json(payload).with_header(
        "content-disposition",
        "attachment; filename=\"familiarity.json\"",
    ))
}

pub async fn reset_familiarity() -> laravel::Result<Redirect> {
    seeder::reset_familiarity_from_seed(&data_dir()).await?;
    Ok(Redirect::to("/"))
}
