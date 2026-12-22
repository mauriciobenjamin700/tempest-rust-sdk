//! Check that every documented schema field documents itself: the port of
//! `tempest_fastapi_sdk.testing.schemas`.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value};
use utoipa::openapi::OpenApi;

/// What a field holding a plain value must declare.
///
/// Python also asks for a `title`, which `#[derive(ToSchema)]` has no
/// attribute for on a field.
pub const LEAF_METADATA: [&str; 2] = ["description", "examples"];

/// What a field holding another schema, or an enum listed by the document,
/// must declare: its examples are the ones of that schema.
pub const NESTED_METADATA: [&str; 1] = ["description"];

/// One field that is missing part of its documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaMetadataFinding {
    /// The component of the OpenAPI document that declares the field.
    pub schema: String,
    /// The field, under its name in the JSON.
    pub field: String,
    /// What it lacks, in [`LEAF_METADATA`] order.
    pub missing: Vec<&'static str>,
}

impl SchemaMetadataFinding {
    /// The finding on one line: `Schema.field: missing a, b`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "{}.{}: missing {}",
            self.schema,
            self.field,
            self.missing.join(", ")
        )
    }
}

impl fmt::Display for SchemaMetadataFinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.render())
    }
}

/// The schemas `node` is composed of (`allOf`, `oneOf`, `anyOf`).
fn parts(node: &Value) -> impl Iterator<Item = &Value> {
    ["allOf", "oneOf", "anyOf"]
        .into_iter()
        .filter_map(|key| node.get(key)?.as_array())
        .flatten()
}

/// The properties a component declares itself, those of a flattened base
/// (a `$ref`) left out: the base is a component of its own.
fn own_properties<'a>(node: &'a Value, found: &mut Vec<(&'a String, &'a Value)>) {
    if let Some(properties) = node.get("properties").and_then(Value::as_object) {
        found.extend(properties);
    }
    for part in parts(node) {
        own_properties(part, found);
    }
}

/// Whether `node` points to a component or holds an inline object.
fn holds_schema(node: &Value) -> bool {
    match node {
        Value::Object(object) => {
            object.contains_key("$ref")
                || object.contains_key("properties")
                || object
                    .iter()
                    .filter(|(key, _)| !matches!(key.as_str(), "examples" | "example" | "default"))
                    .any(|(_, value)| holds_schema(value))
        }
        Value::Array(items) => items.iter().any(holds_schema),
        _ => false,
    }
}

/// Whether `node`, or a part of its composition, has a text that is not
/// blank under `description`. `utoipa` writes the one of an
/// `Option<Schema>` inside its `oneOf`.
fn described(node: &Value) -> bool {
    node.get("description")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
        || parts(node).any(described)
}

/// Whether `node` has an example. `utoipa` writes the ones of a list on its
/// `items`.
fn exemplified(node: &Value) -> bool {
    let listed: bool = node
        .get("examples")
        .and_then(Value::as_array)
        .is_some_and(|examples| !examples.is_empty());
    listed || node.get("example").is_some() || node.get("items").is_some_and(exemplified)
}

fn missing_metadata(field: &Value) -> Vec<&'static str> {
    let required: &[&'static str] = if holds_schema(field) {
        &NESTED_METADATA
    } else {
        &LEAF_METADATA
    };
    required
        .iter()
        .copied()
        .filter(|name| match *name {
            "description" => !described(field),
            _ => !exemplified(field),
        })
        .collect()
}

/// Check every field of every schema registered in `document`.
///
/// One finding per undocumented field, sorted by schema and field; empty
/// when every field is documented. A field that comes from a
/// `#[serde(flatten)]` base is reported once, on the base.
///
/// Python walks the classes a module exports, which Rust cannot list. The
/// document is what a client reads, so a schema missing from its components
/// is not checked.
#[must_use]
pub fn schema_metadata_findings(document: &OpenApi) -> Vec<SchemaMetadataFinding> {
    let document: Value = serde_json::to_value(document).unwrap_or_default();
    let empty: Map<String, Value> = Map::new();
    let schemas: &Map<String, Value> = document
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut findings: BTreeMap<(&String, &String), Vec<&'static str>> = BTreeMap::new();
    for (schema, node) in schemas {
        let mut properties: Vec<(&String, &Value)> = Vec::new();
        own_properties(node, &mut properties);
        for (field, value) in properties {
            let missing: Vec<&'static str> = missing_metadata(value);
            if !missing.is_empty() {
                findings.insert((schema, field), missing);
            }
        }
    }
    findings
        .into_iter()
        .map(|((schema, field), missing)| SchemaMetadataFinding {
            schema: schema.clone(),
            field: field.clone(),
            missing,
        })
        .collect()
}

/// Fail when a schema field of `document` is missing its documentation.
///
/// ```
/// use tempest_rust_sdk::testing::assert_schema_metadata;
/// use utoipa::{OpenApi, ToSchema};
///
/// #[derive(ToSchema)]
/// struct ProductResponseSchema {
///     /// Name shown in the catalog.
///     #[schema(examples("Coffee"))]
///     name: String,
/// }
///
/// #[derive(OpenApi)]
/// #[openapi(components(schemas(ProductResponseSchema)))]
/// struct ApiDoc;
///
/// assert_schema_metadata(&ApiDoc::openapi());
/// ```
///
/// # Panics
///
/// When there is a finding, listing one line per undocumented field.
#[track_caller]
pub fn assert_schema_metadata(document: &OpenApi) {
    let findings: Vec<SchemaMetadataFinding> = schema_metadata_findings(document);
    let lines: Vec<String> = findings
        .iter()
        .map(|finding| format!("  {}", finding.render()))
        .collect();
    assert!(
        findings.is_empty(),
        "{} schema field(s) without description/examples in the OpenAPI document:\n{}",
        findings.len(),
        lines.join("\n")
    );
}
