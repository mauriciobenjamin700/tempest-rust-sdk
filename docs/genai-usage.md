# Uso e métricas da IA generativa

Duas perguntas, duas ferramentas:

- "Quem gastou o orçamento do mês?": `AiUsageStore`, uma linha por chamada numa
  tabela sua.
- "Como o serviço está agora?": `GenAiMetrics`, contadores no Prometheus.

É o porte de `genai.usage` e `genai.metrics`, comparado com o Python v1.0.0 em
`tests/genai_usage_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "postgres", "prometheus"] }
```

`AiUsageStore` precisa da feature `db` (ligada por `postgres` e `sqlite`);
`GenAiMetrics`, da `prometheus`.

## A tabela

`#[model(..., ai_usage)]` declara as colunas. O struct é seu: ponha nele as
colunas extras e a chave estrangeira de `subject_id`, se quiser uma.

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

## Gravar uma chamada

`generate_with_usage` e `chat_with_usage` devolvem o texto e um
`Option<TokenUsage>`. Passe o segundo para `record`, do jeito que veio:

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

`record` devolve `None` e não grava nada quando o provedor não disse o custo ou
disse zero tokens: uma linha zerada contaria uma chamada que não custou.

O preço não vai para o banco. O custo sai dos tokens na hora da leitura, então
corrigir um preço corrige o histórico inteiro. Sem preço nas opções, `cost` é
`None`: "não mostre custo", e não "foi de graça".

!!! tip "Prompt em cache"
    O provedor cobra menos pelo pedaço do prompt que leu do cache?
    Configure `price_cache_hit_per_1k`. Sem ele, esse pedaço paga o preço cheio.

Modelo local não tem conta de tokens. Para ele, `record_duration` grava os
segundos, e a linha fica fora das somas de tokens.

## Ler o consumo

Toda leitura recebe um `UsageWindow`, que diz de quem são as linhas:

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

| Método | Responde |
| --- | --- |
| `totals` | tokens, segundos, chamadas e custo |
| `by_service` | cada serviço e sua fatia, em porcentagem |
| `per_day` | cada dia (UTC), com ou sem o serviço |
| `top_subjects` | quem gastou mais |

!!! warning "Relatório do usuário"
    Numa rota do usuário, use `UsageWindow::subject` com o id da sessão, nunca
    com um id da requisição. `UsageWindow::everyone` e `top_subjects` leem as
    linhas de todos: são telas de administrador.

## Métricas

Dê um `GenAiMetrics` ao gerador, no mesmo registro do seu `/metrics`:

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

| Série | Labels |
| --- | --- |
| `genai_requests_total` | `model`, `op`, `status` |
| `genai_request_seconds` | `model`, `op`, `status` |
| `genai_tokens_in_total` | `model` |
| `genai_tokens_out_total` | `model` |

`op` é `generate` para um prompt e `chat` para uma conversa, com ferramentas ou
JSON tipado também. Stream não é medido, e um argumento recusado antes do envio
não conta como chamada.

O `OllamaGenerator` e o `OllamaEmbedder` recebem `metrics` do mesmo jeito; o
embedder conta como `embed`. O `AnthropicGenerator` não recebe. Em volta dele, ou
de qualquer outra chamada, use `track`:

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

Uma chamada que falhou, ou que foi descartada antes de terminar, entra como
`status="error"`.

!!! warning "Cardinalidade"
    Cada valor novo de `model` ou `op` cria uma série que o Prometheus guarda
    para sempre. Use o modelo da configuração e uma palavra fixa, nunca um texto
    da requisição nem o id do usuário. Custo por usuário é o `AiUsageStore`.

## Recapitulando

- `record` grava o que o provedor cobrou; `record_duration`, o que rodou aí.
- `UsageWindow::subject` isola um usuário; `everyone` é escrito por extenso.
- O custo é calculado na leitura e não vem arredondado.
- `GenAiMetrics` mede requisições, latência e tokens por modelo.
