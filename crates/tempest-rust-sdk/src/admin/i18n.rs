//! The panel's own text in each locale: the port of
//! `tempest_fastapi_sdk.admin.i18n`.
//!
//! The catalog is the Python `ADMIN_MESSAGES`, copied by the fixture
//! recorder into `assets/messages.json`, so both panels print the same
//! words.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// A language the admin catalog ships: Python's `AdminLocale`.
pub type AdminLocale = &'static str;

/// Every locale in the catalog, the default first: Python's
/// `ADMIN_LOCALES`.
pub const ADMIN_LOCALES: [AdminLocale; 2] = ["en", "pt-BR"];

/// Locale of an `AdminSite` built without one: Python's
/// `DEFAULT_ADMIN_LOCALE`.
pub const DEFAULT_ADMIN_LOCALE: AdminLocale = "en";

type Catalog = HashMap<String, HashMap<String, String>>;

/// The bundled catalog, `{locale: {key: template}}`: Python's
/// `ADMIN_MESSAGES`.
///
/// # Panics
///
/// Never in a build of this crate: the JSON is checked by the tests.
pub fn admin_messages() -> &'static HashMap<String, HashMap<String, String>> {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("assets/messages.json"))
            .expect("the bundled admin catalog is valid JSON")
    })
}

/// Python's `str.format(**params)` over `{name}` placeholders: `{{` and
/// `}}` print one brace, a placeholder without a value stays as written.
fn format_template(template: &str, params: &[(&str, String)]) -> String {
    let mut out: String = String::with_capacity(template.len());
    let mut rest: &str = template;
    while let Some(index) = rest.find(['{', '}']) {
        out.push_str(&rest[..index]);
        let tail: &str = &rest[index..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if let Some(stripped) = tail.strip_prefix('{')
            && let Some(close) = stripped.find('}')
            && let Some((_, value)) = params.iter().find(|(name, _)| *name == &stripped[..close])
        {
            out.push_str(value);
            rest = &stripped[close + 1..];
            continue;
        }
        out.push_str(&tail[..1]);
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// The text for `key` in `locale`: Python's `admin_text`.
///
/// Falls back to the default locale, then to the key itself. With no
/// `params` the template is returned as stored, braces included, as Python
/// skips `format` then.
///
/// ```
/// use tempest_rust_sdk::admin::admin_text;
///
/// assert_eq!(admin_text("pt-BR", "common.edit", &[]), "Editar");
/// assert_eq!(admin_text("en", "list.new", &[("model", "Product".to_owned())]), "New Product");
/// assert_eq!(admin_text("fr", "common.edit", &[]), "Edit");
/// ```
#[must_use]
pub fn admin_text(locale: &str, key: &str, params: &[(&str, String)]) -> String {
    let catalog: &Catalog = admin_messages();
    let template: &str = catalog
        .get(locale)
        .and_then(|messages| messages.get(key))
        .or_else(|| {
            catalog
                .get(DEFAULT_ADMIN_LOCALE)
                .and_then(|messages| messages.get(key))
        })
        .map_or(key, String::as_str);
    if params.is_empty() {
        template.to_owned()
    } else {
        format_template(template, params)
    }
}

/// The singular (`.one`) or plural (`.other`) text for `count`: Python's
/// `admin_plural`. `count` is also a placeholder.
///
/// ```
/// use tempest_rust_sdk::admin::admin_plural;
///
/// assert_eq!(admin_plural("en", "list.records", 1, &[]), "1 record");
/// assert_eq!(admin_plural("pt-BR", "list.records", 3, &[]), "3 registros");
/// ```
#[must_use]
pub fn admin_plural(locale: &str, key: &str, count: i64, params: &[(&str, String)]) -> String {
    let suffix: &str = if count == 1 { "one" } else { "other" };
    let mut all: Vec<(&str, String)> = vec![("count", count.to_string())];
    all.extend(params.iter().cloned());
    let mut full: String = String::with_capacity(key.len() + 6);
    let _ = write!(full, "{key}.{suffix}");
    admin_text(locale, &full, &all)
}

#[cfg(test)]
mod tests {
    use super::format_template;

    #[test]
    fn braces_follow_str_format() {
        assert_eq!(
            format_template("{{a}} {b} {c}", &[("b", "x".to_owned())]),
            "{a} x {c}"
        );
    }
}
