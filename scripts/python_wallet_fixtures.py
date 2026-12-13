"""Record the Python wallet module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/wallet.json``:

- ``steps``: :data:`STEPS`, in order, over SQLite: requests to
  ``make_wallet_router`` (status and raw body) and ``WalletLedger`` calls
  (the JSON they returned, or the error). The caller is the ``X-User``
  header; ``X-Payout`` picks the fake provider's answer (``reject``,
  ``fail``, or a confirmed transfer); ``X-Pix: none`` is a user without a
  registered key;
- ``claims``: ``claim_once`` twice on one row, then on a missing row;
- ``fees`` and ``splits``: ``openpix_fee_cents`` and ``split_net``, with
  the ``ValueError`` message when refused;
- ``columns``: the ledger table's and the balance mixin's columns.

Marked on both sides: an id the database or the service generated becomes
``<id:N>``, numbered by first appearance, and a timestamp ``<ts:SHAPE>``.
"""

from __future__ import annotations

import asyncio
import re
import uuid
from collections.abc import AsyncIterator
from datetime import datetime, timedelta
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from sqlalchemy import DateTime
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import (
    AppException,
    BaseModel,
    NotFoundException,
    UnauthorizedException,
    register_exception_handlers,
)
from tempest_fastapi_sdk.exceptions import PayoutRejectedException
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.integrations.payment.base import (
    PayoutRequest,
    PayoutResult,
    PayoutStatusEnum,
)
from tempest_fastapi_sdk.wallet import (
    OPENPIX_FEE_TIERS,
    PixDestinationSchema,
    WalletBalanceMixin,
    WalletLedger,
    WalletService,
    claim_once,
    make_wallet_entry_model,
    make_wallet_router,
    openpix_fee_cents,
    split_net,
)


class WlUser(WalletBalanceMixin, BaseModel):
    """The balance owner."""

    __tablename__ = "wl_users"


class WlCharge(BaseModel):
    """A row with a claim column, for ``claim_once``."""

    __tablename__ = "wl_charges"

    credited_at: Mapped[datetime | None] = mapped_column(DateTime(timezone=True), nullable=True)


WalletEntryModel = make_wallet_entry_model(user_table="wl_users", tablename="wl_entries")

ANA: str = "00000000-0000-4000-8000-0000000000a1"
"""The user with a wallet."""

BIA: str = "00000000-0000-4000-8000-0000000000b2"
"""A user id with no wallet row."""

CHARGE: str = "00000000-0000-4000-8000-0000000000c3"
"""The row ``claim_once`` claims."""

KNOWN: frozenset[str] = frozenset({ANA, BIA, CHARGE})
"""Ids the steps choose; every other id is generated and marked."""

UUID_PATTERN: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in its canonical text form."""

TIMESTAMP_PATTERN: re.Pattern[str] = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?")
"""A timestamp as a response body writes it."""

PREFIX: str = "/api/wallet"
"""The router's default prefix."""

AS_ANA: dict[str, str] = {"X-User": ANA}
"""The header of Ana's requests."""

STEPS: list[dict[str, Any]] = [
    {"method": "GET", "path": "/balance"},
    {"call": "credit", "amount": 10_000, "kind": "SALE", "description": "Venda", "reference_type": "order", "reference_id": "o-1"},
    {"call": "credit", "amount": 5_000, "kind": "SALE", "hold_days": 1},
    {"method": "GET", "path": "/balance", "headers": AS_ANA},
    {"method": "GET", "path": "/statement", "headers": AS_ANA},
    {"method": "GET", "path": "/statement?page=x&page_size=1.5", "headers": AS_ANA},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "json": {"amount_cents": 20_000}},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "json": {"amount_cents": 0}},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "json": {"amount_cents": "x"}},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "raw": "not json"},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA},
    {"method": "POST", "path": "/withdraw", "headers": {**AS_ANA, "X-Pix": "none"}, "json": {}},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "json": {}},
    {"method": "POST", "path": "/withdraw", "headers": AS_ANA, "json": {}},
    {"call": "credit", "amount": 3_000, "kind": "TIP"},
    {"method": "POST", "path": "/withdraw", "headers": {**AS_ANA, "X-Payout": "reject"}, "json": {"amount_cents": 1_000}},
    {"method": "POST", "path": "/withdraw", "headers": {**AS_ANA, "X-Payout": "fail"}, "json": {"amount_cents": 1_000}},
    {"method": "GET", "path": "/balance", "headers": AS_ANA},
    {"call": "reverse", "amount": 2_000},
    {"call": "reverse", "amount": 999_999},
    {"call": "debit_available", "amount": 1, "kind": "FEE"},
    {"call": "debit_available", "amount": 999_999, "kind": "FEE"},
    {"call": "credit", "amount": 0, "kind": "SALE"},
    {"call": "credit", "amount": 1, "kind": "SALE", "hold_days": -1},
    {"call": "credit", "amount": 1, "kind": "SALE", "user": BIA},
    {"method": "GET", "path": "/statement?page=1&page_size=3", "headers": AS_ANA},
    {"method": "GET", "path": "/statement?page=4&page_size=3", "headers": AS_ANA},
    {"method": "GET", "path": "/balance", "headers": {"X-User": BIA}},
    {"method": "DELETE", "path": "/balance", "headers": AS_ANA},
]
"""The requests and ledger calls, in order."""

FEE_TOTALS: list[int] = [0, 1, 6_250, 6_251, 10_000, 62_500, 62_501, 1_000_000, -1]
"""Totals for ``openpix_fee_cents``."""

SPLIT_CASES: list[dict[str, Any]] = [
    {"total": 10_000, "platform_bps": 1_000, "gateway": 180, "residual": "producer", "shares": {"affiliate": 3_333}},
    {"total": 10_000, "platform_bps": 0, "gateway": 0, "residual": "driver", "shares": {}},
    {"total": 100, "platform_bps": 5_000, "gateway": 80, "residual": "driver", "shares": {"a": 5_000}},
    {"total": 999, "platform_bps": 333, "gateway": 7, "residual": "z", "shares": {"a": 3_333, "b": 3_333, "c": 3_334}},
    {"total": -1, "platform_bps": 0, "gateway": 0, "residual": "z", "shares": {}},
    {"total": 1, "platform_bps": 0, "gateway": -1, "residual": "z", "shares": {}},
    {"total": 1, "platform_bps": 10_001, "gateway": 0, "residual": "z", "shares": {}},
    {"total": 1, "platform_bps": 0, "gateway": 0, "residual": "z", "shares": {"a": -1}},
    {"total": 1, "platform_bps": 0, "gateway": 0, "residual": "z", "shares": {"a": 6_000, "b": 5_000}},
    {"total": 1, "platform_bps": 0, "gateway": 0, "residual": "a", "shares": {"a": 1}},
]
"""Arguments for ``split_net``."""


class Marker:
    """Number generated ids by first appearance and reduce timestamps."""

    def __init__(self) -> None:
        """Start with no id seen."""
        self.ids: dict[str, str] = {}

    def mark(self, text: str) -> str:
        """Mark ``text``.

        Args:
            text (str): A response body or a JSON dump.

        Returns:
            str: The marked text.
        """

        def replace_id(match: re.Match[str]) -> str:
            """Keep a known id; number a generated one."""
            value: str = match.group(0)
            if value in KNOWN:
                return value
            return self.ids.setdefault(value, f"<id:{len(self.ids) + 1}>")

        marked: str = UUID_PATTERN.sub(replace_id, text)
        return TIMESTAMP_PATTERN.sub(lambda match: "<ts:" + re.sub(r"\d", "9", match.group(0)) + ">", marked)


class FakePayout:
    """A provider whose answer the ``X-Payout`` header picks."""

    provider_name: str = "fake"

    def __init__(self, mode: str | None) -> None:
        """Keep the mode.

        Args:
            mode (str | None): ``reject``, ``fail`` or ``None`` (confirm).
        """
        self.mode: str | None = mode

    async def transfer_to_pix_key(self, request: PayoutRequest, /) -> PayoutResult:
        """Confirm, refuse or fail.

        Args:
            request (PayoutRequest): The transfer.

        Returns:
            PayoutResult: A confirmed transfer.

        Raises:
            PayoutRejectedException: In ``reject`` mode.
            RuntimeError: In ``fail`` mode.
        """
        if self.mode == "reject":
            raise PayoutRejectedException()
        if self.mode == "fail":
            raise RuntimeError("timeout")
        return PayoutResult(
            correlation_id=request.correlation_id,
            status=PayoutStatusEnum.CONFIRMED,
            provider=self.provider_name,
            provider_status="COMPLETED",
        )


def _app(sessions: async_sessionmaker[AsyncSession]) -> FastAPI:
    """Mount the router as a service would.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        FastAPI: The app.
    """

    async def get_session() -> AsyncIterator[AsyncSession]:
        """Yield one session per request."""
        async with sessions() as session:
            yield session

    def current_user_id(x_user: str | None = Header(default=None)) -> uuid.UUID:
        """Read the caller from ``X-User``.

        Raises:
            UnauthorizedException: Without the header.
        """
        if x_user is None:
            raise UnauthorizedException()
        return uuid.UUID(x_user)

    def payout_provider(x_payout: str | None = Header(default=None)) -> FakePayout:
        """Build the fake provider for this request."""
        return FakePayout(x_payout)

    def pix_destination(x_pix: str | None = Header(default=None)) -> PixDestinationSchema:
        """Ana's registered key, or none.

        Raises:
            NotFoundException: With ``X-Pix: none``.
        """
        if x_pix == "none":
            raise NotFoundException(message="No Pix key registered")
        return PixDestinationSchema(pix_key="ana@example.com", pix_key_type="email")

    def service_factory(session: AsyncSession) -> WalletService:
        """Build the request's service."""
        return WalletService(
            balances=BaseRepository(session, model=WlUser),
            entries=BaseRepository(session, model=WalletEntryModel),
        )

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_wallet_router(
            service_factory=service_factory,
            session_factory=get_session,
            current_user_id=current_user_id,
            payout_provider=payout_provider,
            pix_destination=pix_destination,
        )
    )
    return app


async def _call(sessions: async_sessionmaker[AsyncSession], step: dict[str, Any]) -> dict[str, Any]:
    """Run one ledger call.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.
        step (dict[str, Any]): The call.

    Returns:
        dict[str, Any]: ``json`` (the returned value) or ``error``.
    """
    user: uuid.UUID = uuid.UUID(step.get("user", ANA))
    async with sessions() as session:
        ledger = WalletLedger(
            balances=BaseRepository(session, model=WlUser),
            entries=BaseRepository(session, model=WalletEntryModel),
        )
        extra: dict[str, Any] = {
            key: step[key] for key in ("description", "reference_type", "reference_id") if key in step
        }
        try:
            if step["call"] == "credit":
                result: Any = await ledger.credit(
                    user, step["amount"], kind=step["kind"], hold=timedelta(days=step.get("hold_days", 0)), **extra
                )
            elif step["call"] == "debit_available":
                result = await ledger.debit_available(user, step["amount"], kind=step["kind"], **extra)
            else:
                result = await ledger.reverse(user, step["amount"], **extra)
        except AppException as error:
            return {"error": {"status": error.status_code, "code": error.code}}
        except (ValueError, LookupError) as error:
            return {"error": {"type": type(error).__name__, "message": str(error)}}
    return {"json": None if result is None else result.model_dump_json()}


async def _setup() -> tuple[Any, async_sessionmaker[AsyncSession]]:
    """Create the tables and Ana's wallet on a fresh in-memory SQLite.

    Returns:
        tuple[Any, async_sessionmaker[AsyncSession]]: Engine and sessions.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all,
            tables=[WlUser.__table__, WalletEntryModel.__table__, WlCharge.__table__],
        )
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        session.add(WlUser(id=uuid.UUID(ANA)))
        session.add(WlCharge(id=uuid.UUID(CHARGE)))
        await session.commit()
    return engine, sessions


async def _claims(sessions: async_sessionmaker[AsyncSession]) -> list[bool]:
    """Claim the charge twice, then a missing row.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        list[bool]: What each claim answered.
    """
    answers: list[bool] = []
    for row_id in (CHARGE, CHARGE, BIA):
        async with sessions() as session:
            answers.append(await claim_once(session, WlCharge, uuid.UUID(row_id), "credited_at"))
            await session.commit()
    return answers


def _fees() -> list[dict[str, Any]]:
    """``openpix_fee_cents`` of every :data:`FEE_TOTALS`.

    Returns:
        list[dict[str, Any]]: Total and fee, or the error message.
    """
    cases: list[dict[str, Any]] = []
    for total in FEE_TOTALS:
        try:
            cases.append({"total": total, "fee": openpix_fee_cents(total, tiers=OPENPIX_FEE_TIERS)})
        except ValueError as error:
            cases.append({"total": total, "error": str(error)})
    return cases


def _splits() -> list[dict[str, Any]]:
    """``split_net`` of every :data:`SPLIT_CASES`.

    Returns:
        list[dict[str, Any]]: The case and its split, or the error message.
    """
    cases: list[dict[str, Any]] = []
    for case in SPLIT_CASES:
        try:
            split = split_net(
                case["total"],
                platform_bps=case["platform_bps"],
                gateway_fee_cents=case["gateway"],
                residual_recipient=case["residual"],
                shares_bps=case["shares"],
            )
            result: dict[str, Any] = {
                "total_cents": split.total_cents,
                "platform_cents": split.platform_cents,
                "gateway_fee_cents": split.gateway_fee_cents,
                "net_cents": split.net_cents,
                "shares": [[name, cents] for name, cents in split.shares.items()],
            }
            cases.append({**case, "split": result})
        except ValueError as error:
            cases.append({**case, "error": str(error)})
    return cases


def _columns() -> list[dict[str, Any]]:
    """The ledger table's columns and the balance column.

    Returns:
        list[dict[str, Any]]: Table, name, SQL type, nullability, index
        flag, server default and foreign keys.
    """
    columns: list[Any] = [*WalletEntryModel.__table__.columns, WlUser.__table__.c.wallet_cents]
    return [
        {
            "table": column.table.name,
            "name": column.name,
            "type": str(column.type),
            "nullable": column.nullable,
            "index": bool(column.index),
            "server_default": str(column.server_default.arg) if column.server_default is not None else None,
            "foreign_keys": sorted(f"{key.target_fullname} ON DELETE {key.ondelete}" for key in column.foreign_keys),
        }
        for column in columns
    ]


def record_wallet() -> dict[str, Any]:
    """Replay every step and record the pure functions.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    marker = Marker()
    steps: list[dict[str, Any]] = []
    try:
        engine, sessions = loop.run_until_complete(_setup())
        with TestClient(_app(sessions), raise_server_exceptions=False) as client:
            for step in STEPS:
                if "call" in step:
                    result = loop.run_until_complete(_call(sessions, step))
                    if result.get("json") is not None:
                        result["json"] = marker.mark(result["json"])
                    steps.append({**step, **result})
                    continue
                headers: dict[str, str] = dict(step.get("headers", {}))
                kwargs: dict[str, Any] = {"headers": headers}
                if "json" in step:
                    kwargs["json"] = step["json"]
                if "raw" in step:
                    kwargs["content"] = step["raw"]
                    headers["Content-Type"] = "application/json"
                response = client.request(step["method"], PREFIX + step["path"], **kwargs)
                steps.append({**step, "status": response.status_code, "body": marker.mark(response.text)})
        claims = loop.run_until_complete(_claims(sessions))
        loop.run_until_complete(engine.dispose())
    finally:
        loop.close()
    return {
        "steps": steps,
        "claims": claims,
        "fees": _fees(),
        "splits": _splits(),
        "columns": _columns(),
    }


__all__: list[str] = ["record_wallet"]
