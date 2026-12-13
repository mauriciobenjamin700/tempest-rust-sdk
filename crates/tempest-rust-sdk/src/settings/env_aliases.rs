//! Deprecated environment variable aliases, converters and strict mode.
//!
//! Port of `tempest_fastapi_sdk.settings.env_aliases`. A settings struct
//! declares `(old, new)` renames and converters for migrations that are
//! not 1:1; the old names are read from the process environment and the
//! `.env` file as a fallback, a clash between an old and a new name set to
//! different values refuses the build, and `ENV_ALIASES_STRICT` refuses any
//! old name at all. No message ever carries a value.

use std::cell::RefCell;

use indexmap::IndexMap;

/// Environment variable that turns any deprecated alias or converter match
/// into a startup error.
pub const ENV_ALIASES_STRICT_VAR: &str = "ENV_ALIASES_STRICT";

/// The values of `ENV_ALIASES_STRICT` read as true, case-insensitively.
const TRUTHY_ENV_VALUES: [&str; 6] = ["1", "true", "t", "yes", "y", "on"];

/// A converter from deprecated variables to one canonical variable: an
/// entry of the Python `DEPRECATED_ENV_CONVERTERS`.
///
/// The function reads the merged raw environment (process over `.env`)
/// through a [`DeprecatedEnv`], which records the names it found, and
/// returns the canonical string value, or `None` when no legacy variable
/// matched.
#[derive(Debug, Clone, Copy)]
pub struct DeprecatedEnvConverter {
    /// The canonical variable the converter supplies.
    pub canonical: &'static str,
    /// The converter's name, used in messages when it read no variable
    /// (the Python function `__name__`).
    pub name: &'static str,
    /// The conversion.
    pub convert: fn(&DeprecatedEnv<'_>) -> Option<String>,
}

/// The merged raw environment a converter reads.
///
/// Every lookup that finds a variable records its name (except the
/// canonical one), so warnings, conflicts and the strict-mode table name
/// the exact deprecated variables a converter read.
#[derive(Debug)]
pub struct DeprecatedEnv<'a> {
    values: &'a IndexMap<String, String>,
    canonical: &'static str,
    matched: RefCell<Vec<String>>,
}

impl<'a> DeprecatedEnv<'a> {
    fn new(values: &'a IndexMap<String, String>, canonical: &'static str) -> Self {
        Self {
            values,
            canonical,
            matched: RefCell::new(Vec::new()),
        }
    }

    fn record(&self, key: &str) {
        let mut matched = self.matched.borrow_mut();
        if key != self.canonical && !matched.iter().any(|seen| seen == key) {
            matched.push(key.to_owned());
        }
    }

    /// The value of `key`, recording it when present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&'a str> {
        let value: &'a str = self.values.get(key)?.as_str();
        self.record(key);
        Some(value)
    }

    /// Whether `key` is set, recording it when present.
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Every variable, without recording any: iterating the whole
    /// environment is not reading a legacy name.
    pub fn iter(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.values
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    fn matched_keys(&self) -> Vec<String> {
        self.matched.borrow().clone()
    }
}

/// Where a resolved canonical value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedKind {
    /// A 1:1 rename.
    Alias,
    /// A converter, with its name.
    Converter(&'static str),
}

/// One canonical value derived from a deprecated alias or converter.
#[derive(Debug, Clone)]
pub(super) struct ResolvedDeprecatedEnv {
    pub(super) canonical: String,
    pub(super) value: String,
    pub(super) kind: ResolvedKind,
    pub(super) deprecated_names: Vec<String>,
}

/// The outcome of resolving the deprecated variables.
#[derive(Debug, Default)]
pub(super) struct Resolution {
    pub(super) resolved: IndexMap<String, ResolvedDeprecatedEnv>,
    pub(super) detected_migrations: Vec<String>,
    pub(super) clashes: Vec<String>,
}

/// The environment sources in priority order: the process environment
/// first, then the `.env` file (absent when `ENV=test` dropped it).
pub(super) struct EnvSources<'a> {
    pub(super) process: &'a IndexMap<String, String>,
    pub(super) dotenv: Option<&'a IndexMap<String, Option<String>>>,
}

impl EnvSources<'_> {
    /// The highest-priority value of `name`.
    pub(super) fn lookup(&self, name: &str) -> Option<&str> {
        self.process.get(name).map(String::as_str).or_else(|| {
            self.dotenv
                .and_then(|dotenv| dotenv.get(name))
                .and_then(Option::as_deref)
        })
    }

    /// Every variable, the process environment over the `.env` file.
    fn merged(&self) -> IndexMap<String, String> {
        let mut merged: IndexMap<String, String> = IndexMap::new();
        if let Some(dotenv) = self.dotenv {
            for (key, value) in dotenv {
                if let Some(value) = value {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        for (key, value) in self.process {
            merged.insert(key.clone(), value.clone());
        }
        merged
    }

    /// Whether `ENV_ALIASES_STRICT` holds a true value.
    pub(super) fn strict(&self) -> bool {
        self.lookup(ENV_ALIASES_STRICT_VAR).is_some_and(|raw| {
            TRUTHY_ENV_VALUES.contains(&crate::python::strip(raw).to_lowercase().as_str())
        })
    }
}

/// Resolve the 1:1 aliases and the converters in one pass: the Python
/// `_resolve_deprecated_env`.
pub(super) fn resolve(
    aliases: &IndexMap<&'static str, &'static str>,
    converters: &IndexMap<&'static str, DeprecatedEnvConverter>,
    sources: &EnvSources<'_>,
) -> Resolution {
    let mut resolution: Resolution = Resolution::default();
    let mut detected: Vec<String> = Vec::new();
    let mut matches_by_canonical: IndexMap<&str, Vec<(&str, String)>> = IndexMap::new();
    for (old, new) in aliases {
        let Some(old_value) = sources.lookup(old) else {
            continue;
        };
        detected.push(format!("{old} -> {new}"));
        matches_by_canonical
            .entry(new)
            .or_default()
            .push((old, old_value.to_owned()));
        if sources
            .lookup(new)
            .is_some_and(|new_value| new_value != old_value)
        {
            resolution.clashes.push(format!("{new} and {old}"));
        }
    }
    for (canonical, matches) in &matches_by_canonical {
        let (first_old, first_value) = &matches[0];
        for (other_old, other_value) in &matches[1..] {
            if other_value != first_value {
                resolution.clashes.push(format!(
                    "{first_old} and {other_old} (both map to {canonical})"
                ));
            }
        }
        resolution.resolved.insert(
            (*canonical).to_owned(),
            ResolvedDeprecatedEnv {
                canonical: (*canonical).to_owned(),
                value: first_value.clone(),
                kind: ResolvedKind::Alias,
                deprecated_names: matches.iter().map(|(old, _)| (*old).to_owned()).collect(),
            },
        );
    }
    if !converters.is_empty() {
        let raw_env: IndexMap<String, String> = sources.merged();
        for (canonical, converter) in converters {
            let tracked: DeprecatedEnv<'_> = DeprecatedEnv::new(&raw_env, canonical);
            let Some(converted) = (converter.convert)(&tracked) else {
                continue;
            };
            let matched: Vec<String> = tracked.matched_keys();
            let label: String = if matched.is_empty() {
                converter.name.to_owned()
            } else {
                matched.join(", ")
            };
            detected.push(format!("{label} -> {canonical}"));
            if sources
                .lookup(canonical)
                .is_some_and(|value| value != converted)
            {
                resolution.clashes.push(format!("{canonical} and {label}"));
            }
            for (old, old_value) in matches_by_canonical.get(canonical).into_iter().flatten() {
                if &converted != old_value {
                    resolution
                        .clashes
                        .push(format!("{old} and {label} (both map to {canonical})"));
                }
            }
            if !resolution.resolved.contains_key(*canonical) {
                resolution.resolved.insert(
                    (*canonical).to_owned(),
                    ResolvedDeprecatedEnv {
                        canonical: (*canonical).to_owned(),
                        value: converted,
                        kind: ResolvedKind::Converter(converter.name),
                        deprecated_names: matched,
                    },
                );
            }
        }
    }
    detected.sort();
    detected.dedup();
    resolution.detected_migrations = detected;
    resolution
}

/// The removed-variables message: every `(old, new)` pair found, no value.
pub(super) fn format_removed_error(found: &[String]) -> String {
    let table: Vec<String> = found.iter().map(|entry| format!("  - {entry}")).collect();
    format!(
        "Environment variables that are no longer read are set:\n{}\n\
         Each one used to fill the setting on its right, which now falls back to its default. \
         Rename it in the environment and the .env file.",
        table.join("\n")
    )
}

/// The conflict message, naming every pair and no value.
pub(super) fn format_clash_error(clashes: &[String]) -> String {
    format!(
        "Conflicting environment variables: {}. Each pair is one setting under its current and \
         its deprecated name, set to different values. Remove the deprecated name (the second of \
         each pair) from the environment and the .env file.",
        clashes.join("; ")
    )
}

/// The strict-mode message: every migration to perform.
pub(super) fn format_strict_error(migrations: &[String]) -> String {
    let table: Vec<String> = migrations
        .iter()
        .map(|entry| format!("  - {entry}"))
        .collect();
    format!(
        "Deprecated environment variables are disallowed ({ENV_ALIASES_STRICT_VAR} is enabled):\n\
         {}\nMigrate each variable to its canonical name and remove the deprecated one.",
        table.join("\n")
    )
}

/// The deprecation notices of a resolved entry that populated a field:
/// the text of the Python `DeprecationWarning`s, one per old name for an
/// alias, one for a converter.
pub(super) fn deprecation_notices(entry: &ResolvedDeprecatedEnv) -> Vec<String> {
    let canonical: String = crate::python::repr_str(&entry.canonical);
    match entry.kind {
        ResolvedKind::Alias => entry
            .deprecated_names
            .iter()
            .map(|old| {
                format!(
                    "Environment variable {} is deprecated; migrate to {canonical}.",
                    crate::python::repr_str(old)
                )
            })
            .collect(),
        ResolvedKind::Converter(name) => {
            let label: String = if entry.deprecated_names.is_empty() {
                name.to_owned()
            } else {
                entry.deprecated_names.join(", ")
            };
            vec![format!(
                "Deprecated environment variable(s) {} converted to {canonical}; migrate to \
                 {canonical}.",
                crate::python::repr_str(&label)
            )]
        }
    }
}
