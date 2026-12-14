"""Record the Python admin metrics for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_metrics.json``.

Three scenarios share one site: business-metric cards on the dashboard
(value, trend, partition and series, plus one card that raises and is
skipped) and five indicator areas (``Rides`` with thresholds and units,
``Accesses per day`` with a period filter, ``Empty``, ``Broken`` whose
service raises and ``Mismatch`` whose method returns another schema).

- ``metrics`` (``en``, ``Pacific/Kiritimati``, no policy): every area, the
  period filter with each refused period, a 35-day series and the unknown
  slug.
- ``metrics_policy`` (``access_policy`` without ``surface_policy``): the
  sidebar hides the areas and the page answers ``403``.
- ``metrics_surface`` (``pt-BR``, a ``surface_policy`` opening
  ``METRICS``): the areas in Portuguese, dates included.

``today_in`` reads the scenario clock, which the harness pins through
``tempest_fastapi_sdk.utils.datetime.datetime``.
"""

from __future__ import annotations

import asyncio
import datetime
from typing import Any
from unittest import mock

import bcrypt
from pydantic import BaseModel as Schema
from pydantic import ConfigDict, Field
from sqlalchemy import func, select
from sqlalchemy.ext.asyncio import AsyncSession

import tempest_fastapi_sdk.utils.datetime as datetime_module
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
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import (
    AdminModel,
    AdminPermissionEnum,
    AdminSite,
    AdminSurfaceEnum,
    DateRangeFilter,
    MetricCard,
    MetricPartition,
    MetricsArea,
    MetricSeries,
    MetricTrend,
    MetricValue,
    Threshold,
)

METRICS_TABLES: Tables = (("admin_users", ContractUser, USER_COLUMNS),)


def _metrics_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed only the users."""
    return {"admin_users": _seed(hashed)["admin_users"]}


async def _users(session: AsyncSession) -> MetricValue:
    """Count the accounts."""
    count = await session.scalar(select(func.count()).select_from(ContractUser))
    return MetricValue(count, unit="accounts")


async def _revenue(_session: AsyncSession) -> MetricTrend:
    """A rising trend with a unit."""
    return MetricTrend(1250.5, 1000.0, unit="BRL")


async def _refunds(_session: AsyncSession) -> MetricTrend:
    """A trend with no baseline."""
    return MetricTrend(3.0, 0.0)


async def _churn(_session: AsyncSession) -> MetricTrend:
    """A falling trend."""
    return MetricTrend(2.0, 4.0)


async def _steady(_session: AsyncSession) -> MetricTrend:
    """A flat trend."""
    return MetricTrend(5.0, 5.0)


async def _plans(_session: AsyncSession) -> MetricPartition:
    """A partition with an empty segment."""
    return MetricPartition([("Free", 3.0), ("Pro", 1.0), ("Team", 0.0)])


async def _broken(_session: AsyncSession) -> MetricValue:
    """A card that raises."""
    raise RuntimeError("card exploded")


async def _signups(_session: AsyncSession) -> MetricSeries:
    """Ten days of signups."""
    first = datetime.date(2025, 12, 24)
    points: list[tuple[str | datetime.date, float]] = [
        (first + datetime.timedelta(days=offset), float((offset * 5) % 7) + 0.5)
        for offset in range(10)
    ]
    return MetricSeries(points, unit="users", show_total=True, show_average=True)


async def _nobody(_session: AsyncSession) -> MetricPartition:
    """A partition with no segment."""
    return MetricPartition([])


async def _status(_session: AsyncSession) -> MetricValue:
    """A preformatted value."""
    return MetricValue("ok")


CARDS: list[MetricCard] = [
    MetricCard("Users", _users, help_text="Every account"),
    MetricCard("Revenue", _revenue),
    MetricCard("Refunds", _refunds),
    MetricCard("Churn", _churn),
    MetricCard("Steady", _steady),
    MetricCard("Plans", _plans),
    MetricCard("Broken", _broken),
    MetricCard("Signups", _signups, help_text="Per day"),
    MetricCard("Nobody", _nobody),
    MetricCard("Status", _status),
]


class RideMetricsSchema(Schema):
    """The ride indicators."""

    model_config = ConfigDict(arbitrary_types_allowed=True)

    created: int = Field(title="Rides created", description="Since launch")
    wait: float = Field(title="Wait")
    trend: MetricTrend = Field(title="Trend")
    rating: float
    label: str = Field(title="Label")
    parts: MetricPartition = Field(title="Parts")
    daily: MetricSeries = Field(title="Daily balance", description="Last three days")


class RideMetricsService:
    """Collects the ride indicators."""

    def __init__(self, session: AsyncSession) -> None:
        """Keep the session."""
        self.session = session

    async def collect(self) -> RideMetricsSchema:
        """Return fixed indicators."""
        return RideMetricsSchema(
            created=120,
            wait=7.5,
            trend=MetricTrend(3.0, 4.0, unit="pts"),
            rating=3.9,
            label="beta",
            parts=MetricPartition([("Car", 2.0), ("Bike", 6.0)]),
            daily=MetricSeries(
                [("Mon", 4.0), ("Tue", -2.0), ("Wed", 1.5)],
                kind="bar",
                unit="BRL",
                show_total=True,
            ),
        )


class AccessMetricsSchema(Schema):
    """The access indicators over a period."""

    model_config = ConfigDict(arbitrary_types_allowed=True)

    accesses: MetricSeries = Field(title="Accesses per day")
    days: int = Field(title="Days")
    weekly: MetricSeries = Field(title="Accesses (bars)")


class AccessMetricsService:
    """Collects the access indicators for a period."""

    def __init__(self, session: AsyncSession) -> None:
        """Keep the session."""
        self.session = session

    def collect(self, *, start: datetime.date, end: datetime.date) -> AccessMetricsSchema:
        """Return one point per day of the period."""
        days = (end - start).days + 1
        points: list[tuple[str | datetime.date, float]] = [
            (start + datetime.timedelta(days=offset), float(((start.day + offset) * 7) % 11))
            for offset in range(days)
        ]
        return AccessMetricsSchema(
            accesses=MetricSeries(points, unit="hits", show_total=True),
            days=days,
            weekly=MetricSeries(points, kind="bar", show_average=True),
        )


class EmptyMetricsSchema(Schema):
    """Indicators with nothing to show."""

    model_config = ConfigDict(arbitrary_types_allowed=True)

    series: MetricSeries = Field(title="Nothing yet")
    total: int = Field(title="Total")
    parts: MetricPartition = Field(title="No parts")


async def _empty_service(_session: AsyncSession) -> Any:
    """An async provider whose method returns empty indicators."""

    class EmptyService:
        """Returns empty indicators."""

        async def collect(self) -> EmptyMetricsSchema:
            """Return the empty schema."""
            return EmptyMetricsSchema(series=MetricSeries([]), total=0, parts=MetricPartition([]))

    return EmptyService()


def _broken_service(_session: AsyncSession) -> Any:
    """A provider that raises."""
    raise RuntimeError("service exploded")


class MismatchService:
    """Returns another schema than the area declares."""

    def __init__(self, session: AsyncSession) -> None:
        """Keep the session."""
        self.session = session

    def collect(self) -> Any:
        """Return the empty schema instead of the ride one."""
        return EmptyMetricsSchema(series=MetricSeries([]), total=0, parts=MetricPartition([]))


def _areas() -> list[MetricsArea]:
    """The indicator areas of every scenario."""
    return [
        MetricsArea(
            "Rides",
            RideMetricsSchema,
            provider=RideMetricsService,
            method="collect",
            thresholds={
                "created": Threshold(green=100, yellow=40),
                "wait": Threshold(green=5, yellow=10, lower_is_better=True),
                "trend": Threshold(green=10, yellow=5),
                "rating": Threshold(green=4.5, yellow=4.0),
                "parts": Threshold(green=1, yellow=0),
            },
            units={"created": "rides", "wait": "min"},
        ),
        MetricsArea(
            "Accesses per day",
            AccessMetricsSchema,
            provider=AccessMetricsService,
            method="collect",
            units={"days": "days"},
            date_range=DateRangeFilter(default_days=7, max_days=40),
        ),
        MetricsArea("Empty", EmptyMetricsSchema, provider=_empty_service, method="collect"),
        MetricsArea("Broken!", RideMetricsSchema, provider=_broken_service, method="collect"),
        MetricsArea("Mismatch", RideMetricsSchema, provider=MismatchService, method="collect"),
    ]


def _build_metrics_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the users with the cards and the areas."""
    site = AdminSite(**scenario["site"], dashboard_cards=CARDS, metrics_areas=_areas())
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


def _surfaces(_principal: Any, surface: AdminSurfaceEnum) -> bool:
    """Open only the metrics areas."""
    return surface is AdminSurfaceEnum.METRICS


ACCESSES: str = "/admin/metrics/accesses-per-day"

METRICS_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("rides", "/admin/metrics/rides"),
    _get("accesses_default", ACCESSES),
    _get("accesses_long", f"{ACCESSES}?start=2025-12-01&end=2026-01-04"),
    _get("accesses_one_day", f"{ACCESSES}?start=2026-01-02&end=2026-01-02"),
    _get("accesses_end_only", f"{ACCESSES}?end=2025-12-31"),
    _get("accesses_start_only", f"{ACCESSES}?start=2025-12-30"),
    _get("accesses_blank", f"{ACCESSES}?start=&end="),
    _get("accesses_padded", f"{ACCESSES}?start=+2025-12-28+&end=20251229"),
    _get("accesses_invalid", f"{ACCESSES}?start=2026-13-01&end=2026-01-01"),
    _get("accesses_reversed", f"{ACCESSES}?start=2026-01-05&end=2026-01-01"),
    _get("accesses_too_long", f"{ACCESSES}?start=2025-01-01&end=2026-01-01"),
    _get("empty", "/admin/metrics/empty"),
    _get("broken", "/admin/metrics/broken"),
    _get("mismatch", "/admin/metrics/mismatch"),
    _get("unknown", "/admin/metrics/nope"),
]

POLICY_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("rides_forbidden", "/admin/metrics/rides"),
    _get("unknown", "/admin/metrics/nope"),
]

SURFACE_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("rides", "/admin/metrics/rides"),
    _get("accesses_default", ACCESSES),
    _get("accesses_reversed", f"{ACCESSES}?start=2026-01-05&end=2026-01-01"),
    _get("accesses_too_long", f"{ACCESSES}?start=2025-01-01&end=2026-01-01"),
    _get("accesses_invalid", f"{ACCESSES}?start=amanha"),
    _get("empty", "/admin/metrics/empty"),
]

SCENARIOS: list[tuple[dict[str, Any], bool]] = [
    (
        {
            "name": "metrics",
            "locale": "en",
            "cookie_secure": False,
            "policy": False,
            "site": {
                "title": "Contract Admin",
                "locale": "en",
                "theme": None,
                "display_timezone": "Pacific/Kiritimati",
            },
            "steps": METRICS_STEPS,
        },
        False,
    ),
    (
        {
            "name": "metrics_policy",
            "locale": "en",
            "cookie_secure": False,
            "policy": True,
            "site": {"title": "Contract Admin", "locale": "en", "theme": None},
            "steps": POLICY_STEPS,
        },
        False,
    ),
    (
        {
            "name": "metrics_surface",
            "locale": "pt-BR",
            "cookie_secure": False,
            "policy": True,
            "site": {"title": "Painel", "locale": "pt-BR", "theme": None},
            "steps": SURFACE_STEPS,
        },
        True,
    ),
]


def _today_in(zone: datetime.tzinfo | None) -> datetime.date:
    """Today in ``zone`` on the scenario clock."""
    return datetime_module.datetime.now(zone or datetime.UTC).date()


def record_admin_metrics() -> dict[str, Any]:
    """Record the metrics scenarios."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    results: list[dict[str, Any]] = []
    with mock.patch("tempest_fastapi_sdk.admin._routes_pages.today_in", _today_in):
        for scenario, surfaces in SCENARIOS:
            built = {**scenario, "site": _site_arguments(scenario["site"])}
            result = asyncio.run(
                _run_scenario(
                    built,
                    hashed,
                    tables=METRICS_TABLES,
                    seed_rows=_metrics_seed,
                    build_site=_build_metrics_site,
                    policy=_policy,
                    router_extra={"surface_policy": _surfaces} if surfaces else None,
                )
            )
            result["site"] = scenario["site"]
            result["surface_policy"] = surfaces
            results.append(result)
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": results,
    }
