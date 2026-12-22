//! Form encoding for APIs that refuse a JSON body: the port of
//! `tempest_fastapi_sdk.utils.forms`.

use indexmap::IndexMap;
use serde_json::Value;

use crate::python::str_value;

fn flatten(prefix: &str, value: &Value, fields: &mut IndexMap<String, String>) {
    match value {
        Value::Null => {}
        Value::Object(entries) => {
            for (key, item) in entries {
                if prefix.is_empty() {
                    flatten(key, item, fields);
                } else {
                    flatten(&format!("{prefix}[{key}]"), item, fields);
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                flatten(&format!("{prefix}[{index}]"), item, fields);
            }
        }
        Value::Bool(flag) => {
            fields.insert(prefix.to_owned(), flag.to_string());
        }
        scalar => {
            fields.insert(prefix.to_owned(), str_value(scalar));
        }
    }
}

/// Flatten a nested payload into bracket-notation fields, ready for
/// [`RequestBody::Form`](super::RequestBody::Form): Python's `form_encode`.
///
/// A `null` is **dropped**, not sent empty: on these APIs an empty text
/// clears the field. Empty objects and lists have no field to occupy and
/// disappear too.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::http_client::form_encode;
///
/// let fields = form_encode(&json!({"paid": true, "note": null, "items": [{"price": "p_1"}]}));
/// assert_eq!(
///     fields,
///     [
///         ("paid".to_owned(), "true".to_owned()),
///         ("items[0][price]".to_owned(), "p_1".to_owned()),
///     ]
/// );
/// ```
#[must_use]
pub fn form_encode(payload: &Value) -> Vec<(String, String)> {
    let mut fields: IndexMap<String, String> = IndexMap::new();
    flatten("", payload, &mut fields);
    fields.into_iter().collect()
}
