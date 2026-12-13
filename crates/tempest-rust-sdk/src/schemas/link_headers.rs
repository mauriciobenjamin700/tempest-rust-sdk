//! RFC 5988 `Link` headers for paginated responses.

use std::collections::HashSet;
use std::fmt::Write;

/// Options of [`build_pagination_link_header`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkHeaderOptions {
    /// Query parameters added to every link. A parameter already in the
    /// base URL wins.
    pub extra_params: Vec<(String, String)>,
    /// Name of the page parameter.
    pub page_param: String,
    /// Name of the page-size parameter.
    pub size_param: String,
}

impl Default for LinkHeaderOptions {
    fn default() -> Self {
        Self {
            extra_params: Vec::new(),
            page_param: "page".to_owned(),
            size_param: "page_size".to_owned(),
        }
    }
}

/// Python's `urllib.parse.quote_plus`: `+` for space, `%XX` for anything
/// outside letters, digits and `_.-~`.
pub(crate) fn quote_plus(value: &str) -> String {
    let mut quoted: String = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                quoted.push(char::from(byte));
            }
            b' ' => quoted.push('+'),
            other => {
                let _ = write!(quoted, "%{other:02X}");
            }
        }
    }
    quoted
}

/// Python's `urllib.parse.urlencode(pairs)`: `quote_plus` on both sides of
/// each `name=value`, joined by `&`.
#[cfg(any(feature = "http", feature = "storage", feature = "admin"))]
pub(crate) fn urlencode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{}={}", quote_plus(name), quote_plus(value)))
        .collect::<Vec<String>>()
        .join("&")
}

/// The value of one hex digit.
fn hex_value(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// Python's `urllib.parse.unquote_plus`: `+` is a space, a valid `%XX` is
/// its byte, anything else stays as is, and invalid UTF-8 is replaced.
pub(crate) fn unquote_plus(value: &str) -> String {
    percent_decode(value, true)
}

/// Python's `urllib.parse.unquote`: [`unquote_plus`] without turning `+`
/// into a space. The ASGI `path` is the raw path through it.
#[cfg(any(feature = "api", feature = "db"))]
pub(crate) fn unquote(value: &str) -> String {
    percent_decode(value, false)
}

fn percent_decode(value: &str, plus_is_space: bool) -> String {
    let bytes: &[u8] = value.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index: usize = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' if plus_is_space => decoded.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                if let (Some(high), Some(low)) =
                    (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
                {
                    decoded.push((high << 4) | low);
                    index += 3;
                    continue;
                }
                decoded.push(b'%');
            }
            other => decoded.push(other),
        }
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Split a URL into the part before the query, the query and the fragment,
/// lower-casing the scheme as Python's `urlparse` does.
fn split_url(url: &str) -> (String, &str, &str) {
    let (rest, fragment): (&str, &str) = url.split_once('#').unwrap_or((url, ""));
    let (prefix, query): (&str, &str) = rest.split_once('?').unwrap_or((rest, ""));
    let prefix: String = match prefix.split_once(':') {
        Some((scheme, tail))
            if scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme.chars().all(|character| {
                    character.is_ascii_alphanumeric() || "+-.".contains(character)
                }) =>
        {
            format!("{}:{tail}", scheme.to_ascii_lowercase())
        }
        _ => prefix.to_owned(),
    };
    (prefix, query, fragment)
}

/// Build the `Link` header for page `page` of `pages`.
///
/// `first` and `prev` from the second page on, `next` and `last` until the
/// last page, and an empty string when there are no pages. Existing query
/// parameters on `base_url` are kept in order (repeated keys included),
/// decoded once and encoded again; an existing `page_param` or `size_param`
/// is replaced in place rather than duplicated.
///
/// ```
/// use tempest_rust_sdk::{LinkHeaderOptions, build_pagination_link_header};
///
/// let header = build_pagination_link_header(
///     "https://api.example.com/items",
///     1,
///     20,
///     3,
///     &LinkHeaderOptions::default(),
/// );
/// assert_eq!(
///     header,
///     r#"<https://api.example.com/items?page=2&page_size=20>; rel="next", <https://api.example.com/items?page=3&page_size=20>; rel="last""#,
/// );
/// ```
#[must_use]
pub fn build_pagination_link_header(
    base_url: &str,
    page: i64,
    page_size: i64,
    pages: i64,
    options: &LinkHeaderOptions,
) -> String {
    if pages <= 0 {
        return String::new();
    }
    let (prefix, query, fragment) = split_url(base_url);
    let mut existing_pairs: Vec<(String, String)> = Vec::new();
    if !query.is_empty() {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value): (&str, &str) = pair.split_once('=').unwrap_or((pair, ""));
            existing_pairs.push((unquote_plus(key), unquote_plus(value)));
        }
    }
    let existing_keys: HashSet<String> =
        existing_pairs.iter().map(|(key, _)| key.clone()).collect();
    let mut base_pairs: Vec<(String, String)> = existing_pairs;
    for (key, value) in &options.extra_params {
        if !existing_keys.contains(key) {
            base_pairs.push((key.clone(), value.clone()));
        }
    }
    let url_for = |target: i64| -> String {
        let overrides: [(&str, String); 2] = [
            (options.page_param.as_str(), target.to_string()),
            (options.size_param.as_str(), page_size.to_string()),
        ];
        let mut params: Vec<(String, String)> = Vec::with_capacity(base_pairs.len() + 2);
        let mut placed: HashSet<&str> = HashSet::new();
        for (key, value) in &base_pairs {
            if let Some((override_key, override_value)) =
                overrides.iter().find(|(name, _)| *name == key.as_str())
            {
                if placed.insert(*override_key) {
                    params.push(((*override_key).to_owned(), override_value.clone()));
                }
                continue;
            }
            params.push((key.clone(), value.clone()));
        }
        for (key, value) in &overrides {
            if !placed.contains(*key) {
                params.push(((*key).to_owned(), value.clone()));
            }
        }
        let encoded: String = params
            .iter()
            .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
            .collect::<Vec<String>>()
            .join("&");
        if fragment.is_empty() {
            format!("{prefix}?{encoded}")
        } else {
            format!("{prefix}?{encoded}#{fragment}")
        }
    };
    let mut parts: Vec<String> = Vec::new();
    if page > 1 {
        parts.push(format!("<{}>; rel=\"first\"", url_for(1)));
        parts.push(format!("<{}>; rel=\"prev\"", url_for(page - 1)));
    }
    if page < pages {
        parts.push(format!("<{}>; rel=\"next\"", url_for(page + 1)));
        parts.push(format!("<{}>; rel=\"last\"", url_for(pages)));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::{LinkHeaderOptions, build_pagination_link_header};

    #[test]
    fn existing_query_values_survive_the_round_trip() {
        let header: String = build_pagination_link_header(
            "https://api.example.com/items?q=a%20b&name=Jo%C3%A3o&plus=a+b",
            1,
            10,
            2,
            &LinkHeaderOptions::default(),
        );
        assert_eq!(
            header.split('>').next().unwrap_or_default(),
            "<https://api.example.com/items?q=a+b&name=Jo%C3%A3o&plus=a+b&page=2&page_size=10",
        );
    }
}
