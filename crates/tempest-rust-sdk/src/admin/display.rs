//! How a value reads in the panel: the port of
//! `tempest_fastapi_sdk.admin.display`.

use serde_json::Value as Json;
use uuid::Uuid;

use super::i18n::admin_text;
use super::value::{AdminValue, time_isoformat};
use crate::python::{isoformat, repr_float, repr_value};

/// Characters of a UUID kept in a cell; the whole value is in the tooltip.
pub const UUID_PREFIX_LENGTH: usize = 8;

/// Words a label prints in upper case (`ip_address` reads `IP address`).
pub const ACRONYMS: [&str; 11] = [
    "api", "cpf", "cnpj", "id", "ip", "json", "mfa", "sku", "sql", "url", "uuid",
];

/// What a cell holds and how the template styles it: Python's
/// `CellView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellView {
    /// `none`, `bool`, `enum`, `uuid`, `datetime`, `number` or `text`.
    pub kind: &'static str,
    /// The text shown.
    pub text: String,
    /// The tooltip: the full UUID or the ISO timestamp.
    pub title: Option<String>,
    /// `yes` or `no` for a boolean badge.
    pub state: Option<&'static str>,
    /// The offset label after a timestamp (`UTC`, `-03:00`).
    pub suffix: Option<String>,
}

impl CellView {
    fn plain(kind: &'static str, text: String) -> Self {
        Self {
            kind,
            text,
            title: None,
            state: None,
            suffix: None,
        }
    }
}

/// A column name as a label: Python's `humanize_field`.
///
/// Drops a trailing `_id`, upper-cases the [`ACRONYMS`] and capitalizes
/// the first word.
///
/// ```
/// use tempest_rust_sdk::admin::humanize_field;
///
/// assert_eq!(humanize_field("ip_address"), "IP address");
/// assert_eq!(humanize_field("company_id"), "Company");
/// assert_eq!(humanize_field("sku"), "SKU");
/// ```
#[must_use]
pub fn humanize_field(name: &str) -> String {
    let mut key: String = name.trim_matches('_').to_lowercase();
    if key.ends_with("_id") && key != "_id" {
        key.truncate(key.len() - 3);
    }
    let mut shown: Vec<String> = key
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            if ACRONYMS.contains(&word) {
                word.to_uppercase()
            } else {
                word.to_owned()
            }
        })
        .collect();
    let Some(first) = shown.first_mut() else {
        return name.to_owned();
    };
    let is_upper: bool =
        first.chars().any(char::is_alphabetic) && !first.chars().any(char::is_lowercase);
    if !is_upper {
        let mut characters = first.chars();
        *first = characters.next().map_or_else(String::new, |head| {
            head.to_uppercase()
                .chain(characters.flat_map(char::to_lowercase))
                .collect()
        });
    }
    shown.join(" ")
}

/// A number as a cell prints it: Python's `format_number`. A whole float
/// drops `.0`; any other keeps at most two decimals, trailing zeros cut.
///
/// ```
/// use tempest_rust_sdk::admin::format_number;
///
/// assert_eq!(format_number(10.0), "10");
/// assert_eq!(format_number(9.5), "9.5");
/// assert_eq!(format_number(1.005), "1");
/// ```
#[must_use]
pub fn format_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        return format!("{value:.0}");
    }
    if !value.is_finite() {
        return repr_float(value);
    }
    let fixed: String = format!("{value:.2}");
    fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The text an identity shows in a heading: the first
/// [`UUID_PREFIX_LENGTH`] characters of a UUID, anything else whole.
/// Python's `short_identity`.
#[must_use]
pub fn short_identity(identity: &str) -> String {
    if Uuid::parse_str(identity).is_ok() {
        identity.chars().take(UUID_PREFIX_LENGTH).collect()
    } else {
        identity.to_owned()
    }
}

fn number_cell(value: &serde_json::Number) -> CellView {
    let text: String = value.as_i64().map_or_else(
        || {
            value.as_u64().map_or_else(
                || format_number(value.as_f64().unwrap_or(f64::NAN)),
                |big| big.to_string(),
            )
        },
        |integer| integer.to_string(),
    );
    CellView::plain("number", text)
}

fn bool_cell(value: bool, locale: &str) -> CellView {
    CellView {
        state: Some(if value { "yes" } else { "no" }),
        ..CellView::plain(
            "bool",
            admin_text(locale, if value { "common.yes" } else { "common.no" }, &[]),
        )
    }
}

/// How a value renders in a list or detail cell: Python's `cell_view`.
#[must_use]
pub fn cell_view(value: &AdminValue, locale: &str) -> CellView {
    match value {
        AdminValue::None | AdminValue::Json(Json::Null) => CellView::plain("none", "—".to_owned()),
        AdminValue::Bool(flag) | AdminValue::Json(Json::Bool(flag)) => bool_cell(*flag, locale),
        AdminValue::DateTime(instant) => CellView {
            title: Some(isoformat(instant)),
            suffix: Some("UTC".to_owned()),
            ..CellView::plain("datetime", instant.format("%Y-%m-%d %H:%M").to_string())
        },
        AdminValue::Date(day) => CellView::plain("datetime", day.format("%Y-%m-%d").to_string()),
        AdminValue::Time(time) => CellView::plain("datetime", time_isoformat(*time)),
        AdminValue::Uuid(id) => {
            let full: String = id.hyphenated().to_string();
            CellView {
                title: Some(full.clone()),
                ..CellView::plain("uuid", full[..UUID_PREFIX_LENGTH].to_owned())
            }
        }
        AdminValue::Int(number) => CellView::plain("number", number.to_string()),
        AdminValue::Float(number) => CellView::plain("number", format_number(*number)),
        AdminValue::Json(Json::Number(number)) => number_cell(number),
        AdminValue::Json(Json::String(text)) | AdminValue::Text(text) => {
            CellView::plain("text", text.clone())
        }
        AdminValue::Json(other) => CellView::plain("text", repr_value(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::{humanize_field, short_identity};

    #[test]
    fn labels_follow_python() {
        assert_eq!(humanize_field("_id"), "ID");
        assert_eq!(humanize_field("__"), "__");
        assert_eq!(humanize_field("totp_last_step"), "Totp last step");
        assert_eq!(humanize_field("api_key"), "API key");
    }

    #[test]
    fn a_non_uuid_identity_is_kept_whole() {
        assert_eq!(short_identity("not-a-uuid"), "not-a-uuid");
    }
}
