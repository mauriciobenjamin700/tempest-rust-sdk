//! Contract tests: the web search and the page extractor answer as Python
//! v1.0.0.
//!
//! The replies and pages of `tests/fixtures/genai_rag.json`, scripted by
//! `scripts/python_genai_rag_fixtures.py`, come from a local server here. What
//! only a guarded client shows (a public page leading into the private
//! network) is tested next to the extractor.

#![cfg(all(feature = "http", feature = "api"))]

mod genai_rag_support;

use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::Response;
use futures_util::stream;
use genai_rag_support::{dump, list, size, text};
use serde_json::{Value, json};
use tempest_rust_sdk::genai::SupportsWebRetrieve;
use tempest_rust_sdk::genai::rag::{
    ContentExtractor, ContentExtractorOptions, ContextOptions, DEFAULT_EXTRACT_CONCURRENCY,
    ExtractionResult, REDIRECT_STATUSES, RagError, SearchResult, SearxngBackend,
    SearxngBackendOptions, TextExtractor, WebRetrieveOptions, WebSearch,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, Resolver};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/genai_rag.json")).expect("fixture is valid JSON")
}

/// A local server answering with `reply`, which keeps every request target
/// and `User-Agent`.
struct Server {
    url: String,
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl Server {
    async fn start(reply: impl Fn(&str) -> Response<Body> + Send + Sync + 'static) -> Self {
        let sent: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let kept: Arc<Mutex<Vec<(String, String)>>> = Arc::clone(&sent);
        let reply = Arc::new(reply);
        let app: Router = Router::new().fallback(move |request: Request| {
            let (kept, reply) = (Arc::clone(&kept), Arc::clone(&reply));
            async move {
                let target: String = request.uri().to_string();
                let agent: String = request
                    .headers()
                    .get("user-agent")
                    .map(|value| value.to_str().expect("ASCII").to_owned())
                    .unwrap_or_default();
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((target.clone(), agent));
                reply(&target)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{address}"),
            sent,
        }
    }

    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.sent.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn targets(&self) -> Vec<String> {
        self.take().into_iter().map(|(target, _)| target).collect()
    }
}

fn plain(status: u16, body: &str) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Body::from(body.to_owned()))
        .expect("response")
}

fn page(pages: &Value, path: &str) -> Response<Body> {
    let page: &Value = &pages[path];
    let mut builder =
        Response::builder().status(u16::try_from(size(&page["status"])).expect("u16"));
    for (header, key) in [("content-type", "type"), ("location", "location")] {
        if let Some(value) = page.get(key) {
            builder = builder.header(header, text(value));
        }
    }
    let hex: &str = page["body"].as_str().unwrap_or_default();
    let body: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|start| u8::from_str_radix(&hex[start..start + 2], 16).expect("hex"))
        .collect();
    let body: Body = if page.get("stream").is_some() {
        let (first, second) = body.split_at(100);
        Body::from_stream(stream::iter([
            Ok::<Vec<u8>, std::io::Error>(first.to_vec()),
            Ok(second.to_vec()),
        ]))
    } else {
        Body::from(body)
    };
    builder.body(body).expect("response")
}

/// The stand-in for `trafilatura` of the recorder.
fn paragraph() -> Arc<dyn TextExtractor> {
    Arc::new(|html: &str| -> Option<String> {
        let (_, rest) = html.split_once("<p>")?;
        Some(rest.split("</p>").next().unwrap_or_default().to_owned())
    })
}

fn extractor(options: ContentExtractorOptions) -> ContentExtractor {
    ContentExtractor::new(paragraph(), options).expect("client")
}

fn trusting(max_response_bytes: usize) -> ContentExtractor {
    extractor(ContentExtractorOptions {
        allow_private_networks: true,
        max_response_bytes,
        timeout: 5.0,
        ..ContentExtractorOptions::default()
    })
}

fn client() -> HttpClient {
    HttpClient::new(HttpClientOptions::default()).expect("client")
}

fn searxng(url: &str) -> SearxngBackend {
    SearxngBackend::new(
        url,
        client(),
        SearxngBackendOptions {
            language: "pt-BR".to_owned(),
            ..SearxngBackendOptions::default()
        },
    )
}

#[test]
fn defaults_match() {
    let fixture: Value = fixtures()["defaults"].take();
    let functions: &Value = &fixture["functions"];
    let searxng: SearxngBackendOptions = SearxngBackendOptions::default();
    assert_eq!(
        functions["searxng"],
        json!({"language": searxng.language, "timeout": searxng.timeout})
    );
    let web: WebRetrieveOptions = WebRetrieveOptions::default();
    assert!(web.extractor.is_none());
    assert_eq!(
        functions["web_retrieve"],
        json!({"max_results": web.max_results, "extractor": null, "long_text": web.context.long_text, "max_chars": web.context.max_chars})
    );
    let options: ContentExtractorOptions = ContentExtractorOptions::default();
    let expected: &Value = &functions["extractor"];
    assert_eq!(options.user_agent, "tempest-rust-sdk/genai");
    assert_eq!(json!(options.timeout), expected["timeout"]);
    assert_eq!(
        json!(options.allow_private_networks),
        expected["allow_private_networks"]
    );
    assert_eq!(json!(options.max_redirects), expected["max_redirects"]);
    assert_eq!(
        json!(options.max_response_bytes),
        expected["max_response_bytes"]
    );
    assert_eq!(
        json!(DEFAULT_EXTRACT_CONCURRENCY.get()),
        functions["extract_many"]["concurrency"]
    );
    assert_eq!(json!(REDIRECT_STATUSES), fixture["redirect_statuses"]);
}

#[tokio::test]
async fn searxng_matches() {
    for case in list(&fixtures()["searxng"]) {
        let status: u16 = u16::try_from(size(&case["reply"]["status"])).expect("u16");
        let body: String = text(&case["reply"]["body"]).to_owned();
        let server: Server = Server::start(move |_| plain(status, &body)).await;
        let backend: SearxngBackend = searxng(&format!("{}/base//", server.url));
        let outcome: Result<Vec<SearchResult>, RagError> =
            backend.search("o que é PIX? a&b", 5).await;
        assert_eq!(dump(&server.targets()), case["sent"]);
        match (outcome, case.get("ok")) {
            (Ok(results), Some(expected)) => assert_eq!(&dump(&results), expected, "{case}"),
            (Err(RagError::Failed(message)), None) => {
                let python: &str = text(&case["error"]);
                if python.contains("for url") {
                    assert_eq!(message, format!("SearXNG request failed: HTTP {status}"));
                } else {
                    assert_eq!(message, python);
                }
            }
            (outcome, _) => panic!("{case}: {outcome:?}"),
        }
    }
}

#[tokio::test]
async fn searxng_reads_null_as_empty_and_refuses_a_list() {
    let bugs: Value = fixtures()["bugs"].take();
    assert_eq!(bugs["null_title"]["title"], "None");
    let server: Server = Server::start(|target| {
        plain(
            200,
            match target.split('?').next() {
                Some("/null/search") => {
                    r#"{"results": [{"url": "u", "title": null, "content": null}]}"#
                }
                Some("/score/search") => r#"{"results": [{"url": "u", "score": "high"}]}"#,
                _ => "[]",
            },
        )
    })
    .await;
    let found: Vec<SearchResult> = searxng(&format!("{}/null", server.url))
        .search("q", 5)
        .await
        .expect("results");
    assert_eq!(
        (found[0].title.as_str(), found[0].snippet.as_str()),
        ("", "")
    );
    for path in ["score", "list"] {
        let error: RagError = searxng(&format!("{}/{path}", server.url))
            .search("q", 5)
            .await
            .expect_err(path);
        assert!(matches!(error, RagError::Failed(_)), "{error:?}");
    }
}

#[tokio::test]
async fn a_failed_search_never_prints_the_query() {
    let bound: tokio::net::TcpSocket = tokio::net::TcpSocket::new_v4().expect("socket");
    bound
        .bind("127.0.0.1:0".parse().expect("address"))
        .expect("bind");
    let url: String = format!("http://{}", bound.local_addr().expect("address"));
    let error: RagError = searxng(&url)
        .search("segredo", 5)
        .await
        .expect_err("closed");
    assert_eq!(
        error.to_string(),
        "SearXNG request failed: could not connect"
    );
    assert!(!format!("{error:?}").contains("segredo"));
}

#[tokio::test]
async fn pages_match() {
    let fixture: Value = fixtures()["extract"].take();
    let pages: Value = fixture["pages"].clone();
    let site: Value = pages.clone();
    let server: Server = Server::start(move |target| page(&site, target)).await;
    let extractor: ContentExtractor = trusting(size(&fixture["cap"]));
    let mut urls: Vec<String> = Vec::new();
    for case in list(&fixture["fetched"]) {
        let url: String = format!("{}{}", server.url, text(&case["path"]));
        let result: ExtractionResult = extractor.extract(&url).await;
        assert_eq!(
            (json!(result.text), json!(result.failed)),
            (case["text"].clone(), case["failed"].clone()),
            "{case}"
        );
        let sent: Vec<(String, String)> = server.take();
        assert!(
            sent.iter()
                .all(|(_, agent)| agent == "tempest-rust-sdk/genai")
        );
        let targets: Vec<String> = sent.into_iter().map(|(target, _)| target).collect();
        assert_eq!(dump(&targets), case["sent"], "{case}");
        urls.push(url);
    }
    let many: Vec<ExtractionResult> = extractor
        .extract_many(&urls, NonZeroUsize::MIN.saturating_add(1))
        .await;
    let many: Value = many
        .iter()
        .map(|result| json!([result.text, result.failed]))
        .collect();
    assert_eq!(many, fixture["many"]);
}

#[tokio::test]
async fn refused_destinations_match() {
    for case in list(&fixtures()["extract"]["refused"]) {
        assert_eq!((&case["failed"], &case["sent"]), (&json!(true), &json!(0)));
        let addresses: Vec<IpAddr> = list(&case["addresses"])
            .iter()
            .map(|address| text(address).parse().expect("address"))
            .collect();
        let resolver: Resolver = Arc::new(move |_| {
            let addresses: Vec<IpAddr> = addresses.clone();
            Box::pin(async move { Ok(addresses) })
        });
        let extractor: ContentExtractor = extractor(ContentExtractorOptions {
            resolver,
            timeout: 1.0,
            ..ContentExtractorOptions::default()
        });
        assert!(extractor.extract(text(&case["url"])).await.failed, "{case}");
    }
}

#[tokio::test]
async fn a_loopback_server_is_never_reached_with_the_guard_on() {
    let server: Server = Server::start(|_| plain(200, "<p>secret</p>")).await;
    let extractor: ContentExtractor = extractor(ContentExtractorOptions::default());
    let port: &str = server.url.rsplit(':').next().expect("port");
    for host in [
        "127.0.0.1",
        "localhost",
        "2130706433",
        "127.1",
        "[::ffff:127.0.0.1]",
    ] {
        let url: String = format!("http://{host}:{port}/");
        assert!(extractor.extract(&url).await.failed, "{url}");
    }
    assert!(server.take().is_empty());
}

#[tokio::test]
async fn a_body_that_is_not_text_is_refused() {
    let bugs: Value = fixtures()["bugs"].take();
    assert_eq!(bugs["content_type_ignored"], "pdf");
    let server: Server = Server::start(|target| {
        let (name, value) = target[1..].split_once('=').expect("header");
        Response::builder()
            .header("content-type", "text/html")
            .header(name, value)
            .body(Body::from("<p>x</p>"))
            .map(|mut response| {
                if name == "content-type" {
                    response.headers_mut().remove(name);
                    response
                        .headers_mut()
                        .insert("content-type", value.parse().expect("header"));
                }
                response
            })
            .expect("response")
    })
    .await;
    let extractor: ContentExtractor = trusting(1000);
    for (header, failed) in [
        ("content-type=application/pdf", true),
        ("content-type=image/png", true),
        ("content-type=application/octet-stream", true),
        ("content-type=application/json", true),
        ("content-encoding=gzip", true),
        ("content-encoding=identity", false),
        ("content-type=text/plain", false),
        ("content-type=application/xml", false),
        ("content-type=TEXT/HTML", false),
    ] {
        let url: String = format!("{}/{header}", server.url);
        assert_eq!(extractor.extract(&url).await.failed, failed, "{header}");
    }
}

#[tokio::test]
async fn an_endless_body_stops_at_the_cap() {
    let server: Server = Server::start(|_| {
        let endless = stream::repeat_with(|| Ok::<Vec<u8>, std::io::Error>(vec![b'a'; 4096]));
        Response::builder()
            .header("content-type", "text/html")
            .body(Body::from_stream(endless))
            .expect("response")
    })
    .await;
    let fetch = async { trusting(100_000).extract(&server.url).await };
    let result: ExtractionResult = tokio::time::timeout(Duration::from_secs(20), fetch)
        .await
        .expect("the cap ends it");
    assert!(result.failed);
}

#[tokio::test]
async fn a_server_that_stalls_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url: String = format!("http://{}", listener.local_addr().expect("address"));
    let extractor: ContentExtractor = extractor(ContentExtractorOptions {
        allow_private_networks: true,
        timeout: 0.2,
        ..ContentExtractorOptions::default()
    });
    let result: ExtractionResult =
        tokio::time::timeout(Duration::from_secs(10), extractor.extract(&url))
            .await
            .expect("the read timeout ends it");
    assert!(result.failed);
}

#[tokio::test]
async fn a_panicking_extractor_fails_only_its_page() {
    let server: Server = Server::start(|target| plain(200, target)).await;
    let options: ContentExtractorOptions = ContentExtractorOptions {
        allow_private_networks: true,
        ..ContentExtractorOptions::default()
    };
    let picky: Arc<dyn TextExtractor> = Arc::new(|html: &str| -> Option<String> {
        assert_ne!(html, "/bad");
        Some(html.to_owned())
    });
    let extractor: ContentExtractor = ContentExtractor::new(picky, options).expect("client");
    let urls: Vec<String> = ["/a", "/bad", "/b"]
        .iter()
        .map(|path| format!("{}{path}", server.url))
        .collect();
    let results: Vec<ExtractionResult> = extractor
        .extract_many(&urls, DEFAULT_EXTRACT_CONCURRENCY)
        .await;
    let texts: Vec<&str> = results.iter().map(|result| result.text.as_str()).collect();
    assert_eq!(texts, ["/a", "", "/b"]);
    assert!(results[1].failed);
}

#[tokio::test]
async fn web_search_blocks_match() {
    let fixture: Value = fixtures()["extract"].take();
    let pages: Value = fixture["pages"].clone();
    let content: Server = Server::start(move |target| page(&pages, target)).await;
    let results: Vec<Value> = ["/ok", "/not-found", "/latin1"]
        .iter()
        .map(|path| {
            json!({"url": format!("{}{path}", content.url), "title": path, "content": format!("snippet of {path}")})
        })
        .collect();
    let body: String = json!({"results": results}).to_string();
    let search: Server = Server::start(move |_| plain(200, &body)).await;
    let web: WebSearch = WebSearch::new(Arc::new(searxng(&search.url)));
    let extractor: ContentExtractor = trusting(size(&fixture["cap"]));
    let cases: [(&str, WebRetrieveOptions); 3] = [
        ("snippets", WebRetrieveOptions::default()),
        (
            "bodies",
            WebRetrieveOptions {
                max_results: 2,
                extractor: Some(extractor.clone()),
                ..WebRetrieveOptions::default()
            },
        ),
        (
            "short",
            WebRetrieveOptions {
                extractor: Some(extractor),
                context: ContextOptions {
                    long_text: false,
                    max_chars: 3,
                },
                ..WebRetrieveOptions::default()
            },
        ),
    ];
    let through_the_trait: String = SupportsWebRetrieve::retrieve(&web, "PIX?", 5)
        .await
        .expect("block");
    assert_eq!(
        through_the_trait.replace(&content.url, "http://pages.local"),
        fixture["web"]["snippets"]
    );
    for (name, options) in cases {
        let block: String = web.retrieve("PIX?", options).await.expect("block");
        assert_eq!(
            block.replace(&content.url, "http://pages.local"),
            fixture["web"][name],
            "{name}"
        );
    }
}
