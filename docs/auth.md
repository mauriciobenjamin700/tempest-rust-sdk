# Senhas e tokens

O módulo `auth` (feature `auth`, o extra `[auth]` do Python) traz a base de
qualquer login: hash de senha com bcrypt, a política de senha, senha gerada e
JWT assinado. Os hashes e os tokens são os mesmos do Python: um serviço Rust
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

## Diferenças do Python

- `hash` acima de 72 bytes devolve `PASSWORD_TOO_LONG` (`422`); o Python
  levanta `ValueError` (`500`).
- `encode` com `Some(TimeDelta::zero())` gera um token já expirado. No Python,
  `ttl=timedelta(0)` cai no TTL padrão, porque o código faz `ttl or default`.
- Só os algoritmos HMAC. RSA e ECDSA ficam para quando houver necessidade e
  uma implementação sem aviso de segurança aberto.
- As classes de caractere usam o Unicode do Rust: `½` conta como dígito para o
  Rust e não para o Python (`str.isdigit`).

## Recapitulando

- `PasswordUtils` grava e verifica hashes bcrypt compatíveis com o Python.
- `check_password_policy` e `generate_password` seguem a mesma política.
- `JwtUtils` emite e valida os mesmos tokens do `PyJWT`, com `401`
  `TOKEN_EXPIRED` ou `INVALID_TOKEN`.
