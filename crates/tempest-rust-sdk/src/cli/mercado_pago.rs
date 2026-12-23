//! `tempest mercado-pago`: exercise a Mercado Pago integration by hand,
//! offline.
//!
//! Port of `tempest_fastapi_sdk.cli.mercado_pago`: `simulate-webhook` signs a
//! delivery the way Mercado Pago does, posts it to the service's webhook
//! route and prints what the route answered. `fake-api`, behind `api` and
//! `testing`, serves the simulated Orders API.
//!
//! The secret is never accepted as an argument, because a value typed on the
//! command line lands in the shell history and in `ps`, and it is never
//! printed: it is read from an environment variable or a file.

use std::error::Error;
use std::fmt::Write as _;
#[cfg(all(feature = "api", feature = "testing"))]
use std::path::PathBuf;
use std::time::Duration;

#[cfg(all(feature = "api", feature = "testing"))]
use axum::Router;
use clap::{Args, Subcommand};
use serde_json::{Map, Value};

use super::io::CliIo;
#[cfg(all(feature = "api", feature = "testing"))]
use crate::api::{ServerOptions, run_server};
use crate::integrations::payment::mercado_pago::delivery::{
    FAKE_CONTROL_PREFIX, MercadoPagoDelivery, MercadoPagoDeliveryOptions,
    build_mercado_pago_delivery,
};
use crate::python::{quote, str_value, strip};
#[cfg(all(feature = "api", feature = "testing"))]
use crate::testing::fakes::{FakeMercadoPagoOrdersApi, make_fake_orders_app};

/// Route `simulate-webhook` posts to by default.
pub const DEFAULT_WEBHOOK_URL: &str = "http://127.0.0.1:8000/webhooks/mercado-pago";

/// Variable the secret is read from by default: the
/// [`MercadoPagoSettings`](crate::settings::MercadoPagoSettings) field.
pub const DEFAULT_SECRET_ENV: &str = "MERCADOPAGO_WEBHOOK_SECRET";

/// Port `fake-api` binds by default.
#[cfg(all(feature = "api", feature = "testing"))]
pub const DEFAULT_FAKE_API_PORT: u16 = 8090;

/// How long a connection, and each read, may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Simulate Mercado Pago for a local service.
#[derive(Debug, Subcommand)]
pub(super) enum MercadoPagoCommand {
    /// Sign a Mercado Pago delivery and post it to a webhook route.
    SimulateWebhook(SimulateWebhookArgs),
    /// Serve the simulated Mercado Pago Orders API over HTTP.
    ///
    /// Without --state-file the orders live in memory and are lost when the
    /// process stops. Point the service at it by setting its
    /// `MERCADOPAGO_BASE_URL` to the address printed here.
    #[cfg(all(feature = "api", feature = "testing"))]
    FakeApi(FakeApiArgs),
}

#[cfg(all(feature = "api", feature = "testing"))]
#[derive(Debug, Args)]
pub(super) struct FakeApiArgs {
    /// Bind interface.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// TCP port.
    #[arg(long, default_value_t = DEFAULT_FAKE_API_PORT, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    /// `SQLite` file that keeps the orders across restarts (default: memory).
    #[arg(long)]
    state_file: Option<String>,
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
    let options: MercadoPagoDeliveryOptions = MercadoPagoDeliveryOptions {
        action,
        live_mode: args.live_mode,
        ..MercadoPagoDeliveryOptions::default()
    };
    let delivery: MercadoPagoDelivery =
        build_mercado_pago_delivery(&order, &secret, options).map_err(Stop::Usage)?;
    let url: String = delivery.url(&args.url);
    io.echo(&format!("POST {url}"));
    io.echo(&format!("action: {}", delivery.action()));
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

/// Serve the simulated Orders API until the process is told to stop.
#[cfg(all(feature = "api", feature = "testing"))]
async fn serve_fake_api(args: &FakeApiArgs, io: &mut CliIo<'_>) -> Result<(), Stop> {
    let state_file: Option<PathBuf> = args.state_file.as_deref().map(|file| io.resolve(file));
    let app: Router = make_fake_orders_app(FakeMercadoPagoOrdersApi::default(), state_file)
        .await
        .map_err(|error| Stop::Unreachable(format!("could not open the state file: {error}")))?;
    let location: String = args
        .state_file
        .as_ref()
        .map(|file| format!(", state in {file}"))
        .unwrap_or_default();
    let options: ServerOptions = ServerOptions {
        host: Some(args.host.clone()),
        port: Some(args.port),
    };
    let address: String = options.address();
    io.echo(&format!(
        "Fake Mercado Pago Orders API on http://{address}{location}"
    ));
    run_server(app, &options)
        .await
        .map_err(|error| Stop::Unreachable(format!("could not serve on {address}: {error}")))
}

async fn dispatch(command: &MercadoPagoCommand, io: &mut CliIo<'_>) -> Result<(), Stop> {
    match command {
        MercadoPagoCommand::SimulateWebhook(args) => simulate(args, io).await,
        #[cfg(all(feature = "api", feature = "testing"))]
        MercadoPagoCommand::FakeApi(args) => serve_fake_api(args, io).await,
    }
}

/// Run `mercado-pago` and return its exit code.
pub(super) fn run(command: &MercadoPagoCommand, io: &mut CliIo<'_>) -> i32 {
    let outcome: Result<(), Stop> = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Stop::Unreachable(error.to_string()))
        .and_then(|runtime| runtime.block_on(dispatch(command, io)));
    let (message, code): (String, i32) = match outcome {
        Ok(()) => return 0,
        Err(Stop::Refused) => return 1,
        Err(Stop::Usage(message)) => (message, 2),
        Err(Stop::Unreachable(message)) => (message, 1),
    };
    io.echo_err(&format!("error: {message}"));
    code
}
