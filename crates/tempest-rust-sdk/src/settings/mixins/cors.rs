//! `CorsSettings`: the CORS middleware configuration.

use fancy_regex::Regex;

use crate::settings::Settings;

/// Origins no deployment trusts, used to test `CORS_ORIGIN_REGEX`.
///
/// `.invalid` is reserved by RFC 2606, so a regex that fully matches one
/// of these accepts origins its author never listed (`.*`, `https://.*`).
const CORS_PROBE_ORIGINS: [&str; 2] = [
    "https://tempest-cors-probe.invalid",
    "http://tempest-cors-probe.invalid",
];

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
    /// Whether `CORS_ORIGIN_REGEX` fully matches an origin nobody listed.
    ///
    /// A regex that does not compile is left to the middleware, which
    /// refuses it, as the Python check leaves it to Starlette. The regex
    /// is compiled by `fancy-regex`, the engine of
    /// [`CorsLayer`](crate::api::CorsLayer), which has look-around and
    /// backreferences as Python's `re`: a pattern the layer accepts is the
    /// pattern judged here.
    fn regex_accepts_arbitrary_origins(&self) -> bool {
        Regex::new(&format!(r"\A(?:{})\z", self.cors_origin_regex)).is_ok_and(|pattern| {
            CORS_PROBE_ORIGINS
                .iter()
                .any(|origin| pattern.is_match(origin).unwrap_or(false))
        })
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
        if !self.cors_origin_regex.is_empty() && self.regex_accepts_arbitrary_origins() {
            violations.push(
                "CORS_ALLOW_CREDENTIALS: true with a CORS_ORIGIN_REGEX that accepts arbitrary \
                 origins (anchor it to your domains)"
                    .to_owned(),
            );
        }
        violations
    }
}
