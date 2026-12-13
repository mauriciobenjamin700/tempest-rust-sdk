"""Record the Python SDK's authorization layer for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/authz.json``:

* ``matches``: for every ``(pattern, permission)`` pair, whether a rule
  registered under ``pattern`` applies to ``permission`` (a registry with
  one always-true rule, asked about a non-admin user and an object).
* ``has_perm``: :meth:`PermissionRegistry.has_perm` over every user, every
  permission and every object of the catalog below, plus a registry with a
  custom superuser predicate and an ``async`` static resolver.
* ``cases``: one request to a real FastAPI app whose routes depend on
  ``make_jwt_user_dependency``, ``make_role_dependency``,
  ``make_permission_dependency``, ``make_permission_checker``,
  ``make_token_dependency`` and the guards of ``auth.guards``, with the
  status, the headers the Rust test compares and the raw body.
* ``x_token``: ``require_x_token`` and the empty-secret refusal.

Tokens expire in 2286, so the real clock never changes the answer and two
runs write the same bytes.
"""

import asyncio
from dataclasses import dataclass, field
from typing import Any

import jwt as pyjwt
from fastapi import Depends, FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    ForbiddenException,
    NotFoundException,
    UnauthorizedException,
    register_exception_handlers,
)
from tempest_fastapi_sdk.api import (
    make_jwt_user_dependency,
    make_permission_dependency,
    make_role_dependency,
    make_token_dependency,
    require_x_token,
)
from tempest_fastapi_sdk.utils import JWTUtils
from tempest_fastapi_sdk.auth.guards import (
    make_flag_guard,
    make_value_guard,
    require_active,
    require_admin,
    require_authenticated,
)
from tempest_fastapi_sdk.authz import PermissionRegistry, make_permission_checker

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""The signing secret of every token."""

X_SECRET: str = "shared-secret"
"""The shared secret of the ``X-Token`` routes."""

FAR: int = 10**10
"""An ``exp`` in 2286."""

RECORDED_HEADERS: tuple[str, ...] = ("content-type", "www-authenticate", "cache-control")
"""Response headers compared by the Rust tests."""


@dataclass
class User:
    """The user every loader and guard sees.

    Attributes:
        id (str): The subject.
        is_active (bool): Whether the account is active.
        is_admin (bool): Whether the user bypasses every check.
        permissions (list[str]): The static permission set.
        is_staff (bool): A flag the SDK does not model.
        plan (str | None): A value column the SDK does not model.
    """

    id: str
    is_active: bool = True
    is_admin: bool = False
    permissions: list[str] = field(default_factory=list)
    is_staff: bool = False
    plan: str | None = None


USERS: dict[str, User] = {
    "1": User("1", is_admin=True, is_staff=True, plan="team"),
    "2": User("2", permissions=["order.create", "order.delete", "report.view"], plan="pro"),
    "3": User("3", is_active=False, plan="free"),
    "4": User("4", is_staff=True),
    "5": User("5", is_active=False, is_admin=True),
}
"""Users by subject. ``"9"`` resolves to nothing; ``"13"`` makes the loader raise."""

ORDERS: dict[str, dict[str, Any]] = {
    "a": {"id": "a", "owner_id": "2", "status": "closed"},
    "b": {"id": "b", "owner_id": "4", "status": "open"},
    "c": {"id": "c", "owner_id": "4", "status": "closed"},
}
"""Orders by id. ``"none"`` resolves to ``None``; any other id is a 404."""


def _token(claims: dict[str, Any]) -> str:
    """Sign ``claims`` plus ``exp`` with :data:`SECRET`.

    Args:
        claims (dict[str, Any]): The claims.

    Returns:
        str: The compact token.
    """
    return pyjwt.encode({"typ": "access", **claims, "exp": FAR}, SECRET, algorithm="HS256")


def _bearer(claims: dict[str, Any]) -> str:
    """Build an ``Authorization`` header value for ``claims``.

    Args:
        claims (dict[str, Any]): The claims.

    Returns:
        str: ``Bearer <token>``.
    """
    return f"Bearer {_token(claims)}"


async def load_user(subject: Any) -> User | None:
    """Resolve a subject to a user, as a service's loader does.

    Args:
        subject (Any): The subject claim.

    Returns:
        User | None: The user, or ``None`` for an unknown subject.

    Raises:
        UnauthorizedException: For subject ``"13"``, with a message of its own.

    Notes:
        A ``None`` subject resolves to the admin: the dependency never calls
        the loader with one, and the case ``claim uid null`` proves it.
    """
    if subject is None:
        return USERS["1"]
    if subject == "13":
        raise UnauthorizedException(message="Conta bloqueada")
    return USERS.get(subject) if isinstance(subject, str) else None


def owner_deletes(user: User, order: dict[str, Any] | None) -> bool:
    """Grant ``order.delete`` to the owner of the order.

    Args:
        user (User): The user.
        order (dict[str, Any] | None): The order, or ``None``.

    Returns:
        bool: Whether the user owns the order.
    """
    return order is not None and order["owner_id"] == user.id


def open_orders(user: User, order: dict[str, Any] | None) -> bool:
    """Grant every ``order.*`` permission on an open order.

    Args:
        user (User): The user.
        order (dict[str, Any] | None): The order, or ``None``.

    Returns:
        bool: Whether the order is open.
    """
    return order is not None and order["status"] == "open"


async def staff_reads_reports(user: User, report: Any) -> bool:
    """Grant ``report.view`` to staff, asynchronously.

    Args:
        user (User): The user.
        report (Any): Ignored.

    Returns:
        bool: Whether the user is staff.
    """
    await asyncio.sleep(0)
    return user.is_staff


def build_registry() -> PermissionRegistry:
    """Build the registry of the ``has_perm`` cases and of the routes.

    Returns:
        PermissionRegistry: Default predicates, three rules.
    """
    registry: PermissionRegistry = PermissionRegistry()
    registry.register("order.delete", owner_deletes)
    registry.register("order.*", open_orders)
    registry.register("report.view", staff_reads_reports)
    return registry


def build_custom_registry() -> PermissionRegistry:
    """Build a registry with a custom superuser and an async resolver.

    Returns:
        PermissionRegistry: Staff are superusers; static permissions come
        from the plan.
    """

    async def plan_permissions(user: User) -> set[str]:
        """Resolve permissions from the plan.

        Args:
            user (User): The user.

        Returns:
            set[str]: ``{"plan.<plan>"}``, empty without a plan.
        """
        await asyncio.sleep(0)
        return {f"plan.{user.plan}"} if user.plan else set()

    registry: PermissionRegistry = PermissionRegistry(
        is_superuser=lambda user: user.is_staff,
        permission_resolver=plan_permissions,
    )
    registry.register("order.delete", owner_deletes)
    return registry


PATTERNS: list[str] = ["*", "order.*", "order.delete", "order", "order.", "ord*", "*.delete", "order.delete.*", ""]
PERMISSIONS: list[str] = ["order.delete", "order.read", "order", "order.", "order.delete.hard", "orders.read", "report.view", ""]
HAS_PERM_USERS: list[str | None] = [None, "1", "2", "3", "4"]
HAS_PERM_PERMISSIONS: list[str] = ["order.delete", "order.read", "order.create", "report.view", "plan.pro", "plan.free", "unknown"]
HAS_PERM_OBJECTS: list[str | None] = [None, "a", "b", "c"]


async def _record_registry() -> dict[str, Any]:
    """Record the pattern matrix and every ``has_perm`` case.

    Returns:
        dict[str, Any]: ``matches``, ``has_perm`` and ``check_permission``.
    """
    matches: list[dict[str, Any]] = []
    for pattern in PATTERNS:
        for permission in PERMISSIONS:
            registry: PermissionRegistry = PermissionRegistry()
            registry.register(pattern, lambda user, obj: True)
            granted: bool = await registry.has_perm(USERS["4"], permission, obj=ORDERS["c"])
            matches.append({"pattern": pattern, "permission": permission, "expected": granted})
    has_perm: list[dict[str, Any]] = []
    for name, registry in (("default", build_registry()), ("custom", build_custom_registry())):
        for user_id in HAS_PERM_USERS:
            for permission in HAS_PERM_PERMISSIONS:
                for order_id in HAS_PERM_OBJECTS:
                    user: User | None = USERS[user_id] if user_id is not None else None
                    order: dict[str, Any] | None = ORDERS[order_id] if order_id is not None else None
                    has_perm.append(
                        {
                            "registry": name,
                            "user": user_id,
                            "permission": permission,
                            "object": order_id,
                            "expected": await registry.has_perm(user, permission, order),
                        }
                    )
    check: list[dict[str, Any]] = []
    registry = build_registry()
    for user_id, permission, message in (
        ("4", "order.create", None),
        ("4", "order.create", "Sem permissão"),
        ("4", "order.create", ""),
        ("2", "order.create", None),
    ):
        try:
            await registry.check_permission(USERS[user_id], permission, message=message)
            outcome: dict[str, Any] = {"ok": True}
        except ForbiddenException as error:
            outcome = {"ok": False, "status": error.status_code, "code": error.code, "detail": error.message}
        check.append({"user": user_id, "permission": permission, "message": message, **outcome})
    return {"matches": matches, "has_perm": has_perm, "check_permission": check}


class UserIsNotAdminError(ForbiddenException):
    """Raised when an admin route sees a regular user."""

    message: str = "Somente administradores"
    code: str = "USER_IS_NOT_ADMIN"


class LoginRequiredError(UnauthorizedException):
    """Raised when a guarded route sees no user."""

    message: str = "Faça login"
    code: str = "LOGIN_REQUIRED"


class UserIsNotStaffError(ForbiddenException):
    """Raised when a staff route sees a regular user."""

    message: str = "Somente equipe"
    code: str = "USER_IS_NOT_STAFF"


class PlanNotAllowedError(ForbiddenException):
    """Raised when the user's plan does not include the feature."""

    message: str = "Plano sem acesso"
    code: str = "PLAN_NOT_ALLOWED"


def build_app() -> FastAPI:
    """Build the app every request case runs against.

    Returns:
        FastAPI: One route per dependency configuration.
    """
    jwt: JWTUtils = JWTUtils(SECRET)
    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    registry: PermissionRegistry = build_registry()
    current_user = make_jwt_user_dependency(jwt, load_user)
    soft_user = make_jwt_user_dependency(jwt, load_user, soft=True)
    claim_user = make_jwt_user_dependency(jwt, load_user, subject_claim="uid", error_message="Faça login")
    cookie_user = make_jwt_user_dependency(jwt, load_user, cookie_name="access_token")

    def user_route(path: str, dependency: Any) -> None:
        """Echo the id of the user a dependency resolved.

        Args:
            path (str): The route.
            dependency (Any): The user dependency.
        """

        async def endpoint(user: User | None = Depends(dependency)) -> dict[str, Any]:
            """Echo the user id.

            Args:
                user (User | None): The resolved user.

            Returns:
                dict[str, Any]: ``{"user": <id or None>}``.
            """
            return {"user": user.id if user is not None else None}

        app.add_api_route(path, endpoint, methods=["GET"])

    user_route("/me", current_user)
    user_route("/me/soft", soft_user)
    user_route("/me/claim", claim_user)
    user_route("/me/cookie", cookie_user)

    def gate_route(path: str, dependency: Any) -> None:
        """Answer ``{"ok": true}`` behind a gate dependency.

        Args:
            path (str): The route.
            dependency (Any): The gate.
        """

        async def endpoint() -> dict[str, Any]:
            """Answer when the gate let the request through.

            Returns:
                dict[str, Any]: ``{"ok": True}``.
            """
            return {"ok": True}

        app.add_api_route(path, endpoint, methods=["GET"], dependencies=[Depends(dependency)])

    gate_route("/roles/any", make_role_dependency(jwt, ["admin", "staff"]))
    gate_route("/roles/all", make_role_dependency(jwt, ["admin", "staff"], require_all=True))
    gate_route(
        "/roles/custom",
        make_role_dependency(
            jwt,
            ["ops"],
            roles_claim="groups",
            unauthorized_message="Sem token",
            forbidden_message="Papel insuficiente",
        ),
    )
    gate_route("/roles/odd", make_role_dependency(jwt, ["1", "True", "None", "['admin']", "1.5", "{'a': 1}"]))
    gate_route("/roles/none", make_role_dependency(jwt, []))
    gate_route("/roles/none-all", make_role_dependency(jwt, [], require_all=True))
    gate_route("/perms", make_permission_dependency(jwt, ["orders:read", "orders:write"]))
    gate_route("/perms/any", make_permission_dependency(jwt, ["orders:read", "orders:write"], require_all=False))
    gate_route("/x-token", make_token_dependency(X_SECRET))
    gate_route(
        "/x-token/custom",
        make_token_dependency(X_SECRET, header_name="X-Api-Key", error_message="Chave inválida"),
    )
    gate_route("/x-token/open", make_token_dependency("", allow_unauthenticated=True))
    gate_route("/x-token/blank", make_token_dependency("  ", allow_unauthenticated=True))

    async def x_token_raises() -> dict[str, Any]:
        """Fail after the gate let the request through.

        Raises:
            NotFoundException: Always.
        """
        raise NotFoundException(message="Sumiu")

    app.add_api_route(
        "/x-token/raises",
        x_token_raises,
        methods=["GET"],
        dependencies=[Depends(make_token_dependency(X_SECRET))],
    )

    def guard_route(path: str, guard: Any) -> None:
        """Run a guard on the soft user and echo the result.

        Args:
            path (str): The route.
            guard (Any): A guard taking ``User | None``.
        """

        async def endpoint(user: User | None = Depends(soft_user)) -> dict[str, Any]:
            """Run the guard and echo the user it returned.

            Args:
                user (User | None): The soft user.

            Returns:
                dict[str, Any]: ``{"user": <id>}``.
            """
            return {"user": guard(user).id}

        app.add_api_route(path, endpoint, methods=["GET"])

    guard_route("/guards/authenticated", require_authenticated)
    guard_route(
        "/guards/authenticated-custom",
        lambda user: require_authenticated(user, exception=LoginRequiredError),
    )
    guard_route("/guards/active", require_active)
    guard_route("/guards/admin", require_admin)
    guard_route(
        "/guards/admin-custom",
        lambda user: require_admin(user, exception=UserIsNotAdminError, unauthenticated=LoginRequiredError),
    )
    guard_route(
        "/guards/active-custom",
        lambda user: require_active(user, exception=UserIsNotAdminError),
    )
    guard_route("/guards/staff", make_flag_guard("is_staff", exception=UserIsNotStaffError))
    guard_route(
        "/guards/staff-custom",
        make_flag_guard("is_staff", exception=UserIsNotStaffError, unauthenticated=LoginRequiredError),
    )
    guard_route("/guards/plan", make_value_guard("plan", {"pro", "team"}, exception=PlanNotAllowedError))

    async def get_order(order_id: str) -> dict[str, Any] | None:
        """Load the order of the path.

        Args:
            order_id (str): The path parameter.

        Returns:
            dict[str, Any] | None: The order; ``None`` for id ``"none"``.

        Raises:
            NotFoundException: For an unknown id.
        """
        if order_id == "none":
            return None
        if order_id not in ORDERS:
            raise NotFoundException(message="Order not found")
        return ORDERS[order_id]

    def checker_route(path: str, checker: Any) -> None:
        """Answer ``{"ok": true}`` behind a permission checker.

        Args:
            path (str): The route.
            checker (Any): The dependency of ``make_permission_checker``.
        """

        async def endpoint() -> dict[str, Any]:
            """Answer when the gate let the request through.

            Returns:
                dict[str, Any]: ``{"ok": True}``.
            """
            return {"ok": True}

        app.add_api_route(path, endpoint, methods=["DELETE"], dependencies=[Depends(checker)])

    checker_route(
        "/orders/{order_id}",
        make_permission_checker("order.delete", get_user=current_user, get_object=get_order, registry=registry),
    )
    checker_route(
        "/orders/{order_id}/read",
        make_permission_checker("order.read", get_user=current_user, get_object=get_order, registry=registry),
    )
    checker_route(
        "/orders",
        make_permission_checker(
            "order.create", get_user=current_user, registry=registry, forbidden_message="Não pode criar"
        ),
    )
    checker_route(
        "/soft-orders/{order_id}",
        make_permission_checker("order.delete", get_user=soft_user, get_object=get_order, registry=registry),
    )
    return app


ADMIN: dict[str, Any] = {"sub": "1"}
MEMBER: dict[str, Any] = {"sub": "2"}
INACTIVE: dict[str, Any] = {"sub": "3"}
STAFF: dict[str, Any] = {"sub": "4"}
INACTIVE_ADMIN: dict[str, Any] = {"sub": "5"}
UNKNOWN: dict[str, Any] = {"sub": "9"}
BLOCKED: dict[str, Any] = {"sub": "13"}

ROLE_CLAIMS: list[tuple[str, Any]] = [
    ("no roles claim", None),
    ("admin", ["admin"]),
    ("staff", ["staff"]),
    ("admin and staff", ["admin", "staff"]),
    ("other", ["guest"]),
    ("empty list", []),
    ("text", "admin"),
    ("text with both", "admin staff"),
    ("number", 7),
    ("null", "null"),
    ("object keys", {"admin": True, "staff": False}),
    ("numbers in list", [1, "staff"]),
    ("booleans in list", [True, "admin"]),
    ("nested list", [["admin"], "staff"]),
    ("null in list", [None, "admin"]),
]
"""Values of the roles claim; ``None`` leaves it out, ``"null"`` sends JSON null."""


def _roles_claims(value: Any, claim: str = "roles") -> dict[str, Any]:
    """Build the claims of a role case.

    Args:
        value (Any): The claim value (see :data:`ROLE_CLAIMS`).
        claim (str): The claim name.

    Returns:
        dict[str, Any]: The claims.
    """
    if value is None:
        return {"sub": "2"}
    return {"sub": "2", claim: None if value == "null" else value}


def build_cases() -> list[dict[str, Any]]:
    """List every request case.

    Returns:
        list[dict[str, Any]]: Name, method, path and request headers.
    """
    cases: list[dict[str, Any]] = [
        {"name": "user missing", "path": "/me"},
        {"name": "user admin", "path": "/me", "authorization": _bearer(ADMIN)},
        {"name": "user member", "path": "/me", "authorization": _bearer(MEMBER)},
        {"name": "user unknown subject", "path": "/me", "authorization": _bearer(UNKNOWN)},
        {"name": "user loader raises", "path": "/me", "authorization": _bearer(BLOCKED)},
        {"name": "user without sub", "path": "/me", "authorization": _bearer({})},
        {"name": "user null sub", "path": "/me", "authorization": _bearer({"sub": None})},
        {"name": "user empty sub", "path": "/me", "authorization": _bearer({"sub": ""})},
        {"name": "user garbage", "path": "/me", "authorization": "Bearer garbage"},
        {"name": "user refresh", "path": "/me", "authorization": _bearer({"sub": "1", "typ": "refresh"})},
        {"name": "user wrong scheme", "path": "/me", "authorization": "Basic abc"},
        {"name": "user cookie ignored", "path": "/me", "cookie": f"access_token={_token(ADMIN)}"},
        {"name": "soft missing", "path": "/me/soft"},
        {"name": "soft member", "path": "/me/soft", "authorization": _bearer(MEMBER)},
        {"name": "soft unknown", "path": "/me/soft", "authorization": _bearer(UNKNOWN)},
        {"name": "soft without sub", "path": "/me/soft", "authorization": _bearer({})},
        {"name": "soft garbage", "path": "/me/soft", "authorization": "Bearer garbage"},
        {"name": "soft loader raises", "path": "/me/soft", "authorization": _bearer(BLOCKED)},
        {"name": "claim uid", "path": "/me/claim", "authorization": _bearer({"sub": "9", "uid": "2"})},
        {"name": "claim uid number", "path": "/me/claim", "authorization": _bearer({"sub": "2", "uid": 2})},
        {"name": "claim missing", "path": "/me/claim", "authorization": _bearer(MEMBER)},
        {"name": "claim uid null", "path": "/me/claim", "authorization": _bearer({"sub": "2", "uid": None})},
        {"name": "claim no token", "path": "/me/claim"},
        {"name": "claim unknown", "path": "/me/claim", "authorization": _bearer({"uid": "9"})},
        {"name": "cookie user", "path": "/me/cookie", "cookie": f"access_token={_token(STAFF)}"},
        {"name": "cookie header wins", "path": "/me/cookie", "authorization": _bearer(ADMIN), "cookie": f"access_token={_token(STAFF)}"},
    ]
    for route in ("/roles/any", "/roles/all", "/roles/none", "/roles/none-all", "/perms", "/perms/any"):
        claim: str = "permissions" if route.startswith("/perms") else "roles"
        values: list[tuple[str, Any]] = (
            [
                ("no permissions claim", None),
                ("read", ["orders:read"]),
                ("read and write", ["orders:read", "orders:write"]),
                ("write and more", ["orders:write", "orders:read", "users:delete"]),
                ("text", "orders:read"),
                ("empty", []),
            ]
            if claim == "permissions"
            else ROLE_CLAIMS
        )
        for label, value in values:
            cases.append(
                {"name": f"{route} {label}", "path": route, "authorization": _bearer(_roles_claims(value, claim))}
            )
        cases.append({"name": f"{route} missing", "path": route})
    cases += [
        {"name": "/roles/odd int", "path": "/roles/odd", "authorization": _bearer({"roles": [1]})},
        {"name": "/roles/odd float", "path": "/roles/odd", "authorization": _bearer({"roles": [1.5]})},
        {"name": "/roles/odd float integral", "path": "/roles/odd", "authorization": _bearer({"roles": [1.0]})},
        {"name": "/roles/odd true", "path": "/roles/odd", "authorization": _bearer({"roles": [True]})},
        {"name": "/roles/odd null", "path": "/roles/odd", "authorization": _bearer({"roles": [None]})},
        {"name": "/roles/odd list", "path": "/roles/odd", "authorization": _bearer({"roles": [["admin"]]})},
        {"name": "/roles/odd object", "path": "/roles/odd", "authorization": _bearer({"roles": [{"a": 1}]})},
        {"name": "/roles/odd text", "path": "/roles/odd", "authorization": _bearer({"roles": ["1"]})},
        {"name": "/roles/odd bare int", "path": "/roles/odd", "authorization": _bearer({"roles": 1})},
        {"name": "/roles/any refresh", "path": "/roles/any", "authorization": _bearer({"roles": ["admin"], "typ": "refresh"})},
        {"name": "/roles/any garbage", "path": "/roles/any", "authorization": "Bearer garbage"},
        {"name": "/roles/custom groups", "path": "/roles/custom", "authorization": _bearer({"groups": ["ops"]})},
        {"name": "/roles/custom roles ignored", "path": "/roles/custom", "authorization": _bearer({"roles": ["ops"]})},
        {"name": "/roles/custom missing", "path": "/roles/custom"},
        {"name": "/roles/custom refresh", "path": "/roles/custom", "authorization": _bearer({"groups": ["ops"], "typ": "refresh"})},
        {"name": "/roles/custom cookie ignored", "path": "/roles/custom", "cookie": f"access_token={_token({'groups': ['ops']})}"},
    ]
    for path, header in (("/x-token", "X-Token"), ("/x-token/custom", "X-Api-Key")):
        cases += [
            {"name": f"{path} missing", "path": path},
            {"name": f"{path} right", "path": path, "request_headers": {header: X_SECRET}},
            {"name": f"{path} wrong", "path": path, "request_headers": {header: "nope"}},
            {"name": f"{path} prefix", "path": path, "request_headers": {header: X_SECRET[:-1]}},
            {"name": f"{path} longer", "path": path, "request_headers": {header: X_SECRET + "x"}},
            {"name": f"{path} empty", "path": path, "request_headers": {header: ""}},
            {"name": f"{path} lowercase name", "path": path, "request_headers": {header.lower(): X_SECRET}},
            {"name": f"{path} padded", "path": path, "request_headers": {header: f"  {X_SECRET}  "}},
        ]
    cases += [
        {"name": "/x-token other header", "path": "/x-token", "request_headers": {"X-Api-Key": X_SECRET}},
        {"name": "/x-token/custom default header", "path": "/x-token/custom", "request_headers": {"X-Token": X_SECRET}},
        {"name": "/x-token repeated, first wins", "path": "/x-token", "header_list": [["X-Token", X_SECRET], ["X-Token", "nope"]]},
        {"name": "/x-token repeated, first loses", "path": "/x-token", "header_list": [["X-Token", "nope"], ["X-Token", X_SECRET]]},
        {"name": "/x-token non-ascii", "path": "/x-token", "header_list": [["X-Token", "caf\u00e9"]]},
        {"name": "/x-token/open missing", "path": "/x-token/open"},
        {"name": "/x-token/open anything", "path": "/x-token/open", "request_headers": {"X-Token": "anything"}},
        {"name": "/x-token/blank missing", "path": "/x-token/blank"},
        {"name": "/x-token/blank right", "path": "/x-token/blank", "request_headers": {"X-Token": "  "}},
        {"name": "/x-token/raises right", "path": "/x-token/raises", "request_headers": {"X-Token": X_SECRET}},
        {"name": "/x-token/raises wrong", "path": "/x-token/raises", "request_headers": {"X-Token": "nope"}},
    ]
    guard_users: list[tuple[str, dict[str, Any] | None]] = [
        ("anonymous", None),
        ("admin", ADMIN),
        ("member", MEMBER),
        ("inactive", INACTIVE),
        ("staff", STAFF),
        ("inactive admin", INACTIVE_ADMIN),
        ("unknown", UNKNOWN),
    ]
    for guard in (
        "authenticated",
        "authenticated-custom",
        "active",
        "admin",
        "admin-custom",
        "active-custom",
        "staff",
        "staff-custom",
        "plan",
    ):
        for label, claims in guard_users:
            case: dict[str, Any] = {"name": f"guard {guard} {label}", "path": f"/guards/{guard}"}
            if claims is not None:
                case["authorization"] = _bearer(claims)
            cases.append(case)
    checker_users: list[tuple[str, dict[str, Any] | None]] = [
        ("anonymous", None),
        ("admin", ADMIN),
        ("member", MEMBER),
        ("staff", STAFF),
        ("unknown", UNKNOWN),
    ]
    for path in (
        "/orders/a",
        "/orders/b",
        "/orders/c",
        "/orders/none",
        "/orders/zzz",
        "/orders/a/read",
        "/orders/b/read",
        "/orders/none/read",
        "/orders",
        "/soft-orders/a",
        "/soft-orders/zzz",
    ):
        for label, claims in checker_users:
            case = {"name": f"checker {path} {label}", "method": "DELETE", "path": path}
            if claims is not None:
                case["authorization"] = _bearer(claims)
            cases.append(case)
    return cases


def _send(client: TestClient, case: dict[str, Any]) -> dict[str, Any]:
    """Send one case and record the answer.

    Args:
        client (TestClient): Client of the app.
        case (dict[str, Any]): An entry of :func:`build_cases`.

    Returns:
        dict[str, Any]: The case with ``status``, ``headers`` and ``body``.
    """
    headers: list[tuple[str, bytes]] = [
        (name, value.encode("latin-1")) for name, value in case.get("request_headers", {}).items()
    ]
    headers += [(name, value.encode("latin-1")) for name, value in case.get("header_list", [])]
    if "authorization" in case:
        headers.append(("Authorization", case["authorization"].encode("latin-1")))
    if "cookie" in case:
        headers.append(("Cookie", case["cookie"].encode("latin-1")))
    response = client.request(case.get("method", "GET"), case["path"], headers=headers)
    return {
        **case,
        "status": response.status_code,
        "headers": {name: response.headers.get(name) for name in RECORDED_HEADERS},
        "body": response.content.decode(),
    }


async def _record_x_token() -> list[dict[str, Any]]:
    """Record ``require_x_token`` and the empty-secret refusal.

    Returns:
        list[dict[str, Any]]: One entry per call.
    """
    calls: list[dict[str, Any]] = []
    for secret, token, allow, message in (
        (X_SECRET, X_SECRET, False, None),
        (X_SECRET, "nope", False, None),
        (X_SECRET, "nope", False, "Chave inválida"),
        (X_SECRET, "", False, None),
        ("", "anything", True, None),
        ("", "anything", False, None),
        ("   ", "anything", False, None),
        ("  ", "  ", True, None),
        ("  ", "x", True, None),
    ):
        kwargs: dict[str, Any] = {"allow_unauthenticated": allow}
        if message is not None:
            kwargs["error_message"] = message
        entry: dict[str, Any] = {"secret": secret, "token": token, "allow_unauthenticated": allow, "error_message": message}
        try:
            await require_x_token(secret, token, **kwargs)
            entry["outcome"] = {"ok": True}
        except UnauthorizedException as error:
            entry["outcome"] = {"unauthorized": error.message}
        except ValueError as error:
            entry["outcome"] = {"value_error": str(error)}
        calls.append(entry)
    for secret, allow in (("", False), ("  \t", False), ("", True)):
        try:
            make_token_dependency(secret, allow_unauthenticated=allow)
            calls.append({"factory": True, "secret": secret, "allow_unauthenticated": allow, "outcome": {"ok": True}})
        except ValueError as error:
            calls.append(
                {"factory": True, "secret": secret, "allow_unauthenticated": allow, "outcome": {"value_error": str(error)}}
            )
    return calls


def record_authz() -> dict[str, Any]:
    """Record the registry, every request case and ``require_x_token``.

    Returns:
        dict[str, Any]: The fixture.
    """
    registry: dict[str, Any] = asyncio.run(_record_registry())
    client: TestClient = TestClient(build_app(), raise_server_exceptions=False)
    return {
        "secret": SECRET,
        "x_secret": X_SECRET,
        "users": {key: vars(user) for key, user in USERS.items()},
        "orders": ORDERS,
        **registry,
        "cases": [_send(client, case) for case in build_cases()],
        "x_token": asyncio.run(_record_x_token()),
    }
