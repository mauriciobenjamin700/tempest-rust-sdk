# Server-side login pages

`make_auth_router` speaks JSON to a separate frontend. A service that
serves its own HTML needs the same flows as pages: the browser gets a form,
posts it without JavaScript, and the session is a cookie.
`make_auth_pages_router` mounts those pages over the same
`UserAuthService` and an opaque, revocable session (`SessionAuth`, from
[Server-side sessions](sessions.md)). The HTML is the `tempest-fastapi-sdk`
one, byte for byte: the templates are the same files, rendered by
`EmailTemplates`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sessions", "email", "sqlite"] }
```

## The routes

Under `AUTH_PAGES_PREFIX` (empty by default: the site root):

| Route | What it does |
| --- | --- |
| `GET`/`POST /login` | Signs in with e-mail and password. With MFA on, continues to `/login/mfa`. |
| `GET`/`POST /login/mfa` | The second factor, with the pending step in an `HttpOnly` cookie (`tempest_auth_mfa`), never in the URL. |
| `GET`/`POST /signup` | Signup, when `AUTH_SIGNUP_ENABLED` (or `allow_signup`) allows it. |
| `GET /activate/{token}` | Consumes the activation link. |
| `GET`/`POST /activation/request` | Sends the link again; the answer is the same with or without an account. |
| `POST /logout` | Revokes the session in the store. |

Every rule of the JSON routes holds here, because both call the same code:
the login budget, the generic refusal for a wrong password, the
second-factor anti-replay, the signup kill-switch. What the pages add is
what HTML needs: a CSRF field on every form (login included), a `next`
that can only point back into the site, and the MFA step in a cookie.

## Mounting

```rust
# #[cfg(all(feature = "sessions", feature = "email", feature = "sqlite"))]
# mod example {
use axum::Router;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::auth::pages::{AuthPagesOptions, make_auth_pages_router};
use tempest_rust_sdk::auth::service::{AuthUserModel, UserAuthService};
use tempest_rust_sdk::sessions::SessionAuth;

pub fn pages<U: AuthUserModel>(
    service: UserAuthService<U>,
    db: DatabaseConnection,
    sessions: SessionAuth,
) -> Router {
    make_auth_pages_router(service, db, sessions, AuthPagesOptions::default())
}
# }
```

`make_auth_pages_router` registers `sessions.revoke_all` on the service:
changing the password, resetting it or deactivating the account also ends
the page sessions.

`AuthPagesOptions` carries the Python arguments: `template_dir` (your
templates in place of the bundled ones, same names), `allow_signup`,
`signup_schema` and `signup_fields`, `on_signup`, the five throttles (login
per e-mail and per IP, signup, MFA, activation resend),
`trusted_ip_header` and `csrf_token_factory`.

## Form CSRF

`FormCsrf` is Python's double submit: `issue` reuses the cookie's token or
mints one, `attach` sets the cookie (`__Host-tempest_auth_csrf` when the
session cookie is `Secure`), `verify` compares the `csrf_token` field with
the cookie in constant time. Every `POST` without the right pair gets the
form again with `403`, before anything else runs.

## E-mail links on the backend

With `AUTH_BACKEND_LINKS`, `make_auth_router` (the JSON routes) also mounts
the pages the e-mailed links open: `/activate/{token}`,
`/password-reset/{token}` (form and submit), `/email-change/{token}` and
`/email-verify/{token}`. It needs the `email` feature; without it the
router refuses the configuration when it is built.

## Different from Python

- Signup does not read the schema's fields: Rust has no struct
  introspection. A `signup_schema` with fields beyond `email`, `password`
  and `name` lists them in `signup_fields` (`SignupFormField`).
- A `multipart/form-data` form arrives with no fields (Python reads both
  formats). The page forms are `application/x-www-form-urlencoded`.
- `render_auth_page` has no function of its own: it is
  `EmailTemplates::render` with the page language, the same template
  lookup.
- `FormCSRF` becomes `FormCsrf`.
- Python has no passkey page: passkeys stay on the JSON routes of
  [Passkeys](auth-webauthn.md).

## Recap

- `make_auth_pages_router(service, db, sessions, options)` mounts login,
  MFA, signup, activation, resend and logout as HTML.
- `FormCsrf` guards every `POST`; `next` only points into the site.
- `AUTH_BACKEND_LINKS` puts the e-mail link pages on `make_auth_router`.
