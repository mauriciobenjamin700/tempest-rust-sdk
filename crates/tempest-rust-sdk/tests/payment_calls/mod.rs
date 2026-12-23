//! What the contract tests of the generated payment clients share: the
//! arguments read from the fixture, the calls compared request by request and
//! the types compared case by case. The dispatch by name is generated, one
//! directory per provider, by `scripts/generate_payment_clients.py`; the
//! fixture comes from `scripts/python_payment_client_fixtures.py`.

use std::fmt::Debug;

use axum::body::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempest_rust_sdk::http_client::{FilePart, HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::PaymentClientError;
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::input::{FromInput, parse_input};
use tempest_rust_sdk::{Loc, ValidateError};

use crate::fake_http::FakeHttp;

/// The credential of every recorded request.
pub const CREDENTIAL: &str = "s3cret-fixture-credential";

/// What every credential of a sample starts with.
const SECRET: &str = "s3cret-";

/// What every refused value of a sample holds.
const MARKER: &str = "LEAK-VALUE";

/// The JSON a call returned.
pub type Outcome = Result<Value, PaymentClientError>;

/// Parses a value as one type: its dump, or its errors as the fixture writes
/// them.
pub type Parser = fn(&Value) -> Result<Value, Value>;

/// A function from the name of a type to its [`Parser`].
macro_rules! parsers {
    ($($name:ident),+ $(,)?) => {
        /// What parses the type `name`; `None` when it is in another file.
        pub fn parser(name: &str) -> Option<Parser> {
            match name {
                $(stringify!($name) => Some($crate::payment_calls::parse::<$name>),)+
                _ => None,
            }
        }
    };
}

/// The optional arguments of a call, those that were recorded.
macro_rules! params {
    ($name:ident, $args:expr, [$($field:ident),+ $(,)?]) => {{
        let mut params: $name = $name::default();
        $(params.$field = $crate::payment_calls::optional($args, stringify!($field));)+
        params
    }};
}

pub(crate) use {params, parsers};

/// An argument that may be absent.
pub fn optional<T: DeserializeOwned>(args: &Value, name: &str) -> Option<T> {
    args.get(name.trim_start_matches("r#"))
        .map(|value| serde_json::from_value(value.clone()).expect("an argument"))
}

/// An argument every recorded call has.
pub fn required<T: DeserializeOwned>(args: &Value, name: &str) -> T {
    optional(args, name).expect(name)
}

/// A text argument.
pub fn text<'a>(args: &'a Value, name: &str) -> &'a str {
    args[name].as_str().expect(name)
}

/// A file argument, named as `httpx` names the bytes Python passes.
#[allow(dead_code)]
pub fn file(args: &Value, name: &str) -> FilePart {
    FilePart::new("upload", text(args, name).to_owned())
}

/// The dump of a result.
pub fn dump<T: Serialize>(result: Result<T, PaymentClientError>) -> Outcome {
    result.map(|value| serde_json::to_value(value).expect("dumps"))
}

/// A result that is not JSON.
#[allow(dead_code)]
pub fn raw(result: Result<Bytes, PaymentClientError>) -> Outcome {
    result.map(|bytes| Value::from(String::from_utf8(bytes.to_vec()).expect("UTF-8")))
}

/// A client pointed at `port`, with the recorded credential.
pub fn http_client(port: u16, retry_policy: RetryPolicy) -> HttpClient {
    HttpClient::new(HttpClientOptions {
        base_url: format!("http://127.0.0.1:{port}"),
        retry_policy,
        default_headers: vec![("Authorization".to_owned(), CREDENTIAL.to_owned())],
        ..HttpClientOptions::default()
    })
    .expect("a client")
}

/// Parse `input` as `T`, checking on the way that neither `Debug` prints a
/// credential nor an error the refused value.
pub fn parse<T>(input: &Value) -> Result<Value, Value>
where
    T: FromInput + Serialize + DeserializeOwned + Debug,
{
    match parse_input::<T>(input, &[]) {
        Ok(value) => {
            let shown: String = format!("{value:?}{value:#?}");
            assert!(!shown.contains(SECRET), "Debug prints a credential");
            Ok(serde_json::to_value(value).expect("dumps"))
        }
        Err(ValidateError::Fields(items)) => {
            let shown: String = serde_json::from_value::<T>(input.clone())
                .expect_err("refused")
                .to_string();
            assert!(
                !shown.contains(MARKER),
                "the error repeats a value: {shown}"
            );
            Err(items
                .iter()
                .map(|item| {
                    let loc: Vec<Value> = item
                        .loc
                        .iter()
                        .map(|segment| match segment {
                            Loc::Key(key) => Value::from(key.as_str()),
                            Loc::Index(index) => Value::from(*index),
                        })
                        .collect();
                    json!([item.error_type, loc, item.msg])
                })
                .collect())
        }
        Err(other) => panic!("unexpected {other:?}"),
    }
}

/// Call every operation as recorded: the same request, byte for byte, and
/// the same result. Answers the operations whose route Python writes with two
/// leading slashes, which loses its first segment.
pub async fn check_calls<F>(data: &Value, call: F) -> Vec<String>
where
    F: AsyncFn(HttpClient, &str, &Value) -> Outcome,
{
    let policy: RetryPolicy = RetryPolicy {
        max_attempts: std::num::NonZeroU32::MIN,
        ..RetryPolicy::default()
    };
    let mut collapsed: Vec<String> = Vec::new();
    for case in data["calls"].as_array().expect("calls") {
        let name: &str = text(case, "method");
        let path: &str = text(case, "path");
        let reply: Value = json!({
            "status": 200,
            "headers": [["content-type", "application/json"]],
            "body": case["reply"],
        });
        let server: FakeHttp = FakeHttp::start(&json!({ path: [reply] })).await;
        let http: HttpClient = http_client(server.port, policy.clone());
        let outcome: Outcome = Box::pin(call(http, name, &case["args"])).await;
        assert_eq!(
            server.requests(),
            json!({ path: [case["request"]] }),
            "{name} {}",
            case["args"]
        );
        assert_eq!(outcome.expect(name), case["result"], "{name}");
        if let Some(target) = case.get("python_target") {
            assert_ne!(*target, case["request"]["target"]);
            collapsed.push(name.to_owned());
        }
    }
    collapsed.dedup();
    collapsed
}

/// Fail every recorded call with a `503`, under a policy of three attempts:
/// only the ones the provider recognizes are sent again. Answers the
/// operations that were never sent twice.
pub async fn check_repetitions<F>(data: &Value, call: F) -> Vec<String>
where
    F: AsyncFn(HttpClient, &str, &Value) -> Outcome,
{
    let policy: RetryPolicy = RetryPolicy {
        backoff_initial_seconds: 0.0,
        ..RetryPolicy::default()
    };
    let mut attempts: Vec<(String, usize)> = Vec::new();
    for case in data["calls"].as_array().expect("calls") {
        let name: &str = text(case, "method");
        let path: &str = text(case, "path");
        let replies: Vec<Value> = vec![json!({ "status": 503, "body": "" }); 3];
        let server: FakeHttp = FakeHttp::start(&json!({ path: replies })).await;
        let http: HttpClient = http_client(server.port, policy.clone());
        let outcome: Outcome = Box::pin(call(http, name, &case["args"])).await;
        assert_eq!(outcome.expect_err(name).status(), Some(503), "{name}");
        let sent: usize = server.requests()[path].as_array().expect("requests").len();
        let expected: usize = if case["repeats"] == true { 3 } else { 1 };
        assert_eq!(sent, expected, "{name} {}", case["args"]);
        match attempts.last_mut() {
            Some((last, most)) if last == name => *most = sent.max(*most),
            _ => attempts.push((name.to_owned(), sent)),
        }
    }
    attempts
        .into_iter()
        .filter_map(|(name, most)| (most == 1).then_some(name))
        .collect()
}

/// Parse every recorded object of every type: the same dump, or the same
/// errors. Answers how many types there are.
pub fn check_types(data: &Value, parser: fn(&str) -> Parser) -> usize {
    let types: &Vec<Value> = data["types"].as_array().expect("types");
    let mut wrong: Vec<String> = Vec::new();
    for entry in types {
        let name: &str = text(entry, "type");
        for case in entry["cases"].as_array().expect("cases") {
            let input: &Value = &case["input"];
            let expected: Result<Value, Value> = match case.get("errors") {
                Some(errors) => Err(as_rust_writes(errors)),
                None => Ok(case.get("dump").unwrap_or(input).clone()),
            };
            let found: Result<Value, Value> = parser(name)(input);
            if found != expected {
                wrong.push(format!("{name} {input}\n  {found:?}\n  {expected:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
    types.len()
}

/// The errors where Rust differs on purpose: an enum inside a union, whose
/// location in Pydantic is the name of the Python validator, and a `bytes`
/// field, which is base64 text and so a `String`.
fn as_rust_writes(errors: &Value) -> Value {
    errors
        .as_array()
        .expect("errors")
        .iter()
        .map(|error| {
            let mut error: Value = error.clone();
            if error[0] == "bytes_type" {
                error[0] = Value::from("string_type");
                error[2] = Value::from("Input should be a valid string");
            }
            for segment in error[1].as_array_mut().expect("loc") {
                if segment
                    .as_str()
                    .is_some_and(|text| text.contains("str-enum["))
                {
                    *segment = Value::from("enum");
                }
            }
            error
        })
        .collect()
}
