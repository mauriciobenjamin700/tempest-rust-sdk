//! The structs generated from a provider's document.
//!
//! [`wire_model!`] writes a struct and the little that depends on its
//! fields; parsing, dumping and `Debug` are the shared functions here, driven
//! by the struct's [`FieldSpec`] table.

use std::fmt::{self, Debug};

use serde::Serializer;
use serde_json::{Map, Value};

use super::field::{Outgoing, Rule, WireField};
use crate::schemas::input::{FromInput, InputErrors, not_an_object};
use crate::schemas::{Loc, ValidateError};

/// What `Debug` prints for a credential.
const REDACTED: &str = "***";

/// One field of a generated struct.
#[derive(Clone, Copy)]
pub(crate) struct FieldSpec {
    name: &'static str,
    wire: &'static str,
    rule: Rule,
    list: bool,
    secret: bool,
}

impl FieldSpec {
    /// The Rust field `name`, called `wire` in the JSON.
    pub(crate) const fn new(name: &'static str, wire: &'static str) -> Self {
        Self {
            name,
            wire,
            rule: Rule::ANY,
            list: false,
            secret: false,
        }
    }

    /// Constrain the field.
    pub(crate) const fn rule(mut self, rule: Rule) -> Self {
        self.rule = rule;
        self
    }

    /// Hide the value from `Debug`.
    pub(crate) const fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    /// Say the default is an empty list rather than `None`.
    pub(crate) const fn list(mut self) -> Self {
        self.list = true;
        self
    }

    /// The Python name of the field: the Rust one without `r#`.
    fn python_name(&self) -> &'static str {
        self.name.strip_prefix("r#").unwrap_or(self.name)
    }
}

/// A generated struct.
pub(crate) trait Model: Sized {
    /// Its fields, in declaration order.
    const FIELDS: &'static [FieldSpec];

    /// Whether it keeps the fields it does not declare: `extra="allow"`.
    const OPEN: bool;

    /// Read every field, in declaration order.
    fn read(reader: &mut Reader<'_>) -> Option<Self>;

    /// Every field, in declaration order.
    fn values(&self) -> Vec<&dyn WireField>;

    /// The undeclared fields it kept.
    fn undeclared(&self) -> Option<&Map<String, Value>>;
}

/// An object being read into a [`Model`].
pub(crate) struct Reader<'input> {
    object: &'input Map<String, Value>,
    input: &'input Value,
    fields: std::slice::Iter<'static, FieldSpec>,
    used: Vec<&'static str>,
    loc: Vec<Loc>,
    errors: &'input mut InputErrors,
}

impl<'input> Reader<'input> {
    /// The next field and its value: under the wire name, else under the
    /// Python one (`populate_by_name`).
    fn next(&mut self) -> (&'static FieldSpec, Option<&'input Value>) {
        const NONE: &FieldSpec = &FieldSpec::new("", "");
        let spec: &'static FieldSpec = self.fields.next().unwrap_or(NONE);
        for key in [spec.wire, spec.python_name()] {
            if let Some(value) = self.object.get(key) {
                self.used.push(key);
                return (spec, Some(value));
            }
        }
        (spec, None)
    }

    /// Parse the value of `spec` and check its constraints. A list is never
    /// `null`, not even one that may be absent.
    fn parse<T: FromInput + WireField>(
        &mut self,
        spec: &'static FieldSpec,
        value: &Value,
    ) -> Option<T> {
        let key: &'static str = self.used.last().copied().unwrap_or(spec.wire);
        self.loc.push(Loc::from(key));
        let parsed: Option<T> = if spec.list && value.is_null() {
            self.errors.push(
                &self.loc,
                "list_type",
                "Input should be a valid list",
                value,
                None,
            );
            None
        } else {
            T::from_input(value, &self.loc, self.errors)
        };
        if let Some(parsed) = &parsed {
            parsed.check(&spec.rule, &self.loc, value, self.errors);
        }
        self.loc.pop();
        parsed
    }

    /// The next field, which has no default.
    pub(crate) fn required<T: FromInput + WireField>(&mut self) -> Option<T> {
        let (spec, value): (&'static FieldSpec, Option<&Value>) = self.next();
        let Some(value) = value else {
            self.loc.push(Loc::from(spec.wire));
            self.errors.missing(&self.loc, self.input);
            self.loc.pop();
            return None;
        };
        self.parse(spec, value)
    }

    /// The next field, or its default when absent.
    pub(crate) fn optional<T: FromInput + WireField + Default>(&mut self) -> Option<T> {
        match self.next() {
            (spec, Some(value)) => self.parse(spec, value),
            (_, None) => Some(T::default()),
        }
    }

    /// The fields the model does not declare.
    pub(crate) fn extra(&self) -> Map<String, Value> {
        self.object
            .iter()
            .filter(|(key, _)| !self.used.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

/// Parse `input` into `M`, as Pydantic validates it in lax mode.
pub(crate) fn model_from_input<M: Model>(
    input: &Value,
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<M> {
    let Value::Object(object) = input else {
        not_an_object(loc, input, errors);
        return None;
    };
    let mut reader: Reader<'_> = Reader {
        object,
        input,
        fields: M::FIELDS.iter(),
        used: Vec::with_capacity(M::FIELDS.len()),
        loc: loc.to_vec(),
        errors,
    };
    let model: Option<M> = M::read(&mut reader);
    let set: usize = if M::OPEN {
        object.len()
    } else {
        reader.used.len()
    };
    errors.count_set(set);
    model
}

/// The JSON of a model. A full dump writes an absent field as `null` (`[]`
/// for a list) and an undeclared `null` as it came; a request body leaves
/// both out.
pub(crate) fn dump_model(
    fields: &'static [FieldSpec],
    values: &[&dyn WireField],
    undeclared: Option<&Map<String, Value>>,
    out: &mut Outgoing,
) -> Value {
    let mut object: Map<String, Value> = Map::new();
    for (spec, value) in fields.iter().zip(values) {
        out.loc.push(Loc::from(spec.wire));
        match value.wire(&spec.rule, out) {
            Some(value) if out.full || !value.is_null() => {
                object.insert(spec.wire.to_owned(), value);
            }
            None if out.full => {
                let absent: Value = if spec.list {
                    Value::Array(Vec::new())
                } else {
                    Value::Null
                };
                object.insert(spec.wire.to_owned(), absent);
            }
            _ => {}
        }
        out.loc.pop();
    }
    for (key, value) in undeclared.into_iter().flatten() {
        if out.full || !value.is_null() {
            object.insert(key.clone(), value.clone());
        }
    }
    Value::Object(object)
}

/// The checked body `value` goes out as: Pydantic's
/// `model_dump(by_alias=True, mode="json", exclude_none=True, exclude_unset=True)`.
pub(crate) fn body_of(value: &dyn WireField) -> Result<Value, ValidateError> {
    let mut out: Outgoing = Outgoing::default();
    let body: Option<Value> = value.wire(&Rule::ANY, &mut out);
    out.errors.finish(Some(body.unwrap_or(Value::Null)))
}

/// Serialize a model whole: Pydantic's `model_dump(by_alias=True, mode="json")`.
pub(crate) fn serialize_model<S: Serializer>(
    value: &dyn WireField,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut out: Outgoing = Outgoing {
        full: true,
        ..Outgoing::default()
    };
    serde::Serialize::serialize(&value.wire(&Rule::ANY, &mut out), serializer)
}

/// Print a model, credentials hidden. Of the undeclared fields only the
/// names appear, because nobody said what they hold.
pub(crate) fn debug_model(
    name: &str,
    fields: &'static [FieldSpec],
    values: &[&dyn WireField],
    undeclared: Option<&Map<String, Value>>,
    formatter: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    let mut debug: fmt::DebugStruct<'_, '_> = formatter.debug_struct(name);
    for (spec, value) in fields.iter().zip(values) {
        if spec.secret {
            debug.field(spec.name, &REDACTED);
        } else {
            debug.field(spec.name, value);
        }
    }
    if let Some(undeclared) = undeclared {
        debug.field("extra", &undeclared.keys().collect::<Vec<&String>>());
    }
    debug.finish()
}

/// Parse a member of a union into its variant, with its share of the errors
/// under `label`. The score is how many fields of the document it set.
pub(crate) fn member_of<T: FromInput, U>(
    input: &Value,
    loc: &[Loc],
    label: &str,
    wrap: fn(T) -> U,
) -> Result<(U, usize), InputErrors> {
    let mut errors: InputErrors = InputErrors::default();
    let mut loc: Vec<Loc> = loc.to_vec();
    loc.push(Loc::from(label));
    match T::from_input(input, &loc, &mut errors) {
        Some(value) if errors.is_empty() => Ok((wrap(value), errors.fields_set())),
        _ => Err(errors),
    }
}

/// Pydantic's smart union: the member that set most fields, the first one on
/// a tie, or the errors of every member.
pub(crate) fn union_from_input<U>(
    members: Vec<Result<(U, usize), InputErrors>>,
    errors: &mut InputErrors,
) -> Option<U> {
    let mut best: Option<(U, usize)> = None;
    let mut refused: Vec<InputErrors> = Vec::new();
    for member in members {
        match member {
            Ok((value, set)) => {
                if best.as_ref().is_none_or(|(_, most)| set > *most) {
                    best = Some((value, set));
                }
            }
            Err(error) => refused.push(error),
        }
    }
    if best.is_none() {
        for error in refused {
            errors.merge(error);
        }
    }
    best.map(|(value, set)| {
        errors.count_set(set);
        value
    })
}

/// A value the provider documents as an enum but has been seen extending:
/// Python's `Enum | str`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OpenEnum<E> {
    /// A documented value.
    Known(E),
    /// A value this release does not know.
    Unknown(String),
}

impl<E: Copy> OpenEnum<E> {
    /// The documented value, or `None`.
    #[must_use]
    pub const fn known(&self) -> Option<E> {
        match self {
            Self::Known(value) => Some(*value),
            Self::Unknown(_) => None,
        }
    }
}

impl<E> From<E> for OpenEnum<E> {
    fn from(value: E) -> Self {
        Self::Known(value)
    }
}

impl<E: PartialEq> PartialEq<E> for OpenEnum<E> {
    fn eq(&self, other: &E) -> bool {
        matches!(self, Self::Known(value) if value == other)
    }
}

impl<E: FromInput> FromInput for OpenEnum<E> {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let known: Result<(Self, usize), InputErrors> = member_of(input, loc, "enum", Self::Known);
        if let Ok((value, _)) = known {
            return Some(value);
        }
        union_from_input(
            vec![
                known,
                member_of(input, loc, "constrained-str", Self::Unknown),
            ],
            errors,
        )
    }
}

impl<E: WireField> WireField for OpenEnum<E> {
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        match self {
            Self::Known(value) => value.wire(rule, out),
            Self::Unknown(value) => value.wire(rule, out),
        }
    }
}

/// `Serialize`, whole, and `Deserialize`, in Pydantic's lax mode.
macro_rules! wire_serde {
    ($name:ident) => {
        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                $crate::integrations::wire::serialize_model(self, serializer)
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                $crate::integrations::wire::lax(deserializer)
            }
        }

        impl $crate::schemas::Validate for $name {
            fn validate(&self) -> Result<(), $crate::schemas::ValidateError> {
                $crate::integrations::wire::body_of(self).map(|_| ())
            }
        }
    };
}

/// The type of a field of the given kind.
macro_rules! wire_type {
    (required $ty:ty) => { $ty };
    (optional $ty:ty) => { Option<$ty> };
    (list $ty:ty) => { Vec<$ty> };
    (unset_list $ty:ty) => { Option<Vec<$ty>> };
}

/// The [`FieldSpec`] of a field of the given kind.
macro_rules! wire_spec {
    (list $spec:expr) => {
        $spec.list()
    };
    (unset_list $spec:expr) => {
        $spec.list()
    };
    ($kind:ident $spec:expr) => {
        $spec
    };
}

/// Read a field of the given kind.
macro_rules! wire_read {
    (required $reader:ident) => {
        $reader.required()
    };
    ($kind:ident $reader:ident) => {
        $reader.optional()
    };
}

/// The chainable setter of an optional field.
macro_rules! wire_setter {
    ($(#[$meta:meta])* required $field:ident $ty:ty) => {};
    ($(#[$meta:meta])* optional $field:ident $ty:ty) => {
        $(#[$meta])*
        #[must_use]
        pub fn $field(mut self, value: impl Into<$ty>) -> Self {
            self.$field = Some(value.into());
            self
        }
    };
    ($(#[$meta:meta])* list $field:ident $ty:ty) => {
        $(#[$meta])*
        #[must_use]
        pub fn $field(mut self, value: impl Into<Vec<$ty>>) -> Self {
            self.$field = value.into();
            self
        }
    };
    ($(#[$meta:meta])* unset_list $field:ident $ty:ty) => {
        $(#[$meta])*
        #[must_use]
        pub fn $field(mut self, value: impl Into<Vec<$ty>>) -> Self {
            self.$field = Some(value.into());
            self
        }
    };
}

/// The setters of a request, nothing for a struct that only comes back.
macro_rules! wire_setters {
    ([] $($rest:tt)*) => {};
    ([$setters:ident] $name:ident {
        $($(#[$meta:meta])* $kind:ident $field:ident $ty:ty;)*
    }) => {
        impl $name {
            $($crate::integrations::wire::wire_setter!($(#[$meta])* $kind $field $ty);)*
        }
    };
}

/// Declare the structs of a provider's document.
///
/// A field is `kind name: Type = "wireName", option(..), ...;`. The kind is
/// `required`, `optional` (`Option`, absent or `null`), `list` (absent is
/// empty) or `unset_list` (a list whose absence and emptiness differ on the
/// way out). The options are those of [`FieldSpec`]: `rule(..)`, `secret()`.
/// `..extra` keeps the undeclared fields. After the struct, `new(..)
/// default(..);` adds the constructor of a request, naming the required
/// fields and the others, and `setters yes;` a setter per optional field.
macro_rules! wire_model {
    ($(
        $(#[$meta:meta])*
        struct $name:ident {
            $(
                $(#[$field_meta:meta])*
                $kind:ident $field:ident: $ty:ty = $wire:literal $(, $option:ident($($argument:expr)?))*;
            )*
            $(..$extra:ident)?
        }
        $(new($($required:ident: $required_type:ty),+) default($($other:ident),*);)?
        $(setters $setters:ident;)?
    )+) => {$(
        $(#[$meta])*
        #[derive(Clone, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            $(
                $(#[$field_meta])*
                pub $field: $crate::integrations::wire::wire_type!($kind $ty),
            )*
            $(
                /// Fields this release does not name.
                pub $extra: ::serde_json::Map<String, ::serde_json::Value>,
            )?
        }

        impl $crate::integrations::wire::Model for $name {
            const FIELDS: &'static [$crate::integrations::wire::FieldSpec] = &[$(
                $crate::integrations::wire::wire_spec!(
                    $kind $crate::integrations::wire::FieldSpec::new(stringify!($field), $wire)
                        $(.$option($($argument)?))*
                )
            ),*];

            const OPEN: bool = !concat!($(stringify!($extra))?).is_empty();

            fn read(reader: &mut $crate::integrations::wire::Reader<'_>) -> Option<Self> {
                $(let $field = $crate::integrations::wire::wire_read!($kind reader);)*
                $(let $extra = reader.extra();)?
                Some(Self {
                    $($field: $field?,)*
                    $($extra,)?
                })
            }

            fn values(&self) -> Vec<&dyn $crate::integrations::wire::WireField> {
                vec![$(&self.$field),*]
            }

            fn undeclared(&self) -> Option<&::serde_json::Map<String, ::serde_json::Value>> {
                [$(Some(&self.$extra),)? None][0]
            }
        }

        impl $crate::integrations::wire::WireField for $name {
            fn wire(
                &self,
                _rule: &$crate::integrations::wire::Rule,
                out: &mut $crate::integrations::wire::Outgoing,
            ) -> Option<::serde_json::Value> {
                use $crate::integrations::wire::Model;
                Some($crate::integrations::wire::dump_model(
                    Self::FIELDS,
                    &self.values(),
                    self.undeclared(),
                    out,
                ))
            }
        }

        impl $crate::schemas::FromInput for $name {
            fn from_input(
                input: &::serde_json::Value,
                loc: &[$crate::schemas::Loc],
                errors: &mut $crate::schemas::input::InputErrors,
            ) -> Option<Self> {
                $crate::integrations::wire::model_from_input(input, loc, errors)
            }
        }

        impl ::std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                use $crate::integrations::wire::Model;
                $crate::integrations::wire::debug_model(
                    stringify!($name),
                    Self::FIELDS,
                    &self.values(),
                    self.undeclared(),
                    formatter,
                )
            }
        }

        $crate::integrations::wire::wire_serde!($name);

        $(
            impl $name {
                /// The required fields; each of the others has a method of
                /// its name that sets it.
                #[must_use]
                pub fn new($($required: impl Into<$required_type>),+) -> Self {
                    Self {
                        $($required: $required.into(),)+
                        $($other: ::std::default::Default::default(),)*
                    }
                }
            }
        )?

        $crate::integrations::wire::wire_setters!(
            [$($setters)?] $name { $($(#[$field_meta])* $kind $field $ty;)* }
        );
    )+};
}

/// Declare the unions of a provider's document: an enum with one variant per
/// member, `Variant(Type) = "label in an error location"`.
#[cfg(any(feature = "openpix", test))]
macro_rules! wire_union {
    ($(
        $(#[$meta:meta])*
        $name:ident {
            $(
                $(#[$variant_meta:meta])*
                $variant:ident($ty:ty) = $label:literal;
            )+
        }
    )+) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        #[allow(clippy::large_enum_variant)]
        pub enum $name {
            $(
                $(#[$variant_meta])*
                $variant($ty),
            )+
        }

        $(
            impl From<$ty> for $name {
                fn from(value: $ty) -> Self {
                    Self::$variant(value)
                }
            }
        )+

        impl $crate::schemas::FromInput for $name {
            fn from_input(
                input: &::serde_json::Value,
                loc: &[$crate::schemas::Loc],
                errors: &mut $crate::schemas::input::InputErrors,
            ) -> Option<Self> {
                $crate::integrations::wire::union_from_input(
                    vec![$(
                        $crate::integrations::wire::member_of(input, loc, $label, Self::$variant)
                    ),+],
                    errors,
                )
            }
        }

        impl $crate::integrations::wire::WireField for $name {
            fn wire(
                &self,
                rule: &$crate::integrations::wire::Rule,
                out: &mut $crate::integrations::wire::Outgoing,
            ) -> Option<::serde_json::Value> {
                match self {
                    $(Self::$variant(value) => {
                        $crate::integrations::wire::WireField::wire(value, rule, out)
                    })+
                }
            }
        }

        $crate::integrations::wire::wire_serde!($name);
    )+};
}

#[cfg(feature = "openpix")]
pub(crate) use wire_union;
pub(crate) use {
    wire_model, wire_read, wire_serde, wire_setter, wire_setters, wire_spec, wire_type,
};

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{OpenEnum, body_of};
    use crate::integrations::wire::{Rule, describe, wire_enum};
    use crate::schemas::input::{FromInput, parse_input};
    use crate::schemas::{EmailStr, ValidateError};

    wire_enum! {
        /// A status.
        Status {
            /// `OPEN`.
            Open => "OPEN",
        }
    }

    wire_model! {
        /// A nested object.
        #[derive(Default)]
        struct Part {
            /// Its value.
            optional value: i64 = "value", rule(Rule::ANY.ge(1));
        }
        setters yes;

        /// A request with a field of every kind.
        struct Order {
            /// The reference.
            required reference: String = "referenceID", rule(Rule::length(1, 5));
            /// A keyword.
            optional r#type: OpenEnum<Status> = "type";
            /// The parts.
            optional parts: Vec<Part> = "parts";
            /// The tags.
            unset_list tags: String = "tags";
            /// The notes.
            list notes: String = "notes";
            /// The credential.
            optional app_id: String = "appID", secret();
            /// Free data.
            optional data: Map<String, Value> = "data";
            ..extra
        }
        new(reference: String) default(r#type, parts, tags, notes, app_id, data, extra);
        setters yes;
    }

    wire_union! {
        /// Either object.
        Either {
            /// A `Part`.
            Part(Part) = "Part";
            /// An `Order`.
            Order(Order) = "Order";
        }
    }

    fn parse<T: FromInput>(value: &Value) -> Result<T, ValidateError> {
        parse_input(value, &[])
    }

    #[test]
    fn a_body_leaves_out_what_was_not_set() {
        let order: Order = Order::new(" a ");
        assert_eq!(
            body_of(&order).ok(),
            Some(json!({"referenceID": "a", "notes": []}))
        );
        let mut order: Order = order.tags([]).parts([Part::default().value(3)]);
        order.extra = Map::from_iter([
            ("kept".to_owned(), json!({"x": null})),
            ("dropped".to_owned(), Value::Null),
        ]);
        assert_eq!(
            body_of(&order).ok(),
            Some(json!({
                "referenceID": "a", "parts": [{"value": 3}], "tags": [], "notes": [], "kept": {"x": null},
            }))
        );
    }

    #[test]
    fn serializing_writes_every_field() {
        let text: String = serde_json::to_string(&Order::new("a")).expect("json");
        assert_eq!(
            text,
            r#"{"referenceID":"a","type":null,"parts":null,"tags":[],"notes":[],"appID":null,"data":null}"#
        );
    }

    #[test]
    fn a_setter_takes_what_converts_into_the_field() {
        let order: Order = Order::new("a")
            .r#type(Status::Open)
            .notes([" n ".to_owned()])
            .app_id("secret")
            .data(Map::from_iter([(" k ".to_owned(), Value::Null)]));
        assert_eq!(
            body_of(&order).ok(),
            Some(json!({
                "referenceID": "a", "type": "OPEN", "notes": ["n"], "appID": "secret", "data": {"k": null},
            }))
        );
    }

    #[test]
    fn a_constraint_names_the_field_it_is_on() {
        let order: Order = Order::new("abcdef").parts([Part::default(), Part::default().value(0)]);
        let error = body_of(&order).expect_err("two constraints broken");
        assert_eq!(
            describe(&error),
            "referenceID: String should have at most 5 characters; \
             parts.1.value: Input should be greater than or equal to 1"
        );
    }

    #[test]
    fn reading_takes_both_names_and_keeps_the_rest() {
        let order: Order = parse::<Order>(&json!({
            "reference": "a", "type": "NEW", "appID": "secret", "data": {" k ": null}, "other": 1,
        }))
        .expect("a valid order");
        assert_eq!(order.reference, "a");
        assert_eq!(order.r#type, Some(OpenEnum::Unknown("NEW".to_owned())));
        assert_eq!(
            order.data,
            Some(Map::from_iter([("k".to_owned(), Value::Null)]))
        );
        assert_eq!(Value::Object(order.extra.clone()), json!({"other": 1}));
        let debug: String = format!("{order:?}");
        assert!(!debug.contains("secret"), "{debug}");
        assert!(debug.contains(r#"app_id: "***""#), "{debug}");
        assert!(debug.contains(r#"extra: ["other"]"#), "{debug}");
    }

    #[test]
    fn an_error_never_repeats_the_input() {
        let shown = [
            parse::<uuid::Uuid>(&json!("zzz")).map(|_| ()),
            parse::<EmailStr>(&json!("zzz z@é")).map(|_| ()),
            parse::<EmailStr>(&json!("zzz\u{7}@example.com")).map(|_| ()),
            parse::<Status>(&json!("zzz")).map(|_| ()),
            parse::<Either>(&json!("zzz")).map(|_| ()),
            parse::<Order>(&json!({"referenceID": ["zzz"], "type": "zzz"})).map(|_| ()),
        ]
        .map(|parsed| describe(&parsed.expect_err("refused")));
        assert!(shown.iter().all(|text| !text.contains('z')), "{shown:?}");
        assert_eq!(shown[0], "Input should be a valid UUID");
        assert_eq!(shown[1], "value is not a valid email address");
        assert_eq!(Status::from_value("zzz"), None);
        assert_eq!(Status::MEMBERS, [Status::Open]);
    }

    #[test]
    fn a_list_is_never_null() {
        for field in ["tags", "notes"] {
            let error = parse::<Order>(&json!({"referenceID": "a", field: null}))
                .expect_err("null is not a list");
            assert_eq!(
                describe(&error),
                format!("{field}: Input should be a valid list")
            );
        }
    }

    #[test]
    fn a_union_takes_the_member_that_set_most_fields() {
        let part: Either = parse::<Either>(&json!({"value": 1})).expect("a part");
        assert!(matches!(part, Either::Part(_)));
        let order: Either =
            parse::<Either>(&json!({"referenceID": "a", "value": 1})).expect("an order");
        assert!(matches!(order, Either::Order(_)));
        let error = parse::<Either>(&json!(1)).expect_err("neither");
        assert!(describe(&error).starts_with("Part: "));
    }
}
