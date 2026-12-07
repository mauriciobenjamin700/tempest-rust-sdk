//! The message a task call becomes on the broker: `TaskIQ`'s
//! `TaskiqMessage`, written the way its default formatter writes it.
//!
//! The default broker formatter is `json.dumps(model_dump(message))`, which
//! means Python's default separators (`", "`, `": "`) and every non-ASCII
//! character escaped. [`TaskiqMessage::encode`] writes exactly those bytes,
//! so a Python worker cannot tell a Rust producer from a Python one.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::labels::{LabelType, LabelValue, Labels, parse_label, prepare_labels};
use crate::python::dumps_ascii;

/// One task call: `TaskIQ`'s `TaskiqMessage`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskiqMessage {
    /// The invocation id; results are stored under it.
    pub task_id: String,
    /// The registered task name.
    pub task_name: String,
    /// The labels, typed.
    pub labels: Labels,
    /// Positional arguments.
    pub args: Vec<Value>,
    /// Keyword arguments.
    pub kwargs: Map<String, Value>,
}

impl TaskiqMessage {
    /// The JSON document the message is sent as, labels prepared.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let (texts, types) = prepare_labels(&self.labels);
        let mut document: Map<String, Value> = Map::new();
        document.insert("task_id".to_owned(), Value::String(self.task_id.clone()));
        document.insert(
            "task_name".to_owned(),
            Value::String(self.task_name.clone()),
        );
        document.insert(
            "labels".to_owned(),
            Value::Object(
                texts
                    .into_iter()
                    .map(|(name, text)| (name, Value::String(text)))
                    .collect(),
            ),
        );
        document.insert(
            "labels_types".to_owned(),
            Value::Object(
                types
                    .into_iter()
                    .map(|(name, kind)| (name, Value::from(kind)))
                    .collect(),
            ),
        );
        document.insert("args".to_owned(), Value::Array(self.args.clone()));
        document.insert("kwargs".to_owned(), Value::Object(self.kwargs.clone()));
        Value::Object(document)
    }

    /// The bytes on the broker, as `TaskIQ`'s default formatter writes them.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        dumps_ascii(&self.to_json(), false).into_bytes()
    }

    /// The label texts a transport copies into its own headers (`AMQP`).
    #[must_use]
    pub fn label_texts(&self) -> IndexMap<String, String> {
        prepare_labels(&self.labels).0
    }

    /// Read a message body as a worker does: validate it as `TaskiqMessage`
    /// and parse the labels by their types.
    ///
    /// `None` for a body the worker skips: not JSON, a missing or mistyped
    /// field, or a label its type cannot parse.
    #[must_use]
    pub fn decode(body: &[u8]) -> Option<Self> {
        let document: Value = serde_json::from_slice(body).ok()?;
        let Value::Object(mut fields) = document else {
            return None;
        };
        let task_id: String = take_string(&mut fields, "task_id")?;
        let task_name: String = take_string(&mut fields, "task_name")?;
        let Some(Value::Object(raw_labels)) = fields.remove("labels") else {
            return None;
        };
        let types: Option<IndexMap<String, i64>> = match fields.remove("labels_types") {
            None | Some(Value::Null) => None,
            Some(Value::Object(entries)) => Some(
                entries
                    .into_iter()
                    .map(|(name, kind)| kind.as_i64().map(|kind| (name, kind)))
                    .collect::<Option<IndexMap<String, i64>>>()?,
            ),
            Some(_) => return None,
        };
        let Some(Value::Array(args)) = fields.remove("args") else {
            return None;
        };
        let Some(Value::Object(kwargs)) = fields.remove("kwargs") else {
            return None;
        };
        let mut labels: Labels = Labels::with_capacity(raw_labels.len());
        for (name, raw) in raw_labels {
            let value: LabelValue = match types.as_ref().and_then(|types| types.get(&name)) {
                None => LabelValue::from(raw),
                Some(kind) => parse_label(&raw, LabelType::from_number(*kind)?)?,
            };
            labels.insert(name, value);
        }
        Some(Self {
            task_id,
            task_name,
            labels,
            args,
            kwargs,
        })
    }
}

fn take_string(fields: &mut Map<String, Value>, name: &str) -> Option<String> {
    match fields.remove(name) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}
