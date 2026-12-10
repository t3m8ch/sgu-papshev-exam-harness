use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("app_settings", |table| {
            table.string("key");
            table.primary(["key"]);
            table.text("value");
            table.string("updated_at");
        })
        .await
}
