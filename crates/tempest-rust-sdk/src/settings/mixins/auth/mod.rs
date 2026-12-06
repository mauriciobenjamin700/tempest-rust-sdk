//! `AuthSettings`: the bundled signup, activation, reset, MFA, passkey,
//! social-login and cookie flows.

mod checks;
mod links;
mod values;

#[cfg(all(feature = "webauthn", feature = "api", feature = "db"))]
pub(crate) use links::split_scheme_host;
pub use values::{AuthLocale, CookieSameSite, TokenDelivery, WebAuthnRequirement};

use crate::settings::Settings;

/// Configuration of the bundled auth flows: the Python `AuthSettings`.
/// Each field reads the variable of the same name in upper case.
///
/// Every flag has the production default; `AUTH_AUTO_ACTIVATE` and
/// `AUTH_RETURN_TOKEN_IN_RESPONSE` are for development and CI only.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) both of those are
/// refused, and so is every e-mailed link template
/// (`AUTH_ACTIVATION_URL_TEMPLATE`, `AUTH_PASSWORD_RESET_URL_TEMPLATE`,
/// `AUTH_EMAIL_CHANGE_URL_TEMPLATE`, `AUTH_EMAIL_VERIFICATION_URL_TEMPLATE`)
/// that is not `https` or whose host nobody else can reach (`localhost`, a
/// loopback or unspecified address, a reserved name such as `example.com`
/// or `*.test`). The link rule is skipped when the settings struct
/// switched the e-mail integration off (`"email"` among its
/// [`disabled_integrations`](crate::settings::BaseAppSettings::disabled_integrations)),
/// because the link then never leaves the process.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per Python flag, each its own environment variable"
)]
#[settings(production_violations_with_disabled = Self::development_values_in_production)]
pub struct AuthSettings {
    /// `AUTH_SIGNUP_ENABLED`: Mount `POST /auth/signup`; `false` leaves the
    /// route out of the application and the OpenAPI schema, for a closed
    /// system. Default: `true`.
    #[settings(default = true)]
    pub auth_signup_enabled: bool,
    /// `AUTH_AUTO_ACTIVATE`: Mark users active on signup and skip the
    /// activation e-mail. Development only: refused in production. Default:
    /// `false`.
    #[settings(default)]
    pub auth_auto_activate: bool,
    /// `AUTH_REVEAL_INACTIVE_ACCOUNT`: Answer `403 ACCOUNT_INACTIVE` to the
    /// right password on a deactivated account instead of the generic `401`.
    /// Default: `false`.
    #[settings(default)]
    pub auth_reveal_inactive_account: bool,
    /// `AUTH_RETURN_TOKEN_IN_RESPONSE`: Include the activation / reset link in
    /// the JSON response. Development only: refused in production. Default:
    /// `false`.
    #[settings(default)]
    pub auth_return_token_in_response: bool,
    /// `AUTH_SEND_EMAILS_IN_BACKGROUND`: Send the auth e-mails after the
    /// response, so its timing does not reveal whether one was sent and an SMTP
    /// failure is logged instead of answering `503`. Default: `false`.
    #[settings(default)]
    pub auth_send_emails_in_background: bool,
    /// `AUTH_ACTIVATION_TTL_SECONDS`: Seconds an activation token stays valid,
    /// at least 60. Default: `604800` (7 days).
    #[settings(default = 604_800, ge = 60)]
    pub auth_activation_ttl_seconds: i64,
    /// `AUTH_PASSWORD_RESET_TTL_SECONDS`: Seconds a password-reset token stays
    /// valid, at least 60. Default: `3600`.
    #[settings(default = 3600, ge = 60)]
    pub auth_password_reset_ttl_seconds: i64,
    /// `AUTH_ACTIVATION_URL_TEMPLATE`: Front-end activation URL; `{token}` is
    /// replaced. Must be `https` on a public host in production. Default:
    /// `http://localhost:3000/activate?token={token}`.
    #[settings(default = "http://localhost:3000/activate?token={token}")]
    pub auth_activation_url_template: String,
    /// `AUTH_PASSWORD_RESET_URL_TEMPLATE`: Front-end password-reset URL;
    /// `{token}` is replaced. Must be `https` on a public host in production.
    /// Default: `http://localhost:3000/reset-password?token={token}`.
    #[settings(default = "http://localhost:3000/reset-password?token={token}")]
    pub auth_password_reset_url_template: String,
    /// `AUTH_EMAIL_BRAND_NAME`: Name in the header of the bundled e-mails;
    /// empty leaves the header out. Default: `""`.
    #[settings(default)]
    pub auth_email_brand_name: String,
    /// `AUTH_EMAIL_BRAND_COLOR`: Hex color (`#rgb` / `#rrggbb`) of the e-mail
    /// button and accents, stripped; anything else is refused. Default:
    /// `#2563eb`.
    #[settings(default = "#2563eb", validate = Self::check_brand_color)]
    pub auth_email_brand_color: String,
    /// `AUTH_EMAIL_BRAND_LOGO_URL`: Absolute `http(s)` URL of the logo shown
    /// instead of the name, stripped; a relative path is refused. Default:
    /// `""`.
    #[settings(default, validate = Self::check_brand_logo_url)]
    pub auth_email_brand_logo_url: String,
    /// `AUTH_EMAIL_FOOTER_TEXT`: Extra line in the e-mail footer. Default:
    /// `""`.
    #[settings(default)]
    pub auth_email_footer_text: String,
    /// `AUTH_ACTIVATION_TEMPLATE`: Activation e-mail template file. Default:
    /// `activation.html`.
    #[settings(default = "activation.html")]
    pub auth_activation_template: String,
    /// `AUTH_PASSWORD_RESET_TEMPLATE`: Password-reset e-mail template file.
    /// Default: `password_reset.html`.
    #[settings(default = "password_reset.html")]
    pub auth_password_reset_template: String,
    /// `AUTH_PASSWORD_MIN_LENGTH`: Minimum password length in characters, at
    /// least 1. The request schemas impose no bound of their own. Default: `8`.
    #[settings(default = 8, ge = 1)]
    pub auth_password_min_length: i64,
    /// `AUTH_PASSWORD_MAX_BYTES`: Maximum password length in UTF-8 bytes, at
    /// least 1; 72 is the bcrypt limit. Default: `72`.
    #[settings(default = 72, ge = 1)]
    pub auth_password_max_bytes: i64,
    /// `AUTH_PASSWORD_REQUIRE_COMPLEXITY`: Require a lowercase and an uppercase
    /// letter, a digit and a symbol, and a length of at least 8. Default:
    /// `false`.
    #[settings(default)]
    pub auth_password_require_complexity: bool,
    /// `AUTH_BACKEND_LINKS`: Mount the backend-rendered activation and reset
    /// pages, so the e-mailed link points at the backend. Default: `false`.
    #[settings(default)]
    pub auth_backend_links: bool,
    /// `AUTH_LOGIN_URL`: Login URL of the button on the backend success pages;
    /// `None` hides it. Default: `None`.
    pub auth_login_url: Option<String>,
    /// `AUTH_DEFAULT_LOCALE`: Language of the bundled e-mails and pages when no
    /// other signal exists, normalized loosely (`PT_br`, `ptbr`, `en`);
    /// anything unrecognized is `pt-BR`. Default: `pt-BR`.
    #[settings(default)]
    pub auth_default_locale: AuthLocale,
    /// `AUTH_STAMP_LOCALE_IN_LINK`: Append `?lang=` to the e-mailed links, so
    /// the page opens in the e-mail's language. Default: `true`.
    #[settings(default = true)]
    pub auth_stamp_locale_in_link: bool,
    /// `AUTH_ACTIVATION_SUCCESS_TEMPLATE`: Backend activation success page
    /// template. Default: `activation_success.html`.
    #[settings(default = "activation_success.html")]
    pub auth_activation_success_template: String,
    /// `AUTH_ACTIVATION_ERROR_TEMPLATE`: Backend activation error page
    /// template. Default: `activation_error.html`.
    #[settings(default = "activation_error.html")]
    pub auth_activation_error_template: String,
    /// `AUTH_PASSWORD_RESET_FORM_TEMPLATE`: Backend password-reset form
    /// template. Default: `password_reset_form.html`.
    #[settings(default = "password_reset_form.html")]
    pub auth_password_reset_form_template: String,
    /// `AUTH_PASSWORD_RESET_SUCCESS_TEMPLATE`: Backend password-reset success
    /// page template. Default: `password_reset_success.html`.
    #[settings(default = "password_reset_success.html")]
    pub auth_password_reset_success_template: String,
    /// `AUTH_PASSWORD_RESET_ERROR_TEMPLATE`: Backend password-reset error page
    /// template. Default: `password_reset_error.html`.
    #[settings(default = "password_reset_error.html")]
    pub auth_password_reset_error_template: String,
    /// `AUTH_PAGES_PREFIX`: Mount prefix of the server-side auth pages: empty
    /// (the site root) or a path starting with `/` and not ending with one.
    /// Default: `""`.
    #[settings(default, validate = Self::check_pages_prefix)]
    pub auth_pages_prefix: String,
    /// `AUTH_PAGES_LOGIN_REDIRECT`: Where the pages send the browser after a
    /// login without `next`; only a path on this site is accepted. Default:
    /// `/`.
    #[settings(default = "/", validate = Self::check_login_redirect)]
    pub auth_pages_login_redirect: String,
    /// `AUTH_PAGES_LOGOUT_REDIRECT`: Where the pages send the browser after
    /// logout, a path on this site; `None` goes to the login page. Default:
    /// `None`.
    #[settings(validate = Self::check_logout_redirect)]
    pub auth_pages_logout_redirect: Option<String>,
    /// `AUTH_LOGIN_PAGE_TEMPLATE`: Server-side login page template. Default:
    /// `login.html`.
    #[settings(default = "login.html")]
    pub auth_login_page_template: String,
    /// `AUTH_LOGIN_MFA_PAGE_TEMPLATE`: Server-side second-factor page template.
    /// Default: `login_mfa.html`.
    #[settings(default = "login_mfa.html")]
    pub auth_login_mfa_page_template: String,
    /// `AUTH_SIGNUP_PAGE_TEMPLATE`: Server-side signup page template. Default:
    /// `signup.html`.
    #[settings(default = "signup.html")]
    pub auth_signup_page_template: String,
    /// `AUTH_SIGNUP_DONE_TEMPLATE`: Server-side "check your e-mail" page
    /// template. Default: `signup_done.html`.
    #[settings(default = "signup_done.html")]
    pub auth_signup_done_template: String,
    /// `AUTH_ACTIVATION_REQUEST_PAGE_TEMPLATE`: Server-side "resend the
    /// activation link" page template. Default: `activation_request.html`.
    #[settings(default = "activation_request.html")]
    pub auth_activation_request_page_template: String,
    /// `AUTH_ACTIVATION_REQUEST_DONE_TEMPLATE`: Server-side "link sent if the
    /// account exists" page template. Default: `activation_request_done.html`.
    #[settings(default = "activation_request_done.html")]
    pub auth_activation_request_done_template: String,
    /// `AUTH_EMAIL_CHANGE_TTL_SECONDS`: Seconds an e-mail change confirmation
    /// token stays valid, at least 60. Default: `3600`.
    #[settings(default = 3600, ge = 60)]
    pub auth_email_change_ttl_seconds: i64,
    /// `AUTH_EMAIL_VERIFICATION_TTL_SECONDS`: Seconds an e-mail re-verification
    /// token stays valid, at least 60. Default: `86400`.
    #[settings(default = 86_400, ge = 60)]
    pub auth_email_verification_ttl_seconds: i64,
    /// `AUTH_EMAIL_CHANGE_URL_TEMPLATE`: Front-end URL confirming an e-mail
    /// change; `{token}` is replaced. Must be `https` on a public host in
    /// production. Default: `http://localhost:3000/confirm-
    /// email?token={token}`.
    #[settings(default = "http://localhost:3000/confirm-email?token={token}")]
    pub auth_email_change_url_template: String,
    /// `AUTH_EMAIL_VERIFICATION_URL_TEMPLATE`: Front-end URL confirming the
    /// current e-mail; `{token}` is replaced. Must be `https` on a public host
    /// in production. Default: `http://localhost:3000/verify-
    /// email?token={token}`.
    #[settings(default = "http://localhost:3000/verify-email?token={token}")]
    pub auth_email_verification_url_template: String,
    /// `AUTH_EMAIL_CHANGE_TEMPLATE`: E-mail change confirmation template, sent
    /// to the new address. Default: `email_change.html`.
    #[settings(default = "email_change.html")]
    pub auth_email_change_template: String,
    /// `AUTH_EMAIL_VERIFICATION_TEMPLATE`: E-mail re-verification template.
    /// Default: `email_verification.html`.
    #[settings(default = "email_verification.html")]
    pub auth_email_verification_template: String,
    /// `AUTH_EMAIL_CHANGED_NOTICE_TEMPLATE`: Security notice sent to the old
    /// address after a change. Default: `email_changed_notice.html`.
    #[settings(default = "email_changed_notice.html")]
    pub auth_email_changed_notice_template: String,
    /// `AUTH_EMAIL_CHANGE_NOTIFY_OLD`: Alert the previous address once an
    /// e-mail change is confirmed. Default: `true`.
    #[settings(default = true)]
    pub auth_email_change_notify_old: bool,
    /// `AUTH_EMAIL_RECOVERY_ENABLED`: Mount the unauthenticated `POST
    /// /auth/email-recovery/request`, which moves an account to a new e-mail on
    /// proof of the password. Default: `false`.
    #[settings(default)]
    pub auth_email_recovery_enabled: bool,
    /// `AUTH_EMAIL_CHANGE_SUCCESS_TEMPLATE`: Backend e-mail change success page
    /// template. Default: `email_change_success.html`.
    #[settings(default = "email_change_success.html")]
    pub auth_email_change_success_template: String,
    /// `AUTH_EMAIL_CHANGE_ERROR_TEMPLATE`: Backend e-mail change error page
    /// template. Default: `email_change_error.html`.
    #[settings(default = "email_change_error.html")]
    pub auth_email_change_error_template: String,
    /// `AUTH_EMAIL_VERIFICATION_SUCCESS_TEMPLATE`: Backend e-mail verification
    /// success page template. Default: `email_verification_success.html`.
    #[settings(default = "email_verification_success.html")]
    pub auth_email_verification_success_template: String,
    /// `AUTH_EMAIL_VERIFICATION_ERROR_TEMPLATE`: Backend e-mail verification
    /// error page template. Default: `email_verification_error.html`.
    #[settings(default = "email_verification_error.html")]
    pub auth_email_verification_error_template: String,
    /// `AUTH_MFA_ENABLED`: Mount the MFA endpoints and the TOTP login step.
    /// Default: `false`.
    #[settings(default)]
    pub auth_mfa_enabled: bool,
    /// `AUTH_MFA_ISSUER`: Issuer shown in the authenticator app. Default:
    /// `Tempest`.
    #[settings(default = "Tempest")]
    pub auth_mfa_issuer: String,
    /// `AUTH_MFA_RECOVERY_CODES_COUNT`: Single-use recovery codes generated at
    /// enrollment, 2 to 50. Default: `10`.
    #[settings(default = 10, ge = 2, le = 50)]
    pub auth_mfa_recovery_codes_count: i64,
    /// `AUTH_MFA_TOKEN_TTL_SECONDS`: Seconds the intermediate MFA login token
    /// lives, 30 to 900. Default: `300`.
    #[settings(default = 300, ge = 30, le = 900)]
    pub auth_mfa_token_ttl_seconds: i64,
    /// `AUTH_MFA_VERIFY_WINDOW`: TOTP clock-drift tolerance in 30-second steps,
    /// 0 to 4. Default: `1`.
    #[settings(default = 1, ge = 0, le = 4)]
    pub auth_mfa_verify_window: i64,
    /// `AUTH_WEBAUTHN_ENABLED`: Mount the passkey (`WebAuthn`) endpoints.
    /// Default: `false`.
    #[settings(default)]
    pub auth_webauthn_enabled: bool,
    /// `AUTH_WEBAUTHN_RP_ID`: Relying-party ID, the domain the credential is
    /// bound to. Default: `""`.
    #[settings(default)]
    pub auth_webauthn_rp_id: String,
    /// `AUTH_WEBAUTHN_RP_NAME`: Product name the browser shows. Default:
    /// `Tempest`.
    #[settings(default = "Tempest")]
    pub auth_webauthn_rp_name: String,
    /// `AUTH_WEBAUTHN_ALLOWED_ORIGINS`: Exact origins allowed to complete a
    /// ceremony, as JSON; empty applies the `fido2` rule (`https://` on the RP
    /// ID and its subdomains). Default: `[]`.
    #[settings(default)]
    pub auth_webauthn_allowed_origins: Vec<String>,
    /// `AUTH_WEBAUTHN_USER_VERIFICATION`: Whether the authenticator must verify
    /// the user. Default: `preferred`.
    #[settings(default)]
    pub auth_webauthn_user_verification: WebAuthnRequirement,
    /// `AUTH_WEBAUTHN_RESIDENT_KEY`: Whether the credential must be
    /// discoverable. Default: `preferred`.
    #[settings(default)]
    pub auth_webauthn_resident_key: WebAuthnRequirement,
    /// `AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS`: Seconds the ceremony state lives
    /// between its two halves, 30 to 900. Default: `300`.
    #[settings(default = 300, ge = 30, le = 900)]
    pub auth_webauthn_challenge_ttl_seconds: i64,
    /// `AUTH_SINGLE_ACTIVE_TOKEN`: Issuing an account token spends the user's
    /// other unused tokens of the same purpose, so only the newest link works.
    /// Default: `true`.
    #[settings(default = true)]
    pub auth_single_active_token: bool,
    /// `AUTH_OAUTH_ENABLED`: Mount the social-login (`/auth/oauth/*`)
    /// endpoints. Default: `false`.
    #[settings(default)]
    pub auth_oauth_enabled: bool,
    /// `AUTH_OAUTH_STATE_COOKIE_NAME`: Cookie carrying the CSRF state between
    /// the redirect and the callback. Default: `oauth_state`.
    #[settings(default = "oauth_state")]
    pub auth_oauth_state_cookie_name: String,
    /// `AUTH_OAUTH_STATE_TTL_SECONDS`: Seconds the state cookie lives, 30 to
    /// 3600. Default: `600`.
    #[settings(default = 600, ge = 30, le = 3600)]
    pub auth_oauth_state_ttl_seconds: i64,
    /// `AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL`: Attach a new provider identity to
    /// the existing account with the same e-mail when the provider states it
    /// verified the address. Default: `false`.
    #[settings(default)]
    pub auth_oauth_link_by_verified_email: bool,
    /// `AUTH_OAUTH_ALLOW_ACCOUNT_CREATION`: Whether the OAuth callback may
    /// create a user; `None` inherits `AUTH_SIGNUP_ENABLED`. Default: `None`.
    pub auth_oauth_allow_account_creation: Option<bool>,
    /// `AUTH_TOKEN_DELIVERY`: How login and refresh return the JWT pair:
    /// `bearer`, `cookie` or `both`. Default: `bearer`.
    #[settings(default)]
    pub auth_token_delivery: TokenDelivery,
    /// `AUTH_COOKIE_SECURE`: Flag the auth cookies `Secure`. Default: `true`.
    #[settings(default = true)]
    pub auth_cookie_secure: bool,
    /// `AUTH_COOKIE_SAMESITE`: `SameSite` of the auth cookies: `lax`, `strict`
    /// or `none`. Default: `lax`.
    #[settings(default)]
    pub auth_cookie_samesite: CookieSameSite,
    /// `AUTH_COOKIE_DOMAIN`: Explicit cookie `Domain`; `None` binds the cookie
    /// to the host. Default: `None`.
    pub auth_cookie_domain: Option<String>,
    /// `AUTH_ACCESS_COOKIE_NAME`: Cookie carrying the access token. Default:
    /// `access_token`.
    #[settings(default = "access_token")]
    pub auth_access_cookie_name: String,
    /// `AUTH_REFRESH_COOKIE_NAME`: Cookie carrying the refresh token, scoped to
    /// the refresh path. Default: `refresh_token`.
    #[settings(default = "refresh_token")]
    pub auth_refresh_cookie_name: String,
}

impl AuthSettings {
    /// The templates whose rendered URL travels inside an auth e-mail, by
    /// variable name: the Python `AUTH_EMAIL_LINK_FIELDS`. `AUTH_LOGIN_URL`
    /// is not one: it is a button on a backend page.
    fn email_link_templates(&self) -> [(&'static str, &str); 4] {
        [
            (
                "AUTH_ACTIVATION_URL_TEMPLATE",
                &self.auth_activation_url_template,
            ),
            (
                "AUTH_PASSWORD_RESET_URL_TEMPLATE",
                &self.auth_password_reset_url_template,
            ),
            (
                "AUTH_EMAIL_CHANGE_URL_TEMPLATE",
                &self.auth_email_change_url_template,
            ),
            (
                "AUTH_EMAIL_VERIFICATION_URL_TEMPLATE",
                &self.auth_email_verification_url_template,
            ),
        ]
    }

    /// Refuse the development switches, and the e-mailed links a real user
    /// could not open unless the e-mail integration is off.
    fn development_values_in_production(
        &self,
        mut violations: Vec<String>,
        disabled: &[String],
    ) -> Vec<String> {
        if self.auth_auto_activate {
            violations.push(
                "AUTH_AUTO_ACTIVATE: activates every signup without proof that the e-mail \
                 address belongs to whoever signed up"
                    .to_owned(),
            );
        }
        if self.auth_return_token_in_response {
            violations.push(
                "AUTH_RETURN_TOKEN_IN_RESPONSE: hands the e-mailed links to the anonymous \
                 caller instead of the mailbox"
                    .to_owned(),
            );
        }
        if disabled.iter().any(|integration| integration == "email") {
            return violations;
        }
        for (field, template) in self.email_link_templates() {
            if let Some(entry) = links::email_link_violation(field, template) {
                violations.push(entry);
            }
        }
        violations
    }
}
