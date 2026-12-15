//! The panels that are not about one model and who may open them:
//! Python's `_mounted_surfaces`, `allows_surface`, the `surface=` check of
//! `_resolve_principal` and the `nav_*_url` entries of `_render`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use minijinja::Value;

use super::{AdminError, AdminState, Nav, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::site::AdminSurface;

impl<B: AdminAuthBackend> AdminState<B> {
    /// The surfaces this router mounts, in Python's `_mounted_surfaces`
    /// order.
    fn mounted_surfaces(&self) -> Vec<AdminSurface> {
        #[cfg(feature = "admin-sql")]
        let sql: bool = self.sql_shell.is_some();
        #[cfg(not(feature = "admin-sql"))]
        let sql: bool = false;
        #[cfg(feature = "storage")]
        let storage: bool = self.storage.is_some();
        #[cfg(not(feature = "storage"))]
        let storage: bool = false;
        [
            (AdminSurface::Logs, self.show_logs),
            (AdminSurface::Sql, sql),
            (AdminSurface::Tasks, self.tasks.is_some()),
            (AdminSurface::Storage, storage),
            (AdminSurface::Metrics, !self.site.metrics_areas().is_empty()),
        ]
        .into_iter()
        .filter_map(|(surface, mounted)| mounted.then_some(surface))
        .collect()
    }

    /// Python's `allows_surface`: always with neither policy, never with
    /// only an `access_policy` (a principal restricted to some models
    /// would otherwise reach a whole-site panel), and what the
    /// `surface_policy` answers when there is one.
    fn allows_surface(&self, principal: &B::Principal, surface: AdminSurface) -> bool {
        match &self.surface_policy {
            None => self.access_policy.is_none(),
            Some(policy) => policy(principal, surface),
        }
    }

    /// The mounted surfaces `principal` may open, which [`Nav`] keeps for
    /// the sidebar and for [`require_surface`].
    pub(super) fn allowed_surfaces(&self, principal: &B::Principal) -> Vec<AdminSurface> {
        self.mounted_surfaces()
            .into_iter()
            .filter(|surface| self.allows_surface(principal, *surface))
            .collect()
    }

    /// The sidebar link of `surface`: its URL when the page's principal
    /// may open it, `none` otherwise or when the page has no principal.
    pub(super) fn surface_url(&self, nav: Option<&Nav>, surface: AdminSurface) -> Value {
        if nav.is_some_and(|nav| nav.surfaces.contains(&surface)) {
            Value::from(format!("{}/{}", self.prefix, surface.as_str()))
        } else {
            none()
        }
    }
}

/// `403 forbidden` unless the page's principal may open `surface`: the
/// `surface=` check of Python's `_resolve_principal`.
pub(super) fn require_surface(nav: &Nav, surface: AdminSurface) -> Result<(), AdminError> {
    if nav.surfaces.contains(&surface) {
        Ok(())
    } else {
        Err(AdminError::http(StatusCode::FORBIDDEN, "forbidden"))
    }
}

/// The routes of the surface pages.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    let router: Router = Router::new()
        .merge(super::metrics::routes(prefix, state))
        .merge(super::logs::routes(prefix, state))
        .merge(super::tasks::routes(prefix, state));
    #[cfg(feature = "admin-sql")]
    let router: Router = if state.sql_shell.is_some() {
        router.merge(super::sql_shell::routes(prefix, state))
    } else {
        router
    };
    #[cfg(feature = "storage")]
    let router: Router = router.merge(super::storage::routes(prefix, state));
    #[cfg(feature = "geo")]
    let router: Router = router.merge(super::location_map::routes(prefix, state));
    router
}
