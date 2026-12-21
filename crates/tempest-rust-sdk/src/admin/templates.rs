//! The panel's Jinja templates, rendered by `minijinja` as Starlette's
//! `Jinja2Templates` renders them: the Python templates byte for byte,
//! plus the globals and filters `make_admin_router` installs.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Serde, ValueKind};
use minijinja::{Environment, Error, ErrorKind, State, Value};

use super::display::{cell_view, format_number, humanize_field, short_identity};
use super::i18n::{admin_plural, admin_text};
use super::value::AdminValue;
use super::zone::DisplayZone;
use crate::jinja::{auto_escape, formatter};

/// Every template the panel renders, by the name Python loads it under.
const TEMPLATES: [(&str, &str); 21] = [
    (
        "_macros.html",
        include_str!("assets/templates/_macros.html"),
    ),
    (
        "action_secrets.html",
        include_str!("assets/templates/action_secrets.html"),
    ),
    (
        "autocomplete.html",
        include_str!("assets/templates/autocomplete.html"),
    ),
    ("base.html", include_str!("assets/templates/base.html")),
    (
        "dashboard.html",
        include_str!("assets/templates/dashboard.html"),
    ),
    ("detail.html", include_str!("assets/templates/detail.html")),
    ("form.html", include_str!("assets/templates/form.html")),
    (
        "impersonate.html",
        include_str!("assets/templates/impersonate.html"),
    ),
    ("import.html", include_str!("assets/templates/import.html")),
    ("list.html", include_str!("assets/templates/list.html")),
    ("login.html", include_str!("assets/templates/login.html")),
    (
        "location_map.html",
        include_str!("assets/templates/location_map.html"),
    ),
    ("logs.html", include_str!("assets/templates/logs.html")),
    (
        "metrics_area.html",
        include_str!("assets/templates/metrics_area.html"),
    ),
    ("mfa.html", include_str!("assets/templates/mfa.html")),
    ("search.html", include_str!("assets/templates/search.html")),
    (
        "sql_shell.html",
        include_str!("assets/templates/sql_shell.html"),
    ),
    (
        "storage.html",
        include_str!("assets/templates/storage.html"),
    ),
    (
        "storage_object.html",
        include_str!("assets/templates/storage_object.html"),
    ),
    (
        "task_detail.html",
        include_str!("assets/templates/task_detail.html"),
    ),
    ("tasks.html", include_str!("assets/templates/tasks.html")),
];

/// The list literal `logs.html` appends to, and what replaces it.
///
/// Jinja2 lists are mutable and the template builds each record's context
/// fields with `{% set _ = ctx.append(...) %}`; a `minijinja` list literal
/// is immutable. The bundled file stays a byte-for-byte copy of Python's,
/// and only this literal is swapped, at load time, for a [`MutableList`].
const LOGS_LIST_LITERAL: (&str, &str) = ("{% set ctx = [] %}", "{% set ctx = mutable_list() %}");

/// Context key holding the absolute URL of the admin prefix, which
/// `url_for` prepends as Starlette's `request.url_for` does.
pub(crate) const URL_BASE_KEY: &str = "__tempest_admin_url_base";

/// A column value inside a template: prints as Python's `str()` and keeps
/// its type for the `cell` filter.
#[derive(Debug)]
pub(crate) struct CellValue(pub(crate) AdminValue, pub(crate) Option<DisplayZone>);

impl Object for CellValue {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.0.is_truthy()
    }

    fn render(self: &Arc<Self>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result
    where
        Self: Sized + 'static,
    {
        match (&self.0, &self.1) {
            (AdminValue::DateTime(instant), Some(zone)) => {
                formatter.write_str(&zone.python_str(*instant))
            }
            (value, _) => formatter.write_str(&value.python_str()),
        }
    }
}

/// A column value as a template value: `none` for `None`, else a
/// [`CellValue`].
pub(crate) fn cell_value(value: &AdminValue) -> Value {
    zoned_cell_value(value, None)
}

/// A column value as a template value whose datetime is shown in `zone`:
/// Python's `_localized` before the cell is drawn.
pub(crate) fn zoned_cell_value(value: &AdminValue, zone: Option<&DisplayZone>) -> Value {
    if value.is_none() {
        Value::from(())
    } else {
        Value::from_object(CellValue(value.clone(), zone.cloned()))
    }
}

/// A Python object with attributes and argument-less methods (`to_css()`,
/// `get_slug()`), each method's result computed up front.
#[derive(Debug, Default)]
pub(crate) struct TemplateObject {
    pub(crate) attributes: BTreeMap<&'static str, Value>,
    pub(crate) methods: BTreeMap<&'static str, Value>,
}

impl Object for TemplateObject {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.attributes.get(key.as_str()?).cloned()
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        _args: &[Value],
    ) -> Result<Value, Error> {
        self.methods
            .get(method)
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::UnknownMethod, format!("no method {method}")))
    }
}

/// A list `append` can grow: Python's `list`, as `logs.html` uses it.
#[derive(Debug, Default)]
pub(crate) struct MutableList(std::sync::Mutex<Vec<Value>>);

impl MutableList {
    fn items(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Object for MutableList {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Seq
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let index: usize = key.as_usize()?;
        self.items().get(index).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.items())
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.items().is_empty()
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        if method != "append" {
            return Err(Error::new(
                ErrorKind::UnknownMethod,
                format!("no method {method}"),
            ));
        }
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(args.first().cloned().unwrap_or_default());
        Ok(Value::from(()))
    }
}

/// The list's pagination: Python's `_Pagination`, whose `query_for(n)` is
/// the query string of page `n`.
#[derive(Debug)]
pub(crate) struct PaginationObject {
    pub(crate) attributes: BTreeMap<&'static str, Value>,
    pub(crate) query_params: Vec<(String, String)>,
}

impl Object for PaginationObject {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.attributes.get(key.as_str()?).cloned()
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        if method != "query_for" {
            return Err(Error::new(
                ErrorKind::UnknownMethod,
                format!("no method {method}"),
            ));
        }
        let page: String = args.first().map(ToString::to_string).unwrap_or_default();
        let mut params: Vec<(String, String)> = self
            .query_params
            .iter()
            .filter(|(name, _)| name != "page")
            .cloned()
            .collect();
        let position: Option<usize> = self
            .query_params
            .iter()
            .position(|(name, _)| name == "page");
        match position {
            Some(index) => params.insert(index.min(params.len()), ("page".to_owned(), page)),
            None => params.push(("page".to_owned(), page)),
        }
        Ok(Value::from(crate::schemas::link_headers::urlencode(
            &params,
        )))
    }
}

/// The path of a named route, Python's `router.url_path_for`.
fn route_path(name: &str, params: &Kwargs) -> Result<String, Error> {
    let get = |key: &str| -> Result<String, Error> {
        params.get::<Value>(key).map(|value| value.to_string())
    };
    Ok(match name {
        "admin_index" => "/".to_owned(),
        "admin_login" | "admin_login_form" => "/login".to_owned(),
        "admin_logout" => "/logout".to_owned(),
        "admin_mfa" | "admin_mfa_submit" => "/mfa".to_owned(),
        "admin_search" => "/search".to_owned(),
        "admin_list" => format!("/m/{}/", get("slug")?),
        "admin_create" => format!("/m/{}/new", get("slug")?),
        "admin_autocomplete" => format!("/m/{}/autocomplete/{}", get("slug")?, get("field")?),
        "admin_detail" => format!("/m/{}/{}", get("slug")?, get("identity")?),
        "admin_edit" => format!("/m/{}/{}/edit", get("slug")?, get("identity")?),
        "admin_export" => format!("/m/{}/export.{}", get("slug")?, get("fmt")?),
        "admin_import" => format!("/m/{}/import", get("slug")?),
        "admin_static" => format!("/static/{}", get("path")?),
        other => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("No route exists for name \"{other}\" and params"),
            ));
        }
    })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "minijinja hands a function its keyword arguments by value"
)]
fn url_for(state: &State<'_, '_>, name: &str, params: Kwargs) -> Result<Value, Error> {
    let base: String = state
        .lookup(URL_BASE_KEY)
        .map(|value| value.to_string())
        .unwrap_or_default();
    Ok(Value::from(format!("{base}{}", route_path(name, &params)?)))
}

fn text_params(params: &Kwargs) -> Result<Vec<(String, String)>, Error> {
    params
        .args()
        .map(|name| Ok((name.to_owned(), params.get::<Value>(name)?.to_string())))
        .collect()
}

fn borrowed(params: &[(String, String)]) -> Vec<(&str, String)> {
    params
        .iter()
        .map(|(name, value)| (name.as_str(), value.clone()))
        .collect()
}

/// The typed value behind a template value, for the `cell` filter.
fn admin_value_of(value: &Value) -> AdminValue {
    if let Some(cell) = value.downcast_object_ref::<CellValue>() {
        return cell.0.clone();
    }
    if value.is_none() || value.is_undefined() {
        return AdminValue::None;
    }
    if value.kind() == ValueKind::Bool {
        return AdminValue::Bool(value.is_true());
    }
    if let Ok(number) = i64::try_from(value.clone()) {
        return AdminValue::Int(number);
    }
    if let Ok(number) = f64::try_from(value.clone()) {
        return AdminValue::Float(number);
    }
    AdminValue::Text(value.to_string())
}

/// Python's `format_number` over a template value.
fn number_filter(value: &Value) -> String {
    match admin_value_of(value) {
        AdminValue::Int(number) => number.to_string(),
        AdminValue::Float(number) => format_number(number),
        other => other.python_str(),
    }
}

/// `'%+.1f' | format(x)` and `'%.0f' | format(x)`, the two printf forms
/// the templates use.
fn printf_filter(template: &str, value: f64) -> String {
    match template {
        "%+.1f" => format!("{value:+.1}"),
        "%.0f" => format!("{value:.0}"),
        "%.3f" => format!("{value:.3}"),
        other => other.to_owned(),
    }
}

/// Jinja2's `tojson` (`htmlsafe_json_dumps`): ASCII JSON with `<`, `>`,
/// `&` and `'` replaced by their `\uXXXX` escapes, marked safe so HTML
/// auto-escaping keeps the double quotes intact.
fn tojson_filter(value: &Value) -> Result<Value, Error> {
    let json: serde_json::Value = serde_json::to_value(value).map_err(|error| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("tojson could not serialize value: {error}"),
        )
    })?;
    let dumped: String = crate::python::dumps_compact(&json, true);
    let safe: String = dumped
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\'', "\\u0027");
    Ok(Value::from_safe_string(safe))
}

/// Jinja2's `filesizeformat(value, binary)`: `"1 Byte"`, `"N Bytes"`
/// below one unit, else one decimal and a decimal (`kB`) or binary (`KiB`)
/// prefix.
fn filesizeformat_filter(value: f64, binary: Option<bool>) -> String {
    let binary: bool = binary.unwrap_or(false);
    let base: f64 = if binary { 1024.0 } else { 1000.0 };
    let prefixes: [&str; 8] = if binary {
        ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB"]
    } else {
        ["kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"]
    };
    if (value - 1.0).abs() < f64::EPSILON {
        return "1 Byte".to_owned();
    }
    if value < base {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Python's int() of a byte count below the base"
        )]
        let whole: i64 = value.trunc() as i64;
        return format!("{whole} Bytes");
    }
    let mut unit: f64 = base;
    for (exponent, prefix) in (2..).zip(prefixes) {
        unit = base.powi(exponent);
        if value < unit {
            return format!("{:.1} {prefix}", base * value / unit);
        }
    }
    format!("{:.1} {}", base * value / unit, prefixes[7])
}

/// Jinja2's `url_quote`: `quote` keeping `/` for a plain value, and for a
/// query part (`for_qs`) keeping nothing and writing a space as `+`.
fn url_quote(value: &str, for_qs: bool) -> String {
    if for_qs {
        crate::python::quote(value, b"").replace("%20", "+")
    } else {
        crate::python::quote(value, b"/")
    }
}

/// Jinja2's `urlencode`, which `minijinja`'s differs from: a mapping
/// becomes `k=v` pairs with `/` escaped and a space as `+`; any other
/// value is quoted keeping `/`.
fn urlencode_filter(value: &Value) -> Result<String, Error> {
    if value.kind() != ValueKind::Map {
        return Ok(url_quote(&value.to_string(), false));
    }
    let mut pairs: Vec<String> = Vec::new();
    for key in value.try_iter()? {
        let item: Value = value.get_item(&key)?;
        pairs.push(format!(
            "{}={}",
            url_quote(&key.to_string(), true),
            url_quote(&item.to_string(), true)
        ));
    }
    Ok(pairs.join("&"))
}

/// The method calls Jinja2 resolves on Python objects that `minijinja`
/// values lack: `str.startswith`, `dict.get` and `dict.items`.
fn python_methods(
    _state: &mut State<'_, '_>,
    value: &Value,
    method: &str,
    args: &[Value],
) -> Result<Value, Error> {
    match method {
        "startswith" if value.as_str().is_some() => {
            let prefix: String = args.first().map(ToString::to_string).unwrap_or_default();
            Ok(Value::from(
                value.as_str().unwrap_or_default().starts_with(&prefix),
            ))
        }
        "get" => {
            let key: Value = args.first().cloned().unwrap_or_default();
            let found: Option<Value> = value
                .get_item(&key)
                .ok()
                .filter(|item| !item.is_undefined());
            Ok(found.unwrap_or_else(|| args.get(1).cloned().unwrap_or_else(|| Value::from(()))))
        }
        "items" if value.kind() == ValueKind::Map => {
            let pairs: Vec<Value> = value
                .try_iter()?
                .map(|key| {
                    let item: Value = value.get_item(&key).unwrap_or_default();
                    Value::from(vec![key, item])
                })
                .collect();
            Ok(Value::from(pairs))
        }
        other => Err(Error::new(
            ErrorKind::UnknownMethod,
            format!("no method {other}"),
        )),
    }
}

/// The environment of a site in `locale`: Python's `Jinja2Templates`
/// plus the filters and globals of `make_admin_router`.
///
/// # Panics
///
/// Never: the bundled templates are checked by the contract tests.
pub(crate) fn environment(locale: &str) -> Environment<'static> {
    let mut environment: Environment<'static> = Environment::new();
    environment.set_auto_escape_callback(auto_escape);
    environment.set_formatter(formatter);
    environment.set_unknown_method_callback(python_methods);
    for (name, source) in TEMPLATES {
        let (literal, mutable) = LOGS_LIST_LITERAL;
        let source: String = if name == "logs.html" {
            assert!(source.contains(literal), "logs.html builds `ctx` as before");
            source.replace(literal, mutable)
        } else {
            source.to_owned()
        };
        environment
            .add_template_owned(name, source)
            .unwrap_or_else(|error| panic!("bundled admin template {name}: {error}"));
    }
    environment.add_function(
        "mutable_list",
        || Value::from_object(MutableList::default()),
    );
    let cell_locale: String = locale.to_owned();
    environment.add_filter("cell", move |value: Value| -> Value {
        let view = match value.downcast_object_ref::<CellValue>() {
            Some(CellValue(AdminValue::DateTime(instant), Some(zone))) => zone.cell_view(*instant),
            _ => cell_view(&admin_value_of(&value), &cell_locale),
        };
        Value::from(Serde(BTreeMap::from([
            ("kind", Value::from(view.kind)),
            ("text", Value::from(view.text)),
            (
                "title",
                view.title.map_or_else(|| Value::from(()), Value::from),
            ),
            (
                "state",
                view.state.map_or_else(|| Value::from(()), Value::from),
            ),
            (
                "suffix",
                view.suffix.map_or_else(|| Value::from(()), Value::from),
            ),
        ])))
    });
    environment.add_filter("field_label", |value: String| humanize_field(&value));
    environment.add_filter("number", |value: Value| number_filter(&value));
    environment.add_filter("short_identity", |value: Value| {
        short_identity(&value.to_string())
    });
    environment.add_filter("pluralize", |value: i64| if value == 1 { "" } else { "s" });
    environment.add_filter("format", |template: String, value: f64| {
        printf_filter(&template, value)
    });
    environment.add_filter("string", |value: Value| value.to_string());
    environment.add_filter("tojson", |value: Value| tojson_filter(&value));
    environment.add_filter("filesizeformat", filesizeformat_filter);
    environment.add_filter("urlencode", |value: Value| urlencode_filter(&value));
    let text_locale: String = locale.to_owned();
    environment.add_function(
        "t",
        move |key: String, params: Kwargs| -> Result<String, Error> {
            let owned: Vec<(String, String)> = text_params(&params)?;
            Ok(admin_text(&text_locale, &key, &borrowed(&owned)))
        },
    );
    let plural_locale: String = locale.to_owned();
    environment.add_function(
        "tn",
        move |key: String, count: i64, params: Kwargs| -> Result<String, Error> {
            let owned: Vec<(String, String)> = text_params(&params)?;
            Ok(admin_plural(&plural_locale, &key, count, &borrowed(&owned)))
        },
    );
    environment.add_function("url_for", url_for);
    environment.add_global("locale", Value::from(locale.to_owned()));
    environment
}
