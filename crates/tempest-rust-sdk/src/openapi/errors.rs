//! The error responses of a route, as Python's `error_responses` and `@raises`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::marker::PhantomData;

use serde_json::Value;
use utoipa::openapi::example::Example;
use utoipa::openapi::response::Response;
use utoipa::openapi::schema::Schema;
use utoipa::openapi::{Content, Ref, RefOr};
use utoipa::{IntoResponses, PartialSchema, ToSchema};

use crate::exceptions::{AppException, DEFAULT_LOCALE, Details, MessageCatalog};
use crate::schemas::ErrorResponseSchema;

const ERROR_RESPONSE_SCHEMA: &str = include_str!("error_response_schema.json");

impl PartialSchema for ErrorResponseSchema {
    /// The component Python's `ErrorResponseSchema` generates, descriptions
    /// and examples included, recorded from the Python SDK.
    fn schema() -> RefOr<Schema> {
        serde_json::from_str(ERROR_RESPONSE_SCHEMA).unwrap_or_else(|_| RefOr::T(Schema::default()))
    }
}

impl ToSchema for ErrorResponseSchema {
    fn name() -> Cow<'static, str> {
        Cow::Borrowed("ErrorResponseSchema")
    }
}

/// What the OpenAPI document shows of one [`AppException`]: its class-level
/// values, read without building an instance.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorDoc {
    /// The type name, without its path: Python's `__name__`.
    pub name: String,
    /// HTTP status of the response.
    pub status_code: u16,
    /// Stable code, sent as `code`.
    pub code: &'static str,
    /// Default message, the `detail` of the example without a catalog.
    pub message: &'static str,
    /// Catalog key of the message. `None` falls back to the code.
    pub message_key: Option<&'static str>,
    /// The input the error blames, sent as `field`.
    pub field: Option<&'static str>,
    /// Summary of the example. Empty falls back to [`name`](Self::name).
    pub summary: &'static str,
    /// The `details` of the example.
    pub details_example: Details,
}

impl ErrorDoc {
    /// Read the class-level values of `E`.
    ///
    /// ```
    /// use tempest_rust_sdk::NotFoundException;
    /// use tempest_rust_sdk::openapi::ErrorDoc;
    ///
    /// let doc: ErrorDoc = ErrorDoc::of::<NotFoundException>();
    /// assert_eq!((doc.status_code, doc.code), (404, "NOT_FOUND"));
    /// assert_eq!(doc.name, "NotFoundException");
    /// ```
    #[must_use]
    pub fn of<E: AppException>() -> Self {
        let full: &str = std::any::type_name::<E>();
        let path: &str = full.split_once('<').map_or(full, |(path, _)| path);
        let name: &str = path.rsplit_once("::").map_or(path, |(_, name)| name);
        Self {
            name: name.to_owned(),
            status_code: E::STATUS_CODE,
            code: E::CODE,
            message: E::MESSAGE,
            message_key: E::MESSAGE_KEY,
            field: E::FIELD,
            summary: E::SUMMARY,
            details_example: E::details_example(),
        }
    }

    fn detail(&self, catalog: Option<&MessageCatalog>, locale: &str) -> String {
        catalog
            .and_then(|catalog| {
                catalog.resolve(self.message_key.unwrap_or(self.code), locale, None)
            })
            .unwrap_or_else(|| self.message.to_owned())
    }

    fn example(&self, catalog: Option<&MessageCatalog>, locale: &str) -> Example {
        let mut value: serde_json::Map<String, Value> = serde_json::Map::new();
        value.insert("detail".to_owned(), self.detail(catalog, locale).into());
        value.insert("code".to_owned(), self.code.into());
        value.insert(
            "details".to_owned(),
            Value::Object(self.details_example.clone()),
        );
        if let Some(field) = self.field {
            value.insert("field".to_owned(), field.into());
        }
        let summary: &str = if self.summary.is_empty() {
            &self.name
        } else {
            self.summary
        };
        Example::builder()
            .summary(summary)
            .value(Some(Value::Object(value)))
            .build()
    }
}

/// How [`error_responses`] fills the examples.
#[derive(Debug, Clone, Default)]
pub struct ErrorResponsesOptions<'a> {
    /// Catalog consulted for each `detail`, under the message key or the
    /// code. `None` keeps the class messages, so the document never picks
    /// a language implicitly.
    pub catalog: Option<&'a MessageCatalog>,
    /// Locale resolved against `catalog`. `None` is
    /// [`DEFAULT_LOCALE`](crate::DEFAULT_LOCALE).
    pub locale: Option<&'a str>,
    /// Description per status, instead of the generated `"CODE_A | CODE_B"`.
    pub descriptions: BTreeMap<u16, String>,
}

/// The OpenAPI responses of a set of errors: Python's `error_responses`.
///
/// OpenAPI holds one response per status, so the errors are grouped by
/// status and told apart by the `examples` map, which Swagger UI and `ReDoc`
/// render as a selector. A repeated error is collapsed; two errors sharing
/// a code keep both examples, the second keyed `"CODE (TypeName)"`. Every
/// response references the `ErrorResponseSchema` component: register it
/// with `components(schemas(ErrorResponseSchema))`.
///
/// ```
/// use tempest_rust_sdk::openapi::{ErrorDoc, ErrorResponsesOptions, error_responses};
/// use tempest_rust_sdk::{ConflictException, NotFoundException};
///
/// let responses = error_responses(
///     &[ErrorDoc::of::<NotFoundException>(), ErrorDoc::of::<ConflictException>()],
///     &ErrorResponsesOptions::default(),
/// );
/// assert_eq!(responses.keys().collect::<Vec<_>>(), ["404", "409"]);
/// ```
#[must_use]
pub fn error_responses(
    errors: &[ErrorDoc],
    options: &ErrorResponsesOptions<'_>,
) -> BTreeMap<String, RefOr<Response>> {
    let locale: &str = options.locale.unwrap_or(DEFAULT_LOCALE);
    let mut by_status: Vec<(u16, Vec<&ErrorDoc>)> = Vec::new();
    for error in errors {
        match by_status
            .iter_mut()
            .find(|(status, _)| *status == error.status_code)
        {
            Some((_, group)) if group.contains(&error) => {}
            Some((_, group)) => group.push(error),
            None => by_status.push((error.status_code, vec![error])),
        }
    }
    let mut responses: BTreeMap<String, RefOr<Response>> = BTreeMap::new();
    for (status, group) in by_status {
        let mut codes: Vec<&str> = Vec::new();
        let mut examples: Vec<(String, Example)> = Vec::new();
        for error in group {
            if !codes.contains(&error.code) {
                codes.push(error.code);
            }
            let key: String = if examples.iter().any(|(key, _)| key == error.code) {
                format!("{} ({})", error.code, error.name)
            } else {
                error.code.to_owned()
            };
            examples.push((key, error.example(options.catalog, locale)));
        }
        let description: String = options
            .descriptions
            .get(&status)
            .filter(|text| !text.is_empty())
            .cloned()
            .unwrap_or_else(|| codes.join(" | "));
        let content: Content = Content::builder()
            .schema(Some(Ref::from_schema_name(ErrorResponseSchema::name())))
            .examples_from_iter(examples)
            .build();
        let response: Response = Response::builder()
            .description(description)
            .content("application/json", content)
            .build();
        responses.insert(status.to_string(), RefOr::T(response));
    }
    responses
}

/// A set of [`AppException`] types: one type or a tuple of up to twelve.
pub trait ErrorSet {
    /// The documentation of each error, in declaration order.
    fn error_docs() -> Vec<ErrorDoc>;
}

impl<E: AppException> ErrorSet for E {
    fn error_docs() -> Vec<ErrorDoc> {
        vec![ErrorDoc::of::<E>()]
    }
}

macro_rules! error_set_tuple {
    ($($name:ident),+) => {
        impl<$($name: AppException),+> ErrorSet for ($($name,)+) {
            fn error_docs() -> Vec<ErrorDoc> {
                vec![$(ErrorDoc::of::<$name>()),+]
            }
        }
    };
}

error_set_tuple!(A);
error_set_tuple!(A, B);
error_set_tuple!(A, B, C);
error_set_tuple!(A, B, C, D);
error_set_tuple!(A, B, C, D, E);
error_set_tuple!(A, B, C, D, E, F);
error_set_tuple!(A, B, C, D, E, F, G);
error_set_tuple!(A, B, C, D, E, F, G, H);
error_set_tuple!(A, B, C, D, E, F, G, H, I);
error_set_tuple!(A, B, C, D, E, F, G, H, I, J);
error_set_tuple!(A, B, C, D, E, F, G, H, I, J, K);
error_set_tuple!(A, B, C, D, E, F, G, H, I, J, K, L);

/// The errors a route raises, for `#[utoipa::path(responses(...))]`:
/// Python's `@raises`.
///
/// The list sits next to the handler, is checked by the compiler and
/// renamed by the IDE. The examples carry the class messages; for a
/// localized document, build the responses with [`error_responses`] and a
/// catalog.
///
/// ```
/// use tempest_rust_sdk::openapi::Raises;
/// use tempest_rust_sdk::{ConflictException, ErrorResponseSchema, NotFoundException};
/// use utoipa::OpenApi;
///
/// #[utoipa::path(
///     post,
///     path = "/api/products",
///     responses((status = 201, description = "Created"), Raises<(NotFoundException, ConflictException)>),
/// )]
/// async fn create_product() {}
///
/// #[derive(OpenApi)]
/// #[openapi(paths(create_product), components(schemas(ErrorResponseSchema)))]
/// struct ApiDoc;
///
/// let document = ApiDoc::openapi();
/// let operation = &document.paths.paths["/api/products"].post.as_ref().expect("post");
/// assert!(operation.responses.responses.contains_key("409"));
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Raises<T>(PhantomData<T>);

impl<T: ErrorSet> IntoResponses for Raises<T> {
    fn responses() -> BTreeMap<String, RefOr<Response>> {
        error_responses(&T::error_docs(), &ErrorResponsesOptions::default())
    }
}
