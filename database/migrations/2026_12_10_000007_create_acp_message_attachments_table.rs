use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("acp_message_attachments", |table| {
            table.id();
            table.integer("message_id").index();
            table.string("filename");
            table.string("mime_type");
            table.string("original_name");
            table.integer("size_bytes");
            table.string("created_at");

            table
                .foreign(["message_id"])
                .references("acp_messages", ["id"])
                .cascade_on_delete();
        })
        .await
}
