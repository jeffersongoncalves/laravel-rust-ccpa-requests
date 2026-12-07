//! CCPA/CPRA verifiable consumer requests (Cal. Civ. Code §§1798.105, 1798.106, 1798.110 and
//! 1798.115) for Laravel for Rust: open a request, acknowledge it within 10 business days (CCPA
//! Regulations §7021), verify the requester, fulfil the right to know (a JSON export on a disk) or
//! to delete (the privacy engine's anonymization) on its own, answer corrections by hand, track
//! the 45-day deadline and its one 45-day extension (§1798.130(a)(2)(A)) and list overdue requests
//! (`ccpa:requests-overdue`). Opt-outs need no verification: see laravel-rust-ccpa-opt-out.

use laravel::config::{Config, Env};
use laravel::console::clap;
use laravel::container::Registrar;
use laravel::db::{self, col};
use laravel::foundation::ServiceProvider;
use laravel::model::{create, model, update};
use laravel::time::civil::Weekday;
use laravel::time::{Span, Timestamp, ToSpan, tz::TimeZone};
use laravel_rust_privacy::{Key, Record, Subject};
use serde_json::{Map, Value};

/// Consumer rights handled as verifiable requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestType {
    /// §§1798.110 and 1798.115: categories and specific pieces of personal information.
    Know,
    /// §1798.105.
    Delete,
    /// §1798.106: correct inaccurate personal information.
    Correct,
}

impl RequestType {
    pub const ALL: [Self; 3] = [Self::Know, Self::Delete, Self::Correct];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Know => "know",
            Self::Delete => "delete",
            Self::Correct => "correct",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// Types [`fulfil`] handles on its own; the others are answered by hand, then [`complete`].
    #[must_use]
    pub fn is_automatic(self) -> bool {
        matches!(self, Self::Know | Self::Delete)
    }
}

/// `pending`, `completed` or `rejected`.
pub const PENDING: &str = "pending";
pub const COMPLETED: &str = "completed";
pub const REJECTED: &str = "rejected";

#[model(table = "ccpa_consumer_requests")]
pub struct ConsumerRequest {
    pub id: i64,
    pub subject_type: Option<String>,
    pub subject_id: Option<String>,
    pub requester_name: Option<String>,
    pub requester_email: Option<String>,
    /// A [`RequestType`] as text.
    pub r#type: String,
    /// [`PENDING`], [`COMPLETED`] or [`REJECTED`].
    pub status: String,
    pub details: Option<String>,
    pub response: Option<String>,
    pub export_path: Option<String>,
    pub due_at: Timestamp,
    pub acknowledge_due_at: Option<Timestamp>,
    pub acknowledged_at: Option<Timestamp>,
    pub extended_at: Option<Timestamp>,
    pub extension_reason: Option<String>,
    pub verified_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl ConsumerRequest {
    #[must_use]
    pub fn kind(&self) -> Option<RequestType> {
        RequestType::parse(&self.r#type)
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.status == PENDING
    }

    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.verified_at.is_some()
    }

    #[must_use]
    pub fn is_overdue(&self) -> bool {
        self.is_open() && self.due_at < Timestamp::now()
    }

    /// Open, not acknowledged, past the 10 business days (Regulations §7021).
    #[must_use]
    pub fn is_acknowledgement_overdue(&self) -> bool {
        self.is_open()
            && self.acknowledged_at.is_none()
            && self
                .acknowledge_due_at
                .is_some_and(|at| at < Timestamp::now())
    }

    #[must_use]
    pub fn subject(&self) -> Option<Subject> {
        Some(Subject::new(
            self.subject_type.clone()?,
            self.subject_id.clone()?,
        ))
    }
}

/// Who asks, when not (yet) a known user.
#[derive(Debug, Clone, Default)]
pub struct Requester {
    pub name: Option<String>,
    pub email: Option<String>,
    pub details: Option<String>,
}

/// Package config, from `CCPA_REQUESTS_*`.
#[derive(Debug, Clone)]
pub struct RequestsConfig {
    /// `CCPA_REQUESTS_DEADLINE`, default `45 days` (§1798.130(a)(2)(A)).
    pub deadline: Span,
    /// `CCPA_REQUESTS_EXTENSION`, default `45 days`: the one-time extension.
    pub extension: Span,
    /// `CCPA_REQUESTS_ACKNOWLEDGE_BUSINESS_DAYS`, default 10 (Regulations §7021(a)).
    pub acknowledge_business_days: i64,
    /// `CCPA_REQUESTS_DISK` (the default disk when unset) and `CCPA_REQUESTS_DIRECTORY`
    /// (`ccpa/requests`). Keep it private: the file holds the consumer's personal information.
    pub disk: Option<String>,
    pub directory: String,
    /// Other models holding a consumer's data: (privacy model name, column holding the subject id).
    pub related: Vec<(String, String)>,
}

fn config() -> RequestsConfig {
    laravel::config::config()
        .section::<RequestsConfig>()
        .clone()
}

fn closed(request: &ConsumerRequest) -> laravel::Result<()> {
    if request.is_open() {
        return Ok(());
    }
    Err(laravel::Error::msg(format!(
        "Request [{}] is already closed.",
        request.id
    )))
}

fn add_span(at: Timestamp, span: Span) -> laravel::Result<Timestamp> {
    Ok(at
        .to_zoned_datetime(TimeZone::UTC)
        .checked_add(span)?
        .timestamp())
}

/// The end (UTC) of the `days`-th weekday after `at`.
fn add_business_days(at: Timestamp, days: i64) -> laravel::Result<Timestamp> {
    let mut date = at.to_zoned_datetime(TimeZone::UTC).date();
    let mut left = days;
    while left > 0 {
        date = date.tomorrow()?;
        if !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday) {
            left -= 1;
        }
    }
    Ok(date
        .at(23, 59, 59, 999_999_999)
        .to_zoned_datetime(TimeZone::UTC)?
        .timestamp())
}

/// Open a request, due after `deadline`; acknowledgement due after `acknowledge_business_days`.
///
/// # Errors
///
/// When the insert fails.
pub async fn open(
    kind: RequestType,
    subject: Option<&Subject>,
    requester: Requester,
) -> laravel::Result<ConsumerRequest> {
    let config = config();
    let now = Timestamp::now();
    let due_at = add_span(now, config.deadline)?;
    let acknowledge_due_at = Some(add_business_days(now, config.acknowledge_business_days)?);
    create!(ConsumerRequest {
        subject_type: subject.map(|s| s.kind.clone()),
        subject_id: subject.map(|s| s.id.clone()),
        requester_name: requester.name,
        requester_email: requester.email,
        r#type: kind.as_str(),
        status: PENDING,
        details: requester.details,
        response: None::<String>,
        export_path: None::<String>,
        due_at,
        acknowledge_due_at,
        acknowledged_at: None::<Timestamp>,
        extended_at: None::<Timestamp>,
        extension_reason: None::<String>,
        verified_at: None::<Timestamp>,
        completed_at: None::<Timestamp>,
    })
    .await
}

/// Record that you confirmed receipt and explained how you will verify and answer
/// (Regulations §7021).
///
/// # Errors
///
/// When the update fails.
pub async fn acknowledge(request: &mut ConsumerRequest) -> laravel::Result<()> {
    update!(request {
        acknowledged_at: Some(Timestamp::now())
    })
    .await
}

/// Mark the requester's identity as checked, attaching the subject when given. Required before
/// [`fulfil`]: never export or erase on an unverified request.
///
/// # Errors
///
/// When the update fails.
pub async fn verify(
    request: &mut ConsumerRequest,
    subject: Option<&Subject>,
) -> laravel::Result<()> {
    let (kind, id) = match subject {
        Some(s) => (Some(s.kind.clone()), Some(s.id.clone())),
        None => (request.subject_type.clone(), request.subject_id.clone()),
    };
    update!(request {
        verified_at: Some(Timestamp::now()),
        subject_type: kind,
        subject_id: id,
    })
    .await
}

/// Push the deadline back once by `extension` when reasonably necessary (§1798.130(a)(2)(A)).
/// Tell the consumer, with `reason`, within the first 45 days.
///
/// # Errors
///
/// When the request is closed, already extended or past its deadline; or the update fails.
pub async fn extend(request: &mut ConsumerRequest, reason: &str) -> laravel::Result<()> {
    if !request.is_open() || request.extended_at.is_some() {
        return Err(laravel::Error::msg(format!(
            "Request [{}] is closed or was already extended.",
            request.id
        )));
    }
    if request.due_at < Timestamp::now() {
        return Err(laravel::Error::msg(format!(
            "Request [{}] is past its deadline: extend it within the first 45 days.",
            request.id
        )));
    }
    let due_at = add_span(request.due_at, config().extension)?;
    update!(request {
        due_at: due_at,
        extended_at: Some(Timestamp::now()),
        extension_reason: Some(reason.to_owned()),
    })
    .await
}

/// Handle an automatic request (know: export to a file; delete: anonymize),
/// then complete it.
///
/// # Errors
///
/// When the request is closed, unverified, answered by hand, or has no subject; or when the
/// export or erasure fails.
pub async fn fulfil(request: &mut ConsumerRequest, response: Option<&str>) -> laravel::Result<()> {
    closed(request)?;
    if !request.is_verified() {
        return Err(laravel::Error::msg(format!(
            "Verify the requester's identity before fulfilling request [{}].",
            request.id
        )));
    }
    let kind = request
        .kind()
        .filter(|kind| kind.is_automatic())
        .ok_or_else(|| {
            laravel::Error::msg(format!(
                "Requests of type [{}] are answered by hand: call complete() when done.",
                request.r#type
            ))
        })?;
    let subject = request.subject().ok_or_else(|| {
        laravel::Error::msg(format!(
            "Request [{}] has no consumer: pass one to verify().",
            request.id
        ))
    })?;
    if kind == RequestType::Know {
        let path = export_to_file(&subject, &format!("request-{}.json", request.id)).await?;
        update!(request {
            export_path: Some(path)
        })
        .await?;
    } else {
        erase(&subject).await?;
    }
    close(request, COMPLETED, response).await
}

/// Close a request answered by hand.
///
/// # Errors
///
/// When the request is closed or the update fails.
pub async fn complete(
    request: &mut ConsumerRequest,
    response: Option<&str>,
) -> laravel::Result<()> {
    closed(request)?;
    close(request, COMPLETED, response).await
}

/// Refuse a request, with the reason (such as an unverifiable identity).
///
/// # Errors
///
/// When the request is closed or the update fails.
pub async fn reject(request: &mut ConsumerRequest, reason: &str) -> laravel::Result<()> {
    closed(request)?;
    close(request, REJECTED, Some(reason)).await
}

async fn close(
    request: &mut ConsumerRequest,
    status: &str,
    response: Option<&str>,
) -> laravel::Result<()> {
    update!(request {
        status: status,
        response: response.map(str::to_owned),
        completed_at: Some(Timestamp::now()),
    })
    .await
}

/// A key as the column most likely holds it: an integer when it parses as one.
fn key(id: &str) -> Key {
    id.parse::<i64>().map_or_else(|_| Key::from(id), Key::from)
}

/// Every record of the subject: `(privacy model name, key)`. The subject's own row when its
/// `kind` is a registered privacy model, plus the related models' rows pointing at it.
///
/// # Errors
///
/// When a query fails or a related model isn't registered.
pub async fn records(subject: &Subject) -> laravel::Result<Vec<(String, Key)>> {
    let privacy = laravel::config::config()
        .section::<laravel_rust_privacy::PrivacyConfig>()
        .clone();
    let mut found = Vec::new();
    if privacy.model(&subject.kind).is_ok() {
        found.push((subject.kind.clone(), key(&subject.id)));
    }
    for (name, column) in config().related {
        let spec = privacy.model(&name)?;
        let filter = match key(&subject.id) {
            Key::Int(id) => col(column.as_str()).eq(id),
            Key::Text(id) => col(column.as_str()).eq(id),
        };
        let rows: Vec<Record> = db::table(spec.table.as_str())
            .select([spec.key.as_str()])
            .filter(filter)
            .order_by(spec.key.as_str())
            .get()
            .await?;
        for row in rows {
            match row.0.get(&spec.key) {
                Some(Value::Number(n)) if n.is_i64() => {
                    found.push((name.clone(), Key::Int(n.as_i64().unwrap_or_default())))
                }
                Some(Value::String(text)) => found.push((name.clone(), Key::from(text.as_str()))),
                _ => {}
            }
        }
    }
    Ok(found)
}

/// The consumer's declared personal information (right to know, §1798.110), grouped by privacy model: `{"User": [{..}], "Order": [..]}`.
///
/// # Errors
///
/// When a query fails.
pub async fn export(subject: &Subject) -> laravel::Result<Map<String, Value>> {
    let mut data = Map::new();
    for (model, id) in records(subject).await? {
        if let Some(row) = laravel_rust_privacy::export(&model, id).await? {
            let list = data
                .entry(model)
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(list) = list {
                list.push(Value::Object(row));
            }
        }
    }
    Ok(data)
}

/// [`export`] as pretty JSON at `<directory>/<filename>` on the configured disk. Returns the path.
///
/// # Errors
///
/// When the export or the write fails.
pub async fn export_to_file(subject: &Subject, filename: &str) -> laravel::Result<String> {
    let config = config();
    let path = format!("{}/{filename}", config.directory.trim_matches('/'));
    let json = serde_json::to_vec_pretty(&export(subject).await?)
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    let disk = match &config.disk {
        Some(name) => laravel::storage::disk(name)?,
        None => laravel::storage::default_disk()?,
    };
    disk.put(&path, json).await?;
    Ok(path)
}

/// Anonymize every record of the subject (each field's strategy, `Keep` columns stay for the
/// §1798.105(d) exceptions; tombstoned and audited by the engine). Returns how many records.
///
/// # Errors
///
/// When a query fails.
pub async fn erase(subject: &Subject) -> laravel::Result<usize> {
    let records = records(subject).await?;
    for (model, id) in &records {
        laravel_rust_privacy::anonymize(model, id.clone()).await?;
    }
    Ok(records.len())
}

/// Open requests past their deadline, oldest first.
///
/// # Errors
///
/// When the query fails.
pub async fn overdue() -> laravel::Result<Vec<ConsumerRequest>> {
    ConsumerRequest::query()
        .filter(ConsumerRequest::status.eq(PENDING) & ConsumerRequest::due_at.lt(Timestamp::now()))
        .order_by(ConsumerRequest::due_at.asc())
        .get()
        .await
}

/// Open requests not acknowledged within the business days (Regulations §7021), oldest first.
///
/// # Errors
///
/// When the query fails.
pub async fn acknowledgement_overdue() -> laravel::Result<Vec<ConsumerRequest>> {
    ConsumerRequest::query()
        .filter(
            ConsumerRequest::status.eq(PENDING)
                & db::col("acknowledged_at").is_null()
                & ConsumerRequest::acknowledge_due_at.lt(Timestamp::now()),
        )
        .order_by(ConsumerRequest::id.asc())
        .get()
        .await
}

/// `ccpa:requests-overdue`: the open requests past their deadline, and those not acknowledged.
#[derive(clap::Parser)]
#[command(
    name = "ccpa:requests-overdue",
    about = "List overdue CCPA consumer requests"
)]
pub struct OverdueCommand;

#[laravel::console::command]
impl OverdueCommand {
    async fn handle(self) -> laravel::Result<()> {
        let unacknowledged = acknowledgement_overdue().await?.len();
        if unacknowledged > 0 {
            println!("{unacknowledged} request(s) not acknowledged within 10 business days.");
        }
        let requests = overdue().await?;
        if requests.is_empty() {
            println!("No overdue consumer requests.");
        } else {
            for request in &requests {
                println!("#{} {} due {}", request.id, request.r#type, request.due_at);
            }
            println!("{} overdue consumer request(s).", requests.len());
        }
        Ok(())
    }
}

/// Registers the `ccpa_consumer_requests` migration and `ccpa:requests-overdue`.
#[derive(Debug, Clone, Default)]
pub struct CcpaRequestsServiceProvider {
    related: Vec<(String, String)>,
}

impl CcpaRequestsServiceProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records of the privacy model `model` whose `column` holds the subject's id belong to the
    /// consumer too: `.related("Order", "user_id")`.
    #[must_use]
    pub fn related(mut self, model: impl Into<String>, column: impl Into<String>) -> Self {
        self.related.push((model.into(), column.into()));
        self
    }
}

impl ServiceProvider for CcpaRequestsServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let span = |name: &str| {
            env.get::<String>(name)
                .and_then(|text| text.parse::<Span>().ok())
                .unwrap_or_else(|| 45.days())
        };
        config.set(RequestsConfig {
            deadline: span("CCPA_REQUESTS_DEADLINE"),
            extension: span("CCPA_REQUESTS_EXTENSION"),
            acknowledge_business_days: env
                .get("CCPA_REQUESTS_ACKNOWLEDGE_BUSINESS_DAYS")
                .unwrap_or(10),
            disk: env
                .get::<String>("CCPA_REQUESTS_DISK")
                .filter(|disk| !disk.is_empty()),
            directory: env
                .get("CCPA_REQUESTS_DIRECTORY")
                .unwrap_or_else(|| "ccpa/requests".into()),
            related: self.related.clone(),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        app.commands().add::<OverdueCommand>();
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");
