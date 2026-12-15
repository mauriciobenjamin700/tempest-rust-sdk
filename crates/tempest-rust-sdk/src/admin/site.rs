//! The panel's registry and branding, and who may do what: the port of
//! `tempest_fastapi_sdk.admin.site` and `admin.permissions`.

use std::fmt;

use indexmap::IndexMap;

use super::config::{AdminConfigError, AdminModel};
use super::dashboard::MetricCard;
use super::i18n::{ADMIN_LOCALES, DEFAULT_ADMIN_LOCALE, admin_text};
use super::metrics::MetricsArea;
use super::theme::{AdminTheme, AdminThemeError};
use super::zone::DisplayZone;

/// What a principal asks to do on a model: Python's
/// `AdminPermissionEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdminPermission {
    /// Open the list and the detail page.
    View,
    /// Use the create form.
    Create,
    /// Use the edit form and the bulk toggles.
    Edit,
    /// Delete one row or many.
    Delete,
    /// Sign in as another account (not ported; never allowed).
    Impersonate,
}

impl AdminPermission {
    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Create => "create",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Impersonate => "impersonate",
        }
    }
}

/// An admin panel that is not about one model: Python's
/// `AdminSurfaceEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdminSurface {
    /// The SQL console, behind the `admin-sql` feature.
    Sql,
    /// The task panel.
    Tasks,
    /// The logs page.
    Logs,
    /// The storage browser, behind the `storage` feature.
    Storage,
    /// The indicator areas.
    Metrics,
}

impl AdminSurface {
    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Tasks => "tasks",
            Self::Logs => "logs",
            Self::Storage => "storage",
            Self::Metrics => "metrics",
        }
    }
}

/// Decides whether `principal` may open `surface`: Python's
/// `AdminSurfacePolicy`, synchronous.
///
/// Without one, every surface is open when there is no `access_policy`
/// either, and closed when there is: a principal the model policy limits
/// does not reach a whole-site panel by default.
pub type AdminSurfacePolicy<P> = std::sync::Arc<dyn Fn(&P, AdminSurface) -> bool + Send + Sync>;

/// Decides whether `principal` may do `permission` on `admin`: Python's
/// `AdminAccessPolicy`, synchronous.
pub type AdminAccessPolicy<P> =
    std::sync::Arc<dyn Fn(&P, &AdminModel, AdminPermission) -> bool + Send + Sync>;

/// The rows `principal` may read and write on `admin`: Python's
/// `AdminModel(row_scope=...)`, synchronous and set once for the router.
///
/// `None` leaves the model unrestricted; `Some(condition)` is joined with `AND` to
/// every query of the model: the list, its count and export, the global
/// search, the dashboard count, the detail, the edit, the delete and the
/// bulk actions. A row outside answers `404`, as a row that does not
/// exist. A create or an edit that would leave the row outside is rolled
/// back with `error.out_of_scope`, and so is a bulk toggle.
/// `Some(Condition::all())` matches every row.
pub type AdminRowScope<P> =
    std::sync::Arc<dyn Fn(&P, &AdminModel) -> Option<sea_orm::Condition> + Send + Sync>;

/// The options of [`AdminSite::new`]: Python's keyword arguments.
#[derive(Debug, Clone)]
pub struct AdminSiteOptions {
    /// Brand text of the header; the title when `None`.
    pub brand: Option<String>,
    /// Lead of the dashboard and the login page; the catalog's when `None`.
    pub index_subtitle: Option<String>,
    /// "View site" link of the header.
    pub site_url: Option<String>,
    /// Appearance overrides.
    pub theme: AdminTheme,
    /// Language of the panel's own text: `en` or `pt-BR`.
    pub locale: String,
    /// IANA zone every registered model without a `display_timezone` of
    /// its own reads and writes datetimes in.
    pub display_timezone: Option<String>,
    /// Business-metric cards at the top of the dashboard.
    pub dashboard_cards: Vec<MetricCard>,
    /// Indicator pages listed under "Metrics" in the sidebar.
    pub metrics_areas: Vec<MetricsArea>,
    /// Map pages of where a table's rows are in Brazil, listed under
    /// "Maps" in the sidebar.
    #[cfg(feature = "geo")]
    pub location_maps: Vec<super::location_map::BrLocationMap>,
}

impl Default for AdminSiteOptions {
    fn default() -> Self {
        Self {
            brand: None,
            index_subtitle: None,
            site_url: None,
            theme: AdminTheme::default(),
            locale: DEFAULT_ADMIN_LOCALE.to_owned(),
            display_timezone: None,
            dashboard_cards: Vec::new(),
            metrics_areas: Vec::new(),
            #[cfg(feature = "geo")]
            location_maps: Vec::new(),
        }
    }
}

/// The slugs that appear more than once, each `repr`ed, sorted and listed
/// once: the `sorted({...})` of Python's duplicate checks.
fn repeated_slugs<'a>(slugs: impl Iterator<Item = &'a str>) -> Vec<String> {
    let slugs: Vec<&str> = slugs.collect();
    let mut repeated: Vec<String> = slugs
        .iter()
        .enumerate()
        .filter(|(index, slug)| slugs[..*index].contains(slug))
        .map(|(_, slug)| crate::python::repr_str(slug))
        .collect();
    repeated.sort();
    repeated.dedup();
    repeated
}

/// A site refused at construction or registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminSiteError {
    /// The locale is not one the catalog ships.
    Locale(String),
    /// A theme value with a forbidden character.
    Theme(AdminThemeError),
    /// Two models share a slug.
    Config(AdminConfigError),
    /// The `display_timezone` is not a zone the host's tz database knows.
    Timezone(String),
    /// Two metrics areas share a URL slug.
    MetricsSlug(String),
    /// Two location maps share a URL slug.
    LocationMapSlug(String),
}

impl fmt::Display for AdminSiteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locale(message)
            | Self::Timezone(message)
            | Self::MetricsSlug(message)
            | Self::LocationMapSlug(message) => formatter.write_str(message),
            Self::Theme(error) => error.fmt(formatter),
            Self::Config(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AdminSiteError {}

/// The registry of models plus the panel's branding: Python's
/// `AdminSite`.
///
/// ```
/// use tempest_rust_sdk::admin::{AdminSite, AdminSiteOptions};
///
/// let site = AdminSite::new("Shop", AdminSiteOptions::default()).expect("valid site");
/// assert_eq!(site.brand_text(), "Shop");
/// assert_eq!(site.index_subtitle, "Site administration");
/// ```
#[derive(Debug, Clone)]
pub struct AdminSite {
    /// Page title.
    pub title: String,
    /// Brand text of the header.
    pub brand: Option<String>,
    /// Lead of the dashboard and the login page.
    pub index_subtitle: String,
    /// "View site" link.
    pub site_url: Option<String>,
    /// Appearance.
    pub theme: AdminTheme,
    /// Language of the panel's text.
    pub locale: String,
    /// The zone models without their own inherit.
    pub display_timezone: Option<String>,
    display_zone: Option<DisplayZone>,
    dashboard_cards: Vec<MetricCard>,
    metrics_areas: Vec<MetricsArea>,
    #[cfg(feature = "geo")]
    location_maps: Vec<super::location_map::BrLocationMap>,
    registry: IndexMap<String, AdminModel>,
}

impl AdminSite {
    /// A site titled `title`.
    ///
    /// # Errors
    ///
    /// [`AdminSiteError::Locale`] for a locale the catalog lacks;
    /// [`AdminSiteError::Theme`] for a theme value that would break the
    /// page; [`AdminSiteError::Timezone`] for a `display_timezone` the
    /// host's tz database does not know; [`AdminSiteError::MetricsSlug`]
    /// when two `metrics_areas` share a URL slug;
    /// [`AdminSiteError::LocationMapSlug`] when two `location_maps` do.
    pub fn new(
        title: impl Into<String>,
        options: AdminSiteOptions,
    ) -> Result<Self, AdminSiteError> {
        if !ADMIN_LOCALES.contains(&options.locale.as_str()) {
            return Err(AdminSiteError::Locale(format!(
                "AdminSite locale {} is not one of [{}]",
                crate::python::repr_str(&options.locale),
                ADMIN_LOCALES
                    .iter()
                    .map(|locale| crate::python::repr_str(locale))
                    .collect::<Vec<String>>()
                    .join(", ")
            )));
        }
        options.theme.validate().map_err(AdminSiteError::Theme)?;
        let display_zone: Option<DisplayZone> = match options.display_timezone.as_deref() {
            None => None,
            Some(zone) => Some(DisplayZone::resolve(zone).ok_or_else(|| {
                AdminSiteError::Timezone(format!(
                    "AdminSite `display_timezone` {} is not a zone this host's tz database knows",
                    crate::python::repr_str(zone)
                ))
            })?),
        };
        let duplicated: Vec<String> =
            repeated_slugs(options.metrics_areas.iter().map(|area| area.slug.as_str()));
        if !duplicated.is_empty() {
            return Err(AdminSiteError::MetricsSlug(format!(
                "AdminSite metrics_areas share the URL slug [{}]; give them distinct titles",
                duplicated.join(", ")
            )));
        }
        #[cfg(feature = "geo")]
        {
            let repeated: Vec<String> = repeated_slugs(
                options
                    .location_maps
                    .iter()
                    .map(|entry| entry.slug.as_str()),
            );
            if !repeated.is_empty() {
                return Err(AdminSiteError::LocationMapSlug(format!(
                    "AdminSite location_maps share the URL slug [{}]; give them distinct titles",
                    repeated.join(", ")
                )));
            }
        }
        Ok(Self {
            title: title.into(),
            brand: options.brand,
            index_subtitle: options
                .index_subtitle
                .unwrap_or_else(|| admin_text(&options.locale, "site.index_subtitle", &[])),
            site_url: options.site_url,
            theme: options.theme,
            locale: options.locale,
            display_timezone: options.display_timezone,
            display_zone,
            dashboard_cards: options.dashboard_cards,
            metrics_areas: options.metrics_areas,
            #[cfg(feature = "geo")]
            location_maps: options.location_maps,
            registry: IndexMap::new(),
        })
    }

    /// The dashboard's business-metric cards, in order.
    #[must_use]
    pub fn dashboard_cards(&self) -> &[MetricCard] {
        &self.dashboard_cards
    }

    /// The indicator areas, in sidebar order.
    #[must_use]
    pub fn metrics_areas(&self) -> &[MetricsArea] {
        &self.metrics_areas
    }

    /// The location maps, in sidebar order.
    #[cfg(feature = "geo")]
    #[must_use]
    pub fn location_maps(&self) -> &[super::location_map::BrLocationMap] {
        &self.location_maps
    }

    /// The day `instant` falls on in the site's `display_timezone`, UTC
    /// when unset: Python's `today_in(site.display_tzinfo)`.
    #[must_use]
    pub fn day_of(&self, instant: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDate {
        self.display_zone
            .as_ref()
            .map_or_else(|| instant.date_naive(), |zone| zone.day_of(instant))
    }

    /// The header's brand text: Python's `brand_text`.
    #[must_use]
    pub fn brand_text(&self) -> &str {
        self.brand
            .as_deref()
            .filter(|brand| !brand.is_empty())
            .unwrap_or(&self.title)
    }

    /// Add a model: Python's `register`. A model that declares no
    /// `display_timezone` takes the site's.
    ///
    /// # Errors
    ///
    /// [`AdminSiteError::Config`] when its slug is taken.
    pub fn register(&mut self, mut admin: AdminModel) -> Result<(), AdminSiteError> {
        if let Some(zone) = &self.display_zone {
            admin.inherit_display_zone(zone);
        }
        let slug: String = admin.get_slug();
        if let Some(existing) = self.registry.get(&slug) {
            return Err(AdminSiteError::Config(AdminConfigError(format!(
                "AdminModel for slug {} already registered ({}); refusing to overwrite with {}",
                crate::python::repr_str(&slug),
                existing.entity().model_name(),
                admin.entity().model_name()
            ))));
        }
        self.registry.insert(slug, admin);
        Ok(())
    }

    /// The model registered under `slug`: Python's `get`.
    #[must_use]
    pub fn get(&self, slug: &str) -> Option<&AdminModel> {
        self.registry.get(slug)
    }

    /// Every model, sorted by plural label: Python's `iter_models`.
    #[must_use]
    pub fn iter_models(&self) -> Vec<&AdminModel> {
        let mut models: Vec<&AdminModel> = self.registry.values().collect();
        models.sort_by_cached_key(|admin| admin.get_verbose_name_plural().to_lowercase());
        models
    }
}
