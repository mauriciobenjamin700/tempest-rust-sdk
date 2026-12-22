# Agents: a model with tools

An agent gets a goal, asks the model what to do, runs the tools it picks, hands the
results back and repeats until there is an answer or the budget ends. Everything
that happened is in an `AgentRun`. It is the port of `tempest_fastapi_sdk.agents`,
compared with Python v1.0.0 in `tests/agents_contract.rs` and
`tests/agents_storage_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["api", "sse", "sqlite"] }

[dev-dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["testing"] }
```

The loop, the tools and the memory need no feature: they depend on no optional
crate. `DbFactStore` and `DbAgentRunSink` need `db` (`sqlite` or `postgres`),
`RedisFactStore` needs `cache`, and the router needs `api` and `sse`.

## The first agent

The arguments of a tool are a struct with `Schema`: the JSON Schema the model reads
and the validation of what it writes come from the same place.

```rust
use std::sync::Arc;

use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{
    Agent, AgentContext, AgentOptions, AgentRun, AgentTool, AgentToolError, typed_tool,
};
use tempest_rust_sdk::testing::{ScriptedBackend, replies, replies_with_tool};

/// Look up the price of a product.
#[derive(Schema)]
struct PriceQuery {
    #[schema(description = "The product code.", min_length = 2)]
    sku: String,
    #[schema(default = 1, ge = 1, le = 100)]
    quantity: i64,
}

fn price_tool() -> AgentTool {
    typed_tool(
        "price",
        "Look up the price of a product.",
        |query: PriceQuery, _context| async move {
            if query.sku != "BIKE" {
                return Err(AgentToolError::new("unknown product").into());
            }
            Ok(format!("{} cents", 90_000 * query.quantity))
        },
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let model: ScriptedBackend = ScriptedBackend::new(vec![
        replies_with_tool("price", json!({"sku": "BIKE", "quantity": 2})),
        replies("Two bikes cost $1,800.00."),
    ]);
    let agent: Agent = Agent::new(
        Arc::new(model),
        AgentOptions {
            tools: vec![price_tool()],
            ..AgentOptions::default()
        },
    );

    let run: AgentRun = agent
        .run("How much are two bikes?", AgentContext::for_owner("user-42"))
        .await;

    assert!(run.succeeded());
    assert_eq!(run.output, "Two bikes cost $1,800.00.");
    assert_eq!(run.tool_calls(), ["price"]);
    assert_eq!(run.steps[1].output, "180000 cents");
}
```

`ScriptedBackend` says what you wrote: it tests your tools without a model. In
production, pass any `Arc<dyn ChatBackend>`.

What the model reads when something goes wrong:

| Situation | Text |
| --- | --- |
| a tool that does not exist | `unknown tool 'x'; available: price` |
| arguments that are not JSON | `invalid call to 'price': arguments are not valid JSON: …` |
| arguments the struct refuses | `AgentToolError: invalid arguments for price: sku: Field required` |
| an `AgentToolError` of the handler | the text you wrote |
| any other error | only the name of its type: `tool failed: DbErr` |

The model usually corrects itself from these texts. The last case hides the message
because it may carry a URL with a key. `expose_tool_errors` shows it, with the
credentials of a known shape masked.

## Budget

`AgentBudget` bounds steps (12), seconds (120) and, if you want, tool calls. A model
or a tool that hangs is interrupted at the deadline. `stop_reason` says why the run
ended; only `Completed` means the model considered the work done.

!!! note
    There is no human approval step, and Python has none either. To ask for
    confirmation, have the tool return `ToolResult::into_final()`: the run ends there
    with the question, and the person's answer starts another.

## An answer with a shape

`run_structured` asks for a struct instead of text. When it cannot be had,
`parse_error` says why.

```rust
use std::sync::Arc;

use serde::Serialize;
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{Agent, AgentContext, AgentOptions, StructuredRun};
use tempest_rust_sdk::testing::{ScriptedBackend, replies_with_tool};

/// An invoice.
#[derive(Debug, PartialEq, Schema, Serialize)]
struct Invoice {
    number: String,
    total_cents: i64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let model: ScriptedBackend = ScriptedBackend::new(vec![replies_with_tool(
        "final_answer",
        json!({"number": "NF-1", "total_cents": 1990}),
    )]);
    let agent: Agent = Agent::new(Arc::new(model), AgentOptions::default());

    let answer: StructuredRun<Invoice> = agent
        .run_structured("Read the invoice.", AgentContext::default())
        .await;

    assert_eq!(answer.data.unwrap().number, "NF-1");
    assert_eq!(answer.parse_error, None);
}
```

## More than one attempt, more than one agent

- `run_until(&agent, goal, verdict, options)` repeats until the verdict accepts;
  `refine(&author, &reviewer, …)` has another agent review.
- `agent_tool(specialist, …)` makes an agent a tool of another. The child runs on
  the parent's clock, the depth is bounded (3) and its trace is in `step.children`.
- `Skill` is a capability loaded on demand. `discover_skills(dir)` reads the
  `*/SKILL.md` of a directory.

## Search a list

The user writes "runing shoes" and the catalog says "Running shoes".
`name_search_tool` takes an index of names and gives the model the name, the value
and the reason of every match.

```rust
use serde_json::{Map, json};
use tempest_rust_sdk::agents::{
    AgentContext, AgentTool, NameSearchToolOptions, name_search_tool,
};
use tempest_rust_sdk::text::FuzzyIndex;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let products: FuzzyIndex<&str> =
        FuzzyIndex::new([("Running shoes", "SKU-1"), ("Basic T-shirt", "SKU-2")]);
    let tool: AgentTool = name_search_tool(
        products,
        NameSearchToolOptions {
            name: "search_products".to_owned(),
            description: "Finds a product of the catalog by name.".to_owned(),
            ..NameSearchToolOptions::default()
        },
    );

    let asked = Map::from_iter([("query".to_owned(), json!("runing shoes"))]);
    let found = tool.invoke(asked, AgentContext::default()).await.unwrap();
    assert_eq!(found.text, "running shoes -> SKU-1 (score 0.92)");
}
```

The index can be a `FuzzyIndex` (spelling), a `SemanticNameIndex` (meaning) or a
`HybridNameIndex` (both), the last two from [RAG](rag.md). With the `geo` feature,
`municipality_search_tool` finds the Brazilian city a sentence mentions, with no
network. Both take up to 2000 characters.

## Memory

The scratchpad (`scratchpad_tools`) lives for one run. Facts (`fact_tools`) stay.
Recall (`recall_prompt`) looks for similar conversations.

```rust
use std::sync::Arc;

use tempest_rust_sdk::agents::{
    AgentOptions, FactStore, FactToolsOptions, InMemoryFactStore, fact_tools, facts_prompt,
    scratchpad_tools,
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let store: Arc<InMemoryFactStore> = Arc::new(InMemoryFactStore::default());
    store.put("plan", "pro", Some("user-42")).await.unwrap();

    let known: String = facts_prompt(store.as_ref(), Some("user-42"), "What you already know")
        .await
        .unwrap();
    assert_eq!(known, "\n\nWhat you already know:\n- plan: pro");

    let mut tools = scratchpad_tools("note");
    tools.extend(fact_tools(store, Some("user-42"), FactToolsOptions::default()));
    let options: AgentOptions = AgentOptions {
        tools,
        system_prompt: format!("You help customers.{known}"),
        ..AgentOptions::default()
    };
    assert_eq!(options.tools.len(), 7);
}
```

!!! warning
    The second argument is whose facts they are. Use the id of the authenticated
    caller: `None` is a single namespace every run shares.

Swap `InMemoryFactStore` for `DbFactStore` (table `#[model(..., agent_fact)]`) or
for `RedisFactStore`, which reads and writes the same keys as Python.

## Keep and serve

`#[model(..., agent_run)]` declares the table of runs, and `DbAgentRunSink` writes
one row per run. Create `fact_indexes` together with the table of facts.

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::agents::{
    Agent, AgentOptions, AgentOwner, AgentRouterOptions, DbAgentRunSink, InMemoryAgentRunSink,
    make_agent_router,
};
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::testing::ScriptedBackend;

mod run {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AgentRunModel", agent_run)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_runs")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn audit(db: DatabaseConnection) -> DbAgentRunSink<run::Entity> {
    DbAgentRunSink::new(db)
}

fn current_user(parts: &Parts) -> Result<String, AppError> {
    parts
        .headers
        .get("x-user")
        .and_then(|user| user.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| UnauthorizedException::default().into())
}

fn router() -> Router {
    let store: Arc<InMemoryAgentRunSink> = Arc::new(InMemoryAgentRunSink::default());
    let agent: Agent = Agent::new(
        Arc::new(ScriptedBackend::new(Vec::new())),
        AgentOptions {
            run_sink: Some(store.clone()),
            ..AgentOptions::default()
        },
    );
    let owner: AgentOwner =
        Arc::new(|parts: &Parts| Box::pin(std::future::ready(current_user(parts))));
    make_agent_router(
        agent,
        AgentRouterOptions {
            run_store: Some(store),
            owner: Some(owner),
            ..AgentRouterOptions::default()
        },
    )
}
```

| Route | Answer |
| --- | --- |
| `POST /api/agent/run` | the whole run |
| `POST /api/agent/run/stream` | SSE: a `step` per step and a `done` with the `run_id` |
| `GET /api/agent/runs?limit=20` | the runs of the caller |
| `GET /api/agent/runs/{run_id}/artifacts/{name}` | a file the run produced |

!!! warning
    Without `owner`, whoever reaches the router sees everybody's runs. Replace the
    `x-user` of the example with your authentication and put a rate limit in front:
    every call costs money.

## Security

The arguments are written by a model that reads what users, documents and pages say.
Treat each one as input from a stranger.

- **Files.** A tool only reads the disk through a `PathRoot`. An absolute path
  outside it, `..`, a symbolic link that leaves the directory, a URL and a file that
  is not regular are refused, all with the same text.
- **Names.** The model cannot choose a file name with `/`, `\` or a control
  character.
- **Sizes.** The output of a tool is cut at 100 thousand characters, the files of a
  run add up to 64 MiB at most and a search brings up to 50 items.
- **Moderation.** With a `moderator`, the goal and every text of the model go through
  it before they reach the stream or the trace. It failed or took too long? Blocked.
  `RuleModerator::new(&terms)?` is the block list; it can come from the database, and
  one above 16 MiB is an error.
- **Files over HTTP.** They go with `nosniff`. A type that can run a script, such as
  HTML and SVG, is a download.
- **Facts in the prompt.** Each takes a single line, so a stored value cannot open a
  new section of the prompt.

No ready-made tool runs a command, does SQL or opens a URL the model chose. When you
write one that does, use the `EgressGuard` of the [HTTP client](http-client.md).

## Differences from Python

- `@tool`, which reads the signature of a function, became `typed_tool` with a
  struct.
- `loop.py` is called `repeat` inside, because `loop` is a reserved word. The
  functions have the same names.
- The stream ends with `AgentEvent::Finished`, which carries the `AgentRun`.
- The table of runs gained `run_id` and `owner`. Both accept `NULL`: the Python SDK
  keeps writing to the same table.
