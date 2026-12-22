"""Record ``tempest mercado-pago simulate-webhook`` for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/cli_mercado_pago.json``. The command
runs in a fresh directory against one local server that answers ``ROUTES``: the
webhook route of a service and the control routes of the simulated Orders API.
Every request it received is recorded with its raw body.

What changes on every run is replaced by a marker: the server's address
(``<server>``), the port nobody listens on (``<closed>``), the request id
(``<uuid>``) and the signature, recorded as the verdict of the SDK's own
verifier.
"""

import json
import re
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, urlsplit

from python_cli_fixtures import invoke, workdir, write
from python_ports import closed_port

from tempest_fastapi_sdk.cli.mercado_pago import DEFAULT_SECRET_ENV, DEFAULT_WEBHOOK_URL
from tempest_fastapi_sdk.integrations.payment.mercado_pago import verify_signature

SECRET: str = "mp-cli-fixture"
"""The secret the deliveries are signed with."""

HOOK: str = "<server>/webhooks/mercado-pago"
"""The route most cases post to."""

ORDER: dict[str, Any] = {
    "id": "ORD01M7B5",
    "type": "online",
    "external_reference": "pedido 1/ção",
    "status": "action_required",
    "status_detail": "waiting_transfer",
    "total_amount": "19.90",
    "total_paid_amount": 19.9,
    "version": 3,
    "payer": {"email": "comprador@example.com"},
    "transactions": {
        "payments": [
            {
                "id": "PAY01",
                "amount": "19.90",
                "status": "action_required",
                "date_of_expiration": "2026-11-14T00:00:00Z",
                "payment_method": {"id": "pix", "type": "bank_transfer", "qr_code": "000201"},
            },
            "ignored",
            {"id": "PAY02"},
        ],
        "refunds": [],
    },
}
"""An order with more than a delivery carries."""

ROUTES: list[tuple[str, str, int, str]] = [
    ("POST", "/webhooks/mercado-pago", 200, '{"received":"ação"}'),
    ("POST", "/webhooks/refuse", 401, '{"detail":"no"}'),
    ("POST", "/webhooks/moved", 307, ""),
    ("GET", "/_fake/orders/pedido-1", 200, json.dumps(ORDER)),
    ("POST", "/_fake/orders/pedido-1/pay", 200, json.dumps({"order": ORDER, "action": "order.processed"})),
    ("POST", "/_fake/orders/pedido-1/refund", 200, json.dumps({"order": ORDER, "action": "order.refunded"})),
    ("POST", "/_fake/orders/pedido-1/capture", 409, '{"detail":"not authorized"}'),
]
"""What the server answers: method, path, status and body. Anything else is ``404``."""

CASES: list[tuple[str, list[str], dict[str, str], dict[str, str]]] = [
    ("id_only", ["--url", HOOK, "--order-id", "ORD01"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    (
        "file_wins",
        ["--url", HOOK, "--secret-file", "secret", "--order-id", "ORD01", "--action", "order.created", "--live-mode"],
        {DEFAULT_SECRET_ENV: "another"},
        {"secret": f" {SECRET}\n"},
    ),
    (
        "order_json",
        ["--url", f"{HOOK}?tenant=1", "--secret-env", "OTHER", "--order-json", "order.json", "--no-live-mode"],
        {"OTHER": SECRET},
        {"order.json": json.dumps(ORDER)},
    ),
    (
        "order_json_with_id",
        ["--url", HOOK, "--order-json", "order.json", "--order-id", "ORD02"],
        {DEFAULT_SECRET_ENV: SECRET},
        {"order.json": '{"status": "", "external_reference": "", "transactions": {"payments": []}}'},
    ),
    (
        "fake_read",
        ["--url", HOOK, "--fake-api", "<server>/", "--order-id", "pedido-1"],
        {DEFAULT_SECRET_ENV: SECRET},
        {},
    ),
    (
        "fake_pay",
        ["--url", HOOK, "--fake-api", "<server>", "--order-id", "pedido-1", "--transition", "pay"],
        {DEFAULT_SECRET_ENV: SECRET},
        {},
    ),
    (
        "fake_refund",
        [
            "--url", HOOK, "--fake-api", "<server>", "--order-id", "pedido-1",
            "--transition", "refund", "--amount-cents", "500", "--action", "order.updated",
        ],
        {DEFAULT_SECRET_ENV: SECRET},
        {},
    ),
    (
        "fake_refused",
        ["--url", HOOK, "--fake-api", "<server>", "--order-id", "pedido-1", "--transition", "capture"],
        {DEFAULT_SECRET_ENV: SECRET},
        {},
    ),
    (
        "fake_unknown",
        ["--url", HOOK, "--fake-api", "<server>", "--order-id", "nope"],
        {DEFAULT_SECRET_ENV: SECRET},
        {},
    ),
    ("refused", ["--url", "<server>/webhooks/refuse", "--order-id", "ORD01"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("moved", ["--url", "<server>/webhooks/moved", "--order-id", "ORD01"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("no_secret", ["--order-id", "ORD01"], {}, {}),
    ("empty_secret", ["--order-id", "ORD01"], {DEFAULT_SECRET_ENV: ""}, {}),
    ("empty_file", ["--order-id", "ORD01", "--secret-file", "secret"], {}, {"secret": "\n"}),
    ("no_order", [], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("order_without_id", ["--order-json", "order.json"], {DEFAULT_SECRET_ENV: SECRET}, {"order.json": "{}"}),
    ("order_not_object", ["--order-json", "order.json"], {DEFAULT_SECRET_ENV: SECRET}, {"order.json": "[]"}),
    ("transition_alone", ["--order-id", "ORD01", "--transition", "pay"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("missing_file", ["--order-id", "ORD01", "--secret-file", "absent"], {}, {}),
    ("missing_order", ["--order-json", "absent"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("broken_order", ["--order-json", "order.json"], {DEFAULT_SECRET_ENV: SECRET}, {"order.json": "{"}),
    ("unreachable", ["--url", "http://127.0.0.1:<closed>/x", "--order-id", "ORD01"], {DEFAULT_SECRET_ENV: SECRET}, {}),
    ("secret_option", ["--secret", "x"], {}, {}),
    ("zero_amount", ["--order-id", "ORD01", "--amount-cents", "0"], {DEFAULT_SECRET_ENV: SECRET}, {}),
]
"""Name, arguments, environment and files of every case."""

UUID: re.Pattern[str] = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
"""The request id the command draws."""


def _received(method: str, target: str, headers: dict[str, str], body: str) -> dict[str, Any]:
    """Describe one request, its signature replaced by a verdict.

    Args:
        method (str): The method.
        target (str): The path and the query, as sent.
        headers (dict[str, str]): The headers, lowercase names.
        body (str): The raw body.

    Returns:
        dict[str, Any]: The request.
    """
    found: dict[str, Any] = {"method": method, "target": target, "body": body}
    if "x-signature" in headers:
        found["content_type"] = headers["content-type"]
        found["uuid"] = UUID.match(headers["x-request-id"]) is not None
        found["verified"] = verify_signature(
            secret=SECRET,
            signature_header=headers["x-signature"],
            data_id=parse_qs(urlsplit(target).query)["data.id"][0],
            request_id=headers["x-request-id"],
        )
    return found


def record_cli_mercado_pago() -> dict[str, Any]:
    """Run every case.

    Returns:
        dict[str, Any]: The defaults, the server's routes and the cases.
    """
    received: list[dict[str, Any]] = []

    class Handler(BaseHTTPRequestHandler):
        """Answer ``ROUTES`` and keep what arrived."""

        def _answer(self) -> None:
            """Record the request and answer its route."""
            length: int = int(self.headers.get("content-length") or 0)
            body: str = self.rfile.read(length).decode()
            received.append(
                _received(self.command, self.path, {key.lower(): value for key, value in self.headers.items()}, body)
            )
            path: str = urlsplit(self.path).path
            status, text = next(
                ((route[2], route[3]) for route in ROUTES if route[:2] == (self.command, path)),
                (404, '{"detail":"Not Found"}'),
            )
            content: bytes = text.encode()
            self.send_response(status)
            if status == 307:
                self.send_header("location", "/webhooks/mercado-pago")
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(content)))
            self.end_headers()
            self.wfile.write(content)

        do_GET = _answer
        do_POST = _answer

        def log_message(self, format: str, *args: Any) -> None:
            """Print nothing.

            Args:
                format (str): Unused.
                *args (Any): Unused.
            """

    server: ThreadingHTTPServer = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    marks: list[tuple[str, str]] = [
        ("<server>", f"http://127.0.0.1:{server.server_address[1]}"),
        ("<closed>", str(closed_port())),
    ]

    def filled(text: str) -> str:
        """Replace the markers by the real addresses.

        Args:
            text (str): An argument.

        Returns:
            str: The argument to run with.
        """
        for mark, value in marks:
            text = text.replace(mark, value)
        return text

    def masked(text: str) -> str:
        """Replace the real addresses by the markers.

        Args:
            text (str): What was printed.

        Returns:
            str: The text to record.
        """
        for mark, value in marks:
            text = text.replace(value, mark)
        return text

    cases: list[dict[str, Any]] = []
    try:
        for name, args, env, files in CASES:
            received.clear()
            with workdir(env) as root:
                write(root, files)
                found: dict[str, Any] = invoke(["mercado-pago", "simulate-webhook", *map(filled, args)])
            cases.append(
                {
                    "name": name,
                    "args": args,
                    "env": env,
                    "files": files,
                    "stdout": masked(found["stdout"]),
                    "stderr": masked(found["stderr"]),
                    "exit_code": found["exit_code"],
                    "received": list(received),
                }
            )
    finally:
        server.shutdown()
        server.server_close()
    return {
        "default_url": DEFAULT_WEBHOOK_URL,
        "default_secret_env": DEFAULT_SECRET_ENV,
        "routes": [list(route) for route in ROUTES],
        "cases": cases,
    }
