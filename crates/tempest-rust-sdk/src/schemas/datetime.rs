//! UTC datetimes serialized exactly as Pydantic does.

use chrono::{DateTime, NaiveDate, NaiveDateTime, Timelike, Utc};

/// Format a UTC datetime as Pydantic does.
///
/// `2024-01-01T12:00:00Z` without a fraction, and six fraction digits
/// whenever there is one (`2024-01-01T12:00:00.123000Z`). Precision stops at
/// the microsecond, like Python's `datetime`.
#[must_use]
pub fn format_utc(value: &DateTime<Utc>) -> String {
    let micros: u32 = value.nanosecond() % 1_000_000_000 / 1_000;
    let base: String = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    if micros == 0 {
        format!("{base}Z")
    } else {
        format!("{base}.{micros:06}Z")
    }
}

/// Parse a datetime as Pydantic accepts it and convert it to UTC.
///
/// Accepts RFC 3339 with `Z` or an offset, `T` or a space as separator, and
/// a naive datetime or a bare date, both read as UTC (Python's `to_utc`).
#[must_use]
pub fn parse_utc(value: &str) -> Option<DateTime<Utc>> {
    let value: &str = value.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z"] {
        if let Ok(parsed) = DateTime::parse_from_str(value, format) {
            return Some(parsed.with_timezone(&Utc));
        }
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(value, format) {
            return Some(parsed.and_utc());
        }
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|naive| naive.and_utc())
}

/// Serde helpers for a `DateTime<Utc>` field, Pydantic format in and out.
///
/// ```
/// use chrono::{DateTime, Utc};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Event {
///     #[serde(with = "tempest_rust_sdk::schemas::utc_datetime")]
///     at: DateTime<Utc>,
/// }
///
/// let event: Event = serde_json::from_str(r#"{"at": "2024-01-01T09:00:00.5-03:00"}"#).unwrap();
/// assert_eq!(serde_json::to_string(&event).unwrap(), r#"{"at":"2024-01-01T12:00:00.500000Z"}"#);
/// ```
pub mod utc_datetime {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    use super::{format_utc, parse_utc};

    /// Serialize in the Pydantic format.
    ///
    /// # Errors
    ///
    /// Only the serializer's own errors.
    pub fn serialize<S: Serializer>(
        value: &DateTime<Utc>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format_utc(value))
    }

    /// Deserialize any format [`parse_utc`] accepts.
    ///
    /// # Errors
    ///
    /// Fails when the input is not a string or not a datetime.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let raw: String = String::deserialize(deserializer)?;
        parse_utc(&raw).ok_or_else(|| D::Error::custom(format!("invalid datetime: {raw}")))
    }

    /// The same helpers for an `Option<DateTime<Utc>>` field.
    pub mod option {
        use chrono::{DateTime, Utc};
        use serde::{Deserialize, Deserializer, Serializer, de::Error};

        use super::{format_utc, parse_utc};

        /// Serialize `None` as `null`, `Some` in the Pydantic format.
        ///
        /// # Errors
        ///
        /// Only the serializer's own errors.
        #[allow(clippy::ref_option)]
        pub fn serialize<S: Serializer>(
            value: &Option<DateTime<Utc>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(value) => serializer.serialize_str(&format_utc(value)),
                None => serializer.serialize_none(),
            }
        }

        /// Deserialize `null` as `None`, a string as [`parse_utc`] does.
        ///
        /// # Errors
        ///
        /// Fails when the input is neither `null` nor a datetime string.
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<DateTime<Utc>>, D::Error> {
            Option::<String>::deserialize(deserializer)?
                .map(|raw| {
                    parse_utc(&raw)
                        .ok_or_else(|| D::Error::custom(format!("invalid datetime: {raw}")))
                })
                .transpose()
        }
    }
}
