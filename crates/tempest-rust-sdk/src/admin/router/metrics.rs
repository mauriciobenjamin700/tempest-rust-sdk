//! The dashboard's business-metric cards and the indicator area pages:
//! the metrics part of Python's `_routes_pages`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use chrono::NaiveDate;
use minijinja::Value;
use minijinja::value::Serde;

use super::{AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, endpoint, param};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::dashboard::{CardData, card_entry};
use crate::admin::metrics::{MetricsArea, MetricsPage, build_metrics_page};
use crate::admin::site::AdminSurface;

impl<B: AdminAuthBackend> AdminState<B> {
    /// The non-model panels `principal` may open among those this router
    /// serves: Python's `_mounted_surfaces` filtered by `allows_surface`.
    pub(super) fn allowed_surfaces(&self, principal: &B::Principal) -> Vec<AdminSurface> {
        let mounted: Vec<AdminSurface> = if self.site.metrics_areas().is_empty() {
            Vec::new()
        } else {
            vec![AdminSurface::Metrics]
        };
        mounted
            .into_iter()
            .filter(|surface| self.allows_surface(principal, *surface))
            .collect()
    }

    /// Python's `allows_surface`: open without either policy, closed with
    /// only `access_policy`, else what `surface_policy` answers.
    fn allows_surface(&self, principal: &B::Principal, surface: AdminSurface) -> bool {
        match &self.surface_policy {
            None => self.access_policy.is_none(),
            Some(policy) => policy(principal, surface),
        }
    }

    /// The sidebar's metrics entries: every area when the principal may
    /// open `METRICS`, none otherwise.
    pub(super) fn nav_metrics_areas(&self, nav: Option<&Nav>) -> Value {
        if !nav.is_some_and(|nav| nav.surfaces.contains(&AdminSurface::Metrics)) {
            return Value::from(Vec::<Value>::new());
        }
        let entries: Vec<Value> = self
            .site
            .metrics_areas()
            .iter()
            .map(|area| {
                Value::from(Serde(BTreeMap::from([
                    ("title", area.title.clone()),
                    ("url", format!("{}/metrics/{}", self.prefix, area.slug)),
                ])))
            })
            .collect();
        Value::from(entries)
    }
}

/// The site's cards, computed for the dashboard: Python's
/// `_build_dashboard_cards`. A card whose `compute` fails is skipped and
/// logged, so one broken metric never blanks the whole dashboard.
pub(super) async fn dashboard_cards<B: AdminAuthBackend>(state: &AdminState<B>) -> Vec<Value> {
    let mut cards: Vec<Value> = Vec::new();
    for card in state.site.dashboard_cards() {
        let data: CardData = match (card.compute)(state.db.clone()).await {
            Ok(data) => data,
            Err(error) => {
                tracing::error!(card = %card.label, message = %error.message, "admin dashboard card failed to compute; skipping it");
                continue;
            }
        };
        cards.push(Value::from(Serde(card_entry(
            &card.label,
            card.help_text.as_deref(),
            &data,
            state.locale(),
        ))));
    }
    cards
}

/// One indicator area: Python's `metrics_area` route.
async fn metrics_area<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let area: &MetricsArea = state
        .site
        .metrics_areas()
        .iter()
        .find(|area| area.slug == slug)
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "metrics area not found"))?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    if !nav.surfaces.contains(&AdminSurface::Metrics) {
        return Err(AdminError::http(StatusCode::FORBIDDEN, "forbidden"));
    }
    let today: NaiveDate = state.site.day_of(state.now());
    let page: MetricsPage = build_metrics_page(
        area,
        state.db.clone(),
        incoming.query_param("start"),
        incoming.query_param("end"),
        today,
        state.locale(),
    )
    .await;
    let mut context: Context = state.user_context(&session, &principal);
    for key in [
        "area",
        "cards",
        "failed",
        "period",
        "period_error",
        "max_days",
    ] {
        if let Some(value) = page.context.get(key) {
            context.insert(key, Value::from(Serde(value.clone())));
        }
    }
    state.render(
        &incoming,
        "metrics_area.html",
        context,
        StatusCode::from_u16(page.status_code).unwrap_or(StatusCode::OK),
        Some(&nav),
    )
}

pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/metrics/{{slug}}"),
        get(endpoint(state, metrics_area::<B>)),
    )
}
