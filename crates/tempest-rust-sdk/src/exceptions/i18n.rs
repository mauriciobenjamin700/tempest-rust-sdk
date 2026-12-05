//! Localized error messages: `Accept-Language` parsing and the catalog.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use indexmap::IndexMap;

use crate::exceptions::MessageParams;

/// Locale used when `Accept-Language` is absent or matches nothing.
pub const DEFAULT_LOCALE: &str = "pt-BR";

/// Prefix of the catalog keys that translate validation error types.
pub const VALIDATION_KEY_PREFIX: &str = "VALIDATION.";

/// The built-in PT-BR and EN-US translations, generated from the Python SDK
/// by `scripts/python_fixtures.py`.
const BUILTIN_TRANSLATIONS: &str = include_str!("builtin_translations.json");

/// Parse an `Accept-Language` header into locale tags by descending `q`.
///
/// Tags sharing a quality keep the order the client sent them in. `*` and
/// empty entries are dropped, and an unparsable `q` counts as `1.0`.
///
/// ```
/// use tempest_rust_sdk::parse_accept_language;
///
/// assert_eq!(
///     parse_accept_language(Some("pt-BR,pt;q=0.9,en;q=0.8")),
///     ["pt-BR", "pt", "en"],
/// );
/// ```
#[must_use]
pub fn parse_accept_language(header: Option<&str>) -> Vec<String> {
    let Some(header) = header.filter(|header| !header.is_empty()) else {
        return Vec::new();
    };
    let mut parsed: Vec<(f64, usize, &str)> = Vec::new();
    for (index, part) in header.split(',').enumerate() {
        let token: &str = part.trim();
        if token.is_empty() {
            continue;
        }
        let (tag, params): (&str, &str) = token.split_once(';').unwrap_or((token, ""));
        let tag: &str = tag.trim();
        if tag.is_empty() || tag == "*" {
            continue;
        }
        let quality: f64 = params
            .trim()
            .strip_prefix("q=")
            .and_then(|value| value.trim().parse::<f64>().ok())
            .unwrap_or(1.0);
        parsed.push((quality, index, tag));
    }
    parsed.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
    parsed
        .into_iter()
        .map(|(_, _, tag)| tag.to_owned())
        .collect()
}

/// Lower-case a locale tag and accept `_` as the separator.
fn normalize_locale(locale: &str) -> String {
    locale.trim().to_lowercase().replace('_', "-")
}

/// The primary subtag of a normalized tag: `pt` for `pt-br`.
fn primary_subtag(normalized: &str) -> &str {
    normalized.split('-').next().unwrap_or(normalized)
}

/// The placeholder names of a template, or `None` when it is malformed.
///
/// Follows Python's `str.format`: `{{` and `}}` are literal braces, and a
/// name stops at `.`, `[`, `!` or `:`.
fn template_fields(template: &str) -> Option<BTreeSet<String>> {
    let mut fields: BTreeSet<String> = BTreeSet::new();
    let mut chars = template.chars().peekable();
    while let Some(current) = chars.next() {
        match current {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
            }
            '{' => {
                let mut name: String = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(inner) => name.push(inner),
                        None => return None,
                    }
                }
                let end: usize = name.find(['.', '[', '!', ':']).unwrap_or(name.len());
                fields.insert(name[..end].to_owned());
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
            }
            '}' => return None,
            _ => {}
        }
    }
    Some(fields)
}

/// Replace every `{name}` with its param and unescape `{{` / `}}`.
fn format_template(template: &str, params: &MessageParams) -> Option<String> {
    let mut output: String = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(current) = chars.next() {
        match current {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                output.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                output.push('}');
            }
            '{' => {
                let mut name: String = String::new();
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                    name.push(inner);
                }
                output.push_str(params.get(&name)?);
            }
            other => output.push(other),
        }
    }
    Some(output)
}

/// Options of [`MessageCatalog::negotiate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiateOptions {
    /// Returned when no preferred locale matches the catalog.
    pub default_locale: String,
}

impl Default for NegotiateOptions {
    fn default() -> Self {
        Self {
            default_locale: DEFAULT_LOCALE.to_owned(),
        }
    }
}

/// Maps `(locale, key)` to message templates with locale fallback.
///
/// Locales match case-insensitively, first by the full tag (`pt-br`) and
/// then by the primary subtag (`pt`), so a catalog holding `pt-BR` answers
/// a request for `pt` and the other way round. The first locale registered
/// for a primary subtag wins it.
///
/// Templates use `{name}` placeholders, filled from the exception's
/// `message_params`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageCatalog {
    translations: IndexMap<String, HashMap<String, String>>,
    by_primary: HashMap<String, String>,
}

impl MessageCatalog {
    /// Build a catalog from `locale -> {message_key -> template}`.
    #[must_use]
    pub fn new<L, T, K, V>(translations: impl IntoIterator<Item = (L, T)>) -> Self
    where
        L: AsRef<str>,
        T: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut normalized: IndexMap<String, HashMap<String, String>> = IndexMap::new();
        for (locale, table) in translations {
            let entry: &mut HashMap<String, String> = normalized
                .entry(normalize_locale(locale.as_ref()))
                .or_default();
            entry.extend(
                table
                    .into_iter()
                    .map(|(key, value)| (key.into(), value.into())),
            );
        }
        let mut by_primary: HashMap<String, String> = HashMap::new();
        for locale in normalized.keys() {
            by_primary
                .entry(primary_subtag(locale).to_owned())
                .or_insert_with(|| locale.clone());
        }
        Self {
            translations: normalized,
            by_primary,
        }
    }

    /// The locale tags this catalog knows, lower-cased, in registration
    /// order.
    #[must_use]
    pub fn locales(&self) -> Vec<String> {
        self.translations.keys().cloned().collect()
    }

    /// The best-matching translation table for `locale`.
    fn table_for(&self, locale: &str) -> Option<&HashMap<String, String>> {
        let normalized: String = normalize_locale(locale);
        self.translations.get(&normalized).or_else(|| {
            self.by_primary
                .get(primary_subtag(&normalized))
                .and_then(|owner| self.translations.get(owner))
        })
    }

    /// Whether the catalog can resolve keys for `locale`.
    #[must_use]
    pub fn supports(&self, locale: &str) -> bool {
        let normalized: String = normalize_locale(locale);
        !normalized.is_empty()
            && (self.translations.contains_key(&normalized)
                || self.by_primary.contains_key(primary_subtag(&normalized)))
    }

    /// Pick the best available locale for an `Accept-Language` header.
    ///
    /// Returns the tag as the client sent it, or
    /// [`NegotiateOptions::default_locale`] when none matches.
    #[must_use]
    pub fn negotiate(&self, accept_language: Option<&str>, options: &NegotiateOptions) -> String {
        parse_accept_language(accept_language)
            .into_iter()
            .find(|tag| self.supports(tag))
            .unwrap_or_else(|| options.default_locale.clone())
    }

    /// Resolve a message key in a locale and fill its placeholders.
    ///
    /// Returns `None` when the key is unknown in the locale, when the
    /// template names a param that `params` does not carry, or when the
    /// template is malformed. The caller then keeps its own message, so a
    /// literal `{error}` never reaches the user. A template without
    /// placeholders comes back as stored.
    #[must_use]
    pub fn resolve(
        &self,
        key: &str,
        locale: &str,
        params: Option<&MessageParams>,
    ) -> Option<String> {
        let template: &String = self.table_for(locale)?.get(key)?;
        let fields: BTreeSet<String> = template_fields(template)?;
        if fields.is_empty() {
            return Some(template.clone());
        }
        let empty: MessageParams = MessageParams::new();
        let params: &MessageParams = params.unwrap_or(&empty);
        if !fields.iter().all(|field| params.contains_key(field)) {
            return None;
        }
        format_template(template, params)
    }

    /// The raw template of a key, placeholders included.
    #[must_use]
    pub fn template(&self, key: &str, locale: &str) -> Option<String> {
        self.table_for(locale)?.get(key).cloned()
    }

    /// A new catalog with `other` overlaid on this one, key by key.
    ///
    /// Lets a project add locales or override single messages without
    /// restating the built-in catalog.
    #[must_use]
    pub fn merge<L, T, K, V>(&self, other: impl IntoIterator<Item = (L, T)>) -> Self
    where
        L: AsRef<str>,
        T: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut merged: IndexMap<String, HashMap<String, String>> = self.translations.clone();
        for (locale, table) in other {
            merged
                .entry(normalize_locale(locale.as_ref()))
                .or_default()
                .extend(
                    table
                        .into_iter()
                        .map(|(key, value)| (key.into(), value.into())),
                );
        }
        Self::new(merged)
    }
}

/// A catalog with the PT-BR and EN-US messages of every built-in code.
///
/// Extend it with domain codes through [`MessageCatalog::merge`].
///
/// ```
/// use tempest_rust_sdk::default_message_catalog;
///
/// let catalog = default_message_catalog();
/// assert_eq!(catalog.resolve("NOT_FOUND", "pt", None).as_deref(), Some("Recurso não encontrado"));
/// ```
///
/// # Panics
///
/// Never in a published build: the embedded JSON is checked by the test
/// suite.
#[must_use]
pub fn default_message_catalog() -> MessageCatalog {
    static CATALOG: OnceLock<MessageCatalog> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let parsed: IndexMap<String, IndexMap<String, String>> =
                serde_json::from_str(BUILTIN_TRANSLATIONS)
                    .expect("builtin_translations.json is valid");
            MessageCatalog::new(parsed)
        })
        .clone()
}
