# Generative AI usage and metrics

Two questions, two tools:

- "Who spent this month's budget?": `AiUsageStore`, one row per call in a table
  of yours.
- "How is the service doing now?": `GenAiMetrics`, counters in Prometheus.

It is the port of `genai.usage` and `genai.metrics`, compared with Python v1.0.0
in `tests/genai_usage_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "postgres", "prometheus"] }
```

`AiUsageStore` needs the `db` feature (turned on by `postgres` and `sqlite`);
`GenAiMetrics` needs `prometheus`.

## The table

`#[model(..., ai_usage)]` declares the columns. The struct is yours: put the
extra columns there, and the foreign key of `subject_id` if you want one.

```rust
# mod usage {
use sea_orm::entity::prelude::*;

#[tempest_rust_sdk::db::model(name = "AiUsageModel", ai_usage)]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_usage")]
pub struct Model {}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
# }
```

## Recording a call

`generate_with_usage` and `chat_with_usage` return the text and an
`Option<TokenUsage>`. Hand the second to `record` as it came:

```rust
use sea_orm::{ConnectionTrait, Database, DbBackend, Schema};
use tempest_rust_sdk::genai::{
    AiUsageStore, AiUsageStoreOptions, RecordUsage, TokenUsage, UsageWindow,
};
use uuid::Uuid;
# mod usage {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AiUsageModel", ai_usage)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ai_usage")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let db = Database::connect("sqlite::memory:").await.unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(usage::Entity)).await.unwrap();

let store = AiUsageStore::<usage::Entity>::new(
    db,
    AiUsageStoreOptions {
        price_input_per_1k: 0.003,
        price_output_per_1k: 0.015,
        ..AiUsageStoreOptions::default()
    },
)
.unwrap();

let user_id = Uuid::new_v4();
let usage = TokenUsage {
    input_tokens: 1000,
    output_tokens: 200,
    total_tokens: 1200,
    ..TokenUsage::default()
};
store
    .record(RecordUsage {
        subject_id: Some(user_id),
        service: "summary".to_owned(),
        usage: Some(usage),
        model: Some("claude-opus-5-5".to_owned()),
    })
    .await
    .unwrap();

let totals = store.totals(UsageWindow::subject(user_id)).await.unwrap();
assert_eq!(totals.calls, 1);
assert_eq!(totals.cost, Some(0.006));
# });
```

`record` returns `None` and stores nothing when the provider did not say what the
call cost, or said zero tokens: a zeroed row would count a call that cost
nothing.

The price does not go to the database. The cost comes from the tokens when they
are read, so correcting a price corrects the whole history. Without a price in
the options, `cost` is `None`: "do not show a cost", not "it was free".

!!! tip "Cached prompt"
    Does the provider charge less for the slice of the prompt it read from the
    cache? Set `price_cache_hit_per_1k`. Without it, that slice pays full price.

A local model has no token bill. For it, `record_duration` stores the seconds,
and the row stays out of the token sums.

## Reading the consumption

Every read takes a `UsageWindow`, which says whose rows they are:

```rust
use chrono::TimeDelta;
use tempest_rust_sdk::genai::{
    AiUsageError, AiUsageStore, DailyUsage, PerDayOptions, ServiceUsage, SubjectUsage,
    TopSubjectsOptions, UsageWindow,
};
use uuid::Uuid;
# mod usage {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AiUsageModel", ai_usage)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "ai_usage")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }

async fn my_month(
    store: &AiUsageStore<usage::Entity>,
    user_id: Uuid,
) -> Result<(Vec<ServiceUsage>, Vec<DailyUsage>), AiUsageError> {
    let window = UsageWindow::subject(user_id).since(TimeDelta::days(30));
    Ok((
        store.by_service(window).await?,
        store.per_day(window, PerDayOptions::default()).await?,
    ))
}

async fn heaviest(store: &AiUsageStore<usage::Entity>) -> Result<Vec<SubjectUsage>, AiUsageError> {
    store
        .top_subjects(TopSubjectsOptions {
            since: Some(TimeDelta::days(30).into()),
            ..TopSubjectsOptions::default()
        })
        .await
}
```

| Method | Answers |
| --- | --- |
| `totals` | tokens, seconds, calls and cost |
| `by_service` | each service and its share, as a percentage |
| `per_day` | each day (UTC), split by service or not |
| `top_subjects` | who spent the most |

!!! warning "A user's own report"
    In a user's route, call `UsageWindow::subject` with the id of the session,
    never with one from the request. `UsageWindow::everyone` and `top_subjects`
    read everybody's rows: they are administrator screens.

## Metrics

Give a `GenAiMetrics` to the generator, on the registry of your `/metrics`:

```rust
use axum::Router;
use tempest_rust_sdk::api::{
    PrometheusRouterOptions, make_prometheus_registry, make_prometheus_router,
};
use tempest_rust_sdk::genai::{
    GenAiMetrics, GenAiMetricsOptions, OpenAiCompatGenerator, OpenAiCompatGeneratorOptions,
};

let registry = make_prometheus_registry();
let metrics = GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).unwrap();
let generator = OpenAiCompatGenerator::new(OpenAiCompatGeneratorOptions {
    metrics: Some(metrics),
    ..OpenAiCompatGeneratorOptions::new("gpt-5", "KEY")
})
.unwrap();
let app: Router = make_prometheus_router(registry, &PrometheusRouterOptions::default());
# let _ = (generator, app);
```

| Series | Labels |
| --- | --- |
| `genai_requests_total` | `model`, `op`, `status` |
| `genai_request_seconds` | `model`, `op`, `status` |
| `genai_tokens_in_total` | `model` |
| `genai_tokens_out_total` | `model` |

`op` is `generate` for a prompt and `chat` for a conversation, with tools or
typed JSON too. A stream is not measured, and an argument refused before sending
does not count as a call.

`OllamaGenerator` and `OllamaEmbedder` take `metrics` the same way; the embedder
counts as `embed`. `AnthropicGenerator` does not. Around it, or any other call, use
`track`:

```rust
use tempest_rust_sdk::genai::{
    AnthropicGenerator, GenAiError, GenAiMetrics, GenerateWithUsageOptions,
};

async fn summarize(
    generator: &AnthropicGenerator,
    metrics: &GenAiMetrics,
    text: &str,
) -> Result<String, GenAiError> {
    let track = metrics.track(generator.model(), "generate");
    track
        .run(async {
            let (reply, usage) = generator
                .generate_with_usage(text, GenerateWithUsageOptions::default())
                .await?;
            if let Some(usage) = usage {
                track.set_usage(&usage);
            }
            Ok(reply)
        })
        .await
}
```

A call that failed, or was dropped before it ended, counts as `status="error"`.

!!! warning "Cardinality"
    Each new value of `model` or `op` creates a series Prometheus keeps forever.
    Use the configured model and a fixed word, never text from a request nor the
    user's id. The cost per user belongs to `AiUsageStore`.

## Recap

- `record` stores what the provider charged; `record_duration`, what ran at home.
- `UsageWindow::subject` isolates one user; `everyone` has to be spelled out.
- The cost is computed when read, and is not rounded.
- `GenAiMetrics` measures requests, latency and tokens by model.
