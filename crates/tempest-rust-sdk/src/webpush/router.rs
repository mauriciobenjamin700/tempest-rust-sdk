//! The subscribe/unsubscribe routes `tempest-react-sdk`'s `WebPushClient`
//! calls: the port of `tempest_fastapi_sdk.webpush.router`.

use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::http::header::USER_AGENT;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use sea_orm::DatabaseConnection;
use serde_json::json;
use uuid::Uuid;

use super::dispatcher::WebPushDispatcher;
use super::schemas::WebPushSubscriptionSchema;
use super::service::WebPushSubscriptionService;
use crate::AppError;
use crate::api::ValidJson;
use crate::core::BoxFuture;
use crate::db::BaseRepository;

/// Resolves the authenticated caller of a push route: Python's
/// `current_user_id` dependency. An `Err` is the answer (a `401`, say).
/// It runs before the body is read, as FastAPI resolves the dependency
/// before validating the body. Clone what the future needs out of the
/// parts: it must be `'static`.
pub type CurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Uuid, AppError>> + Send + Sync>;

/// The key `GET {prefix}/vapid-public-key` answers: Python's
/// `vapid_public_key` argument, a string or a zero-argument callable.
#[derive(Clone)]
pub enum VapidPublicKey {
    /// The same key on every request.
    Static(String),
    /// Read on every request (a key rotated at runtime).
    Dynamic(Arc<dyn Fn() -> String + Send + Sync>),
}

impl fmt::Debug for VapidPublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(key) => formatter.debug_tuple("Static").field(key).finish(),
            Self::Dynamic(_) => formatter.write_str("Dynamic(..)"),
        }
    }
}

/// The keyword arguments of `make_web_push_router` after the dependencies.
#[derive(Debug, Clone)]
pub struct WebPushRouterOptions {
    /// URL prefix; `/api/push` by default.
    pub prefix: String,
    /// Store the request `User-Agent` as the device label.
    pub store_user_agent: bool,
    /// Mount the public `GET {prefix}/vapid-public-key`, answering
    /// `{"public_key": ...}`. `None` omits the route.
    pub vapid_public_key: Option<VapidPublicKey>,
    /// Let `POST {prefix}/subscribe` move an endpoint registered to another
    /// account to the caller. Off by default: the stored row is left alone
    /// and the caller gets the same answer as for a new subscription.
    pub transfer_ownership: bool,
}

impl Default for WebPushRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/push".to_owned(),
            store_user_agent: true,
            vapid_public_key: None,
            transfer_ownership: false,
        }
    }
}

/// Resolve the caller, then read and validate the body: FastAPI resolves
/// the `current_user_id` dependency before it validates the body, so an
/// anonymous request answers `401` whatever it sent.
pub(crate) async fn authenticated_body<T: crate::schemas::input::Schema>(
    current_user_id: &CurrentUserId,
    request: Request,
) -> Result<(Uuid, Option<String>, T), Response> {
    let (parts, body) = request.into_parts();
    let user_id: Uuid = current_user_id(&parts)
        .await
        .map_err(IntoResponse::into_response)?;
    let user_agent: Option<String> = parts
        .headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let ValidJson(parsed) =
        ValidJson::<T>::from_request(Request::from_parts(parts, body), &()).await?;
    Ok((user_id, user_agent, parsed))
}

/// `GET {prefix}/vapid-public-key`: `{"public_key": ...}`, read per request.
pub(crate) fn vapid_key_route(router: Router, prefix: &str, key: Option<VapidPublicKey>) -> Router {
    let Some(key) = key else {
        return router;
    };
    router.route(
        &format!("{prefix}/vapid-public-key"),
        get(move || {
            let public_key: String = match &key {
                VapidPublicKey::Static(key) => key.clone(),
                VapidPublicKey::Dynamic(read) => read(),
            };
            async move { axum::Json(json!({"public_key": public_key})) }
        }),
    )
}

struct State {
    db: DatabaseConnection,
    dispatcher: WebPushDispatcher,
    current_user_id: CurrentUserId,
    options: WebPushRouterOptions,
}

impl State {
    fn service(&self) -> WebPushSubscriptionService<'_> {
        WebPushSubscriptionService::new(BaseRepository::new(&self.db), self.dispatcher.clone())
    }

    async fn subscribe(&self, request: Request) -> Response {
        let (user_id, user_agent, subscription) =
            match authenticated_body::<WebPushSubscriptionSchema>(&self.current_user_id, request)
                .await
            {
                Ok(caller) => caller,
                Err(response) => return response,
            };
        let user_agent: Option<String> = user_agent.filter(|_| self.options.store_user_agent);
        match self
            .service()
            .subscribe(
                user_id,
                &subscription,
                user_agent,
                self.options.transfer_ownership,
            )
            .await
        {
            Ok(_) => (
                StatusCode::CREATED,
                axum::Json(json!({"status": "subscribed"})),
            )
                .into_response(),
            Err(error) => error.into_response(),
        }
    }

    async fn unsubscribe(&self, request: Request) -> Response {
        let (user_id, _, subscription) =
            match authenticated_body::<WebPushSubscriptionSchema>(&self.current_user_id, request)
                .await
            {
                Ok(caller) => caller,
                Err(response) => return response,
            };
        match self
            .service()
            .unsubscribe(&subscription.endpoint, Some(user_id))
            .await
        {
            Ok(_) => axum::Json(json!({"status": "unsubscribed"})).into_response(),
            Err(error) => error.into_response(),
        }
    }
}

/// Build `POST {prefix}/subscribe` and `POST {prefix}/unsubscribe`, plus
/// `GET {prefix}/vapid-public-key` when a key is given: Python's
/// `make_web_push_router`.
///
/// Both posts take the browser's `PushSubscription.toJSON()` as is and
/// require `current_user_id`. Subscribe answers `201 {"status":
/// "subscribed"}` (idempotent by endpoint); unsubscribe answers `200
/// {"status": "unsubscribed"}` and deletes only the caller's own row.
/// Each request builds a [`WebPushSubscriptionService`] on `db`. Errors
/// use the SDK envelope, so wrap the app with
/// [`register_exception_handlers`](crate::api::register_exception_handlers).
/// Merge it at the app root: `prefix` is the full path.
///
/// ```no_run
/// use std::sync::Arc;
/// use tempest_rust_sdk::webpush::{
///     CurrentUserId, VapidPublicKey, WebPushDispatcher, WebPushRouterOptions,
///     make_web_push_router,
/// };
/// use tempest_rust_sdk::UnauthorizedException;
///
/// # fn build(db: sea_orm::DatabaseConnection, dispatcher: WebPushDispatcher) -> axum::Router {
/// let current_user_id: CurrentUserId = Arc::new(|_parts| {
///     Box::pin(async { Err(UnauthorizedException::default().into()) })
/// });
/// let key: String = dispatcher.vapid_public_key();
/// make_web_push_router(db, dispatcher, current_user_id, WebPushRouterOptions {
///     vapid_public_key: Some(VapidPublicKey::Static(key)),
///     ..WebPushRouterOptions::default()
/// })
/// # }
/// ```
pub fn make_web_push_router(
    db: DatabaseConnection,
    dispatcher: WebPushDispatcher,
    current_user_id: CurrentUserId,
    options: WebPushRouterOptions,
) -> Router {
    let prefix: String = options.prefix.clone();
    let key: Option<VapidPublicKey> = options.vapid_public_key.clone();
    let state: Arc<State> = Arc::new(State {
        db,
        dispatcher,
        current_user_id,
        options,
    });
    let unsubscribe: Arc<State> = Arc::clone(&state);
    let router: Router = Router::new()
        .route(
            &format!("{prefix}/subscribe"),
            post(move |request: Request| async move { state.subscribe(request).await }),
        )
        .route(
            &format!("{prefix}/unsubscribe"),
            post(move |request: Request| async move { unsubscribe.unsubscribe(request).await }),
        );
    vapid_key_route(router, &prefix, key)
}
