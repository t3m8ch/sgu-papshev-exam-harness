use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("subquestions", |table| {
            table.string("id");
            table.primary(["id"]);
            table.integer("question_id").index();
            table.integer("sort_order");
            table.integer("global_order").index();
            table.text("title");
            table.boolean("is_structure").default(false);
            table.integer("familiarity").default(0).index();
            table.integer("study_count").default(0);
            table.string("last_studied_at").nullable();

            table
                .foreign(["question_id"])
                .references("questions", ["id"])
                .cascade_on_delete();
        })
        .await
}
