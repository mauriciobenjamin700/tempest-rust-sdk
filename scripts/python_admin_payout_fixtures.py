"""Record the Python manual payout admin actions for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_payout.json``.

``ap_payouts`` holds five withdrawals of Ana (``ap_users``): ``c-1``
pending with a receipt, ``c-2`` pending without one, ``c-3`` completed,
``c-4`` pending with a rejection reason and ``c-5`` pending without one.
The admin registers ``make_mark_paid_action`` and ``make_reject_action``;
the steps mark ``c-1``/``c-2``/``c-3`` paid (one moves, two are reported),
mark ``c-1`` again (already final), refuse ``c-4``/``c-5``/``c-3`` (one
refunded, two reported) and refuse ``c-4`` again. The rows compared leave
out the timestamps the service stamps with its own clock.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt

from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Tables,
    _get,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.admin.manual_payout import make_mark_paid_action, make_reject_action
from tempest_fastapi_sdk.db import BaseModel
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.wallet import (
    WalletBalanceMixin,
    WalletLedger,
    make_manual_payout_model,
    make_wallet_entry_model,
)


class ApUser(WalletBalanceMixin, BaseModel):
    """The balance owner."""

    __tablename__ = "ap_users"


ApEntry = make_wallet_entry_model(user_table="ap_users", tablename="ap_entries", class_name="ApEntry")
ApPayout = make_manual_payout_model(user_table="ap_users", tablename="ap_payouts", class_name="ApPayout")

ANA: str = "00000000-0000-0000-0000-0000000009a1"

P1: str = "00000000-0000-0000-0000-000000000901"
P2: str = "00000000-0000-0000-0000-000000000902"
P3: str = "00000000-0000-0000-0000-000000000903"
P4: str = "00000000-0000-0000-0000-000000000904"
P5: str = "00000000-0000-0000-0000-000000000905"

AP_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("ap_users", ApUser, ("id", "wallet_cents")),
    (
        "ap_entries",
        ApEntry,
        ("user_id", "kind", "amount_cents", "balance_after_cents", "description", "reference_type", "reference_id"),
    ),
    (
        "ap_payouts",
        ApPayout,
        (
            "id",
            "correlation_id",
            "amount_cents",
            "status",
            "receipt_key",
            "completed_by",
            "end_to_end_id",
            "rejection_reason",
            "rejected_by",
        ),
    ),
)


def _payout(identity: str, code: str, amount: int, status: str, **extra: Any) -> dict[str, Any]:
    """One withdrawal row of Ana."""
    return {
        "id": identity,
        "user_id": uuid.UUID(ANA),
        "amount_cents": amount,
        "pix_key_masked": "***.456.789-**",
        "pix_key_type": "CPF",
        "correlation_id": code,
        "status": status,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, int(identity[-1]), tzinfo=datetime.UTC),
        **extra,
    }


def _ap_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, Ana's wallet and five withdrawals."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "ap_users": [
            {
                "id": ANA,
                "wallet_cents": 50_000,
                "is_active": True,
                "created_at": datetime.datetime(2025, 12, 30, tzinfo=datetime.UTC),
            }
        ],
        "ap_entries": [],
        "ap_payouts": [
            _payout(P1, "c-1", 1_000, "pending", receipt_key="receipts/c-1.pdf"),
            _payout(P2, "c-2", 2_000, "pending"),
            _payout(P3, "c-3", 3_000, "completed", completed_by="someone"),
            _payout(P4, "c-4", 4_000, "pending", rejection_reason="  Chave inválida  "),
            _payout(P5, "c-5", 5_000, "pending", rejection_reason="   "),
        ],
    }


def _ledger(session: Any) -> WalletLedger:
    """Ana's ledger on the panel's session."""
    return WalletLedger(
        balances=BaseRepository(session, model=ApUser),
        entries=BaseRepository(session, model=ApEntry),
    )


def _build_ap_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the payouts with both actions."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            ApPayout,
            list_display=["correlation_id", "amount_cents", "status"],
            actions=[
                make_mark_paid_action(ApPayout),
                make_reject_action(ApPayout, ledger_factory=_ledger),
            ],
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


PAYOUTS: str = "/admin/m/ap_payouts"
BULK: str = f"{PAYOUTS}/bulk"


def _bulk(action: str, *ids: str) -> list[list[str]]:
    """A bulk form running ``action`` on ``ids``."""
    return [["csrf_token", "{csrf}"], ["action", f"custom:{action}"], *[["ids", identity] for identity in ids]]


AP_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{PAYOUTS}/", save={"csrf": "csrf_token"}),
    _post("mark_three", BULK, _bulk("mark_manual_payout_paid", P1, P2, P3)),
    _post("mark_again", BULK, _bulk("mark_manual_payout_paid", P1)),
    _post("reject_three", BULK, _bulk("reject_manual_payout", P4, P5, P3)),
    _post("reject_again", BULK, _bulk("reject_manual_payout", P4)),
    _get("list_after", f"{PAYOUTS}/"),
]

AP_SCENARIO: dict[str, Any] = {
    "name": "payout",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": AP_STEPS,
}


def record_admin_payout() -> dict[str, Any]:
    """Record the manual payout actions scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**AP_SCENARIO, "site": _site_arguments(AP_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=AP_TABLES,
            seed_rows=_ap_seed,
            build_site=_build_ap_site,
            policy=_policy,
        )
    )
    result["site"] = AP_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
