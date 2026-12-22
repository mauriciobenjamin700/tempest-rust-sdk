//! `tempest mercado-pago`: exercise a Mercado Pago integration by hand,
//! offline.
//!
//! Port of `tempest_fastapi_sdk.cli.mercado_pago`: `simulate-webhook` signs a
//! delivery the way Mercado Pago does, posts it to the service's webhook
//! route and prints what the route answered. `fake-api` needs the simulated
//! Orders API and is not ported yet.
//!
//! The secret is never accepted as an argument, because a value typed on the
//! command line lands in the shell history and in `ps`, and it is never
//! printed: it is read from an environment variable or a file.

use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::io::CliIo;
use crate::core::unix_time;
use crate::integrations::payment::mercado_pago::{
    MERCADO_PAGO_DATA_ID_QUERY, MERCADO_PAGO_REQUEST_ID_HEADER, MERCADO_PAGO_SIGNATURE_HEADER,
    MercadoPagoEventEnum, SignedIds, sign_manifest,
};
use crate::python::{dumps_ascii, quote, str_value, strip};

/// Route `simulate-webhook` posts to by default.
pub const DEFAULT_WEBHOOK_URL: &str = "http://127.0.0.1:8000/webhooks/mercado-pago";

/// Variable the secret is read from by default: the
/// [`MercadoPagoSettings`](crate::settings::MercadoPagoSettings) field.
pub const DEFAULT_SECRET_ENV: &str = "MERCADOPAGO_WEBHOOK_SECRET";

/// Prefix of the control routes of a simulated Orders API: Python's
/// `FAKE_CONTROL_PREFIX`.
const FAKE_CONTROL_PREFIX: &str = "/_fake";

/// Ported from `tempest_fastapi_sdk`'s `FAKE_APPLICATION_ID`.
const FAKE_APPLICATION_ID: &str = "2000000002";

/// Ported from `tempest_fastapi_sdk`'s `FAKE_USER_ID`.
const FAKE_USER_ID: &str = "1000000001";

/// How long a connection, and each read, may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Simulate Mercado Pago for a local service.
#[derive(Debug, Subcommand)]
pub(super) enum MercadoPagoCommand {
    /// Sign a Mercado Pago delivery and post it to a webhook route.
    SimulateWebhook(SimulateWebhookArgs),
}

#[derive(Debug, Args)]
pub(super) struct SimulateWebhookArgs {
    /// The service's webhook route.
    #[arg(long, default_value = DEFAULT_WEBHOOK_URL)]
    url: String,
    /// Environment variable holding the webhook secret.
    #[arg(long, default_value = DEFAULT_SECRET_ENV)]
    secret_env: String,
    /// File holding the webhook secret; wins over --secret-env.
    #[arg(long)]
    secret_file: Option<String>,
    /// The order id (ORD…); with --fake-api, also the `external_reference` the
    /// service sent on create.
    #[arg(long, default_value = "")]
    order_id: String,
    /// The body's action. Omitted: order.<status> of the order, or
    /// order.updated when only the id is known.
    #[arg(long, default_value = "")]
    action: String,
    /// File holding the order as JSON.
    #[arg(long)]
    order_json: Option<String>,
    /// Base URL of a running simulated Orders API.
    #[arg(long, default_value = "")]
    fake_api: String,
    /// Apply pay/expire/fail/cancel/capture/refund on --fake-api first.
    #[arg(long, default_value = "")]
    transition: String,
    /// Amount of a partial refund transition.
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
    amount_cents: Option<i64>,
    /// Set the body's `live_mode`.
    #[arg(long, overrides_with = "no_live_mode")]
    live_mode: bool,
    /// Leave the body's `live_mode` off (the default).
    #[arg(long, overrides_with = "live_mode")]
    no_live_mode: bool,
}

/// Why the command stops: a usage error exits with `2`, a delivery the route
/// did not take with `1`.
enum Stop {
    /// `error: <message>` on stderr, exit `2`. Never carries the secret.
    Usage(String),
    /// `error: <message>` on stderr, exit `1`.
    Unreachable(String),
    /// What was printed says enough, exit `1`.
    Refused,
}

/// One signed notification.
struct Delivery {
    query: Vec<(&'static str, String)>,
    headers: [(&'static str, String); 3],
    action: String,
    body: String,
}

impl Delivery {
    /// The notification Mercado Pago sends about `order`, signed with
    /// `secret`.
    ///
    /// Ported from `tempest_fastapi_sdk`'s `build_mercado_pago_delivery`. The
    /// shape is the one of a real production delivery.
    fn build(
        order: &Map<String, Value>,
        secret: &str,
        action: Option<String>,
        live_mode: bool,
    ) -> Result<Self, String> {
        let topic: &str = MercadoPagoEventEnum::Order.value();
        let data_id: &str = order
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or("A delivery needs an order with a non-empty string 'id'.")?;
        let request_id: String = Uuid::new_v4().to_string();
        let timestamp: String = format!("{:.0}", unix_time().floor());
        let ids: SignedIds<'_> = SignedIds {
            data_id,
            request_id: &request_id,
        };
        let digest: String =
            sign_manifest(secret, ids, &timestamp).map_err(|error| error.to_string())?;
        let mut query: Vec<(&'static str, String)> = Vec::new();
        if let Some(reference) = order
            .get("external_reference")
            .and_then(Value::as_str)
            .filter(|reference| !reference.is_empty())
        {
            query.push(("data.external_reference", reference.to_owned()));
        }
        query.push((MERCADO_PAGO_DATA_ID_QUERY, data_id.to_owned()));
        query.push(("type", topic.to_owned()));
        let action: String = action.unwrap_or_else(|| {
            let status: &str = order
                .get("status")
                .and_then(Value::as_str)
                .filter(|status| !status.is_empty())
                .unwrap_or("updated");
            format!("{topic}.{status}")
        });
        let payload: Value = json!({
            "action": action,
            "api_version": "v1",
            "application_id": FAKE_APPLICATION_ID,
            "data": summary(order),
            "live_mode": live_mode,
            "type": topic,
            "user_id": FAKE_USER_ID,
        });
        Ok(Self {
            query,
            headers: [
                (
                    MERCADO_PAGO_SIGNATURE_HEADER,
                    format!("ts={timestamp},v1={digest}"),
                ),
                (MERCADO_PAGO_REQUEST_ID_HEADER, request_id),
                ("content-type", "application/json".to_owned()),
            ],
            action,
            body: dumps_ascii(&payload, false),
        })
    }

    /// `endpoint` with this delivery's query string.
    fn url(&self, endpoint: &str) -> String {
        let query: Vec<String> = self
            .query
            .iter()
            .map(|(name, value)| format!("{name}={}", quote(value, b"").replace("%20", "+")))
            .collect();
        let separator: char = if endpoint.contains('?') { '&' } else { '?' };
        format!("{endpoint}{separator}{}", query.join("&"))
    }
}

/// The `keys` of `source` it has, in the order of `keys`.
fn pick(source: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_owned(), source.get(*key)?.clone())))
        .collect()
}

/// An order cut down to what a delivery's `data` carries. A key the order
/// lacks is left out rather than invented.
fn summary(order: &Map<String, Value>) -> Map<String, Value> {
    let mut summary: Map<String, Value> = pick(
        order,
        &[
            "id",
            "type",
            "external_reference",
            "status",
            "status_detail",
            "total_amount",
            "total_paid_amount",
            "version",
        ],
    );
    let payments: Option<&Vec<Value>> = order
        .get("transactions")
        .and_then(|transactions| transactions.get("payments"))
        .and_then(Value::as_array);
    if let Some(payments) = payments {
        let payments: Vec<Value> = payments
            .iter()
            .filter_map(Value::as_object)
            .map(|payment| {
                let method: Map<String, Value> = payment
                    .get("payment_method")
                    .and_then(Value::as_object)
                    .map(|method| pick(method, &["id", "type"]))
                    .unwrap_or_default();
                let mut payment: Map<String, Value> =
                    pick(payment, &["id", "amount", "status", "status_detail"]);
                payment.insert("payment_method".to_owned(), Value::Object(method));
                Value::Object(payment)
            })
            .collect();
        summary.insert("transactions".to_owned(), json!({"payments": payments}));
    }
    summary
}

/// The webhook secret, from the file or the variable. A message names the
/// source, never the value.
fn read_secret(args: &SimulateWebhookArgs, io: &CliIo<'_>) -> Result<String, Stop> {
    if let Some(file) = &args.secret_file {
        let text: String = std::fs::read_to_string(io.resolve(file))
            .map_err(|error| Stop::Usage(format!("cannot read --secret-file {file}: {error}")))?;
        let secret: &str = strip(&text);
        if secret.is_empty() {
            return Err(Stop::Usage(format!("--secret-file {file} is empty")));
        }
        return Ok(secret.to_owned());
    }
    let name: &str = &args.secret_env;
    io.var(name).map(str::to_owned).ok_or_else(|| {
        Stop::Usage(format!(
            "environment variable {name} is not set or empty; export the secret the service verifies with, or pass --secret-file"
        ))
    })
}

/// A transport failure with its causes and without its URL, which the caller
/// already printed.
fn reason(error: reqwest::Error) -> String {
    let error: reqwest::Error = error.without_url();
    let mut text: String = error.to_string();
    let mut source: Option<&dyn Error> = error.source();
    while let Some(cause) = source {
        let _ = write!(text, ": {cause}");
        source = cause.source();
    }
    text
}

/// Send `request` and read the whole answer.
async fn exchange(request: reqwest::RequestBuilder) -> Result<(u16, String), reqwest::Error> {
    let response: reqwest::Response = request.send().await?;
    let status: u16 = response.status().as_u16();
    Ok((status, response.text().await?))
}

/// The order the delivery is about, and the action a transition reported.
async fn load_order(
    args: &SimulateWebhookArgs,
    io: &CliIo<'_>,
    client: &reqwest::Client,
) -> Result<(Map<String, Value>, Option<String>), Stop> {
    let id: &str = &args.order_id;
    if let Some(file) = &args.order_json {
        let unreadable = |error: String| -> Stop {
            Stop::Usage(format!("cannot read --order-json {file}: {error}"))
        };
        let text: String = std::fs::read_to_string(io.resolve(file))
            .map_err(|error| unreadable(error.to_string()))?;
        let loaded: Value =
            serde_json::from_str(&text).map_err(|error| unreadable(error.to_string()))?;
        let Value::Object(mut order) = loaded else {
            return Err(Stop::Usage(
                "--order-json must hold a JSON object".to_owned(),
            ));
        };
        if !id.is_empty() {
            order.insert("id".to_owned(), Value::from(id));
        }
        return Ok((order, None));
    }
    if id.is_empty() {
        return Err(Stop::Usage("pass --order-id (or --order-json)".to_owned()));
    }
    let transition: &str = &args.transition;
    if args.fake_api.is_empty() {
        if !transition.is_empty() {
            return Err(Stop::Usage("--transition needs --fake-api".to_owned()));
        }
        let order: Map<String, Value> = Map::from_iter([("id".to_owned(), Value::from(id))]);
        return Ok((order, None));
    }
    let base: &str = args.fake_api.trim_end_matches('/');
    let mut url: String = format!("{base}{FAKE_CONTROL_PREFIX}/orders/{}", quote(id, b""));
    let request: reqwest::RequestBuilder = if transition.is_empty() {
        client.get(url)
    } else {
        let _ = write!(url, "/{}", quote(transition, b""));
        if let Some(cents) = args.amount_cents {
            let _ = write!(url, "?amount_cents={cents}");
        }
        client.post(url)
    };
    let (status, text): (u16, String) = exchange(request)
        .await
        .map_err(|error| Stop::Unreachable(format!("could not reach {base}: {}", reason(error))))?;
    if status != 200 {
        return Err(Stop::Usage(if transition.is_empty() {
            format!("fake-api has no order {id}: {status}")
        } else {
            format!("fake-api refused {transition}: {text}")
        }));
    }
    let answer: Value = serde_json::from_str(&text).unwrap_or_default();
    let (order, action): (Option<&Value>, Option<String>) = if transition.is_empty() {
        (Some(&answer), None)
    } else {
        (answer.get("order"), answer.get("action").map(str_value))
    };
    let order: &Map<String, Value> = order
        .and_then(Value::as_object)
        .ok_or_else(|| Stop::Usage(format!("fake-api answered no order for {id}")))?;
    Ok((order.clone(), action.filter(|action| !action.is_empty())))
}

async fn simulate(args: &SimulateWebhookArgs, io: &mut CliIo<'_>) -> Result<(), Stop> {
    let secret: String = read_secret(args, io)?;
    let client: reqwest::Client = reqwest::Client::builder()
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| Stop::Unreachable(reason(error)))?;
    let (order, reported): (Map<String, Value>, Option<String>) =
        load_order(args, io, &client).await?;
    let action: Option<String> = Some(args.action.clone())
        .filter(|action| !action.is_empty())
        .or(reported);
    let delivery: Delivery =
        Delivery::build(&order, &secret, action, args.live_mode).map_err(Stop::Usage)?;
    let url: String = delivery.url(&args.url);
    io.echo(&format!("POST {url}"));
    io.echo(&format!("action: {}", delivery.action));
    let mut request: reqwest::RequestBuilder = client.post(url).body(delivery.body);
    for (name, value) in delivery.headers {
        request = request.header(name, value);
    }
    let (status, text): (u16, String) = exchange(request).await.map_err(|error| {
        Stop::Unreachable(format!("could not reach {}: {}", args.url, reason(error)))
    })?;
    io.echo(&format!("HTTP {status}"));
    io.echo(&text);
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(Stop::Refused)
    }
}

/// Run `mercado-pago` and return its exit code.
pub(super) fn run(command: &MercadoPagoCommand, io: &mut CliIo<'_>) -> i32 {
    let MercadoPagoCommand::SimulateWebhook(args) = command;
    let outcome: Result<(), Stop> = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Stop::Unreachable(error.to_string()))
        .and_then(|runtime| runtime.block_on(simulate(args, io)));
    let (message, code): (String, i32) = match outcome {
        Ok(()) => return 0,
        Err(Stop::Refused) => return 1,
        Err(Stop::Usage(message)) => (message, 2),
        Err(Stop::Unreachable(message)) => (message, 1),
    };
    io.echo_err(&format!("error: {message}"));
    code
}
