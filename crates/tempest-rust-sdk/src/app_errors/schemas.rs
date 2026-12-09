//! Bodies and filters of client error reports: the port of
//! `tempest_fastapi_sdk.app_errors.schemas`.
//!
//! [`AppErrorReportSchema`] is what the client may send;
//! [`AppErrorCreateSchema`] adds the `user_id` the **server** resolves from
//! the token. Keeping them apart is what stops a client from attributing
//! its error to somebody else's account.

use std::fmt;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::core::AppErrorSeverityEnum;
use crate::schemas::input::{FromInput, InputErrors, enum_member};
use crate::schemas::{Loc, utc_datetime};

/// The client platform an error was reported from.
///
/// A closed set on purpose: an error that only shows up on iOS is not the
/// same bug as one that only shows up on Android, and filtering the
/// listing by platform is why the column exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppPlatformEnum {
    /// `ios`: the iOS application.
    Ios,
    /// `android`: the Android application.
    Android,
    /// `web`: a web client.
    Web,
    /// `unknown`: the client did not state a platform. The default.
    #[default]
    Unknown,
}

impl AppPlatformEnum {
    /// Every member, in declaration order.
    pub const MEMBERS: [Self; 4] = [Self::Ios, Self::Android, Self::Web, Self::Unknown];

    /// The member's value, as Python's `str()` writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Web => "web",
            Self::Unknown => "unknown",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .into_iter()
            .find(|member| member.value() == value)
    }
}

impl fmt::Display for AppPlatformEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

impl FromInput for AppPlatformEnum {
    /// Pydantic's enum validation: the exact value, or an `enum` error
    /// listing every value.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let choices: [(&str, Self); 4] = Self::MEMBERS.map(|member| (member.value(), member));
        enum_member(input, &choices, loc, errors)
    }
}

/// Device data travelling with a report.
///
/// Every field is optional: the app sends whatever it managed to collect
/// at the moment of the failure, and requiring any of them would turn an
/// incomplete collection into a lost report.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::Schema)]
pub struct AppErrorDeviceSchema {
    /// The reporting client's platform. Default `unknown`.
    #[schema(default = AppPlatformEnum::Unknown)]
    pub platform: AppPlatformEnum,
    /// The operating system version.
    pub os_version: Option<String>,
    /// The application version or build.
    pub app_version: Option<String>,
    /// The device model.
    pub device_model: Option<String>,
    /// An anonymous device identifier, grouping reports of one device.
    pub device_id: Option<String>,
}

/// The body a client sends when reporting an error.
///
/// `code` and `message` are the only required fields. Values above the
/// column limit are truncated on the way in, never refused: see
/// `AppErrorService::truncate`. The device fields come first, in the order
/// Pydantic validates the Python subclass.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct AppErrorReportSchema {
    /// The reporting client's platform. Default `unknown`.
    #[schema(default = AppPlatformEnum::Unknown)]
    pub platform: AppPlatformEnum,
    /// The operating system version.
    pub os_version: Option<String>,
    /// The application version or build.
    pub app_version: Option<String>,
    /// The device model.
    pub device_model: Option<String>,
    /// An anonymous device identifier.
    pub device_id: Option<String>,
    /// The error code the app emits.
    #[schema(min_length = 1)]
    pub code: String,
    /// The message or stack trace.
    #[schema(min_length = 1)]
    pub message: String,
    /// How bad the client says it is. Default `error`, so an app that
    /// predates the field keeps working.
    #[schema(default = AppErrorSeverityEnum::Error)]
    pub severity: AppErrorSeverityEnum,
}

/// A report already resolved for persistence.
///
/// Differs from [`AppErrorReportSchema`] by carrying `user_id`, which comes
/// from the token and never from the body: this split is what makes
/// attributing a report to another user impossible rather than merely
/// discouraged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppErrorCreateSchema {
    /// The reporting client's platform.
    pub platform: AppPlatformEnum,
    /// The operating system version.
    pub os_version: Option<String>,
    /// The application version or build.
    pub app_version: Option<String>,
    /// The device model.
    pub device_model: Option<String>,
    /// An anonymous device identifier.
    pub device_id: Option<String>,
    /// The error code.
    pub code: String,
    /// The message or stack trace.
    pub message: String,
    /// How bad the client says it is.
    pub severity: AppErrorSeverityEnum,
    /// The user authenticated at the moment of the error, when there was
    /// one.
    pub user_id: Option<Uuid>,
}

impl AppErrorCreateSchema {
    /// The report the client sent, attributed to `user_id`.
    #[must_use]
    pub fn from_report(report: AppErrorReportSchema, user_id: Option<Uuid>) -> Self {
        Self {
            platform: report.platform,
            os_version: report.os_version,
            app_version: report.app_version,
            device_model: report.device_model,
            device_id: report.device_id,
            code: report.code,
            message: report.message,
            severity: report.severity,
            user_id,
        }
    }
}

/// A persisted report, as the API returns it, in Python's field order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppErrorResponseSchema {
    /// The reporting client's platform.
    pub platform: AppPlatformEnum,
    /// The operating system version.
    pub os_version: Option<String>,
    /// The application version or build.
    pub app_version: Option<String>,
    /// The device model.
    pub device_model: Option<String>,
    /// An anonymous device identifier.
    pub device_id: Option<String>,
    /// The report's primary key.
    pub id: Uuid,
    /// The error code.
    pub code: String,
    /// The message or stack trace, already truncated if it was over the
    /// limit.
    pub message: String,
    /// How bad the client said it was; `None` only for a row written
    /// without it.
    pub severity: Option<AppErrorSeverityEnum>,
    /// The associated user, when there was one.
    pub user_id: Option<Uuid>,
    /// When the report was stored.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
}

/// Filters of the administrative listing, combined with `AND`.
///
/// The cut that resolves most investigations is `code` + `app_version`: it
/// isolates one defect in one build. The dates are **UTC** days, the
/// boundary `created_at` is written in; the range check lives in the
/// router, which answers `422` for an inverted range.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::Schema)]
pub struct AppErrorFilterSchema {
    /// Filters by exact code; empty is no filter.
    pub code: Option<String>,
    /// Filters by platform.
    pub platform: Option<AppPlatformEnum>,
    /// Filters by application version; empty is no filter.
    pub app_version: Option<String>,
    /// Filters by severity.
    pub severity: Option<AppErrorSeverityEnum>,
    /// Filters by one user's reports.
    pub user_id: Option<Uuid>,
    /// Start of the creation range, inclusive, as a UTC day.
    pub start_date: Option<NaiveDate>,
    /// End of the creation range, inclusive, as a UTC day.
    pub end_date: Option<NaiveDate>,
}

impl AppErrorFilterSchema {
    /// The equality filters this schema carries, for
    /// [`BaseRepository`](crate::db::BaseRepository): only the fields that
    /// were set, an empty string counting as unset. The date range is not
    /// here; it is a range, applied separately.
    #[must_use]
    pub fn as_filters(&self) -> Map<String, Value> {
        let mut filters: Map<String, Value> = Map::new();
        if let Some(code) = self.code.as_deref().filter(|code| !code.is_empty()) {
            filters.insert("code".to_owned(), json!(code));
        }
        if let Some(platform) = self.platform {
            filters.insert("platform".to_owned(), json!(platform.value()));
        }
        if let Some(version) = self
            .app_version
            .as_deref()
            .filter(|version| !version.is_empty())
        {
            filters.insert("app_version".to_owned(), json!(version));
        }
        if let Some(severity) = self.severity {
            filters.insert("severity".to_owned(), json!(severity.value()));
        }
        if let Some(user_id) = self.user_id {
            filters.insert("user_id".to_owned(), json!(user_id.to_string()));
        }
        filters
    }
}
