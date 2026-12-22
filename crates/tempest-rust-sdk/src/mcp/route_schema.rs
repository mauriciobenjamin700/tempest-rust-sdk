//! The schemas of a tool made of a route: `FastMCP`'s
//! `utilities.openapi.schemas`, for `OpenAPI` 3.1.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

/// How many values an inlined schema may have before it keeps its
/// `$defs`: definitions that share definitions grow without bound.
const MAX_INLINED_VALUES: usize = 10_000;

/// How many references one value of the document may go through.
const MAX_REFERENCES: usize = 32;

/// The keywords of `OpenAPI` that are not JSON Schema.
const OPENAPI_KEYWORDS: [&str; 7] = [
    "nullable",
    "discriminator",
    "readOnly",
    "writeOnly",
    "xml",
    "externalDocs",
    "deprecated",
];

/// The keywords whose value is data, never a schema.
const DATA_KEYWORDS: [&str; 5] = ["enum", "const", "default", "example", "examples"];

/// The keywords whose value names schemas.
const NAMED_KEYWORDS: [&str; 4] = [
    "properties",
    "patternProperties",
    "dependentSchemas",
    "$defs",
];

/// Where a value of a call goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Location {
    Path,
    Query,
    Header,
    Cookie,
}

impl Location {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "path" => Some(Self::Path),
            "query" => Some(Self::Query),
            "header" => Some(Self::Header),
            "cookie" => Some(Self::Cookie),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Path => "Path",
            Self::Query => "Query",
            Self::Header => "Header",
            Self::Cookie => "Cookie",
        }
    }
}

/// What an argument of a tool becomes in the request.
#[derive(Debug, Clone)]
pub(super) enum Target {
    Parameter {
        location: Location,
        name: String,
        explode: bool,
        delimiter: char,
    },
    /// A property of the JSON body.
    Property { nullable: bool },
    /// The whole JSON body.
    Body { nullable: bool },
}

/// The arguments of a tool, and where each goes.
pub(super) struct RouteInput {
    pub(super) schema: Map<String, Value>,
    pub(super) targets: IndexMap<String, Target>,
    /// Whether the body is an object that has to be sent even empty.
    pub(super) sends_empty_body: bool,
}

/// What a route answers.
pub(super) struct RouteOutput {
    pub(super) schema: Map<String, Value>,
    /// Whether the answer goes under `result`, not being an object.
    pub(super) wraps: bool,
}

/// The value `value` stands for, its references followed.
pub(super) fn resolve<'a>(document: &'a Value, value: &'a Value) -> &'a Value {
    let mut value: &'a Value = value;
    for _ in 0..MAX_REFERENCES {
        let Some(target) = value
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| reference.strip_prefix('#'))
            .and_then(|pointer| document.pointer(pointer))
        else {
            break;
        };
        value = target;
    }
    value
}

/// One schema of the document as JSON Schema: references to `$defs`,
/// `oneOf` as `anyOf` and nothing that only `OpenAPI` knows. Of an answer,
/// what the server only reads is left out.
fn convert(schema: &Value, of_answer: bool) -> Value {
    let Value::Object(schema) = schema else {
        return schema.clone();
    };
    let hidden: BTreeSet<&str> = schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, property)| of_answer && property["writeOnly"] == Value::Bool(true))
        .map(|(name, _)| name.as_str())
        .collect();
    let mut converted: Map<String, Value> = Map::with_capacity(schema.len());
    for (keyword, value) in schema {
        let keyword: &str = keyword.as_str();
        if OPENAPI_KEYWORDS.contains(&keyword) {
            continue;
        }
        let value: Value = match value {
            Value::String(reference) if keyword == "$ref" => Value::String(
                reference
                    .strip_prefix("#/components/schemas/")
                    .map_or_else(|| reference.clone(), |name| format!("#/$defs/{name}")),
            ),
            Value::Object(named) if NAMED_KEYWORDS.contains(&keyword) => Value::Object(
                named
                    .iter()
                    .filter(|(name, _)| keyword != "properties" || !hidden.contains(name.as_str()))
                    .map(|(name, value)| (name.clone(), convert(value, of_answer)))
                    .collect(),
            ),
            Value::Array(names) if keyword == "required" => Value::Array(
                names
                    .iter()
                    .filter(|name| !name.as_str().is_some_and(|name| hidden.contains(name)))
                    .cloned()
                    .collect(),
            ),
            value if DATA_KEYWORDS.contains(&keyword) => value.clone(),
            Value::Array(schemas) => Value::Array(
                schemas
                    .iter()
                    .map(|schema| convert(schema, of_answer))
                    .collect(),
            ),
            value => convert(value, of_answer),
        };
        let keyword: &str = if keyword == "oneOf" { "anyOf" } else { keyword };
        converted.insert(keyword.to_owned(), value);
    }
    Value::Object(converted)
}

/// The schemas of the document, converted, by name.
pub(super) fn definitions(document: &Value, of_answer: bool) -> Map<String, Value> {
    document
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, schema)| (name.clone(), convert(schema, of_answer)))
        .collect()
}

fn definition_name(reference: &str) -> Option<&str> {
    reference.strip_prefix("#/$defs/")
}

/// `value` with each reference replaced by what it names. `None` when that
/// never ends, grows too much, or names something that is not there.
fn expand<'a>(
    value: &'a Value,
    definitions: &'a Map<String, Value>,
    open: &mut Vec<&'a str>,
    budget: &mut usize,
) -> Option<Value> {
    *budget = budget.checked_sub(1)?;
    match value {
        Value::Array(values) => values
            .iter()
            .map(|value| expand(value, definitions, open, budget))
            .collect::<Option<Vec<Value>>>()
            .map(Value::Array),
        Value::Object(schema) => {
            let mut expanded: Map<String, Value> = Map::new();
            if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
                let name: &str = definition_name(reference)?;
                if open.contains(&name) {
                    return None;
                }
                open.push(name);
                let target: Option<Value> =
                    expand(definitions.get(name)?, definitions, open, budget);
                open.pop();
                match target? {
                    Value::Object(target) => expanded = target,
                    other => return Some(other),
                }
            }
            for (keyword, value) in schema {
                if keyword == "$ref" && value.is_string() {
                    continue;
                }
                let value: Value =
                    if DATA_KEYWORDS.contains(&keyword.as_str()) && !value.is_object() {
                        value.clone()
                    } else {
                        expand(value, definitions, open, budget)?
                    };
                expanded.insert(keyword.clone(), value);
            }
            Some(Value::Object(expanded))
        }
        other => Some(other.clone()),
    }
}

fn referenced<'a>(value: &'a Value, names: &mut Vec<&'a str>) {
    match value {
        Value::Array(values) => values.iter().for_each(|value| referenced(value, names)),
        Value::Object(schema) => {
            if let Some(name) = schema
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(definition_name)
                && !names.contains(&name)
            {
                names.push(name);
            }
            schema.values().for_each(|value| referenced(value, names));
        }
        _ => {}
    }
}

/// `schema` with its references inlined, since some clients do not follow
/// them; when they cannot be, with the definitions it uses under `$defs`.
fn close(schema: Map<String, Value>, definitions: &Map<String, Value>) -> Map<String, Value> {
    let schema: Value = Value::Object(schema);
    let mut budget: usize = MAX_INLINED_VALUES;
    if let Some(Value::Object(expanded)) =
        expand(&schema, definitions, &mut Vec::new(), &mut budget)
    {
        return expanded;
    }
    let mut names: Vec<&str> = Vec::new();
    referenced(&schema, &mut names);
    let mut next: usize = 0;
    while let Some(name) = names.get(next).copied() {
        if let Some(definition) = definitions.get(name) {
            referenced(definition, &mut names);
        }
        next += 1;
    }
    let used: Map<String, Value> = names
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), definitions.get(name)?.clone())))
        .collect();
    let mut schema: Map<String, Value> = match schema {
        Value::Object(schema) => schema,
        _ => Map::new(),
    };
    schema.insert("$defs".to_owned(), Value::Object(used));
    schema
}

/// A schema that carries its own `$defs`, with them inlined when they can
/// be.
pub(super) fn inline_definitions(mut schema: Map<String, Value>) -> Map<String, Value> {
    match schema.shift_remove("$defs") {
        Some(Value::Object(definitions)) => close(schema, &definitions),
        Some(other) => {
            schema.insert("$defs".to_owned(), other);
            schema
        }
        None => schema,
    }
}

/// Whether `null` fits `schema`.
fn admits_null(schema: &Value, definitions: &Map<String, Value>, depth: usize) -> bool {
    let Value::Object(schema) = schema else {
        return schema != &Value::Bool(false);
    };
    if depth == MAX_REFERENCES {
        return false;
    }
    if let Some(name) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(definition_name)
    {
        return definitions
            .get(name)
            .is_some_and(|target| admits_null(target, definitions, depth + 1));
    }
    let list = |keyword: &str| schema.get(keyword).and_then(Value::as_array);
    let by_type: bool = match schema.get("type") {
        None => true,
        Some(Value::Array(types)) => types.iter().any(|kind| kind == "null"),
        Some(kind) => kind == "null",
    };
    by_type
        && list("enum").is_none_or(|values| values.contains(&Value::Null))
        && schema.get("const").is_none_or(Value::is_null)
        && list("anyOf").is_none_or(|schemas| {
            schemas
                .iter()
                .any(|schema| admits_null(schema, definitions, depth + 1))
        })
        && list("allOf").is_none_or(|schemas| {
            schemas
                .iter()
                .all(|schema| admits_null(schema, definitions, depth + 1))
        })
}

/// The properties of an object schema, and which are required.
#[derive(Default)]
struct ObjectShape {
    properties: IndexMap<String, Value>,
    required: Vec<Value>,
}

/// Read `schema` as an object with named properties, through its reference
/// and its `allOf`. `None` when it says anything else.
fn object_shape(
    schema: &Value,
    definitions: &Map<String, Value>,
    depth: usize,
) -> Option<ObjectShape> {
    let schema: &Map<String, Value> = schema.as_object()?;
    if depth == MAX_REFERENCES || schema.contains_key("anyOf") {
        return None;
    }
    if schema.get("type").is_some_and(|kind| kind != "object") {
        return None;
    }
    let mut shape: ObjectShape = ObjectShape::default();
    let referenced: Option<&Value> = match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => Some(definitions.get(definition_name(reference)?)?),
        None => None,
    };
    let members: Option<&Vec<Value>> = schema.get("allOf").and_then(Value::as_array);
    for member in referenced.into_iter().chain(members.into_iter().flatten()) {
        let member: ObjectShape = object_shape(member, definitions, depth + 1)?;
        shape.properties.extend(member.properties);
        shape.required.extend(member.required);
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        shape.properties.extend(properties.clone());
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        shape.required.extend(required.iter().cloned());
    }
    (!shape.properties.is_empty()).then_some(shape)
}

/// The name of the argument that is the whole body.
fn body_name(schema: &Value) -> String {
    if schema.get("$ref").is_some() {
        return "body".to_owned();
    }
    let title: String = schema
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("body")
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    if title.is_empty() || title.starts_with(|first: char| first.is_ascii_digit()) {
        return "body_data".to_owned();
    }
    title
}

struct Parameter<'a> {
    name: &'a str,
    location: Location,
    definition: &'a Value,
}

/// The parameters of an operation, those of its path included.
fn parameters<'a>(
    document: &'a Value,
    item: &'a Map<String, Value>,
    operation: &'a Map<String, Value>,
) -> Vec<Parameter<'a>> {
    let mut found: IndexMap<(&str, Location), &Value> = IndexMap::new();
    for definition in [item, operation]
        .into_iter()
        .filter_map(|owner| owner.get("parameters").and_then(Value::as_array))
        .flatten()
    {
        let definition: &Value = resolve(document, definition);
        if let (Some(name), Some(location)) = (
            definition["name"].as_str(),
            definition["in"].as_str().and_then(Location::parse),
        ) {
            found.insert((name, location), definition);
        }
    }
    found
        .into_iter()
        .map(|((name, location), definition)| Parameter {
            name,
            location,
            definition,
        })
        .collect()
}

fn parameter_schema(parameter: &Parameter<'_>, suffixed: bool) -> Value {
    let definition: &Value = parameter.definition;
    let raw: &Value = definition
        .get("schema")
        .or_else(|| {
            definition
                .get("content")
                .and_then(Value::as_object)
                .and_then(|content| content.values().next())
                .and_then(|media| media.get("schema"))
        })
        .unwrap_or(&Value::Null);
    let mut schema: Map<String, Value> = match convert(raw, false) {
        Value::Object(schema) => schema,
        _ => Map::new(),
    };
    let declared: Option<&str> = schema
        .get("description")
        .or_else(|| definition.get("description"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty());
    let place: Option<String> =
        suffixed.then(|| format!("({} parameter)", parameter.location.label()));
    let description: String = declared
        .into_iter()
        .chain(place.as_deref())
        .collect::<Vec<&str>>()
        .join(" ");
    if !description.is_empty() {
        schema.insert("description".to_owned(), Value::String(description));
    }
    Value::Object(schema)
}

fn parameter_target(parameter: &Parameter<'_>) -> Target {
    let style: Option<&str> = parameter.definition["style"].as_str();
    let is_form: bool = matches!(style, None | Some("form" | "deepObject"));
    Target::Parameter {
        location: parameter.location,
        name: parameter.name.to_owned(),
        explode: parameter.definition["explode"]
            .as_bool()
            .unwrap_or(parameter.location == Location::Query && is_form),
        delimiter: match style {
            Some("spaceDelimited") => ' ',
            Some("pipeDelimited") => '|',
            _ => ',',
        },
    }
}

/// The body of an operation: its schema, converted, and whether it is
/// required. `Err` with the media type when it is not JSON.
fn body_of(
    document: &Value,
    operation: &Map<String, Value>,
) -> Result<Option<(Value, bool, Option<String>)>, String> {
    let Some(body) = operation.get("requestBody") else {
        return Ok(None);
    };
    let body: &Value = resolve(document, body);
    let Some(content) = body["content"].as_object().filter(|all| !all.is_empty()) else {
        return Ok(None);
    };
    let Some((_, media)) = content.iter().find(|(name, _)| is_json(name)) else {
        return Err(content.keys().next().cloned().unwrap_or_default());
    };
    Ok(Some((
        convert(media.get("schema").unwrap_or(&json!({})), false),
        body["required"] == Value::Bool(true),
        body["description"].as_str().map(str::to_owned),
    )))
}

/// Whether `media_type` is JSON, parameters and suffixes included.
pub(super) fn is_json(media_type: &str) -> bool {
    let essence: String = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(essence.as_str(), "application/json" | "text/json") || essence.ends_with("+json")
}

/// The arguments of the tool of an operation. The parameters `hides`
/// answers `true` to are known to neither the model nor the request.
///
/// `Err` with the media type of a body that is not JSON.
pub(super) fn input_of(
    document: &Value,
    item: &Map<String, Value>,
    operation: &Map<String, Value>,
    definitions: &Map<String, Value>,
    hides: impl Fn(Location, &str) -> bool,
) -> Result<RouteInput, String> {
    let parameters: Vec<Parameter<'_>> = parameters(document, item, operation);
    let body: Option<(Value, bool, Option<String>)> = body_of(document, operation)?;
    let shape: Option<ObjectShape> = body
        .as_ref()
        .and_then(|(schema, _, _)| object_shape(schema, definitions, 0));
    let whole: Option<String> = body
        .as_ref()
        .filter(|_| shape.is_none())
        .map(|(schema, _, _)| body_name(schema));
    let collides = |name: &str| -> bool {
        parameters.iter().filter(|other| other.name == name).count() > 1
            || whole.as_deref() == Some(name)
            || shape
                .as_ref()
                .is_some_and(|shape| shape.properties.contains_key(name))
    };

    let mut properties: Map<String, Value> = Map::new();
    let mut required: Vec<Value> = Vec::new();
    let mut targets: IndexMap<String, Target> = IndexMap::new();
    for parameter in &parameters {
        if hides(parameter.location, parameter.name) {
            continue;
        }
        let suffixed: bool = collides(parameter.name);
        let argument: String = if suffixed {
            let location: String = parameter.location.label().to_lowercase();
            format!("{}__{location}", parameter.name)
        } else {
            parameter.name.to_owned()
        };
        if parameter.definition["required"] == Value::Bool(true) {
            required.push(Value::String(argument.clone()));
        }
        properties.insert(argument.clone(), parameter_schema(parameter, suffixed));
        targets.insert(argument, parameter_target(parameter));
    }

    let mut sends_empty_body: bool = false;
    if let Some((mut schema, is_required, description)) = body {
        if let Some(shape) = shape {
            for (name, property) in shape.properties {
                let nullable: bool = admits_null(&property, definitions, 0);
                properties.insert(name.clone(), property);
                targets.insert(name, Target::Property { nullable });
            }
            if is_required {
                sends_empty_body = true;
                for name in shape.required {
                    if !required.contains(&name) {
                        required.push(name);
                    }
                }
            }
        } else if let Some(argument) = whole {
            if let (Some(schema), Some(description)) = (schema.as_object_mut(), description) {
                schema
                    .entry("description")
                    .or_insert_with(|| Value::String(description));
            }
            if is_required {
                required.push(Value::String(argument.clone()));
            }
            let nullable: bool = admits_null(&schema, definitions, 0);
            properties.insert(argument.clone(), schema);
            targets.insert(argument, Target::Body { nullable });
        }
    }

    let mut schema: Map<String, Value> = Map::new();
    schema.insert("type".to_owned(), Value::String("object".to_owned()));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), Value::Array(required));
    Ok(RouteInput {
        schema: close(schema, definitions),
        targets,
        sends_empty_body,
    })
}

/// What an operation answers when it succeeds. `None` when it may answer
/// without a body, or with something that is not JSON.
pub(super) fn output_of(
    document: &Value,
    operation: &Map<String, Value>,
    definitions: &Map<String, Value>,
) -> Option<RouteOutput> {
    let successes: IndexMap<&str, &Map<String, Value>> = operation
        .get("responses")?
        .as_object()?
        .iter()
        .filter(|(status, _)| status.starts_with('2'))
        .map(|(status, response)| {
            resolve(document, response)
                .get("content")
                .and_then(Value::as_object)
                .filter(|content| !content.is_empty())
                .map(|content| (status.as_str(), content))
        })
        .collect::<Option<IndexMap<&str, &Map<String, Value>>>>()?;
    let content: &Map<String, Value> = ["200", "201", "202", "204"]
        .into_iter()
        .find_map(|status| successes.get(status))
        .or_else(|| successes.values().next())?;
    let raw: &Value = content
        .iter()
        .find(|(name, _)| is_json(name))?
        .1
        .get("schema")?;
    let mut schema: Value = convert(raw, true);
    if let Some(target) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(definition_name)
        .and_then(|name| definitions.get(name))
    {
        schema = target.clone();
    }
    let schema: Map<String, Value> = match schema {
        Value::Object(schema) if !schema.is_empty() => schema,
        _ => return None,
    };
    let wraps: bool = schema.get("type").is_none_or(|kind| kind != "object");
    let schema: Map<String, Value> = if wraps {
        let mut wrapped: Map<String, Value> = Map::new();
        wrapped.insert("type".to_owned(), Value::String("object".to_owned()));
        wrapped.insert("properties".to_owned(), json!({ "result": schema }));
        wrapped.insert("required".to_owned(), json!(["result"]));
        wrapped
    } else {
        schema
    };
    Some(RouteOutput {
        schema: close(schema, definitions),
        wraps,
    })
}
