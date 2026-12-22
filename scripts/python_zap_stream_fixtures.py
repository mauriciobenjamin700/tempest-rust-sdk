"""Record what the Python ``ZapStream`` does against a scripted WebSocket server.

The server is raw TCP on a loopback port, so it can break the protocol. Every
case carries its script, and ``tests/zap_stream_contract.rs`` plays the same
one to the Rust client. Run through ``scripts/python_fixtures.py``.
"""

import asyncio
import base64
import hashlib
import inspect
import json
import struct
from typing import Any

from pydantic import ValidationError
from tempest_fastapi_sdk.integrations.messaging.zap_ws import schemas as ws
from tempest_fastapi_sdk.integrations.messaging.zap_ws import stream
from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed, ConnectionClosedOK, InvalidHandshake

API_KEY: str = "fixture-api-key"
"""Made-up consumer key."""

PHONE: str = "5583999990000"
"""A made-up recipient."""

ACCEPT_GUID: str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
"""The constant RFC 6455 hashes with the key."""

SWITCH: str = (
    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
    "Sec-WebSocket-Accept: {accept}\r\n\r\n"
)
"""A right answer to the upgrade."""

LIMIT: int = 2**20
"""The largest message ``websockets`` accepts by default."""

LONG_TEXT: int = 200
"""Above it, a message is recorded by its length."""

FRAMES: dict[str, type[ws.SubscribeFrame | ws.UnsubscribeFrame | ws.SendFrame]] = {
    "subscribe": ws.SubscribeFrame,
    "unsubscribe": ws.UnsubscribeFrame,
    "send": ws.SendFrame,
}
"""The client frames by ``action``."""


def frame(opcode: int, payload: bytes, *, final: bool = True, head: int = 0) -> bytes:
    """Encode an unmasked server frame.

    Args:
        opcode (int): The frame opcode.
        payload (bytes): The payload.
        final (bool): The FIN bit.
        head (int): Extra bits of the first byte.

    Returns:
        bytes: The frame.
    """
    first: int = (0x80 if final else 0) | opcode | head
    size: int = len(payload)
    if size < 126:
        return bytes([first, size]) + payload
    if size < 2**16:
        return struct.pack("!BBH", first, 126, size) + payload
    return struct.pack("!BBQ", first, 127, size) + payload


def send(*frames: bytes) -> list[Any]:
    """The step writing ``frames`` in one go.

    Args:
        *frames (bytes): The encoded frames.

    Returns:
        list[Any]: The step.
    """
    return ["send", b"".join(frames).hex()]


def text(value: Any, **options: Any) -> bytes:
    """A text frame with ``value`` as JSON.

    Args:
        value (Any): The payload.
        **options (Any): Passed to :func:`frame`.

    Returns:
        bytes: The frame.
    """
    return frame(1, json.dumps(value).encode(), **options)


def close(code: int | None, reason: str = "") -> bytes:
    """A close frame.

    Args:
        code (int | None): The close code, if any.
        reason (str): The reason.

    Returns:
        bytes: The frame.
    """
    return frame(8, b"" if code is None else struct.pack("!H", code) + reason.encode())


def error_of_size(size: int, *, opcode: int = 1, final: bool = True) -> list[list[Any]]:
    """The steps writing an ``error`` frame of exactly ``size`` bytes.

    Args:
        size (int): The payload size.
        opcode (int): The frame opcode.
        final (bool): The FIN bit.

    Returns:
        list[list[Any]]: The steps.
    """
    before: bytes = b'{"type": "error", "message": "'
    after: bytes = b'"}'
    fill: int = size - len(before) - len(after)
    head: bytes = struct.pack("!BBQ", (0x80 if final else 0) | opcode, 127, size)
    return [["send", (head + before).hex()], ["fill", "61", fill], ["send", after.hex()]]


class Server:
    """One scripted connection."""

    def __init__(self, answer: str, steps: list[list[Any]], other: str = "") -> None:
        """Initialize.

        Args:
            answer (str): The HTTP answer; ``{accept}`` and ``{other}`` are
                filled in.
            steps (list[list[Any]]): What to do after it.
            other (str): The address of a second server.
        """
        self.answer: str = answer
        self.steps: list[list[Any]] = steps
        self.other: str = other
        self.request: dict[str, Any] | None = None
        self.frames: list[list[Any]] = []
        self.unexpected: list[str] = []
        self.done: asyncio.Event = asyncio.Event()

    async def finish(self) -> None:
        """Wait for the script to end.

        Raises:
            RuntimeError: After anything but one WebSocket handshake: the
                other request came from another process.
        """
        await self.done.wait()
        if self.unexpected or self.request is None:
            raise RuntimeError(f"requests outside the script: {self.unexpected}")

    async def _read_frame(self, reader: asyncio.StreamReader) -> None:
        """Read and keep one client frame.

        Args:
            reader (asyncio.StreamReader): The connection.
        """
        first, second = await reader.readexactly(2)
        size: int = second & 0x7F
        if size == 126:
            (size,) = struct.unpack("!H", await reader.readexactly(2))
        assert second & 0x80, "a client frame is masked"
        mask: bytes = await reader.readexactly(4)
        payload: bytes = bytes(byte ^ mask[index % 4] for index, byte in enumerate(await reader.readexactly(size)))
        opcode: int = first & 0x0F
        if opcode == 8:
            self.frames.append([opcode, struct.unpack("!H", payload[:2])[0] if payload else None])
        else:
            self.frames.append([opcode, payload.decode()])

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """Play the script.

        Args:
            reader (asyncio.StreamReader): What the client sends.
            writer (asyncio.StreamWriter): What it receives.
        """
        try:
            head: list[str] = (await reader.readuntil(b"\r\n\r\n")).decode().split("\r\n")
            headers: dict[str, str] = {}
            for line in filter(None, head[1:]):
                name, _, value = line.partition(": ")
                key: str = name.lower()
                headers[key] = f"{headers[key]}, {value}" if key in headers else value
            if self.request is not None or "sec-websocket-key" not in headers:
                self.unexpected.append(head[0])
                return
            token: str = headers["sec-websocket-key"]
            assert len(base64.b64decode(token)) == 16
            headers["sec-websocket-key"] = "<key>"
            headers["host"] = "<host>"
            headers.pop("user-agent")
            self.request = {"line": head[0], "headers": dict(sorted(headers.items()))}
            accept: str = base64.b64encode(hashlib.sha1((token + ACCEPT_GUID).encode()).digest()).decode()
            answer: str = self.answer.replace("{accept}", accept).replace("{other}", self.other)
            writer.write(answer.encode())
            for step in self.steps:
                if step[0] == "send":
                    writer.write(bytes.fromhex(step[1]))
                elif step[0] == "fill":
                    writer.write(bytes.fromhex(step[1]) * step[2])
                elif step[0] == "read":
                    await self._read_frame(reader)
            await writer.drain()
        finally:
            writer.close()
            self.done.set()


def _ended(error: ConnectionClosed) -> dict[str, Any]:
    """A closed connection as an event.

    Args:
        error (ConnectionClosed): The exception.

    Returns:
        dict[str, Any]: The event.
    """
    return {
        "closed": str(error),
        "ok": isinstance(error, ConnectionClosedOK),
        "received": error.rcvd and int(error.rcvd.code),
        "sent": error.sent and int(error.sent.code),
    }


def _received(value: Any) -> dict[str, Any]:
    """A frame as an event.

    Args:
        value (Any): The parsed frame.

    Returns:
        dict[str, Any]: The event.
    """
    body: dict[str, Any] = value.model_dump(mode="json", by_alias=True)
    if len(body.get("message", "")) > LONG_TEXT:
        return {"message_length": len(body["message"])}
    return {"frame": body}


async def _act(client: stream.ZapStream, action: list[Any]) -> list[dict[str, Any]]:
    """Run one client action.

    Args:
        client (stream.ZapStream): The connected client.
        action (list[Any]): ``receive``, ``iterate`` or ``send`` with a body.

    Returns:
        list[dict[str, Any]]: What it gave.
    """
    events: list[dict[str, Any]] = []
    try:
        if action[0] == "send":
            await client.send(FRAMES[action[1]["action"]].model_validate(action[1]))  # type: ignore[arg-type]
            events.append({"sent": True})
        elif action[0] == "receive":
            events.append(_received(await client.receive()))
        else:
            async for value in client:
                events.append(_received(value))
            events.append({"end": True})
    except ConnectionClosed as error:
        events.append(_ended(error))
    except stream.ZapStreamFrameError as error:
        events.append({"unknown": str(error)})
    except ValidationError:
        events.append({"invalid": True})
    except json.JSONDecodeError:
        events.append({"json": True})
    return events


ACK: dict[str, Any] = {"type": "ack", "event": "subscribed", "room": "*"}
"""The answer to a subscription."""

MESSAGE: dict[str, Any] = {
    "type": "message",
    "payload": {
        "remoteJid": f"{PHONE}@s.whatsapp.net",
        "messageId": "A1",
        "direction": "incoming",
        "text": "olá 🎉",
        "mediaType": None,
        "timestamp": "2026-01-02T03:04:05.000Z",
    },
}
"""A message of a followed room."""

BYE: list[list[Any]] = [["read"], send(close(1000))]
"""Answer the client's close."""


def _conversations() -> list[dict[str, Any]]:
    """The scripts after a right handshake.

    Returns:
        list[dict[str, Any]]: ``name``, ``steps`` and ``actions``.
    """
    message: bytes = json.dumps(MESSAGE).encode()
    receive: list[Any] = ["receive"]
    iterate: list[Any] = ["iterate"]
    broken: dict[str, bytes] = {
        "masked frame": bytes([0x81, 0x82, 1, 2, 3, 4, 1, 2]),
        "reserved bit": text(ACK, head=0x40),
        "unknown opcode": frame(3, b"x"),
        "unexpected continuation": frame(0, b"x"),
        "text inside a fragmented message": text("a", final=False) + text("b"),
        "ping above 125 bytes": frame(9, b"x" * 126),
        "fragmented ping": frame(9, b"x", final=False),
        "text that is not UTF-8": frame(1, b"\xc3\x28"),
        "close code out of range": close(999),
        "close with one byte": frame(8, b"x"),
    }
    return [
        {
            "name": "conversation",
            "steps": [["read"], send(text(ACK)), send(text(MESSAGE)), ["read"], send(text({**ACK, "event": "accepted"})), *BYE],
            "actions": [
                ["send", {"action": "subscribe", "room": "*"}],
                receive,
                receive,
                ["send", {"action": "send", "room": PHONE, "text": "olá 🎉"}],
                receive,
            ],
        },
        {
            "name": "fragments with a ping between them",
            "steps": [
                send(frame(1, message[:70], final=False), frame(9, b"hi"), frame(0, message[70:71], final=False)),
                send(frame(0, message[71:])),
                ["read"],
                *BYE,
            ],
            "actions": [receive],
        },
        {
            "name": "pings and a stray pong",
            "steps": [send(frame(9, b"")), ["read"], send(frame(9, b"abc"), frame(10, b"zz"), text(ACK)), ["read"], *BYE],
            "actions": [receive],
        },
        {"name": "binary frame", "steps": [send(frame(2, message)), *BYE], "actions": [receive]},
        {
            "name": "unreadable frames keep the connection",
            "steps": [
                send(text({"type": "presence", "who": 1}), text({"type": "ack"}), frame(1, b"nope"), frame(1, b""), text(ACK)),
                *BYE,
            ],
            "actions": [receive, receive, receive, receive, receive],
        },
        {
            "name": "the gateway goes away",
            "steps": [send(text(ACK), close(1001, "restarting")), ["read"]],
            "actions": [iterate, iterate, receive, ["send", {"action": "subscribe", "room": "*"}]],
        },
        {"name": "normal close", "steps": [send(close(1000)), ["read"]], "actions": [receive, iterate]},
        {"name": "close without a code", "steps": [send(close(None)), ["read"]], "actions": [iterate, receive]},
        {"name": "refused after the upgrade", "steps": [send(text(ACK), close(4401, "revoked")), ["read"]], "actions": [iterate]},
        {"name": "registered code", "steps": [send(close(3000)), ["read"]], "actions": [receive]},
        {"name": "policy violation", "steps": [send(close(1008, "slow down")), ["read"]], "actions": [receive]},
        {
            "name": "close inside a fragmented message",
            "steps": [send(frame(1, message[:20], final=False), close(1000)), ["read"]],
            "actions": [iterate, receive],
        },
        {"name": "dropped connection", "steps": [send(text(ACK))], "actions": [iterate]},
        {"name": "dropped inside a frame", "steps": [send(text(ACK)[:-3])], "actions": [iterate]},
        {"name": "message at the limit", "steps": [*error_of_size(LIMIT), *BYE], "actions": [receive]},
        {"name": "message above the limit", "steps": [*error_of_size(LIMIT + 1), ["read"]], "actions": [receive, receive]},
        {
            "name": "fragments above the limit",
            "steps": [
                ["send", struct.pack("!BBQ", 0x01, 127, LIMIT).hex()],
                ["fill", "61", LIMIT],
                send(frame(0, b"a")),
                ["read"],
            ],
            "actions": [receive],
        },
        *({"name": name, "steps": [send(wire), ["read"]], "actions": [receive]} for name, wire in broken.items()),
    ]


def _handshakes() -> list[dict[str, Any]]:
    """The answers to the upgrade, and the arguments of the client.

    Returns:
        list[dict[str, Any]]: ``name``, ``answer``, ``path`` and
        ``extra_headers``.
    """
    refusal: str = "HTTP/1.1 {} Nope\r\nContent-Length: 2\r\n\r\nno"
    ok: dict[str, Any] = {"answer": SWITCH, "steps": BYE}
    return [
        {"name": "plain", **ok},
        {"name": "path and query", "path": "/a/ws?room=1", **ok},
        {"name": "no path", "path": "", **ok},
        {"name": "credentials", "credentials": "user:pass@", **ok},
        {"name": "extra headers", "extra_headers": [["X-Trace", "abc"]], **ok},
        {"name": "extra replaces the key", "extra_headers": [["x-api-key", "other"]], **ok},
        {"name": "unauthorized", "answer": refusal.format(401)},
        {"name": "forbidden", "answer": refusal.format(403)},
        {"name": "not upgraded", "answer": refusal.format(200)},
        {"name": "server error", "answer": refusal.format(500)},
        {"name": "redirect without a location", "answer": refusal.format(302)},
        {"name": "wrong accept", "answer": SWITCH.replace("{accept}", "bm9wZQ==")},
        {"name": "no accept", "answer": SWITCH.replace("Sec-WebSocket-Accept: {accept}\r\n", "")},
        {"name": "no upgrade", "answer": SWITCH.replace("Upgrade: websocket\r\n", "", 1)},
        {"name": "another upgrade", "answer": SWITCH.replace("Upgrade: websocket", "Upgrade: h2c")},
        {"name": "no connection", "answer": SWITCH.replace("Connection: Upgrade\r\n", "")},
        {"name": "another connection", "answer": SWITCH.replace("Connection: Upgrade", "Connection: close")},
        {"name": "case and lists", "steps": BYE, "answer": SWITCH.replace("Connection: Upgrade", "connection: keep-alive, UPGRADE").replace("websocket", "WebSocket")},
        {"name": "unknown extension", "answer": SWITCH.replace("\r\n\r\n", "\r\nSec-WebSocket-Extensions: x-zip\r\n\r\n")},
        {"name": "subprotocol", "answer": SWITCH.replace("\r\n\r\n", "\r\nSec-WebSocket-Protocol: chat\r\n\r\n")},
    ]


async def _run(case: dict[str, Any], other: str = "") -> dict[str, Any]:
    """Play one case.

    Args:
        case (dict[str, Any]): The script.
        other (str): The address of a second server.

    Returns:
        dict[str, Any]: The script with what happened.
    """
    server: Server = Server(case.get("answer", SWITCH), case.get("steps", []), other)
    listener: asyncio.Server = await asyncio.start_server(server.handle, "127.0.0.1", 0)
    port: int = listener.sockets[0].getsockname()[1]
    client: stream.ZapStream = stream.ZapStream(
        url=f"ws://{case.get('credentials', '')}127.0.0.1:{port}{case.get('path', '/ws')}",
        x_api_key=API_KEY,
        extra_headers=dict(case.get("extra_headers", [])),
    )
    events: list[dict[str, Any]] = []
    error: str | None = None
    try:
        async with client:
            for action in case.get("actions", []):
                events.extend(await _act(client, action))
    except InvalidHandshake as refused:
        error = str(refused)
    await server.finish()
    listener.close()
    return {**case, "request": server.request, "error": error, "events": events, "frames": server.frames}


async def _redirect() -> dict[str, Any]:
    """A redirect to another origin, which Python follows with the key.

    Returns:
        dict[str, Any]: The answer and the request each server got.
    """
    second: Server = Server(SWITCH, BYE)
    listener: asyncio.Server = await asyncio.start_server(second.handle, "127.0.0.1", 0)
    port: int = listener.sockets[0].getsockname()[1]
    case: dict[str, Any] = {
        "answer": "HTTP/1.1 302 Found\r\nLocation: ws://{other}/ws\r\nContent-Length: 0\r\n\r\n",
        "extra_headers": [["Authorization", "Bearer made-up"]],
    }
    first: dict[str, Any] = await _run(case, f"127.0.0.1:{port}")
    await second.finish()
    listener.close()
    return {**case, "request": first["request"], "second_request": second.request}


async def _uris() -> list[dict[str, str]]:
    """URLs refused before any connection.

    Returns:
        list[dict[str, str]]: ``url`` and ``message``.
    """
    found: list[dict[str, str]] = []
    for url in ("http://127.0.0.1/ws", "ws://127.0.0.1/ws#room", "127.0.0.1:3000/ws"):
        try:
            async with stream.ZapStream(url=url, x_api_key=API_KEY):
                raise AssertionError(url)
        except ValueError as error:
            found.append({"url": url, "message": str(error)})
        except Exception as error:
            found.append({"url": url, "message": str(error)})
    return found


async def _record() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: The fixture.
    """
    defaults: dict[str, inspect.Parameter] = dict(inspect.signature(connect.__init__).parameters)
    names: tuple[str, ...] = (
        "open_timeout",
        "ping_interval",
        "ping_timeout",
        "close_timeout",
        "max_size",
        "max_queue",
        "compression",
    )
    return {
        "api_key": API_KEY,
        "defaults": {name: defaults[name].default for name in names},
        "uris": await _uris(),
        "handshakes": [await _run(case) for case in _handshakes()],
        "conversations": [await _run(case) for case in _conversations()],
        "redirect": await _redirect(),
    }


def record_zap_stream() -> dict[str, Any]:
    """Record ``zap_stream.json``.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
