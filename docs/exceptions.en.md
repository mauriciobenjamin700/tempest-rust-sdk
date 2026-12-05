# Exceptions

Every business failure becomes an HTTP response with the same shape, the
**error envelope**. It is the `tempest-fastapi-sdk` envelope, byte for byte:
a frontend built for the Python backend works with the Rust backend without
changing a line.

```json
{"detail":"Resource not found","code":"NOT_FOUND","details":{}}
```

| Key | What it is |
| --- | --- |
| `detail` | Human-readable message. May be translated. |
| `code` | Stable identifier. **The client decides what to do based on it.** |
| `details` | Structured context (the missing id, the exceeded limit…). |
| `field` | The input to blame. **Present only when there is one**: absent, never `null`. |

## Raising a ready-made exception

The crate ships the Python generic exceptions under the same names:

| Exception | Status | `code` |
| --- | --- | --- |
| `UnauthorizedException` | 401 | `UNAUTHORIZED` |
| `ForbiddenException` | 403 | `FORBIDDEN` |
| `MfaRequiredException` | 403 | `MFA_REQUIRED` |
| `NotFoundException` | 404 | `NOT_FOUND` |
| `ConflictException` | 409 | `CONFLICT` |
| `ValidationException` | 422 | `VALIDATION_ERROR` |
| `TooManyRequestsException` | 429 | `TOO_MANY_REQUESTS` |

An axum handler returns `Result<_, AppError>`. `?` converts any exception
into an `AppError`, and the `AppError` becomes the response with the
envelope:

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

`GET /users/2` answers `404` with
`{"detail":"Resource not found","code":"NOT_FOUND","details":{}}`.

### Your own message and context

In Python you would write `NotFoundException("User not found", details={...})`.
Here the same optional arguments are public fields, and the rest comes from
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

!!! tip "`details` keys come out in insertion order"
    Python does the same. That is why the two SDKs answer identical bodies,
    not just equivalent ones.

## Creating your own exception

A generic exception does not tell the client **which** conflict happened. A
domain exception declares its own `code`:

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

What happened:

1. `parent = ConflictException` inherits the status (409), the message and
   the `field`, like a Python base class.
2. `code = "CATEGORY_IN_USE"` is the identifier the client reads.
3. Each struct field became a `details` entry, in declaration order.

!!! warning "No `code`, no compile"
    In Python, a subclass that forgets its `code` inherits the generic one
    (`"CONFLICT"`) and only emits an `InheritedErrorCodeWarning`. The client
    cannot tell that error apart from any other 409. Here the derive refuses:
    `#[app_exception(code = "...")] is required`.

### Every derive argument

On the struct:

| Argument | Python equivalent |
| --- | --- |
| `code = "..."` | `code = "..."` in the class body. **Required.** |
| `status = 409` | `status_code = 409`. Required without `parent`. |
| `message = "..."` | `message = "..."`. Required without `parent`. |
| `parent = Exception` | the base class. Inherits status, message, `field` and `message_key`. |
| `field = "..."` | `field = "..."`: the input to blame. |
| `message_key = "..."` | `message_key = "..."`: the translation key. |

On each field:

| Argument | Effect |
| --- | --- |
| `rename = "key"` | Uses another key in `details`. |
| `skip` | Leaves the field out of `details`. |
| `param` | Also exposes the field as a parameter of the translated message. |

An `Option` field that is `None` is left out of `details`.

!!! danger "Do not set `field` on invalid credentials"
    Saying `field = "email"` on a failed login confirms the address exists.
    The response becomes an account-enumeration oracle.

## Unusual status and code

For an error with no exception of its own, build the `AppError` directly.
With no arguments it is the Python 500:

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

## Translated messages

The default catalog carries PT-BR and EN-US for every SDK `code`. They are
the same 362 messages as in Python, generated from it.

```rust
use tempest_rust_sdk::{NegotiateOptions, default_message_catalog};

let catalog = default_message_catalog();
let locale = catalog.negotiate(Some("en-GB,en;q=0.9"), &NegotiateOptions::default());

assert_eq!(locale, "en-GB");
assert_eq!(catalog.resolve("NOT_FOUND", &locale, None).as_deref(), Some("Resource not found"));
assert_eq!(catalog.resolve("NOT_FOUND", "pt", None).as_deref(), Some("Recurso não encontrado"));
```

Add your domain codes with `merge`. The original catalog does not change:

```rust
use tempest_rust_sdk::default_message_catalog;

let catalog = default_message_catalog().merge([
    ("pt-BR", [("CATEGORY_IN_USE", "A categoria ainda tem serviços")]),
    ("en-US", [("CATEGORY_IN_USE", "The category still has services")]),
]);

assert_eq!(
    catalog.resolve("CATEGORY_IN_USE", "en", None).as_deref(),
    Some("The category still has services"),
);
```

!!! note "Translating the response automatically comes with the `api` layer"
    Today the envelope carries the exception's `message`. The layer that
    reads `Accept-Language` and replaces `detail` with the translation is
    part of the 0.1 `api` slice.

## Recap

- A handler returns `Result<_, AppError>`, and `?` converts any exception.
- The envelope is Python's, byte for byte. The `code` is the contract.
- Domain exception: `#[derive(AppException)]` with a required `code` and
  `parent` to inherit.
- A Python optional argument becomes a public field with
  `..Default::default()`.
