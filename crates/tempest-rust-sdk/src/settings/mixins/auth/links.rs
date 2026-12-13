//! The production rule for e-mailed links: the Python
//! `email_link_violation`, with the parts of `urllib.parse.urlsplit` and
//! `ipaddress` it relies on.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::python::strip;

/// Sender domains that can never be a real host, nor their subdomains.
///
/// Ported from `tempest_fastapi_sdk.settings.mixins`'s
/// `_PLACEHOLDER_EMAIL_DOMAINS` (RFC 2606 / RFC 6761).
const PLACEHOLDER_DOMAINS: [&str; 4] = ["example.com", "example.net", "example.org", "localhost"];

/// Reserved top-level domains.
///
/// Ported from `tempest_fastapi_sdk.settings.mixins`'s
/// `_PLACEHOLDER_EMAIL_SUFFIXES` (RFC 2606 / RFC 6761).
const PLACEHOLDER_SUFFIXES: [&str; 4] = [".example", ".invalid", ".localhost", ".test"];

/// The characters `urlsplit` accepts in a scheme after the first letter.
///
/// Ported from `urllib.parse`'s `scheme_chars`.
fn is_scheme_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
}

/// Whether a DNS name can never be a real public host: the Python
/// `is_reserved_domain`.
fn is_reserved_domain(domain: &str) -> bool {
    let lowered: String = strip(domain).to_lowercase();
    let name: &str = lowered.trim_end_matches('.');
    PLACEHOLDER_DOMAINS
        .iter()
        .any(|reserved| name == *reserved || name.ends_with(&format!(".{reserved}")))
        || PLACEHOLDER_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// The scheme and host `urlsplit` reads from `url`, or the message of the
/// `ValueError` it raises.
///
/// Leading C0 controls and spaces go, as do `\t`, `\r` and `\n` anywhere.
/// The scheme is lowercased; the host is the part of the netloc after the
/// last `@`, without the port, unbracketed, and lowercased except for an
/// IPv6 zone. Not ported: the NFKC check of a non-ASCII netloc.
pub(crate) fn split_scheme_host(url: &str) -> Result<(String, Option<String>), String> {
    let cleaned: String = url
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    let mut rest: &str = &cleaned;
    let mut scheme: String = String::new();
    if let Some(colon) = rest.find(':')
        && colon > 0
        && rest.starts_with(|first: char| first.is_ascii_alphabetic())
        && rest[..colon].chars().all(is_scheme_char)
    {
        scheme = rest[..colon].to_ascii_lowercase();
        rest = &rest[colon + 1..];
    }
    let Some(after) = rest.strip_prefix("//") else {
        return Ok((scheme, None));
    };
    let end: usize = after.find(['/', '?', '#']).unwrap_or(after.len());
    let netloc: &str = &after[..end];
    let opens: bool = netloc.contains('[');
    if opens != netloc.contains(']') {
        return Err("Invalid IPv6 URL".to_owned());
    }
    let hostinfo: &str = netloc.rsplit_once('@').map_or(netloc, |(_, tail)| tail);
    if opens {
        check_bracketed_netloc(hostinfo)?;
    }
    let hostname: &str = match hostinfo.split_once('[') {
        Some((_, bracketed)) => bracketed
            .split_once(']')
            .map_or(bracketed, |(head, _)| head),
        None => hostinfo.split_once(':').map_or(hostinfo, |(head, _)| head),
    };
    if hostname.is_empty() {
        return Ok((scheme, None));
    }
    let host: String = match hostname.split_once('%') {
        Some((address, zone)) => format!("{}%{zone}", address.to_lowercase()),
        None => hostname.to_lowercase(),
    };
    Ok((scheme, Some(host)))
}

/// The bracket check `urlsplit` runs on a netloc holding `[` and `]`:
/// `_check_bracketed_netloc`, given the part after the last `@`.
fn check_bracketed_netloc(hostinfo: &str) -> Result<(), String> {
    let hostname: &str = match hostinfo.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err("Invalid IPv6 URL".to_owned());
            }
            let (hostname, port): (&str, &str) =
                bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err("Invalid IPv6 URL".to_owned());
            }
            hostname
        }
        None => hostinfo.split_once(':').map_or(hostinfo, |(head, _)| head),
    };
    check_bracketed_host(hostname)
}

/// `_check_bracketed_host` of `urlsplit`: an `IPvFuture` literal, or an
/// IPv6 address.
fn check_bracketed_host(host: &str) -> Result<(), String> {
    if let Some(future) = host.strip_prefix('v') {
        let valid: bool = future.split_once('.').is_some_and(|(version, rest)| {
            !version.is_empty()
                && version
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
                && !rest.is_empty()
                && !rest.contains('\n')
        });
        return if valid {
            Ok(())
        } else {
            Err("IPvFuture address is invalid".to_owned())
        };
    }
    match parse_ip(host) {
        Some(IpAddr::V6(_)) => Ok(()),
        Some(IpAddr::V4(_)) => Err("An IPv4 address cannot be in brackets".to_owned()),
        None => Err(format!(
            "{} does not appear to be an IPv4 or IPv6 address",
            crate::python::repr_str(host)
        )),
    }
}

/// `ipaddress.ip_address`: an IPv4 address in dotted-quad form, or an IPv6
/// address with an optional non-empty `%zone`.
fn parse_ip(host: &str) -> Option<IpAddr> {
    if let Ok(address) = host.parse::<Ipv4Addr>() {
        return Some(IpAddr::V4(address));
    }
    let address: &str = match host.split_once('%') {
        Some((address, zone)) if !zone.is_empty() && !zone.contains('%') => address,
        Some(_) => return None,
        None => host,
    };
    address.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

/// `is_loopback or is_unspecified` of Python 3.13's `ipaddress`, where an
/// IPv4-mapped IPv6 address answers as its IPv4 address.
fn is_local_address(address: IpAddr) -> bool {
    let local_v4 = |address: Ipv4Addr| address.is_loopback() || address.is_unspecified();
    match address {
        IpAddr::V4(address) => local_v4(address),
        IpAddr::V6(address) => {
            address.is_loopback()
                || address.is_unspecified()
                || address.to_ipv4_mapped().is_some_and(local_v4)
        }
    }
}

/// Parse POSIX `inet_aton` shorthand IPv4 forms (`127.1`, `2130706433`,
/// `0177.0.0.1`, `0x7f.1`) after checking `[0-9a-fx.]+`.
fn parse_ipv4_shorthand(candidate: &str) -> Option<Ipv4Addr> {
    if candidate.is_empty()
        || !candidate
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'x' | b'.'))
    {
        return None;
    }
    let parts: Vec<&str> = candidate.split('.').collect();
    if parts.is_empty() || parts.len() > 4 || parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    let mut values: Vec<u64> = Vec::with_capacity(parts.len());
    for part in parts {
        let value: u64 = if let Some(hex) = part.strip_prefix("0x") {
            if hex.is_empty() {
                return None;
            }
            u64::from_str_radix(hex, 16).ok()?
        } else if part.starts_with('0') && part.len() > 1 {
            u64::from_str_radix(&part[1..], 8).ok()?
        } else {
            part.parse::<u64>().ok()?
        };
        values.push(value);
    }
    let combined: u32 = match values.as_slice() {
        [a] => u32::try_from(*a).ok()?,
        [a, b] if *a <= 0xff && *b <= 0x00ff_ffff => {
            (u32::try_from(*a).ok()? << 24) | u32::try_from(*b).ok()?
        }
        [a, b, c] if *a <= 0xff && *b <= 0xff && *c <= 0xffff => {
            (u32::try_from(*a).ok()? << 24)
                | (u32::try_from(*b).ok()? << 16)
                | u32::try_from(*c).ok()?
        }
        [a, b, c, d] if *a <= 0xff && *b <= 0xff && *c <= 0xff && *d <= 0xff => {
            (u32::try_from(*a).ok()? << 24)
                | (u32::try_from(*b).ok()? << 16)
                | (u32::try_from(*c).ok()? << 8)
                | u32::try_from(*d).ok()?
        }
        _ => return None,
    };
    Some(Ipv4Addr::from(combined))
}

/// Read a URL host as an IP address, including POSIX IPv4 shorthand forms
/// and unwrapping IPv4-mapped IPv6 addresses: Python's `_parse_ip_host`.
fn parse_ip_host(host: &str) -> Option<IpAddr> {
    let lowered: String = strip(host).to_lowercase();
    let candidate: &str = lowered.strip_suffix('.').unwrap_or(&lowered);
    let address: IpAddr =
        parse_ip(candidate).or_else(|| parse_ipv4_shorthand(candidate).map(IpAddr::V4))?;
    match address {
        IpAddr::V6(v6) => Some(v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)),
        IpAddr::V4(_) => Some(address),
    }
}

/// Judge one e-mailed link template for a production deployment: the
/// Python `email_link_violation`.
///
/// `{token}` is replaced before parsing. A template `urlsplit` cannot parse
/// is reported as `"<field>: e-mailed link is not a parseable URL"`. A host
/// nobody else can reach (empty, a loopback or unspecified address,
/// shorthand IPv4 forms included, or a reserved name) or a scheme other
/// than `https` is refused.
pub(super) fn email_link_violation(field: &str, template: &str) -> Option<String> {
    let url: String = strip(template).replace("{token}", "token");
    let Ok((scheme, host)) = split_scheme_host(&url) else {
        return Some(format!("{field}: e-mailed link is not a parseable URL"));
    };
    let host: String = host.unwrap_or_default().to_lowercase();
    let unreachable: bool = host.is_empty()
        || is_reserved_domain(&host)
        || parse_ip_host(&host).is_some_and(is_local_address);
    if unreachable {
        return Some(format!(
            "{field}: e-mailed link points at a local or reserved host"
        ));
    }
    if scheme.to_lowercase() != "https" {
        return Some(format!(
            "{field}: e-mailed link is not https (the token travels in the URL)"
        ));
    }
    None
}
