"""Record the Python SDK's e-mail layer for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/email.json``:

* ``guess``: the content type an attachment gets from its file name, with
  ``mimetypes`` reduced to Python's built-in table (the machine's
  ``/etc/mime.types`` is left out, so the fixture does not depend on it).
* ``attachments``: ``EmailAttachment`` validation, accepted or the message
  of the ``ValueError``.
* ``scenarios``: ``EmailUtils.send`` / ``send_many`` against a fake SMTP
  server in the same event loop. Each scenario records the outcome (``ok``,
  the ``report`` or the exception envelope), every connection's command
  transcript, and every message the server received, parsed back with
  ``email`` and reduced to what a mail client shows: the address and
  subject headers decoded, the MIME tree, each part's type, charset,
  disposition, file name and decoded content. What is not deterministic or
  is the transport's choice is left out on purpose: ``Date``,
  ``Message-ID``, ``MIME-Version``, the multipart boundary, the transfer
  encoding, line endings (``\\r\\n`` becomes ``\\n``), the ``EHLO`` name and
  the ``MAIL FROM`` parameters (``SIZE``, ``BODY=8BITMIME``).
* ``exceptions``: the two integration exceptions through the SDK's
  exception handlers.
* ``settings``: ``EmailSettings`` built from an environment, its
  ``email_kwargs()``, ``production_violations()`` and
  ``disabled_integrations()``.

The fake server speaks the SMTP subset described in :class:`FakeSmtp`; the
Rust test implements the same server, so both clients face the same
replies.
"""

import asyncio
import base64
import contextlib
import email
import email.policy
import json
import mimetypes
from collections.abc import Iterator
from email.message import EmailMessage
from typing import Any
from unittest import mock

from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import ValidationError

from python_ports import closed_port
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.exceptions.i18n import default_message_catalog
from tempest_fastapi_sdk.exceptions.integration import EmailDeliveryException, IntegrationDisabledException
from tempest_fastapi_sdk.settings import EmailSettings
from tempest_fastapi_sdk.utils.email import EmailAttachment, EmailUtils

GUESS_NAMES: list[str] = [
    "invoice.pdf",
    "INVOICE.PDF",
    "photo.JPG",
    "page.html",
    "data.json",
    "table.csv",
    "notes.txt",
    "archive.zip",
    "report.tar.gz",
    "data.csv.gz",
    "image.svgz",
    "bundle.tgz",
    "bundle.TGZ",
    "file.GZ",
    "file.gz",
    "file.Z",
    "file.bz2",
    "file.xz",
    "file.br",
    "plain.tar",
    "noext",
    ".pdf",
    "..pdf",
    "a.b.unknownext",
    "trailing.",
    "video.mp4",
    "song.mp3",
    "sheet.xlsx",
    "doc.docx",
    "font.woff2",
    "script.js",
    "style.css",
    "vector.svg",
    "pic.webp",
    "ab:c.pdf",
    "a.pdf:x",
    "data:text,x.pdf",
    "x:y.pdf",
    "1a:b.pdf",
    "relatório final.PDF",
]
"""File names whose content type is guessed."""

ATTACHMENT_CASES: list[tuple[str, str | None]] = [
    ("ok.pdf", None),
    ("", None),
    ("a/b.pdf", None),
    ("a\\b.pdf", None),
    ("a\r\nb.pdf", None),
    ("a\0b.pdf", None),
    ("a/\nb.pdf", None),
    ("ok.bin", "application/pdf"),
    ("ok.bin", "application/pdf; charset=x"),
    ("ok.bin", "pdf"),
    ("ok.bin", "text/plain "),
    ("ok.bin", "x-y/z+w.1"),
    ("ok.bin", "a/b/c"),
    ("ok.bin", "Ação/x"),
    ("ok.bin", ""),
]
"""``(filename, content_type)`` given to ``EmailAttachment``."""


class FakeSmtp:
    """A scripted SMTP server; the Rust test implements the same one.

    * Greets ``220 fake.test ESMTP`` (or never, with ``silent``).
    * ``EHLO`` answers ``250-fake.test``, ``250-8BITMIME`` and, with
      ``auth``, ``250 AUTH PLAIN``. ``STARTTLS`` is never offered.
    * ``AUTH PLAIN <b64>``: ``535 5.7.8 Authentication failed`` when the
      user is ``wrong``, else ``235 2.7.0 Authenticated``.
    * ``MAIL FROM`` from a local part starting with ``badsender``:
      ``553 5.1.8 Sender rejected``.
    * ``RCPT TO`` local part ``perm*``: ``550 5.1.1 No such user``;
      ``temp*``: ``450 4.2.1 Mailbox busy``; ``drop*``: the connection is
      closed without a reply.
    * ``DATA`` with an accepted ``datafail*`` recipient: ``554 5.6.0
      Message rejected`` after the content, else ``250 2.0.0 Queued``.
    * ``RSET``/``NOOP``: ``250``; ``QUIT``: ``221`` and close.

    Attributes:
        auth (bool): Offer ``AUTH``.
        silent (bool): Never greet (a timeout).
        connections (list[list[str]]): Normalized commands per connection.
        messages (list[bytes]): Every ``DATA`` content received.
        unexpected (list[str]): Lines that are not SMTP: the recorder fails.
    """

    def __init__(self, *, auth: bool = True, silent: bool = False) -> None:
        """Initialize.

        Args:
            auth (bool): Offer ``AUTH``.
            silent (bool): Never greet.
        """
        self.auth: bool = auth
        self.silent: bool = silent
        self.connections: list[list[str]] = []
        self.messages: list[bytes] = []
        self.unexpected: list[str] = []

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """Serve one connection.

        Args:
            reader (asyncio.StreamReader): Client side.
            writer (asyncio.StreamWriter): Server side.
        """
        transcript: list[str] = []
        self.connections.append(transcript)
        if self.silent:
            await asyncio.sleep(5)
            writer.close()
            return
        accepted: list[str] = []

        async def reply(text: str) -> None:
            """Send one reply.

            Args:
                text (str): Lines without the final CRLF.
            """
            writer.write(text.encode() + b"\r\n")
            await writer.drain()

        await reply("220 fake.test ESMTP")
        while True:
            raw: bytes = await reader.readline()
            if not raw:
                break
            line: str = raw.decode("utf-8", "replace").rstrip("\r\n")
            verb: str = line.split(" ", 1)[0].upper()
            if verb in ("EHLO", "HELO"):
                transcript.append(verb)
                lines = ["250-fake.test", "250-8BITMIME"]
                if self.auth:
                    lines.append("250-AUTH PLAIN")
                lines[-1] = "250 " + lines[-1][4:]
                await reply("\r\n".join(lines))
            elif verb == "AUTH":
                transcript.append(line)
                parts = line.split(" ")
                if len(parts) != 3 or parts[1].upper() != "PLAIN":
                    await reply("504 5.5.4 Unrecognized authentication type")
                    continue
                user = base64.b64decode(parts[2]).split(b"\0")[1]
                await reply("535 5.7.8 Authentication failed" if user == b"wrong" else "235 2.7.0 Authenticated")
            elif line.upper().startswith("MAIL FROM:"):
                address = line[10:].split(">", 1)[0].lstrip("<")
                transcript.append(f"MAIL FROM:<{address}>")
                accepted = []
                await reply("553 5.1.8 Sender rejected" if address.startswith("badsender") else "250 2.1.0 Ok")
            elif line.upper().startswith("RCPT TO:"):
                address = line[8:].split(">", 1)[0].lstrip("<")
                transcript.append(f"RCPT TO:<{address}>")
                if address.startswith("drop"):
                    writer.close()
                    return
                if address.startswith("perm"):
                    await reply("550 5.1.1 No such user")
                elif address.startswith("temp"):
                    await reply("450 4.2.1 Mailbox busy")
                else:
                    accepted.append(address)
                    await reply("250 2.1.5 Ok")
            elif verb == "DATA":
                transcript.append("DATA")
                await reply("354 End data with <CR><LF>.<CR><LF>")
                content = b""
                while True:
                    chunk = await reader.readline()
                    if chunk in (b".\r\n", b""):
                        break
                    content += chunk[1:] if chunk.startswith(b"..") else chunk
                self.messages.append(content)
                failed = any(address.startswith("datafail") for address in accepted)
                await reply("554 5.6.0 Message rejected" if failed else "250 2.0.0 Queued")
            elif verb in ("RSET", "NOOP"):
                transcript.append(verb)
                await reply("250 2.0.0 Ok")
            elif verb == "QUIT":
                transcript.append("QUIT")
                await reply("221 2.0.0 Bye")
                writer.close()
                return
            else:
                self.unexpected.append(line)
                await reply("500 5.5.2 Unknown command")
        writer.close()


CONCURRENT_SCENARIOS: frozenset[str] = frozenset({"bulk", "bulk_parallel"})
"""Bulk sends whose connections race: transcripts and messages are sorted."""


def _text(payload: str) -> str:
    """Normalize a decoded text part: ``\\r\\n`` becomes ``\\n``.

    Args:
        payload (str): The decoded text.

    Returns:
        str: The text with ``\\n`` line endings.
    """
    return payload.replace("\r\n", "\n")


def _part(part: EmailMessage) -> dict[str, Any]:
    """Reduce one MIME part to what a mail client shows.

    Args:
        part (EmailMessage): The part.

    Returns:
        dict[str, Any]: ``content_type`` and either ``parts`` or the
        charset, disposition, file name and decoded content.
    """
    content_type: str = part.get_content_type()
    if part.is_multipart():
        return {"content_type": content_type, "parts": [_part(child) for child in part.iter_parts()]}
    node: dict[str, Any] = {
        "content_type": content_type,
        "charset": (part.get_content_charset() or None),
        "disposition": part.get_content_disposition(),
        "filename": part.get_filename(),
    }
    if part.get_content_maintype() == "text" and part.get_content_disposition() != "attachment":
        node["text"] = _text(part.get_content())
    else:
        node["base64"] = base64.b64encode(part.get_payload(decode=True) or b"").decode()
    return node


def normalize_message(raw: bytes) -> dict[str, Any]:
    """Parse a received message and reduce it.

    Args:
        raw (bytes): The ``DATA`` content.

    Returns:
        dict[str, Any]: The decoded headers and the MIME tree.
    """
    message: EmailMessage = email.message_from_bytes(raw, policy=email.policy.default)  # type: ignore[assignment]
    headers: dict[str, str | None] = {
        name: (str(message[name]) if message[name] is not None else None)
        for name in ("From", "To", "Cc", "Bcc", "Reply-To", "Subject")
    }
    return {"headers": headers, "body": _part(message)}


def _attachment(spec: dict[str, Any]) -> EmailAttachment:
    """Build an attachment from its JSON spec.

    Args:
        spec (dict[str, Any]): ``filename``, ``base64`` and ``content_type``.

    Returns:
        EmailAttachment: The attachment.
    """
    return EmailAttachment(
        filename=spec["filename"],
        content=base64.b64decode(spec["base64"]),
        content_type=spec.get("content_type"),
    )


PDF: str = base64.b64encode(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj\n<<>>\nendobj\n" * 3).decode()
"""A small binary payload."""

LONG_LINE: str = "palavra " * 40
"""A line longer than 78 characters."""

SCENARIOS: list[dict[str, Any]] = [
    {"name": "non_ascii_display_name", "method": "send", "args": {"to": ["Ana Ção <ana@example.com>"], "subject": "s", "body": "b"}},
    {"name": "plain", "method": "send", "args": {"to": ["ana@example.com"], "subject": "Hello", "body": "Hello\nworld"}},
    {
        "name": "everything",
        "method": "send",
        "args": {
            "to": ["Ana Silva <ana@example.com>", "bob@example.com"],
            "subject": "Olá, relatório de março — ✓",
            "body": "Olá Ana,\r\nsegue o relatório.\r\n\r\nAbraços",
            "html": "<p>Olá <b>Ana</b></p>",
            "cc": ["carol@example.com"],
            "bcc": ["dave@example.com"],
            "reply_to": "suporte@example.com",
            "from_addr": "Equipe Tempest <time@example.com>",
            "attachments": [
                {"filename": "relatório.pdf", "base64": PDF},
                {"filename": "data.csv.gz", "base64": base64.b64encode(b"\x1f\x8b\x08\x00").decode()},
                {"filename": "x.bin", "base64": base64.b64encode(bytes(range(256))).decode(), "content_type": "application/x-custom"},
                {"filename": "notes.txt", "base64": base64.b64encode("linha 1\nlinha 2\n".encode()).decode()},
            ],
        },
    },
    {
        "name": "attachment_without_html",
        "method": "send",
        "args": {"to": ["ana@example.com"], "subject": "Anexo", "body": "Veja o anexo.", "attachments": [{"filename": "a.pdf", "base64": PDF}]},
    },
    {"name": "html_only_alternative", "method": "send", "args": {"to": ["ana@example.com"], "subject": "Html", "body": "", "html": ""}},
    {
        "name": "long_and_odd_lines",
        "method": "send",
        "args": {"to": ["ana@example.com"], "subject": "x" * 120, "body": LONG_LINE + "\rsecond\n\nthird  \n.\n..dots\n"},
    },
    {"name": "accented", "method": "send", "args": {"to": ["ana@example.com"], "subject": "Ação", "body": "Olá, ação!\nçã"}},
    {"name": "accented_long", "method": "send", "args": {"to": ["ana@example.com"], "subject": "s", "body": "ação " * 40 + "\n\nfim"}},
    {"name": "login", "method": "send", "mailer": {"username": "user", "password": "pa ss"}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "login_username_only", "method": "send", "mailer": {"username": "user"}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "login_refused", "method": "send", "mailer": {"username": "wrong", "password": "x"}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "login_without_auth", "method": "send", "server": {"auth": False}, "mailer": {"username": "user", "password": "x"}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "partial_refusal", "method": "send", "args": {"to": ["ana@example.com", "perm1@example.com"], "subject": "s", "body": "b"}},
    {"name": "all_refused", "method": "send", "args": {"to": ["perm1@example.com", "temp1@example.com"], "subject": "s", "body": "b"}},
    {"name": "data_refused", "method": "send", "args": {"to": ["datafail@example.com"], "subject": "s", "body": "b"}},
    {"name": "sender_refused", "method": "send", "args": {"to": ["ana@example.com"], "subject": "s", "body": "b", "from_addr": "badsender@example.com"}},
    {"name": "connection_dropped", "method": "send", "args": {"to": ["drop@example.com"], "subject": "s", "body": "b"}},
    {"name": "unreachable", "method": "send", "server": {"closed": True}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "timeout", "method": "send", "server": {"silent": True}, "mailer": {"timeout": 0.3}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {"name": "disabled", "method": "send", "mailer": {"enabled": False}, "args": {"to": ["ana@example.com"], "subject": "s", "body": "b"}},
    {
        "name": "bulk",
        "method": "send_many",
        "args": {
            "recipients": ["a@example.com", "perm1@example.com", "temp1@example.com", "b@example.com", "", "c@example.com", "datafail@example.com", "badsender-not@example.com"],
            "subject": "Novidades",
            "body": "Oi!",
            "html": "<p>Oi!</p>",
            "reply_to": "r@example.com",
            "batch_size": 3,
            "max_concurrency": 1,
        },
    },
    {"name": "bulk_sender_refused", "method": "send_many", "args": {"recipients": ["a@example.com", "b@example.com"], "subject": "s", "body": "b", "from_addr": "badsender@example.com", "max_concurrency": 1}},
    {"name": "bulk_login", "method": "send_many", "mailer": {"username": "user", "password": "pw"}, "args": {"recipients": ["a@example.com"], "subject": "s", "body": "b"}},
    {"name": "bulk_username_only", "method": "send_many", "mailer": {"username": "user"}, "args": {"recipients": ["a@example.com"], "subject": "s", "body": "b"}},
    {"name": "bulk_login_refused", "method": "send_many", "mailer": {"username": "wrong", "password": "pw"}, "args": {"recipients": ["a@example.com"], "subject": "s", "body": "b"}},
    {"name": "bulk_dropped", "method": "send_many", "args": {"recipients": ["a@example.com", "drop@example.com"], "subject": "s", "body": "b", "max_concurrency": 1}},
    {"name": "bulk_empty", "method": "send_many", "args": {"recipients": ["", ""], "subject": "s", "body": "b"}},
    {"name": "bulk_unreachable", "method": "send_many", "server": {"closed": True}, "args": {"recipients": ["a@example.com"], "subject": "s", "body": "b"}},
    {"name": "bulk_disabled", "method": "send_many", "mailer": {"enabled": False}, "args": {"recipients": ["a@example.com"], "subject": "s", "body": "b"}},
    {"name": "bulk_parallel", "method": "send_many", "args": {"recipients": [f"u{index}@example.com" for index in range(7)], "subject": "s", "body": "b", "batch_size": 2, "max_concurrency": 3}},
]
"""Scenarios run against :class:`FakeSmtp`, by both SDKs."""


def _envelope(error: AppException) -> dict[str, Any]:
    """The status and envelope of an SDK exception.

    Args:
        error (AppException): The exception.

    Returns:
        dict[str, Any]: ``status``, ``code`` and ``details``.
    """
    return {"status": error.status_code, "code": error.code, "detail": error.message, "details": error.details}


async def _run(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one scenario against a fresh fake server.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The outcome, transcripts and normalized messages.
    """
    options: dict[str, Any] = scenario.get("server", {})
    fake = FakeSmtp(auth=options.get("auth", True), silent=options.get("silent", False))
    server = await asyncio.start_server(fake.handle, "127.0.0.1", 0)
    port: int = closed_port() if options.get("closed") else server.sockets[0].getsockname()[1]
    mailer_kwargs: dict[str, Any] = {"from_addr": "noreply@tempest.dev", **scenario.get("mailer", {})}
    mailer = EmailUtils("127.0.0.1", port, **mailer_kwargs)
    args: dict[str, Any] = dict(scenario["args"])
    if "attachments" in args:
        args["attachments"] = [_attachment(spec) for spec in args["attachments"]]
    outcome: dict[str, Any]
    try:
        if scenario["method"] == "send":
            await mailer.send(**args)
            outcome = {"ok": None}
        else:
            report = await mailer.send_many(**args)
            outcome = {
                "report": {
                    "delivered": report.delivered,
                    "permanent": sorted(
                        ({"email": row.email, "code": row.code, "message": row.message} for row in report.permanent),
                        key=lambda row: row["email"],
                    ),
                    "transient": sorted(
                        ({"email": row.email, "code": row.code, "message": row.message} for row in report.transient),
                        key=lambda row: row["email"],
                    ),
                }
            }
    except AppException as error:
        outcome = {"error": _envelope(error)}
    server.close()
    if fake.unexpected:
        raise RuntimeError(f"commands outside the script: {fake.unexpected}")
    connections: list[list[str]] = fake.connections
    if scenario["name"] in CONCURRENT_SCENARIOS:
        connections = sorted(connections)
    messages = [normalize_message(raw) for raw in fake.messages]
    if scenario["name"] in CONCURRENT_SCENARIOS:
        messages = sorted(messages, key=lambda message: message["headers"]["To"] or "")
    return {**scenario, **outcome, "connections": connections, "messages": messages}


@contextlib.contextmanager
def _builtin_mimetypes() -> Iterator[None]:
    """Guess content types from Python's built-in table only.

    Yields:
        None: With ``mimetypes``' database replaced.
    """
    with mock.patch.object(mimetypes, "_db", mimetypes.MimeTypes()):
        yield


def record_settings() -> list[dict[str, Any]]:
    """Build ``EmailSettings`` from each environment.

    Returns:
        list[dict[str, Any]]: The dump or the errors, plus ``email_kwargs``,
        the violations and the disabled integrations.
    """
    from python_settings_fixtures import _environment

    envs: list[dict[str, str]] = [
        {},
        {"SMTP_HOST": "smtp.gmail.com", "SMTP_PORT": "587", "SMTP_USERNAME": "me@gmail.com", "SMTP_PASSWORD": "app", "SMTP_FROM_ADDR": "me@gmail.com", "SMTP_TIMEOUT_SECONDS": "5"},
        {"EMAIL_ENABLED": "false"},
        {"EMAIL_ENABLED": "0", "SMTP_HOST": "mailpit"},
        {"SMTP_HOST": "mailpit.internal", "SMTP_FROM_ADDR": "a@b.test"},
        {"SMTP_HOST": "MailHog", "SMTP_FROM_ADDR": "noreply@localhost"},
        {"SMTP_HOST": "localhost", "SMTP_PORT": "1025", "SMTP_USERNAME": "u", "SMTP_FROM_ADDR": "a@real.com"},
        {"SMTP_HOST": "127.0.0.1", "SMTP_PORT": "1025", "SMTP_FROM_ADDR": "a@real.com"},
        {"SMTP_HOST": "::1", "SMTP_PORT": "1025", "SMTP_FROM_ADDR": "a@real.com"},
        {"SMTP_HOST": "127.0.0.1", "SMTP_FROM_ADDR": "a@real.com"},
        {"SMTP_HOST": " LOCALHOST ", "SMTP_FROM_ADDR": "a@real.com"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "noreply-at-real.com"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": ""},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@mail.example.org"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@x.invalid."},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "A@Example.COM"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@notexample.com"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@b@real.com"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@real.com", "SMTP_USE_SSL": "true"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@real.com", "SMTP_USE_SSL": "true", "SMTP_USE_TLS": "false"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@real.com", "SMTP_PORT": "465"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@real.com", "SMTP_PORT": "465", "SMTP_USE_SSL": "1", "SMTP_USE_TLS": "0"},
        {"SMTP_HOST": "relay", "SMTP_FROM_ADDR": "a@real.com", "SMTP_PORT": "2525", "SMTP_USE_SSL": "1", "SMTP_USE_TLS": "0"},
        {"SMTP_PORT": "0", "SMTP_TIMEOUT_SECONDS": "0"},
        {"SMTP_PORT": "65536", "SMTP_TIMEOUT_SECONDS": "-1", "EMAIL_ENABLED": "maybe"},
        {"SMTP_PORT": "abc", "SMTP_USERNAME": "", "SMTP_PASSWORD": ""},
    ]
    cases: list[dict[str, Any]] = []
    for env in envs:
        with _environment(env, None):
            try:
                settings = EmailSettings()
            except ValidationError as error:
                cases.append({"env": env, "errors": json.loads(error.json(include_url=False))})
                continue
        kwargs: dict[str, Any] = dict(settings.email_kwargs())
        cases.append(
            {
                "env": env,
                "ok": settings.model_dump(mode="json"),
                "email_kwargs": kwargs,
                "violations": sorted(settings.production_violations()),
                "disabled": settings.disabled_integrations(),
            }
        )
    return cases


def record_exceptions() -> dict[str, Any]:
    """Raise the integration exceptions through the SDK handlers.

    Returns:
        dict[str, Any]: Case name to status and body, plus the pt-BR
        catalog messages.
    """
    cases: dict[str, AppException] = {
        "disabled": IntegrationDisabledException("email"),
        "disabled_storage": IntegrationDisabledException("storage"),
        "disabled_message": IntegrationDisabledException("email", message="Mail is off"),
        "disabled_empty_message": IntegrationDisabledException("email", message=""),
        "delivery": EmailDeliveryException(),
    }
    app: FastAPI = FastAPI()
    register_exception_handlers(app)

    def make_route(exc: AppException) -> Any:
        """Build a route that raises ``exc``.

        Args:
            exc (AppException): The exception.

        Returns:
            Any: The endpoint.
        """

        async def endpoint() -> None:
            """Raise.

            Raises:
                AppException: Always.
            """
            raise exc

        return endpoint

    for name, exc in cases.items():
        app.add_api_route(f"/{name}", make_route(exc))
    client: TestClient = TestClient(app)
    catalog = default_message_catalog()
    return {
        "responses": {
            name: {"status": (response := client.get(f"/{name}")).status_code, "body": response.content.decode()}
            for name in cases
        },
        "pt_br": {
            "INTEGRATION_DISABLED": catalog.resolve("INTEGRATION_DISABLED", "pt-BR", {"integration": "email"}),
            "EMAIL_UNAVAILABLE": catalog.resolve("EMAIL_UNAVAILABLE", "pt-BR", {}),
        },
    }


def record_email() -> dict[str, Any]:
    """Record every e-mail case.

    Returns:
        dict[str, Any]: ``guess``, ``attachments``, ``scenarios``,
        ``exceptions`` and ``settings``.
    """
    with _builtin_mimetypes():
        guess = [{"filename": name, "expected": EmailAttachment(name, b"").resolved_content_type} for name in GUESS_NAMES]
    attachments: list[dict[str, Any]] = []
    for filename, content_type in ATTACHMENT_CASES:
        try:
            EmailAttachment(filename, b"", content_type)
            attachments.append({"filename": filename, "content_type": content_type, "error": None})
        except ValueError as error:
            attachments.append({"filename": filename, "content_type": content_type, "error": str(error)})

    async def run_all() -> list[dict[str, Any]]:
        """Run the scenarios one after the other.

        Returns:
            list[dict[str, Any]]: One result per scenario.
        """
        return [await _run(scenario) for scenario in SCENARIOS]

    with _builtin_mimetypes():
        scenarios = asyncio.run(run_all())
    return {
        "guess": guess,
        "attachments": attachments,
        "scenarios": scenarios,
        "exceptions": record_exceptions(),
        "settings": record_settings(),
    }
