//! Jinja templates for e-mail bodies: the port of
//! `EmailUtils.render_template`.
//!
//! Rendered by `minijinja`, with HTML auto-escaping for `.html`, `.htm` and
//! `.xml` and the escaping of `markupsafe` (`&#39;` and `&#34;`, `/` left
//! as is), so a bundled auth e-mail comes out byte for byte the one the
//! Python SDK sends.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use minijinja::{AutoEscape, Environment, Error, ErrorKind, Output, State, Value};

/// Locale whose bundled templates a render without a locale reaches: the
/// Python `DEFAULT_AUTH_LOCALE`.
const BUNDLED_DEFAULT_LOCALE: &str = "pt-BR";

/// The bundled auth e-mails, by path under the bundled root.
const BUNDLED: &[(&str, &str)] = &[
    (
        "_email_layout.html",
        include_str!("templates/_email_layout.html"),
    ),
    (
        "pt-BR/activation.html",
        include_str!("templates/pt-BR/activation.html"),
    ),
    (
        "pt-BR/password_reset.html",
        include_str!("templates/pt-BR/password_reset.html"),
    ),
    (
        "pt-BR/email_change.html",
        include_str!("templates/pt-BR/email_change.html"),
    ),
    (
        "pt-BR/email_verification.html",
        include_str!("templates/pt-BR/email_verification.html"),
    ),
    (
        "pt-BR/email_changed_notice.html",
        include_str!("templates/pt-BR/email_changed_notice.html"),
    ),
    (
        "en-US/activation.html",
        include_str!("templates/en-US/activation.html"),
    ),
    (
        "en-US/password_reset.html",
        include_str!("templates/en-US/password_reset.html"),
    ),
    (
        "en-US/email_change.html",
        include_str!("templates/en-US/email_change.html"),
    ),
    (
        "en-US/email_verification.html",
        include_str!("templates/en-US/email_verification.html"),
    ),
    (
        "en-US/email_changed_notice.html",
        include_str!("templates/en-US/email_changed_notice.html"),
    ),
];

/// Why a template did not render.
#[derive(Debug)]
pub struct TemplateError(Error);

impl fmt::Display for TemplateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "template error: {}", self.0)
    }
}

impl std::error::Error for TemplateError {}

/// One place a template is looked up: a directory of the project, or a
/// folder of the bundled set.
#[derive(Debug, Clone)]
enum Source {
    Directory(PathBuf),
    Bundled(&'static str),
}

impl Source {
    fn load(&self, name: &str) -> Option<String> {
        match self {
            Self::Directory(directory) => std::fs::read_to_string(directory.join(name)).ok(),
            Self::Bundled(folder) => {
                let path: String = if folder.is_empty() {
                    name.to_owned()
                } else {
                    format!("{folder}/{name}")
                };
                BUNDLED
                    .iter()
                    .find(|(bundled, _)| *bundled == path)
                    .map(|(_, source)| (*source).to_owned())
            }
        }
    }
}

/// `markupsafe.escape`: the five characters Jinja escapes, with the
/// numeric references Python writes.
fn markupsafe_escape(text: &str) -> String {
    let mut escaped: String = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&#34;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Print a value as Jinja's autoescaping environment prints it.
fn formatter(
    output: &mut Output<'_>,
    state: &mut State<'_, '_>,
    value: &Value,
) -> Result<(), Error> {
    if matches!(state.auto_escape(), AutoEscape::Html)
        && !value.is_safe()
        && !value.is_undefined()
        && !value.is_none()
    {
        return output
            .write_str(&markupsafe_escape(&value.to_string()))
            .map_err(|_| Error::new(ErrorKind::WriteFailure, "could not write the output"));
    }
    minijinja::escape_formatter(output, state, value)
}

/// `select_autoescape(["html", "htm", "xml"])`.
fn auto_escape(name: &str) -> AutoEscape {
    let escaped: bool = Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            ["html", "htm", "xml"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    if escaped {
        AutoEscape::Html
    } else {
        AutoEscape::None
    }
}

/// The search path and the environment of one locale.
fn environment(sources: Vec<Source>) -> Environment<'static> {
    let mut environment: Environment<'static> = Environment::new();
    environment.set_auto_escape_callback(auto_escape);
    environment.set_formatter(formatter);
    environment
        .set_loader(move |name: &str| Ok(sources.iter().find_map(|source| source.load(name))));
    environment
}

/// Renders e-mail templates from a project directory, falling back to the
/// bundled auth e-mails.
///
/// Lookup order, first hit wins, as in Python:
///
/// 1. `template_dir/<locale>/<name>`;
/// 2. `template_dir/<name>`;
/// 3. the bundled `<locale>/<name>` (`pt-BR` without a locale);
/// 4. the bundled `<name>` (the shared `_email_layout.html`).
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::email::EmailTemplates;
///
/// let templates: EmailTemplates = EmailTemplates::new(None);
/// let html: String = templates
///     .render(
///         "activation.html",
///         &json!({"user": {"email": "ana@example.com"}, "activation_url": "https://app.io/a?t=1", "expires_at_str": "x"}),
///         Some("en-US"),
///     )
///     .unwrap();
/// assert!(html.contains("Activate account"));
/// assert!(html.contains(r#"href="https://app.io/a?t=1""#));
/// ```
#[derive(Clone)]
pub struct EmailTemplates {
    template_dir: Option<PathBuf>,
    environments: Arc<Mutex<HashMap<Option<String>, Arc<Environment<'static>>>>>,
}

impl fmt::Debug for EmailTemplates {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailTemplates")
            .field("template_dir", &self.template_dir)
            .finish_non_exhaustive()
    }
}

impl EmailTemplates {
    /// Templates from `template_dir`, then the bundled ones.
    #[must_use]
    pub fn new(template_dir: Option<&Path>) -> Self {
        Self {
            template_dir: template_dir.map(Path::to_path_buf),
            environments: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The project directory searched first.
    #[must_use]
    pub fn template_dir(&self) -> Option<&Path> {
        self.template_dir.as_deref()
    }

    fn sources(&self, locale: Option<&str>) -> Vec<Source> {
        let mut sources: Vec<Source> = Vec::new();
        if let Some(directory) = &self.template_dir {
            if let Some(locale) = locale {
                sources.push(Source::Directory(directory.join(locale)));
            }
            sources.push(Source::Directory(directory.clone()));
        }
        let bundled_locale: &str = locale.unwrap_or(BUNDLED_DEFAULT_LOCALE);
        let folder: Option<&'static str> = ["pt-BR", "en-US"]
            .into_iter()
            .find(|known| *known == bundled_locale);
        if let Some(folder) = folder {
            sources.push(Source::Bundled(folder));
        }
        sources.push(Source::Bundled(""));
        sources
    }

    /// Render `name` with `context`, in `locale`.
    ///
    /// The environment of each locale is built once and reused.
    ///
    /// # Errors
    ///
    /// [`TemplateError`] when the template is not found or fails to render
    /// (Python's `TemplateNotFound` and Jinja errors).
    pub fn render(
        &self,
        name: &str,
        context: &serde_json::Value,
        locale: Option<&str>,
    ) -> Result<String, TemplateError> {
        let environment: Arc<Environment<'static>> = {
            let mut environments = self
                .environments
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(
                environments
                    .entry(locale.map(str::to_owned))
                    .or_insert_with(|| Arc::new(environment(self.sources(locale)))),
            )
        };
        environment
            .get_template(name)
            .and_then(|template| template.render(Value::from(minijinja::value::Serde(context))))
            .map_err(TemplateError)
    }
}
