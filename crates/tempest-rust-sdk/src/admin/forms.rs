//! The create and edit forms: which inputs they draw and how a posted
//! form becomes column values. The port of
//! `tempest_fastapi_sdk.admin.forms`.

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use uuid::Uuid;

use super::config::AdminModel;
use super::display::humanize_field;
use super::entity::{AdminColumn, AdminRow, ColumnKind};
use super::i18n::admin_text;
use super::value::AdminValue;
use super::zone::DisplayZone;
use crate::auth::{PasswordPolicy, check_password_policy};
use crate::python::{dumps_indent, parse_float, sort_keys, strip};

/// A posted form, last value of a repeated name winning: Starlette's
/// `FormData` as `form.get` reads it.
pub type FormValues = IndexMap<String, String>;

/// One input of a form: Python's `FormField`.
///
/// It serializes as Python's does for the templates: `value` is the text of
/// the input, or for a `multiselect` the list of [`selected`](Self::selected)
/// values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    /// The input name, the column.
    pub name: String,
    /// The label.
    pub label: String,
    /// `text`, `textarea`, `number`, `checkbox`, `date`, `datetime`,
    /// `time`, `json`, `select`, `autocomplete`, `multiselect`, `password`
    /// or `file`.
    pub widget: &'static str,
    /// The value drawn in the input.
    pub value: String,
    /// Whether the input is required.
    pub required: bool,
    /// Whether a checkbox is ticked.
    pub checked: bool,
    /// The `step` of a number input.
    pub step: Option<&'static str>,
    /// `(value, label)` of a select.
    pub options: Vec<(String, String)>,
    /// The error shown under the input.
    pub error: Option<String>,
    /// HTMX search endpoint backing an `autocomplete` widget; filled by the
    /// router.
    pub autocomplete_url: Option<String>,
    /// Label of the currently selected row in an `autocomplete` widget.
    pub display_label: String,
    /// The values a `multiselect` has selected.
    pub selected: Vec<String>,
    /// The `display_timezone` a `datetime` input is read in, for the hint
    /// under it.
    pub timezone: Option<String>,
    /// The `accept=` of a `file` input: the field's `upload_accept` types,
    /// comma-joined.
    pub accept: Option<String>,
}

impl Serialize for FormField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut state = serializer.serialize_struct("FormField", 13)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("label", &self.label)?;
        state.serialize_field("widget", self.widget)?;
        if self.widget == "multiselect" {
            state.serialize_field("value", &self.selected)?;
        } else {
            state.serialize_field("value", &self.value)?;
        }
        state.serialize_field("required", &self.required)?;
        state.serialize_field("checked", &self.checked)?;
        state.serialize_field("step", &self.step)?;
        state.serialize_field("options", &self.options)?;
        state.serialize_field("error", &self.error)?;
        state.serialize_field("autocomplete_url", &self.autocomplete_url)?;
        state.serialize_field("display_label", &self.display_label)?;
        state.serialize_field("timezone", &self.timezone)?;
        state.serialize_field("accept", &self.accept)?;
        state.end()
    }
}

/// The widget and `step` of a column: Python's `_widget_for`.
fn widget_for(column: &AdminColumn) -> (&'static str, Option<&'static str>) {
    match column.kind {
        ColumnKind::Json => ("json", None),
        ColumnKind::Bool => ("checkbox", None),
        ColumnKind::Int => ("number", Some("1")),
        ColumnKind::Float => ("number", Some("any")),
        ColumnKind::DateTime => ("datetime", None),
        ColumnKind::Date => ("date", None),
        ColumnKind::Time => ("time", None),
        ColumnKind::Text(Some(length)) if length <= 255 => ("text", None),
        ColumnKind::Text(_) => ("textarea", None),
        ColumnKind::Uuid | ColumnKind::Other => ("text", None),
    }
}

/// Python's `_truthy`: anything but `""`, `false`, `off`, `0`, `no`.
pub(crate) fn truthy(raw: Option<&String>) -> bool {
    raw.is_some_and(|raw| {
        !matches!(
            raw.to_lowercase().as_str(),
            "" | "false" | "off" | "0" | "no"
        )
    })
}

/// The value an edit form shows for a stored value, a datetime in the
/// admin's `display_timezone`.
fn instance_value(widget: &str, current: &AdminValue, zone: Option<&DisplayZone>) -> String {
    match (widget, current) {
        (_, AdminValue::None) => String::new(),
        ("datetime", AdminValue::DateTime(instant)) => zone.map_or_else(
            || crate::python::isoformat(instant).chars().take(16).collect(),
            |zone| zone.input_value(*instant),
        ),
        ("time", AdminValue::Time(time)) => time.format("%H:%M").to_string(),
        ("json", AdminValue::Json(document)) => dumps_indent(&sort_keys(document), 2, true),
        (_, other) => other.python_str(),
    }
}

/// Editable foreign-key columns of `admin` as `column -> target_table`:
/// Python's `fk_fields`.
#[must_use]
pub fn fk_fields(admin: &AdminModel) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> = IndexMap::new();
    for name in admin.editable_field_names(false) {
        if let Some(fk) = admin
            .column(&name)
            .and_then(|column| column.foreign_key.as_ref())
        {
            out.insert(name, fk.table.clone());
        }
    }
    out
}

/// Human label of a referenced row: Python's `fk_label`.
///
/// Prefers the target admin's first non-empty visible search field, then
/// `name`, `title`, `email`, or `label` when visible, falling back to `id`.
#[must_use]
pub fn fk_label(admin: &AdminModel, row: &AdminRow) -> String {
    let hidden = admin.hidden_field_names();
    let candidates = admin
        .options
        .search_fields
        .iter()
        .map(String::as_str)
        .chain(["name", "title", "email", "label"]);
    for field in candidates {
        if hidden.contains(field) {
            continue;
        }
        if let Some(value) = row.get(field).filter(|value| value.is_truthy()) {
            return value.python_str();
        }
    }
    row.get("id")
        .map_or_else(String::new, AdminValue::python_str)
}

/// The inputs of a create (`creating`) or edit form: Python's
/// `build_form_fields`.
///
/// A re-drawn form (`submitted`) shows what was posted; an edit form
/// (`instance`) the stored values; a blank create form nothing. Columns in
/// `admin.options.autocomplete_fields` become `autocomplete` widgets; other
/// foreign keys present in `fk_options` become `select` widgets, and so do
/// the columns `choices` lists. `only` keeps just the columns it names, as
/// an edit form passes [`AdminModel::editable_field_names_for`].
#[must_use]
pub fn build_form_fields(
    admin: &AdminModel,
    instance: Option<&AdminRow>,
    submitted: Option<&FormValues>,
    errors: &IndexMap<String, String>,
    fk_options: &IndexMap<String, Vec<(String, String)>>,
    creating: bool,
    only: Option<&[String]>,
) -> Vec<FormField> {
    admin
        .editable_field_names(creating)
        .into_iter()
        .filter(|name| only.is_none_or(|only| only.contains(name)))
        .filter_map(|name| {
            let column: &AdminColumn = admin.column(&name)?;
            let (mut widget, step) = widget_for(column);
            let mut options: Vec<(String, String)> = Vec::new();
            if admin
                .options
                .autocomplete_fields
                .iter()
                .any(|field| field == &name)
            {
                widget = "autocomplete";
            } else if let Some(choices) = fk_options.get(&name) {
                widget = "select";
                options.clone_from(choices);
            } else if let Some(choices) = admin.choices_for(&name) {
                widget = "select";
                options = choices.to_vec();
            }
            let upload: bool = admin.options.upload_fields.contains(&name);
            if upload {
                widget = "file";
            }
            let password: bool = admin.options.password_fields.contains(&name);
            let mut required: bool = !column.is_optional();
            let mut label: String = humanize_field(&name);
            if password {
                widget = "password";
                label = humanize_field(name.strip_prefix("hashed_").unwrap_or(&name));
                required = instance.is_none() && !column.nullable;
            }
            let mut value: String = String::new();
            let mut checked: bool = false;
            if password {
            } else if upload {
                if let Some(current) = instance
                    .and_then(|row| row.get(&name))
                    .filter(|current| current.is_truthy())
                {
                    value = current.python_str();
                    required = false;
                }
            } else if let Some(form) = submitted {
                if widget == "checkbox" {
                    checked = truthy(form.get(&name));
                } else {
                    value = form.get(&name).cloned().unwrap_or_default();
                }
            } else if let Some(row) = instance {
                let current: &AdminValue = row.get(&name).unwrap_or(&AdminValue::None);
                if widget == "checkbox" {
                    checked = current.is_truthy();
                } else {
                    value = instance_value(widget, current, admin.display_zone());
                }
            }
            Some(FormField {
                label,
                widget,
                value,
                required,
                checked,
                step,
                options,
                error: errors.get(&name).cloned(),
                autocomplete_url: None,
                display_label: String::new(),
                selected: Vec::new(),
                timezone: (widget == "datetime")
                    .then(|| admin.options.display_timezone.clone())
                    .flatten(),
                accept: admin
                    .options
                    .upload_accept
                    .get(&name)
                    .filter(|_| upload)
                    .map(|types| types.join(",")),
                name,
            })
        })
        .collect()
}

/// Python's `int(text)`: optional sign, digits with single `_` between.
fn python_int(text: &str) -> Option<i64> {
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let bytes: &[u8] = digits.as_bytes();
    if bytes.is_empty()
        || bytes.first() == Some(&b'_')
        || bytes.last() == Some(&b'_')
        || digits.contains("__")
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || *byte == b'_')
    {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if negative { -value } else { value })
}

/// Python's `datetime.fromisoformat` for the shapes a browser posts:
/// `YYYY-MM-DD[THH:MM[:SS[.ffffff]]][Z|±HH:MM]`. A naive value is
/// wall-clock time in `zone` (Python's `from_display_timezone`), UTC
/// without one; a value with an offset already names its instant.
fn python_datetime(text: &str, zone: Option<&DisplayZone>) -> Option<DateTime<Utc>> {
    let instant = |naive: NaiveDateTime| match zone {
        Some(zone) => zone.instant_of(naive),
        None => Some(naive.and_utc()),
    };
    if let Ok(aware) = DateTime::parse_from_rfc3339(&text.replacen(' ', "T", 1)) {
        return Some(aware.with_timezone(&Utc));
    }
    for format in [
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return instant(naive);
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(instant)
}

/// Python's `date.fromisoformat`: `YYYY-MM-DD` or `YYYYMMDD`.
pub(crate) fn python_date(text: &str) -> Option<NaiveDate> {
    if text.len() == 10 {
        return NaiveDate::parse_from_str(text, "%Y-%m-%d").ok();
    }
    if text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return NaiveDate::parse_from_str(text, "%Y%m%d").ok();
    }
    None
}

/// Python's `time.fromisoformat`: `HH:MM[:SS[.ffffff]]`.
fn python_time(text: &str) -> Option<NaiveTime> {
    ["%H:%M", "%H:%M:%S", "%H:%M:%S%.f"]
        .iter()
        .find_map(|format| NaiveTime::parse_from_str(text, format).ok())
}

/// The typed value of a posted string: Python's `_coerce_scalar`.
fn coerce(kind: ColumnKind, raw: &str, zone: Option<&DisplayZone>) -> Option<AdminValue> {
    match kind {
        ColumnKind::Int => python_int(raw).map(AdminValue::Int),
        ColumnKind::Float => parse_float(raw).map(AdminValue::Float),
        ColumnKind::DateTime => python_datetime(raw, zone).map(AdminValue::DateTime),
        ColumnKind::Date => python_date(raw).map(AdminValue::Date),
        ColumnKind::Time => python_time(raw).map(AdminValue::Time),
        ColumnKind::Uuid => Uuid::parse_str(raw).ok().map(AdminValue::Uuid),
        ColumnKind::Bool | ColumnKind::Json | ColumnKind::Text(_) | ColumnKind::Other => {
            Some(AdminValue::Text(raw.to_owned()))
        }
    }
}

/// The create-form values that copy `row`: Python's `duplicate_values`.
///
/// Every column the create form takes, written the way the edit form
/// shows it, except the ones a copy must not carry: the identity, the
/// `unique` columns, the upload and password fields, the model's secret
/// columns and the audit columns
/// (`created_at`, `updated_at`, `created_by`, `updated_by`), which stay
/// out. A checkbox is `"true"` or `""`.
#[must_use]
pub fn duplicate_values(admin: &AdminModel, row: &AdminRow) -> FormValues {
    let mut skip: Vec<String> = admin
        .entity()
        .columns()
        .iter()
        .filter(|column| column.unique)
        .map(|column| column.name.clone())
        .collect();
    skip.extend(
        admin
            .entity()
            .secret_columns()
            .iter()
            .map(|name| (*name).to_owned()),
    );
    skip.extend(admin.options.upload_fields.iter().cloned());
    skip.extend(admin.options.password_fields.iter().cloned());
    skip.push(admin.options.identity_field.clone());
    skip.extend(
        ["id", "created_at", "updated_at", "created_by", "updated_by"]
            .iter()
            .map(|name| (*name).to_owned()),
    );
    build_form_fields(
        admin,
        Some(row),
        None,
        &IndexMap::new(),
        &IndexMap::new(),
        true,
        None,
    )
    .into_iter()
    .filter(|field| !skip.contains(&field.name))
    .map(|field| {
        let value: String = if field.widget == "checkbox" {
            if field.checked { "true" } else { "" }.to_owned()
        } else {
            field.value
        };
        (field.name, value)
    })
    .collect()
}

/// The plaintext typed into each password field, and the per-field
/// errors: Python's `parse_password_submission`.
///
/// Blank means two things by mode: on create a `NOT NULL` column must be
/// filled, on edit it means *keep the stored hash*. A filled value must
/// pass [`AdminModel::password_policy`]; a violation keeps the policy's
/// own message. The router hashes the values before the write.
#[must_use]
pub fn parse_password_submission(
    admin: &AdminModel,
    form: &FormValues,
    creating: bool,
    locale: &str,
) -> (IndexMap<String, String>, IndexMap<String, String>) {
    let policy: PasswordPolicy = admin.password_policy();
    let mut values: IndexMap<String, String> = IndexMap::new();
    let mut errors: IndexMap<String, String> = IndexMap::new();
    for name in &admin.options.password_fields {
        let Some(column) = admin.column(name) else {
            continue;
        };
        let plain: &str = form.get(name).map_or("", |raw| strip(raw));
        if plain.is_empty() {
            if creating && !column.nullable {
                errors.insert(name.clone(), admin_text(locale, "form.error.required", &[]));
            }
            continue;
        }
        if let Some(violation) = check_password_policy(plain, &policy) {
            errors.insert(name.clone(), violation.message);
            continue;
        }
        values.insert(name.clone(), plain.to_owned());
    }
    (values, errors)
}

/// The column values and the per-field errors of a posted form: Python's
/// `parse_submission`. `only` reads just the columns it names; a value
/// posted for any other is ignored.
#[must_use]
pub fn parse_submission(
    admin: &AdminModel,
    form: &FormValues,
    creating: bool,
    only: Option<&[String]>,
    locale: &str,
) -> (Vec<(String, AdminValue)>, IndexMap<String, String>) {
    let mut data: Vec<(String, AdminValue)> = Vec::new();
    let mut errors: IndexMap<String, String> = IndexMap::new();
    for name in admin.editable_field_names(creating) {
        if only.is_some_and(|only| !only.contains(&name))
            || admin.options.upload_fields.contains(&name)
            || admin.options.password_fields.contains(&name)
        {
            continue;
        }
        let Some(column) = admin.column(&name) else {
            continue;
        };
        let (widget, _) = widget_for(column);
        let label = || vec![("label", humanize_field(&name))];
        if widget == "checkbox" {
            data.push((name.clone(), AdminValue::Bool(truthy(form.get(&name)))));
            continue;
        }
        let raw: &str = form.get(&name).map_or("", |raw| strip(raw));
        if raw.is_empty() {
            if !column.is_optional() {
                errors.insert(name.clone(), admin_text(locale, "form.error.required", &[]));
            } else if column.nullable {
                data.push((name.clone(), AdminValue::None));
            }
            continue;
        }
        if let Some(allowed) = admin.choices_for(&name)
            && !allowed.iter().any(|(value, _)| value == raw)
        {
            errors.insert(
                name.clone(),
                admin_text(locale, "form.error.choice", &label()),
            );
            continue;
        }
        if widget == "json" {
            match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(document) => data.push((name.clone(), AdminValue::Json(document))),
                Err(_) => {
                    errors.insert(
                        name.clone(),
                        admin_text(locale, "form.error.json", &label()),
                    );
                }
            }
            continue;
        }
        match coerce(column.kind, raw, admin.display_zone()) {
            Some(value) => data.push((name.clone(), value)),
            None => {
                errors.insert(
                    name.clone(),
                    admin_text(locale, "form.error.invalid", &label()),
                );
            }
        }
    }
    (data, errors)
}

#[cfg(test)]
mod tests {
    use super::{python_date, python_int};

    #[test]
    fn integers_parse_as_python_int() {
        assert_eq!(python_int("+1_000"), Some(1000));
        assert_eq!(python_int("1.5"), None);
        assert_eq!(python_int("_1"), None);
    }

    #[test]
    fn a_month_thirteen_is_refused() {
        assert_eq!(python_date("2026-13-01"), None);
        assert!(python_date("20260203").is_some());
    }
}
