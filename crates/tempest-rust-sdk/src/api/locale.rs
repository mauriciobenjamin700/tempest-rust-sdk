//! Which locale an error response is written in.

use std::sync::Arc;

use axum::extract::Request;

use crate::exceptions::{MessageCatalog, NegotiateOptions};
use crate::schemas::link_headers::unquote_plus;

/// Picks the locale tag of a request, or `None` to fall back.
///
/// A non-empty tag the catalog supports wins over `Accept-Language`.
/// `None`, a blank tag or one the catalog lacks falls back to header
/// negotiation and then to the default locale.
pub type LocaleResolver = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

/// The locale a layer outside the exception handlers chose, as a request
/// extension. [`make_locale_resolver`] reads it after the query parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLocale(pub String);

/// Where [`make_locale_resolver`] looks, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleResolverOptions {
    /// Query parameter holding the tag. `None` skips it.
    pub query_param: Option<String>,
    /// Read the [`RequestLocale`] extension.
    pub use_extension: bool,
}

impl Default for LocaleResolverOptions {
    fn default() -> Self {
        Self {
            query_param: Some("lang".to_owned()),
            use_extension: true,
        }
    }
}

fn normalize_tag(raw: &str) -> Option<String> {
    let candidate: String = raw.trim().replace('_', "-");
    (!candidate.is_empty()).then_some(candidate)
}

/// The last value of a query parameter, as Starlette's `query_params` reads it.
fn query_value(request: &Request, name: &str) -> Option<String> {
    request
        .uri()
        .query()?
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (unquote_plus(key) == name).then(|| unquote_plus(value))
        })
        .next_back()
}

/// A resolver reading the `lang` query parameter, then [`RequestLocale`].
///
/// With a catalog, a tag it does not support is skipped, so the next source
/// gets its turn.
///
/// ```
/// use axum::{body::Body, extract::Request};
/// use tempest_rust_sdk::api::{LocaleResolverOptions, make_locale_resolver};
///
/// let resolve = make_locale_resolver(&LocaleResolverOptions::default(), None);
/// let request: Request = Request::builder().uri("/items?lang=en_US").body(Body::empty()).unwrap();
/// assert_eq!(resolve(&request).as_deref(), Some("en-US"));
/// ```
#[must_use]
pub fn make_locale_resolver(
    options: &LocaleResolverOptions,
    catalog: Option<Arc<MessageCatalog>>,
) -> LocaleResolver {
    let options: LocaleResolverOptions = options.clone();
    Arc::new(move |request: &Request| {
        let accept = |raw: &str| -> Option<String> {
            normalize_tag(raw)
                .filter(|tag| catalog.as_ref().is_none_or(|catalog| catalog.supports(tag)))
        };
        if let Some(name) = &options.query_param
            && let Some(tag) = query_value(request, name).as_deref().and_then(accept)
        {
            return Some(tag);
        }
        if options.use_extension {
            return request
                .extensions()
                .get::<RequestLocale>()
                .and_then(|RequestLocale(raw)| accept(raw));
        }
        None
    })
}

/// The locale an error for `request` is written in.
pub(crate) fn resolve_request_locale(
    request: &Request,
    catalog: &MessageCatalog,
    default_locale: &str,
    resolver: Option<&LocaleResolver>,
) -> String {
    if let Some(resolver) = resolver
        && let Some(tag) = resolver(request).as_deref().and_then(normalize_tag)
        && catalog.supports(&tag)
    {
        return tag;
    }
    let accept_language: Option<&str> = request
        .headers()
        .get("accept-language")
        .and_then(|value| value.to_str().ok());
    catalog.negotiate(
        accept_language,
        &NegotiateOptions {
            default_locale: default_locale.to_owned(),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::extract::Request;

    use super::{LocaleResolverOptions, RequestLocale, make_locale_resolver};
    use crate::exceptions::default_message_catalog;

    fn request(uri: &str) -> Request {
        Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("request")
    }

    #[test]
    fn the_query_wins_over_the_extension() {
        let resolve = make_locale_resolver(&LocaleResolverOptions::default(), None);
        let mut with_both: Request = request("/?lang=+es+");
        with_both
            .extensions_mut()
            .insert(RequestLocale("pt-BR".to_owned()));
        assert_eq!(resolve(&with_both).as_deref(), Some("es"));
        let mut extension_only: Request = request("/?other=1");
        extension_only
            .extensions_mut()
            .insert(RequestLocale("pt_BR".to_owned()));
        assert_eq!(resolve(&extension_only).as_deref(), Some("pt-BR"));
        assert_eq!(resolve(&request("/?lang=")), None);
        assert_eq!(
            resolve(&request("/?lang=pt&lang=en")).as_deref(),
            Some("en")
        );
    }

    #[test]
    fn an_unsupported_tag_lets_the_next_source_answer() {
        let resolve = make_locale_resolver(
            &LocaleResolverOptions::default(),
            Some(Arc::new(default_message_catalog())),
        );
        let mut unsupported_query: Request = request("/?lang=fr");
        unsupported_query
            .extensions_mut()
            .insert(RequestLocale("en-US".to_owned()));
        assert_eq!(resolve(&unsupported_query).as_deref(), Some("en-US"));
        let off = make_locale_resolver(
            &LocaleResolverOptions {
                query_param: None,
                use_extension: false,
            },
            None,
        );
        assert_eq!(off(&request("/?lang=en")), None);
    }
}
