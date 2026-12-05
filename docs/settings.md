# Settings

A configuração do serviço fica atrás da feature `settings`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["settings"] }
```

É o porte do `BaseAppSettings` do `tempest-fastapi-sdk` e dos fragmentos
`EnvironmentSettings`, `ServerSettings`, `DatabaseSettings`, `CORSSettings`
(aqui `CorsSettings`), `LogSettings`, `AuthSettings` e `OAuthSettings`. O
comportamento é o do
`pydantic-settings` que o Python usa: o mesmo nome de variável, a mesma
prioridade entre ambiente e `.env`, a mesma conversão de tipo e os mesmos
erros. Um teste de contrato compara 92 builds, 26 arquivos `.env` e 10
listas de violação de produção com fixtures gravadas do Python; outro
compara 94 builds, 10 listas de violação, 89 links de e-mail e 7 callbacks
de OAuth do `AuthSettings` e do `OAuthSettings`.

## Primeiro settings

Um serviço declara **uma** struct com os fragmentos que usa e os campos
próprios, e deriva `Settings`:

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
    .with_env("APP_NAME", " loja ")
    .with_env("SERVER_PORT", "9000");
let settings: AppSettings = AppSettings::load_from(sources).unwrap();

assert_eq!(settings.app_name, "loja");
assert_eq!(settings.server.server_port, 9000);
assert_eq!(settings.server.server_host, "127.0.0.1");
assert_eq!(settings.workers, 4);
```

O que aconteceu:

1. Cada campo lê a variável com o **nome dele em maiúsculas**: `app_name`
   lê `APP_NAME`. Sem prefixo e diferenciando maiúsculas, como o
   `BaseAppSettings` (`case_sensitive=True`).
2. `#[settings(flatten)]` é o Rust de listar o mixin como classe base: as
   variáveis do fragmento são lidas no mesmo nível.
3. O texto `"9000"` virou o inteiro `9000` e `" loja "` perdeu os espaços:
   as regras lax do Pydantic, as mesmas do [`#[derive(Schema)]`](schemas.md).
4. `workers` não veio e ficou com o default.

No boot, troque `load_from` por `load()`, que lê o ambiente do processo e o
`.env` da pasta atual:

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

!!! tip "Teste sem tocar no ambiente do processo"
    `SettingsSources::new()` começa vazio e sem `.env`. O teste monta o
    ambiente com `with_env` e não depende da máquina, nem de
    `std::env::set_var`, que é `unsafe` no Rust 2024.

## De onde vem cada valor

A prioridade é a do Python, da maior para a menor:

| Fonte | Como chega |
| --- | --- |
| Valor de construtor | `with_value("SERVER_PORT", 9000)`, o `Settings(SERVER_PORT=9000)` do Python |
| Ambiente do processo | `with_env`, ou o processo em `load()` |
| Arquivo `.env` | `with_env_file(path)`, ou `./.env` em `load()` |
| Variável renomeada | `deprecated_env_aliases` (veja abaixo) |
| Default do campo | `#[settings(default = ...)]` |

Variável que nenhum campo declara é ignorada (`extra="ignore"`).

### `ENV=test` não lê o `.env`

Com `EnvironmentSettings` na struct, `ENV=test` vindo do ambiente do processo
(ou de `with_value`) faz o build **ignorar o `.env`**. A suíte de testes não
herda o `DATABASE_URL` real do desenvolvedor:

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

let env_file: std::path::PathBuf = std::env::temp_dir().join("tempest-docs-settings-pt.env");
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

`ENV=test` escrito **dentro** do `.env` é um valor comum, e o arquivo é lido.

## Listas e mapas são JSON

Campo `Vec` ou mapa lê a variável como JSON, como o `pydantic-settings`:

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
    SettingsSources::new().with_env("CORS_ORIGINS", r#"["https://app.exemplo.com.br"]"#),
)
.unwrap();
assert_eq!(settings.cors.cors_origins, ["https://app.exemplo.com.br"]);

let error: SettingsError = AppSettings::load_from(
    SettingsSources::new().with_env("CORS_ORIGINS", "https://a.com,https://b.com"),
)
.unwrap_err();
assert_eq!(
    error.to_string(),
    r#"error parsing value for field "CORS_ORIGINS" from source "EnvSettingsSource""#
);
```

!!! warning "Lista separada por vírgula não funciona"
    `CORS_ORIGINS=a,b` recusa o boot, aqui e no Python. Escreva a lista em
    JSON.

Um `Option<Vec<_>>` aceita o texto que não é JSON e o entrega ao parse, que
então responde `list_type`.

## Os erros

Tudo que falha aparece de uma vez, no formato do Pydantic. `Display` é o
`str(ValidationError)` do Python com `hide_input_in_errors`: o valor nunca
aparece, porque costuma ser segredo.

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

A ordem dos erros é a ordem de declaração dos campos. O Python coleta os
campos na ordem inversa das bases (`class Settings(A, B, BaseAppSettings)`
lê `B` antes de `A`); para ter a mesma ordem, declare os fragmentos ao
contrário da lista de bases.

`SettingsError::Source` é o `SettingsError` do `pydantic-settings`: JSON
malformado, variável renomeada em conflito, modo estrito, `.env` ilegível.

## Os fragmentos

| Fragmento | Variáveis (default) |
| --- | --- |
| `EnvironmentSettings` | `ENV` (obrigatório: `development`, `test` ou `production`) |
| `ServerSettings` | `SERVER_HOST` (`127.0.0.1`), `SERVER_PORT` (`8000`, 1 a 65535), `SERVER_RELOAD` (`false`), `SERVER_DEBUG` (`false`), `TRUSTED_IP_HEADER` (nenhum), `SERVER_PUBLIC_SCHEME` (`""`), `API_DOCS_LOCALE` (`en-US`) |
| `DatabaseSettings` | `DATABASE_URL` (`sqlite+aiosqlite:///./app.db`), `DATABASE_ECHO` (`false`), `DATABASE_POOL_SIZE` (`10`), `DATABASE_MAX_OVERFLOW` (`20`), `DATABASE_POOL_RECYCLE` (`3600`), `DATABASE_SQLITE_WAL` (`true`), `DATABASE_SQLITE_BUSY_TIMEOUT` (`30.0`), `DATABASE_SQLITE_FOREIGN_KEYS` (`true`) |
| `CorsSettings` | `CORS_ORIGINS` (`["*"]`), `CORS_ORIGIN_REGEX` (`""`), `CORS_ALLOW_CREDENTIALS` (`false`), `CORS_ALLOW_METHODS` (`["*"]`), `CORS_ALLOW_HEADERS` (`["*"]`), `CORS_EXPOSE_HEADERS` (`["X-Request-ID"]`), `CORS_MAX_AGE` (`600`) |
| `AuthSettings` | 73 variáveis `AUTH_*`: signup, ativação, reset, troca de e-mail, páginas, MFA, WebAuthn, OAuth e cookies (veja [Auth e OAuth](#auth-e-oauth)) |
| `OAuthSettings` | `OAUTH_REDIRECT_BASE_URL` (`""`), `OAUTH_GOOGLE_CLIENT_ID` (`""`), `OAUTH_GOOGLE_CLIENT_SECRET` (`""`), `OAUTH_GOOGLE_EXTRA_AUDIENCES` (`[]`), `OAUTH_GITHUB_CLIENT_ID` (`""`), `OAUTH_GITHUB_CLIENT_SECRET` (`""`) |
| `LogSettings` | `LOG_LEVEL` (`INFO`), `LOG_JSON` (`true`), `LOG_DIR` (`logs`), `LOG_MAX_BYTES` (`10000000`), `LOG_BACKUP_COUNT` (`5`), `LOG_ROTATE_WHEN` (`""`), `LOG_ROTATE_INTERVAL` (`1`), `LOG_REDACT` (`false`) |

Os validadores do Python vêm junto:

- `TRUSTED_IP_HEADER` vai para minúsculas, vazio vira `None`, e
  `X-Forwarded-For` e `Forwarded` são recusados: o proxy acrescenta ao header
  em vez de sobrescrever, então o conteúdo é do cliente.
- `API_DOCS_LOCALE` aceita `pt_br`, `PT-BR` e `pt`; idioma sem catálogo
  (`pt-PT`, `es-MX`) é recusado em vez de cair no inglês.
- `LOG_ROTATE_WHEN` aceita `midnight`, `H`, `D`, `W0`-`W6`, `S` ou `M`, em
  qualquer caixa.

Com a feature `db`, `DatabaseSettings::database_options()` devolve as
`DatabaseOptions` do `AsyncDatabaseManager` (o `database_kwargs()` do
Python).

## Produção

Com `ENV=production`, o build recusa **todo** valor de desenvolvimento que
os fragmentos ainda tenham, listados de uma vez e em ordem alfabética:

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

Cada fragmento declara as próprias regras, então o guard só confere o que a
struct lista:

| Fragmento | Recusa em produção |
| --- | --- |
| `ServerSettings` | `SERVER_DEBUG` ou `SERVER_RELOAD` ligado |
| `DatabaseSettings` | `DATABASE_URL` SQLite |
| `CorsSettings` | `"*"` em `CORS_ORIGINS`; com `CORS_ALLOW_CREDENTIALS=true`, também `"*"`, a origem `"null"` ou um `CORS_ORIGIN_REGEX` que aceita origem qualquer |
| `AuthSettings` | `AUTH_AUTO_ACTIVATE` ou `AUTH_RETURN_TOKEN_IN_RESPONSE` ligado; link de e-mail sem `https` ou com host local/reservado, salvo com a integração `email` desligada |

A mensagem nomeia o campo e o motivo, nunca o valor.

### Uma regra sua

O `production_violations` do Python é sobrescrito com `super()`. Aqui, a
struct aponta uma função que recebe a lista dos fragmentos e devolve a
final, podendo acrescentar ou filtrar:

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

## Auth e OAuth

`AuthSettings` é a configuração dos fluxos de autenticação que o SDK traz:
signup, ativação, reset de senha, troca de e-mail, páginas server-side, MFA,
WebAuthn, login social e cookies. São 73 variáveis `AUTH_*`, com os defaults
de produção do Python; cada uma está documentada no campo do struct.
`OAuthSettings` guarda **quem o serviço é** em cada provedor (Google,
GitHub) e deriva a URL de callback, que precisa bater byte a byte com a
registrada no console do provedor:

```rust
use tempest_rust_sdk::settings::{
    AuthLocale, AuthSettings, BaseAppSettings, EnvironmentSettings, GoogleOAuthKwargs,
    OAuthRedirectOptions, OAuthSettings, Settings, SettingsSources, TokenDelivery,
};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    oauth: OAuthSettings,
    #[settings(flatten)]
    auth: AuthSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
}

let settings: AppSettings = AppSettings::load_from(
    SettingsSources::new()
        .with_env("ENV", "development")
        .with_env("AUTH_DEFAULT_LOCALE", "en_us")
        .with_env("AUTH_TOKEN_DELIVERY", "cookie")
        .with_env("OAUTH_REDIRECT_BASE_URL", "https://api.acme.io/")
        .with_env("OAUTH_GOOGLE_CLIENT_ID", "g-id")
        .with_env("OAUTH_GOOGLE_EXTRA_AUDIENCES", "[\"android-id\"]"),
)
.unwrap();

assert_eq!(settings.auth.auth_default_locale, AuthLocale::EnUs);
assert_eq!(settings.auth.auth_token_delivery, TokenDelivery::Cookie);
assert_eq!(settings.auth.auth_password_min_length, 8);

let google: GoogleOAuthKwargs = settings.oauth.google_kwargs(&OAuthRedirectOptions::default());
assert_eq!(google.redirect_uri, "https://api.acme.io/auth/oauth/google/callback");
assert_eq!(google.extra_audiences, ["android-id"]);
```

1. `AUTH_DEFAULT_LOCALE` aceita qualquer caixa e separador (`PT_br`,
   `ptbr`, `en`); o que não reconhece vira `pt-BR`, sem erro, como no
   Python.
2. `AUTH_TOKEN_DELIVERY`, `AUTH_COOKIE_SAMESITE` e os dois
   `AUTH_WEBAUTHN_*` são enums: o valor tem que ser exato
   (`literal_error` do Pydantic).
3. `oauth_redirect_uri` tira as barras do fim da base e junta
   `{prefix}/oauth/{provider}/callback`; o `prefix` padrão é `/auth`, o do
   `make_auth_router`.

Os validadores do Python vêm junto: `AUTH_EMAIL_BRAND_COLOR` só aceita
`#rgb`/`#rrggbb`, `AUTH_EMAIL_BRAND_LOGO_URL` só URL `http(s)` absoluta,
`AUTH_PAGES_PREFIX` vazio ou `/caminho` sem barra no fim, e os
`AUTH_PAGES_*_REDIRECT` só caminho deste site (`//host`, `/\host` e URL
absoluta são recusados).

### Links de e-mail em produção

Com `ENV=production`, `AuthSettings` recusa `AUTH_AUTO_ACTIVATE` e
`AUTH_RETURN_TOKEN_IN_RESPONSE` ligados, e todo template de link enviado por
e-mail (`AUTH_ACTIVATION_URL_TEMPLATE`, `AUTH_PASSWORD_RESET_URL_TEMPLATE`,
`AUTH_EMAIL_CHANGE_URL_TEMPLATE`, `AUTH_EMAIL_VERIFICATION_URL_TEMPLATE`)
que não seja `https` ou cujo host ninguém de fora alcança: `localhost`,
loopback, `0.0.0.0`, `example.com` e os domínios `.test`, `.example`,
`.invalid`, `.localhost`. O default `http://localhost:3000/...` falha nos
dois.

A regra dos links não vale quando a integração de e-mail está desligada,
porque aí o link nunca sai do processo. No Python o mixin lê o
`EMAIL_ENABLED` do `EmailSettings` irmão; aqui o fragmento recebe as
integrações que a struct inteira desligou (`disabled_integrations()`), e
`"email"` na lista pula os links:

```rust
use tempest_rust_sdk::settings::{
    AuthSettings, BaseAppSettings, EnvironmentSettings, Settings, SettingsSources,
};

#[derive(Debug, Settings)]
#[settings(disabled_integrations = Self::email_switch)]
struct AppSettings {
    #[settings(flatten)]
    auth: AuthSettings,
    #[settings(flatten)]
    environment: EnvironmentSettings,
    #[settings(default = true)]
    email_enabled: bool,
}

impl AppSettings {
    fn email_switch(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.email_enabled {
            disabled.push("email".to_owned());
        }
        disabled
    }
}

let sources = |email: &str| {
    SettingsSources::new()
        .with_env("ENV", "production")
        .with_env("EMAIL_ENABLED", email)
};
assert!(AppSettings::load_from(sources("true")).is_err());
assert!(AppSettings::load_from(sources("false")).is_ok());
```

Uma regra sua que dependa de outro fragmento usa o mesmo caminho:
`#[settings(production_violations_with_disabled = Self::regra)]` aponta uma
`fn(&Self, Vec<String>, &[String]) -> Vec<String>`, que recebe também a
lista de integrações desligadas.

## Restrições e validadores de campo

As restrições são as do `Field` do Pydantic: `gt`, `ge`, `lt`, `le`,
`min_length`, `max_length`. `validate` aponta uma função que recebe o valor
já convertido; o `Err` vira um `value_error`, como um `field_validator`:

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

`#[settings(env = "NOME")]` troca o nome da variável de um campo.

## Variáveis renomeadas

Renomear uma variável quebra todo deploy que ainda usa o nome velho. O
`DEPRECATED_ENV_ALIASES` do Python lê o nome velho como reserva, avisa e
recusa conflito. Aqui ele é um atributo da struct:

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
        .with_env("DB_URL", "postgresql://velho/app")
        .with_env("DATABASE_URL", "postgresql://novo/app"),
)
.unwrap_err();
assert!(error.to_string().starts_with(
    "Conflicting environment variables: DATABASE_URL and DB_URL."
));
```

- O nome velho só preenche o campo quando o novo não veio.
- Os dois nomes com o **mesmo** valor passam, para a janela de migração.
- Com valores diferentes, o build é recusado: o novo e o velho pareceriam
  configurados, mas só um chegaria ao código.
- Cada uso do nome velho é logado com `tracing::warn!`;
  `load_with_warnings` também devolve os textos.
- `ENV_ALIASES_STRICT=1` (ou `true`, `yes`, `on`) recusa qualquer nome velho,
  listando a migração de cada um.

Migração que não é 1:1 (dias para segundos, `HOST` e `PORT` virando uma URL)
usa um conversor, que lê o ambiente e devolve o valor novo:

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

O `DeprecatedEnv` anota as variáveis que o conversor encontrou, e é por elas
que o aviso e o conflito são nomeados.

## O arquivo `.env`

O parser é o do `python-dotenv`, que o `pydantic-settings` usa:

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::settings::parse_dotenv;

let text: &str = "\
# comentário
export SERVER_HOST=0.0.0.0
DATABASE_URL='postgresql://app@db/app'
LOG_LEVEL=debug # comentário no fim da linha
SMTP_FROM=\"Loja <loja@exemplo.com.br>\"
BASE=https://app.exemplo.com.br
LOGIN_URL=${BASE}/login
";
let values: IndexMap<String, Option<String>> = parse_dotenv(text, &IndexMap::new());

assert_eq!(values["SERVER_HOST"].as_deref(), Some("0.0.0.0"));
assert_eq!(values["DATABASE_URL"].as_deref(), Some("postgresql://app@db/app"));
assert_eq!(values["LOG_LEVEL"].as_deref(), Some("debug"));
assert_eq!(values["SMTP_FROM"].as_deref(), Some("Loja <loja@exemplo.com.br>"));
assert_eq!(values["LOGIN_URL"].as_deref(), Some("https://app.exemplo.com.br/login"));
```

- Valor entre aspas pode ter várias linhas. Entre aspas duplas, `\n`, `\t`,
  `\"` e `\\` são escapes; entre simples, só `\'` e `\\`.
- Sem aspas, `#` só começa comentário depois de espaço: `a#b` é o valor.
- `${NOME}` e `${NOME:-padrão}` são expandidos com as linhas de cima e com o
  ambiente do processo, **inclusive entre aspas simples**, como o
  `python-dotenv` faz. `$NOME` sem chaves fica literal.
- Linha que não se lê (aspas sem fechar, lixo depois do valor) é pulada.

## Diferente do Python

- `Display` não traz o link `For further information visit ...` que o
  Pydantic acrescenta a cada erro.
- JSON com `NaN` ou `Infinity` é recusado: o `serde_json` segue a RFC 8259,
  o `json` do Python aceita.
- `.env` que não é UTF-8 é um `SettingsError::Source`; no Python é um
  `UnicodeDecodeError` fora do `SettingsError`.
- Inteiro é `i64`: `SERVER_PORT` não é `u16`, para que `65536` responda o
  `less_than_equal` do Python.
- Template de link de e-mail que o `urlsplit` do Python não lê
  (`https://[::1`) entra na lista do guard como host inalcançável. No Python
  o `ValueError` aborta o guard com só essa mensagem.
- Netloc não ASCII não passa pela checagem NFKC do `urlsplit`: o host é
  julgado como está escrito.
- A regra dos links do `AuthSettings` sai com `"email"` em
  `disabled_integrations()`; no Python, com o atributo `EMAIL_ENABLED`
  falso.

## Recapitulando

- Uma struct com `#[derive(Settings)]`, os fragmentos em
  `#[settings(flatten)]` e os seus campos; o nome da variável é o do campo
  em maiúsculas.
- `load()` no boot, `load_from(SettingsSources::new()...)` no teste.
- Ambiente vence `.env`, que vence o default; lista e mapa são JSON.
- `ENV=production` recusa valor de desenvolvimento; `ENV=test` não lê o
  `.env`.
- Variável renomeada se declara na struct, com aviso, conflito e modo
  estrito.
- `AuthSettings` recusa em produção link de e-mail sem `https` ou com host
  local, salvo com `"email"` desligado; `OAuthSettings` deriva o callback.
