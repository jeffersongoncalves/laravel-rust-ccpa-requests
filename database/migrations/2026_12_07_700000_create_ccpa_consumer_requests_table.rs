use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("ccpa_consumer_requests", |table| {
            table.id();
            // String keys: subjects may use int, UUID or ULID keys. Null until the requester is identified.
            table.string("subject_type").nullable();
            table.string("subject_id").nullable();
            table.string("requester_name").nullable();
            table.string("requester_email").nullable();
            table.string("type").length(30);
            table.string("status").length(20).index();
            table.text("details").nullable();
            table.text("response").nullable();
            table.string("export_path").nullable();
            table.timestamp("due_at").index();
            table.timestamp("acknowledge_due_at").nullable();
            table.timestamp("acknowledged_at").nullable();
            table.timestamp("extended_at").nullable();
            table.text("extension_reason").nullable();
            table.timestamp("verified_at").nullable();
            table.timestamp("completed_at").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");

            table.index(["subject_type", "subject_id"]);
        })
        .await
}
