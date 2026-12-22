"""Record the Python SDK's behavior as fixtures for the Rust contract tests.

Run inside the ``tempest-fastapi-sdk`` environment, so the fixtures come from
the real Python code and not from a reading of it:

    scripts/python_sdk.sh scripts/python_fixtures.py

Every contract goes to ``crates/tempest-rust-sdk/tests/fixtures/<name>.json``.
The ``recorders`` list of ``main`` pairs each file with the function that
records it; the module docstring of its ``python_<name>_fixtures.py`` says what
it covers.

Some recorders also write data the crate embeds, all of it under
``crates/tempest-rust-sdk/src/``:

- ``exceptions/builtin_translations.json``: the built-in message catalog.
- ``openapi/error_response_schema.json`` and ``swagger_oauth2_redirect.html``:
  what FastAPI serves in its docs pages.
- ``auth/webauthn/public_suffix_list.dat``: the list ``fido2`` bundles.
- ``email/templates/``: the e-mails (``python_auth_flows_fixtures.py``).
- ``text/unicode_tables.json`` (``python_text_fixtures.py``).
- ``geo/data/`` and ``locations/br_locations.json``
  (``python_geo_fixtures.py``).
- ``integrations/payment/stripe/events.rs`` (``python_stripe_fixtures.py``).
"""

import json
import pathlib
from collections.abc import Callable
from importlib.metadata import version
from typing import Any, ClassVar

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    AppException,
    ConflictException,
    ForbiddenException,
    NotFoundException,
    UnauthorizedException,
    register_exception_handlers,
)
from tempest_fastapi_sdk.exceptions import (
    InvalidFilterValueException,
    MFARequiredException,
    OrderByNotAllowedException,
    PageSizeTooLargeException,
    TooManyRequestsException,
    UnknownFilterKeyException,
    ValidationException,
    default_message_catalog,
    parse_accept_language,
)
from tempest_fastapi_sdk import BaseResponseSchema
from tempest_fastapi_sdk.schemas import (
    BasePaginationFilterSchema,
    BaseSearchSchema,
    CompactPaginationFilterSchema,
    CursorPaginationFilterSchema,
    SyncFilterSchema,
    build_pagination_link_header,
    decode_cursor,
    encode_cursor,
)
from tempest_fastapi_sdk.exceptions.i18n import _BUILTIN_TRANSLATIONS

from python_admin_export_fixtures import record_admin_export
from python_admin_fixtures import record_admin
from python_alerts_fixtures import record_alerts
from python_api_fixtures import record_api
from python_auth_fixtures import record_auth
from python_auth_account_fixtures import record_auth_account
from python_auth_flows_fixtures import record_auth_flows
from python_auth_oauth_fixtures import record_auth_oauth
from python_auth_firebase_fixtures import record_auth_firebase
from python_auth_introspection_fixtures import record_auth_introspection
from python_auth_pages_fixtures import record_auth_pages
from python_auth_mfa_fixtures import record_auth_mfa
from python_auth_webauthn_fixtures import record_auth_webauthn, write_public_suffix_list
from python_authz_fixtures import record_authz
from python_bearer_fixtures import record_bearer
from python_cache_fixtures import record_cache
from python_checks_fixtures import record_checks
from python_cli_fixtures import record_cli
from python_body_size_fixtures import record_body_size
from python_core_fixtures import record_core
from python_db_fixtures import record_db
from python_cors_fixtures import record_cors
from python_genai_fixtures import record_genai
from python_genai_hosted_fixtures import record_genai_hosted
from python_google_drive_fixtures import record_google_drive
from python_guards_fixtures import record_guards
from python_http_fixtures import record_http
from python_idempotency_fixtures import record_cookies, record_idempotency, record_signed_url
from python_email_fixtures import record_email
from python_events_fixtures import record_events
from python_eventsourcing_fixtures import record_eventsourcing
from python_flags_fixtures import record_flags
from python_input_fixtures import record_input
from python_logs_fixtures import record_logs
from python_metrics_fixtures import record_metrics
from python_openapi_fixtures import oauth2_redirect_page, record_openapi
from python_otel_fixtures import record_otel
from python_privacy_fixtures import record_privacy
from python_rooms_fixtures import record_rooms
from python_rotation_fixtures import record_rotation_time
from python_queue_fixtures import record_queue
from python_push_fixtures import record_push
from python_webpush_fixtures import record_webpush
from python_queue_rabbitmq_fixtures import record_queue_rabbitmq
from python_rate_limit_fixtures import record_rate_limit
from python_settings_auth_fixtures import record_settings_auth
from python_settings_fixtures import record_settings
from python_sessions_fixtures import record_sessions
from python_settings_infra_fixtures import record_settings_infra
from python_settings_integ_fixtures import record_settings_integ
from python_share_fixtures import record_share
from python_sse_fixtures import record_sse
from python_storage_fixtures import record_storage
from python_storage_s3_fixtures import record_storage_s3
from python_storage_tus_fixtures import record_storage_tus
from python_tasks_broker_fixtures import record_tasks_broker
from python_tasks_fixtures import record_tasks
from python_testing_fakes_fixtures import record_testing_fakes
from python_text_fixtures import record_text, write_unicode_tables
from python_reviews_fixtures import record_reviews
from python_revenuecat_fixtures import record_revenuecat
from python_payment_fixtures import record_payment
from python_stripe_fixtures import record_stripe, write_stripe_events
from python_geo_fixtures import record_geo, write_geo_data
from python_geo_grid_fixtures import record_geo_grid
from python_geo_routing_geocoding_fixtures import record_geo_routing_geocoding
from python_geo_inference_fixtures import record_geo_inference
from python_geo_places_fixtures import record_geo_places_sync
from python_places_integrations_fixtures import record_places_integrations
from python_geo_live_fixtures import record_geo_live
from python_geo_roads_fixtures import record_geo_roads
from python_geo_traffic_fixtures import record_geo_traffic
from python_geo_trip_intent_fixtures import record_geo_trip_intent
from python_chat_fixtures import record_chat
from python_chat_router_fixtures import record_chat_router
from python_apify_fixtures import record_apify
from python_linkedin_fixtures import record_linkedin
from python_backup_fixtures import record_backup
from python_enum_sync_fixtures import record_enum_sync
from python_explain_fixtures import record_explain
from python_admin_actions_fixtures import record_admin_actions
from python_admin_artifact_fixtures import record_admin_artifact
from python_admin_actors_fixtures import record_admin_actors
from python_admin_audit_fixtures import record_admin_audit
from python_admin_action_schema_fixtures import record_admin_action_schema
from python_admin_create_handler_fixtures import record_admin_create_handler
from python_admin_import_fixtures import record_admin_import
from python_admin_upload_fixtures import record_admin_upload
from python_admin_metrics_fixtures import record_admin_metrics
from python_admin_import_xlsx_fixtures import record_admin_import_xlsx
from python_admin_sql_shell_fixtures import record_admin_sql_shell
from python_admin_storage_fixtures import record_admin_storage
from python_admin_location_map_fixtures import record_admin_location_map
from python_geo_db_fixtures import record_geo_db
from python_geo_location_fixtures import record_geo_location
from python_admin_tasks_logs_fixtures import record_admin_tasks_logs
from python_admin_audit_writes_fixtures import record_admin_audit_writes
from python_admin_bulk_edit_fixtures import record_admin_bulk_edit
from python_admin_choices_fixtures import record_admin_choices
from python_admin_duplicate_fixtures import record_admin_duplicate
from python_admin_lenses_fixtures import record_admin_lenses
from python_admin_impersonate_fixtures import record_admin_impersonate
from python_admin_passwords_fixtures import record_admin_passwords
from python_admin_related_fixtures import record_admin_related
from python_admin_locks_fixtures import record_admin_locks
from python_admin_manual_payout_preset_fixtures import record_admin_manual_payout_preset
from python_admin_payout_fixtures import record_admin_payout
from python_admin_dates_fixtures import record_admin_dates
from python_admin_fk_fixtures import record_admin_fk
from python_admin_formset_fixtures import record_admin_formset
from python_admin_inline_fixtures import record_admin_inline
from python_admin_m2m_fixtures import record_admin_m2m
from python_admin_scope_fixtures import record_admin_scope
from python_admin_timezone_fixtures import record_admin_timezone
from python_firebase_revoked_fixtures import record_firebase_revoked
from python_oidc_verifier_fixtures import record_oidc_verifier
from python_quota_fixtures import record_quota
from python_inbox_fixtures import record_inbox
from python_repository_reads_fixtures import record_repository_reads
from python_repository_writes_fixtures import record_repository_writes
from python_tenant_fixtures import record_tenant
from python_app_errors_fixtures import record_app_errors
from python_artifacts_fixtures import record_artifacts
from python_manual_payout_fixtures import record_manual_payout
from python_spreadsheet_fixtures import record_spreadsheet
from python_spreadsheet_google_fixtures import record_spreadsheet_google
from python_spreadsheet_reader_fixtures import record_spreadsheet_reader
from python_wallet_fixtures import record_wallet
from python_timing_fixtures import record_timing
from python_totp_fixtures import record_totp
from python_webhooks_fixtures import record_webhooks
from python_websockets_fixtures import record_websockets
from python_zap_fixtures import record_zap
from python_zap_inbox_fixtures import record_zap_inbox
from python_zap_stream_fixtures import record_zap_stream

ROOT: pathlib.Path = pathlib.Path(__file__).resolve().parent.parent
CRATE: pathlib.Path = ROOT / "crates" / "tempest-rust-sdk"

CASES: dict[str, AppException] = {
    "app_exception_default": AppException(),
    "app_exception_custom": AppException(
        "Custom failure", code="CUSTOM", status_code=418, details={"b": 1, "a": 2}, field="email"
    ),
    "not_found": NotFoundException(),
    "not_found_message": NotFoundException("User not found", details={"user_id": "42"}),
    "conflict": ConflictException(),
    "forbidden": ForbiddenException(),
    "mfa_required": MFARequiredException(),
    "unauthorized": UnauthorizedException(),
    "validation": ValidationException(),
    "too_many_requests": TooManyRequestsException(),
    "too_many_requests_retry": TooManyRequestsException(retry_after_seconds=30),
    "order_by_not_allowed": OrderByNotAllowedException("hashed_password", allowed=["name", "created_at"]),
    "order_by_not_allowed_no_allowed": OrderByNotAllowedException("hashed_password"),
    "page_size_too_large": PageSizeTooLargeException(500, max_page_size=100),
    "unknown_filter_key": UnknownFilterKeyException("usr_id"),
    "invalid_filter_value": InvalidFilterValueException("created_at__between", [1]),
    "invalid_filter_value_long": InvalidFilterValueException("id__between", ["x" * 80]),
    "non_ascii": NotFoundException("Usuário não encontrado — ç", details={"nome": "João"}),
}

RESOLVE_CASES: list[tuple[str, str, dict[str, str]]] = [
    ("NOT_FOUND", "pt-BR", {}),
    ("NOT_FOUND", "pt", {}),
    ("NOT_FOUND", "PT_br", {}),
    ("NOT_FOUND", "en", {}),
    ("NOT_FOUND", "en-GB", {}),
    ("NOT_FOUND", "fr", {}),
    ("MISSING_KEY", "pt-BR", {}),
    ("VALIDATION.value_error", "pt-BR", {}),
    ("VALIDATION.value_error", "pt-BR", {"error": "boom"}),
]

ACCEPT_LANGUAGE_CASES: list[str] = [
    "",
    "pt-BR,pt;q=0.9,en;q=0.8",
    "en;q=0.5, pt-BR;q=0.5, fr",
    "*, de;q=bad, es;q=0.1",
    " , ;q=1",
]


def record_responses() -> dict[str, dict[str, Any]]:
    """Raise every case in a real FastAPI app and record the response.

    Returns:
        dict[str, dict[str, Any]]: Case name to status, the headers the
        exception adds, and the raw body.
    """
    app: FastAPI = FastAPI()
    register_exception_handlers(app)

    def make_route(exc: AppException) -> Any:
        """Build a route that raises ``exc``.

        Args:
            exc (AppException): The exception to raise.

        Returns:
            Any: The async endpoint.
        """

        async def endpoint() -> None:
            """Raise the case's exception.

            Raises:
                AppException: Always.
            """
            raise exc

        return endpoint

    for name, exc in CASES.items():
        app.add_api_route(f"/{name}", make_route(exc))
    client: TestClient = TestClient(app)
    recorded: dict[str, dict[str, Any]] = {}
    for name in CASES:
        response = client.get(f"/{name}")
        recorded[name] = {
            "status": response.status_code,
            "retry_after": response.headers.get("retry-after"),
            "body": response.content.decode(),
        }
    return recorded


class OrderedFilter(BasePaginationFilterSchema):
    """Pagination filter with an allow-list and a custom ceiling."""

    orderable_columns: ClassVar[frozenset[str] | None] = frozenset({"name", "created_at"})
    max_page_size: ClassVar[int | None] = 50


class UnboundedFilter(BasePaginationFilterSchema):
    """Pagination filter without a page-size ceiling."""

    max_page_size: ClassVar[int | None] = None


class OrderedCursorFilter(CursorPaginationFilterSchema):
    """Cursor filter with an allow-list and a custom ceiling."""

    orderable_columns: ClassVar[frozenset[str] | None] = frozenset({"created_at", "id"})
    max_limit: ClassVar[int | None] = 100


class ProductSearch(BaseSearchSchema):
    """Search schema with an allow-list of columns."""

    searchable_columns: ClassVar[frozenset[str] | None] = frozenset({"sku", "name"})


SCHEMAS: dict[str, type[Any]] = {
    "pagination": BasePaginationFilterSchema,
    "pagination_ordered": OrderedFilter,
    "pagination_unbounded": UnboundedFilter,
    "compact": CompactPaginationFilterSchema,
    "cursor": CursorPaginationFilterSchema,
    "cursor_ordered": OrderedCursorFilter,
    "sync": SyncFilterSchema,
    "search": BaseSearchSchema,
    "search_columns": ProductSearch,
}

VALIDATE_CASES: list[tuple[str, dict[str, Any]]] = [
    ("pagination", {}),
    ("pagination", {"page": 2, "page_size": 100, "order_by": "name", "ascending": False, "is_active": True}),
    ("pagination", {"page": 0, "page_size": 101}),
    ("pagination", {"page": -1, "page_size": 0}),
    ("pagination", {"order_by": "   "}),
    ("pagination", {"order_by": "  name  "}),
    ("pagination_ordered", {"order_by": "hashed_password"}),
    ("pagination_ordered", {"page": 0, "order_by": "hashed_password"}),
    ("pagination_ordered", {"page_size": 51, "order_by": "name"}),
    ("pagination_unbounded", {"page_size": 10000}),
    ("compact", {"size": 30}),
    ("compact", {"page_size": 31}),
    ("compact", {"size": 101}),
    ("cursor", {}),
    ("cursor", {"limit": 501, "cursor": "  abc  "}),
    ("cursor", {"limit": 0}),
    ("cursor_ordered", {"order_by": "name"}),
    ("cursor_ordered", {"limit": 101}),
    ("sync", {}),
    ("sync", {"limit": 501, "include_deleted": False}),
    ("sync", {"since": "2026-06-12T18:30:00Z", "limit": 0}),
    ("search", {"q": "  notebook  "}),
    ("search", {"q": "   "}),
    ("search", {"q": "x" * 257}),
    ("search", {"q": "ção" * 86}),
    ("search", {"q": "a", "fields": ["anything"]}),
    ("search_columns", {"q": "a", "fields": ["sku", "name"]}),
    ("search_columns", {"q": "a", "fields": ["price"]}),
    ("search_columns", {"q": "", "fields": ["price"]}),
    ("search_columns", {"q": "a", "fields": ["it's"]}),
]


def validate_case(schema: type[Any], data: dict[str, Any]) -> dict[str, Any]:
    """Validate ``data`` against ``schema`` and describe the outcome.

    Args:
        schema (type[Any]): The schema class.
        data (dict[str, Any]): The input, as a client would send it.

    Returns:
        dict[str, Any]: ``{"ok": dump}``, ``{"errors": [...]}`` with the
        Pydantic error items, or ``{"app": {...}}`` for an ``AppException``.
    """
    from pydantic import ValidationError

    try:
        instance = schema.model_validate(data)
    except ValidationError as error:
        return {
            "errors": [
                {key: item[key] for key in ("type", "loc", "msg", "input", "ctx") if key in item}
                for item in error.errors(include_url=False)
            ]
        }
    except AppException as error:
        return {"app": {"status": error.status_code, "code": error.code, "detail": error.detail, "details": error.details}}
    return {"ok": json.loads(instance.model_dump_json()), "to_dict": instance.to_dict()}


DATETIME_CASES: list[str] = [
    "2024-01-01T12:00:00Z",
    "2024-01-01T12:00:00.123Z",
    "2024-01-01T12:00:00.000001+00:00",
    "2024-01-01T09:00:00-03:00",
    "2024-01-01T12:00:00",
    "2024-01-01T12:00:00.5",
    "2024-01-01 12:00:00",
    "2024-01-01T23:30:00+05:30",
]

CURSOR_PAYLOADS: list[dict[str, Any]] = [
    {"id": "123", "value": 1737},
    {"id": "ção", "v": 1.5, "n": None, "ok": True, "list": [1, "é"]},
    {"emoji": "😀", "quote": "a\"b", "slash": "a/b", "tab": "a\tb"},
    {},
]

CURSOR_DECODE_CASES: list[str] = [
    "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ",
    "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ==",
    "e30",
    "WzEsMl0",
    "bm90IGpzb24",
    "!!!",
    "",
]

LINK_CASES: list[dict[str, Any]] = [
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 1},
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 2, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 3, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 0},
    {"base_url": "https://x.io/api/items?tag=x&flag#frag", "page": 2, "page_size": 10, "pages": 3,
     "extra_params": {"tag": "y", "s": "a b/c&d=é"}},
    {"base_url": "/relative?page=9", "page": 2, "page_size": 5, "pages": 4, "page_param": "p", "size_param": "n"},
    {"base_url": "https://x.io/api/items?q=a%20b", "page": 1, "page_size": 10, "pages": 2, "python_bug": True},
]


def record_schemas() -> dict[str, Any]:
    """Record every schema behavior the Rust port must match.

    Returns:
        dict[str, Any]: The fixture document.
    """
    datetimes: list[dict[str, str]] = []
    for value in DATETIME_CASES:
        schema = BaseResponseSchema.model_validate(
            {"id": "00000000-0000-0000-0000-000000000001", "is_active": True, "created_at": value, "updated_at": value}
        )
        datetimes.append({"input": value, "json": schema.model_dump_json()})
    decoded: list[dict[str, Any]] = []
    for cursor in CURSOR_DECODE_CASES:
        try:
            decoded.append({"cursor": cursor, "payload": decode_cursor(cursor)})
        except ValueError as error:
            decoded.append({"cursor": cursor, "error": str(error)})
    links: list[dict[str, Any]] = []
    for case in LINK_CASES:
        arguments: dict[str, Any] = {key: value for key, value in case.items() if key != "python_bug"}
        links.append({**case, "expected": build_pagination_link_header(**arguments)})
    return {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "datetimes": datetimes,
        "cursor_encode": [{"payload": payload, "cursor": encode_cursor(payload)} for payload in CURSOR_PAYLOADS],
        "cursor_decode": decoded,
        "links": links,
        "validate": [
            {"schema": name, "input": data, "result": validate_case(SCHEMAS[name], data)} for name, data in VALIDATE_CASES
        ],
    }


def main() -> None:
    """Write every fixture file."""
    catalog = default_message_catalog()
    fixtures: dict[str, Any] = {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "responses": record_responses(),
        "resolve": [
            {"key": key, "locale": locale, "params": params, "expected": catalog.resolve(key, locale, params)}
            for key, locale, params in RESOLVE_CASES
        ],
        "accept_language": [
            {"header": header, "expected": parse_accept_language(header)} for header in ACCEPT_LANGUAGE_CASES
        ],
        "negotiate": [
            {"header": header, "expected": catalog.negotiate(header)} for header in ACCEPT_LANGUAGE_CASES
        ],
    }
    tests_dir: pathlib.Path = CRATE / "tests" / "fixtures"
    tests_dir.mkdir(parents=True, exist_ok=True)
    recorders: list[tuple[str, Callable[[], Any]]] = [
        ("cache.json", record_cache),
        ("flags.json", record_flags),
        ("sessions.json", record_sessions),
        ("schemas.json", record_schemas),
        ("input.json", record_input),
        ("email.json", record_email),
        ("http.json", record_http),
        ("webhooks.json", record_webhooks),
        ("totp.json", record_totp),
        ("auth.json", record_auth),
        ("auth_flows.json", record_auth_flows),
        ("auth_account.json", record_auth_account),
        ("auth_mfa.json", record_auth_mfa),
        ("auth_oauth.json", record_auth_oauth),
        ("auth_webauthn.json", record_auth_webauthn),
        ("auth_pages.json", record_auth_pages),
        ("auth_introspection.json", record_auth_introspection),
        ("auth_firebase.json", record_auth_firebase),
        ("authz.json", record_authz),
        ("bearer.json", record_bearer),
        ("body_size.json", record_body_size),
        ("cors.json", record_cors),
        ("timing.json", record_timing),
        ("rotation_time.json", record_rotation_time),
        ("guards.json", record_guards),
        ("idempotency.json", record_idempotency),
        ("signed_url.json", record_signed_url),
        ("cookies.json", record_cookies),
        ("rate_limit.json", record_rate_limit),
        ("core.json", record_core),
        ("api.json", record_api),
        ("settings.json", record_settings),
        ("settings_infra.json", record_settings_infra),
        ("settings_auth.json", record_settings_auth),
        ("settings_integ.json", record_settings_integ),
        ("alerts.json", record_alerts),
        ("otel.json", record_otel),
        ("db.json", record_db),
        ("storage.json", record_storage),
        ("storage_s3.json", record_storage_s3),
        ("events.json", record_events),
        ("eventsourcing.json", record_eventsourcing),
        ("storage_tus.json", record_storage_tus),
        ("queue.json", record_queue),
        ("queue_rabbitmq.json", record_queue_rabbitmq),
        ("checks.json", record_checks),
        ("metrics.json", record_metrics),
        ("logs.json", record_logs),
        ("tasks.json", record_tasks),
        ("tasks_broker.json", record_tasks_broker),
        ("text.json", record_text),
        ("reviews.json", record_reviews),
        ("geo.json", record_geo),
        ("geo_grid.json", record_geo_grid),
        ("geo_routing_geocoding.json", record_geo_routing_geocoding),
        ("geo_trip_intent.json", record_geo_trip_intent),
        ("geo_live.json", record_geo_live),
        ("geo_roads.json", record_geo_roads),
        ("geo_traffic.json", record_geo_traffic),
        ("geo_inference.json", record_geo_inference),
        ("geo_places.json", record_geo_places_sync),
        ("app_errors.json", record_app_errors),
        ("artifacts.json", record_artifacts),
        ("wallet.json", record_wallet),
        ("manual_payout.json", record_manual_payout),
        ("spreadsheet.json", record_spreadsheet),
        ("spreadsheet_reader.json", record_spreadsheet_reader),
        ("spreadsheet_google.json", record_spreadsheet_google),
        ("chat.json", record_chat),
        ("chat_router.json", record_chat_router),
        ("repository_writes.json", record_repository_writes),
        ("inbox.json", record_inbox),
        ("repository_reads.json", record_repository_reads),
        ("tenant.json", record_tenant),
        ("explain.json", record_explain),
        ("backup.json", record_backup),
        ("enum_sync.json", record_enum_sync),
        ("quota.json", record_quota),
        ("oidc_verifier.json", record_oidc_verifier),
        ("firebase_revoked.json", record_firebase_revoked),
        ("admin_scope.json", record_admin_scope),
        ("admin_fk.json", record_admin_fk),
        ("admin_inline.json", record_admin_inline),
        ("admin_formset.json", record_admin_formset),
        ("admin_m2m.json", record_admin_m2m),
        ("admin_dates.json", record_admin_dates),
        ("admin_timezone.json", record_admin_timezone),
        ("admin_actions.json", record_admin_actions),
        ("admin_artifact.json", record_admin_artifact),
        ("admin_payout.json", record_admin_payout),
        ("admin_manual_payout_preset.json", record_admin_manual_payout_preset),
        ("admin_choices.json", record_admin_choices),
        ("admin_locks.json", record_admin_locks),
        ("admin_duplicate.json", record_admin_duplicate),
        ("admin_related.json", record_admin_related),
        ("admin_lenses.json", record_admin_lenses),
        ("admin_bulk_edit.json", record_admin_bulk_edit),
        ("admin_passwords.json", record_admin_passwords),
        ("admin_impersonate.json", record_admin_impersonate),
        ("admin_actors.json", record_admin_actors),
        ("admin_audit.json", record_admin_audit),
        ("admin_audit_writes.json", record_admin_audit_writes),
        ("admin_action_schema.json", record_admin_action_schema),
        ("admin_create_handler.json", record_admin_create_handler),
        ("admin_import.json", record_admin_import),
        ("admin_upload.json", record_admin_upload),
        ("admin_metrics.json", record_admin_metrics),
        ("admin_import_xlsx.json", record_admin_import_xlsx),
        ("admin_sql_shell.json", record_admin_sql_shell),
        ("admin_tasks_logs.json", record_admin_tasks_logs),
        ("admin_storage.json", record_admin_storage),
        ("admin_location_map.json", record_admin_location_map),
        ("geo_location.json", record_geo_location),
        ("geo_db.json", record_geo_db),
        ("privacy.json", record_privacy),
        ("rooms.json", record_rooms),
        ("share.json", record_share),
        ("webpush.json", record_webpush),
        ("push.json", record_push),
        ("admin.json", record_admin),
        ("admin_export.json", record_admin_export),
        ("cli.json", record_cli),
        ("sse.json", record_sse),
        ("websockets.json", record_websockets),
        ("revenuecat.json", record_revenuecat),
        ("places_integrations.json", record_places_integrations),
        ("google_drive.json", record_google_drive),
        ("genai.json", record_genai),
        ("apify.json", record_apify),
        ("linkedin.json", record_linkedin),
        ("payment.json", record_payment),
        ("stripe.json", record_stripe),
        ("zap.json", record_zap),
        ("zap_inbox.json", record_zap_inbox),
        ("zap_stream.json", record_zap_stream),
        ("testing_fakes.json", record_testing_fakes),
        ("genai_hosted.json", record_genai_hosted),
    ]
    for name, record in recorders:
        (tests_dir / name).write_text(json.dumps(record(), ensure_ascii=False, indent=2) + "\n")
    (tests_dir / "exceptions.json").write_text(json.dumps(fixtures, ensure_ascii=False, indent=2) + "\n")
    openapi, error_component = record_openapi()
    (tests_dir / "openapi.json").write_text(json.dumps(openapi, ensure_ascii=False, indent=2) + "\n")
    (CRATE / "src" / "openapi" / "error_response_schema.json").write_text(
        json.dumps(error_component, ensure_ascii=False, indent=2) + "\n"
    )
    (CRATE / "src" / "openapi" / "swagger_oauth2_redirect.html").write_text(oauth2_redirect_page())
    write_public_suffix_list()
    write_unicode_tables(CRATE / "src" / "text" / "unicode_tables.json")
    write_geo_data(CRATE)
    write_stripe_events(CRATE)
    (CRATE / "src" / "exceptions" / "builtin_translations.json").write_text(
        json.dumps(_BUILTIN_TRANSLATIONS, ensure_ascii=False, indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
