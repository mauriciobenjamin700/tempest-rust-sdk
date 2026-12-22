//! Parse untyped input into a schema the way Pydantic validates it.
//!
//! `serde` stops at the first error and refuses `"12"` for an integer.
//! Pydantic coerces (`"12"` is `12`, `true` is `1`, `" 1 "` is `1`), collects
//! **every** error of a request in field order, and reports the raw input of
//! each. A schema deriving [`Schema`](macro@crate::Schema) is parsed by this
//! module with those rules, so the 422 a client receives is the Python one.

mod choice;
mod constraints;
mod datetime;
mod email;
mod json_schema;
mod scalars;
mod timedelta;

use serde_json::{Map, Value};

use crate::exceptions::AppError;
use crate::schemas::link_headers::unquote_plus;
use crate::schemas::validation::{Loc, ValidateError, ValidationErrorItem};

pub(crate) use choice::enum_member;
pub(crate) use choice::literal;
pub use constraints::{
    Constrained, Length, LengthKind, finite, ge, gt, le, lt, max_length, min_length,
};
#[cfg(feature = "geo")]
pub(crate) use datetime::AwareDatetime;
pub use email::EmailStr;
pub use json_schema::{FieldJsonSchema, JsonSchemaGenerator, field_json_schema, model_schema};
pub(crate) use timedelta::serialize_time_delta;

/// What parsing found wrong so far.
///
/// Field errors accumulate, as Pydantic collects them. An application
/// exception raised by a schema's validator stops the whole parse.
#[derive(Debug, Default)]
pub struct InputErrors {
    items: Vec<ValidationErrorItem>,
    app: Option<Box<AppError>>,
    #[cfg(any(feature = "openpix", feature = "mercado-pago"))]
    fields_set: usize,
}

#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
impl InputErrors {
    /// Whether nothing was recorded.
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.app.is_none()
    }

    /// Append what `other` recorded.
    pub(crate) fn merge(&mut self, other: Self) {
        self.items.extend(other.items);
        if self.app.is_none() {
            self.app = other.app;
        }
    }

    /// Count the fields an object set, pydantic-core's `fields_set_count`:
    /// what a smart union compares its members by.
    pub(crate) const fn count_set(&mut self, fields: usize) {
        self.fields_set += fields;
    }

    /// How many fields the input set so far.
    pub(crate) const fn fields_set(&self) -> usize {
        self.fields_set
    }
}

impl InputErrors {
    /// Record one error item.
    pub fn push(
        &mut self,
        loc: &[Loc],
        error_type: &str,
        msg: impl Into<String>,
        input: &Value,
        ctx: Option<Map<String, Value>>,
    ) {
        self.items.push(ValidationErrorItem {
            error_type: error_type.to_owned(),
            loc: loc.to_vec(),
            msg: msg.into(),
            input: input.clone(),
            ctx,
        });
    }

    /// Record a required field the input does not carry.
    pub fn missing(&mut self, loc: &[Loc], input: &Value) {
        self.push(loc, "missing", "Field required", input, None);
    }

    /// Record the outcome of a [`Validate`](crate::Validate) run on a parsed
    /// schema: field errors get `loc` as prefix, an application error stops
    /// the parse.
    pub fn absorb(&mut self, loc: &[Loc], error: ValidateError) {
        match error {
            ValidateError::Fields(items) => {
                self.items.extend(items.into_iter().map(|mut item| {
                    let mut full: Vec<Loc> = loc.to_vec();
                    full.append(&mut item.loc);
                    item.loc = full;
                    item
                }));
            }
            ValidateError::App(error) => {
                if self.app.is_none() {
                    self.app = Some(error);
                }
            }
        }
    }

    /// Whether an application error already stopped the parse.
    #[must_use]
    pub const fn stopped(&self) -> bool {
        self.app.is_some()
    }

    /// The parse result: the application error first, then the field
    /// errors, then the value.
    ///
    /// # Errors
    ///
    /// [`ValidateError::App`] or [`ValidateError::Fields`].
    pub fn finish<T>(self, value: Option<T>) -> Result<T, ValidateError> {
        if let Some(error) = self.app {
            return Err(ValidateError::App(error));
        }
        match value {
            Some(value) if self.items.is_empty() => Ok(value),
            _ => Err(ValidateError::Fields(self.items)),
        }
    }
}

/// A type parsed from untyped input with Pydantic's lax rules.
pub trait FromInput: Sized {
    /// Whether the type takes every value of a repeated query parameter.
    const IS_SEQUENCE: bool = false;

    /// Parse `input`, recording errors at `loc`. `None` when it failed.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self>;

    /// The value of an absent field, or `None` when the field is required.
    #[must_use]
    fn when_missing() -> Option<Self> {
        None
    }

    /// The control a form draws for the type: Python's `_schema_widget`
    /// reading the annotation. A plain text box unless the type says
    /// otherwise; a string `Enum` returns [`InputKind::Choice`].
    #[must_use]
    fn input_kind() -> InputKind {
        InputKind::Text
    }

    /// The value as a form pre-fills it, Python's `str(value)` (an `Enum`
    /// member's `.value`), or `None` for an empty box.
    #[must_use]
    fn input_text(&self) -> Option<String> {
        None
    }

    /// The JSON Schema of the type, as Pydantic writes it. A hand-written
    /// type that does not say accepts anything (`{}`); an enum returns
    /// [`JsonSchemaGenerator::string_enum`].
    #[must_use]
    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        let _ = generator;
        Map::new()
    }

    /// The value as the `default` of a JSON Schema, or `None` to leave the
    /// keyword out, as Pydantic does for a `default_factory`.
    #[must_use]
    fn json_default(&self) -> Option<Value> {
        None
    }
}

/// The control a form draws for a schema field: Python's
/// `_schema_widget`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// A text box: `str` and anything without a better control.
    Text,
    /// A whole-number box (`step="1"`): `int`.
    Integer,
    /// A number box (`step="any"`): `float` and `Decimal`.
    Number,
    /// A checkbox: `bool`. Unticked submits nothing and parses as `false`.
    Boolean,
    /// A password box never echoed back: `SecretStr`.
    Secret,
    /// A date picker: `date`.
    Date,
    /// A date-and-time picker: `datetime`.
    DateTime,
    /// A time picker: `time`.
    Time,
    /// A select of `(value, label)` options: a string `Enum`, labelled
    /// with each member's name humanized.
    Choice(Vec<(String, String)>),
}

/// One field of a schema, as a generated form shows it: Pydantic's
/// `model_fields[name]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaField {
    /// The field name, the input name.
    pub name: &'static str,
    /// `#[schema(title = "...")]`, Pydantic's `Field(title=...)`; the form
    /// humanizes the name without it.
    pub title: Option<&'static str>,
    /// Whether the field has no default.
    pub required: bool,
    /// The control the type asks for.
    pub kind: InputKind,
    /// The default as the form pre-fills it, or `None` for an empty box.
    pub default: Option<String>,
}

/// The fields of a schema, in declaration order: what
/// [`derive(Schema)`](macro@crate::Schema) generates next to [`Schema`]
/// so a form can be drawn from the struct.
pub trait SchemaFields: Schema {
    /// Every field, in declaration order.
    #[must_use]
    fn fields() -> Vec<SchemaField>;
}

/// A struct deriving [`Schema`](macro@crate::Schema).
pub trait Schema: FromInput {
    /// Field names, each with whether it takes a sequence.
    const FIELDS: &'static [(&'static str, bool)];

    /// Parse the fields of an object. `missing_input` is the `input` of a
    /// `missing` error: the object itself for a JSON body, and every query
    /// parameter (the unknown ones too, last value wins) for a query model.
    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self>;

    /// Pydantic's `model_validate`: parse a JSON value.
    ///
    /// # Errors
    ///
    /// [`ValidateError::Fields`] with every error item, or
    /// [`ValidateError::App`] when a validator raised.
    fn model_validate(value: &Value) -> Result<Self, ValidateError> {
        parse_input(value, &[])
    }

    /// Pydantic's `model_json_schema()`: the JSON Schema of the struct, its
    /// documentation comment as the `description`.
    ///
    /// ```
    /// use tempest_rust_sdk::Schema;
    ///
    /// /// An invoice.
    /// #[derive(Schema)]
    /// struct Invoice {
    ///     #[schema(description = "As printed", min_length = 1)]
    ///     number: String,
    /// }
    ///
    /// assert_eq!(
    ///     Invoice::model_json_schema().to_string(),
    ///     r#"{"description":"An invoice.","properties":{"number":{"description":"As printed","minLength":1,"title":"Number","type":"string"}},"required":["number"],"title":"Invoice","type":"object"}"#,
    /// );
    /// ```
    #[must_use]
    fn model_json_schema() -> Value {
        JsonSchemaGenerator::document::<Self>()
    }

    /// The name of the struct: Python's `__name__`.
    #[must_use]
    fn schema_name() -> &'static str {
        let full: &'static str = std::any::type_name::<Self>();
        let path: &'static str = full.split('<').next().unwrap_or(full);
        path.rsplit("::").next().unwrap_or(path)
    }
}

/// Parse `value` into `T`, with every error location under `loc`.
///
/// # Errors
///
/// [`ValidateError::Fields`] with every error item, or
/// [`ValidateError::App`] when a validator raised.
pub fn parse_input<T: FromInput>(value: &Value, loc: &[Loc]) -> Result<T, ValidateError> {
    let mut errors: InputErrors = InputErrors::default();
    let parsed: Option<T> = T::from_input(value, loc, &mut errors);
    errors.finish(parsed)
}

/// Split a raw query string into decoded pairs, blank values kept.
#[must_use]
pub fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (unquote_plus(key), unquote_plus(value))
        })
        .collect()
}

/// Parse a query string into `T`, with every location under `query`.
///
/// A sequence field takes every value of a repeated parameter; any other
/// field takes the last one, as Starlette reads them. Parameters the schema
/// does not name are ignored. This is FastAPI's `Annotated[Model, Query()]`.
///
/// # Errors
///
/// [`ValidateError::Fields`] with every error item, or
/// [`ValidateError::App`] when a validator raised.
pub fn parse_query<T: Schema>(query: Option<&str>) -> Result<T, ValidateError> {
    let pairs: Vec<(String, String)> = query.map(query_pairs).unwrap_or_default();
    let mut object: Map<String, Value> = Map::new();
    for (name, sequence) in T::FIELDS {
        let mut values = pairs
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| Value::from(value.as_str()))
            .peekable();
        if values.peek().is_none() {
            continue;
        }
        let value: Value = if *sequence {
            Value::Array(values.collect())
        } else {
            values.last().unwrap_or(Value::Null)
        };
        object.insert((*name).to_owned(), value);
    }
    let mut missing_input: Map<String, Value> = pairs
        .iter()
        .map(|(key, value)| (key.clone(), Value::from(value.as_str())))
        .collect();
    for (key, value) in &object {
        missing_input.insert(key.clone(), value.clone());
    }
    let missing_input: Value = Value::Object(missing_input);
    let mut errors: InputErrors = InputErrors::default();
    let parsed: Option<T> =
        T::from_object(&object, &[Loc::from("query")], &mut errors, &missing_input);
    errors.finish(parsed)
}

/// The location of a field: `loc` plus `name`.
#[must_use]
pub fn field_loc(loc: &[Loc], name: &str) -> Vec<Loc> {
    let mut full: Vec<Loc> = loc.to_vec();
    full.push(Loc::from(name));
    full
}

/// Record the error of an input that is not an object.
pub fn not_an_object(loc: &[Loc], input: &Value, errors: &mut InputErrors) {
    errors.push(
        loc,
        "model_attributes_type",
        "Input should be a valid dictionary or object to extract fields from",
        input,
        None,
    );
}

/// Record the error of a validator that refused the value: Pydantic's
/// `value_error`, with the message prefixed by `Value error, ` and kept
/// whole in `ctx.error`.
pub fn value_error(loc: &[Loc], input: &Value, message: &str, errors: &mut InputErrors) {
    errors.push(
        loc,
        "value_error",
        format!("Value error, {message}"),
        input,
        Some(Map::from_iter([("error".to_owned(), Value::from(message))])),
    );
}
