//! `tempest new` and `tempest generate`: an axum service on this SDK.
//!
//! The port of `tempest_fastapi_sdk.cli.new`, `generate` and
//! `_templates`, translated to a Cargo project (D45): the layout is the
//! Python one (router → controller → service → repository, `core`,
//! `schemas`, `db`), the files are Rust, and `docker-compose.yaml` plus the
//! `.env.example` block come from [`generate_compose`] and
//! [`env_block_for`], the Python generators ported byte for byte.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use clap::Args;

use super::compose::{env_block_for, generate_compose, parse_extras};
use super::io::{CliIo, read_dotenv_key};

/// One template: where it renders and its text.
type Template = (&'static str, &'static str);

/// Every template, by the path it renders to. `.env.example`,
/// `.gitignore` and `.dockerignore` are stored without the dot.
const TEMPLATES: [Template; 27] = [
    ("Cargo.toml", include_str!("templates/Cargo.toml.tmpl")),
    ("README.md", include_str!("templates/README.md.tmpl")),
    (".env.example", include_str!("templates/env.example.tmpl")),
    (".gitignore", include_str!("templates/gitignore.tmpl")),
    (".dockerignore", include_str!("templates/dockerignore.tmpl")),
    ("Dockerfile", include_str!("templates/Dockerfile.tmpl")),
    ("src/main.rs", include_str!("templates/src/main.rs.tmpl")),
    ("src/lib.rs", include_str!("templates/src/lib.rs.tmpl")),
    (
        "src/server.rs",
        include_str!("templates/src/server.rs.tmpl"),
    ),
    (
        "src/core/mod.rs",
        include_str!("templates/src/core/mod.rs.tmpl"),
    ),
    (
        "src/core/settings.rs",
        include_str!("templates/src/core/settings.rs.tmpl"),
    ),
    (
        "src/api/mod.rs",
        include_str!("templates/src/api/mod.rs.tmpl"),
    ),
    (
        "src/api/app.rs",
        include_str!("templates/src/api/app.rs.tmpl"),
    ),
    (
        "src/api/dependencies/mod.rs",
        include_str!("templates/src/api/dependencies/mod.rs.tmpl"),
    ),
    (
        "src/api/routers/mod.rs",
        include_str!("templates/src/api/routers/mod.rs.tmpl"),
    ),
    (
        "src/api/routers/service_info.rs",
        include_str!("templates/src/api/routers/service_info.rs.tmpl"),
    ),
    (
        "src/controllers/mod.rs",
        include_str!("templates/src/controllers/mod.rs.tmpl"),
    ),
    (
        "src/controllers/service_info.rs",
        include_str!("templates/src/controllers/service_info.rs.tmpl"),
    ),
    (
        "src/services/mod.rs",
        include_str!("templates/src/services/mod.rs.tmpl"),
    ),
    (
        "src/services/service_info.rs",
        include_str!("templates/src/services/service_info.rs.tmpl"),
    ),
    (
        "src/schemas/mod.rs",
        include_str!("templates/src/schemas/mod.rs.tmpl"),
    ),
    (
        "src/schemas/service_info.rs",
        include_str!("templates/src/schemas/service_info.rs.tmpl"),
    ),
    (
        "src/db/mod.rs",
        include_str!("templates/src/db/mod.rs.tmpl"),
    ),
    (
        "src/db/models/mod.rs",
        include_str!("templates/src/db/models/mod.rs.tmpl"),
    ),
    (
        "src/db/models/user.rs",
        include_str!("templates/src/db/models/user.rs.tmpl"),
    ),
    (
        "src/bin/tempest.rs",
        include_str!("templates/src/bin/tempest.rs.tmpl"),
    ),
    (
        "tests/smoke.rs",
        include_str!("templates/tests/smoke.rs.tmpl"),
    ),
];

/// Templates rendered only when the flag is on: Python's
/// `CONDITIONAL_TEMPLATES`. A service without `auth` has no user table.
const CONDITIONAL_TEMPLATES: [(&str, &str); 1] = [("src/db/models/user.rs", "auth")];

/// The features every scaffolded service enables: the HTTP layer, both
/// database drivers (SQLite in development, Postgres in the compose
/// `prod` profile), the settings and its own `tempest`.
pub const BASE_FEATURES: [&str; 5] = ["api", "cli", "postgres", "settings", "sqlite"];

/// Extras that bring others along: Python's `IMPLIED_EXTRAS`. `admin` is
/// not ported yet, so only its `auth` requirement is.
const IMPLIED_EXTRAS: [(&str, &str); 1] = [("admin", "auth")];

/// The inputs of a scaffold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldOptions {
    /// The package name: `^[a-z][a-z0-9_-]*$`.
    pub name: String,
    /// `SERVER_HOST` of `.env.example`.
    pub bind_host: String,
    /// `SERVER_PORT` of `.env.example` and the compose `api` service.
    pub bind_port: u16,
    /// Comma-separated features (`auth`, `cache`, `queue`, `minio`,
    /// `email`), added to [`BASE_FEATURES`].
    pub extras: String,
    /// Depend on the SDK through this path instead of the registry: for
    /// a checkout of the SDK, and for the scaffold's own test.
    pub sdk_path: Option<PathBuf>,
}

impl Default for ScaffoldOptions {
    fn default() -> Self {
        Self {
            name: "app".to_owned(),
            bind_host: "127.0.0.1".to_owned(),
            bind_port: 8000,
            extras: String::new(),
            sdk_path: None,
        }
    }
}

/// One rendered file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldFile {
    /// The path relative to the project root.
    pub path: String,
    /// The text.
    pub content: String,
}

/// The requested extras plus the ones they imply, sorted and deduplicated:
/// Python's `_resolve_extras`.
fn resolve_extras(extras: &str) -> BTreeSet<String> {
    let mut resolved: BTreeSet<String> = parse_extras(extras);
    for (extra, implied) in IMPLIED_EXTRAS {
        if resolved.contains(extra) {
            resolved.insert(implied.to_owned());
        }
    }
    resolved
}

/// Keep or drop the `@@if <flag>@@` / `@@if !<flag>@@` / `@@else@@` /
/// `@@endif@@` blocks of a template: Python's `_render_blocks`. Markers
/// are whole lines and blocks do not nest.
fn render_blocks(content: &str, flags: &BTreeSet<String>) -> String {
    let mut kept: String = String::with_capacity(content.len());
    let mut keeping: Option<bool> = None;
    for line in content.split_inclusive('\n') {
        let marker: &str = line.trim();
        if let Some(flag) = marker
            .strip_prefix("@@if ")
            .and_then(|rest| rest.strip_suffix("@@"))
        {
            assert!(keeping.is_none(), "nested @@if@@ blocks are not supported");
            let (negate, flag) = flag
                .strip_prefix('!')
                .map_or((false, flag), |flag| (true, flag));
            keeping = Some(flags.contains(flag) != negate);
            continue;
        }
        if marker == "@@else@@" {
            keeping = Some(!keeping.expect("@@else@@ outside an @@if@@ block"));
            continue;
        }
        if marker == "@@endif@@" {
            assert!(keeping.is_some(), "@@endif@@ outside an @@if@@ block");
            keeping = None;
            continue;
        }
        if keeping.is_none_or(|keep| keep) {
            kept.push_str(line);
        }
    }
    assert!(keeping.is_none(), "@@if@@ block left open");
    kept
}

/// The `tempest-rust-sdk = { ... }` line of the generated `Cargo.toml`.
fn sdk_dependency(features: &BTreeSet<String>, sdk_path: Option<&Path>) -> String {
    let listed: Vec<String> = features
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect();
    let source: String = match sdk_path {
        Some(path) => format!("path = \"{}\", ", path.display()),
        None => String::new(),
    };
    format!(
        "tempest-rust-sdk = {{ version = \"{}\", {source}features = [{}] }}",
        env!("CARGO_PKG_VERSION"),
        listed.join(", ")
    )
}

/// Every file `tempest new` writes, rendered: the templates and
/// `docker-compose.yaml`, with the compose block appended to
/// `.env.example`.
#[must_use]
pub fn scaffold_files(options: &ScaffoldOptions) -> Vec<ScaffoldFile> {
    let extras: BTreeSet<String> = resolve_extras(&options.extras);
    let mut features: BTreeSet<String> = extras.clone();
    features.extend(BASE_FEATURES.iter().map(|feature| (*feature).to_owned()));
    features.remove("admin");
    let extras_text: String = extras.iter().cloned().collect::<Vec<String>>().join(",");
    let crate_name: String = options.name.replace('-', "_");
    let replacements: [(&str, String); 5] = [
        (
            "__SDK_DEP__",
            sdk_dependency(&features, options.sdk_path.as_deref()),
        ),
        ("__PROJECT_NAME__", options.name.clone()),
        ("__CRATE__", crate_name),
        ("__HOST__", options.bind_host.clone()),
        ("__PORT__", options.bind_port.to_string()),
    ];
    let mut files: Vec<ScaffoldFile> = Vec::new();
    for (path, template) in TEMPLATES {
        if CONDITIONAL_TEMPLATES
            .iter()
            .any(|(conditional, flag)| *conditional == path && !extras.contains(*flag))
        {
            continue;
        }
        let mut content: String = render_blocks(template, &extras);
        for (placeholder, value) in &replacements {
            content = content.replace(placeholder, value);
        }
        if path == ".env.example" {
            content.push_str(&env_block_for(&extras_text));
        }
        files.push(ScaffoldFile {
            path: path.to_owned(),
            content,
        });
    }
    files.push(ScaffoldFile {
        path: "docker-compose.yaml".to_owned(),
        content: generate_compose(&options.name, &extras_text, options.bind_port),
    });
    files
}

#[derive(Debug, Args)]
pub(super) struct NewArgs {
    /// Project / package name (lowercase letters, digits, `_` and `-`), or
    /// '.' to scaffold flatly in the current working directory.
    #[arg(default_value = ".")]
    name: String,
    /// Parent directory where the project folder is created.
    #[arg(short = 'p', long = "path")]
    path: Option<String>,
    /// `SERVER_HOST` written to `.env.example`.
    #[arg(long = "bind-host", default_value = "127.0.0.1")]
    bind_host: String,
    /// `SERVER_PORT` written to `.env.example`.
    #[arg(long = "bind-port", default_value_t = 8000, value_parser = clap::value_parser!(u16).range(1..))]
    bind_port: u16,
    /// Comma-separated SDK features to enable (auth, cache, queue, minio,
    /// email); `admin` brings `auth`.
    #[arg(long = "extras", default_value = "")]
    extras: String,
    /// Overwrite the target directory if it already exists.
    #[arg(short = 'f', long = "force")]
    force: bool,
}

/// Whether `name` is a valid package name: `^[a-z][a-z0-9_-]*$`.
fn valid_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
        })
}

/// Run `tempest new` and return its exit code.
pub(super) fn run_new(args: &NewArgs, io: &mut CliIo<'_>) -> i32 {
    let (name, target): (String, PathBuf) = if args.name == "." {
        if args.path.is_some() {
            io.echo_err("error: --path is not compatible with the '.' shorthand; the target is the current working directory.");
            return 2;
        }
        let derived: String = io
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !valid_name(&derived) {
            io.echo_err(&format!(
                "error: cwd basename {} is not a valid package name (^[a-z][a-z0-9_-]*$). Rename the directory or pass an explicit project name.",
                crate::python::repr_str(&derived)
            ));
            return 2;
        }
        (derived, io.cwd.clone())
    } else {
        if !valid_name(&args.name) {
            io.echo_err("error: project name must match ^[a-z][a-z0-9_-]*$ (lowercase, underscores or hyphens, no leading digit).");
            return 2;
        }
        let parent: PathBuf = args
            .path
            .as_deref()
            .map_or_else(|| io.cwd.clone(), |path| io.resolve(path));
        (args.name.clone(), parent.join(&args.name))
    };
    if target.exists() && target != io.cwd && !args.force {
        io.echo_err(&format!(
            "error: target {} already exists. Pass --force to overwrite.",
            target.display()
        ));
        return 1;
    }
    let files: Vec<ScaffoldFile> = scaffold_files(&ScaffoldOptions {
        name: name.clone(),
        bind_host: args.bind_host.clone(),
        bind_port: args.bind_port,
        extras: args.extras.clone(),
        sdk_path: None,
    });
    for file in &files {
        let destination: PathBuf = target.join(&file.path);
        let written: std::io::Result<()> = destination
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&destination, &file.content));
        if let Err(error) = written {
            io.echo_err(&format!("error: {}: {error}", destination.display()));
            return 1;
        }
    }
    let display: String = target
        .strip_prefix(&io.cwd)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map_or_else(
            || target.display().to_string(),
            |relative| relative.display().to_string(),
        );
    io.echo(&format!(
        "Scaffolded {} files in {}",
        files.len(),
        target.display()
    ));
    io.echo("Next steps:");
    io.echo(&format!("  cd {display}"));
    io.echo("  cp .env.example .env");
    io.echo("  cargo run --bin tempest -- secrets init");
    io.echo("  cargo run --bin tempest -- check-config");
    io.echo("  docker compose up -d");
    io.echo("  cargo run");
    io.echo(&format!(
        "Containerize the app:  docker build -t {name} . (Dockerfile + .dockerignore included)"
    ));
    io.echo("Run app + infra in containers:  docker compose --profile prod up -d --build");
    0
}

#[derive(Debug, Args)]
pub(super) struct GenerateArgs {
    /// Regenerate docker-compose.yaml + the .env.example service block.
    #[arg(long = "docker")]
    docker: bool,
    /// Regenerate the Dockerfile + .dockerignore.
    #[arg(long = "dockerfile")]
    dockerfile: bool,
    /// Project root to regenerate inside.
    #[arg(short = 'p', long = "path", default_value = ".")]
    path: String,
    /// Features deciding which services land in docker-compose.yaml; read
    /// from the tempest-rust-sdk line of Cargo.toml when omitted.
    #[arg(long = "extras")]
    extras: Option<String>,
    /// Container-name prefix; the [package] name of Cargo.toml by default.
    #[arg(long = "name")]
    name: Option<String>,
    /// Overwrite generated files if they already exist.
    #[arg(short = 'f', long = "force")]
    force: bool,
}

/// The `[package] name` of a `Cargo.toml`.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package: bool = false;
    for line in manifest.lines() {
        let trimmed: &str = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package
            && let Some(value) = trimmed.strip_prefix("name")
            && let Some(value) = value.trim_start().strip_prefix('=')
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// The features of the `tempest-rust-sdk` dependency line, without the
/// ones every scaffold enables.
fn pinned_extras(manifest: &str) -> String {
    let Some(line) = manifest
        .lines()
        .find(|line| line.trim_start().starts_with("tempest-rust-sdk"))
    else {
        return String::new();
    };
    let Some((_, features)) = line.split_once("features") else {
        return String::new();
    };
    let list: &str = features
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map_or("", |(list, _)| list);
    list.split(',')
        .map(|feature| feature.trim().trim_matches('"'))
        .filter(|feature| !feature.is_empty() && !BASE_FEATURES.contains(feature))
        .collect::<Vec<&str>>()
        .join(",")
}

/// Run `tempest generate` and return its exit code.
pub(super) fn run_generate(args: &GenerateArgs, io: &mut CliIo<'_>) -> i32 {
    if !args.docker && !args.dockerfile {
        io.echo_err("error: pass --docker and/or --dockerfile to select what to regenerate.");
        return 2;
    }
    let target: PathBuf = io.resolve(&args.path);
    let manifest: String = std::fs::read_to_string(target.join("Cargo.toml")).unwrap_or_default();
    let name: String = args
        .name
        .clone()
        .or_else(|| package_name(&manifest))
        .unwrap_or_else(|| {
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    let extras: String = args
        .extras
        .clone()
        .unwrap_or_else(|| pinned_extras(&manifest));
    let port: u16 = [".env", ".env.example"]
        .iter()
        .find_map(|file| read_dotenv_key(&target.join(file), "SERVER_PORT"))
        .and_then(|port| port.parse().ok())
        .unwrap_or(8000);
    if args.docker {
        let compose: PathBuf = target.join("docker-compose.yaml");
        if compose.exists() && !args.force {
            io.echo_err(&format!(
                "error: {} already exists. Pass --force to overwrite.",
                compose.display()
            ));
            return 1;
        }
        if let Err(error) = std::fs::write(&compose, generate_compose(&name, &extras, port)) {
            io.echo_err(&format!("error: {}: {error}", compose.display()));
            return 1;
        }
        let env_example: PathBuf = target.join(".env.example");
        if let Ok(existing) = std::fs::read_to_string(&env_example) {
            let marker: &str = "\n# Postgres container credentials — read by docker compose.\n";
            let kept: String = match existing.split_once(marker) {
                Some((head, _)) => format!("{}\n", head.trim_end()),
                None => existing,
            };
            let _ = std::fs::write(&env_example, kept + &env_block_for(&extras));
        }
        let pinned: String = if extras.is_empty() {
            " (no extras pinned)".to_owned()
        } else {
            format!(" (extras: {extras})")
        };
        io.echo(&format!("Regenerated {}{pinned}", compose.display()));
    }
    if args.dockerfile {
        let files: Vec<ScaffoldFile> = scaffold_files(&ScaffoldOptions {
            name,
            bind_port: port,
            extras,
            ..ScaffoldOptions::default()
        });
        for file in files
            .iter()
            .filter(|file| matches!(file.path.as_str(), "Dockerfile" | ".dockerignore"))
        {
            let destination: PathBuf = target.join(&file.path);
            if destination.exists() && !args.force {
                io.echo_err(&format!(
                    "error: {} already exists. Pass --force to overwrite.",
                    destination.display()
                ));
                return 1;
            }
            if let Err(error) = std::fs::write(&destination, &file.content) {
                io.echo_err(&format!("error: {}: {error}", destination.display()));
                return 1;
            }
            io.echo(&format!("Regenerated {}", destination.display()));
        }
    }
    0
}
