//! Typed appearance overrides: the port of
//! `tempest_fastapi_sdk.admin.theme`.

use std::fmt;

use crate::color::is_light;

/// Characters that would let a theme value break out of the injected
/// `<style>` block or an HTML attribute.
const FORBIDDEN_CHARS: [char; 5] = ['<', '>', '{', '}', '"'];

/// Default chrome (header and sidebar) background: a light surface.
pub const DEFAULT_HEADER_BG: &str = "#ffffff";

/// Chrome background `dark_mode` uses when `header_bg` is the default.
pub const DARK_CHROME_BG: &str = "#111827";

/// Text and muted text on a light chrome background.
pub const DARK_TEXT: (&str, &str) = ("#0f172a", "#475569");

/// Text and muted text on a dark chrome background.
pub const LIGHT_TEXT: (&str, &str) = ("#f8fafc", "#cbd5e1");

/// The dark palette appended by `dark_mode` when `page_bg` is unset.
const DARK_BLOCK: &str = ":root {\n  --tempest-page-bg: #0b1120;\n  --tempest-surface: #111827;\n  --tempest-surface-muted: #1f2937;\n  --tempest-border: #1f2937;\n  --tempest-border-strong: #374151;\n  --tempest-bg-row: #1e293b;\n  --tempest-bg-row-alt: #172033;\n  --tempest-fg: #e2e8f0;\n  --tempest-fg-soft: #94a3b8;\n  --tempest-success: #4ade80;\n  --tempest-warning: #fbbf24;\n  --tempest-danger-text: #f87171;\n  --tempest-shadow: 0 1px 2px rgba(0, 0, 0, 0.4);\n  --tempest-shadow-lg: 0 12px 32px rgba(0, 0, 0, 0.5);\n  color-scheme: dark;\n}\nbody { color: var(--tempest-fg); }";

/// A theme value with a forbidden character: Python's `ValueError` from
/// `AdminTheme.__post_init__`, with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminThemeError(pub String);

impl fmt::Display for AdminThemeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AdminThemeError {}

/// Typed appearance overrides for the panel: Python's `AdminTheme`.
///
/// The default is the stock look. [`validate`](Self::validate) refuses a
/// value that would break out of the injected `<style>` block.
///
/// ```
/// use tempest_rust_sdk::admin::AdminTheme;
///
/// let theme = AdminTheme { accent: "#0f766e".to_owned(), ..AdminTheme::default() };
/// assert!(theme.to_css().contains("--tempest-accent: #0f766e;"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminTheme {
    /// Primary action color.
    pub accent: String,
    /// Primary action color on hover.
    pub accent_hover: String,
    /// Destructive action color.
    pub danger: String,
    /// Header background.
    pub header_bg: String,
    /// Sidebar background; the header's when `None`.
    pub sidebar_bg: Option<String>,
    /// Chrome text color; derived from the background when `None`.
    pub header_fg: Option<String>,
    /// Page background.
    pub page_bg: Option<String>,
    /// Corner radius.
    pub radius: String,
    /// Font stack.
    pub font_family: Option<String>,
    /// Logo shown instead of the brand initial.
    pub logo_url: Option<String>,
    /// `alt` text of the logo.
    pub logo_alt: String,
    /// Favicon URL.
    pub favicon_url: Option<String>,
    /// Footer text.
    pub footer_text: String,
    /// Dark chrome and page palette.
    pub dark_mode: bool,
    /// An extra stylesheet loaded after the bundled one.
    pub custom_css_url: Option<String>,
}

impl Default for AdminTheme {
    fn default() -> Self {
        Self {
            accent: "#2563eb".to_owned(),
            accent_hover: "#1d4ed8".to_owned(),
            danger: "#b91c1c".to_owned(),
            header_bg: DEFAULT_HEADER_BG.to_owned(),
            sidebar_bg: None,
            header_fg: None,
            page_bg: None,
            radius: "8px".to_owned(),
            font_family: None,
            logo_url: None,
            logo_alt: "Logo".to_owned(),
            favicon_url: None,
            footer_text: "Powered by tempest-fastapi-sdk".to_owned(),
            dark_mode: false,
            custom_css_url: None,
        }
    }
}

/// The text and muted text for a background: Python's `_text_on`.
fn text_on(background: &str) -> (&'static str, &'static str) {
    if is_light(background) {
        DARK_TEXT
    } else {
        LIGHT_TEXT
    }
}

impl AdminTheme {
    /// Refuse a value carrying `<`, `>`, `{`, `}` or `"`: Python's
    /// `__post_init__`.
    ///
    /// # Errors
    ///
    /// [`AdminThemeError`] naming the first offending field.
    pub fn validate(&self) -> Result<(), AdminThemeError> {
        let fields: [(&str, Option<&str>); 13] = [
            ("accent", Some(&self.accent)),
            ("accent_hover", Some(&self.accent_hover)),
            ("danger", Some(&self.danger)),
            ("header_bg", Some(&self.header_bg)),
            ("sidebar_bg", self.sidebar_bg.as_deref()),
            ("header_fg", self.header_fg.as_deref()),
            ("page_bg", self.page_bg.as_deref()),
            ("radius", Some(&self.radius)),
            ("font_family", self.font_family.as_deref()),
            ("logo_url", self.logo_url.as_deref()),
            ("logo_alt", Some(&self.logo_alt)),
            ("favicon_url", self.favicon_url.as_deref()),
            ("footer_text", Some(&self.footer_text)),
        ];
        let custom: [(&str, Option<&str>); 1] =
            [("custom_css_url", self.custom_css_url.as_deref())];
        for (name, value) in fields.into_iter().chain(custom) {
            let Some(value) = value else { continue };
            let bad: Vec<String> = FORBIDDEN_CHARS
                .iter()
                .filter(|character| value.contains(**character))
                .map(|character| crate::python::repr_str(&character.to_string()))
                .collect();
            if !bad.is_empty() {
                return Err(AdminThemeError(format!(
                    "AdminTheme.{name} contains forbidden character(s) [{}]; these would break the injected <style>/HTML. Got: {}",
                    bad.join(", "),
                    crate::python::repr_str(value)
                )));
            }
        }
        Ok(())
    }

    /// The CSS custom properties the theme sets, in Python's order:
    /// `css_variables`.
    #[must_use]
    pub fn css_variables(&self) -> Vec<(&'static str, String)> {
        let header: &str = if self.dark_mode && self.header_bg == DEFAULT_HEADER_BG {
            DARK_CHROME_BG
        } else {
            &self.header_bg
        };
        let sidebar: &str = self
            .sidebar_bg
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(header);
        if let Some(forced) = self.header_fg.as_deref() {
            return self.variables(header, sidebar, [forced; 4]);
        }
        let (header_fg, header_fg_soft) = text_on(header);
        let (sidebar_fg, sidebar_fg_soft) = text_on(sidebar);
        self.variables(
            header,
            sidebar,
            [header_fg, header_fg_soft, sidebar_fg, sidebar_fg_soft],
        )
    }

    fn variables(
        &self,
        header: &str,
        sidebar: &str,
        text: [&str; 4],
    ) -> Vec<(&'static str, String)> {
        let mut variables: Vec<(&'static str, String)> = vec![
            ("--tempest-accent", self.accent.clone()),
            ("--tempest-accent-hover", self.accent_hover.clone()),
            ("--tempest-danger", self.danger.clone()),
            ("--tempest-bg", header.to_owned()),
            ("--tempest-bg-soft", sidebar.to_owned()),
            ("--tempest-chrome-fg", text[0].to_owned()),
            ("--tempest-chrome-fg-soft", text[1].to_owned()),
            ("--tempest-sidebar-fg", text[2].to_owned()),
            ("--tempest-sidebar-fg-soft", text[3].to_owned()),
            ("--tempest-radius", self.radius.clone()),
        ];
        if let Some(font) = &self.font_family {
            variables.push(("--tempest-font", font.clone()));
        }
        if let Some(page) = &self.page_bg {
            variables.push(("--tempest-page-bg", page.clone()));
        }
        variables
    }

    /// The `<style>` body of every page: Python's `to_css`.
    #[must_use]
    pub fn to_css(&self) -> String {
        let root: String = self
            .css_variables()
            .iter()
            .map(|(name, value)| format!("  {name}: {value};"))
            .collect::<Vec<String>>()
            .join("\n");
        let mut blocks: Vec<String> = vec![format!(":root {{\n{root}\n}}")];
        if self.dark_mode && self.page_bg.is_none() {
            blocks.push(DARK_BLOCK.to_owned());
        }
        if self.font_family.is_some() {
            blocks.push("body { font-family: var(--tempest-font); }".to_owned());
        }
        blocks.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::AdminTheme;

    #[test]
    fn a_forbidden_character_is_refused_with_the_python_message() {
        let theme = AdminTheme {
            accent: "red\"".to_owned(),
            ..AdminTheme::default()
        };
        assert_eq!(
            theme.validate().unwrap_err().0,
            "AdminTheme.accent contains forbidden character(s) ['\"']; these would break the injected <style>/HTML. Got: 'red\"'"
        );
    }

    #[test]
    fn a_forced_foreground_paints_all_four_slots() {
        let theme = AdminTheme {
            header_fg: Some("#123".to_owned()),
            ..AdminTheme::default()
        };
        let variables = theme.css_variables();
        assert!(variables[5..9].iter().all(|(_, value)| value == "#123"));
    }
}
