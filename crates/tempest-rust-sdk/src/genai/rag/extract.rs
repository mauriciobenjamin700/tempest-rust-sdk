//! Pages fetched from untrusted URLs and reduced to their text: the port of
//! `tempest_fastapi_sdk.genai.rag.extract`.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use axum::http::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, LOCATION,
    USER_AGENT,
};
use reqwest::Url;
use tokio::task::JoinSet;

use crate::http_client::{
    EgressGuard, EgressGuardOptions, HttpClientConfigError, Resolver, system_resolver,
};
use crate::retry::seconds;

/// Redirect hops followed before a fetch is given up.
pub const DEFAULT_MAX_REDIRECTS: usize = 5;

/// Largest body, in bytes (5 MiB), read before a fetch is given up.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;

/// Pages [`ContentExtractor::extract_many`] fetches at once in Python.
pub const DEFAULT_EXTRACT_CONCURRENCY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(4);

/// The statuses whose `Location` is followed.
pub const REDIRECT_STATUSES: [u16; 5] = [301, 302, 303, 307, 308];

/// Finds the main text of an HTML page: what Python asks `trafilatura` for.
///
/// The SDK ships no extractor (D124): bring the crate you trust, or a
/// function. It runs on a blocking thread, on HTML someone else wrote.
///
/// ```
/// use tempest_rust_sdk::genai::rag::TextExtractor;
///
/// let title = |html: &str| -> Option<String> {
///     let (_, rest) = html.split_once("<title>")?;
///     Some(rest.split_once("</title>")?.0.to_owned())
/// };
/// assert_eq!(title.extract_text("<title>Pix</title>").as_deref(), Some("Pix"));
/// ```
pub trait TextExtractor: Send + Sync {
    /// The main text of `html`, or `None` when it has none.
    fn extract_text(&self, html: &str) -> Option<String>;
}

impl<F: Fn(&str) -> Option<String> + Send + Sync> TextExtractor for F {
    fn extract_text(&self, html: &str) -> Option<String> {
        self(html)
    }
}

/// The outcome of one URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractionResult {
    /// The text of the page; empty on failure.
    pub text: String,
    /// Whether the page could not be fetched, was refused, or had no text.
    pub failed: bool,
}

/// The keyword arguments of `ContentExtractor(...)`.
#[derive(Clone)]
pub struct ContentExtractorOptions {
    /// `User-Agent` of each fetch.
    pub user_agent: String,
    /// Seconds a connect, and each read, may take.
    pub timeout: f64,
    /// Skip the address check, for an extractor that must read intranet
    /// pages. The scheme check, the redirect bound and the body cap still
    /// apply. Never turn it on for URLs an attacker may choose.
    pub allow_private_networks: bool,
    /// Redirect hops followed before the fetch fails.
    pub max_redirects: usize,
    /// Largest body, in bytes, read before the fetch fails.
    pub max_response_bytes: usize,
    /// Lookup of the address check.
    pub resolver: Resolver,
}

impl Default for ContentExtractorOptions {
    fn default() -> Self {
        Self {
            user_agent: "tempest-rust-sdk/genai".to_owned(),
            timeout: 10.0,
            allow_private_networks: false,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            resolver: system_resolver(),
        }
    }
}

impl fmt::Debug for ContentExtractorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContentExtractorOptions")
            .field("user_agent", &self.user_agent)
            .field("timeout", &self.timeout)
            .field("allow_private_networks", &self.allow_private_networks)
            .field("max_redirects", &self.max_redirects)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish_non_exhaustive()
    }
}

struct Inner {
    client: reqwest::Client,
    guard: EgressGuard,
    text_extractor: Arc<dyn TextExtractor>,
    options: ContentExtractorOptions,
}

/// Fetches pages and extracts their main text.
///
/// The URL comes from a search engine or from a user, so it is untrusted:
///
/// - only `http` and `https`;
/// - the host must be public, whether an IP literal or a name, and **every**
///   address of a name must be. The [`EgressGuard`] is the client's DNS
///   resolver, so the connection goes to the address it just checked and a
///   DNS answer that changes afterwards (DNS rebinding) reaches nothing;
/// - redirects are followed by hand, with the same check on each hop, up to
///   [`max_redirects`](ContentExtractorOptions::max_redirects);
/// - the body is streamed, and the fetch given up past
///   [`max_response_bytes`](ContentExtractorOptions::max_response_bytes);
/// - a body that is not text (a PDF, an image, a compressed body nobody
///   asked for) is refused before it is read.
///
/// No failure is an error: it comes back as `failed`. The extractor owns its
/// client, where the guard lives; with the guard on, the proxy of the
/// environment is ignored, since a proxy would resolve the name past it.
/// Cloning is cheap and shares the connection pool.
#[derive(Clone)]
pub struct ContentExtractor {
    inner: Arc<Inner>,
}

impl fmt::Debug for ContentExtractor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContentExtractor")
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

/// The builder every extractor starts from: no automatic redirect, and the
/// guard as resolver unless private networks are allowed.
fn client_builder(
    options: &ContentExtractorOptions,
    guard: &EgressGuard,
) -> reqwest::ClientBuilder {
    let builder: reqwest::ClientBuilder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(seconds(options.timeout));
    if options.allow_private_networks {
        builder
    } else {
        builder.dns_resolver(Arc::new(guard.clone())).no_proxy()
    }
}

/// A header decoded as `httpx` does: UTF-8, or Latin-1 when it is not.
fn header_text(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let bytes: &[u8] = headers.get(name)?.as_bytes();
    Some(
        std::str::from_utf8(bytes)
            .map_or_else(|_| latin1(bytes), str::to_owned)
            .trim()
            .to_owned(),
    )
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// Whether the body is text a page extractor may read. A response that does
/// not say is accepted, as in Python.
fn is_page(headers: &HeaderMap) -> bool {
    let encoded: bool = header_text(headers, &CONTENT_ENCODING)
        .is_some_and(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case("identity"));
    let Some(content_type) = header_text(headers, &CONTENT_TYPE) else {
        return !encoded;
    };
    let essence: String = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    !encoded
        && (essence.is_empty()
            || essence.starts_with("text/")
            || essence == "application/xml"
            || (essence.starts_with("application/") && essence.ends_with("+xml")))
}

/// The declared charset, lower case.
fn charset(headers: &HeaderMap) -> Option<String> {
    header_text(headers, &CONTENT_TYPE)?
        .split(';')
        .skip(1)
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("charset"))
        .map(|(_, value)| value.trim().trim_matches('"').to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

/// The characters of Windows-1252 between `0x80` and `0x9f`; the five bytes
/// it leaves undefined are U+FFFD.
const WINDOWS_1252_HIGH: [char; 32] = [
    '€', '\u{fffd}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{fffd}', 'Ž',
    '\u{fffd}', '\u{fffd}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{fffd}',
    'ž', 'Ÿ',
];

/// `body.decode(charset, errors="replace")` for the charsets the web still
/// uses; `None` for any other.
fn decode(body: &[u8], charset: Option<&str>) -> Option<String> {
    match charset.unwrap_or("utf-8") {
        "utf-8" | "utf8" => Some(String::from_utf8_lossy(body).into_owned()),
        "us-ascii" | "ascii" => Some(
            body.iter()
                .map(|byte| {
                    if byte.is_ascii() {
                        char::from(*byte)
                    } else {
                        '\u{fffd}'
                    }
                })
                .collect(),
        ),
        "iso-8859-1" | "iso8859-1" | "latin-1" | "latin1" => Some(latin1(body)),
        "windows-1252" | "cp1252" => Some(
            body.iter()
                .map(|byte| match byte {
                    0x80..=0x9f => WINDOWS_1252_HIGH[usize::from(byte - 0x80)],
                    _ => char::from(*byte),
                })
                .collect(),
        ),
        _ => None,
    }
}

impl ContentExtractor {
    /// An extractor that hands each page to `text_extractor`.
    ///
    /// # Errors
    ///
    /// [`HttpClientConfigError`] when the TLS backend fails to start.
    pub fn new(
        text_extractor: Arc<dyn TextExtractor>,
        options: ContentExtractorOptions,
    ) -> Result<Self, HttpClientConfigError> {
        Self::with_builder(text_extractor, options, |builder| builder)
    }

    fn with_builder(
        text_extractor: Arc<dyn TextExtractor>,
        options: ContentExtractorOptions,
        customize: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> Result<Self, HttpClientConfigError> {
        let guard: EgressGuard = EgressGuard::new(EgressGuardOptions {
            allow_private_networks: options.allow_private_networks,
            resolver: Arc::clone(&options.resolver),
        });
        let client: reqwest::Client = customize(client_builder(&options, &guard))
            .build()
            .map_err(|error| HttpClientConfigError(error.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                guard,
                text_extractor,
                options,
            }),
        })
    }

    /// Follow the hops from `url` and return the decoded page, `None` on any
    /// refusal or failure.
    async fn fetch_html(&self, url: &str) -> Option<String> {
        let options: &ContentExtractorOptions = &self.inner.options;
        let timeout: Duration = seconds(options.timeout);
        let mut current: Url = Url::parse(url).ok()?;
        for _ in 0..=options.max_redirects {
            self.inner.guard.check_literal(&current).ok()?;
            let request = self
                .inner
                .client
                .get(current.clone())
                .header(USER_AGENT, &options.user_agent)
                .header(ACCEPT_ENCODING, "identity")
                .send();
            let response: reqwest::Response =
                tokio::time::timeout(timeout, request).await.ok()?.ok()?;
            let location: Option<String> =
                header_text(response.headers(), &LOCATION).filter(|value| !value.is_empty());
            match location {
                Some(location) if REDIRECT_STATUSES.contains(&response.status().as_u16()) => {
                    current = current.join(&location).ok()?;
                }
                _ => return self.read_page(response, timeout).await,
            }
        }
        None
    }

    /// Read a final response under the byte cap and decode it.
    async fn read_page(
        &self,
        mut response: reqwest::Response,
        timeout: Duration,
    ) -> Option<String> {
        let limit: usize = self.inner.options.max_response_bytes;
        let declared: Option<u64> =
            header_text(response.headers(), &CONTENT_LENGTH).and_then(|length| length.parse().ok());
        let too_long: bool = declared
            .is_some_and(|length| usize::try_from(length).map_or(true, |length| length > limit));
        if !response.status().is_success() || too_long || !is_page(response.headers()) {
            return None;
        }
        let charset: Option<String> = charset(response.headers());
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = tokio::time::timeout(timeout, response.chunk())
            .await
            .ok()?
            .ok()?
        {
            if chunk.len() > limit - body.len() {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        decode(&body, charset.as_deref())
    }

    /// Fetch `url` and return its main text, or `failed`.
    pub async fn extract(&self, url: &str) -> ExtractionResult {
        let failure: ExtractionResult = ExtractionResult {
            text: String::new(),
            failed: true,
        };
        let Some(html) = self.fetch_html(url).await else {
            return failure;
        };
        let text_extractor: Arc<dyn TextExtractor> = Arc::clone(&self.inner.text_extractor);
        let extracted: Option<String> =
            tokio::task::spawn_blocking(move || text_extractor.extract_text(&html))
                .await
                .ok()
                .flatten();
        match extracted {
            Some(text) if !text.is_empty() => ExtractionResult {
                text,
                failed: false,
            },
            _ => failure,
        }
    }

    /// Fetch many pages, at most `concurrency` at once
    /// ([`DEFAULT_EXTRACT_CONCURRENCY`] in Python), one result per URL, in
    /// order.
    pub async fn extract_many(
        &self,
        urls: &[String],
        concurrency: NonZeroUsize,
    ) -> Vec<ExtractionResult> {
        let mut results: Vec<ExtractionResult> = vec![
            ExtractionResult {
                text: String::new(),
                failed: true,
            };
            urls.len()
        ];
        let mut pending = urls.iter().cloned().enumerate();
        let mut tasks: JoinSet<(usize, ExtractionResult)> = JoinSet::new();
        loop {
            while tasks.len() < concurrency.get()
                && let Some((position, url)) = pending.next()
            {
                let extractor: Self = self.clone();
                tasks.spawn(async move { (position, extractor.extract(&url).await) });
            }
            match tasks.join_next().await {
                None => return results,
                Some(Ok((position, result))) => results[position] = result,
                Some(Err(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{
        ContentExtractor, ContentExtractorOptions, ExtractionResult, TextExtractor, decode,
    };
    use crate::http_client::Resolver;

    /// Answers every request with the bytes `reply` makes of its path.
    async fn serve(
        reply: impl Fn(&str) -> Vec<u8> + Send + 'static,
    ) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address: SocketAddr = listener.local_addr().expect("address");
        let hits: Arc<AtomicUsize> = Arc::default();
        let counted: Arc<AtomicUsize> = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head: Vec<u8> = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => break,
                    }
                }
                counted.fetch_add(1, Ordering::SeqCst);
                let request: String = String::from_utf8_lossy(&head).into_owned();
                let path: &str = request.split(' ').nth(1).unwrap_or_default();
                let _ = stream.write_all(&reply(path)).await;
            }
        });
        (address, hits)
    }

    fn resolver(address: &'static str) -> Resolver {
        Arc::new(move |_| {
            Box::pin(async move { Ok(vec![address.parse::<IpAddr>().expect("address")]) })
        })
    }

    fn whole() -> Arc<dyn TextExtractor> {
        Arc::new(|html: &str| Some(html.to_owned()))
    }

    /// An extractor with the guard on, whose only shortcut is that
    /// `public.test` connects to `address`.
    fn guarded(address: SocketAddr, resolver: Resolver) -> ContentExtractor {
        let options: ContentExtractorOptions = ContentExtractorOptions {
            resolver,
            timeout: 2.0,
            ..ContentExtractorOptions::default()
        };
        ContentExtractor::with_builder(whole(), options, |builder| {
            builder.resolve("public.test", address)
        })
        .expect("client")
    }

    fn redirect(location: &str) -> Vec<u8> {
        format!("HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .into_bytes()
    }

    const PAGE: &[u8] =
        b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 4\r\nconnection: close\r\n\r\npage";

    #[tokio::test]
    async fn a_public_page_never_leads_into_the_private_network() {
        let (internal, internal_hits) = serve(|_| PAGE.to_vec()).await;
        let port: u16 = internal.port();
        let targets: Vec<String> = vec![
            format!("http://127.0.0.1:{port}/"),
            format!("http://2130706433:{port}/"),
            format!("http://0x7f.1:{port}/"),
            format!("http://[::1]:{port}/"),
            format!("http://[::ffff:127.0.0.1]:{port}/"),
            format!("//127.0.0.1:{port}/"),
            format!("http://intranet.test:{port}/"),
            "http://169.254.169.254/latest/meta-data/".to_owned(),
            "file:///etc/passwd".to_owned(),
            "ftp://public.test/".to_owned(),
        ];
        for target in targets {
            let sent: String = target.clone();
            let (public, hits) = serve(move |_| redirect(&sent)).await;
            let extractor: ContentExtractor = guarded(public, resolver("127.0.0.1"));
            let url: String = format!("http://public.test:{}/", public.port());
            let result: ExtractionResult = extractor.extract(&url).await;
            assert!(result.failed && result.text.is_empty(), "{target}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{target}: first hop only");
        }
        assert_eq!(internal_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_redirect_between_public_pages_is_followed() {
        let (public, hits) = serve(|path| match path {
            "/start" => redirect("/not%C3%ADcia"),
            _ => PAGE.to_vec(),
        })
        .await;
        let extractor: ContentExtractor = guarded(public, resolver("127.0.0.1"));
        let url: String = format!("http://public.test:{}/start", public.port());
        assert_eq!(extractor.extract(&url).await.text, "page");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_name_with_one_private_address_is_refused() {
        let (internal, hits) = serve(|_| PAGE.to_vec()).await;
        let mixed: Resolver = Arc::new(|_| {
            Box::pin(async {
                Ok(vec![
                    IpAddr::from([8, 8, 8, 8]),
                    IpAddr::from([127, 0, 0, 1]),
                ])
            })
        });
        let extractor: ContentExtractor = guarded(internal, mixed);
        let url: String = format!("http://mixed.test:{}/", internal.port());
        assert!(extractor.extract(&url).await.failed);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_legacy_charsets_decode_as_python_does() {
        let body: &[u8] = b"a\x93\xe7\x81";
        assert_eq!(
            decode(body, Some("windows-1252")).as_deref(),
            Some("a“ç\u{fffd}")
        );
        assert_eq!(
            decode(body, Some("iso-8859-1")).as_deref(),
            Some("a\u{93}ç\u{81}")
        );
        assert_eq!(
            decode(body, Some("us-ascii")).as_deref(),
            Some("a\u{fffd}\u{fffd}\u{fffd}")
        );
        assert_eq!(decode(body, Some("shift_jis")), None);
    }
}
