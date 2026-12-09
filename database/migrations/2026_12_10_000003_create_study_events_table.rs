use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("study_events", |table| {
            table.id();
            table.integer("question_id").index();
            table.string("subquestion_id").nullable();
            table.string("event_type").index();
            table.integer("old_level").nullable();
            table.integer("new_level").nullable();
            table.string("created_at").index();
        })
        .await
}
