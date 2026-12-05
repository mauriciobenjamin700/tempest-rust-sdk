# Exceções

Toda falha de negócio vira uma resposta HTTP com o mesmo formato, o
**envelope de erro**. É o mesmo envelope do `tempest-fastapi-sdk`, byte a byte:
um frontend feito para o backend Python funciona com o backend Rust sem mudar
uma linha.

```json
{"detail":"Resource not found","code":"NOT_FOUND","details":{}}
```

| Chave | O que é |
| --- | --- |
| `detail` | Mensagem para humanos. Pode ser traduzida. |
| `code` | Identificador estável. **É nele que o cliente decide o que fazer.** |
| `details` | Contexto estruturado (o id que não existe, o limite estourado…). |
| `field` | O input culpado. **Só aparece quando existe**: ausente, nunca `null`. |

## Levantando uma exceção pronta

O crate traz as exceções genéricas do Python com o mesmo nome:

| Exceção | Status | `code` |
| --- | --- | --- |
| `UnauthorizedException` | 401 | `UNAUTHORIZED` |
| `ForbiddenException` | 403 | `FORBIDDEN` |
| `MfaRequiredException` | 403 | `MFA_REQUIRED` |
| `NotFoundException` | 404 | `NOT_FOUND` |
| `ConflictException` | 409 | `CONFLICT` |
| `ValidationException` | 422 | `VALIDATION_ERROR` |
| `TooManyRequestsException` | 429 | `TOO_MANY_REQUESTS` |

Um handler do axum devolve `Result<_, AppError>`. O `?` converte qualquer
exceção em `AppError`, e o `AppError` vira a resposta com o envelope:

```rust
use axum::{Json, Router, extract::Path, routing::get};
use tempest_rust_sdk::{AppError, NotFoundException};

async fn get_user(Path(user_id): Path<u64>) -> Result<Json<String>, AppError> {
    if user_id != 1 {
        return Err(NotFoundException::default().into());
    }
    Ok(Json("Ada".to_owned()))
}

let app: Router = Router::new().route("/users/{user_id}", get(get_user));
```

`GET /users/2` responde `404` com
`{"detail":"Resource not found","code":"NOT_FOUND","details":{}}`.

### Mensagem e contexto próprios

No Python você escreveria `NotFoundException("User not found", details={...})`.
Aqui os mesmos argumentos opcionais são campos públicos, e o resto fica no
`Default`:

```rust
use tempest_rust_sdk::{AppError, Details, NotFoundException};

let mut details = Details::new();
details.insert("user_id".to_owned(), "42".into());

let error: AppError = NotFoundException {
    message: Some("User not found".to_owned()),
    details,
    ..Default::default()
}
.into();

assert_eq!(
    error.envelope(),
    r#"{"detail":"User not found","code":"NOT_FOUND","details":{"user_id":"42"}}"#,
);
```

!!! tip "As chaves de `details` saem na ordem em que entraram"
    O mesmo vale para o Python. Por isso o corpo dos dois SDKs é idêntico, e
    não só equivalente.

## Criando a sua exceção

Exceção genérica não diz ao cliente **qual** conflito aconteceu. Uma exceção
de domínio declara o próprio `code`:

```rust
use tempest_rust_sdk::{AppError, AppException, ConflictException};

#[derive(Debug, AppException)]
#[app_exception(parent = ConflictException, code = "CATEGORY_IN_USE")]
struct CategoryInUseException {
    category_id: String,
}

let error: AppError = CategoryInUseException {
    category_id: "7".to_owned(),
}
.into();

assert_eq!(error.status_code, 409);
assert_eq!(
    error.envelope(),
    r#"{"detail":"Resource conflict","code":"CATEGORY_IN_USE","details":{"category_id":"7"}}"#,
);
```

O que aconteceu:

1. `parent = ConflictException` herda o status (409), a mensagem e o
   `field`, como a classe base no Python.
2. `code = "CATEGORY_IN_USE"` é o identificador que o cliente vai ler.
3. Cada campo da struct virou uma entrada de `details`, na ordem declarada.

!!! warning "Sem `code`, não compila"
    No Python, uma subclasse que esquece o `code` herda o genérico
    (`"CONFLICT"`) e só emite um `InheritedErrorCodeWarning`. O cliente não
    consegue distinguir esse erro de nenhum outro 409. Aqui o derive recusa:
    `#[app_exception(code = "...")] is required`.

### Todos os argumentos do derive

Na struct:

| Argumento | Equivale no Python a |
| --- | --- |
| `code = "..."` | `code = "..."` no corpo da classe. **Obrigatório.** |
| `status = 409` | `status_code = 409`. Obrigatório sem `parent`. |
| `message = "..."` | `message = "..."`. Obrigatório sem `parent`. |
| `parent = Exceção` | a classe base. Herda status, mensagem, `field` e `message_key`. |
| `field = "..."` | `field = "..."`: o input culpado. |
| `message_key = "..."` | `message_key = "..."`: a chave de tradução. |

Em cada campo:

| Argumento | Efeito |
| --- | --- |
| `rename = "chave"` | Usa outra chave em `details`. |
| `skip` | Deixa o campo fora de `details`. |
| `param` | Também expõe o campo como parâmetro da mensagem traduzida. |

Um campo `Option` que está `None` fica fora de `details`.

!!! danger "Não use `field` em credencial inválida"
    Dizer `field = "email"` num login que falhou confirma que o e-mail
    existe. A resposta vira um oráculo de enumeração de contas.

## Status e código fora do comum

Para um erro sem exceção própria, monte o `AppError` direto. Sem argumentos,
ele é o 500 do Python:

```rust
use tempest_rust_sdk::AppError;

let teapot = AppError {
    status_code: 418,
    code: "TEAPOT".to_owned(),
    message: "I'm a teapot".to_owned(),
    ..Default::default()
};
assert_eq!(teapot.envelope(), r#"{"detail":"I'm a teapot","code":"TEAPOT","details":{}}"#);

assert_eq!(AppError::default().code, "INTERNAL_SERVER_ERROR");
```

## Mensagens traduzidas

O catálogo padrão traz PT-BR e EN-US para todo `code` do SDK. São as mesmas
362 mensagens do Python, geradas a partir dele.

```rust
use tempest_rust_sdk::{NegotiateOptions, default_message_catalog};

let catalog = default_message_catalog();
let locale = catalog.negotiate(Some("en-GB,en;q=0.9"), &NegotiateOptions::default());

assert_eq!(locale, "en-GB");
assert_eq!(catalog.resolve("NOT_FOUND", &locale, None).as_deref(), Some("Resource not found"));
assert_eq!(catalog.resolve("NOT_FOUND", "pt", None).as_deref(), Some("Recurso não encontrado"));
```

Adicione os códigos do seu domínio com `merge`. O catálogo original não muda:

```rust
use tempest_rust_sdk::default_message_catalog;

let catalog = default_message_catalog().merge([
    ("pt-BR", [("CATEGORY_IN_USE", "A categoria ainda tem serviços")]),
    ("en-US", [("CATEGORY_IN_USE", "The category still has services")]),
]);

assert_eq!(
    catalog.resolve("CATEGORY_IN_USE", "pt", None).as_deref(),
    Some("A categoria ainda tem serviços"),
);
```

!!! note "A tradução automática da resposta chega com a camada `api`"
    Hoje o envelope sai com a `message` da exceção. A camada que lê o
    `Accept-Language` e troca o `detail` pela tradução faz parte da fatia
    `api` da 0.1.

## Recapitulando

- Handler devolve `Result<_, AppError>`, e `?` converte qualquer exceção.
- O envelope é o do Python, byte a byte. O `code` é o contrato.
- Exceção de domínio: `#[derive(AppException)]` com `code` obrigatório e
  `parent` para herdar.
- Argumento opcional do Python vira campo público com `..Default::default()`.
