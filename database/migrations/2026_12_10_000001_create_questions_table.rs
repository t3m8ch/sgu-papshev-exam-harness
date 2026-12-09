use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("questions", |table| {
            table.integer("id");
            table.primary(["id"]);
            table.text("section");
            table.text("title");
            table.string("question_type").index();
            table.string("volume");
            table.string("grind").index();
            table.text("tickets_json");
            table.integer("ticket_count");
            table.boolean("structure_deducible");
            table.text("source_files_json");
        })
        .await
}
