"""Record the Python reviews module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/reviews.json``:

- ``requests``: every request of :data:`STEPS` to ``make_reviews_router``
  mounted on a FastAPI app with the SDK exception handlers, over SQLite,
  with its status and raw body;
- ``service``: ``ReviewService`` calls the router does not reach
  (``get_user_rating``, ``list_comments(ascending=False)``) and an
  aggregate over a star value outside ``0..5`` written straight to the
  table;
- ``columns``: the columns of the two concrete tables, in declaration
  order, with type, nullability and index flags.

Marked on both sides: an id the database generated becomes ``<id:N>``,
numbered by first appearance, and a timestamp ``<ts:SHAPE>``, its digits
replaced by ``9`` so the format is still compared. The caller is the
``X-User`` header; without it the dependency raises
``UnauthorizedException``.
"""

from __future__ import annotations

import asyncio
import json
import re
import uuid
from collections.abc import AsyncIterator
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from sqlalchemy import insert
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import BaseModel, UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.reviews import (
    ReviewService,
    make_comment_model,
    make_rating_model,
    make_reviews_router,
)


class RvUser(BaseModel):
    """The user table the author and rater FKs point at."""

    __tablename__ = "rv_users"


CommentModel = make_comment_model(user_table="rv_users", tablename="rv_comments")
RatingModel = make_rating_model(user_table="rv_users", tablename="rv_ratings")

ANA: str = "00000000-0000-4000-8000-0000000000a1"
"""The first caller."""

BIA: str = "00000000-0000-4000-8000-0000000000b2"
"""The second caller."""

PRODUCT: str = "00000000-0000-4000-8000-0000000000c3"
"""The reviewed target."""

OTHER: str = "00000000-0000-4000-8000-0000000000d4"
"""A target nobody reviewed."""

KNOWN: frozenset[str] = frozenset({ANA, BIA, PRODUCT, OTHER})
"""Ids the steps choose; every other id is generated and marked."""

UUID_PATTERN: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in its canonical text form."""

TIMESTAMP_PATTERN: re.Pattern[str] = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?")
"""A timestamp as a response body writes it."""

STEPS: list[dict[str, Any]] = [
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments"},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "json": {"body": "Great"}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA, "json": {"body": "  Great  "}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": BIA, "json": {"body": "Agreed", "parent_id": "<id:1>"}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": BIA, "json": {"body": "Third ç"}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA, "json": {"body": "   "}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA, "json": {}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA, "json": {"body": 5, "parent_id": "nope"}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA, "raw": "not json"},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/comments", "user": ANA},
    {"method": "POST", "path": "/api/reviews/product/not-a-uuid/comments", "user": ANA, "json": {"body": "x"}},
    {"method": "POST", "path": "/api/reviews/product/not-a-uuid/comments", "user": ANA, "json": {}},
    {"method": "POST", "path": "/api/reviews/product/not-a-uuid/comments", "json": {}},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page=2&page_size=2"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page=9"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page=0&page_size=2"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page=x&page_size=1.5"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page_size=+3"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page_size=0"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page_size=-1"},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}/comments?page=-1&page_size=1000"},
    {"method": "GET", "path": f"/api/reviews/post/{PRODUCT}/comments"},
    {"method": "GET", "path": "/api/reviews/product/not-a-uuid/comments?page=x"},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "json": {"stars": 4}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": 4}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": BIA, "json": {"stars": "5"}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": 2.0}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": 6}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": -1}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": 2.5}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {"stars": None}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": {}},
    {"method": "POST", "path": f"/api/reviews/product/{PRODUCT}/rating", "user": ANA, "json": [4]},
    {"method": "GET", "path": f"/api/reviews/product/{PRODUCT}"},
    {"method": "GET", "path": f"/api/reviews/product/{OTHER}"},
    {"method": "GET", "path": "/api/reviews/product/not-a-uuid"},
    {"method": "PUT", "path": f"/api/reviews/product/{PRODUCT}"},
    {"method": "DELETE", "path": f"/api/reviews/product/{PRODUCT}/comments"},
]
"""The requests, in order; ``<id:N>`` in a body is replaced by that id."""


class Marker:
    """Replace generated ids and timestamps with stable markers."""

    def __init__(self) -> None:
        """Start with no id seen."""
        self.ids: dict[str, str] = {}

    def mark(self, text: str) -> str:
        """Mark every generated id and timestamp in ``text``.

        Args:
            text (str): A response body.

        Returns:
            str: The body with markers.
        """

        def replace_id(match: re.Match[str]) -> str:
            value = match.group()
            if value in KNOWN:
                return value
            return self.ids.setdefault(value, f"<id:{len(self.ids) + 1}>")

        marked = UUID_PATTERN.sub(replace_id, text)
        return TIMESTAMP_PATTERN.sub(lambda match: "<ts:" + re.sub(r"\d", "9", match.group()) + ">", marked)


def _resolve(text: str, reverse: dict[str, str]) -> str:
    """Replace every ``<id:N>`` of ``text`` by the id it stands for.

    Args:
        text (str): JSON text.
        reverse (dict[str, str]): Marker to real id.

    Returns:
        str: The text with real ids.
    """
    return re.sub(r"<id:\d+>", lambda match: reverse[match.group()], text)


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

    def service_factory(session: AsyncSession) -> ReviewService:
        """Build the request's service."""
        return ReviewService(
            comments=BaseRepository(session, model=CommentModel),
            ratings=BaseRepository(session, model=RatingModel),
        )

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_reviews_router(
            service_factory=service_factory,
            session_factory=get_session,
            current_user_id=current_user_id,
        )
    )
    return app


def _columns(model: type[Any]) -> list[dict[str, Any]]:
    """Describe the columns of a concrete table.

    Args:
        model (type[Any]): The mapped class.

    Returns:
        list[dict[str, Any]]: Name, SQL type, nullability, index and FK.
    """
    return [
        {
            "name": column.name,
            "type": str(column.type),
            "nullable": column.nullable,
            "index": bool(column.index),
            "foreign_keys": sorted(
                f"{key.target_fullname} ON DELETE {key.ondelete}" for key in column.foreign_keys
            ),
        }
        for column in model.__table__.columns
    ]


async def _setup() -> tuple[Any, async_sessionmaker[AsyncSession]]:
    """Create the tables on a fresh in-memory SQLite.

    Returns:
        tuple[Any, async_sessionmaker[AsyncSession]]: Engine and sessions.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[
            RvUser.__table__, CommentModel.__table__, RatingModel.__table__,
        ])
    return engine, async_sessionmaker(engine, expire_on_commit=False)


async def _service_calls(sessions: async_sessionmaker[AsyncSession], marker: Marker) -> list[dict[str, Any]]:
    """Call what the router does not reach, after the requests ran.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.
        marker (Marker): The id marker the requests used.

    Returns:
        list[dict[str, Any]]: One entry per call, with its marked JSON.
    """
    calls: list[dict[str, Any]] = []
    async with sessions() as session:
        service = ReviewService(
            comments=BaseRepository(session, model=CommentModel),
            ratings=BaseRepository(session, model=RatingModel),
        )
        for name, user in (("rating_of_ana", ANA), ("rating_of_nobody", OTHER)):
            found = await service.get_user_rating("product", uuid.UUID(PRODUCT), uuid.UUID(user))
            calls.append({"call": name, "json": marker.mark(found.model_dump_json() if found else "null")})
        page = await service.list_comments("product", uuid.UUID(PRODUCT), page=1, page_size=2, ascending=False)
        calls.append({"call": "comments_descending", "json": marker.mark(json.dumps(
            {**page, "items": [json.loads(item.model_dump_json()) for item in page["items"]]}, ensure_ascii=False
        ))})
        await session.execute(insert(RatingModel.__table__).values(
            id=uuid.UUID("00000000-0000-4000-8000-00000000ee01"), is_active=True,
            target_type="product", target_id=uuid.UUID(OTHER), user_id=uuid.UUID(ANA), stars=7,
        ))
        await session.execute(insert(RatingModel.__table__).values(
            id=uuid.UUID("00000000-0000-4000-8000-00000000ee02"), is_active=True,
            target_type="product", target_id=uuid.UUID(OTHER), user_id=uuid.UUID(BIA), stars=0,
        ))
        await session.commit()
        aggregate = await service.aggregate("product", uuid.UUID(OTHER))
        calls.append({"call": "aggregate_out_of_range", "json": marker.mark(aggregate.model_dump_json())})
        rated = await service.rate("product", uuid.UUID(OTHER), uuid.UUID(ANA), 3)
        calls.append({"call": "rerate_out_of_range", "json": marker.mark(rated.model_dump_json())})
    return calls


def record_reviews() -> dict[str, Any]:
    """Replay every step and the service calls.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    try:
        engine, sessions = loop.run_until_complete(_setup())
        marker = Marker()
        requests: list[dict[str, Any]] = []
        with TestClient(_app(sessions), raise_server_exceptions=False) as client:
            for step in STEPS:
                headers: dict[str, str] = {"X-User": step["user"]} if "user" in step else {}
                kwargs: dict[str, Any] = {"headers": headers}
                if "json" in step:
                    reverse = {marked: real for real, marked in marker.ids.items()}
                    kwargs["json"] = json.loads(_resolve(json.dumps(step["json"]), reverse))
                if "raw" in step:
                    kwargs["content"] = step["raw"]
                    headers["Content-Type"] = "application/json"
                response = client.request(step["method"], step["path"], **kwargs)
                requests.append({**step, "status": response.status_code, "body": marker.mark(response.text)})
        service = loop.run_until_complete(_service_calls(sessions, marker))
        loop.run_until_complete(engine.dispose())
    finally:
        loop.close()
    return {
        "requests": requests,
        "service": service,
        "columns": {"comment": _columns(CommentModel), "rating": _columns(RatingModel)},
        "rating_constraints": sorted(
            f"{constraint.name}:{','.join(column.name for column in constraint.columns)}"
            for constraint in RatingModel.__table__.constraints
            if constraint.name
        ),
    }
