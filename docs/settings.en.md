# Settings

Service configuration lives behind the `settings` feature:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["settings"] }
```

It ports `BaseAppSettings` from `tempest-fastapi-sdk` and the fragments
`EnvironmentSettings`, `ServerSettings`, `DatabaseSettings`, `CORSSettings`
(here `CorsSettings`) and `LogSettings`, plus the configuration of the
integrations (push, storage, AI, payments, host bridge, scraping, LinkedIn,
zap-api, Google). The behavior is that of the
`pydantic-settings` the Python SDK uses: the same variable names, the same
priority between the environment and `.env`, the same type coercion and the
same errors. A contract test compares 92 builds, 26 `.env` files and 10
production violation lists with fixtures recorded from Python; another
compares 80 builds of the integrations, with every `*_kwargs()` of each
(`cargo test --features settings --test settings_contract --test
settings_integ_contract`).

## First settings

A service declares **one** struct with the fragments it uses and its own
fields, and derives `Settings`:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, DatabaseSettings, EnvironmentSettings, ServerSettings, Settings,
    SettingsSources,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
    app_name: String,
    #[settings(default = 4, ge = 1)]
    workers: i64,
}

let sources: SettingsSources = SettingsSources::new()
    .with_env("ENV", "development")
    .with_env("APP_NAME", " shop ")
    .with_env("SERVER_PORT", "9000");
let settings: AppSettings = AppSettings::load_from(sources).unwrap();

assert_eq!(settings.app_name, "shop");
assert_eq!(settings.server.server_port, 9000);
assert_eq!(settings.server.server_host, "127.0.0.1");
assert_eq!(settings.workers, 4);
```

What happened:

1. Each field reads the variable with **its name in upper case**:
   `app_name` reads `APP_NAME`. No prefix, case-sensitive, as
   `BaseAppSettings` (`case_sensitive=True`).
2. `#[settings(flatten)]` is the Rust way of listing the mixin as a base
   class: the fragment's variables are read at the same level.
3. The text `"9000"` became the integer `9000` and `" shop "` lost its
   spaces: Pydantic's lax rules, the same as
   [`#[derive(Schema)]`](schemas.md).
4. `workers` was not set and kept its default.

At boot, use `load()` instead of `load_from`: it reads the process
environment and the `.env` of the working directory:

```rust
use tempest_rust_sdk::settings::{BaseAppSettings, ServerSettings, Settings, SettingsError};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
}

fn boot() -> Result<AppSettings, SettingsError> {
    AppSettings::load()
}
```

!!! tip "Test without touching the process environment"
    `SettingsSources::new()` starts empty and without `.env`. The test builds
    the environment with `with_env` and does not depend on the machine, nor
    on `std::env::set_var`, which is `unsafe` in Rust 2024.

## Where each value comes from

The priority is Python's, highest first:

| Source | How it arrives |
| --- | --- |
| Constructor value | `with_value("SERVER_PORT", 9000)`, Python's `Settings(SERVER_PORT=9000)` |
| Process environment | `with_env`, or the process in `load()` |
| `.env` file | `with_env_file(path)`, or `./.env` in `load()` |
| Renamed variable | `deprecated_env_aliases` (see below) |
| Field default | `#[settings(default = ...)]` |

A variable no field declares is ignored (`extra="ignore"`).

### `ENV=test` does not read `.env`

With `EnvironmentSettings` in the struct, `ENV=test` coming from the process
environment (or from `with_value`) makes the build **skip `.env`**. The test
suite does not inherit the developer's real `DATABASE_URL`:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, DatabaseSettings, EnvironmentSettings, Settings, SettingsSources,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

let env_file: std::path::PathBuf = std::env::temp_dir().join("tempest-docs-settings-en.env");
std::fs::write(&env_file, "DATABASE_URL=postgresql://real/app\n").unwrap();

let settings: AppSettings = AppSettings::load_from(
    SettingsSources::new()
        .with_env("ENV", "test")
        .with_env_file(&env_file),
)
.unwrap();
assert_eq!(settings.database.database_url, "sqlite+aiosqlite:///./app.db");
std::fs::remove_file(&env_file).unwrap();
```

`ENV=test` written **inside** `.env` is an ordinary value, and the file is
read.

## Lists and maps are JSON

A `Vec` or map field reads its variable as JSON, as `pydantic-settings`
does:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, CorsSettings, Settings, SettingsError, SettingsSources,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    cors: CorsSettings,
}

let settings: AppSettings = AppSettings::load_from(
    SettingsSources::new().with_env("CORS_ORIGINS", r#"["https://app.example.com"]"#),
)
.unwrap();
assert_eq!(settings.cors.cors_origins, ["https://app.example.com"]);

let error: SettingsError = AppSettings::load_from(
    SettingsSources::new().with_env("CORS_ORIGINS", "https://a.com,https://b.com"),
)
.unwrap_err();
assert_eq!(
    error.to_string(),
    r#"error parsing value for field "CORS_ORIGINS" from source "EnvSettingsSource""#
);
```

!!! warning "A comma-separated list does not work"
    `CORS_ORIGINS=a,b` refuses to boot, here and in Python. Write the list as
    JSON.

An `Option<Vec<_>>` accepts text that is not JSON and hands it to parsing,
which then answers `list_type`.

## Errors

Everything that fails is reported at once, in Pydantic's format. `Display`
is Python's `str(ValidationError)` with `hide_input_in_errors`: the value
never shows, because it is often a secret.

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, EnvironmentSettings, ServerSettings, Settings, SettingsError,
    SettingsSources,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

let error: SettingsError =
    AppSettings::load_from(SettingsSources::new().with_env("SERVER_PORT", "abc")).unwrap_err();
assert_eq!(
    error.to_string(),
    "2 validation errors for AppSettings\n\
     SERVER_PORT\n  Input should be a valid integer, unable to parse string as an integer [type=int_parsing]\n\
     ENV\n  Field required [type=missing]"
);

let SettingsError::Validation { errors, .. } = error else {
    panic!("validation error expected");
};
assert_eq!(errors[0].error_type, "int_parsing");
assert_eq!(errors[1].error_type, "missing");
```

Errors come in field declaration order. Python collects fields in the
reverse order of the bases (`class Settings(A, B, BaseAppSettings)` reads
`B` before `A`); for the same order, declare the fragments in the reverse
of the base list.

`SettingsError::Source` is `pydantic-settings`' `SettingsError`: malformed
JSON, conflicting renamed variables, strict mode, an unreadable `.env`.

## The fragments

| Fragment | Variables (default) |
| --- | --- |
| `EnvironmentSettings` | `ENV` (required: `development`, `test` or `production`) |
| `ServerSettings` | `SERVER_HOST` (`127.0.0.1`), `SERVER_PORT` (`8000`, 1 to 65535), `SERVER_RELOAD` (`false`), `SERVER_DEBUG` (`false`), `TRUSTED_IP_HEADER` (none), `SERVER_PUBLIC_SCHEME` (`""`), `API_DOCS_LOCALE` (`en-US`) |
| `DatabaseSettings` | `DATABASE_URL` (`sqlite+aiosqlite:///./app.db`), `DATABASE_ECHO` (`false`), `DATABASE_POOL_SIZE` (`10`), `DATABASE_MAX_OVERFLOW` (`20`), `DATABASE_POOL_RECYCLE` (`3600`), `DATABASE_SQLITE_WAL` (`true`), `DATABASE_SQLITE_BUSY_TIMEOUT` (`30.0`), `DATABASE_SQLITE_FOREIGN_KEYS` (`true`) |
| `CorsSettings` | `CORS_ORIGINS` (`["*"]`), `CORS_ORIGIN_REGEX` (`""`), `CORS_ALLOW_CREDENTIALS` (`false`), `CORS_ALLOW_METHODS` (`["*"]`), `CORS_ALLOW_HEADERS` (`["*"]`), `CORS_EXPOSE_HEADERS` (`["X-Request-ID"]`), `CORS_MAX_AGE` (`600`) |
| `LogSettings` | `LOG_LEVEL` (`INFO`), `LOG_JSON` (`true`), `LOG_DIR` (`logs`), `LOG_MAX_BYTES` (`10000000`), `LOG_BACKUP_COUNT` (`5`), `LOG_ROTATE_WHEN` (`""`), `LOG_ROTATE_INTERVAL` (`1`), `LOG_REDACT` (`false`) |

Python's validators come along:

- `TRUSTED_IP_HEADER` is lowercased, empty becomes `None`, and
  `X-Forwarded-For` and `Forwarded` are refused: the proxy appends to them
  instead of overwriting, so their content is the client's.
- `API_DOCS_LOCALE` accepts `pt_br`, `PT-BR` and `pt`; a language without a
  catalog (`pt-PT`, `es-MX`) is refused instead of falling back to English.
- `LOG_ROTATE_WHEN` accepts `midnight`, `H`, `D`, `W0`-`W6`, `S` or `M`, in
  any case.

With the `db` feature, `DatabaseSettings::database_options()` returns the
`AsyncDatabaseManager`'s `DatabaseOptions` (Python's `database_kwargs()`).

## The integrations

Each Python integration has its fragment. Only the **configuration** comes
here: reading, validation, refusing development values in production, and
building the client's options (`*_kwargs()`). Each integration's client comes
later, in its own phase.

| Fragment (Python) | Variables |
| --- | --- |
| `WebPushSettings` | `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY`, `VAPID_SUBJECT`, `WEBPUSH_DEFAULT_TTL_SECONDS` |
| `FirebaseSettings` | `FIREBASE_ENABLED`, `FIREBASE_PROJECT_ID`, `FIREBASE_CREDENTIALS_PATH`, `FIREBASE_CREDENTIALS_JSON` |
| `PushSettings` | both of the above, with `web_enabled()`, `mobile_enabled()` and `enabled()` |
| `StorageSettings` (and the old name `MinioSettings`) | `STORAGE_*`; the eight that were `MINIO_*` still read the old name |
| `GenAiSettings` (`GenAISettings`) | `GENAI_CACHE_DIR`, `GENAI_OFFLINE`, `GENAI_HF_TOKEN` |
| `HostedGenAiSettings` (`HostedGenAISettings`) | `GENAI_PROVIDER`, `GENAI_API_KEY`, `GENAI_BASE_URL` and `<PROVIDER>_API_KEY`/`_BASE_URL`/`_MODEL` of Anthropic, OpenAI, DeepSeek and Google |
| `OpenPixSettings` | `OPENPIX_APP_ID`, `OPENPIX_ENVIRONMENT` (`sandbox`) |
| `MercadoPagoSettings` | `MERCADOPAGO_ACCESS_TOKEN`, `MERCADOPAGO_WEBHOOK_SECRET`, `MERCADOPAGO_BASE_URL` |
| `RevenueCatSettings` | `REVENUECAT_ENABLED`, `REVENUECAT_WEBHOOK_SECRET`, `REVENUECAT_WEBHOOK_SIGNING_SECRET`, `REVENUECAT_API_KEY` |
| `HostBridgeSettings` | `HOST_ALLOWED_BASE_PATHS` (`[]` denies everything), `HOST_*_BINARY`, `HOST_COMMAND_TIMEOUT`, `HOST_MAX_FILE_READ_BYTES`, `HOST_BRIDGE_URL`, `HOST_BRIDGE_TOKEN` |
| `ApifySettings`, `LinkedInSettings`, `ZapSettings`, `GoogleDriveSettings`, `GooglePlacesSettings`, `GmapsScraperSettings` | `APIFY_*`, `LINKEDIN_*`, `ZAP_*`, `GOOGLE_DRIVE_*`, `GOOGLE_PLACES_*`, `GMAPS_SCRAPER_*` |

The defaults are Python's; each field's rustdoc states its own.

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, EnvironmentSettings, HostedGenAiSettings, HostedProvider, Settings,
    SettingsSources, StorageSettings,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    storage: StorageSettings,
    #[settings(flatten)]
    genai: HostedGenAiSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

let settings: AppSettings = AppSettings::load_from(SettingsSources::new().with_envs([
    ("ENV", "development"),
    ("MINIO_ENDPOINT", "minio:9000"),
    ("GENAI_PROVIDER", " openai "),
    ("OPENAI_API_KEY", "sk-test"),
]))
.unwrap();
assert_eq!(settings.storage.storage_kwargs().endpoint, "minio:9000");
assert_eq!(settings.genai.genai_provider, Some(HostedProvider::Openai));
let options = settings.genai.hosted_kwargs("gpt-5", None).unwrap();
assert_eq!(options.api_key, "sk-test");
assert!(settings.genai.hosted_kwargs("claude-haiku-5-5", None).is_err());
```

### Kill-switch

The integrations with a `<NAME>_ENABLED` flag (`FIREBASE`, `STORAGE`,
`REVENUECAT`, `APIFY`, `LINKEDIN`, `ZAP`, `GOOGLE_PLACES`, `GMAPS_SCRAPER`)
skip the production guard when switched off and show up in
`disabled_integrations()`, in fragment order. `GMAPS_SCRAPER_ENABLED` is
`false` by default: the scraper is an optional sidecar.

### Secrets

`HOST_BRIDGE_TOKEN` and the `secret_key` of each `STORAGE_BUCKET_CREDENTIALS`
entry are `SecretStr`, as in Python: `Debug`, `Display` and `model_dump()`
print `**********` (or nothing when empty). Read the value with
`get_secret_value()`. The other secrets (`VAPID_PRIVATE_KEY`, the API keys)
are `str` in Python and stay `String` here.

```rust
use tempest_rust_sdk::settings::{BaseAppSettings, HostBridgeSettings, SettingsSources};

let settings: HostBridgeSettings = HostBridgeSettings::load_from(
    SettingsSources::new()
        .with_env("HOST_BRIDGE_URL", "http://host.docker.internal:8765")
        .with_env("HOST_BRIDGE_TOKEN", "s3cr3t"),
)
.unwrap();
assert!(!format!("{settings:?}").contains("s3cr3t"));
assert_eq!(settings.remote_hostbridge_kwargs().token, "s3cr3t");
```

### Model validators

Two rules look at more than one field and refuse the build outside
production too: `VAPID_SUBJECT` must be `mailto:<email>` or `https://<host>`
when `VAPID_PRIVATE_KEY` is set (the `py_vapid` rule, in
`check_vapid_subject`), and `HOST_BRIDGE_URL` needs `HOST_BRIDGE_TOKEN`. They
are Python's `model_validator(mode="after")` and run in its order: each
fragment in declaration order, the production guard at the position of
`EnvironmentSettings`, and the struct's own validator
(`#[settings(model_validator = Self::check)]`, a
`fn(&Self) -> Result<(), String>`) last. The first refusal stops the chain,
as a `value_error` with no `loc`.

```rust
use tempest_rust_sdk::settings::{BaseAppSettings, SettingsError, SettingsSources, WebPushSettings};

let error: SettingsError = WebPushSettings::load_from(
    SettingsSources::new()
        .with_env("VAPID_PRIVATE_KEY", "key")
        .with_env("VAPID_SUBJECT", "admin@example.com"),
)
.unwrap_err();
assert!(error.to_string().contains("got a bare e-mail; prefix it with 'mailto:'"));
```

## Production

With `ENV=production`, the build refuses **every** development value the
fragments still hold, listed at once and in alphabetical order:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, CorsSettings, DatabaseSettings, EnvironmentSettings, Settings,
    SettingsError, SettingsSources,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    cors: CorsSettings,
    #[settings(flatten)]
    database: DatabaseSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

let error: SettingsError =
    AppSettings::load_from(SettingsSources::new().with_env("ENV", "production")).unwrap_err();
assert_eq!(
    error.to_string(),
    "1 validation error for AppSettings\n  Value error, ENV=production refuses development values:\n\
     - CORS_ORIGINS: contains \"*\" (list the trusted frontend origins)\n\
     - DATABASE_URL: points at SQLite (the development default) [type=value_error]"
);
```

Each fragment declares its own rules, so the guard only checks what the
struct lists:

| Fragment | Refused in production |
| --- | --- |
| `ServerSettings` | `SERVER_DEBUG` or `SERVER_RELOAD` on |
| `DatabaseSettings` | a SQLite `DATABASE_URL` |
| `CorsSettings` | `"*"` in `CORS_ORIGINS`; with `CORS_ALLOW_CREDENTIALS=true`, also `"*"`, the `"null"` origin or a `CORS_ORIGIN_REGEX` that accepts any origin |
| `StorageSettings` | the `minioadmin` credential (per bucket too) and plain HTTP, unless a private bucket sits behind an HTTPS public endpoint; with `STORAGE_BACKEND=local`, the development secret, a public URL without `https` and a relative directory |
| `HostedGenAiSettings` | `GENAI_PROVIDER` with no key at all |
| `MercadoPagoSettings` | a `MERCADOPAGO_BASE_URL` that is not Mercado Pago's host |
| `RevenueCatSettings` | both webhook secrets empty |
| `ApifySettings`, `LinkedInSettings`, `ZapSettings`, `GooglePlacesSettings`, `GmapsScraperSettings` | enabled without the credential or the URL |

The message names the field and the reason, never the value.

### A rule of your own

Python's `production_violations` is overridden with `super()`. Here the
struct points at a function that receives the fragments' list and returns
the final one, free to append or filter:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, EnvironmentSettings, Settings, SettingsSources,
};

#[derive(Debug, Settings)]
#[settings(production_violations = Self::checks)]
struct AppSettings {
    #[settings(flatten)]
    environment: EnvironmentSettings,
    #[settings(default)]
    api_key: String,
}

impl AppSettings {
    fn checks(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.api_key.is_empty() {
            violations.push("API_KEY: empty".to_owned());
        }
        violations
    }
}

let settings: AppSettings =
    AppSettings::load_from(SettingsSources::new().with_env("ENV", "development")).unwrap();
assert_eq!(settings.production_violations(), ["API_KEY: empty"]);
assert!(
    AppSettings::load_from(SettingsSources::new().with_env("ENV", "production")).is_err()
);
```

## Field constraints and validators

The constraints are those of Pydantic's `Field`: `gt`, `ge`, `lt`, `le`,
`min_length`, `max_length`. `validate` points at a function that receives
the converted value; its `Err` becomes a `value_error`, like a
`field_validator`:

```rust
use tempest_rust_sdk::settings::{BaseAppSettings, Settings, SettingsError, SettingsSources};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(default = "pt-BR", validate = Self::known_region)]
    region: String,
}

impl AppSettings {
    fn known_region(value: String) -> Result<String, String> {
        if value == "pt-BR" || value == "en-US" {
            Ok(value)
        } else {
            Err(format!("unknown region {value}"))
        }
    }
}

let error: SettingsError =
    AppSettings::load_from(SettingsSources::new().with_env("REGION", "fr")).unwrap_err();
assert_eq!(
    error.to_string(),
    "1 validation error for AppSettings\nREGION\n  Value error, unknown region fr [type=value_error]"
);
```

`#[settings(env = "NAME")]` changes the variable name of a field.
`#[settings(before = Self::f)]` runs a `fn(&Value) -> Value` on the raw value
before conversion (the `field_validator(mode="before")`), and
`allow_inf_nan = false` refuses `inf` and `nan` in an `f64` with Pydantic's
`finite_number`.

## Renamed variables

Renaming a variable breaks every deploy still using the old name. Python's
`DEPRECATED_ENV_ALIASES` reads the old name as a fallback, warns and refuses
conflicts. Here it is a struct attribute:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, DatabaseSettings, Settings, SettingsError, SettingsSources,
};

#[derive(Debug, Settings)]
#[settings(deprecated_env_aliases = &[("DB_URL", "DATABASE_URL")])]
struct AppSettings {
    #[settings(flatten)]
    database: DatabaseSettings,
}

let (result, warnings) = AppSettings::load_with_warnings(
    SettingsSources::new().with_env("DB_URL", "postgresql://db/app"),
);
assert_eq!(result.unwrap().database.database_url, "postgresql://db/app");
assert_eq!(
    warnings,
    ["Environment variable 'DB_URL' is deprecated; migrate to 'DATABASE_URL'."]
);

let error: SettingsError = AppSettings::load_from(
    SettingsSources::new()
        .with_env("DB_URL", "postgresql://old/app")
        .with_env("DATABASE_URL", "postgresql://new/app"),
)
.unwrap_err();
assert!(error.to_string().starts_with(
    "Conflicting environment variables: DATABASE_URL and DB_URL."
));
```

- The old name only fills the field when the new one is not set.
- Both names with the **same** value pass, for the migration window.
- With different values the build is refused: both would look configured,
  but only one would reach the code.
- Each use of an old name is logged with `tracing::warn!`;
  `load_with_warnings` also returns the texts.
- `ENV_ALIASES_STRICT=1` (or `true`, `yes`, `on`) refuses any old name,
  listing the migration of each.

A migration that is not 1:1 (days to seconds, `HOST` and `PORT` becoming a
URL) uses a converter, which reads the environment and returns the new
value:

```rust
use tempest_rust_sdk::settings::{
    BaseAppSettings, DeprecatedEnv, DeprecatedEnvConverter, ServerSettings, Settings,
    SettingsSources,
};

fn port_from_hostport(env: &DeprecatedEnv<'_>) -> Option<String> {
    let raw: &str = env.get("LEGACY_HOSTPORT")?;
    raw.rsplit(':').next().map(str::to_owned)
}

#[derive(Debug, Settings)]
#[settings(deprecated_env_converters = &[DeprecatedEnvConverter {
    canonical: "SERVER_PORT",
    name: "port_from_hostport",
    convert: port_from_hostport,
}])]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
}

let settings: AppSettings = AppSettings::load_from(
    SettingsSources::new().with_env("LEGACY_HOSTPORT", "db:9100"),
)
.unwrap();
assert_eq!(settings.server.server_port, 9100);
```

`DeprecatedEnv` records the variables the converter found, and the warning
and the conflict are named after them.

## The `.env` file

The parser is `python-dotenv`'s, which `pydantic-settings` uses:

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::settings::parse_dotenv;

let text: &str = "\
# comment
export SERVER_HOST=0.0.0.0
DATABASE_URL='postgresql://app@db/app'
LOG_LEVEL=debug # trailing comment
SMTP_FROM=\"Shop <shop@example.com>\"
BASE=https://app.example.com
LOGIN_URL=${BASE}/login
";
let values: IndexMap<String, Option<String>> = parse_dotenv(text, &IndexMap::new());

assert_eq!(values["SERVER_HOST"].as_deref(), Some("0.0.0.0"));
assert_eq!(values["DATABASE_URL"].as_deref(), Some("postgresql://app@db/app"));
assert_eq!(values["LOG_LEVEL"].as_deref(), Some("debug"));
assert_eq!(values["SMTP_FROM"].as_deref(), Some("Shop <shop@example.com>"));
assert_eq!(values["LOGIN_URL"].as_deref(), Some("https://app.example.com/login"));
```

- A quoted value may span lines. Inside double quotes, `\n`, `\t`, `\"` and
  `\\` are escapes; inside single quotes, only `\'` and `\\`.
- Unquoted, `#` only starts a comment after a space: `a#b` is the value.
- `${NAME}` and `${NAME:-default}` expand from the lines above and from the
  process environment, **even inside single quotes**, as `python-dotenv`
  does. `$NAME` without braces stays literal.
- A line that does not parse (an unclosed quote, garbage after the value) is
  skipped.

## Different from Python

- `Display` does not carry the `For further information visit ...` link
  Pydantic appends to each error.
- JSON with `NaN` or `Infinity` is refused: `serde_json` follows RFC 8259,
  Python's `json` accepts them.
- A `.env` that is not UTF-8 is a `SettingsError::Source`; in Python it is a
  `UnicodeDecodeError` outside `SettingsError`.
- Integers are `i64`: `SERVER_PORT` is not `u16`, so that `65536` answers
  Python's `less_than_equal`.
- `LINKEDIN_API_VERSION` takes ASCII digits only. Python takes any Unicode
  digit (`２０２５０５`), which then does not fit the header.
- `MinioSettings` is a `#[deprecated]` type alias: the warning comes at
  compile time, not at boot, and the `MINIO_*` read attributes do not exist
  (read `storage_*`). The `MINIO_*` variables keep working.
- The `*_kwargs()` return structs (`StorageKwargs`, `HttpClientKwargs`...)
  with Python's key names; the `ValueError` of `openai_kwargs`,
  `openai_speech_kwargs`, `gemini_kwargs` and `hosted_kwargs` is a
  `HostedGenAiError` with the same message.
- Python's `firebase_enabled` is both a field (`FIREBASE_ENABLED`) and a
  property; here the field is `firebase_enabled` and the property is the
  method `firebase_enabled()`.

## Recap

- One struct with `#[derive(Settings)]`, the fragments under
  `#[settings(flatten)]` and your own fields; the variable name is the field
  name in upper case.
- `load()` at boot, `load_from(SettingsSources::new()...)` in tests.
- The environment beats `.env`, which beats the default; lists and maps are
  JSON.
- `ENV=production` refuses development values; `ENV=test` does not read
  `.env`.
- Renamed variables are declared on the struct, with warning, conflict and
  strict mode.
- Each integration has its fragment, with production guard, kill-switch and
  `*_kwargs()`; secrets are `SecretStr`.
