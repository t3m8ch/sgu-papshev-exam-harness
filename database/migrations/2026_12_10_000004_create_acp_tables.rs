use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("acp_sessions", |table| {
            table.string("id");
            table.primary(["id"]);
            table.integer("question_id").index();
            table.string("subquestion_id").nullable();
            table.string("mode");
            table.string("acp_session_id").nullable();
            table.string("created_at");
            table.string("updated_at");
        })
        .await?;

    tx.schema()
        .create("acp_messages", |table| {
            table.id();
            table.string("session_id").index();
            table.string("role");
            table.text("content");
            table.string("created_at");

            table
                .foreign(["session_id"])
                .references("acp_sessions", ["id"])
                .cascade_on_delete();
        })
        .await
}
