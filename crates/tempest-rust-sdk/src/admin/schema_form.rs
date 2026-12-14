//! Forms generated from a [`Schema`](crate::schemas::Schema) instead of the
//! columns: the input of a custom action declared with a schema. The port
//! of `schema_form_fields` and `parse_schema_submission` from
//! `tempest_fastapi_sdk.admin.forms`.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::display::humanize_field;
use super::forms::{FormField, FormValues, truthy};
use crate::exceptions::AppError;
use crate::schemas::input::{InputKind, Schema, SchemaField};
use crate::{Loc, ValidateError};

/// The `(widget, step, options)` of a field kind: Python's
/// `_schema_widget`.
fn widget(kind: &InputKind) -> (&'static str, Option<&'static str>, Vec<(String, String)>) {
    match kind {
        InputKind::Boolean => ("checkbox", None, Vec::new()),
        InputKind::Secret => ("password", None, Vec::new()),
        InputKind::Choice(options) => ("select", None, options.clone()),
        InputKind::Integer => ("number", Some("1"), Vec::new()),
        InputKind::Number => ("number", Some("any"), Vec::new()),
        InputKind::DateTime => ("datetime", None, Vec::new()),
        InputKind::Date => ("date", None, Vec::new()),
        InputKind::Time => ("time", None, Vec::new()),
        InputKind::Text => ("text", None, Vec::new()),
    }
}

/// The controls of a schema form, in field order: Python's
/// `schema_form_fields`.
///
/// The title (or the name, humanized) is the label, the kind picks the
/// widget and a field without a default is required. A field named in
/// `autocomplete` is the foreign-key search box. `submitted` keeps what was
/// typed on a re-render; without it the defaults pre-fill. A password is
/// never echoed back.
#[must_use]
pub fn schema_form_fields(
    fields: &[SchemaField],
    autocomplete: &[String],
    submitted: Option<&FormValues>,
    errors: &IndexMap<String, String>,
) -> Vec<FormField> {
    fields
        .iter()
        .map(|field| {
            let (mut name, step, options) = widget(&field.kind);
            if autocomplete.iter().any(|known| known == field.name) {
                name = "autocomplete";
            }
            let (mut value, checked): (String, bool) = if let Some(form) = submitted {
                let raw: Option<&String> = form.get(field.name);
                (
                    raw.cloned().unwrap_or_default(),
                    name == "checkbox" && truthy(raw),
                )
            } else {
                let default: Option<&String> = field.default.as_ref().filter(|_| !field.required);
                (
                    default.cloned().unwrap_or_default(),
                    name == "checkbox" && default.is_some_and(|text| text == "True"),
                )
            };
            if name == "password" {
                value.clear();
            }
            FormField {
                name: field.name.to_owned(),
                label: field
                    .title
                    .map_or_else(|| humanize_field(field.name), str::to_owned),
                widget: name,
                value,
                required: field.required && name != "checkbox",
                checked,
                step,
                options,
                error: errors.get(field.name).cloned(),
                autocomplete_url: None,
                display_label: String::new(),
                selected: Vec::new(),
                timezone: None,
                accept: None,
            }
        })
        .collect()
}

/// Validate a submission against `S`: Python's `parse_schema_submission`.
///
/// An empty box on an optional field is left out, so its default applies;
/// an unticked checkbox is `false`. Every other value goes to
/// [`Schema::model_validate`] as the string the browser sent. `Ok(Err)`
/// maps each field to the first message about it (`__all__` for one about
/// the whole schema).
///
/// # Errors
///
/// The application error a validator of `S` raised.
pub fn parse_schema_submission<S: Schema>(
    fields: &[SchemaField],
    form: &FormValues,
) -> Result<Result<S, IndexMap<String, String>>, AppError> {
    let mut data: Map<String, Value> = Map::new();
    for field in fields {
        let raw: Option<&String> = form.get(field.name);
        if field.kind == InputKind::Boolean {
            data.insert(field.name.to_owned(), Value::Bool(truthy(raw)));
            continue;
        }
        match raw {
            None => {}
            Some(raw) if raw.is_empty() && !field.required => {}
            Some(raw) => {
                data.insert(field.name.to_owned(), Value::from(raw.as_str()));
            }
        }
    }
    match S::model_validate(&Value::Object(data)) {
        Ok(parsed) => Ok(Ok(parsed)),
        Err(ValidateError::App(error)) => Err(*error),
        Err(ValidateError::Fields(items)) => {
            let mut errors: IndexMap<String, String> = IndexMap::new();
            for item in items {
                let key: String = match item.loc.first() {
                    Some(Loc::Key(key)) => key.clone(),
                    Some(Loc::Index(index)) => index.to_string(),
                    None => "__all__".to_owned(),
                };
                errors.entry(key).or_insert(item.msg);
            }
            Ok(Err(errors))
        }
    }
}
