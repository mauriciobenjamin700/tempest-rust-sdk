//! `EnvironmentSettings`: the deployment environment and the production
//! guard.

use crate::settings::{AppEnvironment, Settings};

/// Deployment environment plus the production guard.
///
/// Compose it like any fragment. With `ENV=production` the build refuses
/// while any composed fragment still holds a development value, listing
/// every offending field at once, sorted; with `development` or `test`
/// nothing changes. What counts as a development value is declared by each
/// fragment's `production_violations`, so the guard only checks the
/// fragments the service lists:
///
/// - [`ServerSettings`](super::ServerSettings): `SERVER_DEBUG` or
///   `SERVER_RELOAD` on.
/// - [`DatabaseSettings`](super::DatabaseSettings): a SQLite `DATABASE_URL`.
/// - [`CorsSettings`](super::CorsSettings): `"*"` in `CORS_ORIGINS`, and
///   credentials together with `"*"`, `"null"` or a regex that accepts
///   arbitrary origins.
///
/// `ENV` has no default: a production host that forgot it must not boot
/// with every development value and the guard off.
///
/// With `ENV=test` given in the process environment (or as a constructor
/// value), the `.env` file is not read at all, so a test suite never
/// inherits the developer's configuration. `ENV=test` written **in** the
/// `.env` is an ordinary value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Settings)]
pub struct EnvironmentSettings {
    /// `ENV`: `development`, `test` or `production`. Required.
    #[settings(environment)]
    pub env: AppEnvironment,
}
