//! The upgrade request and the check of its answer (RFC 6455, section 4.1).
//!
//! `reqwest` opens the connection, so `wss://` gets the TLS, the certificate
//! roots and the crypto provider of every other client of the SDK, and the
//! `WebSocket` crate needs no TLS of its own.

use reqwest::header::{
    CONNECTION, HeaderMap, HeaderName, HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS,
    SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Upgraded, Url};
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

use super::{ZapStreamError, ZapStreamOptions};
use crate::integrations::messaging::zap::ZAP_API_KEY_HEADER;

/// Headers the handshake writes itself.
const RESERVED: [&str; 8] = [
    "connection",
    "host",
    "sec-websocket-accept",
    "sec-websocket-extensions",
    "sec-websocket-key",
    "sec-websocket-protocol",
    "sec-websocket-version",
    "upgrade",
];

/// Open the connection of `options` and upgrade it.
pub(super) async fn upgrade(options: &ZapStreamOptions) -> Result<Upgraded, ZapStreamError> {
    let (url, secure): (Url, bool) = http_url(&options.url)?;
    let key: String = generate_key();
    let mut headers: HeaderMap = caller_headers(options)?;
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));
    headers.insert(SEC_WEBSOCKET_KEY, header_value("sec-websocket-key", &key)?);
    let mut builder = Client::builder().redirect(Policy::none()).http1_only();
    if !secure {
        builder = builder.no_proxy();
    }
    let response: Response = builder
        .build()
        .map_err(connect_error)?
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(connect_error)?;
    check(&response, &key)?;
    response.upgrade().await.map_err(connect_error)
}

/// The failure without its URL, which may carry a credential.
fn connect_error(error: reqwest::Error) -> ZapStreamError {
    ZapStreamError::Connect(error.without_url())
}

/// The `http(s)` URL of a `ws(s)` one, and whether it is secure.
fn http_url(url: &str) -> Result<(Url, bool), ZapStreamError> {
    let refused = |reason: &str| ZapStreamError::Config(format!("invalid WebSocket URL: {reason}"));
    let mut parsed: Url = Url::parse(url).map_err(|error| refused(&error.to_string()))?;
    let secure: bool = match parsed.scheme() {
        "ws" => false,
        "wss" => true,
        _ => return Err(refused("scheme isn't ws or wss")),
    };
    if parsed
        .fragment()
        .is_some_and(|fragment| !fragment.is_empty())
    {
        return Err(refused("fragment identifier is meaningless"));
    }
    parsed
        .set_scheme(if secure { "https" } else { "http" })
        .map_err(|()| refused("scheme isn't ws or wss"))?;
    Ok((parsed, secure))
}

/// The key and the extra headers. An extra one of the same name replaces.
fn caller_headers(options: &ZapStreamOptions) -> Result<HeaderMap, ZapStreamError> {
    let mut headers: HeaderMap = HeaderMap::new();
    let own: (&str, &str) = (ZAP_API_KEY_HEADER, &options.x_api_key);
    let extra = options
        .extra_headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    for (name, value) in std::iter::once(own).chain(extra) {
        let parsed: HeaderName = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| ZapStreamError::Config("invalid header name".to_owned()))?;
        if RESERVED.contains(&parsed.as_str()) {
            return Err(ZapStreamError::Config(format!(
                "the {parsed} header belongs to the handshake"
            )));
        }
        let value: HeaderValue = header_value(parsed.as_str(), value)?;
        headers.insert(parsed, value);
    }
    Ok(headers)
}

/// A header value no `Debug` prints.
fn header_value(name: &str, value: &str) -> Result<HeaderValue, ZapStreamError> {
    let mut value: HeaderValue = HeaderValue::from_str(value)
        .map_err(|_| ZapStreamError::Config(format!("invalid value for the {name} header")))?;
    value.set_sensitive(true);
    Ok(value)
}

/// Check the answer to the upgrade, in the order of Python's `websockets`.
fn check(response: &Response, key: &str) -> Result<(), ZapStreamError> {
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(ZapStreamError::Status(response.status().as_u16()));
    }
    let headers: &HeaderMap = response.headers();
    let refused = |message: &str| Err(ZapStreamError::Handshake(message.to_owned()));
    match tokens(headers, &CONNECTION).as_slice() {
        [] => return refused("missing Connection header"),
        tokens if !tokens.iter().any(|token| token == "upgrade") => {
            return refused("invalid Connection header");
        }
        _ => {}
    }
    match tokens(headers, &UPGRADE).as_slice() {
        [] => return refused("missing Upgrade header"),
        [token] if token == "websocket" => {}
        _ => return refused("invalid Upgrade header"),
    }
    let mut accepted = headers.get_all(SEC_WEBSOCKET_ACCEPT).iter();
    match (accepted.next(), accepted.next()) {
        (None, _) => return refused("missing Sec-WebSocket-Accept header"),
        (Some(accept), None)
            if accept.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes() => {}
        _ => return refused("invalid Sec-WebSocket-Accept header"),
    }
    if headers.contains_key(SEC_WEBSOCKET_EXTENSIONS) {
        return refused("no extensions supported");
    }
    if headers.contains_key(SEC_WEBSOCKET_PROTOCOL) {
        return refused("no subprotocols supported");
    }
    Ok(())
}

/// The comma-separated tokens of every `name` header, in lowercase.
fn tokens(headers: &HeaderMap, name: &HeaderName) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}
