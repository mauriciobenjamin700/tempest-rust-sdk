//! `ConsoleSpanExporter`: the spans as the Python SDK prints them.

use std::fmt::{self, Write as _};
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::DateTime;
use opentelemetry::trace::{SpanContext, SpanId, SpanKind, Status};
use opentelemetry::{Array, KeyValue, Value};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};

use crate::python;

type Sink = Arc<Mutex<Box<dyn Write + Send>>>;

/// A span exporter that writes every span as the indented JSON document of
/// the Python `ConsoleSpanExporter` (`ReadableSpan.to_json()`), one per
/// span, each followed by a newline.
///
/// [`setup_tracing`](super::setup_tracing) installs it on stdout when no
/// `otlp_endpoint` is given: local debugging without a collector. Resource
/// attributes come out sorted by key; the order the Rust SDK keeps them in
/// is a hash order.
///
/// ```
/// use std::io::Write;
/// use std::sync::{Arc, Mutex};
/// use tempest_rust_sdk::api::ConsoleSpanExporter;
///
/// let exporter: ConsoleSpanExporter = ConsoleSpanExporter::with_writer(std::io::sink());
/// # let _ = exporter;
/// ```
#[derive(Clone)]
pub struct ConsoleSpanExporter {
    sink: Sink,
    resource: Resource,
}

impl fmt::Debug for ConsoleSpanExporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConsoleSpanExporter")
            .finish_non_exhaustive()
    }
}

impl Default for ConsoleSpanExporter {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleSpanExporter {
    /// An exporter writing to stdout.
    #[must_use]
    pub fn new() -> Self {
        Self::with_writer(io::stdout())
    }

    /// An exporter writing to `writer`.
    #[must_use]
    pub fn with_writer<W: Write + Send + 'static>(writer: W) -> Self {
        Self {
            sink: Arc::new(Mutex::new(Box::new(writer))),
            resource: Resource::builder_empty().build(),
        }
    }

    /// The document of one span: `ReadableSpan.to_json()` with the
    /// exporter's resource.
    #[must_use]
    pub fn to_json(&self, span: &SpanData) -> String {
        let mut document: String = String::new();
        let mut writer: Pretty = Pretty {
            out: &mut document,
            depth: 0,
        };
        writer.span(span, &self.resource);
        document
    }
}

impl SpanExporter for ConsoleSpanExporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let mut text: String = String::new();
        for span in &batch {
            text.push_str(&self.to_json(span));
            text.push('\n');
        }
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = sink.write_all(text.as_bytes());
        let _ = sink.flush();
        Ok(())
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.resource = resource.clone();
    }
}

/// Python's `json.dumps(..., indent=4)`: ASCII only, `": "` after a key,
/// `[]` and `{}` for empty containers.
struct Pretty<'a> {
    out: &'a mut String,
    depth: usize,
}

enum Scalar<'a> {
    Text(&'a str),
    Owned(String),
}

impl Pretty<'_> {
    fn newline(&mut self) {
        self.out.push('\n');
        for _ in 0..self.depth * 4 {
            self.out.push(' ');
        }
    }

    fn open(&mut self, bracket: char) {
        self.out.push(bracket);
        self.depth += 1;
    }

    fn close(&mut self, bracket: char, empty: bool) {
        self.depth -= 1;
        if !empty {
            self.newline();
        }
        self.out.push(bracket);
    }

    fn key(&mut self, index: usize, key: &str) {
        if index > 0 {
            self.out.push(',');
        }
        self.newline();
        self.string(key);
        self.out.push_str(": ");
    }

    fn string(&mut self, text: &str) {
        self.out.push('"');
        for character in text.chars() {
            match character {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                '\u{8}' => self.out.push_str("\\b"),
                '\u{c}' => self.out.push_str("\\f"),
                ' '..='~' => self.out.push(character),
                other => {
                    let mut units: [u16; 2] = [0; 2];
                    for unit in other.encode_utf16(&mut units) {
                        let _ = write!(self.out, "\\u{unit:04x}");
                    }
                }
            }
        }
        self.out.push('"');
    }

    fn scalar(&mut self, value: &Scalar<'_>) {
        match value {
            Scalar::Text(text) => self.string(text),
            Scalar::Owned(text) => self.string(text),
        }
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Bool(flag) => self.out.push_str(if *flag { "true" } else { "false" }),
            Value::I64(number) => {
                let _ = write!(self.out, "{number}");
            }
            Value::F64(number) => self.float(*number),
            Value::String(text) => self.string(text.as_str()),
            Value::Array(array) => self.array(array),
            _ => self.string(&value.to_string()),
        }
    }

    fn float(&mut self, number: f64) {
        if number.is_nan() {
            self.out.push_str("NaN");
        } else if number.is_infinite() {
            self.out.push_str(if number > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            });
        } else {
            self.out.push_str(&python::repr_float(number));
        }
    }

    fn array(&mut self, array: &Array) {
        let items: Vec<Value> = match array {
            Array::Bool(values) => values.iter().copied().map(Value::Bool).collect(),
            Array::I64(values) => values.iter().copied().map(Value::I64).collect(),
            Array::F64(values) => values.iter().copied().map(Value::F64).collect(),
            Array::String(values) => values.iter().cloned().map(Value::String).collect(),
            _ => Vec::new(),
        };
        self.open('[');
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.out.push(',');
            }
            self.newline();
            self.value(item);
        }
        self.close(']', items.is_empty());
    }

    fn attributes<'v>(&mut self, attributes: impl Iterator<Item = (&'v str, &'v Value)>) {
        self.open('{');
        let mut count: usize = 0;
        for (key, value) in attributes {
            self.key(count, key);
            self.value(value);
            count += 1;
        }
        self.close('}', count == 0);
    }

    fn object(&mut self, entries: &[(&str, Scalar<'_>)]) {
        self.open('{');
        for (index, (key, value)) in entries.iter().enumerate() {
            self.key(index, key);
            self.scalar(value);
        }
        self.close('}', entries.is_empty());
    }

    fn context(&mut self, context: &SpanContext) {
        self.object(&[
            (
                "trace_id",
                Scalar::Owned(format!("0x{}", context.trace_id())),
            ),
            ("span_id", Scalar::Owned(format!("0x{}", context.span_id()))),
            ("trace_state", Scalar::Owned(trace_state_repr(context))),
        ]);
    }

    fn span(&mut self, span: &SpanData, resource: &Resource) {
        self.open('{');
        self.key(0, "name");
        self.string(&span.name);
        self.key(1, "context");
        self.context(&span.span_context);
        self.key(2, "kind");
        self.string(kind_name(&span.span_kind));
        self.key(3, "parent_id");
        if span.parent_span_id == SpanId::INVALID {
            self.out.push_str("null");
        } else {
            self.string(&format!("0x{}", span.parent_span_id));
        }
        self.key(4, "start_time");
        self.string(&iso_time(span.start_time));
        self.key(5, "end_time");
        self.string(&iso_time(span.end_time));
        self.key(6, "status");
        self.status(&span.status);
        self.key(7, "attributes");
        self.key_values(&span.attributes);
        self.key(8, "events");
        self.events(span);
        self.key(9, "links");
        self.links(span);
        self.key(10, "resource");
        self.resource(resource);
        self.close('}', false);
    }

    fn status(&mut self, status: &Status) {
        match status {
            Status::Unset => self.object(&[("status_code", Scalar::Text("UNSET"))]),
            Status::Ok => self.object(&[("status_code", Scalar::Text("OK"))]),
            Status::Error { description } if description.is_empty() => {
                self.object(&[("status_code", Scalar::Text("ERROR"))]);
            }
            Status::Error { description } => self.object(&[
                ("status_code", Scalar::Text("ERROR")),
                ("description", Scalar::Text(description)),
            ]),
        }
    }

    fn key_values(&mut self, attributes: &[KeyValue]) {
        self.attributes(
            attributes
                .iter()
                .map(|attribute| (attribute.key.as_str(), &attribute.value)),
        );
    }

    fn events(&mut self, span: &SpanData) {
        self.open('[');
        for (index, event) in span.events.iter().enumerate() {
            if index > 0 {
                self.out.push(',');
            }
            self.newline();
            self.open('{');
            self.key(0, "name");
            self.string(&event.name);
            self.key(1, "timestamp");
            self.string(&iso_time(event.timestamp));
            self.key(2, "attributes");
            self.key_values(&event.attributes);
            self.close('}', false);
        }
        self.close(']', span.events.is_empty());
    }

    fn links(&mut self, span: &SpanData) {
        self.open('[');
        for (index, link) in span.links.iter().enumerate() {
            if index > 0 {
                self.out.push(',');
            }
            self.newline();
            self.open('{');
            self.key(0, "context");
            self.context(&link.span_context);
            self.key(1, "attributes");
            self.key_values(&link.attributes);
            self.close('}', false);
        }
        self.close(']', span.links.is_empty());
    }

    fn resource(&mut self, resource: &Resource) {
        let mut attributes: Vec<(&str, &Value)> = resource
            .iter()
            .map(|(key, value)| (key.as_str(), value))
            .collect();
        attributes.sort_by(|left, right| left.0.cmp(right.0));
        self.open('{');
        self.key(0, "attributes");
        self.attributes(attributes.into_iter());
        self.key(1, "schema_url");
        self.string(resource.schema_url().unwrap_or(""));
        self.close('}', false);
    }
}

/// Python's `str(SpanKind.X)`.
const fn kind_name(kind: &SpanKind) -> &'static str {
    match kind {
        SpanKind::Client => "SpanKind.CLIENT",
        SpanKind::Server => "SpanKind.SERVER",
        SpanKind::Producer => "SpanKind.PRODUCER",
        SpanKind::Consumer => "SpanKind.CONSUMER",
        SpanKind::Internal => "SpanKind.INTERNAL",
    }
}

/// Python's `repr(TraceState)`: the list of `"{key=k, value=v}"` strings.
fn trace_state_repr(context: &SpanContext) -> String {
    let header: String = context.trace_state().header();
    let pairs: Vec<String> = header
        .split(',')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| python::repr_str(&format!("{{key={key}, value={value}}}")))
        .collect();
    format!("[{}]", pairs.join(", "))
}

/// Python's `ns_to_iso_str`: `datetime.fromtimestamp(ns / 1e9)` in UTC,
/// rounded to the microsecond half to even, as `%Y-%m-%dT%H:%M:%S.%fZ`.
fn iso_time(time: SystemTime) -> String {
    let nanos: u128 = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python divides the integer by 1e9 as a float too"
    )]
    let seconds: f64 = nanos as f64 / 1e9;
    let whole: f64 = seconds.trunc();
    let mut micros: f64 = ((seconds - whole) * 1e6).round_ties_even();
    let mut whole_seconds: f64 = whole;
    if micros >= 1e6 {
        whole_seconds += 1.0;
        micros -= 1e6;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a timestamp fits in i64 seconds and the micros are in 0..1_000_000"
    )]
    let (whole_seconds, micros): (i64, u32) = (whole_seconds as i64, micros as u32);
    DateTime::from_timestamp(whole_seconds, micros * 1000)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S.%6fZ")
        .to_string()
}
