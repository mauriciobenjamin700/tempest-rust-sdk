"""Record the Python SDK's HTTP client, retry and egress policy for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/http.json``:

* ``sleep_for``: ``RetryPolicy.sleep_for`` for a few policies and attempts.
* ``async_retry``: ``async_retry`` scenarios with a recording ``sleep`` and
  logger: the calls made, the sleeps, the result or the error, the log lines.
* ``is_public_address``: the egress verdict for every address of
  :data:`ADDRESSES` (``True``, ``False`` or ``"ValueError"``).
* ``pin_destination``: the destination check every untrusted fetch runs
  (the RAG extractor's ``_pin_destination``), on :data:`PIN_URLS` with a
  scripted resolver: the address pinned, ``None`` when the URL goes
  unchanged, or ``"blocked"``.
* ``client``: ``HTTPClient`` scenarios against :class:`FakeHttp`, a scripted
  HTTP/1.1 server in the same event loop. The backoff ``asyncio.sleep`` and
  the breaker's ``time.monotonic`` are replaced by a recording sleep that
  advances a fake clock, so no scenario waits for its backoff; read timeouts
  use real (short) delays. Each scenario records every call's outcome, the
  sleeps and every request the server received, with the headers the SDK
  sets (see :data:`IGNORED_HEADERS`) and the body.

The Rust test (``tests/http/fake_http.rs``) implements the same server, so
both clients face the same replies.
"""

import asyncio
import contextlib
import types
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import httpx

from python_email_fixtures import _builtin_mimetypes
from python_ports import closed_port
from tempest_fastapi_sdk.core.context import clear_request_id, set_request_id
from tempest_fastapi_sdk.genai.rag.extract import ContentExtractor
from tempest_common.http import client as http_client
from tempest_common.http import retry
from tempest_fastapi_sdk.utils import _egress
from tempest_fastapi_sdk.utils.http_client import CircuitOpenError, HTTPClient
from tempest_fastapi_sdk.utils.retry import RetryPolicy, async_retry

IGNORED_HEADERS: frozenset[str] = frozenset({"host", "user-agent", "accept", "accept-encoding", "connection"})
"""Request headers the HTTP stack sets on its own; the rest is the SDK's."""


def _reason(status: int) -> str:
    """The reason phrase of a status line.

    Args:
        status (int): The status code.

    Returns:
        str: A fixed phrase: the clients never read it.
    """
    return "OK" if status < 400 else "Error"


class FakeHttp:
    """Scripted HTTP/1.1 server: one request per connection, then close.

    ``script`` maps a request path to the replies it gets, in order; a path
    with no reply left gets ``200`` and an empty body. A path the script does
    not name is closed without an answer and fails :meth:`stop`: the request is
    from another process, or the scenario forgot it. A reply is a dict:

    * ``status`` (int), ``headers`` (list of ``[name, value]``), ``body`` (str);
    * ``delay`` (float): seconds to wait before answering;
    * ``close`` (bool): close the connection without answering;
    * ``chunks`` (list of ``[delay, text]``): a chunked body, each piece
      flushed after its delay.

    Every reply carries ``Connection: close``. Requests are recorded per path:
    method, target, the headers outside :data:`IGNORED_HEADERS` (lowercased,
    sorted by name, repeated ones in arrival order) and the body as text,
    with a multipart boundary replaced by ``BOUNDARY``.
    """

    def __init__(self, script: dict[str, list[dict[str, Any]]]) -> None:
        """Initialize.

        Args:
            script (dict[str, list[dict[str, Any]]]): Replies per path.
        """
        self.script: dict[str, list[dict[str, Any]]] = {path: list(steps) for path, steps in script.items()}
        self.requests: dict[str, list[dict[str, Any]]] = {}
        self.unexpected: list[str] = []
        self.server: asyncio.Server | None = None

    async def start(self) -> int:
        """Listen on a free loopback port.

        Returns:
            int: The port.
        """
        self.server = await asyncio.start_server(self._handle, "127.0.0.1", 0)
        return int(self.server.sockets[0].getsockname()[1])

    async def stop(self) -> None:
        """Stop listening, and refuse a request nobody scripted."""
        assert self.server is not None
        self.server.close()
        self.check()

    def check(self) -> None:
        """Refuse to go on after a request nobody scripted.

        Raises:
            RuntimeError: With the requests to paths without a script. They
                came from another process, or the scenario forgot the path.
        """
        if self.unexpected:
            raise RuntimeError(f"requests to paths without a script: {self.unexpected}")

    async def _read_body(self, reader: asyncio.StreamReader, headers: list[list[str]]) -> bytes:
        """Read the request body, by ``Content-Length`` or chunked.

        Args:
            reader (asyncio.StreamReader): The connection.
            headers (list[list[str]]): The request headers, lowercased.

        Returns:
            bytes: The body.
        """
        names: dict[str, str] = {name: value for name, value in headers}
        if names.get("transfer-encoding", "").lower() == "chunked":
            body = bytearray()
            while True:
                size_line = await reader.readuntil(b"\r\n")
                size = int(size_line.split(b";")[0].strip(), 16)
                if size == 0:
                    await reader.readuntil(b"\r\n")
                    return bytes(body)
                body.extend(await reader.readexactly(size))
                await reader.readexactly(2)
        length = int(names.get("content-length", "0"))
        return await reader.readexactly(length) if length else b""

    async def _handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """Serve one request.

        Args:
            reader (asyncio.StreamReader): The connection's reader.
            writer (asyncio.StreamWriter): The connection's writer.
        """
        try:
            head = await reader.readuntil(b"\r\n\r\n")
            lines = head[:-4].decode("latin-1").split("\r\n")
            method, target, _version = lines[0].split(" ", 2)
            headers: list[list[str]] = []
            for line in lines[1:]:
                name, _, value = line.partition(":")
                headers.append([name.strip().lower(), value.strip()])
            body = await self._read_body(reader, headers)
        except (asyncio.IncompleteReadError, ConnectionError):
            writer.close()
            return
        path = target.split("?", 1)[0]
        if path not in self.script:
            self.unexpected.append(f"{method} {path}")
            writer.close()
            return
        self.requests.setdefault(path, []).append(_record(method, target, headers, body))
        steps = self.script.get(path, [])
        step: dict[str, Any] = steps.pop(0) if steps else {"status": 200}
        with contextlib.suppress(ConnectionError):
            await self._reply(writer, step)
        writer.close()

    async def _reply(self, writer: asyncio.StreamWriter, step: dict[str, Any]) -> None:
        """Write one scripted reply.

        Args:
            writer (asyncio.StreamWriter): The connection's writer.
            step (dict[str, Any]): The reply.
        """
        if step.get("delay"):
            await asyncio.sleep(step["delay"])
        if step.get("close"):
            return
        status: int = step["status"]
        head = [f"HTTP/1.1 {status} {_reason(status)}"]
        head.extend(f"{name}: {value}" for name, value in step.get("headers", []))
        head.append("connection: close")
        if "chunks" in step:
            head.append("transfer-encoding: chunked")
            writer.write(("\r\n".join(head) + "\r\n\r\n").encode("latin-1"))
            await writer.drain()
            for delay, text in step["chunks"]:
                if delay:
                    await asyncio.sleep(delay)
                data = text.encode()
                writer.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                await writer.drain()
            writer.write(b"0\r\n\r\n")
        else:
            body = step.get("body", "").encode()
            head.append(f"content-length: {len(body)}")
            writer.write(("\r\n".join(head) + "\r\n\r\n").encode("latin-1") + body)
        await writer.drain()


def _record(method: str, target: str, headers: list[list[str]], body: bytes) -> dict[str, Any]:
    """Reduce one received request to what the contract compares.

    Args:
        method (str): The request method.
        target (str): The request target (path and query).
        headers (list[list[str]]): The headers, lowercased.
        body (bytes): The body.

    Returns:
        dict[str, Any]: Method, target, the SDK's headers and the body text.
    """
    kept = sorted((pair for pair in headers if pair[0] not in IGNORED_HEADERS), key=lambda pair: pair[0])
    text = body.decode("utf-8", "replace")
    for name, value in kept:
        if name == "content-type" and "boundary=" in value:
            boundary = value.split("boundary=", 1)[1]
            text = text.replace(boundary, "BOUNDARY")
            kept = [[n, v.replace(boundary, "BOUNDARY")] for n, v in kept]
    return {"method": method, "target": target, "headers": kept, "body": text}


class FakeTime:
    """A clock that only moves when a recorded sleep says so."""

    def __init__(self) -> None:
        """Start at 1000 s with no sleep recorded."""
        self.now: float = 1000.0
        self.sleeps: list[float] = []

    def monotonic(self) -> float:
        """Read the clock.

        Returns:
            float: The fake time.
        """
        return self.now

    async def sleep(self, delay: float) -> None:
        """Record ``delay``, advance the clock by it and yield once.

        Args:
            delay (float): The requested sleep.
        """
        self.sleeps.append(delay)
        self.now += delay
        await asyncio.sleep(0)


def _policy(spec: dict[str, Any] | None) -> RetryPolicy | None:
    """Build a ``RetryPolicy`` from its fixture spec.

    Args:
        spec (dict[str, Any] | None): The fields to set, or ``None``.

    Returns:
        RetryPolicy | None: The policy.
    """
    if spec is None:
        return None
    fields = dict(spec)
    if "retry_statuses" in fields:
        fields["retry_statuses"] = frozenset(fields["retry_statuses"])
    return RetryPolicy(**fields)


SLEEP_POLICIES: list[dict[str, Any]] = [
    {},
    {"backoff_initial_seconds": 1.0, "backoff_max_seconds": 3.0},
    {"backoff_initial_seconds": 0.1, "backoff_max_seconds": 100.0},
    {"backoff_initial_seconds": 0.0},
]


def record_sleep_for() -> list[dict[str, Any]]:
    """``sleep_for`` over attempts 0 to 10 of each policy.

    Returns:
        list[dict[str, Any]]: One entry per policy.
    """
    cases: list[dict[str, Any]] = []
    for spec in SLEEP_POLICIES:
        policy = RetryPolicy(**spec)
        cases.append({"policy": spec, "sleeps": [policy.sleep_for(attempt) for attempt in range(11)]})
    return cases


class _ListLogger:
    """The ``RetryLogger`` protocol, keeping each formatted line."""

    def __init__(self) -> None:
        """Start empty."""
        self.lines: list[list[str]] = []

    def warning(self, msg: str, /, *args: object) -> None:
        """Keep a WARNING line.

        Args:
            msg (str): The template.
            *args (object): Its arguments.
        """
        self.lines.append(["WARNING", msg % args])

    def error(self, msg: str, /, *args: object) -> None:
        """Keep an ERROR line.

        Args:
            msg (str): The template.
            *args (object): Its arguments.
        """
        self.lines.append(["ERROR", msg % args])


ASYNC_RETRY_SCENARIOS: list[dict[str, Any]] = [
    {"name": "recovers", "policy": {}, "failures": 2, "error": "transient"},
    {"name": "gives_up", "policy": {}, "failures": 9, "error": "transient"},
    {"name": "not_transient", "policy": {}, "failures": 9, "error": "permanent"},
    {"name": "single_attempt", "policy": {"max_attempts": 1}, "failures": 9, "error": "transient"},
    {"name": "capped", "policy": {"max_attempts": 5, "backoff_initial_seconds": 1.0, "backoff_max_seconds": 3.0}, "failures": 9, "error": "transient"},
    {"name": "first_try", "policy": {}, "failures": 0, "error": "transient"},
]


async def _run_async_retry(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one ``async_retry`` scenario.

    The operation, named ``fetch``, fails ``failures`` times with
    ``ConnectionError("boom <n>")`` (transient) or ``ValueError("bad <n>")``
    (not transient), then returns ``"ok"``.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario with calls, sleeps, outcome and lines.
    """
    fake = FakeTime()
    logger = _ListLogger()
    calls = 0

    async def fetch() -> str:
        nonlocal calls
        calls += 1
        if calls <= scenario["failures"]:
            if scenario["error"] == "transient":
                raise ConnectionError(f"boom {calls}")
            raise ValueError(f"bad {calls}")
        return "ok"

    fetch.__qualname__ = "fetch"
    wrapped = async_retry(_policy(scenario["policy"]), (ConnectionError,), logger=logger)(fetch)
    with mock.patch.object(retry, "asyncio", types.SimpleNamespace(sleep=fake.sleep)):
        try:
            outcome: dict[str, Any] = {"ok": await wrapped()}
        except (ConnectionError, ValueError) as error:
            outcome = {"error": type(error).__name__, "message": str(error)}
    return {**scenario, "calls": calls, "sleeps": fake.sleeps, "outcome": outcome, "lines": logger.lines}


def record_async_retry() -> dict[str, Any]:
    """Every ``async_retry`` scenario, plus the zero-attempt refusal.

    Returns:
        dict[str, Any]: The scenarios and the ``ValueError`` message.
    """
    try:
        async_retry(RetryPolicy(max_attempts=0))
        zero = None
    except ValueError as error:
        zero = str(error)
    return {
        "scenarios": [asyncio.run(_run_async_retry(scenario)) for scenario in ASYNC_RETRY_SCENARIOS],
        "zero_attempts": zero,
    }


ADDRESSES: list[str] = [
    "8.8.8.8", "1.1.1.1", "93.184.216.34", "127.0.0.1", "127.255.255.254", "10.0.0.1", "172.16.0.1",
    "172.31.255.255", "172.32.0.1", "192.168.1.1", "100.64.0.1", "100.127.255.255", "100.128.0.1",
    "169.254.169.254", "0.0.0.0", "0.1.2.3", "255.255.255.255", "224.0.0.1", "239.255.255.255",
    "192.0.0.8", "192.0.0.9", "192.0.0.10", "192.0.0.170", "192.0.0.171", "192.0.0.172", "192.0.2.1",
    "198.18.0.1", "198.19.255.255", "198.20.0.1", "198.51.100.1", "203.0.113.1", "240.0.0.1",
    "::1", "::", "fe80::1", "fe80::1%eth0", "febf::1", "fec0::1", "fc00::1", "fd12:3456::1", "2001:db8::1",
    "2001::1", "2001:1::1", "2001:1::2", "2001:1::3", "2001:3::1", "2001:4:112::1", "2001:10::1",
    "2001:20::1", "2001:30::1", "2001:40::1", "2001:200::1", "2002::1", "3fff::1", "3fff:1000::1",
    "64:ff9b::1.1.1.1", "64:ff9b::7f00:1", "64:ff9b:1::1", "100::1", "100::1:0:0:0:1", "ff02::1",
    "ff0e::1", "2001:4860:4860::8888", "2606:4700:4700::1111", "::ffff:127.0.0.1", "::ffff:8.8.8.8",
    "::ffff:100.64.0.1", "::ffff:224.0.0.1", "::127.0.0.1", "::8.8.8.8", "8.8.8.8%x",
    "localhost", "", "1.2.3", "01.2.3.4", "1.2.3.256", " 8.8.8.8", "8.8.8.8 ", "[::1]", "::1%",
    "1:2:3:4:5:6:7:8:9", "0x7f.0.0.1", "2130706433", "::ffff:1.2.3.4.5",
]
"""Addresses whose verdict the contract compares."""


PIN_RESOLVER: dict[str, list[str]] = {
    "example.com": ["93.184.216.34"],
    "localhost": ["127.0.0.1", "::1"],
    "mixed.test": ["8.8.8.8", "10.0.0.1"],
    "empty.test": [],
    "v6.test": ["2001:4860:4860::8888", "8.8.8.8"],
    "zone.test": ["fe80::1%eth0"],
    "public-zone.test": ["2001:4860:4860::8888%eth0"],
    "metadata.test": ["169.254.169.254"],
    "mapped.test": ["::ffff:10.0.0.1"],
    "nat64.test": ["64:ff9b::a9fe:a9fe"],
    "xn--caf-dma.test": ["1.1.1.1"],
    "cgnat.test": ["100.64.0.1"],
}
"""The scripted resolver of the destination check: unknown names resolve to nothing."""


PIN_URLS: list[str] = [
    "http://example.com/",
    "https://example.com:8443/path?q=1",
    "HTTP://EXAMPLE.com/",
    "http://user:pass@example.com/",
    "ftp://example.com/",
    "file:///etc/passwd",
    "http://127.0.0.1/",
    "http://8.8.8.8:8080/",
    "http://[::1]/",
    "http://[2001:4860:4860::8888]/",
    "http://[::ffff:127.0.0.1]/",
    "http://localhost:8000/",
    "http://mixed.test/",
    "http://empty.test/",
    "http://unknown.test/",
    "http://v6.test/",
    "http://zone.test/",
    "http://public-zone.test/",
    "http://metadata.test/latest/meta-data",
    "http://mapped.test/",
    "http://nat64.test/",
    "http://café.test/",
    "http://cgnat.test/",
    "http://169.254.169.254/",
    "http://0.0.0.0/",
    "http://0x7f.1/",
    "http://2130706433/",
]
"""URLs whose destination check the contract compares."""


async def _pin(url: str, allow_private_networks: bool) -> dict[str, Any]:
    """Run the destination check on ``url``.

    Args:
        url (str): The URL.
        allow_private_networks (bool): Whether the address check is off.

    Returns:
        dict[str, Any]: The URL and the pinned address, ``None`` or
        ``"blocked"``.
    """

    async def resolver(host: str) -> list[str]:
        return list(PIN_RESOLVER.get(host, []))

    async with httpx.AsyncClient() as client:
        extractor = ContentExtractor(
            http_client=client, allow_private_networks=allow_private_networks, resolver=resolver
        )
        try:
            pinned: str | None = await extractor._pin_destination(httpx.URL(url))
        except Exception as error:
            if type(error).__name__ != "_BlockedDestinationError":
                raise
            pinned = "blocked"
    return {"url": url, "allow_private_networks": allow_private_networks, "expected": pinned}


def record_egress() -> dict[str, Any]:
    """``is_public_address`` and the destination check.

    Returns:
        dict[str, Any]: Both tables.
    """
    verdicts: list[dict[str, Any]] = []
    for address in ADDRESSES:
        try:
            expected: bool | str = _egress.is_public_address(address)
        except ValueError:
            expected = "ValueError"
        verdicts.append({"address": address, "expected": expected})
    pins = [asyncio.run(_pin(url, allow)) for allow in (False, True) for url in PIN_URLS]
    return {"is_public_address": verdicts, "pin_destination": pins}


def _client_kwargs(spec: dict[str, Any], urls: dict[str, str]) -> dict[str, Any]:
    """The ``HTTPClient`` keyword arguments of a scenario.

    Args:
        spec (dict[str, Any]): The scenario's ``client``.
        urls (dict[str, str]): The placeholders to fill.

    Returns:
        dict[str, Any]: The keyword arguments.
    """
    kwargs = dict(spec)
    if "base_url" in kwargs:
        kwargs["base_url"] = kwargs["base_url"].format(**urls)
    if "retry_policy" in kwargs:
        kwargs["retry_policy"] = _policy(kwargs["retry_policy"])
    if "default_headers" in kwargs:
        kwargs["default_headers"] = dict(kwargs["default_headers"])
    return kwargs


async def _chunks(pieces: list[str]) -> AsyncIterator[bytes]:
    """A request body that can be read once.

    Args:
        pieces (list[str]): The chunks.

    Yields:
        bytes: Each chunk.
    """
    for piece in pieces:
        yield piece.encode()


def _body_kwargs(body: dict[str, Any] | None) -> dict[str, Any]:
    """The httpx body arguments of a call.

    Args:
        body (dict[str, Any] | None): ``{"json": ...}``, ``{"form": pairs}``,
            ``{"content": text}``, ``{"stream": [chunks]}`` or
            ``{"multipart": {"data": pairs, "files": [[name, filename,
            text, content_type]]}}``.

    Returns:
        dict[str, Any]: ``json=``, ``data=``, ``content=`` or ``files=``.
    """
    if body is None:
        return {}
    if "json" in body:
        return {"json": body["json"]}
    if "form" in body:
        data: dict[str, list[str]] = {}
        for name, value in body["form"]:
            data.setdefault(name, []).append(value)
        return {"data": data}
    if "content" in body:
        return {"content": body["content"].encode()}
    if "stream" in body:
        return {"content": _chunks(body["stream"])}
    multipart = body["multipart"]
    form: dict[str, list[str]] = {}
    for name, value in multipart["data"]:
        form.setdefault(name, []).append(value)
    files: list[tuple[str, Any]] = []
    for name, filename, text, content_type in multipart["files"]:
        if content_type is None:
            files.append((name, (filename, text.encode())))
        else:
            files.append((name, (filename, text.encode(), content_type)))
    return {"data": form, "files": files}


def _error(error: BaseException) -> dict[str, Any]:
    """Reduce a raised error to what the contract compares.

    Args:
        error (BaseException): The error.

    Returns:
        dict[str, Any]: The class name, plus the message of a
        ``CircuitOpenError`` and the status and body of an
        ``HTTPStatusError``.
    """
    outcome: dict[str, Any] = {"error": type(error).__name__}
    if isinstance(error, CircuitOpenError):
        outcome["message"] = str(error)
    if isinstance(error, httpx.HTTPStatusError):
        outcome["status"] = error.response.status_code
        outcome["body"] = error.response.content.decode("utf-8", "replace")
    return outcome


async def _call(client: HTTPClient, call: dict[str, Any], urls: dict[str, str]) -> dict[str, Any]:
    """Make one call and reduce its outcome.

    Args:
        client (HTTPClient): The client.
        call (dict[str, Any]): The call.
        urls (dict[str, str]): The placeholders to fill.

    Returns:
        dict[str, Any]: ``status`` and ``body``, ``lines`` or ``bytes``, or
        the error (with the lines read before it, for a stream).
    """
    url = call["url"].format(**urls)
    kwargs: dict[str, Any] = {**_body_kwargs(call.get("body")), "headers": dict(call.get("headers", [])) or None}
    if call.get("params") is not None:
        kwargs["params"] = call["params"]
    if call.get("timeout") is not None:
        kwargs["timeout"] = call["timeout"]
    if call["op"] == "request":
        try:
            response = await client.request(call["method"], url, **kwargs)
        except (httpx.HTTPError, CircuitOpenError) as error:
            return _error(error)
        return {"status": response.status_code, "body": response.text}
    pieces: list[str] = []
    try:
        if call["op"] == "stream":
            async for line in client.stream(call["method"], url, **kwargs):
                pieces.append(line)
        else:
            async for chunk in client.stream_bytes(call["method"], url, **kwargs):
                pieces.append(chunk.decode())
    except (httpx.HTTPError, CircuitOpenError) as error:
        return {**_error(error), "read": pieces}
    if call["op"] == "stream":
        return {"lines": pieces}
    return {"bytes": "".join(pieces)}


CLIENT_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "get_with_params_and_request_id",
        "client": {"base_url": "{base}"},
        "script": {"/items": [{"status": 200, "headers": [["content-type", "application/json"]], "body": '{"ok":true}'}]},
        "calls": [
            {"op": "request", "method": "GET", "url": "/items", "params": [["q", "a b"], ["tag", "x~*'"], ["tag", "é&="]],
             "headers": [["X-Custom", "1"]], "request_id": "req-1"},
        ],
    },
    {
        "name": "params_merge_with_the_url_query",
        "client": {},
        "script": {},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/search?a=1&b=x%20y&b=z", "params": [["b", "2"], ["c", "3"]]},
            {"op": "request", "method": "GET", "url": "{base}/search?a=1&b=x%20y"},
            {"op": "request", "method": "GET", "url": "{base}/search?keep=a+b", "params": []},
        ],
    },
    {
        "name": "base_url_merge",
        "client": {"base_url": "{base}/v1"},
        "script": {},
        "calls": [
            {"op": "request", "method": "GET", "url": "/users"},
            {"op": "request", "method": "GET", "url": "users/1"},
            {"op": "request", "method": "GET", "url": "{base}/absolute"},
            {"op": "request", "method": "GET", "url": ""},
        ],
    },
    {
        "name": "retry_then_success",
        "client": {},
        "script": {"/flaky": [{"status": 503}, {"status": 502}, {"status": 200, "body": "fine"}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/flaky"}],
    },
    {
        "name": "retry_exhausted_returns_the_last_response",
        "client": {},
        "script": {"/down": [{"status": 500, "body": "a"}, {"status": 500, "body": "b"}, {"status": 500, "body": "c"}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/down"}],
    },
    {
        "name": "client_errors_and_unlisted_statuses_are_not_retried",
        "client": {},
        "script": {"/missing": [{"status": 404, "body": "nope"}], "/unimplemented": [{"status": 501}]},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/missing"},
            {"op": "request", "method": "GET", "url": "{base}/unimplemented"},
        ],
    },
    {
        "name": "retry_after_is_ignored",
        "client": {},
        "script": {"/limited": [{"status": 429, "headers": [["retry-after", "120"]]}, {"status": 200}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/limited"}],
    },
    {
        "name": "custom_policy",
        "client": {"retry_policy": {"max_attempts": 5, "backoff_initial_seconds": 1.0, "backoff_max_seconds": 3.0, "retry_statuses": [418]}},
        "script": {"/teapot": [{"status": 418}] * 5, "/gateway": [{"status": 503}]},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/teapot"},
            {"op": "request", "method": "GET", "url": "{base}/gateway"},
        ],
    },
    {
        "name": "single_attempt_policy",
        "client": {"retry_policy": {"max_attempts": 1}},
        "script": {"/down": [{"status": 503}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/down"}],
    },
    {
        "name": "bodies",
        "client": {},
        "script": {},
        "calls": [
            {"op": "request", "method": "POST", "url": "{base}/json",
             "body": {"json": {"name": "Café ☕", "n": 1.5, "big": 1e16, "small": 1e-7, "int": 10, "list": [1, None, True], "nested": {"z": 1, "a": "\n\"\\"}}}},
            {"op": "request", "method": "POST", "url": "{base}/form", "body": {"form": [["a", "1"], ["b", "x y&z=é"], ["a", "2"]]}},
            {"op": "request", "method": "PUT", "url": "{base}/raw", "body": {"content": "raw body"}, "headers": [["Content-Type", "text/plain"]]},
            {"op": "request", "method": "PATCH", "url": "{base}/patch", "body": {"json": [1, 2]}},
            {"op": "request", "method": "DELETE", "url": "{base}/delete"},
            {"op": "request", "method": "POST", "url": "{base}/empty-form", "body": {"form": []}},
        ],
    },
    {
        "name": "multipart",
        "client": {},
        "script": {},
        "calls": [
            {"op": "request", "method": "POST", "url": "{base}/upload", "body": {"multipart": {
                "data": [["title", "Relatório \"Q1\""], ["tag", "a"]],
                "files": [
                    ["file", "notes.txt", "hello", None],
                    ["image", "photo.PNG", "png-bytes", None],
                    ["archive", "backup.tar.gz", "gz", None],
                    ["blob", "data.unknownext", "x", None],
                    ["typed", "report.pdf", "pdf", "application/x-custom"],
                    ["named", "dir\\quo\"te\r\n.txt", "q", None],
                ],
            }}},
        ],
    },
    {
        "name": "a_stream_body_is_sent_once",
        "client": {},
        "script": {"/stream-up": [{"status": 503}, {"status": 200}]},
        "calls": [{"op": "request", "method": "POST", "url": "{base}/stream-up", "body": {"stream": ["part-1;", "part-2"]}}],
    },
    {
        "name": "request_id_propagation",
        "client": {"default_headers": [["Authorization", "Bearer abc"], ["X-Default", "d"]]},
        "script": {},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/rid", "request_id": "ctx-1"},
            {"op": "request", "method": "GET", "url": "{base}/rid", "request_id": "ctx-2", "headers": [["x-request-id", "explicit"]]},
            {"op": "request", "method": "GET", "url": "{base}/rid"},
            {"op": "request", "method": "GET", "url": "{base}/rid", "headers": [["authorization", "Bearer override"], ["x-default", "e"]]},
        ],
    },
    {
        "name": "request_id_disabled",
        "client": {"propagate_request_id": False},
        "script": {},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/rid", "request_id": "ctx-1"}],
    },
    {
        "name": "request_id_custom_header",
        "client": {"request_id_header": "  X-Correlation-Id "},
        "script": {},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/rid", "request_id": "ctx-1"},
            {"op": "request", "method": "GET", "url": "{base}/rid", "request_id": "ctx-2", "headers": [["X-Request-ID", "other"]]},
        ],
    },
    {
        "name": "connect_error_is_retried",
        "client": {},
        "script": {},
        "calls": [{"op": "request", "method": "GET", "url": "{closed}/nothing"}],
    },
    {
        "name": "read_timeout_is_retried",
        "client": {"timeout": 0.2},
        "script": {"/slow": [{"status": 200, "delay": 1.0}, {"status": 200, "delay": 1.0}, {"status": 200, "body": "late"}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/slow"}],
    },
    {
        "name": "read_timeout_not_retried_when_the_policy_says_so",
        "client": {"timeout": 0.2, "retry_policy": {"retry_on_read_timeout": False}},
        "script": {"/slow": [{"status": 200, "delay": 1.0}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/slow"}],
    },
    {
        "name": "per_call_timeout",
        "client": {"timeout": 5.0},
        "script": {"/slow": [{"status": 200, "delay": 1.0}] * 3},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/slow", "timeout": 0.2}],
    },
    {
        "name": "breaker_opens_half_opens_and_closes",
        "client": {"failure_threshold": 2, "recovery_seconds": 30.0},
        "script": {
            "/svc": [{"status": 503}] * 9 + [{"status": 200, "body": "back"}] + [{"status": 503}] * 3 + [{"status": 200}],
            "/other": [{"status": 200, "body": "other host"}],
        },
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/svc"},
            {"op": "request", "method": "GET", "url": "{base}/svc"},
            {"op": "request", "method": "GET", "url": "{base}/svc"},
            {"op": "request", "method": "GET", "url": "{localhost}/other"},
            {"op": "request", "method": "GET", "url": "{base}/svc", "advance": 20.0},
            {"op": "request", "method": "GET", "url": "{base}/svc", "advance": 30.0},
            {"op": "request", "method": "GET", "url": "{base}/svc"},
            {"op": "request", "method": "GET", "url": "{base}/svc", "advance": 29.0},
            {"op": "request", "method": "GET", "url": "{base}/svc", "advance": 1.0},
            {"op": "request", "method": "GET", "url": "{base}/svc"},
            {"op": "request", "method": "GET", "url": "{base}/svc"},
        ],
    },
    {
        "name": "breaker_counts_requests_and_resets_on_success",
        "client": {"failure_threshold": 2, "retry_policy": {"max_attempts": 1}},
        "script": {"/svc": [{"status": 503}, {"status": 404}, {"status": 503}, {"status": 200}]},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/svc"}] * 4,
    },
    {
        "name": "breaker_disabled",
        "client": {"failure_threshold": 0, "retry_policy": {"max_attempts": 1}},
        "script": {"/svc": [{"status": 503}] * 4},
        "calls": [{"op": "request", "method": "GET", "url": "{base}/svc"}] * 4,
    },
    {
        "name": "connect_errors_trip_the_breaker",
        "client": {"failure_threshold": 1, "retry_policy": {"max_attempts": 2}},
        "script": {},
        "calls": [
            {"op": "request", "method": "GET", "url": "{closed}/a"},
            {"op": "request", "method": "GET", "url": "{closed}/b"},
        ],
    },
    {
        "name": "stream_lines",
        "client": {},
        "script": {"/ndjson": [{"status": 200, "chunks": [[0, "a\r"], [0, "\nb\n\nc d"], [0, "\re\x0bf\x0cg\x1ch\x1di\x1ej\x85k l"], [0, "\r"], [0, "m\r\n"], [0, "tail"]]}]},
        "calls": [{"op": "stream", "method": "GET", "url": "{base}/ndjson"}],
    },
    {
        "name": "stream_bytes",
        "client": {},
        "script": {"/audio": [{"status": 200, "chunks": [[0, "RIFF"], [0, "-data-"], [0, "end"]]}]},
        "calls": [{"op": "stream_bytes", "method": "GET", "url": "{base}/audio"}],
    },
    {
        "name": "stream_opening_is_retried",
        "client": {},
        "script": {"/ndjson": [{"status": 503}, {"status": 200, "body": "one\ntwo\n"}]},
        "calls": [{"op": "stream", "method": "POST", "url": "{base}/ndjson", "body": {"json": {"prompt": "hi"}}}],
    },
    {
        "name": "stream_status_errors",
        "client": {},
        "script": {"/missing": [{"status": 404, "body": "nope"}], "/down": [{"status": 503, "body": "x"}] * 3},
        "calls": [
            {"op": "stream", "method": "GET", "url": "{base}/missing"},
            {"op": "stream_bytes", "method": "GET", "url": "{base}/down"},
        ],
    },
    {
        "name": "stream_read_timeout_mid_stream",
        "client": {"timeout": 0.2},
        "script": {"/ndjson": [{"status": 200, "chunks": [[0, "first\n"], [1.0, "second\n"]]}]},
        "calls": [{"op": "stream", "method": "GET", "url": "{base}/ndjson"}],
    },
    {
        "name": "stream_connect_error",
        "client": {"retry_policy": {"max_attempts": 2}},
        "script": {},
        "calls": [{"op": "stream", "method": "GET", "url": "{closed}/ndjson"}],
    },
    {
        "name": "relative_path_without_slash_and_a_port",
        "client": {"base_url": "{base}"},
        "script": {},
        "calls": [{"op": "request", "method": "GET", "url": "health"}],
    },
    {
        "name": "a_dropped_connection_is_not_retried_nor_counted",
        "client": {"failure_threshold": 1},
        "script": {"/drop": [{"close": True}], "/after": [{"status": 200}]},
        "calls": [
            {"op": "request", "method": "GET", "url": "{base}/drop"},
            {"op": "request", "method": "GET", "url": "{base}/after"},
        ],
    },
    {
        "name": "a_stream_client_error_trips_the_breaker",
        "client": {"failure_threshold": 1},
        "script": {"/missing": [{"status": 404}], "/after": [{"status": 200}]},
        "calls": [
            {"op": "stream", "method": "GET", "url": "{base}/missing"},
            {"op": "request", "method": "GET", "url": "{base}/after"},
        ],
    },
]
"""``HTTPClient`` scenarios. ``{base}``, ``{localhost}`` and ``{closed}`` are
``http://127.0.0.1:<port>``, ``http://localhost:<port>`` and a port nothing
listens on. The last two scenarios are the D11 deviations of the Rust client."""


def _called_paths(scenario: dict[str, Any]) -> list[str]:
    """The paths of the fake server the calls of a scenario name.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        list[str]: The paths, those of a relative URL under ``base_url``.
    """
    prefix: str = scenario["client"].get("base_url", "").removeprefix("{base}").rstrip("/")
    paths: list[str] = []
    for call in scenario["calls"]:
        url: str = call["url"].split("?", 1)[0]
        for origin in ("{base}", "{localhost}"):
            if url.startswith(origin):
                paths.append(url.removeprefix(origin) or "/")
        if "{" not in url:
            paths.append(f"{prefix}/{url.lstrip('/')}")
    return paths


async def _run_client(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one ``HTTPClient`` scenario.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario with each call's outcome and sleeps and
        the requests the server received.
    """
    server = FakeHttp({path: [] for path in _called_paths(scenario)} | scenario["script"])
    port = await server.start()
    urls = {
        "base": f"http://127.0.0.1:{port}",
        "localhost": f"http://localhost:{port}",
        "closed": f"http://127.0.0.1:{closed_port()}",
    }
    fake = FakeTime()
    results: list[dict[str, Any]] = []
    fake_asyncio = types.SimpleNamespace(sleep=fake.sleep, Lock=asyncio.Lock)
    with (
        mock.patch.object(http_client, "asyncio", fake_asyncio),
        mock.patch.object(http_client, "time", types.SimpleNamespace(monotonic=fake.monotonic)),
        _builtin_mimetypes(),
    ):
        client = HTTPClient(**_client_kwargs(scenario["client"], urls))
        async with client:
            for call in scenario["calls"]:
                fake.now += call.get("advance", 0.0)
                fake.sleeps = []
                token = set_request_id(call["request_id"]) if call.get("request_id") else None
                try:
                    outcome = await _call(client, call, urls)
                except httpx.InvalidURL as error:
                    outcome = _error(error)
                finally:
                    if token is not None:
                        clear_request_id(token)
                results.append({"outcome": outcome, "sleeps": fake.sleeps})
    await server.stop()
    return {**scenario, "results": results, "requests": dict(sorted(server.requests.items()))}


def record_client() -> list[dict[str, Any]]:
    """Every ``HTTPClient`` scenario.

    Returns:
        list[dict[str, Any]]: The scenarios with their results.
    """
    return [asyncio.run(_run_client(scenario)) for scenario in CLIENT_SCENARIOS]


def record_http() -> dict[str, Any]:
    """Every table of the HTTP fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    defaults = RetryPolicy()
    return {
        "defaults": {
            "request_id_header": http_client.REQUEST_ID_HEADER,
            "max_attempts": defaults.max_attempts,
            "backoff_initial_seconds": defaults.backoff_initial_seconds,
            "backoff_max_seconds": defaults.backoff_max_seconds,
            "retry_statuses": sorted(defaults.retry_statuses),
            "retry_on_read_timeout": defaults.retry_on_read_timeout,
        },
        "sleep_for": record_sleep_for(),
        "async_retry": record_async_retry(),
        "egress": record_egress(),
        "client": record_client(),
    }
