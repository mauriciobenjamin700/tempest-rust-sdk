//! Server-side sessions: Python's `tempest_fastapi_sdk.sessions`, behind
//! the `sessions` feature.
//!
//! The alternative to the JWT flow: the cookie carries only an opaque id,
//! and the session (user, lifetime, client metadata, an application bag)
//! lives in a [`SessionStore`], [`MemorySessionStore`] in development and
//! tests, [`RedisSessionStore`] in production. Revoking is deleting the
//! row: the user is logged out everywhere at once, with no "wait until the
//! access token expires".
//!
//! [`SessionAuth`] runs the lifecycle, [`SessionMiddleware`] resolves the
//! cookie per request, [`CurrentSession`] and [`SessionUser`] hand it to a
//! handler and [`make_session_router`] mounts login, logout and the
//! session list. The Redis store writes the keys, values and TTLs of the
//! Python store, so a Rust and a Python service share one Redis.

mod authenticator;
mod dependencies;
mod middleware;
mod router;
mod schemas;
mod service;
mod store;

pub use authenticator::{
    EmptyCredentialError, STATIC_CREDENTIAL_NAMESPACE, SessionAuthenticator,
    StaticCredentialAuthenticator,
};
pub use dependencies::{
    CurrentSession, DEFAULT_REDIRECT_STATUS, MissingSessionHandler, RedirectStatusError,
    SessionDependency, SessionUser, SessionUserAuth, SessionUserLoaderFn, redirect_to,
    redirect_to_login,
};
pub use middleware::{RequestSession, SessionMiddleware, SessionMiddlewareService};
pub use router::{SessionRouterError, SessionRouterOptions, make_session_router};
pub use schemas::{Session, SessionLoginSchema, SessionResponseSchema, SessionSummarySchema};
pub use service::{
    LoginOptions, SessionAuth, SessionIdGenerator, SessionLoginUser, SessionUserLoader,
};
pub use store::{
    MemorySessionStore, RedisSessionStore, RedisSessionStoreOptions, SessionStore, UtcClock,
    utc_clock,
};
