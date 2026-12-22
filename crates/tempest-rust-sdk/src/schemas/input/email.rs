//! `EmailStr`: Pydantic's e-mail field, over the syntax checks of
//! `email-validator` (`check_deliverability=False`).
//!
//! The checks and messages of the ASCII path are `email-validator`'s, in
//! its order. Internationalized addresses are accepted with the same
//! character classes, without Unicode (NFC, UTS-46) normalization or IDNA
//! encoding: the domain is lowercased character by character (D11).

use std::fmt;
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use super::{FromInput, InputErrors};
use crate::schemas::validation::Loc;

/// Longest input Pydantic hands to `email-validator`.
const MAX_EMAIL_LENGTH: usize = 2048;
/// RFC 5321 limit on the whole address, in octets.
const EMAIL_MAX_LENGTH: usize = 254;
/// RFC 1035 limit on one label.
const DNS_LABEL_LENGTH_LIMIT: usize = 63;
/// RFC 1035 limit on a domain name.
const DOMAIN_MAX_LENGTH: usize = 253;
/// Mailbox names RFC 2142 makes case-insensitive: lowercased.
const CASE_INSENSITIVE_MAILBOX_NAMES: &[&str] = &[
    "info",
    "marketing",
    "sales",
    "support",
    "abuse",
    "noc",
    "security",
    "postmaster",
    "hostmaster",
    "usenet",
    "news",
    "webmaster",
    "www",
    "uucp",
    "ftp",
];
/// Domains that cannot receive mail: `SPECIAL_USE_DOMAIN_NAMES`.
const SPECIAL_USE_DOMAIN_NAMES: &[&str] =
    &["arpa", "invalid", "local", "localhost", "onion", "test"];
/// `atext` of RFC 5322, without the dot.
const ATEXT: &str = "!#$%&'*+-/=?^_`{|}~";

/// Pydantic's "pretty" address: `Name <addr>` or `"Name" <addr>`.
static PRETTY_EMAIL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"^\s*(?:((?:[\w!#$%&'*+\-/=?^_`{|}~]+\s+)*[\w!#$%&'*+\-/=?^_`{|}~]+)|"((?:[^"]|\")+)")?\s*<(.+)>\s*$"#,
    )
    .ok()
});

/// A validated e-mail address, normalized as Pydantic returns it: the
/// local part as typed, the domain lowercased.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmailStr(String);

impl EmailStr {
    /// The normalized address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Validate `value` as Pydantic's `EmailStr` does.
    ///
    /// # Errors
    ///
    /// The reason `email-validator` gives, without the
    /// `value is not a valid email address: ` prefix.
    pub fn parse(value: &str) -> Result<Self, String> {
        validate(value).map(Self)
    }
}

impl fmt::Display for EmailStr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<EmailStr> for String {
    fn from(value: EmailStr) -> Self {
        value.0
    }
}

impl Serialize for EmailStr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl FromInput for EmailStr {
    fn json_schema(_generator: &mut super::JsonSchemaGenerator) -> Map<String, Value> {
        super::json_schema::formatted("email")
    }

    fn input_text(&self) -> Option<String> {
        Some(self.to_string())
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let text: String = String::from_input(input, loc, errors)?;
        match validate(&text) {
            Ok(email) => Some(Self(email)),
            Err(reason) => {
                errors.push(
                    loc,
                    "value_error",
                    format!("value is not a valid email address: {reason}"),
                    input,
                    Some(Map::from_iter([("reason".to_owned(), Value::from(reason))])),
                );
                None
            }
        }
    }
}

/// `safe_character_display`: `repr` of a printable character, the Unicode
/// name of a space, the code point otherwise.
fn display(character: char) -> String {
    match character {
        '\\' => "\"\\\"".to_owned(),
        '\'' => "\"'\"".to_owned(),
        ' ' => "SPACE".to_owned(),
        '\u{a0}' => "NO-BREAK SPACE".to_owned(),
        other if other.is_control() || other.is_whitespace() => {
            format!("U+{:04X}", u32::from(other))
        }
        other => format!("'{other}'"),
    }
}

/// The sorted, comma-joined display of the characters `bad` selects.
fn bad_characters(text: &str, bad: impl Fn(char) -> bool) -> Option<String> {
    let mut shown: Vec<String> = text
        .chars()
        .filter(|character| bad(*character))
        .map(display)
        .collect();
    if shown.is_empty() {
        return None;
    }
    shown.sort();
    shown.dedup();
    Some(shown.join(", "))
}

fn is_atext(character: char) -> bool {
    character.is_ascii_alphanumeric() || ATEXT.contains(character)
}

fn is_atext_intl(character: char) -> bool {
    is_atext(character) || u32::from(character) >= 0x80
}

/// `DOT_ATOM_TEXT`: atoms of `atext` separated by single dots.
fn is_dot_atom(text: &str, atom: impl Fn(char) -> bool) -> bool {
    !text.is_empty()
        && text
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(&atom))
}

/// `get_length_reason`.
fn length_reason(length: usize, limit: usize) -> String {
    let diff: usize = length - limit;
    let suffix: &str = if diff > 1 { "s" } else { "" };
    format!("({diff} character{suffix} too many)")
}

/// `check_dot_atom`, in its order.
fn check_dot_atom(label: &str, start: &str, end: &str, hostname: bool) -> Result<(), String> {
    if label.ends_with('.') {
        return Err(end.replace("{}", "period"));
    }
    if label.starts_with('.') {
        return Err(start.replace("{}", "period"));
    }
    if label.contains("..") {
        return Err("An email address cannot have two periods in a row.".to_owned());
    }
    if hostname {
        if label.ends_with('-') {
            return Err(end.replace("{}", "hyphen"));
        }
        if label.starts_with('-') {
            return Err(start.replace("{}", "hyphen"));
        }
        if label.contains(".-") || label.contains("-.") {
            return Err(
                "An email address cannot have a period and a hyphen next to each other.".to_owned(),
            );
        }
    }
    Ok(())
}

/// Split at the first `@` outside quotes: `split_email` without display
/// names.
fn split(email: &str) -> Result<(String, String, bool), String> {
    let mut inside_quote: bool = false;
    let mut escaped: bool = false;
    let mut at: Option<usize> = None;
    for (index, character) in email.char_indices() {
        if inside_quote {
            if character == '\\' && !escaped {
                escaped = true;
            } else {
                if character == '"' && !escaped {
                    inside_quote = false;
                }
                escaped = false;
            }
        } else if character == '"' {
            inside_quote = true;
        } else if character == '<' {
            return Err(
                "A display name and angle brackets around the email address are not permitted here."
                    .to_owned(),
            );
        } else if character == '@' {
            at = Some(index);
            break;
        }
    }
    let Some(at) = at else {
        if email.contains('＠') {
            return Err("The email address has the \"full-width\" at-sign (@) character instead of a regular at-sign.".to_owned());
        }
        if email.contains('﹫') {
            return Err("The email address has the \"small commercial at\" character instead of a regular at-sign.".to_owned());
        }
        return Err("An email address must have an @-sign.".to_owned());
    };
    let local: &str = &email[..at];
    let domain: &str = &email[at + 1..];
    let quoted: bool = local.len() >= 2 && local.starts_with('"') && local.ends_with('"');
    Ok((local.to_owned(), domain.to_owned(), quoted))
}

fn validate_local(local: &str) -> Result<String, String> {
    if local.is_empty() {
        return Err("There must be something before the @-sign.".to_owned());
    }
    if is_dot_atom(local, is_atext) || is_dot_atom(local, is_atext_intl) {
        let lower: String = local.to_lowercase();
        if CASE_INSENSITIVE_MAILBOX_NAMES.contains(&lower.as_str()) {
            return Ok(lower);
        }
        return Ok(local.to_owned());
    }
    if let Some(shown) = bad_characters(local, |character| {
        character != '.' && !is_atext_intl(character)
    }) {
        return Err(format!(
            "The email address contains invalid characters before the @-sign: {shown}."
        ));
    }
    check_dot_atom(
        local,
        "An email address cannot start with a {}.",
        "An email address cannot have a {} immediately before the @-sign.",
        false,
    )?;
    Err("The email address contains invalid characters before the @-sign.".to_owned())
}

fn validate_domain(domain: &str) -> Result<String, String> {
    if domain.is_empty() {
        return Err("There must be something after the @-sign.".to_owned());
    }
    if domain.starts_with('[') && domain.ends_with(']') {
        return Err("A bracketed IP address after the @-sign is not allowed here.".to_owned());
    }
    if let Some(shown) = bad_characters(domain, |character| {
        !(character.is_ascii_alphanumeric()
            || character == '-'
            || character == '.'
            || u32::from(character) >= 0x80)
    }) {
        return Err(format!(
            "The part after the @-sign contains invalid characters: {shown}."
        ));
    }
    let domain: String = domain.to_lowercase();
    check_dot_atom(
        &domain,
        "An email address cannot have a {} immediately after the @-sign.",
        "An email address cannot end with a {}.",
        true,
    )?;
    for label in domain.split('.') {
        let bytes: &[u8] = label.as_bytes();
        if bytes.len() >= 4 && &bytes[2..4] == b"--" && !label.starts_with("xn") {
            return Err("An email address cannot have two letters followed by two dashes immediately after the @-sign or after a period, except Punycode.".to_owned());
        }
    }
    let length: usize = domain.chars().count();
    if length > DOMAIN_MAX_LENGTH {
        return Err(format!(
            "The email address is too long after the @-sign {}.",
            length_reason(length, DOMAIN_MAX_LENGTH)
        ));
    }
    for label in domain.split('.') {
        let length: usize = label.chars().count();
        if length > DNS_LABEL_LENGTH_LIMIT {
            return Err(format!(
                "After the @-sign, periods cannot be separated by so many characters {}.",
                length_reason(length, DNS_LABEL_LENGTH_LIMIT)
            ));
        }
    }
    if !domain.contains('.') {
        return Err("The part after the @-sign is not valid. It should have a period.".to_owned());
    }
    if !domain.chars().last().is_some_and(char::is_alphabetic) {
        return Err(
            "The part after the @-sign is not valid. It is not within a valid top-level domain."
                .to_owned(),
        );
    }
    for special in SPECIAL_USE_DOMAIN_NAMES {
        if domain == *special || domain.ends_with(&format!(".{special}")) {
            return Err("The part after the @-sign is a special-use or reserved name that cannot be used with email.".to_owned());
        }
    }
    Ok(domain)
}

/// Pydantic's `validate_email`, returning the normalized address.
fn validate(value: &str) -> Result<String, String> {
    if value.chars().count() > MAX_EMAIL_LENGTH {
        return Err(format!(
            "Length must not exceed {MAX_EMAIL_LENGTH} characters"
        ));
    }
    let address: String = PRETTY_EMAIL
        .as_ref()
        .and_then(|pattern| pattern.captures(value).ok().flatten())
        .and_then(|captures| captures.get(3).map(|found| found.as_str().to_owned()))
        .unwrap_or_else(|| value.to_owned());
    let email: &str = address.trim();
    let (local, domain, quoted): (String, String, bool) = split(email)?;
    if quoted {
        return Err("Quoting the part before the @-sign is not allowed here.".to_owned());
    }
    let local: String = validate_local(&local)?;
    let original_length: usize = local.len() + 1 + domain.len();
    let domain: String = validate_domain(&domain)?;
    if original_length > EMAIL_MAX_LENGTH {
        return Err(format!(
            "The email address is too long {}.",
            length_reason(original_length, EMAIL_MAX_LENGTH)
        ));
    }
    Ok(format!("{local}@{domain}"))
}

#[cfg(test)]
mod tests {
    use super::EmailStr;

    #[test]
    fn the_domain_is_lowercased_and_the_local_part_kept() {
        assert_eq!(
            EmailStr::parse("Ana.Silva@Example.COM").map(String::from),
            Ok("Ana.Silva@example.com".to_owned())
        );
        assert_eq!(
            EmailStr::parse("Support@example.com").map(String::from),
            Ok("support@example.com".to_owned())
        );
    }

    #[test]
    fn a_non_ascii_address_is_not_normalized() {
        assert_eq!(
            EmailStr::parse("jose\u{301}@example.com").map(String::from),
            Ok("jose\u{301}@example.com".to_owned())
        );
    }

    #[test]
    fn the_reasons_are_email_validators() {
        assert_eq!(
            EmailStr::parse("no-at-sign"),
            Err("An email address must have an @-sign.".to_owned())
        );
        assert_eq!(
            EmailStr::parse("a@b"),
            Err("The part after the @-sign is not valid. It should have a period.".to_owned())
        );
        assert_eq!(
            EmailStr::parse("a..b@example.com"),
            Err("An email address cannot have two periods in a row.".to_owned())
        );
    }
}
