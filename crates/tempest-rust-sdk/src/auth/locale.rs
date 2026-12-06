//! The language of the bundled auth e-mails and pages: the port of
//! `tempest_fastapi_sdk.auth.locale`.
//!
//! The canonical tags are those of [`AuthLocale`]: `pt-BR` (the default)
//! and `en-US`.

use chrono::{DateTime, Utc};

use crate::exceptions::parse_accept_language;
use crate::settings::AuthLocale;

/// Query parameter carrying the locale from an e-mailed link to the page it
/// opens.
pub const LOCALE_QUERY_PARAM: &str = "lang";

/// Pick the best supported locale for an `Accept-Language` header, or
/// `default`: the Python `negotiate_locale`.
#[must_use]
pub fn negotiate_locale(accept_language: Option<&str>, default: AuthLocale) -> AuthLocale {
    parse_accept_language(accept_language)
        .iter()
        .find_map(|tag| AuthLocale::matching(tag))
        .unwrap_or(default)
}

/// Pick one locale for a whole auth flow: the `?lang=` of the link, then
/// the user's stored `locale`, then `Accept-Language`, then `default`.
///
/// The Python `resolve_locale`. A signal that is absent or names an
/// unsupported locale is skipped. `user_locale` is the value of the user's
/// `locale` column, when the user table has one.
#[must_use]
pub fn resolve_locale(
    user_locale: Option<&str>,
    query_locale: Option<&str>,
    accept_language: Option<&str>,
    default: AuthLocale,
) -> AuthLocale {
    query_locale
        .and_then(AuthLocale::matching)
        .or_else(|| user_locale.and_then(AuthLocale::matching))
        .unwrap_or_else(|| negotiate_locale(accept_language, default))
}

/// Append `?lang=<locale>` to an e-mailed link: the Python `stamp_locale`.
///
/// Every other query parameter is carried over verbatim. A non-blank
/// `lang` already there wins and the URL comes back unchanged; a blank
/// `lang=` is dropped and replaced; `LANG` (another name, since query names
/// are case-sensitive) is left alone.
#[must_use]
pub fn stamp_locale(url: &str, locale: AuthLocale) -> String {
    let (before_fragment, fragment): (&str, &str) = url.split_once('#').unwrap_or((url, ""));
    let (base, query): (&str, &str) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    let mut kept: Vec<String> = Vec::new();
    if !query.is_empty() {
        for segment in query.split('&') {
            let (name, value): (&str, &str) = segment.split_once('=').unwrap_or((segment, ""));
            if name == LOCALE_QUERY_PARAM {
                if !value.is_empty() {
                    return url.to_owned();
                }
                continue;
            }
            kept.push(segment.to_owned());
        }
    }
    kept.push(format!("{LOCALE_QUERY_PARAM}={}", locale.as_str()));
    let mut stamped: String = format!("{base}?{}", kept.join("&"));
    if !fragment.is_empty() {
        stamped.push('#');
        stamped.push_str(fragment);
    }
    stamped
}

/// Render a token expiry as `DD/MM/YYYY HH:MM (UTC)` (`pt-BR`) or
/// `YYYY-MM-DD HH:MM (UTC)` (`en-US`): the Python `format_expires_at`.
#[must_use]
pub fn format_expires_at(value: DateTime<Utc>, locale: AuthLocale) -> String {
    let pattern: &str = match locale {
        AuthLocale::PtBr => "%d/%m/%Y %H:%M",
        AuthLocale::EnUs => "%Y-%m-%d %H:%M",
    };
    format!("{} (UTC)", value.format(pattern))
}

/// The placeholder display name of an account nobody named: the Python
/// `default_display_name` (`AUTH_DEFAULT_DISPLAY_NAME`).
///
/// Social login stores it when the provider sends no name, so the row is
/// never blank and the user sees a word in their own language.
#[must_use]
pub const fn default_display_name(locale: AuthLocale) -> &'static str {
    match locale {
        AuthLocale::PtBr => "Você",
        AuthLocale::EnUs => "You",
    }
}

/// The localized subject or plain-text body of a transactional e-mail: the
/// Python `AUTH_EMAIL_MESSAGES[locale][key]`.
///
/// `key` is `<kind>_subject` or `<kind>_body`, `<kind>` one of
/// `activation`, `password_reset`, `email_change`, `email_verification` and
/// `email_changed_notice`. A body keeps its placeholder (`{url}`, or
/// `{new_email}`) for the caller to fill. An unknown key is `None`.
#[must_use]
pub fn auth_email_message(locale: AuthLocale, key: &str) -> Option<&'static str> {
    let pt: bool = locale == AuthLocale::PtBr;
    let text: &'static str = match key {
        "activation_subject" if pt => "Ative sua conta",
        "activation_subject" => "Activate your account",
        "activation_body" if pt => "Abra este link para ativar sua conta: {url}",
        "activation_body" => "Open this link to activate your account: {url}",
        "password_reset_subject" if pt => "Redefina sua senha",
        "password_reset_subject" => "Reset your password",
        "password_reset_body" if pt => "Abra este link para redefinir sua senha: {url}",
        "password_reset_body" => "Open this link to reset your password: {url}",
        "email_change_subject" if pt => "Confirme seu novo e-mail",
        "email_change_subject" => "Confirm your new email",
        "email_change_body" if pt => "Abra este link para confirmar seu novo e-mail: {url}",
        "email_change_body" => "Open this link to confirm your new email: {url}",
        "email_verification_subject" if pt => "Verifique seu e-mail",
        "email_verification_subject" => "Verify your email",
        "email_verification_body" if pt => "Abra este link para verificar seu e-mail: {url}",
        "email_verification_body" => "Open this link to verify your email: {url}",
        "email_changed_notice_subject" if pt => "Seu e-mail foi alterado",
        "email_changed_notice_subject" => "Your email was changed",
        "email_changed_notice_body" if pt => {
            "O e-mail da sua conta foi alterado para {new_email}. Se não foi você, fale com o suporte imediatamente."
        }
        "email_changed_notice_body" => {
            "Your account email was changed to {new_email}. If this wasn't you, contact support immediately."
        }
        _ => return None,
    };
    Some(text)
}

/// A localized message of the server-side auth pages: the Python
/// `auth_page_message` (`AUTH_PAGE_MESSAGES[locale][key]`).
///
/// `key` is one of `passwords_do_not_match`, `form_expired`,
/// `invalid_credentials`, `too_many_attempts`, `invalid_mfa_code`,
/// `mfa_expired`, `email_unavailable`, `email_taken`, or `field_<name>` for
/// the labels of the base signup fields (`email`, `password`, `name`). An
/// unknown key is `None`.
#[must_use]
pub fn auth_page_message(locale: AuthLocale, key: &str) -> Option<&'static str> {
    let pt: bool = locale == AuthLocale::PtBr;
    let text: &'static str = match key {
        "passwords_do_not_match" if pt => "As senhas não coincidem.",
        "passwords_do_not_match" => "Passwords do not match.",
        "field_email" => "E-mail",
        "field_password" if pt => "Senha",
        "field_password" => "Password",
        "field_name" if pt => "Nome",
        "field_name" => "Name",
        "email_taken" if pt => "Já existe uma conta com esse e-mail.",
        "email_taken" => "An account with this e-mail already exists.",
        "form_expired" if pt => "O formulário expirou. Tente de novo.",
        "form_expired" => "The form expired. Please try again.",
        "invalid_credentials" if pt => "E-mail ou senha inválidos.",
        "invalid_credentials" => "Invalid e-mail or password.",
        "too_many_attempts" if pt => "Muitas tentativas. Aguarde um pouco e tente de novo.",
        "too_many_attempts" => "Too many attempts. Wait a moment and try again.",
        "invalid_mfa_code" if pt => "Código inválido.",
        "invalid_mfa_code" => "Invalid code.",
        "mfa_expired" if pt => "A etapa de verificação expirou. Entre de novo.",
        "mfa_expired" => "The verification step expired. Please sign in again.",
        "email_unavailable" if pt => {
            "Não foi possível enviar o e-mail agora. Tente de novo em instantes."
        }
        "email_unavailable" => "The e-mail could not be sent right now. Try again shortly.",
        _ => return None,
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::{AuthLocale, resolve_locale, stamp_locale};

    #[test]
    fn stamp_locale_follows_the_python_cases() {
        assert_eq!(
            stamp_locale("https://a.io/x?token=t", AuthLocale::PtBr),
            "https://a.io/x?token=t&lang=pt-BR"
        );
        assert_eq!(
            stamp_locale("https://a.io/x?lang=en-US", AuthLocale::PtBr),
            "https://a.io/x?lang=en-US"
        );
        assert_eq!(
            stamp_locale("https://a.io/x?lang=&t=1#top", AuthLocale::EnUs),
            "https://a.io/x?t=1&lang=en-US#top"
        );
        assert_eq!(
            stamp_locale("https://a.io/x?LANG=en", AuthLocale::PtBr),
            "https://a.io/x?LANG=en&lang=pt-BR"
        );
    }

    #[test]
    fn the_query_outranks_the_stored_preference() {
        assert_eq!(
            resolve_locale(Some("pt-BR"), Some("en"), None, AuthLocale::PtBr),
            AuthLocale::EnUs
        );
        assert_eq!(
            resolve_locale(Some("fr-FR"), None, Some("en-US"), AuthLocale::PtBr),
            AuthLocale::EnUs
        );
    }
}
