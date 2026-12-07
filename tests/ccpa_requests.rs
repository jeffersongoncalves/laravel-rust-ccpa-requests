use laravel::config::Env;
use laravel::db::{self, values};
use laravel::testing::prelude::*;
use laravel_rust_ccpa::{CcpaServiceProvider, Field, ModelSpec, Strategy};
use laravel_rust_ccpa_requests::{
    CcpaRequestsServiceProvider, RequestType, Requester, acknowledge, acknowledgement_overdue,
    complete, export, extend, fulfil, open, overdue, reject, verify,
};
use laravel_rust_privacy::Subject;

fn app(deadline: &'static str, business_days: &'static str) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            ),
            ("SESSION_DRIVER", "memory"),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CCPA_REQUESTS_DEADLINE", deadline),
            ("CCPA_REQUESTS_ACKNOWLEDGE_BUSINESS_DAYS", business_days),
        ]))
        .with_providers(|providers| {
            providers.add(
                CcpaServiceProvider::new()
                    .model(
                        ModelSpec::new("User", "users")
                            .field(Field::new("email").anonymize(Strategy::Mask)),
                    )
                    .model(ModelSpec::new("Order", "orders").field(Field::new("address"))),
            );
            providers.add(CcpaRequestsServiceProvider::new().related("Order", "user_id"));
        })
        .refresh_database()
        .create()
}

async fn seed() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("email").nullable();
            table.timestamps();
        })
        .await?;
    connection
        .schema()
        .create("orders", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("address").nullable();
            table.timestamps();
        })
        .await?;
    db::table("users")
        .insert(values! { email: "ana@example.com" })
        .await?;
    for address in ["1 Main St", "2 Oak Ave"] {
        db::table("orders")
            .insert(values! { user_id: 1_i64, address: address })
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn know_exports_and_delete_erases_the_consumers_records() {
    app("45 days", "10")
        .scope(async || {
            seed().await?;
            laravel::storage::fake("local")?;
            let ana = Subject::new("User", 1);

            let data = export(&ana).await?;
            assert_eq!(data["User"][0]["email"], "ana@example.com");
            assert_eq!(data["Order"].as_array().map(Vec::len), Some(2));

            let mut know = open(RequestType::Know, None, Requester::default()).await?;
            assert!(fulfil(&mut know, None).await.is_err(), "not verified yet");
            verify(&mut know, Some(&ana)).await?;
            fulfil(&mut know, Some("Sent by email")).await?;
            assert_eq!(know.status, "completed");
            assert_eq!(
                know.export_path.as_deref(),
                Some("ccpa/requests/request-1.json")
            );
            let file = laravel::storage::default_disk()?
                .get(know.export_path.as_deref().unwrap())
                .await?;
            assert!(String::from_utf8_lossy(&file).contains("2 Oak Ave"));
            assert!(fulfil(&mut know, None).await.is_err(), "already closed");

            let mut delete = open(RequestType::Delete, Some(&ana), Requester::default()).await?;
            verify(&mut delete, None).await?;
            fulfil(&mut delete, None).await?;
            let data = export(&ana).await?;
            assert_eq!(data["User"][0]["email"], "a**************");
            assert!(data["Order"][0]["address"].is_null());
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn corrections_by_hand_and_overdue_tracking() {
    app("0 days", "0")
        .scope(async || {
            let requester = Requester {
                name: Some("Ana".into()),
                email: Some("ana@example.com".into()),
                details: Some("My address is wrong.".into()),
            };
            let mut correct = open(RequestType::Correct, None, requester).await?;
            verify(&mut correct, Some(&Subject::new("User", 1))).await?;
            assert!(
                fulfil(&mut correct, None).await.is_err(),
                "answered by hand"
            );

            assert_eq!(overdue().await?.len(), 1, "deadline of 0 days");
            assert!(
                acknowledgement_overdue().await?.is_empty(),
                "due at the end of today"
            );
            acknowledge(&mut correct).await?;
            assert!(correct.acknowledged_at.is_some());
            assert!(!correct.is_acknowledgement_overdue());
            assert!(
                extend(&mut correct, "Complex").await.is_err(),
                "past its deadline"
            );
            complete(&mut correct, Some("Address corrected.")).await?;
            assert!(overdue().await?.is_empty());

            let mut other = open(RequestType::Delete, None, Requester::default()).await?;
            reject(&mut other, "Identity not verified").await?;
            assert_eq!(other.status, "rejected");
            assert!(complete(&mut other, None).await.is_err());
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn forty_five_days_extended_once_and_ten_business_days_to_acknowledge() {
    app("45 days", "10")
        .scope(async || {
            let mut request = open(RequestType::Know, None, Requester::default()).await?;
            let days = request
                .due_at
                .duration_since(request.created_at)
                .as_secs()
                .saturating_add(43_200)
                / 86_400;
            assert_eq!(days, 45);
            let ack = request
                .acknowledge_due_at
                .unwrap()
                .duration_since(request.created_at)
                .as_secs()
                / 86_400;
            assert!((12..=14).contains(&ack), "10 weekdays, got {ack} days");

            extend(&mut request, "Reasonably necessary").await?;
            let total = request
                .due_at
                .duration_since(request.created_at)
                .as_secs()
                .saturating_add(43_200)
                / 86_400;
            assert_eq!(total, 90);
            assert!(extend(&mut request, "Again").await.is_err(), "only once");
            assert!(overdue().await?.is_empty());
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}
