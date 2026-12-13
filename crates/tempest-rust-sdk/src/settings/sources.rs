//! Where settings come from and how the sources merge.
//!
//! Port of `pydantic-settings`' source pipeline as `BaseAppSettings`
//! configures it: constructor values, then the process environment, then
//! the `.env` file, then deprecated aliases. Each source contributes the
//! fields it holds; the merge keeps the highest-priority value and the key
//! order `pydantic-settings` produces, which shows in the `input` of a
//! `missing` error.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::env_aliases::{
    EnvSources, Resolution, deprecation_notices, format_clash_error, format_removed_error,
    format_strict_error, resolve,
};
use super::{AppEnvironment, BaseAppSettings, DeprecatedEnvConverter, EnvDecode, EnvField};
use super::{SettingsError, dotenv};
use crate::python::strip;
use crate::schemas::ValidationErrorItem;
use crate::schemas::input::InputErrors;

/// The inputs of a settings build.
///
/// [`from_process`](Self::from_process) is what
/// [`BaseAppSettings::load`] reads: the process environment and `./.env`.
/// Tests build one by hand, so nothing leaks from the machine and no
/// process-wide state changes:
///
/// ```
/// use tempest_rust_sdk::settings::SettingsSources;
///
/// let sources: SettingsSources = SettingsSources::new()
///     .with_env("ENV", "test")
///     .with_env("SERVER_PORT", "9000");
/// ```
#[derive(Debug, Clone, Default)]
pub struct SettingsSources {
    init: Map<String, Value>,
    env: IndexMap<String, String>,
    env_file: Option<PathBuf>,
}

impl SettingsSources {
    /// No value, no `.env` file.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The process environment and the `.env` of the working directory:
    /// `BaseAppSettings`' `env_file=".env"`.
    ///
    /// A variable whose name or value is not UTF-8 is skipped.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            init: Map::new(),
            env: std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
            env_file: Some(PathBuf::from(".env")),
        }
    }

    /// Set a variable of the process environment.
    #[must_use]
    pub fn with_env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    /// Set several variables of the process environment.
    #[must_use]
    pub fn with_envs<K: Into<String>, V: Into<String>>(
        mut self,
        variables: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.env.extend(
            variables
                .into_iter()
                .map(|(key, value)| (key.into(), value.into())),
        );
        self
    }

    /// Read `path` as the `.env` file. A missing file reads as empty.
    #[must_use]
    pub fn with_env_file(mut self, path: impl AsRef<Path>) -> Self {
        self.env_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Read no `.env` file.
    #[must_use]
    pub fn without_env_file(mut self) -> Self {
        self.env_file = None;
        self
    }

    /// Set a value as a constructor keyword argument does
    /// (`Settings(SERVER_PORT=9000)`): the highest priority, and the value
    /// is not a string to decode but the value itself.
    #[must_use]
    pub fn with_value(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.init.insert(name.into(), value.into());
        self
    }
}

/// `pydantic.v1.utils.deep_update`: `updating` over `mapping`, merging the
/// maps found under the same key.
fn deep_update(mapping: &Map<String, Value>, updating: &Map<String, Value>) -> Map<String, Value> {
    let mut updated: Map<String, Value> = mapping.clone();
    for (key, value) in updating {
        let merged: Value = match (updated.get(key), value) {
            (Some(Value::Object(current)), Value::Object(incoming)) => {
                Value::Object(deep_update(current, incoming))
            }
            _ => value.clone(),
        };
        updated.insert(key.clone(), merged);
    }
    updated
}

/// Decode one raw string for a field.
fn prepare(raw: &str, field: &EnvField, source: &str) -> Result<Value, SettingsError> {
    match field.decode {
        EnvDecode::Raw => Ok(Value::from(raw)),
        EnvDecode::Json => serde_json::from_str(raw).map_err(|_| {
            SettingsError::Source(format!(
                "error parsing value for field \"{}\" from source \"{source}\"",
                field.name
            ))
        }),
        EnvDecode::JsonOrRaw => Ok(serde_json::from_str(raw).unwrap_or_else(|_| Value::from(raw))),
    }
}

/// The fields an environment source holds, in field order.
fn env_data(
    fields: &[EnvField],
    lookup: impl Fn(&str) -> Option<String>,
    source: &str,
) -> Result<Map<String, Value>, SettingsError> {
    let mut data: Map<String, Value> = Map::new();
    for field in fields {
        if let Some(raw) = lookup(field.name) {
            data.insert(field.name.to_owned(), prepare(&raw, field, source)?);
        }
    }
    Ok(data)
}

/// The fields the `.env` file holds, then its other non-empty variables,
/// which `extra="ignore"` drops later but which still show in the input
/// of a model-level error.
fn dotenv_data(
    fields: &[EnvField],
    values: &IndexMap<String, Option<String>>,
) -> Result<Map<String, Value>, SettingsError> {
    let mut data: Map<String, Value> = env_data(
        fields,
        |name| values.get(name).cloned().flatten(),
        "DotEnvSettingsSource",
    )?;
    for (key, value) in values {
        let Some(value) = value else {
            continue;
        };
        if value.is_empty()
            || data.contains_key(key)
            || fields.iter().any(|field| field.name == key)
        {
            continue;
        }
        data.insert(key.clone(), Value::from(value.as_str()));
    }
    Ok(data)
}

/// The constructor values: the fields first, in field order, then the
/// rest as given.
fn init_data(fields: &[EnvField], init: &Map<String, Value>) -> Map<String, Value> {
    let mut data: Map<String, Value> = Map::new();
    for field in fields {
        if let Some(value) = init.get(field.name) {
            data.insert(field.name.to_owned(), value.clone());
        }
    }
    for (key, value) in init {
        if !data.contains_key(key) {
            data.insert(key.clone(), value.clone());
        }
    }
    data
}

/// Whether the `.env` file is dropped: `ENV=test` given as a constructor
/// value or in the process environment, never from the file itself.
fn pinned_test(environment_field: Option<&str>, sources: &SettingsSources) -> bool {
    let Some(name) = environment_field else {
        return false;
    };
    let explicit: Option<&str> = match sources.init.get(name) {
        Some(value) => value.as_str(),
        None => sources.env.get(name).map(String::as_str),
    };
    explicit.is_some_and(|value| strip(value) == "test")
}

/// Old variable name to new, for the renamed and the removed variables.
type EnvRenames = IndexMap<&'static str, &'static str>;

/// The declared renames, converters and removed variables, a later
/// declaration of the same key winning in the position of the first.
fn declared<T: BaseAppSettings>() -> (
    EnvRenames,
    IndexMap<&'static str, DeprecatedEnvConverter>,
    EnvRenames,
) {
    let mut alias_list: Vec<(&'static str, &'static str)> = Vec::new();
    T::deprecated_env_aliases(&mut alias_list);
    let mut converter_list: Vec<DeprecatedEnvConverter> = Vec::new();
    T::deprecated_env_converters(&mut converter_list);
    let mut removed_list: Vec<(&'static str, &'static str)> = Vec::new();
    T::removed_env_vars(&mut removed_list);
    let aliases: IndexMap<&'static str, &'static str> = alias_list.into_iter().collect();
    let converters: IndexMap<&'static str, DeprecatedEnvConverter> = converter_list
        .into_iter()
        .map(|converter| (converter.canonical, converter))
        .collect();
    let mut removed: IndexMap<&'static str, &'static str> = removed_list.into_iter().collect();
    removed.retain(|old, _| !aliases.contains_key(old));
    (aliases, converters, removed)
}

/// The production guard of `EnvironmentSettings`: every violation,
/// sorted, in one message.
fn production_guard<T: BaseAppSettings>(settings: &T) -> Result<(), String> {
    if settings.environment() != Some(AppEnvironment::Production) {
        return Ok(());
    }
    let mut violations: Vec<String> = settings.production_violations();
    if violations.is_empty() {
        return Ok(());
    }
    violations.sort();
    Err(format!(
        "ENV=production refuses development values:\n- {}",
        violations.join("\n- ")
    ))
}

/// A model validator's refusal: one `value_error` at the root carrying the
/// whole input, as Pydantic reports a `ValueError` raised after validation.
fn model_error<T: BaseAppSettings>(message: String, input: &Value) -> SettingsError {
    SettingsError::Validation {
        title: T::TITLE,
        errors: vec![ValidationErrorItem {
            error_type: "value_error".to_owned(),
            loc: Vec::new(),
            msg: format!("Value error, {message}"),
            input: input.clone(),
            ctx: Some(Map::from_iter([("error".to_owned(), Value::from(message))])),
        }],
    }
}

/// Build `T` from `sources`, with the deprecation warnings emitted.
pub(super) fn build<T: BaseAppSettings>(
    sources: &SettingsSources,
) -> (Result<T, SettingsError>, Vec<String>) {
    let mut warnings: Vec<String> = Vec::new();
    let outcome: Result<T, SettingsError> = build_into(sources, &mut warnings);
    (outcome, warnings)
}

/// Build `T` from `sources`, appending the deprecation warnings.
fn build_into<T: BaseAppSettings>(
    sources: &SettingsSources,
    warnings: &mut Vec<String>,
) -> Result<T, SettingsError> {
    let mut fields: Vec<EnvField> = Vec::new();
    T::env_fields(&mut fields);
    let environment_field: Option<&'static str> = T::environment_field();
    let file_values: IndexMap<String, Option<String>> = match &sources.env_file {
        Some(path) => dotenv::dotenv_values(path, &sources.env).map_err(|error| {
            SettingsError::Source(format!("error reading {}: {error}", path.display()))
        })?,
        None => IndexMap::new(),
    };
    let skip_dotenv: bool = pinned_test(environment_field, sources);
    let process_lookup = |name: &str| sources.env.get(name).cloned();
    let early_env: Option<Map<String, Value>> = match environment_field {
        Some(_) => Some(env_data(&fields, process_lookup, "EnvSettingsSource")?),
        None => None,
    };
    let env_sources: EnvSources<'_> = EnvSources {
        process: &sources.env,
        dotenv: (!skip_dotenv).then_some(&file_values),
    };
    let (aliases, converters, removed) = declared::<T>();
    if !removed.is_empty() {
        let mut found: Vec<String> = removed
            .iter()
            .filter(|(old, _)| env_sources.lookup(old).is_some())
            .map(|(old, new)| format!("{old} -> {new}"))
            .collect();
        if !found.is_empty() {
            found.sort();
            return Err(SettingsError::Source(format_removed_error(&found)));
        }
    }
    let resolution: Resolution = if aliases.is_empty() && converters.is_empty() {
        Resolution::default()
    } else {
        resolve(&aliases, &converters, &env_sources)
    };
    if !resolution.clashes.is_empty() {
        return Err(SettingsError::Source(format_clash_error(
            &resolution.clashes,
        )));
    }
    if env_sources.strict() && !resolution.detected_migrations.is_empty() {
        return Err(SettingsError::Source(format_strict_error(
            &resolution.detected_migrations,
        )));
    }
    let init: Map<String, Value> = init_data(&fields, &sources.init);
    let env: Map<String, Value> = match early_env {
        Some(data) => data,
        None => env_data(&fields, process_lookup, "EnvSettingsSource")?,
    };
    let mut state: Map<String, Value> = deep_update(&env, &init);
    if !skip_dotenv {
        state = deep_update(&dotenv_data(&fields, &file_values)?, &state);
    }
    let mut deprecated: Map<String, Value> = Map::new();
    for (canonical, entry) in &resolution.resolved {
        let Some(field) = fields.iter().find(|field| field.name == canonical) else {
            continue;
        };
        if state.contains_key(canonical) {
            continue;
        }
        let value: Value = prepare(&entry.value, field, "DeprecatedEnvAliasesSettingsSource")?;
        for notice in deprecation_notices(entry) {
            tracing::warn!(event = "deprecated_env", canonical_env = %canonical, "{notice}");
            warnings.push(notice);
        }
        deprecated.insert(canonical.clone(), value);
    }
    state = deep_update(&deprecated, &state);
    if !sources.init.is_empty() {
        for field in &fields {
            if sources.init.contains_key(field.name)
                && let Some(value) = state.shift_remove(field.name)
            {
                state.insert(field.name.to_owned(), value);
            }
        }
    }
    let input: Value = Value::Object(state.clone());
    let mut errors: InputErrors = InputErrors::default();
    let parsed: Option<T> = T::from_object(&state, &mut errors, &input);
    let settings: T = errors.finish(parsed).map_err(|error| match error {
        crate::schemas::ValidateError::Fields(items) => SettingsError::Validation {
            title: T::TITLE,
            errors: items,
        },
        crate::schemas::ValidateError::App(error) => SettingsError::Source(error.to_string()),
    })?;
    let guard = || production_guard(&settings);
    settings
        .model_validators(&guard)
        .map_err(|message| model_error::<T>(message, &input))?;
    Ok(settings)
}
