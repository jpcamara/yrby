use laravel::db::AnyTransaction;

// yrby-rails' schema, so a document moves between frameworks unchanged.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("y_documents", |table| {
            table.id();
            table.string("key").unique();
            table.binary("state").nullable();
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("y_document_updates", |table| {
            table.id();
            table.foreign_id("document_id").references("y_documents").cascade_on_delete();
            table.binary("payload");
            table.boolean("pending").default(false);
            table.timestamp("created_at");
            table.index(["document_id", "id"]);
        })
        .await
}
