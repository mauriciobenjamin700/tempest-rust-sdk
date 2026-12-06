"""Record the Python SDK's game rooms for the Rust ``rooms`` contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/rooms.json``. Every scenario
starts ``serve_game_rooms_tcp`` on a free port and drives raw TCP clients
through a list of steps; after each step it records, per client, every
frame the server sent since the step before. Sections:

- ``frames``: ``encode_frame`` of a few payloads.
- ``policy_errors``: the ``ValueError`` of each ``RoomPolicy`` out of range.
- ``scenarios``: the steps and the inboxes.

Determinism. Room codes, guest player ids and resume tokens are random:
every value the server hands out is replaced in the record by a
placeholder (``$code0``, ``$player0``, ``$token0``, numbered in order of
first appearance), and a step refers to them by the same names. The
server's ``{"type": "ping"}`` is dropped from the inboxes (how many
arrive depends on timing) and its presence is recorded by the heartbeat
scenario alone. After a step, each open client sends ``echo`` with a
unique ``t`` and reads until it comes back: the server handles one
connection's frames in order and writes to the other clients before it
answers, so the inbox up to that echo is complete. A step that only the
server notices later (a dropped socket, a grace window) sleeps first.
Frames are recorded as the raw JSON text, so the byte-level encoding
(``ensure_ascii``, float ``repr``, key order) is part of the contract.
"""

import asyncio
import json
from typing import Any

from tempest_fastapi_sdk.rooms import (
    FRAME_BINARY,
    FRAME_JSON,
    RoomIdentity,
    RoomPolicy,
    RoomRegistry,
    encode_frame,
    read_frame,
    serve_game_rooms_tcp,
)

IDENTITIES: dict[str, tuple[str, str]] = {
    "tok-alice": ("user-alice", "Alice"),
    "tok-bob": ("user-bob", ""),
    "tok-carol": ("user-carol", "  Carol\x07 \n Q.  "),
}
"""Tokens the identity resolver of the identified scenarios accepts."""

SYNC_TIMEOUT: float = 5.0
"""Seconds a client waits for its own echo before the recorder gives up."""


async def resolve_identity(token: str) -> RoomIdentity | None:
    """The identity resolver of the identified scenarios.

    Args:
        token (str): The bearer token.

    Returns:
        RoomIdentity | None: The identity, or ``None``.
    """
    found = IDENTITIES.get(token)
    return None if found is None else RoomIdentity(player_id=found[0], name=found[1])


def _step_send(client: int, message: Any) -> dict[str, Any]:
    """A step that sends one JSON control frame.

    Args:
        client (int): The client index.
        message (Any): The message; ``$name`` strings are substituted.

    Returns:
        dict[str, Any]: The step.
    """
    return {"client": client, "send": message}


def _send(client: int, kind: str, *, sleep: float | None = None, **fields: Any) -> dict[str, Any]:
    """A step that sends ``{"type": kind, **fields}``.

    Args:
        client (int): The client index.
        kind (str): The message type.
        sleep (float | None): Seconds to wait before collecting the inboxes.
        **fields (Any): The other fields.

    Returns:
        dict[str, Any]: The step.
    """
    step = _step_send(client, {"type": kind, **fields})
    if sleep is not None:
        step["sleep"] = sleep
    return step


SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "lobby_relay_and_leave",
        "policy": {},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"connect": 2},
            _send(0, "create", name="  Ana\tMaria  ", version="1"),
            _send(1, "join", code="$code0", name="Bruno"),
            _send(2, "join", code="$code0_lower"),
            _send(0, "send", data={"move": [1, 2], "f": 1.5, "big": 1e20, "neg": -0.0, "s": "ação 😀", "n": None}),
            _send(1, "send", data="só texto", to="$player0"),
            _send(1, "send", data=7, to="nobody"),
            _send(1, "send", data=1, to=3),
            _send(1, "send"),
            {"client": 0, "binary": [255, 1, 2, 3]},
            {"client": 1, "binary": [0, 9]},
            {"client": 1, "binary": [3, 9]},
            {"client": 1, "binary": [200]},
            {"client": 1, "binary": []},
            _send(1, "start"),
            _send(0, "start"),
            _send(0, "end"),
            _send(0, "echo", t={"x": [1, 2.0]}),
            _send(0, "echo"),
            _send(0, "leave"),
            _send(0, "send", data=1),
            _send(0, "leave"),
            _send(2, "leave"),
            _send(1, "leave"),
            _send(1, "join", code="$code0"),
        ],
    },
    {
        "name": "protocol_errors",
        "policy": {},
        "steps": [
            {"connect": 0},
            {"client": 0, "raw_json": "not json"},
            {"client": 0, "raw_json": "[1, 2]"},
            {"client": 0, "raw_json": "{\"type\": 5}"},
            {"client": 0, "raw_json": "{\"no\": \"type\"}"},
            {"client": 0, "raw_json": "{\"type\": \"dance\\u00e7\"}"},
            {"client": 0, "raw_json": "{\"type\": \"pong\"}"},
            {"client": 0, "raw_json": "{\"type\": \"echo\", \"t\": NaN}"},
            {"client": 0, "raw_bytes_hex": "ff", "kind": FRAME_JSON},
            {"client": 0, "raw_bytes_hex": "", "kind": 7},
            {"client": 0, "binary": [255, 1]},
            _send(0, "send", data=1),
            _send(0, "start"),
            _send(0, "end"),
            _send(0, "leave"),
            _send(0, "join"),
            _send(0, "join", code=""),
            _send(0, "join", code=5),
            _send(0, "join", code="ZZZZ"),
            _send(0, "resume", code="ZZZZ"),
            _send(0, "resume", code="ZZZZ", player_id="p", resume_token="t"),
            _send(0, "create", name=["x"], version=3),
            _send(0, "create"),
            _send(0, "join", code="$code0"),
            _send(0, "create"),
            _send(0, "resume", code="$code0", player_id="$player0", resume_token="$token0"),
        ],
    },
    {
        "name": "full_room_versions_and_match_lock",
        "policy": {"max_players": 2, "protocol_version": "2.0", "code_length": 6, "max_name_length": 3},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"connect": 2},
            _send(0, "create"),
            _send(0, "create", version="1.0"),
            _send(0, "create", version="2.0", name="Abcdef"),
            _send(1, "join", code="$code0", version="2.0", name="ab cd"),
            _send(2, "join", code="$code0", version="2.0"),
            _send(2, "join", code="$code0", version="9"),
            _send(1, "leave"),
            _send(0, "start"),
            _send(2, "join", code="$code0", version="2.0"),
            _send(0, "end"),
            _send(2, "join", code="$code0", version="2.0", name="ééxyz"),
        ],
    },
    {
        "name": "unlocked_match_and_server_full",
        "policy": {"lock_when_playing": False, "max_rooms": 1},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"connect": 2},
            _send(0, "create"),
            _send(0, "start"),
            _send(1, "join", code="$code0"),
            _send(2, "create"),
        ],
    },
    {
        "name": "allowed_types_and_rate_limit",
        "policy": {"allowed_message_types": ["move", "chat"], "messages_per_second": 0.001, "burst": 2},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            _send(0, "create"),
            _send(1, "join", code="$code0"),
            _send(0, "send", data={"type": "jump"}),
            _send(0, "send", data="move"),
            _send(0, "send", data={"kind": "move"}),
            _send(0, "send", data={"type": 1}),
            _send(0, "send", data={"type": "move", "x": 1}),
            _send(0, "send", data={"type": "chat", "text": "oi"}, to="$player1"),
            _send(0, "send", data={"type": "move", "x": 2}),
            _send(0, "send", data={"type": "move", "x": 3}),
            {"client": 0, "binary": [255, 7]},
            _send(1, "send", data={"type": "chat"}),
        ],
    },
    {
        "name": "disconnect_resume_and_replace",
        "policy": {"reconnect_grace_seconds": 30.0},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            _send(0, "create", name="Host"),
            _send(1, "join", code="$code0", name="Guest"),
            {"drop": 0, "sleep": 0.3},
            {"connect": 2},
            _send(2, "resume", code="$code0", player_id="$player0", resume_token="wrong"),
            _send(2, "resume", code="$code0", player_id="nobody", resume_token="$token0"),
            _send(2, "resume", code="$code0", player_id="$player0", resume_token="$token0"),
            {"connect": 3},
            _send(3, "resume", code="$code0", player_id="$player0", resume_token="$token0", sleep=0.3),
            _send(3, "send", data="back"),
            _send(1, "binary_probe"),
        ],
    },
    {
        "name": "grace_expiry_moves_the_host",
        "policy": {"reconnect_grace_seconds": 0.4},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"connect": 2},
            _send(0, "create"),
            _send(1, "join", code="$code0"),
            _send(2, "join", code="$code0"),
            {"drop": 1, "sleep": 0.2},
            {"drop": 0, "sleep": 1.0},
            {"connect": 3},
            _send(3, "resume", code="$code0", player_id="$player0", resume_token="$token0"),
            _send(3, "join", code="$code0"),
        ],
    },
    {
        "name": "zero_grace_removes_at_once",
        "policy": {"reconnect_grace_seconds": 0.0},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            _send(0, "create"),
            _send(1, "join", code="$code0"),
            {"drop": 0, "sleep": 0.3},
            {"drop": 1, "sleep": 0.3},
            {"connect": 2},
            _send(2, "join", code="$code0"),
        ],
    },
    {
        "name": "identified_players",
        "policy": {"reconnect_grace_seconds": 30.0},
        "identities": True,
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"connect": 2},
            {"connect": 3},
            _send(0, "create"),
            _send(0, "create", token=7),
            _send(0, "create", token="bad"),
            _send(0, "create", token=""),
            _send(0, "create", token="tok-alice", name="ignored"),
            _send(1, "join", code="$code0", token="tok-bob"),
            _send(2, "join", code="$code0", token="tok-carol"),
            _send(0, "start"),
            _send(3, "join", code="$code0", token="tok-alice", sleep=0.3),
            _send(3, "send", data="me again"),
            _send(1, "leave"),
            _send(1, "join", code="$code0", token="tok-alice"),
        ],
    },
    {
        "name": "heartbeat_and_frame_limit",
        "policy": {},
        "server": {"heartbeat_seconds": 0.1, "heartbeat_timeout_seconds": 0.35, "max_frame_bytes": 64},
        "steps": [
            {"connect": 0},
            {"connect": 1},
            {"client": 1, "raw_header": [65, FRAME_JSON], "sleep": 0.1},
            {"client": 0, "raw_json": "{\"type\": \"pong\"}"},
            {"idle": 0, "sleep": 0.8},
        ],
    },
]
"""The scenarios, each on a fresh registry and server."""

SERVER_ERRORS: list[dict[str, float]] = [
    {"heartbeat_seconds": 1.0, "heartbeat_timeout_seconds": 1.0},
    {"heartbeat_seconds": 2.0, "heartbeat_timeout_seconds": 1.0},
]
"""``serve_game_rooms_tcp`` arguments it refuses."""

POLICY_ERRORS: list[dict[str, Any]] = [
    {"max_players": 1},
    {"max_players": 255},
    {"max_players": 254},
    {"reconnect_grace_seconds": -0.1},
    {"messages_per_second": 0},
    {"burst": 0},
    {"max_rooms": 0},
    {"code_length": 3},
    {"code_length": 13},
    {"max_name_length": 0},
]
"""``RoomPolicy`` arguments, most of them out of range."""


class Recorder:
    """Drives one scenario and names every random value it sees.

    Attributes:
        names (dict[str, str]): Random value to placeholder.
        values (dict[str, str]): Placeholder to random value.
    """

    def __init__(self, port: int) -> None:
        """Start without clients.

        Args:
            port (int): The server's port.
        """
        self.port: int = port
        self.clients: dict[int, tuple[asyncio.StreamReader, asyncio.StreamWriter]] = {}
        self.closed: set[int] = set()
        self.names: dict[str, str] = {}
        self.values: dict[str, str] = {}
        self.counters: dict[str, int] = {"code": 0, "player": 0, "token": 0}
        self.sync: int = 0
        self.pinged: set[int] = set()

    def _name(self, kind: str, value: str) -> None:
        """Give ``value`` a placeholder the first time it shows up.

        Args:
            kind (str): ``code``, ``player`` or ``token``.
            value (str): The random value.
        """
        if value in self.names or value.startswith("user-"):
            return
        name = f"${kind}{self.counters[kind]}"
        self.counters[kind] += 1
        self.names[value] = name
        self.values[name] = value

    def learn(self, message: Any) -> None:
        """Name the random values of a ``welcome``.

        Args:
            message (Any): A decoded frame.
        """
        if isinstance(message, dict) and message.get("type") == "welcome":
            self._name("code", message["room"]["code"])
            self._name("player", message["player_id"])
            self._name("token", message["resume_token"])
            for player in message["room"]["players"]:
                self._name("player", player["player_id"])
        if isinstance(message, dict) and message.get("type") == "player_joined":
            self._name("player", message["player"]["player_id"])

    def normalize(self, text: str) -> str:
        """Replace every known random value with its placeholder.

        Args:
            text (str): A raw frame.

        Returns:
            str: The frame with placeholders.
        """
        for value in sorted(self.names, key=len, reverse=True):
            text = text.replace(value, self.names[value])
        return text

    def substitute(self, value: Any) -> Any:
        """Put the random values back into a step's message.

        Args:
            value (Any): A message, or part of one.

        Returns:
            Any: The message the client sends.
        """
        if isinstance(value, str) and value.startswith("$"):
            if value.endswith("_lower"):
                return self.values[value[: -len("_lower")]].lower()
            return self.values[value]
        if isinstance(value, dict):
            return {key: self.substitute(item) for key, item in value.items()}
        if isinstance(value, list):
            return [self.substitute(item) for item in value]
        return value

    async def connect(self, index: int) -> None:
        """Open client ``index``.

        Args:
            index (int): The client index.
        """
        self.clients[index] = await asyncio.open_connection("127.0.0.1", self.port)

    async def write(self, index: int, frame: bytes) -> None:
        """Write raw bytes on client ``index``.

        Args:
            index (int): The client index.
            frame (bytes): The bytes.
        """
        writer = self.clients[index][1]
        writer.write(frame)
        await writer.drain()

    async def drain(self, index: int, until: str | None) -> list[Any]:
        """Read client ``index`` until its echo ``until`` returns, or EOF.

        Args:
            index (int): The client index.
            until (str | None): The echo ``t``; ``None`` reads to EOF.

        Returns:
            list[Any]: The frames, normalized.
        """
        reader = self.clients[index][0]
        frames: list[Any] = []
        while True:
            try:
                kind, payload = await asyncio.wait_for(read_frame(reader), SYNC_TIMEOUT)
            except asyncio.IncompleteReadError:
                self.closed.add(index)
                frames.append({"eof": True})
                return frames
            if kind == FRAME_BINARY:
                frames.append({"binary": list(payload)})
                continue
            text = payload.decode()
            message = json.loads(text)
            if message == {"type": "ping"}:
                self.pinged.add(index)
                continue
            if until is not None and message == {"type": "echo", "t": until}:
                return frames
            self.learn(message)
            frames.append({"json": self.normalize(text)})

    async def settle(self, first: int | None) -> dict[str, list[Any]]:
        """Collect every open client's inbox, the acting client's first.

        The acting client's echo comes back only after the server handled
        its step, writes to the other clients included; their own echoes
        then follow those writes on their streams.

        Args:
            first (int | None): The client that acted in the step.

        Returns:
            dict[str, list[Any]]: Client index to the frames it got.
        """
        inbox: dict[str, list[Any]] = {}
        order = sorted(self.clients, key=lambda index: (index != first, index))
        for index in order:
            if index in self.closed:
                continue
            self.sync += 1
            token = f"sync-{self.sync}"
            try:
                await self.write(index, encode_frame(FRAME_JSON, json.dumps({"type": "echo", "t": token}).encode()))
            except ConnectionError:
                pass
            frames = await self.drain(index, token)
            if frames:
                inbox[str(index)] = frames
        return dict(sorted(inbox.items()))


def _policy(spec: dict[str, Any]) -> RoomPolicy:
    """Build the scenario's policy.

    Args:
        spec (dict[str, Any]): The policy fields.

    Returns:
        RoomPolicy: The policy.
    """
    fields = dict(spec)
    if "allowed_message_types" in fields:
        fields["allowed_message_types"] = frozenset(fields["allowed_message_types"])
    return RoomPolicy(**fields)


async def _run_step(recorder: Recorder, step: dict[str, Any]) -> None:
    """Perform one step.

    Args:
        recorder (Recorder): The scenario's recorder.
        step (dict[str, Any]): The step.
    """
    if "connect" in step:
        await recorder.connect(step["connect"])
    elif "drop" in step:
        writer = recorder.clients[step["drop"]][1]
        writer.close()
        recorder.closed.add(step["drop"])
    elif "idle" in step:
        pass
    elif "send" in step:
        message = recorder.substitute(step["send"])
        await recorder.write(step["client"], encode_frame(FRAME_JSON, json.dumps(message).encode()))
    elif "binary" in step:
        await recorder.write(step["client"], encode_frame(FRAME_BINARY, bytes(step["binary"])))
    elif "raw_json" in step:
        await recorder.write(step["client"], encode_frame(FRAME_JSON, step["raw_json"].encode()))
    elif "raw_bytes_hex" in step:
        await recorder.write(step["client"], encode_frame(step["kind"], bytes.fromhex(step["raw_bytes_hex"])))
    elif "raw_header" in step:
        length, kind = step["raw_header"]
        await recorder.write(step["client"], length.to_bytes(4, "big") + bytes([kind]))
    if "sleep" in step:
        await asyncio.sleep(step["sleep"])


async def _record_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one scenario.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario with each step's inboxes.
    """
    registry = RoomRegistry(
        _policy(scenario["policy"]),
        identity_resolver=resolve_identity if scenario.get("identities") else None,
    )
    server = await serve_game_rooms_tcp(registry, port=0, **scenario.get("server", {}))
    recorder = Recorder(server.sockets[0].getsockname()[1])
    steps: list[dict[str, Any]] = []
    try:
        for step in scenario["steps"]:
            await _run_step(recorder, step)
            steps.append({**step, "inbox": await recorder.settle(step.get("client"))})
    finally:
        for _, writer in recorder.clients.values():
            writer.close()
        server.close()
        await server.wait_closed()
    result: dict[str, Any] = {**scenario, "steps": steps, "room_count": registry.room_count}
    if "server" in scenario:
        result["pinged"] = 0 in recorder.pinged
    return result


def _server_error(arguments: dict[str, float]) -> dict[str, Any]:
    """Record the refusal of ``serve_game_rooms_tcp``.

    Args:
        arguments (dict[str, float]): The heartbeat arguments.

    Returns:
        dict[str, Any]: The arguments and the error message.
    """

    async def start() -> str | None:
        """Try to start the server.

        Returns:
            str | None: The error message, or ``None``.
        """
        try:
            server = await serve_game_rooms_tcp(RoomRegistry(), port=0, **arguments)
        except ValueError as error:
            return str(error)
        server.close()
        return None

    return {**arguments, "error": asyncio.run(start())}


def _policy_error(fields: dict[str, Any]) -> dict[str, Any]:
    """Record the refusal of a ``RoomPolicy``.

    Args:
        fields (dict[str, Any]): The policy fields.

    Returns:
        dict[str, Any]: The fields and the error message (``None`` when valid).
    """
    try:
        RoomPolicy(**fields)
    except ValueError as error:
        return {"fields": fields, "error": str(error)}
    return {"fields": fields, "error": None}


def record_rooms() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture document.
    """
    frames = [
        {"kind": FRAME_JSON, "payload_hex": b'{"type":"ping"}'.hex()},
        {"kind": FRAME_BINARY, "payload_hex": "ff0102"},
        {"kind": FRAME_BINARY, "payload_hex": ""},
    ]
    for frame in frames:
        frame["frame_hex"] = encode_frame(frame["kind"], bytes.fromhex(frame["payload_hex"])).hex()
    scenarios = [asyncio.run(_record_scenario(scenario)) for scenario in SCENARIOS]
    return {
        "frames": frames,
        "policy_errors": [_policy_error(fields) for fields in POLICY_ERRORS],
        "server_errors": [_server_error(arguments) for arguments in SERVER_ERRORS],
        "identities": {token: list(identity) for token, identity in IDENTITIES.items()},
        "scenarios": scenarios,
    }
