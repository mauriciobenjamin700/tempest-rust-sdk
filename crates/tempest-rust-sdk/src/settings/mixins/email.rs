//! `EmailSettings`: the SMTP configuration.

use crate::settings::{SecretStr, Settings};

/// Default of `SMTP_HOST`, compared by the production rule.
const DEFAULT_SMTP_HOST: &str = "localhost";

/// Default of `SMTP_FROM_ADDR`, compared by the production rule.
const DEFAULT_SMTP_FROM_ADDR: &str = "noreply@example.com";

/// First DNS labels of the development mail catchers refused in
/// production.
const DEV_SMTP_HOSTS: [&str; 2] = ["mailpit", "mailhog"];

/// Loopback hosts, refused only together with [`DEV_SMTP_PORT`].
const LOOPBACK_SMTP_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// The port Mailpit and `MailHog` publish.
const DEV_SMTP_PORT: i64 = 1025;

/// Submission port (RFC 6409): plain connect, then `STARTTLS`.
const STARTTLS_SMTP_PORT: i64 = 587;

/// Submissions port (RFC 8314): TLS from the first byte.
const IMPLICIT_TLS_SMTP_PORT: i64 = 465;

/// Sender domains that can never be a real `From` (RFC 2606, RFC 6761).
const PLACEHOLDER_EMAIL_DOMAINS: [&str; 4] =
    ["example.com", "example.net", "example.org", "localhost"];

/// Reserved top-level domains refused as sender domain.
const PLACEHOLDER_EMAIL_SUFFIXES: [&str; 4] = [".example", ".invalid", ".localhost", ".test"];

/// Whether a DNS name can never be a real public host: `example.com`,
/// `example.net`, `example.org`, `localhost` and their subdomains, and
/// anything under `.example`, `.invalid`, `.localhost` or `.test`. Any
/// case; a trailing dot is ignored. Python's `is_reserved_domain`.
pub(crate) fn is_reserved_domain(domain: &str) -> bool {
    let name: String = crate::python::strip(domain).to_lowercase();
    let name: &str = name.trim_end_matches('.');
    PLACEHOLDER_EMAIL_DOMAINS
        .iter()
        .any(|reserved| name == *reserved || name.ends_with(&format!(".{reserved}")))
        || PLACEHOLDER_EMAIL_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// SMTP configuration: the Python `EmailSettings`. Each field reads the
/// variable of the same name in upper case.
///
/// With `ENV=production` and `EMAIL_ENABLED` on, a development setup is
/// refused: a mail catcher host (`mailpit`, `mailhog`, as the first DNS
/// label), a loopback host on port 1025, the default `localhost` without
/// `SMTP_USERNAME`, a sender that is empty or on a reserved domain
/// (`noreply@example.com`, `@localhost`, `.test`...), and a TLS mode that
/// contradicts itself or the port (both flags on; `SMTP_USE_SSL` on 587;
/// `SMTP_USE_TLS` on 465). `EMAIL_ENABLED=false` skips the rule and lists
/// `"email"` in `disabled_integrations()`.
#[derive(Debug, Clone, PartialEq, Settings)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags are the Python fields, one environment variable each"
)]
#[settings(
    production_violations = Self::development_mail_in_production,
    disabled_integrations = Self::email_disabled
)]
pub struct EmailSettings {
    /// `EMAIL_ENABLED`: kill-switch of outgoing e-mail; `false` makes every
    /// send answer `503 INTEGRATION_DISABLED`. Default: `true`.
    #[settings(default = true)]
    pub email_enabled: bool,
    /// `SMTP_HOST`: hostname of the SMTP server. Default: `"localhost"`.
    #[settings(default = DEFAULT_SMTP_HOST)]
    pub smtp_host: String,
    /// `SMTP_PORT`: `587` for `STARTTLS`, `465` for SMTPS, `25` plain.
    /// Default: `587`.
    #[settings(default = 587, ge = 1, le = 65535)]
    pub smtp_port: i64,
    /// `SMTP_USERNAME`: auth username; `None` disables SMTP auth.
    pub smtp_username: Option<String>,
    /// `SMTP_PASSWORD`: auth password, paired with the username.
    pub smtp_password: Option<SecretStr>,
    /// `SMTP_FROM_ADDR`: default `From` address. Default:
    /// `"noreply@example.com"`.
    #[settings(default = DEFAULT_SMTP_FROM_ADDR)]
    pub smtp_from_addr: String,
    /// `SMTP_USE_TLS`: negotiate `STARTTLS` after connecting (port 587).
    /// Default: `true`.
    #[settings(default = true)]
    pub smtp_use_tls: bool,
    /// `SMTP_USE_SSL`: TLS from the first byte (SMTPS, port 465). Default:
    /// `false`.
    #[settings(default)]
    pub smtp_use_ssl: bool,
    /// `SMTP_TIMEOUT_SECONDS`: network timeout of SMTP operations. Default:
    /// `30.0`.
    #[settings(default = 30.0, gt = 0)]
    pub smtp_timeout_seconds: f64,
    /// `EMAIL_REQUIRE_TLS`: refuse to send when the server does not
    /// advertise `STARTTLS`, instead of falling back to clear text.
    /// Required in production unless `SMTP_USE_SSL` is on or `SMTP_HOST` is
    /// loopback. Default: `false`.
    #[settings(default)]
    pub email_require_tls: bool,
}

impl EmailSettings {
    /// The mailer these settings describe: Python's
    /// `EmailUtils(**settings.email_kwargs())`.
    ///
    /// `SMTP_USE_SSL` maps to `use_tls` (implicit TLS) and `SMTP_USE_TLS` to
    /// `use_starttls`: the names follow SMTP conventions, the mailer's
    /// follow the transport. With `EMAIL_ENABLED` off the mailer refuses
    /// every send with `IntegrationDisabledException`.
    #[cfg(feature = "email")]
    #[must_use]
    pub fn email_utils(&self) -> crate::email::EmailUtils {
        crate::email::EmailUtils::new(
            self.smtp_host.clone(),
            u16::try_from(self.smtp_port).unwrap_or(u16::MAX),
            self.smtp_from_addr.clone(),
            crate::email::EmailUtilsOptions {
                username: self.smtp_username.clone(),
                password: self
                    .smtp_password
                    .as_ref()
                    .map(|secret| secret.get_secret_value().to_owned()),
                use_tls: self.smtp_use_ssl,
                use_starttls: self.smtp_use_tls,
                require_tls: self.email_require_tls,
                timeout: std::time::Duration::from_secs_f64(self.smtp_timeout_seconds),
                enabled: self.email_enabled,
                template_dir: None,
            },
        )
    }

    /// Add `"email"` when `EMAIL_ENABLED` is off.
    fn email_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.email_enabled {
            disabled.push("email".to_owned());
        }
        disabled
    }

    /// Refuse a development mail catcher, a placeholder sender or a TLS
    /// mismatch, unless `EMAIL_ENABLED` is off.
    fn development_mail_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if !self.email_enabled {
            return violations;
        }
        let host: String = crate::python::strip(&self.smtp_host).to_lowercase();
        let first_label: &str = host.split('.').next().unwrap_or_default();
        if DEV_SMTP_HOSTS.contains(&first_label) {
            violations.push("SMTP_HOST: a development mail catcher".to_owned());
        } else if LOOPBACK_SMTP_HOSTS.contains(&host.as_str()) && self.smtp_port == DEV_SMTP_PORT {
            violations.push(
                "SMTP_PORT: loopback on 1025 is the Mailpit/MailHog development pair".to_owned(),
            );
        } else if self.smtp_host == DEFAULT_SMTP_HOST
            && self.smtp_username.as_deref().unwrap_or_default().is_empty()
        {
            violations
                .push("SMTP_HOST: still the declared default, with no SMTP_USERNAME".to_owned());
        }
        let sender: String = crate::python::strip(&self.smtp_from_addr).to_lowercase();
        let domain: &str = sender.rsplit_once('@').map_or("", |(_, domain)| domain);
        if self.smtp_from_addr == DEFAULT_SMTP_FROM_ADDR
            || domain.is_empty()
            || is_reserved_domain(domain)
        {
            violations.push(
                "SMTP_FROM_ADDR: empty or a reserved placeholder domain that cannot send real mail"
                    .to_owned(),
            );
        }
        if let Some(violation) = self.tls_mode_violation() {
            violations.push(violation.to_owned());
        }
        if !(self.smtp_use_ssl
            || self.email_require_tls
            || LOOPBACK_SMTP_HOSTS.contains(&host.as_str()))
        {
            violations.push(
                "EMAIL_REQUIRE_TLS: STARTTLS is opportunistic, so a man in the middle can strip \
                 it and read the AUTH in clear text; set EMAIL_REQUIRE_TLS=true (587) or \
                 SMTP_USE_SSL=true (465)"
                    .to_owned(),
            );
        }
        violations
    }

    /// A TLS mode that cannot work on the configured port; only 587 and
    /// 465 are judged.
    fn tls_mode_violation(&self) -> Option<&'static str> {
        if self.smtp_use_ssl && self.smtp_use_tls {
            return Some(
                "SMTP_USE_SSL: both SMTP_USE_SSL and SMTP_USE_TLS are true; turn one off — 587 \
                 needs SMTP_USE_TLS=true and SMTP_USE_SSL=false, 465 needs SMTP_USE_SSL=true and \
                 SMTP_USE_TLS=false",
            );
        }
        if self.smtp_use_ssl && self.smtp_port == STARTTLS_SMTP_PORT {
            return Some(
                "SMTP_USE_SSL: implicit TLS on 587, the STARTTLS port; 587 needs \
                 SMTP_USE_TLS=true and SMTP_USE_SSL=false (or move to SMTP_PORT=465)",
            );
        }
        if self.smtp_use_tls && self.smtp_port == IMPLICIT_TLS_SMTP_PORT {
            return Some(
                "SMTP_USE_TLS: STARTTLS on 465, the implicit-TLS port; 465 needs \
                 SMTP_USE_SSL=true and SMTP_USE_TLS=false (or move to SMTP_PORT=587)",
            );
        }
        None
    }
}
