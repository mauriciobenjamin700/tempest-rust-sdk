//! `CorsSettings`: the CORS middleware configuration.

use std::net::IpAddr;

use fancy_regex::Regex;
use indexmap::IndexSet;

use crate::settings::Settings;

/// Origins no deployment trusts, used to test `CORS_ORIGIN_REGEX`.
///
/// `.invalid` is reserved by RFC 2606, so a regex that fully matches one
/// of these accepts origins its author never listed (`.*`, `https://.*`).
const CORS_PROBE_ORIGINS: [&str; 4] = [
    "https://tempest-cors-probe.invalid",
    "http://tempest-cors-probe.invalid",
    "https://evil.com",
    "https://tempest-cors-probe.evil.com",
];

const CORS_PROBE_SUFFIX: &str = ".evil.net";
const CORS_PROBE_PREFIX: &str = "evil";
const CORS_PROBE_TLD: &str = "evil";

fn split_origin(origin: &str) -> Option<(String, String, Option<u16>)> {
    let cleaned: String = origin
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    let (scheme, after_colon) = cleaned.split_once(':')?;
    if scheme.is_empty()
        || !scheme.starts_with(|first: char| first.is_ascii_alphabetic())
        || !scheme.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
    {
        return None;
    }
    let after_slashes: &str = after_colon.strip_prefix("//")?;
    let end: usize = after_slashes
        .find(['/', '?', '#'])
        .unwrap_or(after_slashes.len());
    let netloc: &str = &after_slashes[..end];
    let hostinfo: &str = netloc.rsplit_once('@').map_or(netloc, |(_, tail)| tail);
    let (host, port_text): (&str, Option<&str>) =
        if let Some(bracketed) = hostinfo.strip_prefix('[') {
            let (host, tail) = bracketed.split_once(']')?;
            let port: Option<&str> = match tail {
                "" => None,
                rest => Some(rest.strip_prefix(':')?),
            };
            (host, port)
        } else {
            match hostinfo.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (hostinfo, None),
            }
        };
    if host.is_empty() {
        return None;
    }
    let port: Option<u16> = match port_text {
        None | Some("") => None,
        Some(digits) => {
            if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some(digits.parse::<u16>().ok()?)
        }
    };
    Some((scheme.to_ascii_lowercase(), host.to_lowercase(), port))
}

fn cors_regex_probe_origins(origins: &[String]) -> Vec<String> {
    let mut probes: IndexSet<String> = CORS_PROBE_ORIGINS
        .iter()
        .map(|origin| (*origin).to_owned())
        .collect();
    for origin in origins {
        let Some((scheme, host, port_number)) = split_origin(origin) else {
            continue;
        };
        let port: String = port_number.map_or_else(String::new, |number| format!(":{number}"));
        probes.insert(format!("{scheme}://{host}{CORS_PROBE_SUFFIX}{port}"));
        let labels: Vec<&str> = host.split('.').collect();
        if host.parse::<IpAddr>().is_ok() || labels.len() < 2 {
            continue;
        }
        let registrable: String =
            format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        probes.insert(format!("{scheme}://{CORS_PROBE_PREFIX}{registrable}{port}"));
        let mut swapped: Vec<&str> = labels[..labels.len() - 1].to_vec();
        swapped.push(CORS_PROBE_TLD);
        probes.insert(format!("{scheme}://{}{port}", swapped.join(".")));
    }
    probes.into_iter().collect()
}

/// CORS middleware configuration: the Python `CORSSettings`. Each field
/// reads the variable of the same name in upper case; the lists are JSON
/// (`CORS_ORIGINS='["https://app.example.com"]'`).
///
/// The default `CORS_ORIGINS=["*"]` exists so local development works out
/// of the box. In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) it is refused, and
/// so is `CORS_ALLOW_CREDENTIALS=true` together with `"*"`, with the
/// `"null"` origin, or with a `CORS_ORIGIN_REGEX` that accepts arbitrary
/// origins: the middleware would echo any site's origin with credentials.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::open_origins_in_production)]
pub struct CorsSettings {
    /// `CORS_ORIGINS`: allowed origins; override in production. Default:
    /// `["*"]`.
    #[settings(default = vec!["*".to_owned()])]
    pub cors_origins: Vec<String>,
    /// `CORS_ORIGIN_REGEX`: regex the whole `Origin` must match, for origins
    /// that vary per session (tunnels, preview deploys); empty disables it.
    /// Default: `""`.
    #[settings(default)]
    pub cors_origin_regex: String,
    /// `CORS_ALLOW_CREDENTIALS`: allow cookies and auth headers
    /// cross-origin. Default: `false`.
    #[settings(default)]
    pub cors_allow_credentials: bool,
    /// `CORS_ALLOW_METHODS`: verbs the preflight accepts. Default: `["*"]`.
    #[settings(default = vec!["*".to_owned()])]
    pub cors_allow_methods: Vec<String>,
    /// `CORS_ALLOW_HEADERS`: request headers the preflight accepts.
    /// Default: `["*"]`.
    #[settings(default = vec!["*".to_owned()])]
    pub cors_allow_headers: Vec<String>,
    /// `CORS_EXPOSE_HEADERS`: headers exposed to browser JavaScript.
    /// Default: `["X-Request-ID"]`.
    #[settings(default = vec!["X-Request-ID".to_owned()])]
    pub cors_expose_headers: Vec<String>,
    /// `CORS_MAX_AGE`: seconds the browser may cache the preflight.
    /// Default: `600`.
    #[settings(default = 600, ge = 0)]
    pub cors_max_age: i64,
}

impl CorsSettings {
    /// The first untrusted probe origin `CORS_ORIGIN_REGEX` fully matches,
    /// if any.
    ///
    /// A regex that does not compile is left to the middleware, which
    /// refuses it, as the Python check leaves it to Starlette.
    fn matched_arbitrary_origin(&self) -> Option<String> {
        let pattern: Regex = Regex::new(&format!(r"\A(?:{})\z", self.cors_origin_regex)).ok()?;
        cors_regex_probe_origins(&self.cors_origins)
            .into_iter()
            .find(|origin| pattern.is_match(origin).unwrap_or(false))
    }

    /// Refuse wildcard and credential-reflecting origins in production.
    fn open_origins_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        let wildcard: bool = self.cors_origins.iter().any(|origin| origin == "*");
        if wildcard {
            violations.push(
                "CORS_ORIGINS: contains \"*\" (list the trusted frontend origins)".to_owned(),
            );
        }
        if !self.cors_allow_credentials {
            return violations;
        }
        if wildcard {
            violations.push(
                "CORS_ALLOW_CREDENTIALS: true with \"*\" in CORS_ORIGINS (every origin is echoed \
                 back with credentials)"
                    .to_owned(),
            );
        }
        if self.cors_origins.iter().any(|origin| origin == "null") {
            violations.push(
                "CORS_ALLOW_CREDENTIALS: true with \"null\" in CORS_ORIGINS (any sandboxed \
                 document sends that origin)"
                    .to_owned(),
            );
        }
        if !self.cors_origin_regex.is_empty()
            && let Some(matched) = self.matched_arbitrary_origin()
        {
            violations.push(format!(
                "CORS_ALLOW_CREDENTIALS: true with a CORS_ORIGIN_REGEX that accepts arbitrary \
                 origins such as {matched} (anchor it to your domains)"
            ));
        }
        violations
    }
}
