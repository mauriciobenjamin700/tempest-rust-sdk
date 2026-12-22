"""Shared pieces of the Web Push and push recorders.

Imported by ``scripts/python_webpush_fixtures.py`` and
``scripts/python_push_fixtures.py``:

* :class:`FakePushServer`, a scripted HTTP/1.1 server in the event loop that
  records every request with its body in base64 (an encrypted Web Push body
  is binary). The Rust tests run the same server
  (``tests/push_support/mod.rs``).
* The fixed key material: the VAPID key, the browser's key and auth secret,
  and the ephemeral key and salt every encryption uses, so the encrypted
  body is the same on both sides.
* :func:`fake_session`, the ``requests`` session the dispatcher sends
  through: the same request, sent to the fake server instead of the public
  address the egress check pinned.
"""

import asyncio
import base64
import hashlib
from typing import Any
from urllib.parse import urlsplit, urlunsplit

import requests
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec

IGNORED_HEADERS: frozenset[str] = frozenset({"host", "user-agent", "accept", "accept-encoding", "connection"})
"""Request headers the HTTP stack sets on its own; the rest is the SDK's."""

PUBLIC_IP: str = "93.184.216.34"
"""The public address the scripted resolver answers for every push host."""

WALL_CLOCK: int = 1_800_000_000
"""``time.time()`` while a push is signed: the VAPID ``exp`` is this + 12 h."""


def b64url(data: bytes) -> str:
    """URL-safe base64 without padding.

    Args:
        data (bytes): The bytes.

    Returns:
        str: The text.
    """
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def scalar(label: bytes) -> int:
    """A fixed P-256 private scalar derived from ``label``.

    Args:
        label (bytes): The seed.

    Returns:
        int: ``sha256(label)`` as a big-endian integer (below the group order
        for every label used here).
    """
    return int.from_bytes(hashlib.sha256(label).digest(), "big")


def private_key(label: bytes) -> ec.EllipticCurvePrivateKey:
    """The P-256 key of :func:`scalar`.

    Args:
        label (bytes): The seed.

    Returns:
        ec.EllipticCurvePrivateKey: The key.
    """
    return ec.derive_private_key(scalar(label), ec.SECP256R1())


def public_point(key: ec.EllipticCurvePrivateKey) -> bytes:
    """The uncompressed public point of ``key``.

    Args:
        key (ec.EllipticCurvePrivateKey): The key.

    Returns:
        bytes: 65 bytes, ``0x04 || x || y``.
    """
    return key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)


VAPID_KEY: ec.EllipticCurvePrivateKey = private_key(b"tempest vapid key")
VAPID_RAW: str = b64url(scalar(b"tempest vapid key").to_bytes(32, "big"))
"""The VAPID private key the dispatchers sign with, raw and URL-safe base64."""

CLIENT_KEY: ec.EllipticCurvePrivateKey = private_key(b"tempest browser key")
P256DH: str = b64url(public_point(CLIENT_KEY))
AUTH: str = b64url(hashlib.sha256(b"tempest browser auth").digest()[:16])
"""The browser subscription every scenario delivers to."""

EPHEMERAL: bytes = hashlib.sha256(b"tempest ephemeral key").digest()
SALT: bytes = hashlib.sha256(b"tempest salt").digest()[:16]
"""The randomness of each encryption: 32 bytes for the key, 16 for the salt."""


def fixed_ephemeral(*_args: Any, **_kwargs: Any) -> ec.EllipticCurvePrivateKey:
    """``ec.generate_private_key`` returning the fixed ephemeral key.

    Returns:
        ec.EllipticCurvePrivateKey: The key of :data:`EPHEMERAL`.
    """
    return ec.derive_private_key(int.from_bytes(EPHEMERAL, "big"), ec.SECP256R1())


def fixed_urandom(size: int) -> bytes:
    """``os.urandom`` returning the fixed salt.

    Args:
        size (int): Must be 16.

    Returns:
        bytes: :data:`SALT`.
    """
    assert size == 16
    return SALT


SERVICE_ACCOUNT_KEY: str = """\
-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC9Glf/f202Tpc0
y2asnhPbapBD5xvnWG1E27VpHgTC4/kYcW3gDi2OpB1ZgXo1z1GjLry08JfeuWdx
RgYxXayubnqIX7++U2G51z4O+3Gc8FFnWkntkMc4Cm2XyR3u6sAfJ2lVXwb/sJLX
cMyuStUOBCIXQHc5F5GkvwmhS8hP/SVe9ww9JzQYe9Up+PYCMnlANKIJhDoStTTA
tw0AeSAfMHqT3PZnfAn4AgVyLmgLpMwupQbgT/0xcn3Yyi2X8hkabOwstrZ2rMth
srl7Rpi3JGwy9vHNrCz9kUPzHFTf6M7YUY2CAQWjcpR0rH2yhvc27fcpXRe9lABh
6wL8QtEPAgMBAAECggEAQ4E69p8jemZ1vcf6YBaSGhqhY0wF/wDnCNSxntOzeWru
ShZ71abaBnh5bbE10i2vA+S0Qpc8b6qZzarknQzGjwIrRbGAfk2/rhqzMZ/6/74e
IRnvGBo9s7itRKjrwZUVfkmQZYRluDLtSHEg7/sQsU8yaECADuZl/Hyh0G2AFWU4
baf7+h4igmaLPVD4fmcCdN+H8WnfgqcxfcbS9sH+RiJ1M/Z9QTPpCQ8/gX4pYTjV
6wsn8Z3OASv634VCtiE/snmilyhEOegSLGksXhkUxm1bLobz+TiFoEmH9Nifqhvj
YXc6xo1RkPdyEt+6/pU9lRinPIPPZJqCmBLPS4R3WQKBgQDpSJnOPMOAbgTRnYFV
1xJBIuOpW+WrdRd2QTl9+Oe+a3bwSrgUIticyHOXm+nn0Mo7RwrkvD+0fEWe/QGQ
EhX5/5Y3bcTQ7gLOM4FQ5qCZRoPHzNm1DOrRYF693DTaKMLu05zg5GbzSCmeyhW4
gdBAUQJiU4GNgfnj5B40MNiTJQKBgQDPhGL65qP4pD+8eoe8MCozR3pY13GSwdQE
dCwmN0F9c2snwTg3hkqohDGNxSKf0RTEiGP31CRsIP3y1YXoQYY5hehSoG2FWOhc
Q/yXaWB4cpW0NktBizrl4rw7i4MeuYQ0gGpDOEMh1kzxOF+Ir4u4MlRGkp2Hn7zq
0SULTZb3IwKBgQDCqKAe5blEy4kd2E358PL8gz5xLYuh3JztQlPU+AN4c3fV3qNn
ugQCH4nE8obltuVpPUirwSFvW1tE5V2OeGj6KPmR2vimVlTk9zlq5mcQPzTrXdY0
K0kt2Tp1NvCrMeQnIVEAn9YAHzELnRku0rORV4ejwIaUK+b28Hz7k97EOQKBgC4n
U5xaD74NSd+xoN7KF5iwHRYFVM0/LtiOvgMB5x7vvLVq1AYFaDVysVLGtZy189iC
PTmxhShHbjPEKbQuXpwMnE9EPxeZXpSmylciqMIhOgqKyNIbFU5rz1GvBcqfmDfV
F807hjLQZux/jT/pSzn8d6H6me7AKFRRj9ujth/hAoGBAKlF3hQ+zPx0mj3GACwy
zPHc7Z56XyUN/OLoCTP5YEz4hgPyScExR6+XJpj9HUGNSdAhMOE3OpKCVdfVkT9H
thp8dZudSYSqw0RDw2WSzQLoYE3OJMZDvMntBkeYkuaMmKarEK9CiCmOSguLgHKW
EHQdT5FxD21t/+khthCVXmS/
-----END PRIVATE KEY-----
"""
"""A fixed 2048-bit RSA key for the FCM service account: RS256 (PKCS#1 v1.5)
is deterministic, so the token request is the same bytes on both sides."""


class FakePushServer:
    """Scripted HTTP/1.1 server: one request per connection, then close.

    ``script`` maps a path to its replies, in order; a path with no reply
    left answers ``201`` with an empty body. A path the script does not name is
    closed without an answer and fails :meth:`take` and :meth:`stop`: the
    request is from another process, or the scenario forgot it. A reply is a dict with
    ``status`` (int), optional ``body`` (str) and optional ``delay``
    (seconds before answering). Requests are recorded per path: method,
    target, the headers outside :data:`IGNORED_HEADERS` (lowercased, sorted)
    and the body in base64.
    """

    def __init__(self) -> None:
        """Initialize with an empty script."""
        self.script: dict[str, list[dict[str, Any]]] = {}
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

    def take(self) -> dict[str, list[dict[str, Any]]]:
        """Return the requests received since the last call, and forget them.

        Returns:
            dict[str, list[dict[str, Any]]]: Requests per path, paths sorted.
        """
        self.check()
        taken = {path: self.requests[path] for path in sorted(self.requests)}
        self.requests = {}
        return taken

    async def _handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """Serve one request.

        Args:
            reader (asyncio.StreamReader): The connection's input.
            writer (asyncio.StreamWriter): The connection's output.
        """
        request_line = (await reader.readuntil(b"\r\n")).decode("latin-1").strip()
        method, target, _version = request_line.split(" ", 2)
        headers: list[list[str]] = []
        while True:
            line = (await reader.readuntil(b"\r\n")).decode("latin-1")
            if line == "\r\n":
                break
            name, _, value = line.partition(":")
            headers.append([name.strip().lower(), value.strip()])
        length = int(dict(headers).get("content-length", "0"))
        body = await reader.readexactly(length) if length else b""
        path = urlsplit(target).path
        if path not in self.script:
            self.unexpected.append(f"{method} {path}")
            writer.close()
            return
        self.requests.setdefault(path, []).append(
            {
                "method": method,
                "target": target,
                "headers": sorted([pair for pair in headers if pair[0] not in IGNORED_HEADERS]),
                "body": base64.b64encode(body).decode(),
            }
        )
        replies = self.script.get(path) or []
        reply: dict[str, Any] = replies.pop(0) if replies else {"status": 201}
        if reply.get("delay"):
            await asyncio.sleep(reply["delay"])
        content = str(reply.get("body", "")).encode()
        extra = "".join(f"{name}: {value}\r\n" for name, value in reply.get("headers", []))
        head = (
            f"HTTP/1.1 {reply['status']} Reason\r\n"
            f"Content-Length: {len(content)}\r\n{extra}Connection: close\r\n\r\n"
        )
        try:
            writer.write(head.encode() + content)
            await writer.drain()
            writer.close()
        except (ConnectionError, OSError):
            pass


def fake_session(port: int, pinned: list[str | None]) -> Any:
    """Build the ``_egress_session`` replacement that targets the fake server.

    The returned factory records the address the egress check pinned, then
    gives the dispatcher a session that sends the same request to
    ``127.0.0.1:<port>`` over plain HTTP, keeping path and query.

    Args:
        port (int): The fake server's port.
        pinned (list[str | None]): Receives each pinned address.

    Returns:
        Any: A ``(host, address) -> requests.Session`` callable.
    """

    def factory(_host: str, address: str | None) -> requests.Session:
        pinned.append(address)
        session = requests.Session()
        session.trust_env = False
        original = session.request

        def request(method: str, url: str, *, headers: dict[str, str] | None = None, **kwargs: Any) -> Any:
            parts = urlsplit(url)
            target = urlunsplit(("http", f"127.0.0.1:{port}", parts.path, parts.query, ""))
            kwargs["allow_redirects"] = False
            return original(method, target, headers=headers, **kwargs)

        session.request = request  # type: ignore[method-assign]
        return session

    return factory
