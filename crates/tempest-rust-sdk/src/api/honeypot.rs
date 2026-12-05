//! Ban an IP the first time it asks for a path only a scanner wants:
//! Python's `HoneypotBanMiddleware`, `BanStore` and `MemoryBanStore`.
//!
//! Every public API receives a steady stream of scanners requesting
//! `/.env`, `/.git/config`, `/wp-admin/` and siblings. No honest client asks
//! for those, so one hit is a reliable signal, far more than anything a rate
//! limiter infers from volume.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use fancy_regex::Regex;
use tokio::time::Instant;
use tower::{Layer, Service};

use super::client_ip::get_client_ip_from_scope;
use super::exempt::PathExemption;
use crate::schemas::link_headers::unquote;

/// Scanner signatures matched against the request **path**, in Python
/// regex syntax and case-insensitive.
///
/// Python's `_HONEYPOT_SOURCES` behind `DEFAULT_HONEYPOT_PATTERNS`, each with
/// a leading `(?i)` for the `re.IGNORECASE` it was compiled with. Grouped as
/// dotfiles and secret files, PHP reconnaissance, CMS and admin panels,
/// backups and dumps at the root, config and credential probes, and paths
/// only known scanners ask for. `.well-known` is deliberately absent, and
/// backup extensions match only at the root or under `/backup/`, so an
/// upload such as `/storage/<bucket>/<uuid>.zip` is not a probe.
pub const DEFAULT_HONEYPOT_PATTERNS: &[&str] = &[
    r"(?i)(?:^|/)\.env(\b|[./~])",
    r"(?i)(?:^|/)\.git(?:/|$)",
    r"(?i)(?:^|/)\.svn(?:/|$)",
    r"(?i)(?:^|/)\.hg(?:/|$)",
    r"(?i)(?:^|/)\.aws(?:/|$)",
    r"(?i)(?:^|/)\.ssh(?:/|$)",
    r"(?i)(?:^|/)\.htaccess\b",
    r"(?i)(?:^|/)\.htpasswd\b",
    r"(?i)(?:^|/)\.DS_Store\b",
    r"(?i)/\.(env|git|svn|aws|ssh|config)\b",
    r"(?i)(?:^|/)php[-_]?info(?:\.php)?(?:/|$)",
    r"(?i)(?:^|/)phpversion(?:\.php)?(?:/|$)",
    r"(?i)(?:^|/)server-(?:status|info)(?:/|$)",
    r"(?i)(?:^|/)info\.php\b",
    r"(?i)(?:^|/)wp-(?:admin|login|content|includes)(?:[/.]|$)",
    r"(?i)(?:^|/)xmlrpc\.php\b",
    r"(?i)(?:^|/)wlwmanifest\.xml\b",
    r"(?i)(?:^|/)phpmyadmin(?:/|$)",
    r"(?i)(?:^|/)pma(?:/|$)",
    r"(?i)(?:^|/)mysql(?:-?admin)?(?:/|$)",
    r"(?i)(?:^|/)administrator(?:/|$)",
    r"(?i)(?:^|/)joomla(?:/|$)",
    r"(?i)(?:^|/)drupal(?:/|$)",
    r"(?i)(?:^|/)magento(?:/|$)",
    r"(?i)(?:^|/)prestashop(?:/|$)",
    r"(?i)(?:^|/)cgi-bin(?:/|$)",
    r"(?i)^/(?:backups?/)?[^/]+\.(?:bak|backup|old|orig|swp|swo|save|dist|sample|sql|sql\.gz|tar(?:\.gz)?|zip|rar|7z)$",
    r"(?i)^/[^/]+~$",
    r"(?i)(?:^|/)config(?:\.json|\.yaml|\.yml|\.ini|\.php|\.bak)",
    r"(?i)^/credentials\b",
    r"(?i)^/secrets?(?:\.|/)",
    r"(?i)(?:^|/)enhancecp\b",
    r"(?i)(?:^|/)psnlink\b",
    r"(?i)(?:^|/)exapi\b",
];

/// Scanner signatures matched against the raw **query string**.
///
/// The PHP-CGI argument-injection probe (`?-d+allow_url_include=1` and its
/// soft-hyphen variant `?%ADd+...`), anchored to the start of the query so a
/// value that merely contains the text never matches.
pub const DEFAULT_HONEYPOT_QUERY_PATTERNS: &[&str] = &[r"(?i)^(?:-|%2d|%ad)d(?:\+|%20)"];

/// Seconds a ban lasts by default: 24 hours.
pub const DEFAULT_BAN_SECONDS: u64 = 86_400;

const PY_WORD: &str = r"\p{L}\p{N}_";

const PY_WORD_CLASS: &str = r"[\p{L}\p{N}_]";

const PY_NON_WORD_CLASS: &str = r"[^\p{L}\p{N}_]";

const PY_BOUNDARY: &str =
    r"(?:(?<=[\p{L}\p{N}_])(?![\p{L}\p{N}_])|(?<![\p{L}\p{N}_])(?=[\p{L}\p{N}_]))";

const PY_NON_BOUNDARY: &str =
    r"(?:(?<=[\p{L}\p{N}_])(?=[\p{L}\p{N}_])|(?<![\p{L}\p{N}_])(?![\p{L}\p{N}_]))";

const PY_SPACE: &str = r"\s\x1c-\x1f";

const PY_SPACE_CLASS: &str = r"[\s\x1c-\x1f]";

const REFUSAL_BODY: &str = r#"{"detail": "Forbidden"}"#;

const UNKNOWN_IP: &str = "unknown";

/// A pattern in Python `re` syntax, rewritten for `fancy-regex`.
///
/// Outside a character class, `\b` and `\B` become look-arounds over
/// Python's word characters (`\w` is `[\p{L}\p{N}_]` there, so a combining
/// mark ends a word), `\w`/`\W` that class, `$` "end, or before a final
/// newline", and `\Z` the end. `\s` gains the `\x1c`-`\x1f` separators in
/// and out of a class. Everything else is passed through.
fn python_regex(source: &str) -> String {
    let mut translated: String = String::with_capacity(source.len() * 2);
    let mut characters = source.chars().peekable();
    let mut in_class: bool = false;
    let mut class_start: bool = false;
    while let Some(character) = characters.next() {
        let at_class_start: bool = class_start;
        class_start = false;
        match character {
            '\\' => {
                let Some(escaped) = characters.next() else {
                    translated.push('\\');
                    break;
                };
                match (escaped, in_class) {
                    ('b', false) => translated.push_str(PY_BOUNDARY),
                    ('B', false) => translated.push_str(PY_NON_BOUNDARY),
                    ('w', false) => translated.push_str(PY_WORD_CLASS),
                    ('W', false) => translated.push_str(PY_NON_WORD_CLASS),
                    ('w', true) => translated.push_str(PY_WORD),
                    ('b', true) => translated.push_str(r"\x08"),
                    ('s', false) => translated.push_str(PY_SPACE_CLASS),
                    ('s', true) => translated.push_str(PY_SPACE),
                    ('Z', false) => translated.push_str(r"\z"),
                    (other, _) => {
                        translated.push('\\');
                        translated.push(other);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                class_start = true;
                translated.push('[');
                if characters.peek() == Some(&'^') {
                    translated.push('^');
                    characters.next();
                }
            }
            ']' if in_class && !at_class_start => {
                in_class = false;
                translated.push(']');
            }
            ']' if in_class => translated.push_str(r"\]"),
            '$' if !in_class => translated.push_str(r"(?=\n?\z)"),
            other => translated.push(other),
        }
    }
    translated
}

/// A honeypot pattern that does not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidHoneypotPattern {
    /// The pattern as given.
    pub pattern: String,
    /// The regex engine's message.
    pub message: String,
}

impl fmt::Display for InvalidHoneypotPattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid honeypot pattern {:?}: {}",
            self.pattern, self.message
        )
    }
}

impl Error for InvalidHoneypotPattern {}

fn compile<I, P>(sources: I) -> Result<Vec<Regex>, InvalidHoneypotPattern>
where
    I: IntoIterator<Item = P>,
    P: AsRef<str>,
{
    sources
        .into_iter()
        .map(|source| {
            let source: &str = source.as_ref();
            Regex::new(&python_regex(source)).map_err(|error| InvalidHoneypotPattern {
                pattern: source.to_owned(),
                message: error.to_string(),
            })
        })
        .collect()
}

static DEFAULT_PATH_REGEXES: LazyLock<Arc<[Regex]>> = LazyLock::new(|| {
    compile(DEFAULT_HONEYPOT_PATTERNS)
        .unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
        .into()
});

static DEFAULT_QUERY_REGEXES: LazyLock<Arc<[Regex]>> = LazyLock::new(|| {
    compile(DEFAULT_HONEYPOT_QUERY_PATTERNS)
        .unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
        .into()
});

/// The error a [`BanStore`] reports; the middleware logs it and lets the
/// request through.
pub type BanStoreError = Box<dyn Error + Send + Sync>;

/// Where bans live between requests: Python's `BanStore` protocol.
///
/// Both calls may fail: [`HoneypotBanMiddleware`] fails open, so a store
/// outage never takes the API down with it.
pub trait BanStore: Send + Sync + 'static {
    /// Whether `ip` currently has an active ban.
    fn is_banned(&self, ip: &str) -> impl Future<Output = Result<bool, BanStoreError>> + Send;

    /// Ban `ip` for `ttl_seconds`; `reason` is the request target that
    /// earned it, kept for an operator reviewing the ban.
    fn ban(
        &self,
        ip: &str,
        ttl_seconds: u64,
        reason: &str,
    ) -> impl Future<Output = Result<(), BanStoreError>> + Send;
}

/// In-process [`BanStore`], for a single replica and for tests: Python's
/// `MemoryBanStore`.
///
/// Bans are expiry instants on the tokio clock, lost on restart. An expired
/// entry is dropped when read, so the map tracks distinct offenders, not
/// hits. Clones share the table.
///
/// ```
/// use tempest_rust_sdk::api::{BanStore, MemoryBanStore};
///
/// # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
/// let store: MemoryBanStore = MemoryBanStore::new();
/// store.ban("203.0.113.7", 60, "/.env").await.unwrap();
/// assert!(store.is_banned("203.0.113.7").await.unwrap());
/// # });
/// ```
#[derive(Debug, Clone, Default)]
pub struct MemoryBanStore {
    bans: Arc<Mutex<HashMap<String, Option<Instant>>>>,
}

impl MemoryBanStore {
    /// An empty ban table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn is_banned_now(&self, ip: &str) -> bool {
        let mut bans = self.bans.lock().unwrap_or_else(PoisonError::into_inner);
        match bans.get(ip) {
            None => false,
            Some(Some(expiry)) if *expiry <= Instant::now() => {
                bans.remove(ip);
                false
            }
            Some(_) => true,
        }
    }

    fn ban_now(&self, ip: &str, ttl_seconds: u64) {
        let expiry: Option<Instant> = Instant::now().checked_add(Duration::from_secs(ttl_seconds));
        self.bans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ip.to_owned(), expiry);
    }
}

impl BanStore for MemoryBanStore {
    fn is_banned(&self, ip: &str) -> impl Future<Output = Result<bool, BanStoreError>> + Send {
        std::future::ready(Ok(self.is_banned_now(ip)))
    }

    fn ban(
        &self,
        ip: &str,
        ttl_seconds: u64,
        _reason: &str,
    ) -> impl Future<Output = Result<(), BanStoreError>> + Send {
        self.ban_now(ip, ttl_seconds);
        std::future::ready(Ok(()))
    }
}

#[derive(Debug, Clone)]
struct HoneypotConfig {
    patterns: Arc<[Regex]>,
    query_patterns: Arc<[Regex]>,
    ban_seconds: u64,
    trusted_ip_header: Option<String>,
    exempt_paths: Vec<String>,
    exempt_prefixes: Vec<String>,
    exemption: PathExemption,
    status_code: StatusCode,
}

impl HoneypotConfig {
    fn matches_parts(&self, path: &str, query: &str) -> bool {
        self.patterns
            .iter()
            .any(|pattern| pattern.is_match(path).unwrap_or(false))
            || (!query.is_empty()
                && self
                    .query_patterns
                    .iter()
                    .any(|pattern| pattern.is_match(query).unwrap_or(false)))
    }

    fn refusal(&self) -> Response {
        let mut response: Response = Response::new(Body::from(REFUSAL_BODY));
        *response.status_mut() = self.status_code;
        let headers: &mut HeaderMap = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from(REFUSAL_BODY.len()));
        response
    }
}

/// Ban an IP the first time it requests a path only a scanner wants:
/// Python's `HoneypotBanMiddleware`.
///
/// A banned IP is answered before routing, authentication and rate
/// limiting, with `403 {"detail": "Forbidden"}`: the answer says nothing
/// about the ban, so the scanner does not learn to rotate. The first probe
/// is answered the same way and bans the IP for `ban_seconds`.
///
/// - The path, percent-decoded, is matched against `patterns`; the raw query
///   string against `query_patterns`.
/// - The client IP is [`get_client_ip_from_scope`]: one trusted header set
///   by the edge proxy, else the transport peer. Never trust a bare
///   `X-Forwarded-For`.
/// - It fails open: a store error is logged at `WARN` and the request goes
///   on. The probe is still refused; only the ban is lost.
/// - A WebSocket handshake passes untouched, as the Python one leaves the
///   `websocket` scope alone.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{HoneypotBanMiddleware, MemoryBanStore};
///
/// let app: Router = Router::new()
///     .route("/api/users", get(|| async { "ok" }))
///     .layer(HoneypotBanMiddleware::new(MemoryBanStore::new()).trusted_ip_header("x-real-ip"));
/// ```
#[derive(Debug)]
pub struct HoneypotBanMiddleware<B> {
    store: Arc<B>,
    config: Arc<HoneypotConfig>,
}

impl<B> Clone for HoneypotBanMiddleware<B> {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            config: Arc::clone(&self.config),
        }
    }
}

impl<B: BanStore> HoneypotBanMiddleware<B> {
    /// The guard over `store`, with the default patterns, a 24-hour ban,
    /// the transport peer as the client IP and `403`.
    #[must_use]
    pub fn new(store: B) -> Self {
        Self {
            store: Arc::new(store),
            config: Arc::new(HoneypotConfig {
                patterns: Arc::clone(&DEFAULT_PATH_REGEXES),
                query_patterns: Arc::clone(&DEFAULT_QUERY_REGEXES),
                ban_seconds: DEFAULT_BAN_SECONDS,
                trusted_ip_header: None,
                exempt_paths: Vec::new(),
                exempt_prefixes: Vec::new(),
                exemption: PathExemption::default(),
                status_code: StatusCode::FORBIDDEN,
            }),
        }
    }

    fn with(self, update: impl FnOnce(&mut HoneypotConfig)) -> Self {
        let mut config: HoneypotConfig = Arc::unwrap_or_clone(self.config);
        update(&mut config);
        config.exemption =
            PathExemption::new(config.exempt_paths.clone(), config.exempt_prefixes.clone());
        Self {
            store: self.store,
            config: Arc::new(config),
        }
    }

    /// Replace the path signatures. Each is Python `re` syntax compiled as
    /// given: write `(?i)` for a case-insensitive one, as the defaults do.
    ///
    /// # Errors
    ///
    /// [`InvalidHoneypotPattern`] for the first pattern that does not
    /// compile.
    pub fn patterns<I, P>(self, patterns: I) -> Result<Self, InvalidHoneypotPattern>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        let compiled: Arc<[Regex]> = compile(patterns)?.into();
        Ok(self.with(|config| config.patterns = compiled))
    }

    /// Replace the query-string signatures, as [`Self::patterns`].
    ///
    /// # Errors
    ///
    /// [`InvalidHoneypotPattern`] for the first pattern that does not
    /// compile.
    pub fn query_patterns<I, P>(self, patterns: I) -> Result<Self, InvalidHoneypotPattern>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        let compiled: Arc<[Regex]> = compile(patterns)?.into();
        Ok(self.with(|config| config.query_patterns = compiled))
    }

    /// How long a ban lasts, in seconds.
    #[must_use]
    pub fn ban_seconds(self, seconds: u64) -> Self {
        self.with(|config| config.ban_seconds = seconds)
    }

    /// The single edge-set header naming the client IP (`x-real-ip`).
    #[must_use]
    pub fn trusted_ip_header(self, name: impl Into<String>) -> Self {
        let name: String = name.into();
        self.with(|config| config.trusted_ip_header = Some(name))
    }

    /// Paths, matched by equality, that bypass the guard.
    #[must_use]
    pub fn exempt_paths<I, P>(self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let paths: Vec<String> = paths.into_iter().map(Into::into).collect();
        self.with(|config| config.exempt_paths = paths)
    }

    /// Path prefixes that bypass the guard. Textual: `/legacy` also covers
    /// `/legacy-v2`.
    #[must_use]
    pub fn exempt_prefixes<I, P>(self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let prefixes: Vec<String> = prefixes.into_iter().map(Into::into).collect();
        self.with(|config| config.exempt_prefixes = prefixes)
    }

    /// The status of the refusal, `403` by default.
    #[must_use]
    pub fn status_code(self, status: StatusCode) -> Self {
        self.with(|config| config.status_code = status)
    }

    /// Whether `target` (`path`, or `path?query`) carries a signature: the
    /// part before the first `?` against the path patterns, the rest against
    /// the query patterns.
    ///
    /// ```
    /// use tempest_rust_sdk::api::{HoneypotBanMiddleware, MemoryBanStore};
    ///
    /// let honeypot = HoneypotBanMiddleware::new(MemoryBanStore::new());
    /// assert!(honeypot.matches("/.git/config"));
    /// assert!(!honeypot.matches("/api/search?q=phpinfo"));
    /// ```
    #[must_use]
    pub fn matches(&self, target: &str) -> bool {
        let (path, query): (&str, &str) = target.split_once('?').unwrap_or((target, ""));
        self.config.matches_parts(path, query)
    }
}

impl<B, S> Layer<S> for HoneypotBanMiddleware<B> {
    type Service = HoneypotBanService<B, S>;

    fn layer(&self, inner: S) -> Self::Service {
        HoneypotBanService {
            inner,
            store: Arc::clone(&self.store),
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`HoneypotBanMiddleware`] wraps around the app.
#[derive(Debug)]
pub struct HoneypotBanService<B, S> {
    inner: S,
    store: Arc<B>,
    config: Arc<HoneypotConfig>,
}

impl<B, S: Clone> Clone for HoneypotBanService<B, S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            store: Arc::clone(&self.store),
            config: Arc::clone(&self.config),
        }
    }
}

async fn is_banned<B: BanStore>(store: &B, ip: &str) -> bool {
    match store.is_banned(ip).await {
        Ok(banned) => banned,
        Err(error) => {
            tracing::warn!(
                "honeypot: ban lookup failed for ip={ip}, letting request through: {error}"
            );
            false
        }
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<B, S> Service<Request> for HoneypotBanService<B, S>
where
    B: BanStore,
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let is_websocket: bool = request
            .headers()
            .get("upgrade")
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
        let path: String = unquote(request.uri().path());
        if is_websocket || self.config.exemption.matches(&path) {
            return Box::pin(self.inner.call(request));
        }
        let query: String = request.uri().query().unwrap_or_default().to_owned();
        let ip: String = get_client_ip_from_scope(
            request.headers(),
            request.extensions(),
            self.config.trusted_ip_header.as_deref(),
        );
        let ready: S = self.inner.clone();
        let mut inner: S = std::mem::replace(&mut self.inner, ready);
        let store: Arc<B> = Arc::clone(&self.store);
        let config: Arc<HoneypotConfig> = Arc::clone(&self.config);
        Box::pin(async move {
            let known: bool = ip != UNKNOWN_IP;
            if known && is_banned(store.as_ref(), &ip).await {
                return Ok(config.refusal());
            }
            if config.matches_parts(&path, &query) {
                let target: String = if query.is_empty() {
                    path
                } else {
                    format!("{path}?{query}")
                };
                if !known {
                    tracing::warn!(
                        http_target = %target,
                        "honeypot: probe from an unknown client IP refused, not banned: serve the app with connect info or set trusted_ip_header"
                    );
                    return Ok(config.refusal());
                }
                if let Err(error) = store.ban(&ip, config.ban_seconds, &target).await {
                    tracing::warn!("honeypot: ban write failed for ip={ip}: {error}");
                }
                tracing::warn!(
                    client_ip = %ip,
                    http_target = %target,
                    ban_seconds = config.ban_seconds,
                    "honeypot: banned ip={ip} target={target} method={}",
                    request.method()
                );
                return Ok(config.refusal());
            }
            inner.call(request).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::python_regex;

    #[test]
    fn python_syntax_is_rewritten_outside_classes_only() {
        assert_eq!(python_regex(r"a$"), r"a(?=\n?\z)");
        assert_eq!(python_regex(r"[$]"), r"[$]");
        assert_eq!(python_regex(r"[]$]"), r"[\]$]");
        assert_eq!(python_regex(r"[^]a]\Z"), r"[^\]a]\z");
        assert_eq!(python_regex(r"\$\\b"), r"\$\\b");
        assert_eq!(python_regex(r"[\b]"), r"[\x08]");
        assert_eq!(python_regex(r"[\w-]"), r"[\p{L}\p{N}_-]");
        assert_eq!(python_regex(r"\s[\s]"), r"[\s\x1c-\x1f][\s\x1c-\x1f]");
        assert!(python_regex(r"\b").starts_with("(?:(?<="));
        assert_eq!(python_regex("\\"), "\\");
    }
}
