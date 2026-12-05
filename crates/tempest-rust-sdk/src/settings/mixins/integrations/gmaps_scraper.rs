//! `GmapsScraperSettings`: the `gosom/google-maps-scraper` sidecar.

use serde::Serialize;

use crate::python::strip;
use crate::settings::Settings;

/// `GmapsScraperHTTPKwargs`: the sidecar HTTP client's options.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GmapsScraperHttpKwargs {
    /// `GMAPS_SCRAPER_URL`.
    pub base_url: String,
    /// `GMAPS_SCRAPER_TIMEOUT`.
    pub timeout: f64,
}

/// Connection and job polling of the Google Maps scraper sidecar: the
/// Python `GmapsScraperSettings`. Each field reads the variable of the same
/// name in upper case.
///
/// Opt-in (`GMAPS_SCRAPER_ENABLED=false` by default). Enabled in
/// `ENV=production`, an empty `GMAPS_SCRAPER_URL` is refused.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(
    production_violations = Self::url_missing_in_production,
    disabled_integrations = Self::gmaps_scraper_disabled,
)]
pub struct GmapsScraperSettings {
    /// `GMAPS_SCRAPER_ENABLED`: opt-in switch; `false` lists
    /// `"gmaps_scraper"` in `disabled_integrations()`. Default: `false`.
    #[settings(default)]
    pub gmaps_scraper_enabled: bool,
    /// `GMAPS_SCRAPER_URL`: internal base URL of the sidecar. Default: `""`.
    #[settings(default)]
    pub gmaps_scraper_url: String,
    /// `GMAPS_SCRAPER_TIMEOUT`: seconds per request, finite and above
    /// zero. Default: `30.0`.
    #[settings(default = 30.0, gt = 0, allow_inf_nan = false)]
    pub gmaps_scraper_timeout: f64,
    /// `GMAPS_SCRAPER_POLL_SECONDS`: delay between job polls, finite and
    /// above zero. Default: `2.0`.
    #[settings(default = 2.0, gt = 0, allow_inf_nan = false)]
    pub gmaps_scraper_poll_seconds: f64,
    /// `GMAPS_SCRAPER_WAIT_SECONDS`: longest wait for a job, finite and
    /// above zero. Default: `600.0`.
    #[settings(default = 600.0, gt = 0, allow_inf_nan = false)]
    pub gmaps_scraper_wait_seconds: f64,
    /// `GMAPS_SCRAPER_MAX_TIME_SECONDS`: the job's server-side budget, at
    /// least `180`. Default: `180`.
    #[settings(default = 180, ge = 180)]
    pub gmaps_scraper_max_time_seconds: i64,
}

impl GmapsScraperSettings {
    /// Refuse an enabled scraper without a sidecar URL.
    fn url_missing_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.gmaps_scraper_enabled && strip(&self.gmaps_scraper_url).is_empty() {
            violations
                .push("GMAPS_SCRAPER_URL: empty while GMAPS_SCRAPER_ENABLED is true".to_owned());
        }
        violations
    }

    /// List `"gmaps_scraper"` when `GMAPS_SCRAPER_ENABLED` is off.
    fn gmaps_scraper_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.gmaps_scraper_enabled {
            disabled.push("gmaps_scraper".to_owned());
        }
        disabled
    }

    /// The HTTP client's options.
    #[must_use]
    pub fn gmaps_scraper_http_kwargs(&self) -> GmapsScraperHttpKwargs {
        GmapsScraperHttpKwargs {
            base_url: self.gmaps_scraper_url.clone(),
            timeout: self.gmaps_scraper_timeout,
        }
    }
}
