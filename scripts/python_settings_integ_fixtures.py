"""Record how the Python integration settings mixins build, for the Rust fragments.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/settings_integ.json``. Groups:

- ``cases``: one composed settings class, a process environment and the
  outcome: the dump, the validation errors with ``str(error)``, or the
  ``SettingsError`` message, plus the deprecation warnings. A build that
  succeeds also records ``extras``: ``production_violations()`` (sorted),
  ``disabled_integrations()``, every ``*_kwargs()`` and the ``enabled``
  properties, each as JSON (``bytes`` as a list of integers, a
  ``ValueError`` as ``{"error": message}``). The dump is
  ``model_dump_json()``, so an infinite float is ``null``, as in Rust.
- ``vapid``: ``check_vapid_subject`` and ``is_valid_vapid_subject`` per
  subject, and ``VAPID_SUBJECT_PATTERN``.
- ``private_endpoints``: ``StorageSettings.is_private_endpoint`` per
  endpoint.
- ``deviations``: what Python does where the Rust port deviates (D11), for
  the tests that pin the Rust behavior.

Every case runs with ``os.environ`` replaced by the case environment and the
working directory in a fresh temporary directory, through the helper of
``python_settings_fixtures``, so nothing from the machine leaks in.
"""

import json
import math
import warnings
from collections.abc import Callable
from typing import Any

from pydantic import ValidationError, model_validator
from pydantic_settings import SettingsError

from python_settings_fixtures import _environment
from tempest_fastapi_sdk.settings import (
    ApifySettings,
    BaseAppSettings,
    EnvironmentSettings,
    GenAISettings,
    GmapsScraperSettings,
    GoogleDriveSettings,
    GooglePlacesSettings,
    HostBridgeSettings,
    HostedGenAISettings,
    LinkedInSettings,
    MercadoPagoSettings,
    OpenPixSettings,
    PushSettings,
    RevenueCatSettings,
    StorageSettings,
    WebPushSettings,
    ZapSettings,
)
from tempest_fastapi_sdk.utils.vapid import (
    VAPID_SUBJECT_PATTERN,
    check_vapid_subject,
    is_valid_vapid_subject,
)


class PushEnv(EnvironmentSettings, PushSettings, BaseAppSettings):
    """Push (Web Push and Firebase) under the production guard."""


class StorageEnv(EnvironmentSettings, StorageSettings, BaseAppSettings):
    """Object storage under the production guard."""


class GenAIEnv(EnvironmentSettings, HostedGenAISettings, GenAISettings, BaseAppSettings):
    """Local weights and hosted providers under the production guard."""


class PaymentsEnv(EnvironmentSettings, OpenPixSettings, MercadoPagoSettings, RevenueCatSettings, BaseAppSettings):
    """The payment and subscription mixins under the production guard."""


class HostBridgeEnv(EnvironmentSettings, HostBridgeSettings, BaseAppSettings):
    """The host bridge under the production guard."""


class ScrapingEnv(
    EnvironmentSettings,
    ApifySettings,
    LinkedInSettings,
    ZapSettings,
    GoogleDriveSettings,
    GooglePlacesSettings,
    GmapsScraperSettings,
    BaseAppSettings,
):
    """The mixins of their own modules under the production guard."""


class ChainA(EnvironmentSettings, WebPushSettings, HostBridgeSettings, RevenueCatSettings, BaseAppSettings):
    """Model validators: the host bridge's runs first, the guard last."""


class ChainB(HostBridgeSettings, WebPushSettings, RevenueCatSettings, EnvironmentSettings, BaseAppSettings):
    """Model validators: the guard first, the host bridge's last."""


class OwnCheck(WebPushSettings, BaseAppSettings):
    """A class validator of its own: it runs after the fragments' validators."""

    @model_validator(mode="after")
    def _refuse_public_key(self) -> "OwnCheck":
        """Refuse the public key ``refuse``.

        Returns:
            OwnCheck: The settings, unchanged.

        Raises:
            ValueError: When ``VAPID_PUBLIC_KEY`` is ``refuse``.
        """
        if self.VAPID_PUBLIC_KEY == "refuse":
            raise ValueError("VAPID_PUBLIC_KEY: refused by the class")
        return self


SETTINGS: dict[str, type[BaseAppSettings]] = {
    "PushEnv": PushEnv,
    "WebPushSettings": WebPushSettings,
    "StorageEnv": StorageEnv,
    "GenAIEnv": GenAIEnv,
    "PaymentsEnv": PaymentsEnv,
    "HostBridgeEnv": HostBridgeEnv,
    "ScrapingEnv": ScrapingEnv,
    "ChainA": ChainA,
    "ChainB": ChainB,
    "OwnCheck": OwnCheck,
}

DEV: dict[str, str] = {"ENV": "development"}
PROD: dict[str, str] = {"ENV": "production"}

KEY_A: str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
"""Base64 of ``bytes(range(32))``: a valid AES-256 key."""

KEY_B: str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8="
"""Base64 of ``bytes(range(32, 64))``."""

HOSTED_CALLS: list[tuple[str, str | None]] = [
    ("claude-haiku-5-5", None),
    (" GPT-5 ", None),
    ("o3-mini", None),
    ("gemini-3-pro", None),
    ("deepseek-v4", None),
    ("my-finetune", None),
    ("my-finetune", "openai"),
    ("my-finetune", "mistral"),
    ("claude-x", ""),
    ("claude-x", "google"),
]

CASES: list[tuple[str, dict[str, str]]] = [
    ("PushEnv", DEV),
    ("PushEnv", {**DEV, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "https://example.com"}),
    ("PushEnv", {**DEV, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "admin@example.com"}),
    ("PushEnv", {**DEV, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "  "}),
    ("PushEnv", {**DEV, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "http://example.com"}),
    ("PushEnv", {**DEV, "VAPID_SUBJECT": "nope", "WEBPUSH_DEFAULT_TTL_SECONDS": "-1"}),
    ("PushEnv", {**DEV, "FIREBASE_CREDENTIALS_PATH": "sa.json", "FIREBASE_PROJECT_ID": "p"}),
    ("PushEnv", {**DEV, "FIREBASE_CREDENTIALS_JSON": "{}", "FIREBASE_ENABLED": "false"}),
    ("PushEnv", {**PROD, "FIREBASE_ENABLED": "0", "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "x"}),
    ("PushEnv", PROD),
    ("WebPushSettings", {"VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "mailto:a@b.co trailing junk"}),
    ("WebPushSettings", {"VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "MAILTO:A@LOCALHOST"}),
    ("StorageEnv", DEV),
    ("StorageEnv", PROD),
    (
        "StorageEnv",
        {**PROD, "STORAGE_ACCESS_KEY": "a", "STORAGE_SECRET_KEY": "s", "STORAGE_SECURE": "true"},
    ),
    (
        "StorageEnv",
        {
            **PROD,
            "STORAGE_ACCESS_KEY": "a",
            "STORAGE_SECRET_KEY": "s",
            "STORAGE_ENDPOINT": "bucket:9000",
            "STORAGE_PUBLIC_ENDPOINT": "https://storage.example.com",
        },
    ),
    (
        "StorageEnv",
        {
            **PROD,
            "STORAGE_ACCESS_KEY": "a",
            "STORAGE_SECRET_KEY": "s",
            "STORAGE_ENDPOINT": "10.0.0.5:9000",
            "STORAGE_PUBLIC_ENDPOINT": "storage.example.com",
            "STORAGE_PUBLIC_SECURE": "false",
        },
    ),
    (
        "StorageEnv",
        {
            **PROD,
            "STORAGE_ACCESS_KEY": "a",
            "STORAGE_SECRET_KEY": "s",
            "STORAGE_ENDPOINT": "s3.amazonaws.com",
            "STORAGE_PUBLIC_ENDPOINT": "https://cdn.example.com",
            "STORAGE_BUCKET_CREDENTIALS": '{"docs": {"access_key": "d", "secret_key": "minioadmin"}}',
        },
    ),
    ("StorageEnv", {**PROD, "STORAGE_ENABLED": "false"}),
    ("StorageEnv", {**PROD, "STORAGE_BACKEND": "local"}),
    (
        "StorageEnv",
        {
            **PROD,
            "STORAGE_BACKEND": "local",
            "STORAGE_LOCAL_SIGNING_SECRET": "long-secret",
            "STORAGE_LOCAL_PUBLIC_URL": " HTTPS://api.example.com",
            "STORAGE_LOCAL_DIR": "/var/lib/app",
            "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{"k1": "{KEY_A}"}}',
        },
    ),
    (
        "StorageEnv",
        {
            **PROD,
            "STORAGE_BACKEND": "local",
            "STORAGE_LOCAL_SIGNING_SECRET": "",
            "STORAGE_LOCAL_PUBLIC_URL": "1https://x",
            "STORAGE_BUCKET_CREDENTIALS": '{"b": {"access_key": "k", "secret_key": "s"}}',
        },
    ),
    ("StorageEnv", {**DEV, "STORAGE_BACKEND": "S3"}),
    ("StorageEnv", {**DEV, "MINIO_ENDPOINT": "old:9000", "MINIO_SECURE": "1"}),
    ("StorageEnv", {**DEV, "MINIO_ENDPOINT": "old:9000", "STORAGE_ENDPOINT": "new:9000"}),
    (
        "StorageEnv",
        {
            **DEV,
            "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{" k1 ": " {KEY_A} ", "k2": "{KEY_B}"}}',
            "STORAGE_LOCAL_ALLOW_PLAINTEXT_READ": "yes",
            "STORAGE_ENABLED": "off",
        },
    ),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": '{"k1": "QQ=="}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": '{"k1": "QQ", "k2": "%%%"}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{"k1": "{KEY_A[:-1]}=="}}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{"k1": "{KEY_A[:-2]}9="}}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{"": "{KEY_A}"}}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": f'{{"{"x" * 256}": "{KEY_A}"}}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": '{"k1": 1}'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": '["x"]'}),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_ENCRYPTION_KEYS": "nope"}),
    (
        "StorageEnv",
        {
            **DEV,
            "STORAGE_BUCKET_CREDENTIALS": (
                '{"a": {"access_key": "", "secret_key": "", "x": 1}, "b": 3, '
                '"c": {"secret_key": 2}, "d": {"access_key": " k ", "secret_key": " s "}}'
            ),
        },
    ),
    ("StorageEnv", {**DEV, "STORAGE_BUCKET_CREDENTIALS": '{" ": {"access_key": "k", "secret_key": "s"}}'}),
    (
        "StorageEnv",
        {**DEV, "STORAGE_BUCKET_CREDENTIALS": '{" b ": {"access_key": " k ", "secret_key": " s "}}'},
    ),
    ("StorageEnv", {**DEV, "STORAGE_LOCAL_MAX_UPLOAD_BYTES": "0", "STORAGE_PUBLIC_SECURE": "maybe"}),
    ("GenAIEnv", DEV),
    (
        "GenAIEnv",
        {
            **DEV,
            "GENAI_CACHE_DIR": " /models ",
            "GENAI_OFFLINE": "true",
            "GENAI_HF_TOKEN": "hf_x",
            "OPENAI_MODEL": "gpt-5",
            "OPENAI_STT_MODEL": "whisper",
            "GOOGLE_MODEL": "gemini-3",
            "ANTHROPIC_API_KEY": "sk-ant",
            "OPENAI_API_KEY": "sk-oai",
        },
    ),
    ("GenAIEnv", {**DEV, "GENAI_PROVIDER": " openai ", "OPENAI_API_KEY": "sk-oai"}),
    ("GenAIEnv", {**DEV, "GENAI_PROVIDER": "anthropic", "GENAI_API_KEY": "g", "GENAI_BASE_URL": "https://proxy"}),
    ("GenAIEnv", {**DEV, "GENAI_PROVIDER": ""}),
    ("GenAIEnv", {**DEV, "GENAI_PROVIDER": " Foo "}),
    ("GenAIEnv", {**DEV, "GENAI_PROVIDER": "OpenAI"}),
    ("GenAIEnv", {**PROD, "GENAI_PROVIDER": "deepseek"}),
    ("GenAIEnv", {**PROD, "GENAI_PROVIDER": "google", "GOOGLE_API_KEY": "AIza"}),
    ("GenAIEnv", PROD),
    ("PaymentsEnv", DEV),
    (
        "PaymentsEnv",
        {
            **DEV,
            "OPENPIX_APP_ID": "app",
            "OPENPIX_ENVIRONMENT": "production",
            "MERCADOPAGO_ACCESS_TOKEN": "tok",
            "MERCADOPAGO_BASE_URL": "",
            "REVENUECAT_API_KEY": "sk_1",
        },
    ),
    ("PaymentsEnv", {**DEV, "OPENPIX_ENVIRONMENT": "Sandbox"}),
    ("PaymentsEnv", PROD),
    (
        "PaymentsEnv",
        {
            **PROD,
            "MERCADOPAGO_BASE_URL": "https://api.mercadopago.com/",
            "REVENUECAT_WEBHOOK_SIGNING_SECRET": "h",
        },
    ),
    ("PaymentsEnv", {**PROD, "MERCADOPAGO_BASE_URL": "http://127.0.0.1:8090", "REVENUECAT_ENABLED": "false"}),
    ("HostBridgeEnv", DEV),
    (
        "HostBridgeEnv",
        {
            **DEV,
            "HOST_ALLOWED_BASE_PATHS": '[" /mnt/c ", "/mnt/d"]',
            "HOST_BRIDGE_URL": " http://host.docker.internal:8765 ",
            "HOST_BRIDGE_TOKEN": " secret ",
            "HOST_COMMAND_TIMEOUT": "120",
        },
    ),
    ("HostBridgeEnv", {**DEV, "HOST_BRIDGE_URL": "http://h", "HOST_BRIDGE_TOKEN": "   "}),
    ("HostBridgeEnv", {**DEV, "HOST_BRIDGE_URL": "   ", "HOST_COMMAND_TIMEOUT": "0", "HOST_MAX_FILE_READ_BYTES": "x"}),
    ("HostBridgeEnv", {**DEV, "HOST_ALLOWED_BASE_PATHS": "/mnt/c", "HOST_BRIDGE_TOKEN": "1"}),
    ("ScrapingEnv", DEV),
    ("ScrapingEnv", PROD),
    (
        "ScrapingEnv",
        {
            **PROD,
            "APIFY_ENABLED": "false",
            "LINKEDIN_ENABLED": "false",
            "ZAP_ENABLED": "false",
            "GOOGLE_PLACES_ENABLED": "false",
            "GMAPS_SCRAPER_ENABLED": "true",
            "GMAPS_SCRAPER_URL": "  ",
        },
    ),
    (
        "ScrapingEnv",
        {
            **PROD,
            "APIFY_API_TOKEN": "apify",
            "LINKEDIN_CLIENT_ID": "id",
            "LINKEDIN_CLIENT_SECRET": "secret",
            "ZAP_BASE_URL": "http://zap:3000",
            "ZAP_API_KEY": "zk",
            "ZAP_WEBHOOK_SECRET": "zs",
            "GOOGLE_PLACES_API_KEY": "AIza",
            "GOOGLE_PLACES_BASE_URL": "",
            "GOOGLE_DRIVE_FOLDER_ID": "folder",
            "GOOGLE_DRIVE_CREDENTIALS_JSON": "{}",
            "GMAPS_SCRAPER_ENABLED": "true",
            "GMAPS_SCRAPER_URL": "http://gmaps:8080",
            "LINKEDIN_API_VERSION": " 202512 ",
        },
    ),
    (
        "ScrapingEnv",
        {
            **DEV,
            "ZAP_TIMEOUT": "inf",
            "APIFY_TIMEOUT": "0",
            "LINKEDIN_TIMEOUT": "nan",
            "GOOGLE_PLACES_TIMEOUT": "-1",
            "GMAPS_SCRAPER_TIMEOUT": "0",
            "GMAPS_SCRAPER_POLL_SECONDS": "-inf",
            "GMAPS_SCRAPER_WAIT_SECONDS": "nan",
            "GMAPS_SCRAPER_MAX_TIME_SECONDS": "179",
        },
    ),
    ("ScrapingEnv", {**DEV, "APIFY_TIMEOUT": "inf", "LINKEDIN_TIMEOUT": "1e3", "ZAP_TIMEOUT": " 2.5 "}),
    ("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": "202513"}),
    ("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": "202500"}),
    ("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": "2025-05"}),
    ("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": "+20255"}),
    ("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": ""}),
    ("ChainA", {**PROD, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "x", "HOST_BRIDGE_URL": "http://h"}),
    ("ChainB", {**PROD, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "x", "HOST_BRIDGE_URL": "http://h"}),
    ("ChainA", {**PROD, "VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "x"}),
    ("ChainB", {**PROD, "HOST_BRIDGE_URL": "http://h", "REVENUECAT_WEBHOOK_SECRET": "w"}),
    ("ChainA", {**PROD, "REVENUECAT_WEBHOOK_SECRET": "w"}),
    ("ChainA", {**DEV, "HOST_BRIDGE_URL": "http://h", "HOST_COMMAND_TIMEOUT": "0"}),
    ("OwnCheck", {"VAPID_PRIVATE_KEY": "k", "VAPID_SUBJECT": "x", "VAPID_PUBLIC_KEY": "refuse"}),
    ("OwnCheck", {"VAPID_PUBLIC_KEY": "refuse"}),
    ("OwnCheck", {"VAPID_PUBLIC_KEY": "accept"}),
]

VAPID_SUBJECTS: list[str] = [
    "mailto:admin@example.com",
    "mailto:a@localhost",
    "mailto:a@[::1]",
    "mailto:a@b",
    "mailto:a@b.c trailing",
    "MAILTO:A@B.CO",
    "mailto:é@exämple.com",
    "https://example.com",
    "https://localhost",
    "https://example.com/contact",
    "https://example.com\n",
    "https://example.com\n\n",
    "https://fe80::1",
    "HTTPS://EXAMPLE.COM",
    "https://ex_ample.co",
    "admin@example.com",
    "http://example.com",
    "HTTP://example.com",
    "",
    "   ",
    "\t",
    "ftp://x",
    "mailto:",
    "it's",
    "a@b:c",
]

PRIVATE_ENDPOINTS: list[str] = [
    "bucket:9000",
    "localhost",
    " LOCALHOST:9000 ",
    "10.0.0.5:9000",
    "172.31.255.255",
    "172.32.0.1",
    "192.168.1.1:80",
    "127.0.0.1",
    "169.254.1.1",
    "8.8.8.8:53",
    "[fd00::1]:9000",
    "[::1]",
    "fd00::1",
    "fe80::1",
    "[fe80::1%eth0]:9000",
    "2001:db8::1",
    "[2001:db8::1]:443",
    "::ffff:10.0.0.1",
    "http://bucket:9000/path",
    "https://s3.amazonaws.com",
    "s3.amazonaws.com",
    "010.0.0.1",
    "",
    ":9000",
    "[",
    "bucket:9000:1",
]


def _jsonable(value: Any) -> Any:
    """Turn a ``*_kwargs()`` result into JSON: ``bytes`` as a list of ints,
    a non-finite float as ``None`` (what ``serde_json`` writes).

    Args:
        value (Any): The value.

    Returns:
        Any: A JSON-compatible copy.
    """
    if isinstance(value, bytes):
        return list(value)
    if isinstance(value, float) and not math.isfinite(value):
        return None
    if isinstance(value, dict):
        return {key: _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    if hasattr(value, "items"):
        return {key: _jsonable(item) for key, item in value.items()}
    return value


def _call(function: Callable[[], Any]) -> Any:
    """Call a ``*_kwargs()`` method, a ``ValueError`` as ``{"error": ...}``.

    Args:
        function (Callable[[], Any]): The bound method.

    Returns:
        Any: The JSON result.
    """
    try:
        return _jsonable(function())
    except ValueError as error:
        return {"error": str(error)}


def _extras(settings: Any) -> dict[str, Any]:
    """Record what a built settings object derives from its fields.

    Args:
        settings (Any): The built settings.

    Returns:
        dict[str, Any]: Violations, disabled integrations, options and flags.
    """
    extras: dict[str, Any] = {
        "violations": sorted(settings.production_violations()),
        "disabled": settings.disabled_integrations(),
    }
    if isinstance(settings, WebPushSettings):
        extras["webpush_kwargs"] = _call(settings.webpush_kwargs)
        extras["webpush_enabled"] = settings.webpush_enabled
    if isinstance(settings, PushSettings):
        extras["firebase_kwargs"] = _call(settings.firebase_kwargs)
        extras["firebase_enabled"] = settings.firebase_enabled
        extras["push"] = [settings.web_enabled, settings.mobile_enabled, settings.enabled]
    if isinstance(settings, StorageSettings):
        extras["storage_kwargs"] = _call(settings.storage_kwargs)
        extras["local_storage_kwargs"] = _call(settings.local_storage_kwargs)
        extras["private_plain_http_allowed"] = settings.private_plain_http_allowed()
        extras["local_storage_violations"] = settings.local_storage_violations()
    if isinstance(settings, HostedGenAISettings):
        extras["genai_effective_api_key"] = settings.genai_effective_api_key()
        extras["anthropic_kwargs"] = _call(settings.anthropic_kwargs)
        extras["openai_kwargs"] = _call(settings.openai_kwargs)
        extras["openai_speech_kwargs"] = _call(settings.openai_speech_kwargs)
        extras["deepseek_kwargs"] = _call(settings.deepseek_kwargs)
        extras["gemini_kwargs"] = _call(settings.gemini_kwargs)
        extras["hosted_kwargs"] = [
            _call(lambda model=model, provider=provider: settings.hosted_kwargs(model, provider=provider))
            for model, provider in HOSTED_CALLS
        ]
    if isinstance(settings, OpenPixSettings):
        extras["openpix_kwargs"] = _call(settings.openpix_kwargs)
        extras["mercado_pago_kwargs"] = _call(settings.mercado_pago_kwargs)
        extras["revenuecat_kwargs"] = _call(settings.revenuecat_kwargs)
    if isinstance(settings, HostBridgeSettings):
        extras["hostbridge_kwargs"] = _call(settings.hostbridge_kwargs)
        extras["remote_hostbridge_kwargs"] = _call(settings.remote_hostbridge_kwargs)
    if isinstance(settings, ApifySettings):
        extras["apify_http_kwargs"] = _call(settings.apify_http_kwargs)
        extras["linkedin_oauth_kwargs"] = _call(settings.linkedin_oauth_kwargs)
        extras["linkedin_http_kwargs"] = _call(lambda: settings.linkedin_http_kwargs("member-token"))
        extras["zap_http_kwargs"] = _call(settings.zap_http_kwargs)
        extras["zap_webhook_secret"] = settings.zap_webhook_secret
        extras["google_drive_kwargs"] = _call(settings.google_drive_kwargs)
        extras["google_places_http_kwargs"] = _call(settings.google_places_http_kwargs)
        extras["gmaps_scraper_http_kwargs"] = _call(settings.gmaps_scraper_http_kwargs)
    return extras


def _build(name: str, env: dict[str, str]) -> dict[str, Any]:
    """Build one settings class from ``env`` and record the outcome.

    Args:
        name (str): Key of :data:`SETTINGS`.
        env (dict[str, str]): The process environment.

    Returns:
        dict[str, Any]: ``ok`` and ``extras``, ``errors`` with ``str``, or
        ``settings_error``; plus the deprecation ``warnings``.
    """
    with _environment(env, None), warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            built: Any = SETTINGS[name]()
            dump: dict[str, Any] = json.loads(built.model_dump_json())
            outcome: dict[str, Any] = {"ok": dump, "extras": _extras(built)}
        except ValidationError as error:
            outcome = {"errors": json.loads(error.json(include_url=False)), "str": str(error)}
        except SettingsError as error:
            outcome = {"settings_error": str(error)}
    outcome["warnings"] = [str(item.message) for item in caught if issubclass(item.category, DeprecationWarning)]
    return outcome


def _vapid(subject: str) -> dict[str, Any]:
    """Record the VAPID subject check of one subject.

    Args:
        subject (str): The candidate ``sub`` claim.

    Returns:
        dict[str, Any]: ``valid`` and the ``error`` message, or ``None``.
    """
    try:
        check_vapid_subject(subject)
        error: str | None = None
    except ValueError as raised:
        error = str(raised)
    return {"subject": subject, "valid": is_valid_vapid_subject(subject), "error": error}


def record_settings_integ() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: ``cases``, ``vapid``, ``private_endpoints`` and
        ``deviations``.
    """
    return {
        "vapid_subject_pattern": VAPID_SUBJECT_PATTERN,
        "cases": [{"settings": name, "env": env, **_build(name, env)} for name, env in CASES],
        "vapid": [_vapid(subject) for subject in VAPID_SUBJECTS],
        "deviations": {
            "linkedin_unicode_digits": _build("ScrapingEnv", {**DEV, "LINKEDIN_API_VERSION": "\uff12\uff10\uff12\uff15\uff10\uff15"}),
        },
        "private_endpoints": [
            {"endpoint": endpoint, "private": StorageSettings.is_private_endpoint(endpoint)}
            for endpoint in PRIVATE_ENDPOINTS
        ],
    }
