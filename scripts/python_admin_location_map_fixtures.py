"""Record the Python admin location maps for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_location_map.json``.

Two tables with ``BRLocationMixin``: ``lm_customers`` (registered) and
``lm_stores`` (not registered, so its map asks ``VIEW`` of a throwaway
``AdminModel``). The customers cover a state with several cities, a row
with a state and no IBGE code, a row with a code the municipalities do not
know, and rows with no location. Five maps share one site:

- ``Customers by state``: ``value_label`` and ``city_limit=3``;
- ``Clientes Pró``: a ``where`` filter and an accented title;
- ``Nobody yet``: a filter no row passes, the empty map;
- ``Broken map``: a filter on a missing column, the count fails;
- ``Stores``: the unregistered table, default options.

Scenarios: ``location_map`` (``en``, no policy) and
``location_map_denied`` (``pt-BR``, an ``access_policy`` that hides
``lm_customers``: its maps leave the sidebar and answer ``403``, the
stores map stays).
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from sqlalchemy import String, text
from sqlalchemy.orm import Mapped, mapped_column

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
from tempest_fastapi_sdk import BaseModel
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, BRLocationMap
from tempest_fastapi_sdk.geo import BRLocationMixin, resolve_br_municipality


class LocationCustomer(BRLocationMixin, BaseModel):
    """A customer with a Brazilian city and state."""

    __tablename__ = "lm_customers"

    name: Mapped[str] = mapped_column(String(60))
    plan: Mapped[str] = mapped_column(String(10))


class LocationStore(BRLocationMixin, BaseModel):
    """A store with a Brazilian city and state, never registered."""

    __tablename__ = "lm_stores"

    name: Mapped[str] = mapped_column(String(60))


CUSTOMER_COLUMNS: tuple[str, ...] = (
    "id",
    "name",
    "plan",
    "city",
    "state",
    "city_ibge_code",
    "is_active",
    "created_at",
    "updated_at",
)
STORE_COLUMNS: tuple[str, ...] = (
    "id",
    "name",
    "city",
    "state",
    "city_ibge_code",
    "is_active",
    "created_at",
    "updated_at",
)
LOCATION_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("lm_customers", LocationCustomer, CUSTOMER_COLUMNS),
    ("lm_stores", LocationStore, STORE_COLUMNS),
)

CREATED: datetime.datetime = datetime.datetime(2025, 12, 1, tzinfo=datetime.UTC)
"""When every seeded customer and store was created."""

CUSTOMERS: tuple[tuple[str, str, str | None, str | None], ...] = (
    ("Ana", "pro", "São Paulo", "SP"),
    ("Bruno", "free", "sao paulo", "sp"),
    ("Carla", "pro", "Campinas", "SP"),
    ("Davi", "pro", "Rio de Janeiro", "RJ"),
    ("Eva", "free", "Niterói", "RJ"),
    ("Fábio", "free", "Belo Horizonte", "MG"),
    ("Kátia", "pro", "Manaus", "AM"),
    ("Lia", "pro", "SÃO PAULO", "SP"),
    ("Iris", "pro", None, None),
    ("João", "free", None, None),
)
"""Customers placed through ``resolve_br_municipality``: name, plan, city, state."""

STORES: tuple[tuple[str, str, str], ...] = (
    ("Centro", "Curitiba", "PR"),
    ("Praia", "Florianópolis", "SC"),
    ("Serra", "Curitiba", "PR"),
)
"""Stores placed through ``resolve_br_municipality``: name, city, state."""


def _placed(city: str | None, state: str | None) -> dict[str, Any]:
    """The mixin's columns for a city, resolved against the IBGE."""
    if city is None or state is None:
        return {"city": None, "state": None, "city_ibge_code": None}
    municipality = resolve_br_municipality(city, state)
    return {"city": municipality.name, "state": municipality.uf.value, "city_ibge_code": municipality.ibge_code}


def _location_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users, the customers (two of them by hand) and the stores."""
    customers: list[dict[str, Any]] = [
        {
            "id": str(uuid.UUID(int=0xC00 + index)),
            "name": name,
            "plan": plan,
            **_placed(city, state),
            "is_active": True,
            "created_at": CREATED,
        }
        for index, (name, plan, city, state) in enumerate(CUSTOMERS, start=1)
    ]
    customers.append(
        {
            "id": str(uuid.UUID(int=0xC20)),
            "name": "Gil",
            "plan": "pro",
            "city": None,
            "state": "BA",
            "city_ibge_code": None,
            "is_active": True,
            "created_at": CREATED,
        }
    )
    customers.append(
        {
            "id": str(uuid.UUID(int=0xC21)),
            "name": "Hugo",
            "plan": "free",
            "city": "Recife",
            "state": "PE",
            "city_ibge_code": 9999999,
            "is_active": True,
            "created_at": CREATED,
        }
    )
    stores: list[dict[str, Any]] = [
        {
            "id": str(uuid.UUID(int=0x500 + index)),
            "name": name,
            **_placed(city, state),
            "is_active": True,
            "created_at": CREATED,
        }
        for index, (name, city, state) in enumerate(STORES, start=1)
    ]
    return {"admin_users": _seed(hashed)["admin_users"], "lm_customers": customers, "lm_stores": stores}


def _maps() -> list[BRLocationMap]:
    """The location maps of every scenario."""
    return [
        BRLocationMap("Customers by state", LocationCustomer, value_label="customers", city_limit=3),
        BRLocationMap(
            "Clientes Pró",
            LocationCustomer,
            where=lambda: LocationCustomer.plan == "pro",
            value_label="clientes",
        ),
        BRLocationMap("Nobody yet", LocationCustomer, where=lambda: LocationCustomer.name == "Nobody"),
        BRLocationMap("Broken map", LocationCustomer, where=lambda: text("missing_column = 1")),
        BRLocationMap("Stores", LocationStore),
    ]


def _build_location_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the customers with the maps."""
    site = AdminSite(**scenario["site"], location_maps=_maps())
    site.register(AdminModel(LocationCustomer, list_display=["name", "plan", "state", "city"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide the customers."""
    return admin.get_slug() != "lm_customers"


CUSTOMER: str = f"/admin/m/lm_customers/{uuid.UUID(int=0xC01)}"

LOCATION_STEPS: list[dict[str, Any]] = [
    _get("anonymous", "/admin/maps/customers-by-state"),
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("customers", "/admin/maps/customers-by-state"),
    _get("customers_query", "/admin/maps/customers-by-state?state=SP&city=Campinas&page=2"),
    _get("pro", "/admin/maps/clientes-pro"),
    _get("nobody", "/admin/maps/nobody-yet"),
    _get("broken", "/admin/maps/broken-map"),
    _get("stores", "/admin/maps/stores"),
    _get("unknown", "/admin/maps/nowhere"),
    _get("customer_detail", CUSTOMER),
]

DENIED_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("customers_forbidden", "/admin/maps/customers-by-state"),
    _get("pro_forbidden", "/admin/maps/clientes-pro"),
    _get("stores", "/admin/maps/stores"),
    _get("unknown", "/admin/maps/nowhere"),
]

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "location_map",
        "locale": "en",
        "cookie_secure": False,
        "policy": False,
        "site": {"title": "Contract Admin", "locale": "en", "theme": None},
        "steps": LOCATION_STEPS,
    },
    {
        "name": "location_map_denied",
        "locale": "pt-BR",
        "cookie_secure": False,
        "policy": True,
        "site": {"title": "Painel", "locale": "pt-BR", "theme": None},
        "steps": DENIED_STEPS,
    },
]


def record_admin_location_map() -> dict[str, Any]:
    """Record the location map scenarios."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    results: list[dict[str, Any]] = []
    for scenario in SCENARIOS:
        built = {**scenario, "site": _site_arguments(scenario["site"])}
        result = asyncio.run(
            _run_scenario(
                built,
                hashed,
                tables=LOCATION_TABLES,
                seed_rows=_location_seed,
                build_site=_build_location_site,
                policy=_policy,
            )
        )
        result["site"] = scenario["site"]
        results.append(result)
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": results,
    }
