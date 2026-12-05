"""Record how ``AuthSettings`` and ``OAuthSettings`` build, for the Rust port.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/settings_auth.json``. Four groups:

- ``cases``: one settings class, a process environment and constructor
  keyword arguments, and the outcome: the dumped settings, the validation
  errors with ``str(error)``, or the ``SettingsError`` message.
- ``violations``: ``production_violations()`` of a settings object built
  outside production, sorted.
- ``links``: ``production_violations()`` of an ``AuthSettings`` whose
  ``AUTH_ACTIVATION_URL_TEMPLATE`` is the case template and whose other
  link templates are acceptable, sorted; or the ``ValueError`` message
  ``urlsplit`` raised.
- ``redirects``: ``oauth_redirect_uri``, ``google_kwargs`` and
  ``github_kwargs`` of an ``OAuthSettings``.

``EmailStandIn`` declares the ``EMAIL_ENABLED`` switch the way
``EmailSettings`` does (the field and the ``"email"`` entry of
``disabled_integrations``), without the SMTP fields the Rust port does not
carry in this slice. Every case runs with ``os.environ`` replaced by the
case environment, in a fresh working directory with no ``.env``.
"""

import json
from typing import Any

from pydantic import ValidationError
from pydantic_settings import SettingsError
from python_settings_fixtures import _environment

from tempest_fastapi_sdk.settings import AuthSettings, BaseAppSettings, EnvironmentSettings, OAuthSettings


class EmailStandIn(BaseAppSettings):
    """The ``EMAIL_ENABLED`` switch of ``EmailSettings``, alone."""

    EMAIL_ENABLED: bool = True

    def disabled_integrations(self) -> list[str]:
        """Append ``"email"`` when ``EMAIL_ENABLED`` is off.

        Returns:
            list[str]: The parent's entries, plus ``"email"`` when off.
        """
        disabled: list[str] = super().disabled_integrations()
        if not self.EMAIL_ENABLED:
            disabled.append("email")
        return disabled


class AuthApp(EnvironmentSettings, AuthSettings, OAuthSettings, BaseAppSettings):
    """The auth fragments under the production guard."""


class MailedAuthApp(EnvironmentSettings, AuthSettings, EmailStandIn, BaseAppSettings):
    """``AuthSettings`` next to the e-mail switch."""


SETTINGS: dict[str, type[BaseAppSettings]] = {
    "AuthSettings": AuthSettings,
    "OAuthSettings": OAuthSettings,
    "AuthApp": AuthApp,
    "MailedAuthApp": MailedAuthApp,
}

DEV: dict[str, str] = {"ENV": "development"}

PROD: dict[str, str] = {"ENV": "production"}

HTTPS_LINKS: dict[str, str] = {
    "AUTH_ACTIVATION_URL_TEMPLATE": "https://app.acme.io/activate?token={token}",
    "AUTH_PASSWORD_RESET_URL_TEMPLATE": "https://app.acme.io/reset?token={token}",
    "AUTH_EMAIL_CHANGE_URL_TEMPLATE": "https://app.acme.io/confirm-email/{token}",
    "AUTH_EMAIL_VERIFICATION_URL_TEMPLATE": "https://app.acme.io/verify-email/{token}",
}

CASES: list[tuple[str, dict[str, str], dict[str, Any]]] = [
    ("AuthSettings", {}, {}),
    ("OAuthSettings", {}, {}),
    ("AuthApp", {}, {}),
    ("AuthApp", DEV, {}),
    ("AuthApp", PROD, {}),
    ("AuthApp", {**PROD, **HTTPS_LINKS}, {}),
    ("AuthApp", {**PROD, **HTTPS_LINKS, "AUTH_AUTO_ACTIVATE": "1", "AUTH_RETURN_TOKEN_IN_RESPONSE": "yes"}, {}),
    ("AuthApp", {**PROD, "AUTH_ACTIVATION_URL_TEMPLATE": "http://app.acme.io/a/{token}"}, {}),
    ("AuthApp", {**PROD, **HTTPS_LINKS, "AUTH_PASSWORD_RESET_URL_TEMPLATE": "https://[::1"}, {}),
    ("MailedAuthApp", PROD, {}),
    ("MailedAuthApp", {**PROD, "EMAIL_ENABLED": "false"}, {}),
    ("MailedAuthApp", {**PROD, "EMAIL_ENABLED": "false", "AUTH_AUTO_ACTIVATE": "true"}, {}),
    ("MailedAuthApp", {**PROD, "EMAIL_ENABLED": "true", **HTTPS_LINKS}, {}),
    ("MailedAuthApp", {**DEV, "EMAIL_ENABLED": "nope"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": " #ABC "}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "#a1B2c3"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "#abcd"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "red"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "#12345g"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "#ａｂｃ"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "　#fff "}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_COLOR": "abc"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": " https://acme.io/logo.png "}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": "http://acme.io/l.png"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": "   "}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": "HTTPS://acme.io/l.png"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": "//acme.io/l.png"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_BRAND_LOGO_URL": "/static/logo.png"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "PT_br"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "ptbr"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "en"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "EN-gb"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": " en_US "}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "ENUS"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "fr"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "   "}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "pt-PT"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "en-us-x-private"}, {}),
    ("AuthApp", {**DEV, "AUTH_DEFAULT_LOCALE": "-en"}, {}),
    ("AuthApp", DEV, {"AUTH_DEFAULT_LOCALE": 1}),
    ("AuthApp", DEV, {"AUTH_DEFAULT_LOCALE": "en", "AUTH_PASSWORD_MIN_LENGTH": 4}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": "/account"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": "/"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": "account"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": "/account/"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": " /account"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_PREFIX": "/a/b"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/dashboard?tab=1"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "//evil.io"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/\\evil.io"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "https://evil.io"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/a\tb"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/a\x7fb"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/a\\b"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": " /a"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGIN_REDIRECT": "/café x"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGOUT_REDIRECT": "/bye"}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGOUT_REDIRECT": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_PAGES_LOGOUT_REDIRECT": "//evil.io"}, {}),
    ("AuthApp", DEV, {"AUTH_PAGES_LOGOUT_REDIRECT": None}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_USER_VERIFICATION": "required", "AUTH_WEBAUTHN_RESIDENT_KEY": "discouraged"}, {}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_USER_VERIFICATION": "Required", "AUTH_WEBAUTHN_RESIDENT_KEY": " preferred"}, {}),
    ("AuthApp", {**DEV, "AUTH_TOKEN_DELIVERY": "cookie", "AUTH_COOKIE_SAMESITE": "none"}, {}),
    ("AuthApp", {**DEV, "AUTH_TOKEN_DELIVERY": "both", "AUTH_COOKIE_SAMESITE": "strict"}, {}),
    ("AuthApp", {**DEV, "AUTH_TOKEN_DELIVERY": "COOKIE", "AUTH_COOKIE_SAMESITE": "None"}, {}),
    ("AuthApp", {**DEV, "AUTH_TOKEN_DELIVERY": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_ACTIVATION_TTL_SECONDS": "59", "AUTH_PASSWORD_RESET_TTL_SECONDS": "abc"}, {}),
    ("AuthApp", {**DEV, "AUTH_ACTIVATION_TTL_SECONDS": "60", "AUTH_PASSWORD_RESET_TTL_SECONDS": " 7200 "}, {}),
    ("AuthApp", {**DEV, "AUTH_PASSWORD_MIN_LENGTH": "0", "AUTH_PASSWORD_MAX_BYTES": "0"}, {}),
    ("AuthApp", {**DEV, "AUTH_PASSWORD_MIN_LENGTH": "4", "AUTH_PASSWORD_MAX_BYTES": "128"}, {}),
    ("AuthApp", {**DEV, "AUTH_MFA_RECOVERY_CODES_COUNT": "1", "AUTH_MFA_TOKEN_TTL_SECONDS": "901", "AUTH_MFA_VERIFY_WINDOW": "-1"}, {}),
    ("AuthApp", {**DEV, "AUTH_MFA_RECOVERY_CODES_COUNT": "51", "AUTH_MFA_TOKEN_TTL_SECONDS": "29", "AUTH_MFA_VERIFY_WINDOW": "5"}, {}),
    ("AuthApp", {**DEV, "AUTH_MFA_RECOVERY_CODES_COUNT": "50", "AUTH_MFA_TOKEN_TTL_SECONDS": "900", "AUTH_MFA_VERIFY_WINDOW": "4"}, {}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS": "29", "AUTH_OAUTH_STATE_TTL_SECONDS": "3601"}, {}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS": "901", "AUTH_OAUTH_STATE_TTL_SECONDS": "29"}, {}),
    ("AuthApp", {**DEV, "AUTH_EMAIL_CHANGE_TTL_SECONDS": "59", "AUTH_EMAIL_VERIFICATION_TTL_SECONDS": "59"}, {}),
    ("AuthApp", {**DEV, "AUTH_OAUTH_ALLOW_ACCOUNT_CREATION": "true", "AUTH_LOGIN_URL": "https://acme.io/login"}, {}),
    ("AuthApp", {**DEV, "AUTH_OAUTH_ALLOW_ACCOUNT_CREATION": "0", "AUTH_LOGIN_URL": "", "AUTH_COOKIE_DOMAIN": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_OAUTH_ALLOW_ACCOUNT_CREATION": ""}, {}),
    ("AuthApp", {**DEV, "AUTH_OAUTH_ALLOW_ACCOUNT_CREATION": "maybe", "AUTH_COOKIE_DOMAIN": ".acme.io"}, {}),
    ("AuthApp", DEV, {"AUTH_OAUTH_ALLOW_ACCOUNT_CREATION": None, "AUTH_LOGIN_URL": None}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_ALLOWED_ORIGINS": '["http://localhost:5173", " https://a.io "]'}, {}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_ALLOWED_ORIGINS": "http://localhost:5173"}, {}),
    ("AuthApp", {**DEV, "AUTH_WEBAUTHN_ALLOWED_ORIGINS": "[1]"}, {}),
    ("AuthApp", {**DEV, "OAUTH_GOOGLE_EXTRA_AUDIENCES": '["a.apps", "b.apps"]', "OAUTH_GOOGLE_CLIENT_ID": " id "}, {}),
    ("AuthApp", {**DEV, "OAUTH_GOOGLE_EXTRA_AUDIENCES": ""}, {}),
    ("AuthApp", {**DEV, "OAUTH_GOOGLE_EXTRA_AUDIENCES": "{}"}, {}),
    ("AuthApp", {**DEV, "AUTH_SIGNUP_ENABLED": "off", "AUTH_SINGLE_ACTIVE_TOKEN": "nope", "AUTH_COOKIE_SECURE": "2"}, {}),
    ("AuthApp", {**DEV, "AUTH_MFA_ISSUER": " Acme ", "AUTH_WEBAUTHN_RP_ID": "acme.io", "AUTH_OAUTH_STATE_COOKIE_NAME": "st"}, {}),
    (
        "AuthApp",
        {
            **DEV,
            "AUTH_EMAIL_BRAND_COLOR": "blue",
            "AUTH_EMAIL_BRAND_LOGO_URL": "ftp://x",
            "AUTH_PAGES_PREFIX": "x",
            "AUTH_PAGES_LOGIN_REDIRECT": "x",
            "AUTH_PAGES_LOGOUT_REDIRECT": "x",
            "AUTH_COOKIE_SAMESITE": "x",
            "AUTH_MFA_VERIFY_WINDOW": "x",
        },
        {},
    ),
    ("AuthApp", PROD, {"AUTH_EMAIL_BRAND_COLOR": "blue"}),
]

VIOLATION_CASES: list[tuple[str, dict[str, str]]] = [
    ("AuthSettings", {}),
    ("AuthSettings", HTTPS_LINKS),
    ("AuthSettings", {**HTTPS_LINKS, "AUTH_AUTO_ACTIVATE": "1"}),
    ("AuthSettings", {**HTTPS_LINKS, "AUTH_RETURN_TOKEN_IN_RESPONSE": "1"}),
    ("AuthApp", DEV),
    ("AuthApp", {**DEV, **HTTPS_LINKS, "AUTH_EMAIL_CHANGE_URL_TEMPLATE": "http://acme.io/{token}"}),
    ("MailedAuthApp", DEV),
    ("MailedAuthApp", {**DEV, "EMAIL_ENABLED": "0"}),
    ("MailedAuthApp", {**DEV, "EMAIL_ENABLED": "0", "AUTH_AUTO_ACTIVATE": "1", "AUTH_RETURN_TOKEN_IN_RESPONSE": "1"}),
    ("MailedAuthApp", {**DEV, **HTTPS_LINKS, "EMAIL_ENABLED": "1"}),
]

LINK_TEMPLATES: list[str] = [
    "http://localhost:3000/activate?token={token}",
    "https://app.example.com/x/{token}",
    "https://acme.io/{token}",
    "https://127.0.0.1/x",
    "https://[::1]/x",
    "https://0.0.0.0/",
    "https://[::ffff:127.0.0.1]/",
    "https://[::ffff:0.0.0.0]/",
    "https://[::ffff:7f00:1]/",
    "https://[::]/",
    "https://[0::0]/",
    "https://[::0.0.0.0]/",
    "https://[::127.0.0.1]/",
    "https://[0:0:0:0:0:0:0:1]/",
    "https://[::1%25lo]/",
    "https://[::1%lo]/",
    "https://[fe80::1%25eth0]/",
    "https://[1::]:80",
    "https://[v1.x]/",
    "https://127.1/",
    "https://2130706433/",
    "https://017.0.0.1/",
    "https://127.0.0.256/",
    "https://10.0.0.1/",
    "https://127.255.255.254/",
    "  https://acme.io  ",
    "HTTPS://ACME.IO/",
    "Https://acme.io/",
    "https://foo.test/",
    "https://x.test./",
    "https://test/",
    "https://example/",
    "https://a.example/",
    "https://a.localhost.",
    "https://localhost./",
    "https://LOCALHOST:80/",
    "https://localhostx/",
    "https://a.b.EXAMPLE./",
    "https://.example.com/",
    "https://example.comx/",
    "https://myexample.com/",
    "https://AcMe.Example.COM/",
    "https://example.net/",
    "https://sub.example.org/",
    "https://foo.invalid/",
    "https://user:pw@acme.io:8443/",
    "https://a@b@c.io/",
    "https://user@/x",
    "https://:443/",
    "https://acme.io:99999/",
    "https://acme.io#@localhost/",
    "https://acme.io?@localhost",
    "https://acme.io\\@localhost/",
    "https://localhost@acme.io/",
    "acme.io/x",
    "",
    "   ",
    "//acme.io/x",
    "https:acme.io",
    "https:/acme.io",
    "1https://x.io",
    "h+s-.://acme.io/",
    "ftp://acme.io/",
    "\thttps://acme.io/",
    "ht\ttps://acme.io/",
    "https://acme\n.io/",
    "https://ac\rme.io/",
    "\x00https://acme.io/",
    "\x01 https://acme.io/",
    "https://acme.io\x00/",
    "https://exa mple.com/",
    "https://a%41b.io/",
    "https://xn--acm-9la.io/",
    "https://é.io/",
    "https://ÉXAMPLE.COM/",
    "https://EXAMPLE.COM./",
    "https://{token}.acme.io/",
    "https://acme.io/{token}{token}",
    "https://[::1",
    "https://[zz]/",
    "https://[::1]x/",
    "https://x]/",
    "https://[1.2.3.4]/",
    "https://[vz.1]/",
    "https://[::1%]/",
    "https://[]/",
    "https://a[b]@acme.io/",
    "https://[::1]@acme.io/",
    "https://u@x[::1]/",
]

REDIRECT_CASES: list[tuple[dict[str, str], str, str | None]] = [
    ({}, "google", None),
    ({"OAUTH_REDIRECT_BASE_URL": "https://api.acme.io"}, "google", None),
    ({"OAUTH_REDIRECT_BASE_URL": "https://api.acme.io/"}, "github", None),
    ({"OAUTH_REDIRECT_BASE_URL": "https://api.acme.io///"}, "github", "/v1/auth"),
    ({"OAUTH_REDIRECT_BASE_URL": "http://localhost:8000"}, "keycloak", ""),
    ({"OAUTH_REDIRECT_BASE_URL": "https://api.acme.io/ "}, "google", "auth"),
    (
        {
            "OAUTH_REDIRECT_BASE_URL": "https://api.acme.io",
            "OAUTH_GOOGLE_CLIENT_ID": "g-id",
            "OAUTH_GOOGLE_CLIENT_SECRET": "g-secret",
            "OAUTH_GOOGLE_EXTRA_AUDIENCES": '["android", "ios"]',
            "OAUTH_GITHUB_CLIENT_ID": "gh-id",
            "OAUTH_GITHUB_CLIENT_SECRET": "gh-secret",
        },
        "google",
        "/api/auth",
    ),
]


def _build(name: str, env: dict[str, str], init: dict[str, Any]) -> dict[str, Any]:
    """Build one settings class and record the outcome.

    Args:
        name (str): Key of :data:`SETTINGS`.
        env (dict[str, str]): The process environment.
        init (dict[str, Any]): Constructor keyword arguments.

    Returns:
        dict[str, Any]: ``ok`` with the dump, ``errors`` with ``str``, or
        ``settings_error``.
    """
    with _environment(env, None):
        try:
            return {"ok": SETTINGS[name](**init).model_dump(mode="json")}
        except ValidationError as error:
            return {"errors": json.loads(error.json(include_url=False)), "str": str(error)}
        except SettingsError as error:
            return {"settings_error": str(error)}


def _link(template: str) -> dict[str, Any]:
    """Judge one activation link template as the production guard does.

    Args:
        template (str): The ``AUTH_ACTIVATION_URL_TEMPLATE`` value.

    Returns:
        dict[str, Any]: ``expected`` with the sorted violations, or
        ``error`` with the ``ValueError`` message.
    """
    with _environment({}, None):
        settings: AuthSettings = AuthSettings(**{**HTTPS_LINKS, "AUTH_ACTIVATION_URL_TEMPLATE": template})
        try:
            return {"template": template, "expected": sorted(settings.production_violations())}
        except ValueError as error:
            return {"template": template, "error": str(error)}


def _redirect(env: dict[str, str], provider: str, prefix: str | None) -> dict[str, Any]:
    """Record the derived callback and the client keyword arguments.

    Args:
        env (dict[str, str]): The process environment.
        provider (str): The provider key.
        prefix (str | None): The router prefix, or ``None`` for the default.

    Returns:
        dict[str, Any]: The case and the three outputs.
    """
    with _environment(env, None):
        settings: OAuthSettings = OAuthSettings()
    options: dict[str, str] = {} if prefix is None else {"prefix": prefix}
    return {
        "env": env,
        "provider": provider,
        "prefix": prefix,
        "redirect_uri": settings.oauth_redirect_uri(provider, **options),
        "google": dict(settings.google_kwargs(**options)),
        "github": dict(settings.github_kwargs(**options)),
    }


def record_settings_auth() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: ``cases``, ``violations``, ``links`` and ``redirects``.
    """
    violations: list[dict[str, Any]] = []
    for name, env in VIOLATION_CASES:
        with _environment(env, None):
            built: BaseAppSettings = SETTINGS[name]()
        violations.append({"settings": name, "env": env, "expected": sorted(built.production_violations())})
    return {
        "cases": [{"settings": name, "env": env, "init": init, **_build(name, env, init)} for name, env, init in CASES],
        "violations": violations,
        "links": [_link(template) for template in LINK_TEMPLATES],
        "redirects": [_redirect(env, provider, prefix) for env, provider, prefix in REDIRECT_CASES],
    }
