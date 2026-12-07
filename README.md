![Laravel Rust CCPA Requests](banners/laravel-rust-ccpa-requests.png)

# Laravel Rust CCPA Requests

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-ccpa-requests?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-ccpa-requests/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-ccpa-requests/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-ccpa-requests/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-ccpa-requests?style=flat-square)](LICENSE.md)

CCPA/CPRA verifiable consumer requests for [Laravel for Rust](https://laravel.com/rust): open a request, acknowledge it within 10 business days (CCPA Regulations §7021), verify the requester, fulfil the right to know (a JSON export written to a disk, Cal. Civ. Code §§1798.110 and 1798.115) and the right to delete (the privacy engine's anonymization, §1798.105) on their own, answer corrections (§1798.106) by hand, track the 45-day deadline and its one 45-day extension (§1798.130(a)(2)(A)) and list overdue requests. Exports and deletion run on [laravel-rust-privacy](https://github.com/jeffersongoncalves/laravel-rust-privacy) over the models declared on [laravel-rust-ccpa](https://github.com/jeffersongoncalves/laravel-rust-ccpa). Opting out needs no verification: see [laravel-rust-ccpa-opt-out](https://github.com/jeffersongoncalves/laravel-rust-ccpa-opt-out).

Rust port of [jeffersongoncalves/laravel-ccpa-requests](https://github.com/jeffersongoncalves/laravel-ccpa-requests).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.
>
> This crate gives you tooling. It does not make you compliant on its own.

## Installation

```toml
[dependencies]
laravel-rust-ccpa = { git = "https://github.com/jeffersongoncalves/laravel-rust-ccpa" }
laravel-rust-ccpa-requests = { git = "https://github.com/jeffersongoncalves/laravel-rust-ccpa-requests" }
```

```rust
use laravel_rust_ccpa::{CcpaServiceProvider, Field, ModelSpec, Strategy};
use laravel_rust_ccpa_requests::CcpaRequestsServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(
            CcpaServiceProvider::new()
                .model(ModelSpec::new("User", "users").field(Field::new("email").anonymize(Strategy::Mask)))
                .model(ModelSpec::new("Order", "orders").field(Field::new("address"))),
        );
        // A consumer's data: their own row (a model named like the subject's kind) plus related rows.
        providers.add(CcpaRequestsServiceProvider::new().related("Order", "user_id"));
    })
```

The provider adds the `ccpa_consumer_requests` migration and `ccpa:requests-overdue` (schedule it daily if you want a reminder).

| Env | Default | |
|---|---|---|
| `CCPA_REQUESTS_DEADLINE` | `45 days` | Time to answer (any span) |
| `CCPA_REQUESTS_EXTENSION` | `45 days` | One-time extension when reasonably necessary |
| `CCPA_REQUESTS_ACKNOWLEDGE_BUSINESS_DAYS` | `10` | Confirm receipt by the end (UTC) of this weekday |
| `CCPA_REQUESTS_DISK` | default disk | Where exports are written: keep it private |
| `CCPA_REQUESTS_DIRECTORY` | `ccpa/requests` | Directory of the export files |

## Usage

```rust
use laravel_rust_ccpa_requests::{self as requests, RequestType, Requester};
use laravel_rust_privacy::Subject;

let mut request = requests::open(RequestType::Know, None, Requester {
    name: Some("Ana".into()),
    email: Some("ana@example.com".into()),
    details: None,
}).await?;

requests::acknowledge(&mut request).await?;                                      // receipt confirmed
requests::verify(&mut request, Some(&Subject::new("User", user.id))).await?;     // identity checked
requests::fulfil(&mut request, Some("Sent by email")).await?;                    // writes ccpa/requests/request-1.json

// Delete: fulfil() anonymizes every record of the consumer (Keep columns stay, §1798.105(d)).
// Reasonably necessary? Push the deadline back 45 days, once, within the first 45:
requests::extend(&mut request, "Reasonably necessary").await?;
// Corrections are answered by hand:
requests::complete(&mut request, Some("Address corrected.")).await?;
requests::reject(&mut request, "Identity not verified").await?;

requests::overdue().await?;                    // open requests past due_at
requests::acknowledgement_overdue().await?;    // open, unacknowledged, past acknowledge_due_at
requests::export(&subject).await?;             // {"User": [{..}], "Order": [{..}, {..}]}
requests::erase(&subject).await?;              // number of records anonymized
```

## Errors

Every function returns `laravel::Result`. `fulfil` fails for a closed or unverified request, a correction, or a request without a consumer; `complete` and `reject` fail for a closed request; `extend` fails for a closed, already extended or overdue request.

Differences from the PHP package: subjects are `Subject { kind, id }` (no morph relation) and related records are declared with `.related(model, column)` instead of a `ResolvesConsumer` contract; there are no events (read the returned request, or call `overdue()`); business days skip weekends only, in UTC.

## Testing

```bash
cargo test
```

On Windows, run the database tests in Docker (`rust:1`); SQLite paths on `D:\` trip the test database.

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
