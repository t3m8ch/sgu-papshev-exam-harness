use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tutor_memories", |table| {
            table.id();
            table.string("scope").index();
            table.integer("question_id").nullable().index();
            table.string("category").index();
            table.text("content");
            table.string("created_at");
            table.string("updated_at");
        })
        .await
}
