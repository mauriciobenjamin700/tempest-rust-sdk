# Tokens de terceiros: introspecção e Firebase

Há serviços que não emitem token: recebem um que outro provedor emitiu e só
precisam provar que ele vale e saber quem é o chamador. É o *resource
server* do OAuth 2.0. O crate traz os dois formatos do Python:

- `IntrospectionAuth`: token opaco, validado perguntando ao provedor
  (`userinfo` ou introspecção).
- `FirebaseAuth`: ID token do Firebase, um JWT RS256 verificado localmente
  contra as chaves públicas do Google.

Os dois seguem a D15: a configuração vai numa `Extension`, e o handler pede
um extractor.

## Introspecção

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "http"] }
```

```rust
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value};
use tempest_rust_sdk::auth::introspection::{
    IntrospectionAuth, IntrospectionClaims, IntrospectionOptions, IntrospectionUser,
};

async fn me(IntrospectionClaims(claims): IntrospectionClaims) -> Json<Map<String, Value>> {
    Json(claims)
}

async fn things(IntrospectionUser(user_id): IntrospectionUser) -> String {
    user_id.to_string()
}

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let auth: IntrospectionAuth = IntrospectionAuth::new(
    "https://id.example.com/users/me",
    IntrospectionOptions {
        audiences: vec!["meu-servico".to_owned()],
        required_app: Some("painel".to_owned()),
        ..IntrospectionOptions::default()
    },
)?;
let app: Router = Router::new()
    .route("/me", get(me))
    .route("/things", get(things))
    .layer(Extension(auth));
# let _ = app;
# Ok(())
# }
```

A cada requisição o `IntrospectionAuth` chama a URL com
`Authorization: Bearer <token>`:

| O provedor responde | A rota responde |
| --- | --- |
| `200` com o JSON das *claims* | as *claims*, guardadas em cache por `cache_ttl_seconds` (30) |
| `401` ou `403` | `401 "Invalid or expired token"`, e o token sai do cache |
| outro status | `401 "Invalid or expired token"` |
| nada (rede, *timeout*) | `401 "Could not reach the authentication provider"` |

Um `200` prova que o token vale no provedor, não que foi emitido para o
seu serviço. Com `audiences`, a resposta precisa citar um deles em `aud`
(texto ou lista), `azp` ou `client_id`, ou a rota responde `401 "Token was
not issued to this service"`; sem `audiences`, o construtor registra um
aviso no log.

`required_app` exige o valor na *claim* `app_claim` (`access_apps`), ou
`403`. `IntrospectionUser` lê `subject_claim` (`sub`) como o
`UUID(str(...))` do Python. A URL pode ser `UserinfoUrl::Resolver`, lida a
cada chamada. O cliente HTTP é um `HttpClient` de uma tentativa, sem
*breaker*; `http_client` troca por outro.

## Firebase

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["firebase"] }
```

```rust
use axum::{Extension, Json, Router, routing::get};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::firebase::{
    FirebaseAuth, FirebaseIdentity, FirebaseOptions, FirebaseUid, FirebaseUser,
    FirebaseUserResolver,
};

#[derive(Clone)]
struct Usuario {
    id: String,
}

async fn load(identity: FirebaseIdentity) -> Result<Option<Usuario>, AppError> {
    Ok(Some(Usuario { id: format!("local-{}", identity.uid) }))
}

async fn me(identity: FirebaseIdentity) -> Json<FirebaseIdentity> {
    Json(identity)
}

async fn uid(FirebaseUid(uid): FirebaseUid) -> String {
    uid
}

async fn perfil(FirebaseUser(usuario): FirebaseUser<Usuario>) -> String {
    usuario.id
}

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let auth: FirebaseAuth = FirebaseAuth::new(FirebaseOptions {
    project_id: Some("meu-projeto".to_owned()),
    ..FirebaseOptions::default()
})?;
let app: Router = Router::new()
    .route("/me", get(me))
    .route("/uid", get(uid))
    .route("/perfil", get(perfil))
    .layer(Extension(FirebaseUserResolver::new(auth.clone(), load)))
    .layer(Extension(auth));
# let _ = app;
# Ok(())
# }
```

O token passa pelas verificações do `firebase_admin`: `kid` presente,
`alg` `RS256`, `aud` igual ao projeto (um *custom token* é recusado), `iss`
`https://securetoken.google.com/<projeto>`, `sub` de 1 a 128 caracteres,
assinatura com a chave do `kid`, `iat` não adiantado e `exp` não vencido,
os dois com a tolerância de `clock_skew_seconds` (0 a 60).

| Situação | Resposta |
| --- | --- |
| sem `Authorization: Bearer` | `401 FIREBASE_TOKEN_MISSING` |
| `exp` vencido | `401 FIREBASE_TOKEN_EXPIRED` |
| chaves do Google inalcançáveis | `401 FIREBASE_UNAVAILABLE` |
| qualquer outra falha | `401 FIREBASE_TOKEN_INVALID` |
| `enabled: false` | `503 INTEGRATION_DISABLED`, antes de olhar o token |
| *resolver* sem usuário | `401 FIREBASE_TOKEN_INVALID` com `details.uid` |

`Option<FirebaseIdentity>` e `Option<FirebaseUser<U>>` são as variantes
suaves: sem token, ou com um que falha com `401`, dão `None`.

O projeto vem de `project_id`, do `project_id` da conta de serviço
(`credentials_json`, depois `credentials_path`) ou de
`GOOGLE_CLOUD_PROJECT` / `GCLOUD_PROJECT`. Sem `check_revoked`, a conta de serviço
só é lida para isso: verificar não usa chave privada.

As chaves vêm de `FIREBASE_JWKS_URL` e ficam em cache pelo `max-age` da
resposta.

### Token revogado e usuário desabilitado: `check_revoked`

Assinatura e prazo dizem que o token é bom; não dizem se o usuário saiu de
todas as sessões ou foi desabilitado depois de recebê-lo. Com
`check_revoked: true`, cada verificação pergunta ao backend do Firebase
(`accounts:lookup`), entrando com a conta de serviço:

```rust
use tempest_rust_sdk::auth::firebase::{FirebaseAuth, FirebaseOptions};

# fn build(conta_de_servico: String) -> Result<(), Box<dyn std::error::Error>> {
let auth = FirebaseAuth::new(FirebaseOptions {
    credentials_json: Some(conta_de_servico),
    check_revoked: true,
    ..FirebaseOptions::default()
})?;
# let _ = auth;
# Ok(())
# }
```

| Situação | Resposta |
| --- | --- |
| usuário desabilitado | `403 FIREBASE_USER_DISABLED` (as variantes suaves também levantam) |
| `iat` anterior ao `validSince` do usuário | `401 FIREBASE_TOKEN_REVOKED` |
| usuário inexistente, backend fora do ar, conta de serviço recusada | `500` |

Custa uma chamada por requisição: o token da conta de serviço fica em cache
até 3 min 45 s antes de vencer, um `401` do backend renova o token (no
máximo duas vezes) e `500`/`503` são repetidos quatro vezes. Sem
`credentials_json` nem `credentials_path`, o `new` falha.

## Diferente do Python

- O Firebase lê o JWKS do Google (`FIREBASE_JWKS_URL`), não os certificados
  X.509 que o `firebase_admin` baixa: são as mesmas chaves, e o JWKS dispensa
  um *parser* de X.509 (D48).
- `check_revoked` exige a conta de serviço; o Python cai na credencial
  padrão da aplicação (ADC). O emulador (`FIREBASE_AUTH_EMULATOR_HOST`) não
  foi portado (D70).
- Sem projeto, ou com `clock_skew_seconds` acima de 60, o `FirebaseAuth::new`
  falha; no Python o construtor passa e toda requisição responde `401`.
- Não há registro global de apps (`app_name`, a propriedade `app`): um
  `FirebaseAuth` clonado compartilha o cache de chaves.
- Na introspecção, uma *claim* de app em texto vale como um nome só:
  `"superadmin"` não concede `"admin"`. O `in` do Python testa substring.
- Um `200` cujo corpo não é objeto JSON responde `500`; no Python, sem
  `audiences` nem `required_app`, a lista volta como *claims*.

## Recapitulando

- `IntrospectionAuth` + `IntrospectionClaims` / `IntrospectionUser` para
  token opaco; amarre com `audiences`.
- `FirebaseAuth` + `FirebaseIdentity` / `FirebaseUid` e
  `FirebaseUserResolver` + `FirebaseUser<U>` para ID token do Firebase;
  `check_revoked` quando sair de todas as sessões precisa valer na hora.
- Nenhum dos dois emite token: só validam o de outro provedor.
