"""Record the Python SDK's behavior as fixtures for the Rust contract tests.

Run inside the ``tempest-fastapi-sdk`` environment, so the fixtures come from
the real Python code and not from a reading of it:

    scripts/python_sdk.sh scripts/python_fixtures.py

Writes these files:

- ``crates/tempest-rust-sdk/src/exceptions/builtin_translations.json``: the
  built-in message catalog, embedded by the Rust crate.
- ``crates/tempest-rust-sdk/tests/fixtures/exceptions.json``: for every
  exception case, the status, the headers and the **raw** response body a
  FastAPI app answers, plus catalog resolution cases. The Rust tests compare
  byte for byte.
- ``crates/tempest-rust-sdk/tests/fixtures/schemas.json``: datetime
  serialization, cursors, Link headers, ``to_dict`` and the validation result
  of every pagination and search case.
- ``crates/tempest-rust-sdk/tests/fixtures/db.json``: a set of rows and, for
  every filter dictionary and ``Q`` tree, the rows a repository on SQLite
  returns or the error it raises; then every ``BaseRepository`` operation of
  ``REPOSITORY_CASES`` and the write scenario, with results and errors
  (``scripts/python_db_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/input.json``: how Pydantic
  coerces or rejects every input of ``scripts/python_input_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/openapi.json`` and
  ``crates/tempest-rust-sdk/src/openapi/error_response_schema.json`` (plus
  ``swagger_oauth2_redirect.html``): the
  error responses ``@raises`` documents and the docs pages FastAPI serves.
- ``crates/tempest-rust-sdk/src/auth/webauthn/public_suffix_list.dat``: the
  public suffix list ``fido2`` bundles, embedded by the Rust origin check.
- ``crates/tempest-rust-sdk/tests/fixtures/auth_webauthn.json``: passkey
  ceremonies of a deterministic fake authenticator
  (``scripts/python_auth_webauthn_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/auth_pages.json``: the
  server-side auth pages and the ``AUTH_BACKEND_LINKS`` pages, HTML byte
  for byte (``scripts/python_auth_pages_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/auth_introspection.json``: every
  request to the ``IntrospectionAuth`` dependencies over a fake upstream
  (``scripts/python_auth_introspection_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/auth_firebase.json``: ID tokens
  signed by seeded RSA keys, their JWKS and what the ``FirebaseAuth``
  dependencies answer (``scripts/python_auth_firebase_fixtures.py``).
- ``crates/tempest-rust-sdk/src/email/templates/``: the bundled e-mail and
  page templates (``scripts/python_auth_flows_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/auth.json``: password policy,
  bcrypt and JWT cases (see ``python_auth_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/authz.json``: the permission
  registry and every request to the user, role, permission, ``X-Token``
  and guard dependencies (see ``python_authz_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/bearer.json``: the ``typ``/``amr``
  helpers and every request to the bearer and MFA dependencies (see
  ``python_bearer_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/api.json``: status, SDK headers
  and raw body of every request in ``scripts/python_api_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/body_size.json``: what
  ``BodySizeLimitMiddleware`` answers to declared and streamed bodies.
- ``crates/tempest-rust-sdk/tests/fixtures/cors.json``: what ``apply_cors``
  answers, per configuration, to simple and preflight requests.
- ``crates/tempest-rust-sdk/tests/fixtures/timing.json``: ``@timed`` lines with
  a fixed clock and the access-log ``layers`` summary.
- ``crates/tempest-rust-sdk/tests/fixtures/rotation_time.json``: the files
  ``TimedRotatingFileHandler`` leaves per scenario, under a scripted clock.
- ``crates/tempest-rust-sdk/tests/fixtures/guards.json``: CSRF, honeypot and
  graceful-shutdown answers of ``scripts/python_guards_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/idempotency.json``,
  ``signed_url.json`` and ``cookies.json``: ``IdempotencyMiddleware``
  scenarios, ``sign_path``/``verify_path`` and the signed-URL dependency, and
  ``set_cookie``/``clear_cookie`` (see ``python_idempotency_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/rate_limit.json``: the rate limit
  key functions, ``RateLimitMiddleware`` and ``make_rate_limit_dependency``
  scenarios on a fake clock, and ``AttemptThrottle`` operations (see
  ``python_rate_limit_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/core.json``: redaction, JSON log
  lines, size rotation, client IP and access-log lines of
  ``scripts/python_core_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/http.json`` and ``webhooks.json``:
  ``RetryPolicy``/``async_retry``, the egress check, ``HTTPClient`` and the
  webhook verifier, dependency and sender against a scripted HTTP server
  (see ``python_http_fixtures.py`` and ``python_webhooks_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/sse.json`` and ``websockets.json``:
  SSE frames, streams, broker and ticket router, and WebSocket sessions on a
  scripted clock (see ``python_sse_fixtures.py`` and
  ``python_websockets_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/settings.json``: ``.env`` parsing,
  settings builds and production violations of
  ``scripts/python_settings_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/settings_infra.json``: builds,
  production violations and mappings of the infrastructure mixins
  (``scripts/python_settings_infra_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/settings_auth.json``: builds,
  production violations, e-mail link judgments and OAuth callbacks of
  ``AuthSettings`` / ``OAuthSettings``, from
  ``scripts/python_settings_auth_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/alerts.json``: alert builders, the
  e-mail channel, ``AlertNotifier`` scenarios, the Sentry ``before_send`` and
  ``AlertSettings`` (see ``python_alerts_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/otel.json``: ``setup_tracing``
  (resource, sampler, OTLP target), the request and ``@timed`` spans with an
  in-memory exporter and the ids ``JSONFormatter`` writes (see
  ``python_otel_fixtures.py``; recorded in a child process).
- ``crates/tempest-rust-sdk/tests/fixtures/settings_integ.json``: builds,
  production rules and ``*_kwargs()`` of the integration fragments, VAPID
  subjects and private storage endpoints of
  ``scripts/python_settings_integ_fixtures.py``.
- ``crates/tempest-rust-sdk/tests/fixtures/cache.json``: ``@cached``,
  ``CacheInvalidator`` and the Redis stores against a real, disposable Redis
  (``scripts/python_cache_fixtures.py``). Needs ``TEMPEST_TEST_REDIS_URL``:
  run through ``make fixtures``.
- ``crates/tempest-rust-sdk/tests/fixtures/flags.json``: ``coerce_flag``,
  the flag backends and ``FeatureFlags`` (Redis included) and the
  ``make_flag_dependency`` route guard (``scripts/python_flags_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/auth_account.json``: the
  password and e-mail routes of ``make_auth_router`` replayed request by
  request (``scripts/python_auth_account_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/sessions.json``: the session
  router, middleware and dependencies driven step by step on a scripted
  clock, with the Redis dump after every step
  (``scripts/python_sessions_fixtures.py``). Needs ``TEMPEST_TEST_REDIS_URL``.
- ``crates/tempest-rust-sdk/tests/fixtures/storage.json``: the encrypted file
  format, ``LocalObjectStorageClient`` calls and every request to
  ``make_local_storage_router`` (``scripts/python_storage_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/storage_s3.json``: presigned
  links at a frozen instant, the calls of ``AsyncS3Client`` and
  ``BucketRoutedS3Client`` against the disposable MinIO and its
  downloads (``scripts/python_storage_s3_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/storage_tus.json``: the tus
  header codecs, the tus exceptions and every request to
  ``make_tus_router`` over ``LocalTusStore`` and over ``S3TusStore`` on the
  disposable MinIO, with the stored state after each step
  (``scripts/python_storage_tus_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/queue.json``: the queue topology
  translations, header readers, ack policy, replay routes and the dedup
  stores, Redis included (``scripts/python_queue_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/tasks.json``: TaskIQ labels and
  message bytes, cron matching and next runs, scheduler ticks, stored results,
  retry decisions, phase plans and heartbeat files
  (``scripts/python_tasks_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/tasks_broker.json``: ``TaskQueue``
  over RabbitMQ and Redis Streams (topology, messages, a worker's results and
  dead letters), the scheduler lease and ``run_cancellable``
  (``scripts/python_tasks_broker_fixtures.py``). Needs RabbitMQ and Redis.
- ``crates/tempest-rust-sdk/tests/fixtures/queue_rabbitmq.json``: what
  ``MessageBroker`` publishes, declares, consumes, dead-letters, retries and
  replays on the disposable RabbitMQ, one vhost per scenario
  (``scripts/python_queue_rabbitmq_fixtures.py``). Needs
  ``TEMPEST_TEST_AMQP_URL``: run through ``make fixtures``.
- ``crates/tempest-rust-sdk/tests/fixtures/checks.json``,
  ``metrics.json`` and ``logs.json``: the system checks, the Prometheus
  exposition on scripted clocks and ``make_logs_router`` over a fixed log
  directory (``python_checks_fixtures.py``, ``python_metrics_fixtures.py``,
  ``python_logs_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/text.json`` and
  ``crates/tempest-rust-sdk/src/text/unicode_tables.json``: normalization,
  edit distance and ``FuzzyIndex`` cases, and the Unicode data of the
  pinned Python (``scripts/python_text_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo.json``,
  ``crates/tempest-rust-sdk/src/geo/data/`` and
  ``crates/tempest-rust-sdk/src/locations/br_locations.json``: the offline
  geo math, the municipality lookups, the state map SVG, and the Brazilian
  datasets the Rust port embeds (``scripts/python_geo_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_grid.json``: the decimal
  grid, ``GridCellSchema`` validation and the offline travel estimate
  (``scripts/python_geo_grid_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_routing_geocoding.json``: OSRM
  routing, Nominatim geocoding, geocoding cache (in-memory and Redis) and
  Brazil CEP/address resolution
  (``scripts/python_geo_routing_geocoding_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_trip_intent.json``: the trip
  vocabulary and ``parse_trip_intent`` over hand-written and assembled
  phrases (``scripts/python_geo_trip_intent_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_live.json``: the live position
  store and router over the disposable Redis
  (``scripts/python_geo_live_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_roads.json``: the road graph,
  the OpenStreetMap readers and the map-matcher
  (``scripts/python_geo_roads_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_traffic.json``: the fleet
  traffic, the map-matching quality and their routers
  (``scripts/python_geo_traffic_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_inference.json``: the off-road
  density and the roads inferred from it
  (``scripts/python_geo_inference_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_places.json``: the Overpass
  places backend (``scripts/python_geo_places_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/reviews.json``: every request to
  ``make_reviews_router`` on SQLite and the ``ReviewService`` calls the
  router does not reach (``scripts/python_reviews_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/app_errors.json``: every request
  to ``make_app_error_router`` on SQLite, gated and ungated,
  ``AppErrorService.truncate``, ``app_error_alert`` and the table's columns
  (``scripts/python_app_errors_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/artifacts.json``: the
  ``ArtifactRegistry`` calls on SQLite, ``build_manifest_entries``,
  ``file_digest`` and the mixin's columns
  (``scripts/python_artifacts_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/wallet.json``: requests to
  ``make_wallet_router`` and ``WalletLedger`` calls on SQLite, in order,
  ``claim_once``, the fee and split arithmetic and the tables' columns
  (``scripts/python_wallet_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/manual_payout.json``:
  withdrawals through ``ManualPayoutProvider`` and ``ManualPayoutService``
  transitions on SQLite, in order, the pure functions and the table's
  columns (``scripts/python_manual_payout_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/spreadsheet.json``: workbooks
  written by ``SheetWriter`` and read back with ``openpyxl``, the number
  formats and the theme (``scripts/python_spreadsheet_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/spreadsheet_reader.json``:
  hand-built workbooks read with ``read_xlsx``, ``read_xlsx_sheets`` and
  ``read_xlsx_as``, with the rows or the error of each call
  (``scripts/python_spreadsheet_reader_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/spreadsheet_google.json``:
  Google Sheets links, ``csv.reader`` records and the readers against a
  mock transport (``scripts/python_spreadsheet_google_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/chat.json``: ``ChatService``
  calls on SQLite with their result or error and the SSE events they
  published, plus the five tables' columns and composite indexes
  (``scripts/python_chat_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/chat_router.json``:
  ``make_chat_router`` requests and the stream's frame filters
  (``scripts/python_chat_router_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/repository_writes.json``:
  the repository's signals and batch writes
  (``scripts/python_repository_writes_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/repository_reads.json``:
  ``resolve``, ``exists_excluding``, ``changes_since`` and
  ``full_text_search``, with the PostgreSQL full-text SQL
  (``scripts/python_repository_reads_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/tenant.json``: the
  tenant-scoped repository over two tenants
  (``scripts/python_tenant_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/backup.json``:
  ``DatabaseBackup`` against fake client tools
  (``scripts/python_backup_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/enum_sync.json``: enum
  replacement DDL and ``sync_enum_types`` on the disposable PostgreSQL
  (``scripts/python_enum_sync_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_scope.json``: the admin
  ``row_scope`` (``scripts/python_admin_scope_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_fk.json``: the admin
  foreign-key widgets, autocomplete and target ``row_scope`` checks
  (``scripts/python_admin_fk_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_inline.json``: the admin
  read-only inlines on the detail page
  (``scripts/python_admin_inline_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_formset.json``: the admin
  editable inline formset (``scripts/python_admin_formset_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_m2m.json``: the admin
  many-to-many fields (``scripts/python_admin_m2m_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_dates.json``: the admin
  date-range list filters (``scripts/python_admin_dates_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_timezone.json``: the admin
  ``display_timezone`` (``scripts/python_admin_timezone_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_actions.json``: the admin
  custom actions (``scripts/python_admin_actions_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_artifact.json``: the
  activate-artifact admin action (``scripts/python_admin_artifact_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_payout.json``: the manual
  payout admin actions (``scripts/python_admin_payout_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_manual_payout_preset.json``:
  the ``manual_payout_admin`` preset
  (``scripts/python_admin_manual_payout_preset_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_choices.json``: the admin
  ``choices`` option (``scripts/python_admin_choices_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_locks.json``: the admin
  ``readonly_fields_for`` and ``validate_edit``
  (``scripts/python_admin_locks_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_duplicate.json``: the admin
  ``can_duplicate`` (``scripts/python_admin_duplicate_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_related.json``: the admin
  ``related_counts`` (``scripts/python_admin_related_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_lenses.json``: the admin
  ``lenses`` (``scripts/python_admin_lenses_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_bulk_edit.json``: the admin
  ``bulk_edit_fields`` (``scripts/python_admin_bulk_edit_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_passwords.json``: the admin
  ``password_fields`` (``scripts/python_admin_passwords_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_impersonate.json``: the
  admin ``impersonate`` flow (``scripts/python_admin_impersonate_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_actors.json``: the admin
  ``created_by`` / ``updated_by`` stamps (``scripts/python_admin_actors_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_audit.json``: the admin
  ``audit_model`` timeline and restore form (``scripts/python_admin_audit_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_create_handler.json``: the
  ``create_handler`` flow (``scripts/python_admin_create_handler_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_import.json``: the CSV
  import (``scripts/python_admin_import_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_upload.json``: the
  upload fields (``scripts/python_admin_upload_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_metrics.json``: the admin
  dashboard cards and indicator areas (``scripts/python_admin_metrics_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_import_xlsx.json``: the
  ``.xlsx`` import (``scripts/python_admin_import_xlsx_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_sql_shell.json``: the SQL
  console and its analyser (``scripts/python_admin_sql_shell_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_tasks_logs.json``: the task
  panel and the logs page (``scripts/python_admin_tasks_logs_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_storage.json``: the storage
  browser (``scripts/python_admin_storage_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_location_map.json``: the
  admin location maps (``scripts/python_admin_location_map_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_location.json``: the
  ``BRLocationMixin`` columns and writes, ``BRLocationSchema`` and
  ``br_location_distribution`` on SQLite
  (``scripts/python_geo_location_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/geo_db.json``: ``GeoPointMixin``
  columns and composite index, ``haversine_distance_sql``,
  ``GeoRepositoryMixin`` (``nearby`` and ``paginate_nearby``) and
  ``PostGISRepositoryMixin`` column validation on SQLite
  (``scripts/python_geo_db_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_action_schema.json``: a
  custom action declared with ``schema=``
  (``scripts/python_admin_action_schema_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/admin_audit_writes.json``: the
  audit entries the admin writes (``scripts/python_admin_audit_writes_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/firebase_revoked.json``:
  ``FirebaseAuth(check_revoked=True)`` against a fake Identity Toolkit
  (``scripts/python_firebase_revoked_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/oidc_verifier.json``:
  ``OIDCTokenVerifier`` against a fake realm's JWK Set
  (``scripts/python_oidc_verifier_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/quota.json``: token
  buckets, per-plan quotas and ``RedisQuotaStore``
  (``scripts/python_quota_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/explain.json``:
  ``explain_queries`` plans on SQLite
  (``scripts/python_explain_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/inbox.json``: the webhook
  inbox steps and the integrity-error parser
  (``scripts/python_inbox_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/privacy.json``: ``SubjectGraph``
  export, count and erase on SQLite with the rows left after each erase,
  ``violations`` of broken schemas, and ``SubjectObjectStorage`` over a
  local store (``python_privacy_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/rooms.json``: raw TCP clients
  driving ``serve_game_rooms_tcp`` through scripted scenarios, every frame
  each client got (``scripts/python_rooms_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/share.json``: the share page,
  its schemas and ``make_share_router`` answers
  (``scripts/python_share_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/webpush.json``: VAPID headers,
  ``aes128gcm`` bodies on a pinned ephemeral key and salt, the egress
  checks, ``send``/``send_many`` against an in-process push service and
  ``make_web_push_router`` over ``WebPushSubscriptionService``
  (``scripts/python_webpush_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/push.json``: the unified push
  schemas, ``FCMTransport`` against an in-process Google (token endpoint
  and FCM v1) and ``make_push_router`` over ``DeviceService``
  (``scripts/python_push_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/revenuecat.json``: RevenueCat
  enums, webhook authorization/HMAC verification, payload parsing and PII
  redaction, ``normalize`` across all 21 event types, webhook dependency
  and inbox router scenarios, and ``RevenueCatClient.get_subscriber``
  (``scripts/python_revenuecat_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/places_integrations.json``: the
  Google Places client and the Google Maps scraper client and CSV parser
  (``scripts/python_places_integrations_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/google_drive.json``: the Google
  Drive upload backend against a scripted transport: credentials, signed
  assertions, token cache, every storage and client call with the requests
  it sent, resumable uploads and their retries
  (``scripts/python_google_drive_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/apify.json``: the Apify client,
  the Instagram scraper and the username helpers
  (``scripts/python_apify_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/linkedin.json``: the LinkedIn
  OAuth and posts clients, their schemas and exceptions
  (``scripts/python_linkedin_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/payment.json``: the payment
  vocabularies, the refund exceptions, the charge, refund, card and payout
  schemas, ``PixProviderRouter`` (configuration errors, slices, routed
  calls) and ``confirm_pix_payment``
  (``scripts/python_payment_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/stripe.json``: the Stripe
  constants, events, currency conversions, form encoding, webhook
  signatures and ``StripeClient`` over a scripted transport
  (``scripts/python_stripe_fixtures.py``), and
  ``src/integrations/payment/stripe/events.rs``, generated from
  ``StripeEvent``.
- ``crates/tempest-rust-sdk/tests/fixtures/zap.json``: every ``ZapClient``
  method against a loopback gateway, the request constraints, the webhook
  deliveries and signatures, the status ladder and the WebSocket frames
  (``scripts/python_zap_fixtures.py``).
- ``crates/tempest-rust-sdk/tests/fixtures/zap_inbox.json``: ``ZapInbox`` step
  by step over SQLite and both zap routers
  (``scripts/python_zap_inbox_fixtures.py``).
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
        ("apify.json", record_apify),
        ("linkedin.json", record_linkedin),
        ("payment.json", record_payment),
        ("stripe.json", record_stripe),
        ("zap.json", record_zap),
        ("zap_inbox.json", record_zap_inbox),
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
