"""Record the Python SDK's simulated Mercado Pago for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/fake_mercado_pago.json``:

- ``orders_app``: a transcript of ``make_fake_orders_app``, with the rows its
  state file ends with;
- ``service``: a transcript of ``make_mercado_pago_router`` with
  ``simulate=True``, with what reached ``on_delivery``;
- ``remote``: ``RemoteMercadoPagoSimulation`` over scripted answers;
- ``admin``: the actions of ``mercado_pago_simulation_actions`` and the
  message each gives for a selection;
- ``cli``: what ``tempest mercado-pago fake-api`` prints and binds.

The ids and the clock of the simulator are fixed. No request leaves the
machine.
"""

import asyncio
import json
import pathlib
import sqlite3
import tempfile
import types
from collections.abc import Callable
from contextlib import closing
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest import mock

import httpx
from fastapi import FastAPI
from python_http_fixtures import FakeHttp
from tempest_fastapi_sdk.admin import resolve_admin_action
from tempest_fastapi_sdk.admin.mercado_pago_simulation import (
    SIMULATION_ACTION_LABELS,
    mercado_pago_simulation_actions,
)
from tempest_fastapi_sdk.cli.main import app as tempest_cli
from tempest_fastapi_sdk.integrations.payment import CardChargeRequest, PixChargeRequest, PixPayer
from tempest_fastapi_sdk.integrations.payment.adapters import (
    MercadoPagoCardProvider,
    MercadoPagoOrderDelivery,
    MercadoPagoPixProvider,
    MercadoPagoSimulator,
    RemoteMercadoPagoSimulation,
    make_mercado_pago_router,
)
from tempest_fastapi_sdk.settings import EnvironmentSettings, MercadoPagoSettings
from tempest_fastapi_sdk.testing.fakes.mercado_pago import make_fake_orders_app
from tempest_integrations.testing import FakeMercadoPagoOrdersAPI
from tempest_integrations.testing.mercado_pago import FakeOrdersSnapshot
from typer.testing import CliRunner

SECRET: str = "mp-fake-fixture"
"""The made-up webhook secret."""

INSTANCE: str = "F1X7URE0"
"""The part of the ids that is random outside a fixture."""

PAYMENT: str = f"PAYFAKE{INSTANCE}{1:014d}"
"""The payment of the first order."""

START: datetime = datetime(2026, 12, 22, 12, 0, 0, 123000, tzinfo=UTC)
"""What the clock says first; it advances a second per reading."""


class _Settings(EnvironmentSettings, MercadoPagoSettings):
    """A service's settings: ``ENV`` plus the Mercado Pago mixin."""


def _settings() -> _Settings:
    """Build the settings of a service in development.

    Returns:
        _Settings: The settings.
    """
    return _Settings(_env_file=None, ENV="development", MERCADOPAGO_WEBHOOK_SECRET=SECRET)


def _api() -> FakeMercadoPagoOrdersAPI:
    """Build a simulator whose ids and dates are the same on every run.

    Returns:
        FakeMercadoPagoOrdersAPI: The simulator.
    """
    ticks: list[int] = []

    def clock() -> datetime:
        """Advance a second.

        Returns:
            datetime: The moment.
        """
        ticks.append(1)
        return START + timedelta(seconds=len(ticks) - 1)

    api: FakeMercadoPagoOrdersAPI = FakeMercadoPagoOrdersAPI(webhook_secret=SECRET, clock=clock)
    api.restore(FakeOrdersSnapshot(orders={}, replies={}, instance=INSTANCE, minted=0))
    return api


def _pix(reference: str, amount: str = "19.90", **changes: Any) -> dict[str, Any]:
    """Build the body of a Pix order.

    Args:
        reference (str): Its ``external_reference``.
        amount (str): Its amount.
        **changes (Any): Top-level fields; ``payment`` updates the payment.

    Returns:
        dict[str, Any]: The body.
    """
    payment: dict[str, Any] = {"amount": amount, "payment_method": {"id": "pix", "type": "bank_transfer"}}
    payment.update(changes.pop("payment", {}))
    return {
        "type": "online", "processing_mode": "automatic", "total_amount": amount, "external_reference": reference,
        "payer": {"email": "buyer@example.com"}, "transactions": {"payments": [payment]}, **changes,
    }


def _card(reference: str, **changes: Any) -> dict[str, Any]:
    """Build the body of a card order.

    Args:
        reference (str): Its ``external_reference``.
        **changes (Any): Top-level fields; ``method`` updates the method.

    Returns:
        dict[str, Any]: The body.
    """
    method: dict[str, Any] = {"id": "visa", "type": "credit_card", "token": "tok_1", "installments": 1}
    method.update(changes.pop("method", {}))
    return _pix(reference, "100.00", payment={"payment_method": method}, **changes)


Step = dict[str, Any]
"""A request, or a switch of the simulator."""


def _send(method: str, target: str, body: Any = None, key: str | None = None) -> Step:
    """Describe a request.

    Args:
        method (str): Its method.
        target (str): Its path and query; ``{n}`` is the ``n``-th order's id.
        body (Any): Its JSON; a string is sent as it is.
        key (str | None): Its ``X-Idempotency-Key``.

    Returns:
        Step: The step.
    """
    text: str = "" if body is None else body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)
    return {
        "method": method, "target": target, "body": text,
        "headers": {} if key is None else {"X-Idempotency-Key": key},
    }


async def _play(app: FastAPI, api: FakeMercadoPagoOrdersAPI, steps: list[Step]) -> list[Step]:
    """Send every request to an application.

    Args:
        app (FastAPI): The application.
        api (FakeMercadoPagoOrdersAPI): The simulator behind it.
        steps (list[Step]): The steps.

    Returns:
        list[Step]: The steps, with the ids filled in and the answers.
    """
    played: list[Step] = []
    transport: httpx.ASGITransport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
    async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
        for step in steps:
            if "decline" in step:
                api.decline_next_card(step["decline"])
                played.append(step)
                continue
            if "lose" in step:
                api.lose_next_answer()
                played.append(step)
                continue
            target: str = step["target"]
            for place, order_id in enumerate(api.order_ids):
                target = target.replace(f"{{{place}}}", order_id)
            answer: httpx.Response = await client.request(
                step["method"], target, content=step["body"].encode(),
                headers={**step["headers"], "content-type": "application/json"},
            )
            try:
                body: Any = answer.json()
            except ValueError:
                body = answer.text
            played.append({**step, "target": target, "answer": [answer.status_code, body]})
    return played


def _orders_steps() -> list[Step]:
    """List what the simulated API is asked.

    Returns:
        list[Step]: The steps.
    """
    part: dict[str, Any] = {"transactions": {"payments": []}}
    return [
        _send("GET", "/_fake/orders"),
        _send("POST", "/v1/orders", _pix("order-1"), "key-1"),
        _send("POST", "/v1/orders", _pix("order-1"), "key-1"),
        _send("POST", "/v1/orders", _pix("order-1", "20.00"), "key-1"),
        _send("POST", "/v1/orders", _pix("order-1"), ""),
        _send("POST", "/v1/orders", _pix("order-1")),
        _send("POST", "/v1/orders", _pix("order-2", payment={"expiration_time": "PT30M"}, description="Café"), "key-2"),
        *[
            _send("POST", "/v1/orders", _pix("odd", payment={"expiration_time": window}), f"window {window}")
            for window in ("P1D", "PT1H30M", "PT0S", "PT90.5S", "P1M", "", "30M", "pt5m", 5)
        ],
        *[
            _send("POST", "/v1/orders", body, f"bad {place}")
            for place, body in enumerate((
                "", "{", "[]", "3", {}, _pix("p", payer={}), _pix("p", payer={"email": ""}), _pix("p", payer=None),
                _pix("p", total_amount="1.00"), _pix("p", "0.00"), _pix("p", "x"), _pix("p", "10.999"),
                _pix("p", total_amount=None), {**_pix("p"), "transactions": {}}, {**_pix("p"), "transactions": {"payments": []}},
                _pix("p", payment={"payment_method": None}), _pix("p", payment={"payment_method": {"id": "boleto"}}),
                _pix(""), _pix("p", external_reference=None), _pix("p", total_amount=19.9), _pix("é 🙂"),
            ))
        ],
        _send("GET", "/v1/orders/{0}"),
        _send("GET", "/v1/orders/{0}?a=1"),
        _send("GET", "/v1/orders/unknown"),
        _send("GET", "/v1/orders"),
        _send("GET", "/v1/payments/1"),
        _send("POST", "/v1/orders/{0}"),
        _send("POST", "/v1/orders/{0}/unknown"),
        _send("POST", "/v1/orders/unknown/cancel"),
        _send("PUT", "/v1/orders/{0}", {}),
        _send("POST", "/v1/orders/{0}/capture", None, "c-0"),
        _send("POST", "/v1/orders/{0}/refund", None, "r-0"),
        _send("POST", "/_fake/orders/{0}/pay"),
        _send("POST", "/_fake/orders/{0}/pay"),
        _send("POST", "/_fake/orders/{0}/expire"),
        _send("POST", "/v1/orders/{0}/cancel", None, "x-0"),
        _send("POST", "/v1/orders/{0}/refund", {"transactions": [{"id": PAYMENT, "amount": "5.00"}]}, "r-1"),
        _send("POST", "/v1/orders/{0}/refund", {"transactions": [{"id": PAYMENT, "amount": "5.00"}]}, "r-1"),
        _send("POST", "/v1/orders/{0}/refund", {"transactions": [{"id": PAYMENT, "amount": "6.00"}]}, "r-1"),
        *[
            _send("POST", "/v1/orders/{0}/refund", body, f"r-bad {place}")
            for place, body in enumerate((
                {"transactions": [{"id": PAYMENT, "amount": "99.00"}]}, {"transactions": [{"id": PAYMENT, "amount": "0"}]},
                {"transactions": [{"id": PAYMENT, "amount": "-1"}]}, {"transactions": [{"id": PAYMENT, "amount": "x"}]},
                {"transactions": [{"id": PAYMENT}]}, {"transactions": []}, part, "{", "[1]",
            ))
        ],
        _send("POST", "/_fake/orders/{0}/refund?amount_cents=100"),
        _send("POST", "/_fake/orders/{0}/refund?amount_cents=0"),
        _send("POST", "/_fake/orders/{0}/refund?amount_cents=99999"),
        _send("POST", "/_fake/orders/{0}/refund?amount_cents=x"),
        _send("POST", "/v1/orders/{0}/refund", None, "r-rest"),
        _send("POST", "/v1/orders/{0}/refund", None, "r-again"),
        _send("POST", "/_fake/orders/order-2/expire"),
        _send("GET", "/_fake/orders/order-2"),
        _send("GET", "/_fake/orders/order-1"),
        _send("GET", "/_fake/orders/nobody"),
        _send("POST", "/_fake/orders/nobody/pay"),
        _send("POST", "/_fake/orders/order-1/teleport"),
        _send("POST", "/_fake/orders/nobody/teleport"),
        _send("POST", "/_fake/orders/order-1/pay?amount_cents=3"),
        _send("POST", "/_fake/orders/order-1/fail"),
        _send("POST", "/v1/orders", _card("card-1"), "k-1"),
        {"decline": "rejected_insufficient_amount"},
        _send("POST", "/v1/orders", _card("card-2"), "k-2"),
        _send("POST", "/v1/orders", _card("card-2"), "k-2"),
        _send("POST", "/v1/orders", _card("card-3", capture_mode="manual"), "k-3"),
        _send("POST", "/_fake/orders/card-3/refund"),
        _send("POST", "/_fake/orders/card-3/capture"),
        _send("POST", "/_fake/orders/card-3/capture"),
        _send("POST", "/_fake/orders/card-3/refund?amount_cents=2500"),
        _send("POST", "/v1/orders", _card("card-4", capture_mode="manual", method={"installments": 3}), "k-4"),
        _send("POST", "/_fake/orders/card-4/cancel"),
        _send("POST", "/v1/orders", _card("card-5", method={"token": ""}), "k-5"),
        _send("POST", "/v1/orders", _card("card-6", method={"token": None, "installments": 12}), "k-6"),
        _send("POST", "/_fake/orders/card-1/pay"),
        _send("POST", "/v1/orders", _pix("order-9"), "k-9"),
        _send("POST", "/_fake/orders/order-9/fail"),
        {"lose": True},
        _send("POST", "/v1/orders", _pix("order-10"), "k-10"),
        _send("POST", "/v1/orders", _pix("order-10"), "k-10"),
        _send("GET", "/_fake/orders"),
    ]


async def _orders_app(folder: pathlib.Path) -> dict[str, Any]:
    """Play the simulated API with a state file.

    Args:
        folder (pathlib.Path): Where the file goes.

    Returns:
        dict[str, Any]: The transcript and the rows of the file.
    """
    api: FakeMercadoPagoOrdersAPI = _api()
    file: pathlib.Path = folder / "orders.db"
    steps: list[Step] = await _play(make_fake_orders_app(api, state_file=file), api, _orders_steps())
    with closing(sqlite3.connect(file)) as connection:
        rows: dict[str, Any] = {
            "meta": connection.execute("SELECT key, value FROM meta ORDER BY key").fetchall(),
            "orders": connection.execute("SELECT position, id, body FROM orders ORDER BY position").fetchall(),
            "replies": [
                [key, route, bytes(content).decode(), status, answer]
                for key, route, content, status, answer in connection.execute(
                    "SELECT key, route, content, status, answer FROM replies ORDER BY key"
                )
            ],
        }
    return {"steps": steps, "rows": rows}


async def _service() -> dict[str, Any]:
    """Play a service with the simulation routes.

    Returns:
        dict[str, Any]: The transcript and the deliveries handled.
    """
    api: FakeMercadoPagoOrdersAPI = _api()
    pix: MercadoPagoPixProvider = MercadoPagoPixProvider(api.http_client())
    card: MercadoPagoCardProvider = MercadoPagoCardProvider(api.http_client())
    handled: list[Any] = []

    async def on_delivery(delivery: MercadoPagoOrderDelivery) -> None:
        """Keep the delivery, or fail for the order that says so.

        Args:
            delivery (MercadoPagoOrderDelivery): The delivery.
        """
        order: Any = delivery.order or {}
        event: Any = pix.parse_webhook(delivery)
        handled.append([order.get("external_reference"), order.get("status"), event.type, event.provider_event_name])
        if order.get("external_reference") == "boom":
            raise RuntimeError("boom")

    app: FastAPI = FastAPI()
    app.include_router(
        make_mercado_pago_router(
            pix, on_delivery=on_delivery, settings=_settings(), simulate=True, simulation_api=api, secret=SECRET,
        )
    )
    for reference in ("order-1", "order-2", "order-1", "boom"):
        await pix.create_pix_charge(
            PixChargeRequest(amount_cents=1990, reference=reference, payer=PixPayer(email="buyer@example.com"))
        )
    await card.create_card_charge(
        CardChargeRequest(
            amount_cents=10000, reference="card-1", card_token="tok_1", payment_method_id="visa", capture=False,
            payer=PixPayer(email="buyer@example.com"),
        )
    )
    base: str = "/dev/mercado-pago/orders"
    hook: str = "/webhooks/mercado-pago"
    steps: list[Step] = await _play(app, api, [
        _send("GET", base), _send("GET", f"{base}/order-1"), _send("GET", f"{base}/{{1}}"), _send("GET", f"{base}/nobody"),
        _send("POST", f"{base}/order-1/refund"), _send("POST", f"{base}/order-1/pay"), _send("POST", f"{base}/order-1/pay"),
        _send("POST", f"{base}/order-1/refund?amount_cents=500"), _send("POST", f"{base}/order-1/refund?amount_cents=0"),
        _send("POST", f"{base}/order-1/refund?amount_cents=x"), _send("POST", f"{base}/order-1/refund?amount_cents=99999"),
        _send("POST", f"{base}/order-1/refund"), _send("POST", f"{base}/{{1}}/expire"), _send("POST", f"{base}/order-2/cancel"),
        _send("POST", f"{base}/nobody/pay"), _send("POST", f"{base}/order-1/teleport"),
        _send("POST", f"{base}/nobody/teleport?amount_cents=0"), _send("POST", f"{base}/card-1/capture"),
        _send("POST", hook, {"action": "order.processed"}),
        _send("POST", f"{hook}?data.id={{0}}&type=order", {"action": "order.processed"}),
        _send("GET", hook),
    ])
    failed: list[Step] = await _play(app, api, [_send("POST", f"{base}/boom/pay")])
    return {"steps": steps, "handled": handled, "failed": failed[0]["answer"][1]["delivery"]["status_code"]}


async def _remote() -> list[dict[str, Any]]:
    """Ask a remote simulator that answers what it should and what it should not.

    Returns:
        list[dict[str, Any]]: The cases.
    """
    root: str = "/_fake/orders"

    def reply(body: Any, status: int = 200) -> dict[str, Any]:
        """Script a JSON answer.

        Args:
            body (Any): The body.
            status (int): The HTTP status.

        Returns:
            dict[str, Any]: The reply.
        """
        return {"status": status, "body": json.dumps(body, ensure_ascii=False)}

    html: dict[str, Any] = {"status": 200, "body": "<html>", "headers": [["content-type", "text/html"]]}
    moved: dict[str, Any] = {"order": {"id": "ORD1"}, "action": "order.processed"}
    scripts: list[tuple[str, list[Any], dict[str, list[dict[str, Any]]]]] = [
        ("list", [], {root: [reply({"orders": ["ORD1", "ORD2"]})], f"{root}/ORD1": [reply({"id": "ORD1"})], f"{root}/ORD2": [reply({"id": "ORD2"})]}),
        ("list", [], {root: [reply({"orders": []})]}),
        *[("list", [], {root: [answer]}) for answer in (html, reply({}), reply([]), reply({}, 500), {"close": True})],
        ("find", ["a b/c?é"], {f"{root}/a%20b%2Fc%3F%C3%A9": [reply({"id": "ORD1"})]}),
        *[("find", ["ORD1"], {f"{root}/ORD1": [answer]}) for answer in (html, reply({"error": "no"}, 404), reply({}, 502), {"close": True})],
        ("apply", ["ORD1", "pay", None], {f"{root}/ORD1/pay": [reply(moved)]}),
        ("apply", ["ORD1", "refund", 500], {f"{root}/ORD1/refund": [reply(moved)]}),
        *[("apply", ["ORD1", "pay", None], {f"{root}/ORD1/pay": [answer]}) for answer in (
            html, reply({}), reply({"order": {}}), reply({"error": "no"}, 404), reply({"error": "409 no: way"}, 409),
            reply({"other": 1}, 409), {"status": 409, "body": "<b>"}, reply({}, 500), {"close": True},
        )],
    ]
    cases: list[dict[str, Any]] = []
    for op, args, script in scripts:
        server: FakeHttp = FakeHttp(script)
        port: int = await server.start()
        remote: RemoteMercadoPagoSimulation = RemoteMercadoPagoSimulation(f"http://127.0.0.1:{port}/")
        outcome: dict[str, Any]
        try:
            if op == "list":
                outcome = {"ok": await remote.list_orders()}
            elif op == "find":
                outcome = {"ok": await remote.find_order(args[0])}
            else:
                outcome = {"ok": list(await remote.apply(args[0], args[1], args[2]))}
        except KeyError as error:
            outcome = {"unknown": error.args[0]}
        except httpx.HTTPError:
            outcome = {"unavailable": True}
        except ValueError as error:
            outcome = {"refused": str(error)}
        finally:
            await server.stop()
        sent: list[str] = [request["method"] + " " + request["target"] for path in server.requests.values() for request in path]
        cases.append({"op": op, "args": args, "script": script, "outcome": outcome, "sent": sent})
    return cases


async def _admin() -> dict[str, Any]:
    """Run the admin actions over stored charges.

    Returns:
        dict[str, Any]: The menu and the message of each run.
    """
    api: FakeMercadoPagoOrdersAPI = _api()
    pix: MercadoPagoPixProvider = MercadoPagoPixProvider(api.http_client())
    app: FastAPI = FastAPI()

    async def on_delivery(delivery: MercadoPagoOrderDelivery) -> None:
        """Refuse the order that says so.

        Args:
            delivery (MercadoPagoOrderDelivery): The delivery.

        Raises:
            RuntimeError: For the order named ``boom``.
        """
        if (delivery.order or {}).get("external_reference") == "boom":
            raise RuntimeError("boom")

    app.include_router(make_mercado_pago_router(pix, on_delivery=on_delivery, secret=SECRET))
    references: list[str] = ["buy-1", "buy-2", "boom", "buy-3"]
    for reference in references:
        await pix.create_pix_charge(
            PixChargeRequest(amount_cents=1990, reference=reference, payer=PixPayer(email="buyer@example.com"))
        )
    simulator: MercadoPagoSimulator = MercadoPagoSimulator(
        api, settings=_settings(), app=app, webhook_url="/webhooks/mercado-pago"
    )
    actions: dict[str, Any] = {
        action.name: action
        for action in map(
            resolve_admin_action,
            mercado_pago_simulation_actions(
                simulator, transitions=tuple(SIMULATION_ACTION_LABELS), labels={"cancel": "Cancelar no MP"}
            ),
        )
    }
    runs: list[dict[str, Any]] = []
    for move, selected in (
        ("pay", ["buy-2", "buy-1"]), ("pay", []), ("refund", ["nobody", "buy-3", "buy-1"]), ("pay", ["buy-1", "boom"]),
        ("expire", ["buy-3"]), ("cancel", ["buy-3"]),
    ):
        rows: list[Any] = [types.SimpleNamespace(id=name, correlation_id=name) for name in sorted(selected)]
        context: Any = types.SimpleNamespace(
            ids=selected, repository=types.SimpleNamespace(list=mock.AsyncMock(return_value=rows))
        )
        result: Any = await actions[f"simulate_mercado_pago_{move}"].handler(context)
        runs.append({"move": move, "selected": selected, "message": result.message, "category": result.category})
    menu: list[Any] = [[action.name, action.label, action.dangerous] for action in actions.values()]
    return {"references": references, "menu": menu, "runs": runs}


def _cli() -> list[dict[str, Any]]:
    """Start ``fake-api`` with a server that returns at once.

    Returns:
        list[dict[str, Any]]: The arguments, the output and the address.
    """
    cases: list[dict[str, Any]] = []
    for args in ([], ["--host", "0.0.0.0", "--port", "9001"], ["--port", "0"], ["--port", "65536"]):
        bound: list[Any] = []
        run: Callable[..., None] = lambda _app, host, port, bound=bound: bound.extend([host, port])  # noqa: E731
        with mock.patch("uvicorn.run", run):
            result: Any = CliRunner().invoke(tempest_cli, ["mercado-pago", "fake-api", *args])
        cases.append({
            "args": args, "exit_code": result.exit_code, "bound": bound,
            "output": result.output if result.exit_code == 0 else "",
        })
    return cases


def record_fake_mercado_pago() -> dict[str, Any]:
    """Record the simulated Mercado Pago.

    Returns:
        dict[str, Any]: The fixture.
    """
    with tempfile.TemporaryDirectory() as folder:
        return {
            "secret": SECRET,
            "instance": INSTANCE,
            "start": START.isoformat(),
            "orders_app": asyncio.run(_orders_app(pathlib.Path(folder))),
            "service": asyncio.run(_service()),
            "remote": asyncio.run(_remote()),
            "admin": asyncio.run(_admin()),
            "cli": _cli(),
        }
