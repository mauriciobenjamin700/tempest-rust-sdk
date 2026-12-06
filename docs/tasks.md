# Tarefas em segundo plano (TaskIQ)

A feature `tasks` traz a fila de tarefas: `TaskQueue` registra tarefas,
manda chamadas para um worker, roda o worker e roda o agendador (cron,
intervalo e horário único), com retentativa, dead-letter, cancelamento,
progresso e arquivos de heartbeat. É o porte do
`tempest_fastapi_sdk.tasks`, que roda sobre o TaskIQ.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["tasks"] }
```

| Feature | Extra do Python | O que entra |
| --- | --- | --- |
| `tasks` | `[tasks]` | Fila em memória e sobre RabbitMQ, cron, agendador, retentativa, dead-letter, cancelamento, progresso, heartbeat. |
| `tasks-redis` | `[tasks-redis]` | Transporte Redis Streams, resultados no Redis e o lease do agendador (`RedisSchedulerLock`). |

!!! tip "Um worker, dois SDKs"
    A mensagem que vai para o broker é a do TaskIQ, byte a byte: o
    `json.dumps` do `TaskiqMessage`, os headers e a topologia do
    `taskiq-aio-pika`, a entrada do Redis Streams do `taskiq-redis`. O
    resultado guardado e o lease do agendador também. Um serviço Rust
    enfileira uma tarefa que um worker Python roda, e o contrário; uma
    réplica Rust e uma Python do agendador disputam o mesmo lease. O teste
    de contrato roda os mesmos cenários nos dois SDKs contra um RabbitMQ e
    um Redis de verdade e compara o que ficou neles.

## Registrar e enfileirar

Uma tarefa é um nome e uma função assíncrona que recebe a chamada
(`TaskCall`: id, nome, labels, `args`, `kwargs`) e devolve o valor em JSON
ou o erro que o leitor do resultado vê (`TaskError`). O nome é obrigatório:
é ele que o worker do outro lado procura.

```rust
use serde_json::{Map, Value, json};
use tempest_rust_sdk::tasks::{
    MemoryResultBackend, RetryPolicy, Task, TaskCall, TaskError, TaskOptions, TaskQueue,
};

# async fn run() -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
let tq: TaskQueue = TaskQueue::memory();
tq.with_result_backend(std::sync::Arc::new(MemoryResultBackend::new()));

let send_email: Task = tq.task(
    TaskOptions::new("emails:send")
        .retry(RetryPolicy { max_retries: 5, ..RetryPolicy::default() })
        .timeout(30.0),
    |call: TaskCall| async move {
        let to: &str = call.kwargs["to"].as_str().ok_or_else(|| TaskError::value_error("to"))?;
        Ok(json!({"sent": to}))
    },
)?;

let mut kwargs: Map<String, Value> = Map::new();
kwargs.insert("to".to_owned(), json!("ana@example.com"));
let handle = send_email.enqueue(Vec::new(), kwargs).await?;
let result = handle
    .wait_result(std::time::Duration::from_millis(50), std::time::Duration::from_secs(5))
    .await?;
assert_eq!(result.return_value, json!({"sent": "ana@example.com"}));
# Ok(())
# }
```

- `TaskOptions::label` põe qualquer label do TaskIQ: `ack_type`
  (`when_received`, `when_executed`, `when_saved`), `priority`,
  `queue_name`, ou um seu. `timeout` falha a execução com `TimeoutError`.
- `Task::run` roda o corpo aqui mesmo, sem broker, para teste.
- `enqueue_by_name("emails:send", args, kwargs)` manda sem conhecer a
  tarefa: é como a API enfileira o que o worker registra. O worker junta as
  labels registradas sob as da mensagem, então a política de retentativa
  vale também para a chamada por nome.
- `Task::message` e `TaskQueue::message_by_name` devolvem a mensagem
  (`TaskiqMessage`) sem mandar; `encode()` são os bytes do broker.

## Transportes

| Construtor | Python | Broker |
| --- | --- | --- |
| `TaskQueue::memory()` | `TaskQueue.memory()` | Nenhum: o `enqueue` roda a tarefa neste processo, em segundo plano. Nome desconhecido é `TaskQueueError::Send`. |
| `TaskQueue::rabbitmq(url)` | `TaskQueue.rabbitmq(url)` | Exchange `taskiq` (topic), fila quorum `taskiq` com dead-letter em `taskiq.dead_letter`, prefetch 10. Sem resultados, a menos que você ligue um backend. |
| `TaskQueue::redis(url, consumer)` | `TaskQueue.redis(url)` | Stream `taskiq`, grupo `taskiq`, resultados no mesmo Redis em `tempest:results:<id>` por 24 h (feature `tasks-redis`). |
| `TaskQueue::from_settings(&s)` | `TaskQueue.from_settings(s)` | O esquema de `TASKIQ_BROKER_URL` escolhe; vazio é a memória (com aviso no log). |

`from_settings` (feature `settings`) lê o `TaskIqSettings`: com Redis, os
resultados vão para `TASKIQ_RESULT_BACKEND_URL` ou para o próprio broker, a
menos que `TASKIQ_STORE_RESULTS` seja falso; com RabbitMQ, só quando
`TASKIQ_RESULT_BACKEND_URL` aponta para um Redis. Os arquivos de heartbeat
das settings ligam `enable_heartbeat`.

```rust
use tempest_rust_sdk::settings::TaskIqSettings;
use tempest_rust_sdk::tasks::TaskQueue;

# fn run(settings: &TaskIqSettings) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
let tq: TaskQueue = TaskQueue::from_settings(settings)?;
# Ok(())
# }
```

## Rodar o worker

`run_worker(max_async_tasks, shutdown)` consome o transporte e roda as
tarefas até o `shutdown` terminar, no máximo `max_async_tasks` ao mesmo
tempo (`DEFAULT_MAX_ASYNC_TASKS` é o `100` do TaskIQ).

```rust
use std::time::Duration;

use tempest_rust_sdk::tasks::{DEFAULT_MAX_ASYNC_TASKS, TaskQueue};

# async fn run(tq: TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
tq.run_worker(DEFAULT_MAX_ASYNC_TASKS, tokio::time::sleep(Duration::from_secs(3600)))
.await?;
# Ok(())
# }
```

Cada mensagem segue o `Receiver` do TaskIQ:

1. corpo que não é `TaskiqMessage`, ou tarefa que este worker não conhece:
   log e **sem ack** (a mensagem volta para a fila quando a conexão fecha,
   como no Python);
2. as labels registradas entram sob as da mensagem;
3. a tarefa roda com o `timeout` da label;
4. falha passa pelo dead-letter e pela retentativa;
5. o resultado é guardado (a menos que uma retentativa tenha sido mandada,
   ou a tarefa devolva `TaskError::no_result()`);
6. o ack sai no momento que o `ack_type` pede.

`process(body)` faz isso sobre bytes soltos, sem transporte.

## Retentativa e dead-letter

`enable_retries(3)` liga o `SimpleRetryMiddleware`: uma tarefa com
`RetryPolicy` que falha é mandada de novo com o mesmo id e `_retries`
somado, até `max_retries` tentativas. `dead_letter(sink, 3)` recebe cada
chamada que falhou pela última vez (`DeadLetter`: tarefa, id, exceção,
tentativas, `args`, `kwargs`). Use o mesmo `3` nos dois.

```rust
use std::sync::Arc;

use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::tasks::{DeadLetter, TaskQueue};

# fn run(tq: &TaskQueue) {
tq.enable_retries(3);
tq.dead_letter(
    Arc::new(|dead: DeadLetter| async move {
        eprintln!("{} falhou de vez: {}", dead.task_name, dead.exception);
        Ok::<(), BoxError>(())
    }),
    3,
);
# }
```

## Agendar

`cron` e `interval` registram uma tarefa com o agendamento na label
`schedule`, no texto que o Python escreve. Os construtores dão a expressão
sem você escrever cron à mão, e `CronOffsetEnum` dá o fuso fixo.

```rust
use chrono::TimeDelta;
use serde_json::Value;
use tempest_rust_sdk::tasks::{CronOffsetEnum, TaskCall, TaskOptions, TaskQueue, weekdays};

# fn run(tq: &TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
tq.cron(
    &weekdays(9, 0)?,
    Some(CronOffsetEnum::Brasilia.offset()),
    TaskOptions::new("reports:daily"),
    |_call: TaskCall| async { Ok(Value::Null) },
)?;
tq.interval(
    TimeDelta::seconds(30),
    TaskOptions::new("poll:inbox"),
    |_call: TaskCall| async { Ok(Value::Null) },
)?;
# Ok(())
# }
```

O casamento da expressão é um porte do `pycron` (D44): dia do mês e dia da
semana valem em OU quando nenhum dos dois é `*`, `a-b/n` conta a partir de
`a`, e o offset é somado ao UTC antes de casar. `next_runs` diz quando uma
expressão dispara, minuto a minuto, a partir de um instante seu.

`run_scheduler(shutdown)` é o `SchedulerLoop` do TaskIQ: a cada segundo do
relógio, manda o que está na hora, com a label `schedule_id`. Com mais de
uma réplica, use `run_scheduler_with_lease`: só quem segura o lease agenda.

```rust
use std::time::Duration;

use tempest_rust_sdk::tasks::{DEFAULT_LOCK_TTL_SECONDS, TaskQueue};

# async fn run(tq: TaskQueue) -> Result<(), tempest_rust_sdk::tasks::TaskQueueError> {
if let Some(lock) = tq.scheduler_lock(None, DEFAULT_LOCK_TTL_SECONDS)? {
    tq.run_scheduler_with_lease(
        lock,
        Duration::from_secs_f64(DEFAULT_LOCK_TTL_SECONDS / 3.0),
        std::future::pending(),
    )
    .await?;
}
# Ok(())
# }
```

`RedisSchedulerLock` manda os comandos do lock do `redis-py`
(`SET NX PX`, e os scripts Lua de renovar e soltar, que conferem o token),
na chave `tempest:tasks:scheduler` por 30 s. Dois serviços no mesmo Redis
precisam de nomes diferentes (`with_options`).

## Cancelamento e progresso

`run_cancellable(trabalho, interrompido, poll, stop_event)` espera o
trabalho e, a cada `poll` segundos, pergunta ao predicado; `true` larga o
trabalho e devolve `CancellableError::Interrupted`. Erro do predicado (o
banco piscou) é logado e a rodada seguinte tenta de novo.

`PhasePlan` transforma fases medidas (`Phase`: peso, segundos, segundos por
mil caracteres) na fração a escrever; `ProgressTracker` roda uma fase
escrevendo o progresso num `ProgressSink` seu e honrando o cancelamento.

## Heartbeat

`enable_heartbeat(worker_file, scheduler_file, every)` faz o worker e o
agendador reescreverem um arquivo com a hora UTC (`2026-01-01T12:00:00Z`).
`is_heartbeat_fresh(path, max_age, None)` é o healthcheck do container; lê
o arquivo de qualquer um dos dois SDKs.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `cron_offset` com chave IANA (`"America/Sao_Paulo"`) | Aceita, se a imagem tem `tzdata`. | Recusa com a mensagem do Python: só `±HH:MM` e `CronOffsetEnum` (D44). |
| Cron com passo zero (`*/0`) | `ZeroDivisionError` derruba o loop do agendador, e nenhuma tarefa agenda mais. | `CronValueError`: o loop pula a expressão e loga, as outras seguem. |
| `TimeoutError` guardado | Traz o `exc_context` do `CancelledError` do anyio. | Sem `exc_context`. Tipo, mensagem e módulo iguais. |
| Nome da tarefa | `module:function` por padrão; registrar de novo o mesmo nome sobrescreve. | Obrigatório (`TaskOptions::new`); repetir é `TaskQueueError::Value`. |
| Validação de parâmetros | O TaskIQ converte `args`/`kwargs` pela assinatura. | O corpo recebe o JSON e converte. |
| Serializador `pickle` | Opt-in. | Não portado: ler pickle executa código. |
| `XAUTOCLAIM` do Redis Streams | Sob um lock `autoclaim:<grupo>:<stream>`. | Sem o lock: o `XAUTOCLAIM` já é atômico. |
| Token do lease | `uuid1().hex`. | `uuid4` em hex (32 dígitos, mesmo formato). |
| `on_startup`/`on_shutdown`/`use`, `TaskDef`, `AsyncTaskScheduler`, `TaskMetrics`, `JobStore`, estágios | Existem. | Ainda não portados (ver CHANGELOG). |

## Recapitulando

- `TaskQueue::memory`/`rabbitmq`/`redis`/`from_settings`; `task`, `cron` e
  `interval` registram; `enqueue`/`enqueue_by_name` mandam.
- `run_worker` roda as tarefas; `enable_retries` e `dead_letter` cuidam da
  falha.
- `run_scheduler_with_lease` agenda em uma réplica só.
- `run_cancellable`, `ProgressTracker` e `enable_heartbeat` para trabalho
  longo e para o healthcheck.
