//! What is published and what is consumed: `FastStream`'s encoding and
//! decoding of a message body, and the AMQP field tables as JSON.

use lapin::BasicProperties;
use lapin::types::{AMQPValue, FieldArray, FieldTable, LongString, ShortString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};
use uuid::Uuid;

use super::error::QueueError;
use crate::core::BoxError;

/// `content-type` of a JSON body.
pub(crate) const JSON_CONTENT_TYPE: &str = "application/json";

/// `content-type` of a text body.
pub(crate) const TEXT_CONTENT_TYPE: &str = "text/plain";

/// A message body to publish, as `FastStream` encodes each Python type.
///
/// | Python | Rust | Body | `content-type` |
/// | --- | --- | --- | --- |
/// | model, `dict`, `list`, number | [`Payload::Json`] | compact JSON, UTF-8 | `application/json` |
/// | `str` | [`Payload::Text`] | the text | `text/plain` |
/// | `bytes` | [`Payload::Bytes`] | as is | none |
/// | `None` | [`Payload::Empty`] | empty | none |
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    /// A JSON value.
    Json(Value),
    /// Text.
    Text(String),
    /// Raw bytes.
    Bytes(Vec<u8>),
    /// No body.
    Empty,
}

impl Payload {
    /// The JSON of `value`, as `FastStream` serializes a Pydantic model.
    ///
    /// # Errors
    ///
    /// [`QueueError::Encode`] when `value` does not serialize.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self, QueueError> {
        serde_json::to_value(value)
            .map(Self::Json)
            .map_err(|error| QueueError::Encode(Box::new(error)))
    }

    pub(crate) fn encode(&self) -> (Vec<u8>, Option<&'static str>) {
        match self {
            Self::Json(value) => (
                serde_json::to_vec(value).unwrap_or_default(),
                Some(JSON_CONTENT_TYPE),
            ),
            Self::Text(text) => (text.as_bytes().to_vec(), Some(TEXT_CONTENT_TYPE)),
            Self::Bytes(bytes) => (bytes.clone(), None),
            Self::Empty => (Vec::new(), None),
        }
    }
}

impl From<Value> for Payload {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

impl From<&str> for Payload {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Payload {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<Vec<u8>> for Payload {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<&[u8]> for Payload {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }
}

/// One consumed message, as the middlewares see it: `FastStream`'s
/// `RabbitMessage`.
///
/// `message_id` and `correlation_id` are filled with a fresh UUID when the
/// message carries none, as `FastStream`'s parser does, so the dedup key of
/// such a message is random, as in Python.
#[derive(Debug, Clone)]
pub struct QueueMessage {
    /// The raw body.
    pub body: Vec<u8>,
    /// The headers, with AMQP tables as JSON objects and timestamps as
    /// seconds.
    pub headers: Map<String, Value>,
    /// The `content-type` property.
    pub content_type: Option<String>,
    /// The message id, or a fresh UUID.
    pub message_id: String,
    /// The correlation id, or a fresh UUID.
    pub correlation_id: String,
    /// The `reply-to` property, or `""`.
    pub reply_to: String,
    /// The exchange the message was published to (`""` for the default).
    pub exchange: String,
    /// The key it was routed by.
    pub routing_key: String,
    /// The queue it was consumed from.
    pub queue: String,
    /// Whether the broker delivered it before.
    pub redelivered: bool,
    pub(crate) properties: BasicProperties,
}

impl QueueMessage {
    pub(crate) fn from_delivery(
        body: Vec<u8>,
        properties: BasicProperties,
        exchange: String,
        routing_key: String,
        queue: String,
        redelivered: bool,
    ) -> Self {
        let text = |value: Option<&ShortString>| -> Option<String> {
            value
                .map(|value| value.as_str().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            headers: properties
                .headers()
                .as_ref()
                .map(table_to_json)
                .unwrap_or_default(),
            content_type: properties
                .content_type()
                .as_ref()
                .map(|value| value.as_str().to_owned()),
            message_id: text(properties.message_id().as_ref())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            correlation_id: text(properties.correlation_id().as_ref())
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            reply_to: text(properties.reply_to().as_ref()).unwrap_or_default(),
            body,
            exchange,
            routing_key,
            queue,
            redelivered,
            properties,
        }
    }

    /// A message built by hand, for tests and custom middlewares.
    #[must_use]
    pub fn new(body: Vec<u8>, headers: &Map<String, Value>) -> Self {
        Self::from_delivery(
            body,
            BasicProperties::default().with_headers(json_to_table(headers)),
            String::new(),
            String::new(),
            String::new(),
            false,
        )
    }

    /// The channel the message arrived on, for reporting: Python's
    /// `_message_channel`, which reads the routing key on `RabbitMQ`.
    #[must_use]
    pub fn channel(&self) -> &str {
        if self.routing_key.is_empty() {
            "unknown"
        } else {
            &self.routing_key
        }
    }

    /// The body as `FastStream`'s `decode_message` leaves it.
    pub(crate) fn decode(&self) -> Result<Decoded, BoxError> {
        match self.content_type.as_deref().filter(|kind| !kind.is_empty()) {
            Some(TEXT_CONTENT_TYPE) => Ok(Decoded::Value(Value::String(String::from_utf8(
                self.body.clone(),
            )?))),
            Some(kind) if kind.starts_with(JSON_CONTENT_TYPE) => {
                Ok(Decoded::Value(serde_json::from_slice(&self.body)?))
            }
            Some(_) => Ok(Decoded::Bytes(self.body.clone())),
            None => Ok(serde_json::from_slice::<Value>(&self.body)
                .map_or_else(|_| Decoded::Bytes(self.body.clone()), Decoded::Value)),
        }
    }
}

/// A decoded body: `FastStream`'s `DecodedMessage`.
#[derive(Debug, Clone)]
pub(crate) enum Decoded {
    Value(Value),
    Bytes(Vec<u8>),
}

impl Decoded {
    /// Validate into the handler's type, as Pydantic validates into the
    /// annotation; bytes become text when they are UTF-8.
    pub(crate) fn into_message<M: DeserializeOwned>(self) -> Result<M, BoxError> {
        let value: Value = match self {
            Self::Value(value) => value,
            Self::Bytes(bytes) => Value::String(String::from_utf8(bytes)?),
        };
        Ok(serde_json::from_value(value)?)
    }
}

/// An AMQP field table as a JSON object.
pub(crate) fn table_to_json(table: &FieldTable) -> Map<String, Value> {
    table
        .inner()
        .iter()
        .map(|(key, value)| (key.as_str().to_owned(), amqp_to_json(value)))
        .collect()
}

fn amqp_to_json(value: &AMQPValue) -> Value {
    match value {
        AMQPValue::Boolean(value) => Value::Bool(*value),
        AMQPValue::ShortShortInt(value) => Value::from(*value),
        AMQPValue::ShortShortUInt(value) => Value::from(*value),
        AMQPValue::ShortInt(value) => Value::from(*value),
        AMQPValue::ShortUInt(value) => Value::from(*value),
        AMQPValue::LongInt(value) => Value::from(*value),
        AMQPValue::LongUInt(value) => Value::from(*value),
        AMQPValue::LongLongInt(value) => Value::from(*value),
        AMQPValue::Timestamp(value) => Value::from(*value),
        AMQPValue::Float(value) => {
            Number::from_f64(f64::from(*value)).map_or(Value::Null, Value::Number)
        }
        AMQPValue::Double(value) => Number::from_f64(*value).map_or(Value::Null, Value::Number),
        AMQPValue::DecimalValue(value) => {
            let scaled: f64 = f64::from(value.value) / 10_f64.powi(i32::from(value.scale));
            Number::from_f64(scaled).map_or(Value::Null, Value::Number)
        }
        AMQPValue::ShortString(value) => Value::String(value.as_str().to_owned()),
        AMQPValue::LongString(value) => {
            Value::String(String::from_utf8_lossy(value.as_bytes()).into_owned())
        }
        AMQPValue::ByteArray(value) => {
            Value::String(String::from_utf8_lossy(value.as_slice()).into_owned())
        }
        AMQPValue::FieldArray(values) => {
            Value::Array(values.as_slice().iter().map(amqp_to_json).collect())
        }
        AMQPValue::FieldTable(table) => Value::Object(table_to_json(table)),
        AMQPValue::Void => Value::Null,
    }
}

/// A JSON object as an AMQP field table, with Python's (`pamqp`) choice of
/// type: an integer that fits 32 bits is a long int, a bigger one a long
/// long; a float a double; text a long string.
pub(crate) fn json_to_table(map: &Map<String, Value>) -> FieldTable {
    let mut table: FieldTable = FieldTable::default();
    for (key, value) in map {
        table.insert(ShortString::from(key.as_str()), json_to_amqp(value));
    }
    table
}

fn json_to_amqp(value: &Value) -> AMQPValue {
    match value {
        Value::Null => AMQPValue::Void,
        Value::Bool(value) => AMQPValue::Boolean(*value),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => {
                i32::try_from(integer).map_or(AMQPValue::LongLongInt(integer), AMQPValue::LongInt)
            }
            None => AMQPValue::Double(number.as_f64().unwrap_or_default()),
        },
        Value::String(text) => AMQPValue::LongString(LongString::from(text.as_str())),
        Value::Array(values) => AMQPValue::FieldArray(FieldArray::from(
            values.iter().map(json_to_amqp).collect::<Vec<_>>(),
        )),
        Value::Object(map) => AMQPValue::FieldTable(json_to_table(map)),
    }
}
