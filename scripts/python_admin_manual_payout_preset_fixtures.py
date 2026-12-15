"""Record the Python ``manual_payout_admin`` preset for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_manual_payout_preset.json``.

Registers ``MppPayout`` through ``manual_payout_admin`` with an in-memory
upload storage, wallet ledger, ``on_rejected`` hook (failing for correlation
ids ending in ``-boom``), audit timeline and ``America/Sao_Paulo`` display
timezone. Covers list filters and search, forbidden create/delete/deactivate,
PDF upload validation, presigned download, ``validate_edit`` locking receipts
on final rows, ``readonly_fields_for`` locking ``rejection_reason`` on final
rows, both preset bulk actions and per-row rollback on hook failure.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any
from unittest import mock

import bcrypt

import python_admin_fixtures
from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Counter,
    Tables,
    _get,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
    _upload,
)
from python_admin_upload_fixtures import MemoryUploadStorage
from tempest_fastapi_sdk.admin import (
    MARK_PAID_ACTION,
    REJECT_ACTION,
    AdminModel,
    AdminPermissionEnum,
    AdminSite,
    manual_payout_admin,
)
from tempest_fastapi_sdk.db import BaseAuditLogModel, BaseModel
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.wallet import (
    ManualPayoutHooks,
    WalletBalanceMixin,
    WalletLedger,
    make_manual_payout_model,
    make_wallet_entry_model,
)


class MppUser(WalletBalanceMixin, BaseModel):
    """The balance owner for the preset contract scenario."""

    __tablename__ = "mpp_users"


MppEntry = make_wallet_entry_model(
    user_table="mpp_users", tablename="mpp_entries", class_name="MppEntry"
)
MppPayout = make_manual_payout_model(
    user_table="mpp_users", tablename="mpp_payouts", class_name="MppPayout"
)


class MppAudit(BaseAuditLogModel):
    """The audit table read by the preset's detail page."""

    __tablename__ = "mpp_audit"


ANA_WALLET: str = "00000000-0000-0000-0000-000000000aa1"
ANA_ADMIN: str = str(uuid.UUID(int=0xA1))

P1: str = "00000000-0000-0000-0000-000000000a01"
P2: str = "00000000-0000-0000-0000-000000000a02"
P3: str = "00000000-0000-0000-0000-000000000a03"
P4: str = "00000000-0000-0000-0000-000000000a04"
P5: str = "00000000-0000-0000-0000-000000000a05"
P6: str = "00000000-0000-0000-0000-000000000a06"
A1: str = "00000000-0000-0000-0000-00000000ae01"

MPP_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("mpp_users", MppUser, ("id", "wallet_cents")),
    (
        "mpp_entries",
        MppEntry,
        (
            "user_id",
            "kind",
            "amount_cents",
            "balance_after_cents",
            "description",
            "reference_type",
            "reference_id",
        ),
    ),
    (
        "mpp_payouts",
        MppPayout,
        (
            "id",
            "correlation_id",
            "amount_cents",
            "status",
            "receipt_key",
            "completed_at",
            "completed_by",
            "end_to_end_id",
            "rejection_reason",
            "rejected_at",
            "rejected_by",
            "is_active",
        ),
    ),
    ("mpp_audit", MppAudit, ("id", "entity", "entity_id", "action")),
)


def _payout(identity: str, code: str, amount: int, hour: int, **extra: Any) -> dict[str, Any]:
    """Build one seeded withdrawal row of Ana."""
    return {
        "id": identity,
        "user_id": uuid.UUID(ANA_WALLET),
        "amount_cents": amount,
        "pix_key_masked": "mo***om",
        "pix_key_type": "email",
        "correlation_id": code,
        "status": "pending",
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hour, tzinfo=datetime.UTC),
        **extra,
    }


def _mpp_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, Ana's wallet, six withdrawals and one audit entry."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "mpp_users": [
            {
                "id": ANA_WALLET,
                "wallet_cents": 10_000,
                "is_active": True,
                "created_at": datetime.datetime(2025, 12, 30, tzinfo=datetime.UTC),
            }
        ],
        "mpp_entries": [],
        "mpp_payouts": [
            _payout(P1, "saque-1", 5_000, 1),
            _payout(P2, "saque-2", 2_000, 2),
            _payout(P3, "saque-3", 3_000, 3),
            _payout(P4, "saque-4-boom", 4_000, 4, rejection_reason="motivo"),
            _payout(P5, "saque-5", 1_500, 5, rejection_reason="motivo"),
            _payout(P6, "saque-6", 1_000, 6, rejection_reason="duplicado"),
        ],
        "mpp_audit": [
            {
                "id": A1,
                "entity": "MppPayout",
                "entity_id": P1,
                "action": "create",
                "actor": ANA_ADMIN,
                "changes": {"status": [None, "pending"]},
                "context": None,
                "is_active": True,
                "created_at": datetime.datetime(2025, 12, 31, 1, 5, tzinfo=datetime.UTC),
            }
        ],
    }


def _ledger(session: Any) -> WalletLedger:
    """Build Ana's wallet ledger on the panel's session."""
    return WalletLedger(
        balances=BaseRepository(session, model=MppUser),
        entries=BaseRepository(session, model=MppEntry),
    )


async def _on_rejected(_session: Any, row: object) -> None:
    """Fail when the rejected row's correlation id ends in ``-boom``."""
    if str(getattr(row, "correlation_id", "")).endswith("-boom"):
        raise RuntimeError("hook failed")


def _build_mpp_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and ``MppPayout`` via ``manual_payout_admin``."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        manual_payout_admin(
            MppPayout,
            upload_storage=MemoryUploadStorage(),
            ledger_factory=_ledger,
            hooks=ManualPayoutHooks(on_rejected=_on_rejected),
            audit_model=MppAudit,
            display_timezone="America/Sao_Paulo",
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users`` so the sidebar shows only the payout preset."""
    return admin.get_slug() != "admin_users"


PAYOUTS: str = "/admin/m/mpp_payouts"
BULK: str = f"{PAYOUTS}/bulk"
CSRF: list[list[str]] = [["csrf_token", "{csrf}"]]
PDF: str = "%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n"


def _bulk(action: str, *ids: str) -> list[list[str]]:
    """Build a bulk form running ``action`` on ``ids``."""
    return [*CSRF, ["action", action], *[["ids", identity] for identity in ids]]


MP_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{PAYOUTS}/", save={"csrf": "csrf_token"}),
    _get("create_disabled", f"{PAYOUTS}/new"),
    _post("delete_disabled", f"{PAYOUTS}/{P1}/delete", CSRF),
    _post("forged_deactivate", BULK, _bulk("deactivate", P1)),
    _get("edit_pending_form", f"{PAYOUTS}/{P1}/edit"),
    _upload(
        "upload_fake_pdf",
        f"{PAYOUTS}/{P1}/edit",
        CSRF,
        [["receipt_key", "comprovante.pdf", "application/pdf", "not a pdf"]],
    ),
    _upload(
        "upload_png_type",
        f"{PAYOUTS}/{P1}/edit",
        CSRF,
        [["receipt_key", "comprovante.png", "image/png", "not a pdf"]],
    ),
    _upload(
        "upload_pdf_as_text",
        f"{PAYOUTS}/{P1}/edit",
        CSRF,
        [["receipt_key", "comprovante.pdf", "text/plain", PDF]],
    ),
    _post("mark_paid_missing_receipt", BULK, _bulk(f"custom:{MARK_PAID_ACTION}", P1)),
    _get("list_after_missing_receipt", f"{PAYOUTS}/"),
    _upload(
        "upload_valid_pdf",
        f"{PAYOUTS}/{P1}/edit",
        CSRF,
        [["receipt_key", "comprovante.pdf", "application/pdf", PDF]],
    ),
    _upload(
        "upload_pdf_p6",
        f"{PAYOUTS}/{P6}/edit",
        [*CSRF, ["rejection_reason", "duplicado"]],
        [["receipt_key", "c6.pdf", "application/pdf", PDF]],
    ),
    _get("detail_with_receipt_and_audit", f"{PAYOUTS}/{P1}"),
    _get("download_receipt", f"{PAYOUTS}/{P1}/upload/receipt_key"),
    _post("mark_paid_ok", BULK, _bulk(f"custom:{MARK_PAID_ACTION}", P1)),
    _get("list_after_mark_paid", f"{PAYOUTS}/"),
    _post("mark_paid_again", BULK, _bulk(f"custom:{MARK_PAID_ACTION}", P1)),
    _get("list_after_mark_paid_again", f"{PAYOUTS}/"),
    _post("reject_paid_row", BULK, _bulk(f"custom:{REJECT_ACTION}", P1)),
    _get("list_after_reject_paid", f"{PAYOUTS}/"),
    _get("edit_completed_form", f"{PAYOUTS}/{P1}/edit"),
    _upload(
        "upload_on_completed",
        f"{PAYOUTS}/{P1}/edit",
        CSRF,
        [["receipt_key", "outro.pdf", "application/pdf", PDF]],
    ),
    _get("filter_completed", f"{PAYOUTS}/?filter_status=completed"),
    _get("search_correlation", f"{PAYOUTS}/?q=saque-2"),
    _post(
        "type_reason_ok",
        f"{PAYOUTS}/{P2}/edit",
        [*CSRF, ["rejection_reason", "chave Pix de outra pessoa"]],
    ),
    _post("reject_with_reason", BULK, _bulk(f"custom:{REJECT_ACTION}", P2)),
    _get("list_after_reject_ok", f"{PAYOUTS}/"),
    _post("reject_again", BULK, _bulk(f"custom:{REJECT_ACTION}", P2)),
    _get("list_after_reject_again", f"{PAYOUTS}/"),
    _get("edit_rejected_form", f"{PAYOUTS}/{P2}/edit"),
    _post(
        "type_reason_on_rejected",
        f"{PAYOUTS}/{P2}/edit",
        [*CSRF, ["rejection_reason", "outro motivo"]],
    ),
    _post("reject_without_reason", BULK, _bulk(f"custom:{REJECT_ACTION}", P3)),
    _get("list_after_reject_no_reason", f"{PAYOUTS}/"),
    _post("reject_hook_failure", BULK, _bulk(f"custom:{REJECT_ACTION}", P4, P5)),
    _get("list_after_hook_failure", f"{PAYOUTS}/"),
    _post("reject_p6", BULK, _bulk(f"custom:{REJECT_ACTION}", P6)),
    _post("mark_paid_rejected", BULK, _bulk(f"custom:{MARK_PAID_ACTION}", P6)),
    _get("list_after_mark_paid_rejected", f"{PAYOUTS}/"),
]

MP_SCENARIO: dict[str, Any] = {
    "name": "manual_payout_preset",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": MP_STEPS,
}


def record_admin_manual_payout_preset() -> dict[str, Any]:
    """Record the ``manual_payout_admin`` preset scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**MP_SCENARIO, "site": _site_arguments(MP_SCENARIO["site"])}
    counters: list[Counter] = []

    class SharedCounter(Counter):
        """Keep the scenario's counter so upload keys draw from the same stream."""

        def __init__(self) -> None:
            """Start both sequences and remember this counter."""
            super().__init__()
            counters.append(self)

    with (
        mock.patch.object(python_admin_fixtures, "Counter", SharedCounter),
        mock.patch(
            "tempest_fastapi_sdk.admin._router_records.uuid4",
            lambda: counters[-1].uuid(),
        ),
    ):
        result = asyncio.run(
            _run_scenario(
                built,
                hashed,
                tables=MPP_TABLES,
                seed_rows=_mpp_seed,
                build_site=_build_mpp_site,
                policy=_policy,
            )
        )
    result["site"] = MP_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
