//! Move an order and deliver the signed webhook the move produces.

use std::convert::Infallible;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, RawQuery, State};
use axum::http::header::{CONTENT_TYPE, HOST};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Map, Value, json};
use tower::Service;

use super::MercadoPagoAdapter;
use super::provider_for::{MercadoPagoConfigError, ensure_simulation_allowed, simulation_api_for};
use super::router::resolve_webhook_secret;
use super::simulation::{
    MercadoPagoSimulatedDeliverySchema, MercadoPagoSimulationBackend, MercadoPagoSimulationError,
    MercadoPagoSimulationResultSchema, network_client, unavailable,
};
use crate::api::extract::reject;
use crate::python::{dumps_compact, repr_str};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::{AppEnvironment, MercadoPagoSettings, SecretStr};
use crate::testing::fakes::{
    MercadoPagoDelivery, MercadoPagoDeliveryOptions, MercadoPagoTransition, amount_cents_query,
    build_mercado_pago_delivery,
};

/// Path prefix of the simulation routes.
pub const DEFAULT_SIMULATION_PREFIX: &str = "/dev/mercado-pago";

/// The peer an in-process delivery comes from, httpx's.
const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 123);

/// The orders a simulation moves.
#[derive(Clone)]
pub enum MercadoPagoSimulationSource {
    /// The simulator the provider runs over, when it came from
    /// [`mercado_pago_provider_for`](super::mercado_pago_provider_for) with
    /// `simulate`.
    Provider,
    /// This one: a
    /// [`FakeMercadoPagoOrdersApi`](crate::testing::fakes::FakeMercadoPagoOrdersApi)
    /// or a [`RemoteMercadoPagoSimulation`](super::RemoteMercadoPagoSimulation).
    Backend(Arc<dyn MercadoPagoSimulationBackend>),
}

impl fmt::Debug for MercadoPagoSimulationSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Provider => "Provider",
            Self::Backend(_) => "Backend(..)",
        })
    }
}

impl MercadoPagoSimulationSource {
    /// The backend, or a refusal when the provider runs over no simulator.
    pub(super) fn backend(
        &self,
        provider: &dyn MercadoPagoAdapter,
    ) -> Result<Arc<dyn MercadoPagoSimulationBackend>, MercadoPagoConfigError> {
        match self {
            Self::Backend(backend) => Ok(Arc::clone(backend)),
            Self::Provider => match simulation_api_for(provider) {
                Some(api) => Ok(Arc::new(api)),
                None => Err(MercadoPagoConfigError::Invalid(
                    "a simulation needs the simulator the provider runs over: build the provider \
                     with `mercado_pago_provider_for` and `simulate`, or pass \
                     `MercadoPagoSimulationSource::Backend`."
                        .to_owned(),
                )),
            },
        }
    }
}

/// Where a simulated delivery goes.
#[derive(Clone)]
pub enum MercadoPagoWebhookTarget {
    /// In process, through this application: its middleware, the signature
    /// check and the service's handler.
    App {
        /// The application that has the webhook route, built with its state.
        app: Router,
        /// The route's path, sent to `localhost`, or an absolute URL whose
        /// host the application accepts.
        webhook_url: String,
    },
    /// Over the network, to a running service.
    Network {
        /// The absolute URL of the webhook route.
        webhook_url: String,
        /// The client to send with. `None` builds one that gives up after 10
        /// seconds.
        client: Option<reqwest::Client>,
    },
}

impl fmt::Debug for MercadoPagoWebhookTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, webhook_url): (&str, &String) = match self {
            Self::App { webhook_url, .. } => ("App", webhook_url),
            Self::Network { webhook_url, .. } => ("Network", webhook_url),
        };
        formatter
            .debug_struct(name)
            .field("webhook_url", webhook_url)
            .finish_non_exhaustive()
    }
}

/// Whether `url` names a host.
fn is_absolute(url: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

impl MercadoPagoWebhookTarget {
    /// The target ready to use, or what is wrong with its URL.
    fn checked(self) -> Result<Self, MercadoPagoConfigError> {
        match self {
            Self::App { webhook_url, .. }
                if !(webhook_url.starts_with('/') || is_absolute(&webhook_url)) =>
            {
                Err(MercadoPagoConfigError::Invalid(format!(
                    "the `webhook_url` of an app must be a path starting with / or an absolute \
                     URL (got {})",
                    repr_str(&webhook_url)
                )))
            }
            Self::Network { webhook_url, .. } if !is_absolute(&webhook_url) => {
                Err(MercadoPagoConfigError::Invalid(format!(
                    "a `webhook_url` without `app` must be absolute (got {}); use \
                     `MercadoPagoWebhookTarget::App` to deliver in process",
                    repr_str(&webhook_url)
                )))
            }
            Self::Network {
                webhook_url,
                client,
            } => Ok(Self::Network {
                webhook_url,
                client: Some(network_client(client)?),
            }),
            app @ Self::App { .. } => Ok(app),
        }
    }

    /// Post `delivery` and read the answer. `host` replaces the one of a
    /// delivery in process.
    async fn deliver(
        &self,
        delivery: &MercadoPagoDelivery,
        host: Option<HeaderValue>,
    ) -> Result<(u16, Vec<u8>), MercadoPagoSimulationError> {
        match self {
            Self::App { app, webhook_url } => deliver_in_process(app, webhook_url, delivery, host)
                .await
                .map_err(MercadoPagoSimulationError::Unavailable),
            Self::Network {
                webhook_url,
                client,
            } => {
                let client: reqwest::Client = network_client(client.clone())
                    .map_err(|error| MercadoPagoSimulationError::Unavailable(error.to_string()))?;
                let failed = |error: reqwest::Error| unavailable(webhook_url, error);
                let response: reqwest::Response =
                    delivery.send(&client, webhook_url).await.map_err(failed)?;
                let status: u16 = response.status().as_u16();
                Ok((status, response.bytes().await.map_err(failed)?.to_vec()))
            }
        }
    }
}

/// Hand the delivery to `app`.
async fn deliver_in_process(
    app: &Router,
    webhook_url: &str,
    delivery: &MercadoPagoDelivery,
    host: Option<HeaderValue>,
) -> Result<(u16, Vec<u8>), String> {
    let uri: Uri = webhook_url
        .parse()
        .map_err(|error| format!("{}: {error}", repr_str(webhook_url)))?;
    let host: HeaderValue = host
        .or_else(|| {
            uri.authority()
                .and_then(|authority| HeaderValue::from_str(authority.as_str()).ok())
        })
        .unwrap_or_else(|| HeaderValue::from_static("localhost"));
    let path: &str = uri
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let mut request: Request<Body> = delivery.request(path).map_err(|error| error.to_string())?;
    request.headers_mut().insert(HOST, host);
    request.extensions_mut().insert(ConnectInfo(PEER));
    let answered: Result<Response, Infallible> = app.clone().call(request).await;
    let response: Response = answered.unwrap_or_else(|never| match never {});
    let status: u16 = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(|error| error.to_string())?;
    Ok((status, body.to_vec()))
}

/// The keyword arguments of [`MercadoPagoSimulator::new`].
#[derive(Debug, Clone, Default)]
pub struct MercadoPagoSimulatorOptions {
    /// The secret the service's webhook route verifies with. `None` reads
    /// `MERCADOPAGO_WEBHOOK_SECRET` from [`settings`](Self::settings) or the
    /// environment, and falls back to the secret of a simulator in memory.
    pub secret: Option<SecretStr>,
    /// The service's settings, for the secret.
    pub settings: Option<MercadoPagoSettings>,
    /// The service's `ENV`: see [`ensure_simulation_allowed`].
    pub environment: Option<AppEnvironment>,
    /// Where [`MercadoPagoSimulator::apply`] delivers.
    pub target: Option<MercadoPagoWebhookTarget>,
}

/// Moves an order and delivers the signed webhook announcing it: Python's
/// `MercadoPagoSimulator`.
///
/// The development routes, the admin actions and an end-to-end test all go
/// through one. It **cannot be built** unless `ENV` is `development` or
/// `test`, and its type only exists with the `testing` feature.
#[derive(Clone)]
pub struct MercadoPagoSimulator {
    backend: Arc<dyn MercadoPagoSimulationBackend>,
    secret: SecretStr,
    target: Option<MercadoPagoWebhookTarget>,
}

impl fmt::Debug for MercadoPagoSimulator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoSimulator")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl MercadoPagoSimulator {
    /// Build the simulator over `backend`.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoConfigError`] outside `ENV=development` and `ENV=test`,
    /// when no webhook secret is found, or when the target's URL is not one.
    pub fn new(
        backend: Arc<dyn MercadoPagoSimulationBackend>,
        options: MercadoPagoSimulatorOptions,
    ) -> Result<Self, MercadoPagoConfigError> {
        ensure_simulation_allowed(
            options.settings.as_ref(),
            options.environment,
            "MercadoPagoSimulator",
        )?;
        let target: Option<MercadoPagoWebhookTarget> = options
            .target
            .map(MercadoPagoWebhookTarget::checked)
            .transpose()?;
        let secret: String = resolve_webhook_secret(
            options.secret.as_ref(),
            options.settings.as_ref(),
            backend.webhook_secret(),
            "MercadoPagoSimulator",
        )?;
        Ok(Self {
            backend,
            secret: SecretStr::new(secret),
            target,
        })
    }

    /// Whether [`apply`](Self::apply) has somewhere to deliver.
    #[must_use]
    pub const fn has_target(&self) -> bool {
        self.target.is_some()
    }

    /// Move an order and deliver the webhook to the simulator's target.
    ///
    /// `reference` is the order id or the `external_reference` the service
    /// sent on create. A route that refused the delivery is reported in the
    /// result, not as an error.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoSimulationError`]. After an
    /// [`Unavailable`](MercadoPagoSimulationError::Unavailable) the order may
    /// have moved without its webhook being delivered.
    pub async fn apply(
        &self,
        reference: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> Result<MercadoPagoSimulationResultSchema, MercadoPagoSimulationError> {
        let target: &MercadoPagoWebhookTarget = self
            .target
            .as_ref()
            .ok_or(MercadoPagoSimulationError::NoTarget)?;
        self.apply_to(reference, transition, amount_cents, target)
            .await
    }

    /// As [`apply`](Self::apply), delivering to `target`.
    ///
    /// # Errors
    ///
    /// As [`apply`](Self::apply).
    pub async fn apply_to(
        &self,
        reference: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
        target: &MercadoPagoWebhookTarget,
    ) -> Result<MercadoPagoSimulationResultSchema, MercadoPagoSimulationError> {
        self.run(reference, transition, amount_cents, target, None)
            .await
    }

    async fn run(
        &self,
        reference: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
        target: &MercadoPagoWebhookTarget,
        host: Option<HeaderValue>,
    ) -> Result<MercadoPagoSimulationResultSchema, MercadoPagoSimulationError> {
        let (order, action): (Map<String, Value>, String) = self
            .backend
            .apply(reference, transition, amount_cents)
            .await?;
        let options: MercadoPagoDeliveryOptions = MercadoPagoDeliveryOptions {
            action: Some(action),
            ..MercadoPagoDeliveryOptions::default()
        };
        let delivery: MercadoPagoDelivery =
            build_mercado_pago_delivery(&order, self.secret.get_secret_value(), options)
                .map_err(MercadoPagoSimulationError::Refused)?;
        let (status_code, content): (u16, Vec<u8>) = target.deliver(&delivery, host).await?;
        let body: Value = serde_json::from_slice(&content)
            .unwrap_or_else(|_| String::from_utf8_lossy(&content).into_owned().into());
        Ok(MercadoPagoSimulationResultSchema {
            order,
            delivery: MercadoPagoSimulatedDeliverySchema {
                action: delivery.action().to_owned(),
                status_code,
                body,
            },
        })
    }
}

fn answer(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(CONTENT_TYPE, "application/json")],
        dumps_compact(body, false),
    )
        .into_response()
}

fn refusal(error: &MercadoPagoSimulationError) -> Response {
    let (status, detail): (StatusCode, String) = match error {
        MercadoPagoSimulationError::UnknownOrder(_) => (StatusCode::NOT_FOUND, error.to_string()),
        MercadoPagoSimulationError::Refused(_) => (StatusCode::CONFLICT, error.to_string()),
        MercadoPagoSimulationError::Unavailable(_) | MercadoPagoSimulationError::NoTarget => (
            StatusCode::BAD_GATEWAY,
            format!("simulator unavailable: {error}"),
        ),
    };
    answer(status, &json!({"detail": detail}))
}

async fn list_simulated_orders(State(simulator): State<MercadoPagoSimulator>) -> Response {
    match simulator.backend.list_orders().await {
        Ok(orders) => answer(StatusCode::OK, &json!(orders)),
        Err(error) => refusal(&error),
    }
}

async fn get_simulated_order(
    State(simulator): State<MercadoPagoSimulator>,
    Path(order_id): Path<String>,
) -> Response {
    match simulator.backend.find_order(&order_id).await {
        Ok(order) => answer(StatusCode::OK, &Value::Object(order)),
        Err(error) => refusal(&error),
    }
}

async fn simulate_order_transition(
    State(simulator): State<MercadoPagoSimulator>,
    Path((order_id, transition)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let mut errors: InputErrors = InputErrors::default();
    let transition: Option<MercadoPagoTransition> = MercadoPagoTransition::from_input(
        &transition.into(),
        &[Loc::from("path"), Loc::from("transition")],
        &mut errors,
    );
    let amount_cents: Option<i64> = amount_cents_query(query.as_deref(), true, &mut errors);
    let transition: MercadoPagoTransition = match errors.finish(transition) {
        Ok(transition) => transition,
        Err(error) => return reject(error),
    };
    let Some(target) = &simulator.target else {
        return refusal(&MercadoPagoSimulationError::NoTarget);
    };
    let host: Option<HeaderValue> = headers.get(HOST).cloned();
    match simulator
        .run(&order_id, transition, amount_cents, target, host)
        .await
    {
        Ok(result) => answer(StatusCode::OK, &json!(result)),
        Err(error) => refusal(&error),
    }
}

/// The simulation routes under `prefix`.
pub(super) fn simulation_routes(simulator: MercadoPagoSimulator, prefix: &str) -> Router {
    Router::new()
        .route(&format!("{prefix}/orders"), get(list_simulated_orders))
        .route(
            &format!("{prefix}/orders/{{order_id}}"),
            get(get_simulated_order),
        )
        .route(
            &format!("{prefix}/orders/{{order_id}}/{{transition}}"),
            post(simulate_order_transition),
        )
        .with_state(simulator)
}

/// Build only the development routes, for a service that wrote its own
/// webhook route: Python's `make_mercado_pago_simulation_router`.
///
/// `order_id` is the order id **or** the `external_reference` the service
/// sent on create.
///
/// - `GET {prefix}/orders`: every order, oldest first.
/// - `GET {prefix}/orders/{order_id}`: one order; `404` when unknown.
/// - `POST {prefix}/orders/{order_id}/{transition}`: apply the move, sign the
///   delivery and post it to the simulator's target. `?amount_cents=` refunds
///   in part. `409` for a move the order's state does not allow, `422` for an
///   unknown move, `502` when a remote simulator or the service cannot be
///   reached.
///
/// # Errors
///
/// [`MercadoPagoConfigError`] when the simulator has no target.
pub fn make_mercado_pago_simulation_router<S>(
    simulator: MercadoPagoSimulator,
    prefix: &str,
) -> Result<Router<S>, MercadoPagoConfigError>
where
    S: Clone + Send + Sync + 'static,
{
    if !simulator.has_target() {
        return Err(MercadoPagoConfigError::Invalid(
            "make_mercado_pago_simulation_router needs a simulator with a `target`, the service's \
             webhook route"
                .to_owned(),
        ));
    }
    Ok(simulation_routes(simulator, prefix).with_state(()))
}
