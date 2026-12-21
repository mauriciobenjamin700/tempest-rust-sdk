//! The location map pages: the `location_map` route of Python's
//! `_routes_pages` and the `map_admin` / `visible_maps` helpers of its
//! router context.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use minijinja::Value;
use minijinja::value::Serde;

use super::{AdminError, AdminResult, AdminState, Context, Incoming, Params, endpoint, param};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::location_map::BrLocationMap;
use crate::admin::site::AdminPermission;

impl<B: AdminAuthBackend> AdminState<B> {
    /// The admin a map page asks `View` of: the table's registered admin,
    /// or the map's throwaway one when the table is not registered, so a
    /// policy that decides by table answers the same. Python's `map_admin`.
    fn map_admin<'a>(&'a self, entry: &'a BrLocationMap) -> &'a AdminModel {
        self.site
            .get(&entry.admin().get_slug())
            .unwrap_or_else(|| entry.admin())
    }

    /// The sidebar entries of the map pages `principal` may see: Python's
    /// `visible_maps`.
    pub(super) fn visible_maps(&self, principal: &B::Principal) -> Vec<Value> {
        self.site
            .location_maps()
            .iter()
            .filter(|entry| self.allows(principal, self.map_admin(entry), AdminPermission::View))
            .map(|entry| {
                Value::from(Serde(BTreeMap::from([
                    ("title", entry.title.clone()),
                    ("url", format!("{}/maps/{}", self.prefix, entry.slug)),
                ])))
            })
            .collect()
    }
}

/// One location map: Python's `location_map` route. A count that fails
/// renders the page with an error in place of the map and the error in
/// the log, like an indicator area.
async fn location_map<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let entry: &BrLocationMap = state
        .site
        .location_maps()
        .iter()
        .find(|entry| entry.slug == slug)
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "location map not found"))?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, state.map_admin(entry), AdminPermission::View)?;
    let mut context: Context = state.user_context(&session, &principal);
    context.insert(
        "location_map",
        Value::from(Serde(BTreeMap::from([
            ("title", entry.title.clone()),
            ("slug", entry.slug.clone()),
        ]))),
    );
    let failed: bool = match entry.collect(&state.db).await {
        Ok(distribution) => {
            let page = entry.page_context(&distribution).map_err(|error| {
                tracing::error!(map = %entry.title, %error, "admin location map failed to draw");
                AdminError::Internal
            })?;
            for key in ["svg", "legend", "distribution", "value_label"] {
                if let Some(value) = page.get(key) {
                    context.insert(key, Value::from(Serde(value.clone())));
                }
            }
            false
        }
        Err(error) => {
            tracing::error!(map = %entry.title, %error, "admin location map failed to count; rendering the error");
            true
        }
    };
    context.insert("failed", Value::from(failed));
    state.render(
        &incoming,
        "location_map.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )
}

pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/maps/{{slug}}"),
        get(endpoint(state, location_map::<B>)),
    )
}
