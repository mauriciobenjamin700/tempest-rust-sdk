//! Trusted client-IP resolution.
//!
//! Reading the leftmost entry of `X-Forwarded-For` is a security hole: the
//! header is client-controlled, so a caller can claim any address. These
//! helpers trust a **single** header the edge proxy sets itself (Nginx
//! `proxy_set_header X-Real-IP $remote_addr`) and fall back to the
//! transport peer, axum's [`ConnectInfo`].

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap};

use crate::python;

const UNKNOWN: &str = "unknown";

/// Prefix of an IPv4-mapped IPv6 address in its canonical text form.
pub const IPV4_MAPPED_PREFIX: &str = "::ffff:";

/// `value` as a canonical IP address, or `None`.
///
/// Python's `ipaddress.ip_address(value.strip())` rendered back to text:
/// IPv6 compressed and lowercase, an IPv4-mapped address with the IPv4
/// part dotted (`::ffff:1.2.3.4`), and an IPv6 zone (`fe80::1%eth0`)
/// kept. Anything that is not exactly one address (a list, a port, a
/// hostname) is `None`.
///
/// ```
/// use tempest_rust_sdk::api::parse_client_ip;
///
/// assert_eq!(parse_client_ip(" 2001:0db8::1 ").as_deref(), Some("2001:db8::1"));
/// assert_eq!(parse_client_ip("1.2.3.4, 5.6.7.8"), None);
/// ```
#[must_use]
pub fn parse_client_ip(value: &str) -> Option<String> {
    let stripped: &str = python::strip(value);
    if let Some((address, zone)) = stripped.split_once('%') {
        if zone.is_empty() || zone.contains('%') {
            return None;
        }
        let parsed: Ipv6Addr = address.parse().ok()?;
        return Some(format!("{parsed}%{zone}"));
    }
    stripped
        .parse::<IpAddr>()
        .ok()
        .map(|address| address.to_string())
}

/// Resolve the client IP of a request from its headers and extensions.
///
/// Python's `get_client_ip_from_scope`, with the scope split into what
/// axum keeps it in: pass `request.headers()` and `request.extensions()`,
/// or the same two fields of the request `Parts` in an extractor.
///
/// `trusted_header` names the single edge-set header to trust
/// (case-insensitive). The first non-empty value of that header is used
/// when it is one IP address; otherwise the transport peer from
/// [`ConnectInfo<SocketAddr>`] is, and `"unknown"` when there is none
/// (a router served without `into_make_service_with_connect_info`).
///
/// ```
/// use std::net::SocketAddr;
/// use axum::extract::ConnectInfo;
/// use axum::http::Request;
/// use tempest_rust_sdk::api::get_client_ip_from_scope;
///
/// let mut request: Request<()> = Request::builder().header("x-real-ip", "9.9.9.9").body(()).unwrap();
/// request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 5000))));
/// assert_eq!(get_client_ip_from_scope(request.headers(), request.extensions(), Some("X-Real-IP")), "9.9.9.9");
/// assert_eq!(get_client_ip_from_scope(request.headers(), request.extensions(), None), "10.0.0.1");
/// ```
#[must_use]
pub fn get_client_ip_from_scope(
    headers: &HeaderMap,
    extensions: &Extensions,
    trusted_header: Option<&str>,
) -> String {
    if let Some(name) = trusted_header.filter(|name| !name.is_empty())
        && let Some(raw) = headers
            .get_all(name.to_ascii_lowercase().as_str())
            .iter()
            .find(|raw| !raw.is_empty())
        && let Some(parsed) = parse_client_ip(&latin1(raw.as_bytes()))
    {
        return parsed;
    }
    extensions.get::<ConnectInfo<SocketAddr>>().map_or_else(
        || UNKNOWN.to_owned(),
        |ConnectInfo(peer)| peer.ip().to_string(),
    )
}

/// Decode header bytes as Latin-1, as the ASGI server does.
pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}
