# Senhas e tokens

O módulo `auth` (feature `auth`, o extra `[auth]` do Python) traz a base de
qualquer login: hash de senha com bcrypt, a política de senha, senha gerada e
JWT assinado; com a feature `api`, os extractors que protegem a rota. Os
hashes e os tokens são os mesmos do Python: um serviço Rust
verifica a senha que o Python gravou e aceita o token que ele emitiu.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth"] }
```

## Hash de senha

`PasswordUtils` grava hashes `$2b$` com o custo que você escolher (12 por
padrão) e verifica os gravados por qualquer bcrypt.

```rust
use tempest_rust_sdk::auth::PasswordUtils;

let passwords = PasswordUtils::new(4, true);
let hashed: String = passwords.hash("correct horse").expect("até 72 bytes");
assert!(passwords.verify("correct horse", &hashed));
assert!(!passwords.verify("correct horsE", &hashed));
```

O bcrypt lê no máximo **72 bytes** UTF-8, e acento e emoji chegam lá antes de
72 caracteres. Acima disso, `hash` devolve a violação `PASSWORD_TOO_LONG`, que
vira `422` com `?`. No Python, o mesmo caso levanta `ValueError`, que vira
`500`.

`verify` nunca falha: hash malformado é `false`. Com `truncate_legacy_bcrypt`
(o segundo argumento), só os 72 primeiros bytes são comparados, como o bcrypt
antigo e o passlib faziam, para hashes de frases longas continuarem valendo.

!!! tip "Conta que não existe"
    Quando o e-mail não existe, chame `dummy_verify(senha)`. Ele gasta o
    tempo de uma verificação real e responde `false`, então o tempo de
    resposta não diz se a conta existe.

## Política de senha

`check_password_policy` devolve a primeira regra quebrada, com a mensagem, os
`details` e o código do Python. Convertida em `AppError`, é um
`ValidationException` (`422`) com o código da violação como `message_key`,
para o catálogo traduzir cada caso.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::{PasswordPolicy, check_password_policy};

let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
let violation = check_password_policy("abcdefgh", &policy).expect("fraca");
assert_eq!(
    violation.message,
    "password must contain at least one uppercase, digit, special character"
);
let error: AppError = violation.into();
assert_eq!(error.status_code, 422);
assert_eq!(error.message_key.as_deref(), Some("PASSWORD_TOO_WEAK"));
```

O tamanho mínimo conta caracteres; o máximo conta bytes. Com
`require_complexity`, o mínimo sobe para pelo menos 8 e a senha precisa de
minúscula, maiúscula, dígito e caractere especial.

`generate_password` cria uma senha que passa na política: 24 caracteres ASCII
(ajustados aos limites), um de cada classe, embaralhados pelo gerador do
sistema operacional.

```rust
use tempest_rust_sdk::auth::{PasswordPolicy, check_password_policy, generate_password};

let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
let password: String = generate_password(&policy).expect("possível");
assert!(check_password_policy(&password, &policy).is_none());
```

## JWT

`JwtUtils` assina com HMAC (`HS256`, `HS384` ou `HS512`) e acrescenta `iat`,
`exp` e, com `issuer`, o `iss`. Para os mesmos claims e o mesmo relógio, o
token é byte a byte o que o `PyJWT` escreve.

```rust
use chrono::TimeDelta;
use serde_json::json;
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils, TokenError};

let tokens = JwtUtils::new(
    "s3cret-key-with-at-least-32-bytes!!",
    JwtOptions { issuer: Some("tempest".to_owned()), ..Default::default() },
);
let payload = json!({"sub": "42", "roles": ["admin"]});
let token: String = tokens.encode(payload.as_object().unwrap(), Some(TimeDelta::minutes(15)));

let claims = tokens.decode(&token).expect("válido");
assert_eq!(claims["sub"], "42");
assert_eq!(claims["iss"], "tempest");
assert_eq!(tokens.decode(&format!("{token}x")), Err(TokenError::Invalid));
```

O `decode` aplica as regras do `PyJWT`, na mesma ordem: formato, algoritmo,
assinatura, e então `iat` e `nbf` (não podem estar no futuro), `exp`, `iss`
(exigido quando há `issuer`), `aud` (recusado, porque o SDK não configura
audiência), `sub` e `jti` (precisam ser texto). O erro vira `401`:
`TOKEN_EXPIRED` quando só o `exp` falhou, `INVALID_TOKEN` em qualquer outro
caso.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::TokenError;

let error: AppError = TokenError::Expired.into();
assert_eq!(
    error.envelope(),
    r#"{"detail":"Token expired","code":"TOKEN_EXPIRED","details":{}}"#
);
```

`encode_at` e `decode_at` recebem o relógio, para o teste não depender da
hora.

## Tipo do token

O mesmo segredo assina o token de acesso, o de refresh e o token que liga os
dois passos do login com MFA. Sem uma marca de tipo, os três verificam igual,
e o token entregue depois da senha e **antes** do segundo fator valeria como
sessão completa. A marca é o claim `typ`: `ACCESS_TOKEN_TYPE` (`"access"`),
`REFRESH_TOKEN_TYPE`, `MFA_TOKEN_TYPE` e `STREAM_TOKEN_TYPE`.

`token_type_allowed` diz se um token decodificado é de um dos tipos aceitos.
Sem `typ`, lê os `legacy_claims` na ordem; sem eles, as marcas antigas do SDK
(`refresh: true`, `purpose: "mfa_pending"`) e qualquer outro `purpose`, que
passa só onde for aceito. O token sem marca nenhuma passa, a não ser com
`strict`:

```rust
use serde_json::json;
use tempest_rust_sdk::auth::{ACCESS_TOKEN_TYPE, TokenTypeOptions, token_type_allowed};

let accepted = [ACCESS_TOKEN_TYPE];
let refresh = json!({"typ": "refresh"});
let untyped = json!({"sub": "42"});
let options = TokenTypeOptions::default();
assert!(!token_type_allowed(refresh.as_object().unwrap(), &accepted, options));
assert!(token_type_allowed(untyped.as_object().unwrap(), &accepted, options));

let strict = TokenTypeOptions { strict: true, ..options };
assert!(!token_type_allowed(untyped.as_object().unwrap(), &accepted, strict));
```

!!! warning "Serviço com claim de tipo próprio"
    Um token antigo que marcava o tipo em `type` ou `token_type` não tem `typ`
    nem marca do SDK, então passa como token de acesso no modo padrão, mesmo
    sendo refresh. Esse serviço quer `strict: true` com
    `legacy_claims: vec!["type".into()]`.

`token_amr` devolve os métodos do claim `amr` (RFC 8176): `PASSWORD_AMR`
(`["pwd"]`) depois da senha, `MFA_AMR` (`["pwd", "otp"]`) depois do segundo
fator. `None` quando o claim falta ou não é lista de texto. `token_actor`
devolve o `sub` de quem age por trás de um token de personificação (claim
`act`, RFC 8693): `None` sem `act`, `"unknown"` com um `act` malformado.

## Rota protegida

`BearerToken` é o extractor do `make_bearer_token_dependency` (precisa também
da feature `api`). Ele procura o token no header `Authorization: Bearer`
(esquema sem diferença de caixa), depois no cookie `cookie_name` e por fim no
parâmetro `query_param`, decodifica, confere o tipo e entrega os claims. A
configuração (`BearerTokenAuth`: o `JwtUtils` e as `BearerTokenOptions`) vai
na requisição como `Extension`:

```rust
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{
    BearerToken, BearerTokenAuth, BearerTokenOptions, JwtOptions, JwtUtils, REFRESH_TOKEN_TYPE,
};
use tower::ServiceExt;

async fn me(BearerToken(claims): BearerToken) -> Json<Map<String, Value>> {
    Json(claims)
}

async fn maybe_me(token: Option<BearerToken>) -> String {
    token.map_or("anônimo".to_owned(), |BearerToken(claims)| claims["sub"].to_string())
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let refresh_only = BearerTokenAuth::new(
    Arc::clone(&tokens),
    BearerTokenOptions {
        accepted_typ: vec![REFRESH_TOKEN_TYPE.to_owned()],
        ..BearerTokenOptions::default()
    },
);
let routes: Router = Router::new()
    .route("/me", get(me))
    .route("/home", get(maybe_me))
    .route("/refresh", get(me).route_layer(Extension(refresh_only)))
    .layer(Extension(BearerTokenAuth::new(tokens, BearerTokenOptions::default())));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
let response = runtime
    .block_on(app.oneshot(Request::get("/me").body(Body::empty()).unwrap()))
    .unwrap();
assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
```

- Sem token, ou com um tipo fora de `accepted_typ` (o padrão é só
  `"access"`), a resposta é `401 UNAUTHORIZED` com `error_message`
  (`MISSING_TOKEN_MESSAGE` por padrão).
- Token que não verifica: `401 INVALID_TOKEN`; expirado: `401 TOKEN_EXPIRED`.
- `Option<BearerToken>` é o `soft=True` do Python: `None` em vez do `401`.
- Um `route_layer(Extension(...))` na rota troca a configuração só dela, como
  uma dependência diferente por rota no FastAPI.

!!! danger "`query_param` vaza o token"
    Token na query string cai no access log, no histórico do navegador e no
    `Referer`. Use só com token de vida curta (o ticket de SSE), nunca com o
    de refresh, e sempre sob TLS.

### Exigindo MFA

`MfaToken` é o extractor do `make_mfa_required_dependency`. Lê o token de
acesso como o `BearerToken` (header e `cookie_name`, sem query) e exige que o
`amr` tenha um dos `methods` (`MFA_AMR_METHODS`, `["otp"]`, por padrão). Sem
segundo fator, inclusive token sem `amr`, a resposta é
`403 MFA_REQUIRED`:

```rust
use std::sync::Arc;

use axum::{Extension, Router, routing::post};
use tempest_rust_sdk::auth::{
    AMR_HARDWARE_KEY, AMR_OTP, JwtOptions, JwtUtils, MfaRequiredAuth, MfaRequiredOptions, MfaToken,
};

async fn create_staff(MfaToken(claims): MfaToken) -> String {
    claims["sub"].to_string()
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let mfa = MfaRequiredAuth::new(
    tokens,
    MfaRequiredOptions {
        methods: vec![AMR_OTP.to_owned(), AMR_HARDWARE_KEY.to_owned()],
        ..MfaRequiredOptions::default()
    },
);
let app: Router = Router::new()
    .route("/staff", post(create_staff))
    .layer(Extension(mfa));
```

Sem a `Extension` correspondente, o extractor responde `500` e loga o erro de
montagem: é bug de quem montou o router, não do cliente.

## Diferenças do Python

- `hash` acima de 72 bytes devolve `PASSWORD_TOO_LONG` (`422`); o Python
  levanta `ValueError` (`500`).
- `encode` com `Some(TimeDelta::zero())` gera um token já expirado. No Python,
  `ttl=timedelta(0)` cai no TTL padrão, porque o código faz `ttl or default`.
- Só os algoritmos HMAC. RSA e ECDSA ficam para quando houver necessidade e
  uma implementação sem aviso de segurança aberto.
- As classes de caractere usam o Unicode do Rust: `½` conta como dígito para o
  Rust e não para o Python (`str.isdigit`).
- `make_bearer_token_dependency(soft=True)` é `Option<BearerToken>`;
  `bearer_scheme` não existe, porque o header é lido sem `HTTPBearer`.
- `tokens` não aceita uma função da requisição: o `JwtUtils` montado no
  `create_app` entra na `Extension`, que já é lida por requisição.

## Recapitulando

- `PasswordUtils` grava e verifica hashes bcrypt compatíveis com o Python.
- `check_password_policy` e `generate_password` seguem a mesma política.
- `JwtUtils` emite e valida os mesmos tokens do `PyJWT`, com `401`
  `TOKEN_EXPIRED` ou `INVALID_TOKEN`.
- `token_type_allowed`, `token_amr` e `token_actor` leem `typ`, `amr` e `act`
  como o Python.
- `BearerToken` e `MfaToken` protegem a rota com o mesmo contrato HTTP de
  `make_bearer_token_dependency` e `make_mfa_required_dependency`.
