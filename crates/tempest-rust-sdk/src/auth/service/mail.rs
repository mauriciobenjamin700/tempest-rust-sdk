//! The e-mail side of the flow: the delivery guard, rendering, sending now
//! or after the response, and the mailbox proof a link carries. The port
//! of `require_mail_delivery`, `_links_surface_in_production`,
//! `_send_email`, `_render_email`, `_maybe_send_activation_email`,
//! `_links_prove_mailbox`, `_mailed_address` and the module
//! `tempest_fastapi_sdk.auth.email_delivery`.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

use super::record::{user_email, user_text_column};
use super::single_use::IssuedToken;
use super::{AuthMailer, AuthUserModel, UserAuthService};
use crate::auth::locale::{auth_email_message, format_expires_at, resolve_locale, stamp_locale};
use crate::core::BoxFuture;
use crate::exceptions::{AppError, IntegrationDisabledException};
use crate::settings::AuthLocale;

/// Relative luminance above which a brand color takes dark text.
///
/// Ported from tempest-fastapi-sdk's `LIGHT_BACKGROUND_THRESHOLD`.
const LIGHT_BACKGROUND_THRESHOLD: f64 = 0.5;

/// The environments whose links may surface in a response.
const LINK_SURFACING_ENVIRONMENTS: [&str; 2] = ["development", "test"];

tokio::task_local! {
    static BACKGROUND: BackgroundEmails;
}

/// The sends deferred until after the response: Python's request-scoped
/// `BackgroundTasks`, as `bind_background_tasks` installs it.
///
/// The router runs each handler inside [`BackgroundEmails::scope`] and
/// spawns the collected sends once the handler answered successfully; a
/// handler that fails drops them, as FastAPI does.
#[derive(Clone, Default)]
pub struct BackgroundEmails {
    pending: Arc<Mutex<Vec<BoxFuture<'static, ()>>>>,
}

impl std::fmt::Debug for BackgroundEmails {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BackgroundEmails")
            .field("pending", &self.len())
            .finish()
    }
}

impl BackgroundEmails {
    /// An empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many sends are queued.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether nothing is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push(&self, send: BoxFuture<'static, ()>) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(send);
    }

    fn take(&self) -> Vec<BoxFuture<'static, ()>> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Run `future` with this queue as the request's background: the
    /// service defers its sends here while it runs.
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        BACKGROUND.scope(self.clone(), future).await
    }

    /// Spawn every queued send on the runtime and empty the queue.
    pub fn spawn(&self) {
        for send in self.take() {
            tokio::spawn(send);
        }
    }

    /// Run every queued send to completion, in order, and empty the queue.
    pub async fn run(&self) {
        for send in self.take() {
            send.await;
        }
    }

    /// The queue of the running request, when the router installed one.
    #[must_use]
    pub fn current() -> Option<Self> {
        BACKGROUND.try_with(Clone::clone).ok()
    }
}

/// What differs between the link e-mails: Python's
/// `_maybe_send_*_email` arguments.
pub(super) struct LinkEmail<'a> {
    /// The catalog prefix and log label (`password_reset`).
    pub(super) kind: &'a str,
    /// The template file.
    pub(super) template: &'a str,
    /// The context key the link goes under (`reset_url`).
    pub(super) url_key: &'a str,
    /// The recipient.
    pub(super) to: &'a str,
    /// More template context (`new_email`).
    pub(super) context: Map<String, Value>,
}

/// The domain of an address, for logs that must not carry the mailbox:
/// Python's `email_domain`. `"@?"` without an `@`.
#[must_use]
pub fn email_domain(address: &str) -> String {
    address
        .rsplit_once('@')
        .map_or_else(|| "@?".to_owned(), |(_, domain)| format!("@{domain}"))
}

/// Python's `relative_luminance`: `None` for a color that is not hex.
fn relative_luminance(color: &str) -> Option<f64> {
    let raw: &str = color.trim().strip_prefix('#')?;
    if !(raw.len() == 3 || raw.len() == 6) || !raw.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let expanded: String = if raw.len() == 3 {
        raw.chars().flat_map(|digit| [digit, digit]).collect()
    } else {
        raw.to_owned()
    };
    let channel = |index: usize| -> f64 {
        let value: f64 =
            f64::from(u8::from_str_radix(&expanded[index..index + 2], 16).unwrap_or(0)) / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4))
}

/// Whether a background needs dark text: Python's `is_light`.
fn is_light(color: &str) -> bool {
    relative_luminance(color).is_some_and(|luminance| luminance > LIGHT_BACKGROUND_THRESHOLD)
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// Refuse a flow whose link could not reach its owner: Python's
    /// `require_mail_delivery`.
    ///
    /// `carries_token` is `false` for a flow that only notifies.
    ///
    /// # Errors
    ///
    /// `503 INTEGRATION_DISABLED` (`email`) when links would surface in a
    /// production response, or the mailer is disabled and the link would
    /// not be returned instead.
    pub fn require_mail_delivery(&self, carries_token: bool) -> Result<(), AppError> {
        if carries_token && self.links_surface_in_production() {
            return Err(IntegrationDisabledException::new("email").into());
        }
        match self.email() {
            None => Ok(()),
            Some(mailer) if mailer.enabled() => Ok(()),
            Some(_) if carries_token && self.auth_settings().auth_return_token_in_response => {
                Ok(())
            }
            Some(_) => Err(IntegrationDisabledException::new("email").into()),
        }
    }

    /// The environment the production guard reads: the option, else the
    /// `ENV` variable.
    fn environment(&self) -> Option<String> {
        self.inner
            .environment
            .clone()
            .or_else(|| std::env::var("ENV").ok())
            .filter(|environment| !environment.is_empty())
    }

    /// Whether a link would land in a response outside development:
    /// Python's `_links_surface_in_production`.
    pub(super) fn links_surface_in_production(&self) -> bool {
        if self
            .environment()
            .is_some_and(|environment| LINK_SURFACING_ENVIRONMENTS.contains(&environment.as_str()))
        {
            return false;
        }
        self.email().is_none() || self.auth_settings().auth_return_token_in_response
    }

    /// Whether following a link proves the mailbox: only when it was
    /// mailed and never returned. Python's `_links_prove_mailbox`.
    pub(super) fn links_prove_mailbox(&self) -> bool {
        let settings = self.auth_settings();
        self.email().is_some()
            && !settings.auth_auto_activate
            && !settings.auth_return_token_in_response
    }

    /// The address a token is bound to, when its link proves the mailbox:
    /// Python's `_mailed_address`.
    pub(super) fn mailed_address(&self, user: &U::Model) -> Option<String> {
        self.links_prove_mailbox().then(|| user_email::<U>(user))
    }

    /// Send one e-mail now, or after the response when
    /// `AUTH_SEND_EMAILS_IN_BACKGROUND` is on and the router installed a
    /// queue: Python's `_send_email`. A no-op without a mailer.
    ///
    /// A deferred send that fails is logged with the recipient's domain
    /// only, since the response is already gone.
    ///
    /// # Errors
    ///
    /// The mailer's error, for a send made now.
    pub async fn send_email(
        &self,
        kind: &str,
        to: &str,
        subject: &str,
        body: &str,
        html: &str,
    ) -> Result<(), AppError> {
        let Some(mailer) = self.email() else {
            return Ok(());
        };
        let background: Option<BackgroundEmails> =
            if self.auth_settings().auth_send_emails_in_background {
                BackgroundEmails::current()
            } else {
                None
            };
        let Some(background) = background else {
            return mailer.send(to, subject, body, html).await;
        };
        let mailer: Arc<dyn AuthMailer> = Arc::clone(mailer);
        let (kind, to, subject, body, html): (String, String, String, String, String) = (
            kind.to_owned(),
            to.to_owned(),
            subject.to_owned(),
            body.to_owned(),
            html.to_owned(),
        );
        background.push(Box::pin(async move {
            if let Err(error) = mailer.send(&to, &subject, &body, &html).await {
                tracing::error!(
                    error = %error,
                    "Auth email {kind:?} to {} failed after the response was sent",
                    email_domain(&to)
                );
            }
        }));
        Ok(())
    }

    /// Render an auth template with the brand block the bundled layout
    /// reads: Python's `_render_email`.
    ///
    /// # Errors
    ///
    /// A `500` without a mailer, or when the template fails.
    pub fn render_email(
        &self,
        template_name: &str,
        mut context: Map<String, Value>,
        locale: AuthLocale,
    ) -> Result<String, AppError> {
        let Some(mailer) = self.email() else {
            return Err(AppError::default());
        };
        let settings = self.auth_settings();
        let color: &str = &settings.auth_email_brand_color;
        let light: bool = is_light(color);
        context.insert(
            "brand".to_owned(),
            json!({
                "name": settings.auth_email_brand_name,
                "color": color,
                "text_color": if light { "#0f172a" } else { "#ffffff" },
                "link_color": if light { "#1f2937" } else { color },
                "logo_url": settings.auth_email_brand_logo_url,
                "footer": settings.auth_email_footer_text,
            }),
        );
        mailer.render_template(
            template_name,
            &Value::Object(context),
            Some(locale.as_str()),
        )
    }

    /// The template view of a user: `email`, plus `name` and `locale` when
    /// the table has them.
    #[must_use]
    pub fn user_context(&self, user: &U::Model) -> Value {
        let mut fields: Map<String, Value> = Map::new();
        fields.insert("email".to_owned(), Value::from(user_email::<U>(user)));
        for optional in ["name", "locale"] {
            if let Some(text) = user_text_column::<U>(user, optional) {
                fields.insert(optional.to_owned(), Value::from(text));
            }
        }
        Value::Object(fields)
    }

    /// The locale the e-mails to `user` go out in: the stored `locale`,
    /// then `AUTH_DEFAULT_LOCALE`.
    #[must_use]
    pub fn user_locale(&self, user: &U::Model) -> AuthLocale {
        resolve_locale(
            user_text_column::<U>(user, "locale").as_deref(),
            None,
            None,
            self.auth_settings().auth_default_locale,
        )
    }

    /// Mail a link to `user`, unless links are returned instead: the
    /// shared body of Python's `_maybe_send_*_email`.
    ///
    /// The locale is the user's; the link is stamped with it unless
    /// `AUTH_STAMP_LOCALE_IN_LINK` is off. The template sees `user`, the
    /// stamped link under `link.url_key`, `expires_at`, `expires_at_str`
    /// and `link.context`; the subject and plain body are the catalog's
    /// `<kind>_subject` and `<kind>_body`, `{url}` substituted.
    pub(super) async fn send_link_email(
        &self,
        user: &U::Model,
        issued: &IssuedToken,
        link: LinkEmail<'_>,
    ) -> Result<(), AppError> {
        if self.email().is_none() || self.auth_settings().auth_return_token_in_response {
            return Ok(());
        }
        let locale: AuthLocale = self.user_locale(user);
        let url: String = if self.auth_settings().auth_stamp_locale_in_link {
            stamp_locale(&issued.url, locale)
        } else {
            issued.url.clone()
        };
        let mut context: Map<String, Value> = link.context;
        context.insert("user".to_owned(), self.user_context(user));
        context.insert(link.url_key.to_owned(), Value::from(url.as_str()));
        context.insert(
            "expires_at".to_owned(),
            Value::from(issued.expires_at.to_rfc3339()),
        );
        context.insert(
            "expires_at_str".to_owned(),
            Value::from(format_expires_at(issued.expires_at, locale)),
        );
        let html: String = self.render_email(link.template, context, locale)?;
        let subject: &str =
            auth_email_message(locale, &format!("{}_subject", link.kind)).unwrap_or_default();
        let body: String = auth_email_message(locale, &format!("{}_body", link.kind))
            .unwrap_or_default()
            .replace("{url}", &url);
        self.send_email(link.kind, link.to, subject, &body, &html)
            .await
    }

    /// Mail the activation link, unless it is returned instead: Python's
    /// `_maybe_send_activation_email`.
    ///
    /// # Errors
    ///
    /// A render failure, or the mailer's error for a send made now.
    pub async fn send_activation_email(
        &self,
        user: &U::Model,
        issued: &IssuedToken,
    ) -> Result<(), AppError> {
        let to: String = user_email::<U>(user);
        self.send_link_email(
            user,
            issued,
            LinkEmail {
                kind: "activation",
                template: &self.auth_settings().auth_activation_template,
                url_key: "activation_url",
                to: &to,
                context: Map::new(),
            },
        )
        .await
    }
}
