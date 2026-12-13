"""Record the Python manual payout for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/manual_payout.json``:

- ``brl`` and ``masks``: ``format_brl`` and ``mask_pix_key``;
- ``constructor``: the ``ValueError`` of a ``ManualPayoutProvider`` with
  no usable address;
- ``renders``: ``ManualPayoutProvider.render`` with and without a link;
- ``steps``: :data:`STEPS`, in order, over SQLite: withdrawals through
  ``WalletService.withdraw`` with a ``ManualPayoutProvider``, and
  ``ManualPayoutService`` transitions. Each step records what it returned
  (or the error), the e-mails sent and the hooks run;
- ``rows`` and ``statement``: the payout table and Ana's ledger at the
  end, and her balance;
- ``columns``: the payout table's columns.

The mailer's answer is the step's ``mailer``: ``ok``, ``delivery``
(``EmailDeliveryException``), ``disabled``
(``IntegrationDisabledException``) or ``boom`` (any other error). A hook
named in ``fail`` raises ``ConflictException``. Rows are named by their
correlation id. Generated ids become ``<id:N>`` and timestamps
``<ts:SHAPE>``; the row's own timestamps are recorded as set or not.
"""

from __future__ import annotations

import asyncio
import json
import re
import uuid
from typing import Any

from sqlalchemy import select, update
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel, ConflictException
from tempest_fastapi_sdk.exceptions import EmailDeliveryException, IntegrationDisabledException
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.integrations.payment.base import PayoutRequest
from tempest_fastapi_sdk.utils.regex import PixKeyType
from tempest_fastapi_sdk.wallet import (
    ManualPayoutHooks,
    ManualPayoutProvider,
    ManualPayoutService,
    WalletBalanceMixin,
    WalletLedger,
    WalletService,
    format_brl,
    make_manual_payout_model,
    make_wallet_entry_model,
    mask_pix_key,
)


class MpUser(WalletBalanceMixin, BaseModel):
    """The balance owner."""

    __tablename__ = "mp_users"


EntryModel = make_wallet_entry_model(user_table="mp_users", tablename="mp_entries", class_name="MpEntry")
PayoutModel = make_manual_payout_model(user_table="mp_users", tablename="mp_payouts", class_name="MpPayout")

ANA: str = "00000000-0000-4000-8000-0000000000a1"
"""The wallet owner."""

GHOST: str = "00000000-0000-4000-8000-0000000000f0"
"""A payout id no row has."""

KNOWN: frozenset[str] = frozenset({ANA, GHOST})
"""Ids the steps choose; every other id is generated and marked."""

UUID_PATTERN: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in its canonical text form."""

TIMESTAMP_PATTERN: re.Pattern[str] = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?")
"""A timestamp as a response body writes it."""

ADMINS: list[str] = ["ops@example.com", "fin@example.com"]
"""Who receives the orders."""

RECORD_URL: str = "https://api.example.com/admin/m/mp_payouts/{id}"
"""The panel link of a row."""

OPENING_CENTS: int = 100_000
"""Ana's balance before the first step."""

STEPS: list[dict[str, Any]] = [
    {"op": "withdraw", "id": "c-1", "amount": 1_000, "mailer": "ok", "records": True},
    {"op": "withdraw", "id": "c-2", "amount": 2_000, "mailer": "delivery", "records": True},
    {"op": "withdraw", "id": "c-3", "amount": 3_000, "mailer": "disabled", "records": False},
    {"op": "withdraw", "id": "c-4", "amount": 4_000, "mailer": "boom", "records": True},
    {"op": "withdraw", "id": "c-5", "amount": 5_000, "mailer": "ok", "records": True, "fail": "on_requested"},
    {"op": "withdraw", "id": "c-6", "amount": 6_000, "mailer": "delivery", "records": True, "fail": "on_canceled"},
    {"op": "withdraw", "id": "c-7", "amount": 7_000, "mailer": "ok", "records": False},
    {"op": "mark_paid", "row": "c-1", "require_receipt": True},
    {"op": "attach", "row": "c-1", "receipt_key": "receipts/c-1.pdf"},
    {"op": "mark_paid", "row": "c-1", "require_receipt": True, "end_to_end_id": "E123", "actor": "admin-1"},
    {"op": "mark_paid", "row": "c-1"},
    {"op": "mark_paid", "row": None},
    {"op": "reject", "row": "c-4", "reason": "   "},
    {"op": "reject", "row": "c-4", "reason": "x" * 513},
    {"op": "reject", "row": None, "reason": "sem chave"},
    {"op": "reject", "row": "c-4", "reason": "sem chave", "fail": "on_rejected"},
    {"op": "reject", "row": "c-4", "reason": "  chave inválida  ", "actor": "admin-2"},
    {"op": "reject", "row": "c-4", "reason": "de novo"},
    {"op": "mark_paid", "row": "c-6", "fail": "on_paid"},
    {"op": "mark_paid", "row": "c-6"},
    {"op": "reject", "row": "c-1", "reason": "tarde demais"},
]
"""The withdrawals and transitions, in order."""

BRL_CASES: list[int] = [0, 5, 99, 100, 123_456, 100_000_000, 1_234_567_890, -1_234, -5]
"""Amounts for ``format_brl``."""

MASK_CASES: list[str] = ["", "abc", "abcdef", "abcdefg", "ana@example.com", "çãõéíúàb", "+5511999998888"]
"""Keys for ``mask_pix_key``."""

CONSTRUCTOR_CASES: list[list[str]] = [[], ["", "a@example.com"], ["   "], ["a@example.com"]]
"""Address lists for ``ManualPayoutProvider``."""

RENDER_CASES: list[dict[str, Any]] = [
    {
        "request": {"amount_cents": 123_456, "pix_key": "ana@example.com", "pix_key_type": "email", "correlation_id": "c-9"},
        "link": None,
    },
    {
        "request": {
            "amount_cents": 50,
            "pix_key": "12345678901",
            "pix_key_type": "cpf",
            "correlation_id": "c-10",
            "comment": "Saque Pix",
            "payee_id": ANA,
        },
        "link": "https://api.example.com/admin/m/mp_payouts/1",
    },
]
"""Requests for ``render``."""


class Marker:
    """Number generated ids by first appearance and reduce timestamps."""

    def __init__(self) -> None:
        """Start with no id seen."""
        self.ids: dict[str, str] = {}

    def mark(self, text: str) -> str:
        """Mark ``text``.

        Args:
            text (str): A dump.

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


class FakeMailer:
    """Record every e-mail; fail as the step asks."""

    def __init__(self, mode: str, sent: list[dict[str, Any]]) -> None:
        """Keep the mode and where to record.

        Args:
            mode (str): ``ok``, ``delivery``, ``disabled`` or ``boom``.
            sent (list[dict[str, Any]]): The step's e-mails.
        """
        self.mode: str = mode
        self.sent: list[dict[str, Any]] = sent

    async def send(self, to: list[str], subject: str, body: str) -> None:
        """Record, then fail or not.

        Raises:
            EmailDeliveryException: In ``delivery`` mode.
            IntegrationDisabledException: In ``disabled`` mode.
            RuntimeError: In ``boom`` mode.
        """
        self.sent.append({"to": list(to), "subject": subject, "body": body})
        if self.mode == "delivery":
            raise EmailDeliveryException()
        if self.mode == "disabled":
            raise IntegrationDisabledException(integration="email")
        if self.mode == "boom":
            raise RuntimeError("smtp went away")


def _hooks(calls: list[list[str]], fail: str | None) -> ManualPayoutHooks:
    """Hooks that record their name and the row's status.

    Args:
        calls (list[list[str]]): The step's hook calls.
        fail (str | None): The hook that raises.

    Returns:
        ManualPayoutHooks: All four hooks.
    """

    def make(name: str) -> Any:
        """One recording hook."""

        async def hook(session: AsyncSession, row: Any, /) -> None:
            """Record, then raise when named."""
            calls.append([name, row.status])
            if name == fail:
                raise ConflictException()

        return hook

    return ManualPayoutHooks(
        on_requested=make("on_requested"),
        on_canceled=make("on_canceled"),
        on_paid=make("on_paid"),
        on_rejected=make("on_rejected"),
    )


def _row(row: Any) -> dict[str, Any]:
    """A payout row, timestamps as set or not.

    Args:
        row (Any): The row.

    Returns:
        dict[str, Any]: Its fields.
    """
    return {
        "id": str(row.id),
        "user_id": str(row.user_id),
        "amount_cents": row.amount_cents,
        "pix_key_masked": row.pix_key_masked,
        "pix_key_type": row.pix_key_type,
        "correlation_id": row.correlation_id,
        "status": row.status,
        "receipt_key": row.receipt_key,
        "completed_at": row.completed_at is not None,
        "completed_by": row.completed_by,
        "end_to_end_id": row.end_to_end_id,
        "rejection_reason": row.rejection_reason,
        "rejected_at": row.rejected_at is not None,
        "rejected_by": row.rejected_by,
    }


async def _row_id(session: AsyncSession, correlation_id: str | None) -> uuid.UUID:
    """The id of the row with ``correlation_id``, or :data:`GHOST`.

    Args:
        session (AsyncSession): A session.
        correlation_id (str | None): The row's correlation id.

    Returns:
        uuid.UUID: The id.
    """
    if correlation_id is None:
        return uuid.UUID(GHOST)
    return (await session.execute(select(PayoutModel.id).where(PayoutModel.correlation_id == correlation_id))).scalar_one()


async def _step(sessions: async_sessionmaker[AsyncSession], step: dict[str, Any]) -> dict[str, Any]:
    """Run one step.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.
        step (dict[str, Any]): The step.

    Returns:
        dict[str, Any]: ``result`` or ``error``, ``emails`` and ``hooks``.
    """
    sent: list[dict[str, Any]] = []
    calls: list[list[str]] = []
    hooks = _hooks(calls, step.get("fail"))
    async with sessions() as session:
        records = BaseRepository(session, model=PayoutModel)
        ledger = WalletLedger(
            balances=BaseRepository(session, model=MpUser),
            entries=BaseRepository(session, model=EntryModel),
        )
        try:
            if step["op"] == "withdraw":
                provider = ManualPayoutProvider(
                    FakeMailer(step["mailer"], sent),
                    admin_emails=ADMINS,
                    records=records if step["records"] else None,
                    record_url=RECORD_URL,
                    hooks=hooks,
                )
                withdrawal = await WalletService(balances=ledger.balances, entries=ledger.entries).withdraw(
                    uuid.UUID(ANA),
                    payout=provider,
                    pix_key="ana@example.com",
                    pix_key_type=PixKeyType.EMAIL,
                    amount_cents=step["amount"],
                    correlation_id=step["id"],
                )
                result: Any = withdrawal.model_dump(mode="json")
            elif step["op"] == "attach":
                await session.execute(
                    update(PayoutModel)
                    .where(PayoutModel.correlation_id == step["row"])
                    .values(receipt_key=step["receipt_key"])
                )
                await session.commit()
                result = None
            else:
                service = ManualPayoutService(records=records, ledger=ledger, hooks=hooks)
                row_id: uuid.UUID = await _row_id(session, step["row"])
                if step["op"] == "mark_paid":
                    row = await service.mark_paid(
                        row_id,
                        step.get("end_to_end_id"),
                        actor=step.get("actor"),
                        require_receipt=step.get("require_receipt", False),
                    )
                else:
                    row = await service.reject(row_id, step["reason"], actor=step.get("actor"))
                result = _row(row)
        except AppException as error:
            return {"error": {"status": error.status_code, "code": error.code}, "emails": sent, "hooks": calls}
        except (ValueError, LookupError) as error:
            return {"error": {"type": type(error).__name__, "message": str(error)}, "emails": sent, "hooks": calls}
    return {"result": result, "emails": sent, "hooks": calls}


async def _setup() -> tuple[Any, async_sessionmaker[AsyncSession]]:
    """Create the tables and Ana's funded wallet.

    Returns:
        tuple[Any, async_sessionmaker[AsyncSession]]: Engine and sessions.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all,
            tables=[MpUser.__table__, EntryModel.__table__, PayoutModel.__table__],
        )
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        session.add(MpUser(id=uuid.UUID(ANA)))
        await session.commit()
        ledger = WalletLedger(
            balances=BaseRepository(session, model=MpUser),
            entries=BaseRepository(session, model=EntryModel),
        )
        await ledger.credit(uuid.UUID(ANA), OPENING_CENTS, kind="SALE", description="Abertura")
    return engine, sessions


async def _final(sessions: async_sessionmaker[AsyncSession]) -> dict[str, Any]:
    """The payout rows, Ana's ledger and balance.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        dict[str, Any]: ``rows``, ``statement`` and ``balance``.
    """
    async with sessions() as session:
        rows = (await session.execute(select(PayoutModel).order_by(PayoutModel.correlation_id))).scalars().all()
        entries = (await session.execute(select(EntryModel).order_by(EntryModel.created_at, EntryModel.balance_after_cents))).scalars().all()
        user = await session.get(MpUser, uuid.UUID(ANA))
        return {
            "rows": [_row(row) for row in rows],
            "statement": [
                [entry.kind, entry.amount_cents, entry.balance_after_cents, entry.description, entry.reference_type, entry.reference_id]
                for entry in entries
            ],
            "balance": user.wallet_cents,
        }


def _pure() -> dict[str, Any]:
    """The functions that touch no database.

    Returns:
        dict[str, Any]: ``brl``, ``masks``, ``constructor`` and ``renders``.
    """
    constructor: list[dict[str, Any]] = []
    for addresses in CONSTRUCTOR_CASES:
        try:
            ManualPayoutProvider(FakeMailer("ok", []), admin_emails=addresses)
            constructor.append({"admin_emails": addresses, "ok": True})
        except ValueError as error:
            constructor.append({"admin_emails": addresses, "error": str(error)})
    provider = ManualPayoutProvider(FakeMailer("ok", []), admin_emails=ADMINS)
    renders: list[dict[str, Any]] = []
    for case in RENDER_CASES:
        subject, body = provider.render(PayoutRequest(**case["request"]), case["link"])
        renders.append({**case, "subject": subject, "body": body})
    return {
        "brl": [[cents, format_brl(cents)] for cents in BRL_CASES],
        "masks": [[key, mask_pix_key(key)] for key in MASK_CASES],
        "constructor": constructor,
        "renders": renders,
    }


def _columns() -> list[dict[str, Any]]:
    """The payout table's columns.

    Returns:
        list[dict[str, Any]]: Name, SQL type, nullability, uniqueness,
        index flag and foreign keys.
    """
    return [
        {
            "name": column.name,
            "type": str(column.type),
            "nullable": column.nullable,
            "unique": bool(column.unique),
            "index": bool(column.index),
            "foreign_keys": sorted(f"{key.target_fullname} ON DELETE {key.ondelete}" for key in column.foreign_keys),
        }
        for column in PayoutModel.__table__.columns
    ]


def record_manual_payout() -> dict[str, Any]:
    """Replay every step and record the pure functions.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    marker = Marker()
    steps: list[dict[str, Any]] = []
    try:
        engine, sessions = loop.run_until_complete(_setup())
        for step in STEPS:
            outcome: dict[str, Any] = loop.run_until_complete(_step(sessions, step))
            steps.append({**step, **outcome})
        final: dict[str, Any] = loop.run_until_complete(_final(sessions))
        loop.run_until_complete(engine.dispose())
    finally:
        loop.close()
    marked: dict[str, Any] = json.loads(marker.mark(json.dumps({"steps": steps, **final}, ensure_ascii=False)))
    return {**_pure(), **marked, "columns": _columns()}


__all__: list[str] = ["record_manual_payout"]
