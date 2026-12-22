//! JSON Schema of a schema struct, as Pydantic's `model_json_schema()`
//! writes it.
//!
//! What a model is asked to follow in a structured reply, and what a tool
//! declares as its arguments. Same keys, same order (sorted, property names
//! aside) and same `$defs` as Pydantic, compared with it in
//! `tests/genai_contract.rs`.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::FromInput;

/// One model or enum under `$defs`.
#[derive(Debug, Default)]
struct Definition {
    type_name: &'static str,
    schema: Map<String, Value>,
    references: usize,
}

/// Collects the `$defs` while the schema of a type is built: the argument
/// of [`FromInput::json_schema`].
#[derive(Debug, Default)]
pub struct JsonSchemaGenerator {
    definitions: BTreeMap<String, Definition>,
}

const REF_PREFIX: &str = "#/$defs/";

impl JsonSchemaGenerator {
    /// A `$ref` to the definition of `T`, called `name`. `build` writes the
    /// definition the first time the type is met, so a type may refer to
    /// itself.
    ///
    /// Two types with the same name get `Name` and `Name__2`, where Pydantic
    /// spells the module path of both.
    pub fn definition<T: ?Sized>(
        &mut self,
        name: &str,
        build: impl FnOnce(&mut Self) -> Map<String, Value>,
    ) -> Map<String, Value> {
        let type_name: &'static str = std::any::type_name::<T>();
        let mut key: String = name.to_owned();
        let mut suffix: usize = 1;
        while self
            .definitions
            .get(&key)
            .is_some_and(|definition| definition.type_name != type_name)
        {
            suffix += 1;
            key = format!("{name}__{suffix}");
        }
        if !self.definitions.contains_key(&key) {
            self.definitions.insert(
                key.clone(),
                Definition {
                    type_name,
                    ..Definition::default()
                },
            );
            let schema: Map<String, Value> = build(self);
            if let Some(definition) = self.definitions.get_mut(&key) {
                definition.schema = schema;
            }
        }
        if let Some(definition) = self.definitions.get_mut(&key) {
            definition.references += 1;
        }
        object([("$ref", Value::from(format!("{REF_PREFIX}{key}")))])
    }

    /// A `$ref` to a string enum with these `values`: what a hand-written
    /// [`FromInput`] of an enum returns from
    /// [`json_schema`](FromInput::json_schema).
    pub fn string_enum<T: ?Sized>(&mut self, name: &str, values: &[&str]) -> Map<String, Value> {
        self.definition::<T>(name, |_| {
            object([
                ("enum", json!(values)),
                ("title", Value::from(name)),
                ("type", Value::from("string")),
            ])
        })
    }

    /// The document of `T`: its definition at the root, unless it refers to
    /// itself, and the others under `$defs`.
    pub(super) fn document<T: FromInput>() -> Value {
        let mut generator: Self = Self::default();
        let mut root: Map<String, Value> = T::json_schema(&mut generator);
        let own: Option<String> = root
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| reference.strip_prefix(REF_PREFIX))
            .map(str::to_owned);
        if let Some(own) = own
            && generator
                .definitions
                .get(&own)
                .is_some_and(|definition| definition.references == 1)
            && let Some(definition) = generator.definitions.remove(&own)
        {
            root = definition.schema;
        }
        if !generator.definitions.is_empty() {
            let definitions: Map<String, Value> = generator
                .definitions
                .into_iter()
                .map(|(name, definition)| (name, Value::Object(definition.schema)))
                .collect();
            root.insert("$defs".to_owned(), Value::Object(definitions));
        }
        sorted(Value::Object(root), "")
    }
}

/// Pydantic's `_sort_recursive`: keys sorted, but for the names under
/// `properties` and the content of `default`.
fn sorted(value: Value, parent: &str) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(String, Value)> = object.into_iter().collect();
            if !matches!(parent, "properties" | "default") {
                entries.sort_by(|left, right| left.0.cmp(&right.0));
            }
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, item)| {
                        let item: Value = sorted(item, &key);
                        (key, item)
                    })
                    .collect(),
            )
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|item| sorted(item, parent)).collect())
        }
        other => other,
    }
}

/// An object with these entries.
pub(crate) fn object<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `{"type": name}`.
pub(super) fn typed(name: &str) -> Map<String, Value> {
    object([("type", Value::from(name))])
}

/// `{"format": format, "type": "string"}`.
pub(super) fn formatted(format: &str) -> Map<String, Value> {
    object([
        ("format", Value::from(format)),
        ("type", Value::from("string")),
    ])
}

/// What [`derive(Schema)`](macro@crate::Schema) knows of a field besides
/// its type.
#[derive(Debug, Default)]
pub struct FieldJsonSchema {
    /// The field name.
    pub name: &'static str,
    /// `#[schema(title = "...")]`.
    pub title: Option<&'static str>,
    /// `#[schema(description = "...")]`.
    pub description: Option<&'static str>,
    /// The value of an absent field, when it has one to show.
    pub default: Option<Value>,
    /// The bounds, by JSON Schema keyword; `minLength` and `maxLength`
    /// become `minItems` and `maxItems` on a list.
    pub constraints: Vec<(&'static str, Value)>,
}

/// Pydantic's title of a field: `total_cents` is `Total Cents`.
fn humanized(name: &str) -> String {
    let mut title: String = String::with_capacity(name.len());
    let mut after_letter: bool = false;
    for character in name.chars() {
        if character == '_' {
            title.push(' ');
        } else if after_letter {
            title.extend(character.to_lowercase());
        } else {
            title.extend(character.to_uppercase());
        }
        after_letter = character.is_alphabetic();
    }
    title.trim().to_owned()
}

/// The schema a constraint or a title is about: the first branch of an
/// optional, or the schema itself.
fn inner(schema: &mut Map<String, Value>) -> &mut Map<String, Value> {
    if schema
        .get("anyOf")
        .and_then(|branches| branches.get(0))
        .is_some_and(Value::is_object)
    {
        let Some(branch) = schema
            .get_mut("anyOf")
            .and_then(|branches| branches.get_mut(0))
            .and_then(Value::as_object_mut)
        else {
            unreachable!("checked just above");
        };
        return inner(branch);
    }
    schema
}

/// The schema of one field of type `T`.
#[must_use]
pub fn field_json_schema<T: FromInput>(
    generator: &mut JsonSchemaGenerator,
    field: FieldJsonSchema,
) -> Value {
    let mut schema: Map<String, Value> = T::json_schema(generator);
    let constrained: &mut Map<String, Value> = inner(&mut schema);
    let is_list: bool = constrained.get("type").is_some_and(|kind| kind == "array");
    for (keyword, bound) in field.constraints {
        let keyword: &str = match keyword {
            "minLength" if is_list => "minItems",
            "maxLength" if is_list => "maxItems",
            other => other,
        };
        constrained.insert(keyword.to_owned(), bound);
    }
    let is_reference: bool = constrained.contains_key("$ref");
    if let Some(title) = field.title {
        schema.insert("title".to_owned(), Value::from(title));
    } else if !is_reference {
        schema.insert("title".to_owned(), Value::from(humanized(field.name)));
    }
    if let Some(description) = field.description {
        schema.insert("description".to_owned(), Value::from(description));
    }
    if let Some(default) = field.default {
        schema.insert("default".to_owned(), default);
    }
    Value::Object(schema)
}

/// The schema of a struct, as a definition other schemas refer to.
#[must_use]
pub fn model_schema<T: FromInput>(
    generator: &mut JsonSchemaGenerator,
    name: &str,
    description: &str,
    required: &[&str],
    properties: impl FnOnce(&mut JsonSchemaGenerator) -> Vec<(&'static str, Value)>,
) -> Map<String, Value> {
    generator.definition::<T>(name, |generator| {
        let properties: Map<String, Value> = properties(generator)
            .into_iter()
            .map(|(name, schema)| (name.to_owned(), schema))
            .collect();
        let mut schema: Map<String, Value> = object([
            ("properties", Value::Object(properties)),
            ("title", Value::from(name)),
            ("type", Value::from("object")),
        ]);
        if !description.is_empty() {
            schema.insert("description".to_owned(), Value::from(description));
        }
        if !required.is_empty() {
            schema.insert("required".to_owned(), json!(required));
        }
        schema
    })
}
