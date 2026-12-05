//! `ServerSettings`: where the HTTP server binds and how it presents
//! itself.

use crate::python::{repr_str, strip};
use crate::settings::{DocsLocale, PublicScheme, Settings};

/// Header names [`ServerSettings`] refuses as `TRUSTED_IP_HEADER`.
///
/// Proxies append to both rather than overwrite them, so their leftmost
/// content is whatever the client sent.
pub const SPOOFABLE_IP_HEADERS: [&str; 2] = ["x-forwarded-for", "forwarded"];

/// HTTP server bind configuration. Each field reads the variable of the
/// same name in upper case.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) `SERVER_DEBUG` and
/// `SERVER_RELOAD` must be off.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::switches_in_production)]
pub struct ServerSettings {
    /// `SERVER_HOST`: the interface to bind. `127.0.0.1` for an internal
    /// service, `0.0.0.0` only when another origin consumes it. Default:
    /// `127.0.0.1`.
    #[settings(default = "127.0.0.1")]
    pub server_host: String,
    /// `SERVER_PORT`: the TCP port, from 1 to 65535. Default: `8000`.
    #[settings(default = 8000, ge = 1, le = 65535)]
    pub server_port: i64,
    /// `SERVER_RELOAD`: reload on file changes (development only).
    /// Default: `false`.
    #[settings(default)]
    pub server_reload: bool,
    /// `SERVER_DEBUG`: the application debug flag. Default: `false`.
    #[settings(default)]
    pub server_debug: bool,
    /// `TRUSTED_IP_HEADER`: the single header the edge proxy overwrites
    /// with the client address (`x-real-ip`, `cf-connecting-ip`),
    /// lowercased. Empty or absent uses the TCP peer. `X-Forwarded-For`
    /// and `Forwarded` are refused. Default: `None`.
    #[settings(validate = Self::refuse_spoofable_ip_header)]
    pub trusted_ip_header: Option<String>,
    /// `SERVER_PUBLIC_SCHEME`: the scheme the browser uses to reach the
    /// service behind a TLS-terminating proxy: `http`, `https`, or `""` to
    /// keep the connection's. Default: `""`.
    #[settings(default)]
    pub server_public_scheme: PublicScheme,
    /// `API_DOCS_LOCALE`: the language of the bundled routers' OpenAPI
    /// text, matched loosely (`pt_br` and `pt` are `pt-BR`); any language
    /// without a catalog is refused. Default: `en-US`.
    #[settings(default)]
    pub api_docs_locale: DocsLocale,
}

impl ServerSettings {
    /// Lowercase the header name, read an empty one as unset, and refuse
    /// the headers a proxy appends to.
    fn refuse_spoofable_ip_header(value: Option<String>) -> Result<Option<String>, String> {
        let Some(value) = value else {
            return Ok(None);
        };
        let name: String = strip(&value).to_lowercase();
        if name.is_empty() {
            return Ok(None);
        }
        if SPOOFABLE_IP_HEADERS.contains(&name.as_str()) {
            return Err(format!(
                "TRUSTED_IP_HEADER={} is refused: proxies append to this header instead of \
                 overwriting it, so its content is whatever the client sent. Configure the edge \
                 to overwrite a single-hop header (e.g. nginx `proxy_set_header X-Real-IP \
                 $remote_addr`) and name that one, or use the CDN's verified header \
                 (cf-connecting-ip, true-client-ip).",
                repr_str(&name)
            ));
        }
        Ok(Some(name))
    }

    /// Refuse the debug and reload switches in production.
    fn switches_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.server_debug {
            violations
                .push("SERVER_DEBUG: debug mode is on (verbose errors leak internals)".to_owned());
        }
        if self.server_reload {
            violations
                .push("SERVER_RELOAD: uvicorn auto-reload is a development feature".to_owned());
        }
        violations
    }
}
