//! The register/unregister routes of the unified push API: the port of
//! `tempest_fastapi_sdk.push.router`.

use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use sea_orm::DatabaseConnection;
use serde_json::json;

use super::schemas::DeviceRegistrationSchema;
use super::service::DeviceService;
use super::transport::PushDispatcher;
use crate::core::{UtcClock, utc_clock};
use crate::db::BaseRepository;
use crate::webpush::router::{authenticated_body, vapid_key_route};
use crate::webpush::{CurrentUserId, VapidPublicKey};

/// The keyword arguments of `make_push_router` after the dependencies.
#[derive(Clone)]
pub struct PushRouterOptions {
    /// URL prefix; `/api/push` by default.
    pub prefix: String,
    /// Mount the public `GET {prefix}/vapid-public-key`. `None` omits it.
    pub vapid_public_key: Option<VapidPublicKey>,
    /// Let `POST {prefix}/register` move a token registered to another
    /// account to the caller. Off by default.
    pub transfer_ownership: bool,
    /// The clock of `last_seen_at`.
    pub clock: UtcClock,
}

impl Default for PushRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/push".to_owned(),
            vapid_public_key: None,
            transfer_ownership: false,
            clock: utc_clock(),
        }
    }
}

impl fmt::Debug for PushRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PushRouterOptions")
            .field("prefix", &self.prefix)
            .field("vapid_public_key", &self.vapid_public_key)
            .field("transfer_ownership", &self.transfer_ownership)
            .finish_non_exhaustive()
    }
}

struct State {
    db: DatabaseConnection,
    transports: Vec<Arc<dyn PushDispatcher>>,
    current_user_id: CurrentUserId,
    transfer_ownership: bool,
    clock: UtcClock,
}

impl State {
    fn service(&self) -> DeviceService<'_> {
        DeviceService::new(BaseRepository::new(&self.db), &self.transports)
            .with_clock(Arc::clone(&self.clock))
    }

    async fn register(&self, request: Request) -> Response {
        let (user_id, _, registration) =
            match authenticated_body::<DeviceRegistrationSchema>(&self.current_user_id, request)
                .await
            {
                Ok(caller) => caller,
                Err(response) => return response,
            };
        match self
            .service()
            .register(user_id, &registration, self.transfer_ownership)
            .await
        {
            Ok(_) => (
                StatusCode::CREATED,
                axum::Json(json!({"status": "registered"})),
            )
                .into_response(),
            Err(error) => error.into_response(),
        }
    }

    async fn unregister(&self, request: Request) -> Response {
        let (user_id, _, registration) =
            match authenticated_body::<DeviceRegistrationSchema>(&self.current_user_id, request)
                .await
            {
                Ok(caller) => caller,
                Err(response) => return response,
            };
        match self
            .service()
            .unregister(&registration.token, Some(user_id))
            .await
        {
            Ok(_) => axum::Json(json!({"status": "unregistered"})).into_response(),
            Err(error) => error.into_response(),
        }
    }
}

/// Build `POST {prefix}/register` and `POST {prefix}/unregister`, plus
/// `GET {prefix}/vapid-public-key` when a key is given: Python's
/// `make_push_router`.
///
/// Both posts take a [`DeviceRegistrationSchema`] and require
/// `current_user_id`. Register answers `201 {"status": "registered"}`
/// (idempotent by token); unregister answers `200 {"status":
/// "unregistered"}` and deletes only the caller's own device. Each request
/// builds a [`DeviceService`] on `db` over `transports`. Wrap the app with
/// [`register_exception_handlers`](crate::api::register_exception_handlers)
/// and merge it at the root: `prefix` is the full path.
pub fn make_push_router(
    db: DatabaseConnection,
    transports: Vec<Arc<dyn PushDispatcher>>,
    current_user_id: CurrentUserId,
    options: PushRouterOptions,
) -> Router {
    let prefix: String = options.prefix;
    let state: Arc<State> = Arc::new(State {
        db,
        transports,
        current_user_id,
        transfer_ownership: options.transfer_ownership,
        clock: options.clock,
    });
    let unregister: Arc<State> = Arc::clone(&state);
    let router: Router = Router::new()
        .route(
            &format!("{prefix}/register"),
            post(move |request: Request| async move { state.register(request).await }),
        )
        .route(
            &format!("{prefix}/unregister"),
            post(move |request: Request| async move { unregister.unregister(request).await }),
        );
    vapid_key_route(router, &prefix, options.vapid_public_key)
}
