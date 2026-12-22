//! One call of a tool to the route behind it: `FastMCP`'s request director
//! and Python's `mcp._routes`.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use indexmap::IndexMap;
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Map, Value};
use tower::Service;

use super::handler::{Refusal, timed_out};
use super::route_schema::{Location, Target};
use crate::python::{quote, repr_str};
use crate::schemas::link_headers::unquote;

/// The largest answer of a route a tool returns.
const MAX_ROUTE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// How many times a path value may be percent-encoded.
const MAX_PATH_DECODINGS: usize = 8;

/// The headers of the MCP request that belong to it alone, `FastMCP`'s
/// list and what negotiates the answer. The credentials among them travel
/// when they are in `forward_headers`.
const OWN_HEADERS: [&str; 22] = [
    "accept",
    "accept-encoding",
    "authorization",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "cookie",
    "expect",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "range",
    "te",
    "transfer-encoding",
    "upgrade",
];

/// A route a tool calls.
pub(super) struct RouteTool {
    pub(super) router: Router,
    pub(super) method: Method,
    pub(super) path: String,
    pub(super) targets: IndexMap<String, Target>,
    pub(super) sends_empty_body: bool,
    /// Whether the declared answer goes under `result`.
    pub(super) wraps: bool,
    pub(super) forward_headers: Arc<BTreeSet<String>>,
    pub(super) timeout: Duration,
}

/// Why a call never reached its route. None of it goes to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadCall {
    MissingPathParameter,
    DotSegment,
    Encoding,
    InvalidHeader,
    InvalidUri,
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// One value as part of a path segment. A `.` or `..` is refused however
/// many times it was encoded, so a value never moves the call to another
/// route.
fn path_scalar(value: &Value) -> Result<String, BadCall> {
    let text: String = scalar(value);
    let mut decoded: String = text.clone();
    for _ in 0..MAX_PATH_DECODINGS {
        if decoded
            .split(['/', '\\'])
            .any(|part| matches!(part, "." | ".."))
        {
            return Err(BadCall::DotSegment);
        }
        let next: String = unquote(&decoded);
        if next == decoded {
            return Ok(quote(&text, b"").replace('.', "%2E"));
        }
        decoded = next;
    }
    Err(BadCall::Encoding)
}

/// `value` in the `simple` style, each piece through `encode`.
fn simple(
    value: &Value,
    explode: bool,
    encode: impl Fn(&Value) -> Result<String, BadCall>,
) -> Result<String, BadCall> {
    let pieces: Vec<String> = match value {
        Value::Array(items) => items.iter().map(encode).collect::<Result<_, _>>()?,
        Value::Object(entries) => entries
            .iter()
            .map(|(key, value)| {
                let separator: char = if explode { '=' } else { ',' };
                Ok(format!(
                    "{}{separator}{}",
                    encode(&Value::String(key.clone()))?,
                    encode(value)?
                ))
            })
            .collect::<Result<_, BadCall>>()?,
        other => return encode(other),
    };
    Ok(pieces.join(","))
}

fn query_pairs(name: &str, value: &Value, explode: bool, delimiter: char) -> Vec<(String, String)> {
    let joined = |pieces: Vec<String>| -> Vec<(String, String)> {
        if pieces.is_empty() {
            return Vec::new();
        }
        vec![(name.to_owned(), pieces.join(&delimiter.to_string()))]
    };
    match value {
        Value::Array(items) if explode => items
            .iter()
            .map(|item| (name.to_owned(), scalar(item)))
            .collect(),
        Value::Array(items) => joined(items.iter().map(scalar).collect()),
        Value::Object(entries) if explode => entries
            .iter()
            .map(|(key, value)| (key.clone(), scalar(value)))
            .collect(),
        Value::Object(entries) => joined(
            entries
                .iter()
                .flat_map(|(key, value)| [key.clone(), scalar(value)])
                .collect(),
        ),
        other => vec![(name.to_owned(), scalar(other))],
    }
}

/// The request under construction.
#[derive(Default)]
struct Draft {
    path: String,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    cookies: Vec<String>,
    properties: Map<String, Value>,
    body: Option<Value>,
}

impl Draft {
    fn set(&mut self, target: &Target, argument: &str, value: Value) -> Result<(), BadCall> {
        match target {
            Target::Property { nullable } | Target::Body { nullable }
                if value.is_null() && !nullable => {}
            Target::Property { .. } => {
                self.properties.insert(argument.to_owned(), value);
            }
            Target::Body { .. } => self.body = Some(value),
            Target::Parameter { .. } if value.is_null() => {}
            Target::Parameter {
                location,
                name,
                explode,
                delimiter,
            } => match location {
                Location::Path => {
                    let segment: String = simple(&value, *explode, path_scalar)?;
                    self.path = self.path.replace(&format!("{{{name}}}"), &segment);
                }
                Location::Query => {
                    self.query
                        .extend(query_pairs(name, &value, *explode, *delimiter));
                }
                Location::Header => {
                    let text: String = simple(&value, *explode, |value| Ok(scalar(value)))?;
                    self.headers.insert(
                        HeaderName::try_from(name.as_str()).map_err(|_| BadCall::InvalidHeader)?,
                        HeaderValue::from_str(&text).map_err(|_| BadCall::InvalidHeader)?,
                    );
                }
                Location::Cookie => {
                    let text: String = scalar(&value);
                    if text.contains(|character: char| {
                        matches!(character, ';' | ',') || character.is_whitespace()
                    }) {
                        return Err(BadCall::InvalidHeader);
                    }
                    self.cookies.push(format!("{name}={text}"));
                }
            },
        }
        Ok(())
    }

    fn uri(&self) -> String {
        let query: Vec<String> = self
            .query
            .iter()
            .map(|(name, value)| format!("{}={}", quote(name, b""), quote(value, b"")))
            .collect();
        if query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, query.join("&"))
        }
    }
}

impl RouteTool {
    /// The headers of the caller over what the arguments set.
    ///
    /// The credentials are the caller's or none: an argument never stands
    /// for them.
    fn carry(&self, headers: &mut HeaderMap, caller: &HeaderMap) {
        for name in caller.keys() {
            let is_own: bool =
                OWN_HEADERS.contains(&name.as_str()) || name.as_str().starts_with("mcp-");
            if !is_own && !headers.contains_key(name) {
                for value in caller.get_all(name) {
                    headers.append(name.clone(), value.clone());
                }
            }
        }
        let host: HeaderName = HOST;
        for name in self
            .forward_headers
            .iter()
            .filter_map(|name| HeaderName::try_from(name.as_str()).ok())
            .chain([host])
        {
            headers.remove(&name);
            for value in caller.get_all(&name) {
                headers.append(name.clone(), value.clone());
            }
        }
    }

    fn request(
        &self,
        mut arguments: Map<String, Value>,
        caller: &Parts,
    ) -> Result<Request, BadCall> {
        let mut draft: Draft = Draft {
            path: self.path.clone(),
            ..Draft::default()
        };
        for (argument, target) in &self.targets {
            if let Some(value) = arguments.shift_remove(argument) {
                draft.set(target, argument, value)?;
            } else if matches!(
                target,
                Target::Parameter {
                    location: Location::Path,
                    ..
                }
            ) {
                return Err(BadCall::MissingPathParameter);
            }
        }
        if draft.path.contains('{') {
            return Err(BadCall::MissingPathParameter);
        }
        let uri: String = draft.uri();
        let body: Option<Value> = draft.body.take().or_else(|| {
            (self.sends_empty_body || !draft.properties.is_empty())
                .then(|| Value::Object(std::mem::take(&mut draft.properties)))
        });
        let mut headers: HeaderMap = draft.headers;
        if !draft.cookies.is_empty() {
            headers.insert(
                COOKIE,
                HeaderValue::from_str(&draft.cookies.join("; "))
                    .map_err(|_| BadCall::InvalidHeader)?,
            );
        }
        self.carry(&mut headers, &caller.headers);
        let body: Bytes = body.map_or_else(Bytes::new, |body| {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Bytes::from(body.to_string())
        });
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
        let mut request: Request = Request::builder()
            .method(self.method.clone())
            .uri(uri)
            .body(Body::from(body))
            .map_err(|_| BadCall::InvalidUri)?;
        *request.headers_mut() = headers;
        if let Some(peer) = caller.extensions.get::<ConnectInfo<SocketAddr>>() {
            request.extensions_mut().insert(*peer);
        }
        Ok(request)
    }

    fn result(&self, body: &Bytes) -> CallToolResult {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            let text: String = String::from_utf8_lossy(body).into_owned();
            return CallToolResult::success(vec![ContentBlock::text(text)]);
        };
        let structured: Value = if self.wraps || !value.is_object() {
            let mut wrapped: Map<String, Value> = Map::new();
            wrapped.insert("result".to_owned(), value);
            Value::Object(wrapped)
        } else {
            value
        };
        let mut result: CallToolResult =
            CallToolResult::success(vec![ContentBlock::text(structured.to_string())]);
        result.structured_content = Some(structured);
        result
    }

    /// Call the route as the MCP caller. A status other than a success says
    /// nothing but the name of the tool, as in Python.
    pub(super) async fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
        caller: &Parts,
    ) -> Result<CallToolResult, Refusal> {
        let failed = || Refusal(format!("Error calling tool {}", repr_str(name)));
        let request: Request = self.request(arguments, caller).map_err(|reason| {
            tracing::warn!(tool = name, ?reason, "an MCP call does not fit its route");
            failed()
        })?;
        let mut router: Router = self.router.clone();
        let answering = async {
            let response: Result<Response, Infallible> = router.call(request).await;
            let response: Response = match response {
                Ok(response) => response,
                Err(never) => match never {},
            };
            let status: StatusCode = response.status();
            to_bytes(response.into_body(), MAX_ROUTE_RESPONSE_BYTES)
                .await
                .map(|body| (status, body))
        };
        match tokio::time::timeout(self.timeout, answering).await {
            Err(_) => Err(timed_out(name, self.timeout)),
            Ok(Err(_)) => {
                tracing::warn!(tool = name, "the answer of a route could not be read");
                Err(failed())
            }
            Ok(Ok((status, _))) if !status.is_success() => {
                tracing::warn!(
                    tool = name,
                    status = status.as_u16(),
                    "a route refused an MCP call"
                );
                Err(failed())
            }
            Ok(Ok((_, body))) => Ok(self.result(&body)),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{BadCall, path_scalar, query_pairs, simple};

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn a_path_value_never_climbs() {
        assert_eq!(
            path_scalar(&json!("a.b/c d")),
            Ok("a%2Eb%2Fc%20d".to_owned())
        );
        assert_eq!(path_scalar(&json!(7)), Ok("7".to_owned()));
        for climbing in ["..", "a/../b", "%2e%2e", "%252e%252e", "..\\x"] {
            assert_eq!(path_scalar(&json!(climbing)), Err(BadCall::DotSegment));
        }
        let nested: String = (0..12).fold("%2e".to_owned(), |text, _| text.replace('%', "%25"));
        assert_eq!(path_scalar(&json!(nested)), Err(BadCall::Encoding));
    }

    #[test]
    fn lists_and_objects_follow_the_declared_style() {
        let list: Value = json!(["a", 1, true]);
        assert_eq!(
            query_pairs("t", &list, true, ','),
            [pair("t", "a"), pair("t", "1"), pair("t", "true")]
        );
        assert_eq!(query_pairs("t", &list, false, '|'), [pair("t", "a|1|true")]);
        assert_eq!(query_pairs("t", &json!([]), false, ','), []);
        let object: Value = json!({"r": 1, "g": 2});
        assert_eq!(
            query_pairs("t", &object, true, ','),
            [pair("r", "1"), pair("g", "2")]
        );
        assert_eq!(
            query_pairs("t", &object, false, ','),
            [pair("t", "r,1,g,2")]
        );
        assert_eq!(simple(&object, true, path_scalar), Ok("r=1,g=2".to_owned()));
        assert_eq!(simple(&list, false, path_scalar), Ok("a,1,true".to_owned()));
    }
}
