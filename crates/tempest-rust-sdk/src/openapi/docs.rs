//! `/openapi.json`, `/docs` and `/redoc`, as FastAPI serves them.

use axum::Router;
use axum::http::header::CONTENT_TYPE;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use utoipa::openapi::OpenApi;

/// Swagger UI's JavaScript bundle, as FastAPI loads it.
pub const SWAGGER_JS_URL: &str =
    "https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui-bundle.js";
/// Swagger UI's stylesheet, as FastAPI loads it.
pub const SWAGGER_CSS_URL: &str = "https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui.css";
/// `ReDoc`'s standalone bundle, as FastAPI loads it.
pub const REDOC_JS_URL: &str = "https://cdn.jsdelivr.net/npm/redoc@2/bundles/redoc.standalone.js";
/// The favicon of both pages, as FastAPI sets it.
pub const DOCS_FAVICON_URL: &str = "https://fastapi.tiangolo.com/img/favicon.png";

/// The page Swagger UI's `OAuth2` flow returns to, vendored from FastAPI.
pub const SWAGGER_UI_OAUTH2_REDIRECT_HTML: &str = include_str!("swagger_oauth2_redirect.html");

/// Where [`docs_router`] serves each page. `None` leaves a page out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsOptions {
    /// The OpenAPI document. Defaults to `/openapi.json`.
    pub openapi_url: String,
    /// Swagger UI. Defaults to `/docs`.
    pub docs_url: Option<String>,
    /// `ReDoc`. Defaults to `/redoc`.
    pub redoc_url: Option<String>,
    /// Swagger UI's `OAuth2` return page, served only with `docs_url`.
    /// Defaults to `/docs/oauth2-redirect`.
    pub swagger_ui_oauth2_redirect_url: Option<String>,
}

impl Default for DocsOptions {
    fn default() -> Self {
        Self {
            openapi_url: "/openapi.json".to_owned(),
            docs_url: Some("/docs".to_owned()),
            redoc_url: Some("/redoc".to_owned()),
            swagger_ui_oauth2_redirect_url: Some("/docs/oauth2-redirect".to_owned()),
        }
    }
}

/// The Swagger UI page: FastAPI's `get_swagger_ui_html`, byte for byte.
#[must_use]
pub fn swagger_ui_html(
    openapi_url: &str,
    title: &str,
    oauth2_redirect_url: Option<&str>,
) -> String {
    let redirect: String = oauth2_redirect_url.map_or_else(String::new, |url| {
        format!("oauth2RedirectUrl: window.location.origin + '{url}',")
    });
    format!(
        "\n    <!DOCTYPE html>\n    <html>\n    <head>\n    \
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n    \
<link type=\"text/css\" rel=\"stylesheet\" href=\"{SWAGGER_CSS_URL}\">\n    \
<link rel=\"shortcut icon\" href=\"{DOCS_FAVICON_URL}\">\n    \
<title>{title}</title>\n    </head>\n    <body>\n    <div id=\"swagger-ui\">\n    </div>\n    \
<script src=\"{SWAGGER_JS_URL}\"></script>\n    \
<!-- `SwaggerUIBundle` is now available on the page -->\n    <script>\n    \
const ui = SwaggerUIBundle({{\n        url: '{openapi_url}',\n    \
\"dom_id\": \"#swagger-ui\",\n\"layout\": \"BaseLayout\",\n\"deepLinking\": true,\n\
\"showExtensions\": true,\n\"showCommonExtensions\": true,\n{redirect}\n    presets: [\n        \
SwaggerUIBundle.presets.apis,\n        SwaggerUIBundle.SwaggerUIStandalonePreset\n        ],\n    \
}})\n    </script>\n    </body>\n    </html>\n    "
    )
}

/// The `ReDoc` page: FastAPI's `get_redoc_html`, byte for byte.
#[must_use]
pub fn redoc_html(openapi_url: &str, title: &str) -> String {
    format!(
        "\n    <!DOCTYPE html>\n    <html>\n    <head>\n    <title>{title}</title>\n    \
<!-- needed for adaptive design -->\n    <meta charset=\"utf-8\"/>\n    \
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n    \n    \
<link href=\"https://fonts.googleapis.com/css?family=Montserrat:300,400,700|Roboto:300,400,700\" rel=\"stylesheet\">\n    \n    \
<link rel=\"shortcut icon\" href=\"{DOCS_FAVICON_URL}\">\n    <!--\n    \
ReDoc doesn't change outer page styles\n    -->\n    <style>\n      body {{\n        \
margin: 0;\n        padding: 0;\n      }}\n    </style>\n    </head>\n    <body>\n    \
<noscript>\n        ReDoc requires Javascript to function. Please enable it to browse the documentation.\n    \
</noscript>\n    <redoc spec-url=\"{openapi_url}\"></redoc>\n    \
<script src=\"{REDOC_JS_URL}\"> </script>\n    </body>\n    </html>\n    "
    )
}

/// Serve the document and its pages, as a FastAPI app does by default.
///
/// The document is serialized once, compact, as FastAPI's
/// `JSONResponse`. The page titles are `"{title} - Swagger UI"` and
/// `"{title} - ReDoc"`, from `info.title`.
///
/// ```
/// use tempest_rust_sdk::openapi::{DocsOptions, docs_router};
/// use utoipa::OpenApi;
///
/// #[derive(OpenApi)]
/// #[openapi(info(title = "Products API"))]
/// struct ApiDoc;
///
/// let app: axum::Router = axum::Router::new().merge(docs_router(&ApiDoc::openapi(), &DocsOptions::default()));
/// ```
pub fn docs_router<S: Clone + Send + Sync + 'static>(
    openapi: &OpenApi,
    options: &DocsOptions,
) -> Router<S> {
    let document: String = serde_json::to_string(openapi).unwrap_or_else(|_| "{}".to_owned());
    let title: &str = &openapi.info.title;
    let mut router: Router<S> = Router::new().route(
        &options.openapi_url,
        get(move || {
            let document: String = document.clone();
            async move { ([(CONTENT_TYPE, "application/json")], document).into_response() }
        }),
    );
    if let Some(docs_url) = &options.docs_url {
        let page: String = swagger_ui_html(
            &options.openapi_url,
            &format!("{title} - Swagger UI"),
            options.swagger_ui_oauth2_redirect_url.as_deref(),
        );
        router = router.route(
            docs_url,
            get(move || {
                let page: String = page.clone();
                async move { Html(page) }
            }),
        );
        if let Some(redirect_url) = &options.swagger_ui_oauth2_redirect_url {
            router = router.route(
                redirect_url,
                get(|| async { Html(SWAGGER_UI_OAUTH2_REDIRECT_HTML) }),
            );
        }
    }
    if let Some(redoc_url) = &options.redoc_url {
        let page: String = redoc_html(&options.openapi_url, &format!("{title} - ReDoc"));
        router = router.route(
            redoc_url,
            get(move || {
                let page: String = page.clone();
                async move { Html(page) }
            }),
        );
    }
    router
}
