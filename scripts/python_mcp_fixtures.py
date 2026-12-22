"""Record the Python MCP endpoint and toolset for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/mcp.json``. Everything runs in this
process, through a test client and a client double. Sections:

- ``defaults``: the constants.
- ``agent``: raw requests to an endpoint of agent tools behind a principal,
  each with the status and the JSON-RPC messages of the answer.
- ``routes``: an OpenAPI document, the tools made of it and their calls.
- ``refusals``: the selections of routes that raise.
- ``client``: raw ``tools/call`` results and what ``MCPToolset`` makes of
  them.
"""

import asyncio
import json
import logging
from collections.abc import Callable
from typing import Annotated, Any, Literal

from fastapi import Cookie, FastAPI, Header, Query, Request
from fastapi.responses import PlainTextResponse
from fastmcp import FastMCP
from fastmcp.client.client import CallToolResult as ClientResult
from mcp import MCPError
from mcp_types import CallToolResult, Tool
from pydantic import BaseModel, Field
from starlette.testclient import TestClient

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.agents import (
    AgentArtifact,
    AgentContext,
    AgentTool,
    AgentToolError,
    ToolResult,
)
from tempest_fastapi_sdk.exceptions import ConflictException, UnauthorizedException
from tempest_fastapi_sdk.mcp import (
    DEFAULT_FORWARDED_HEADERS,
    DEFAULT_MCP_CALL_TIMEOUT,
    DEFAULT_MCP_TOOL_TIMEOUT,
    MCPToolset,
    add_agent_tools,
    add_fastapi_routes,
    mcp_principal,
    mount_mcp,
)

HEADERS: dict[str, str] = {
    "accept": "application/json, text/event-stream",
    "content-type": "application/json",
    "mcp-protocol-version": "2025-06-18",
    "x-user": "ana",
}
"""What every request carries unless its case says otherwise."""

TEXT_PARAMETERS: dict[str, Any] = {
    "type": "object",
    "properties": {"text": {"type": "string"}},
    "required": ["text"],
}
"""The schema of the agent tools."""

META: dict[str, Any] = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientInfo": {"name": "c", "version": "1"},
    "io.modelcontextprotocol/clientCapabilities": {},
}
"""The per-request metadata of the 2026-07-28 protocol."""


def _message(method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Build a JSON-RPC request.

    Args:
        method (str): The method.
        params (dict[str, Any] | None): Its parameters.

    Returns:
        dict[str, Any]: The request, with the id ``7``.
    """
    message: dict[str, Any] = {"jsonrpc": "2.0", "id": 7, "method": method}
    if params is not None:
        message["params"] = params
    return message


def _initialize(version: str) -> dict[str, Any]:
    """Build an ``initialize`` request.

    Args:
        version (str): The protocol version the client asks for.

    Returns:
        dict[str, Any]: The request.
    """
    return _message(
        "initialize",
        {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "c", "version": "1"},
        },
    )


def _call(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
    """Build a ``tools/call`` request.

    Args:
        name (str): The tool.
        arguments (dict[str, Any]): Its arguments.

    Returns:
        dict[str, Any]: The request.
    """
    return _message("tools/call", {"name": name, "arguments": arguments})


def _messages(content_type: str, text: str) -> Any:
    """Read the JSON-RPC messages of an answer.

    Args:
        content_type (str): The media type of the answer.
        text (str): Its body.

    Returns:
        Any: The messages of an event stream, or the whole body in a list.
    """
    if content_type.startswith("text/event-stream"):
        return [
            json.loads(line.removeprefix("data: "))
            for line in text.splitlines()
            if line.startswith("data: ") and line != "data: "
        ]
    if text and content_type.startswith("application/json"):
        return [json.loads(text)]
    return [text] if text else []


def _exchange(
    client: TestClient,
    name: str,
    body: Any,
    *,
    method: str = "POST",
    headers: dict[str, str] | None = None,
    without: tuple[str, ...] = (),
) -> dict[str, Any]:
    """Send one request and record both sides.

    Args:
        client (TestClient): The client of the app.
        name (str): The name of the case.
        body (Any): The body: a text as it is, anything else as JSON.
        method (str): The HTTP method.
        headers (dict[str, str] | None): Headers over the usual ones.
        without (tuple[str, ...]): Usual headers left out.

    Returns:
        dict[str, Any]: The case.
    """
    sent = {k: v for k, v in {**HEADERS, **(headers or {})}.items() if k not in without}
    text = body if isinstance(body, str) else json.dumps(body)
    response = client.request(method, "/mcp", headers=sent, content=text)
    media_type = response.headers.get("content-type", "")
    return {
        "name": name,
        "method": method,
        "headers": sent,
        "body": text,
        "status": response.status_code,
        "media_type": media_type.split(";")[0],
        "messages": _messages(media_type, response.text),
    }


async def _echo(arguments: dict[str, Any], _context: AgentContext) -> ToolResult:
    """Answer the text, or misbehave as it asks.

    Args:
        arguments (dict[str, Any]): ``text`` picks the behaviour.
        _context (AgentContext): Unused.

    Returns:
        ToolResult: The text, with artifacts for ``art``.

    Raises:
        AgentToolError: For ``refuse``.
        ValueError: For ``boom``, with a password in its text.
    """
    text = arguments["text"]
    if text == "refuse":
        raise AgentToolError("the shop is closed")
    if text == "boom":
        raise ValueError("postgres://admin:hunter2@db/prod")
    if text == "slow":
        await asyncio.sleep(5)
    if text == "art":
        return ToolResult(
            text="drawn",
            artifacts=[
                AgentArtifact(name="chart.png", media_type="image/png", data=b"png"),
                AgentArtifact(name="a.wav", media_type="audio/wav", data=b"wav"),
                AgentArtifact(name="são paulo.csv", media_type="text/csv", data=b"a,b"),
            ],
        )
    return ToolResult(text=text)


async def _whoami(_arguments: dict[str, Any], _context: AgentContext) -> str:
    """Answer the caller.

    Args:
        _arguments (dict[str, Any]): Unused.
        _context (AgentContext): Unused.

    Returns:
        str: The ``sub`` of the principal.
    """
    return str(mcp_principal(dict)["sub"])


def _user(request: Request) -> dict[str, str]:
    """Resolve the caller of a request.

    Args:
        request (Request): The request.

    Returns:
        dict[str, str]: The claims.

    Raises:
        UnauthorizedException: Without an ``x-user`` header.
    """
    user = request.headers.get("x-user")
    if user is None:
        raise UnauthorizedException()
    return {"sub": user}


def _nobody() -> None:
    """Resolve no caller, as an optional-user dependency does."""


def _record_agent() -> list[dict[str, Any]]:
    """Record the endpoint of agent tools.

    Returns:
        list[dict[str, Any]]: The cases.
    """
    app = FastAPI()
    register_exception_handlers(app)
    server = FastMCP(
        "orders",
        version="1.2.3",
        instructions="Ask about orders.",
        mask_error_details=True,
    )
    tools = [
        AgentTool(
            name="echo_text",
            description="Echo.",
            parameters=TEXT_PARAMETERS,
            handler=_echo,
        ),
        AgentTool(
            name="whoami",
            description="Who is calling.",
            parameters={"type": "object", "properties": {}},
            handler=_whoami,
        ),
    ]
    add_agent_tools(server, tools, timeout=0.3)
    mount_mcp(app, server, principal=_user)
    modern = {"mcp-protocol-version": "2026-07-28"}
    with TestClient(app, base_url="http://localhost") as client:
        cases = [
            _exchange(
                client,
                f"initialize {version}",
                _initialize(version),
                without=("mcp-protocol-version",),
            )
            for version in ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25", "1999-01-01")
        ]
        cases += [
            _exchange(client, "list", _message("tools/list")),
            _exchange(
                client,
                "list without a version",
                _message("tools/list"),
                without=("mcp-protocol-version",),
            ),
            _exchange(
                client,
                "list of an unknown version",
                _message("tools/list"),
                headers={"mcp-protocol-version": "1999-01-01"},
            ),
            _exchange(
                client,
                "list of 2026-07-28",
                _message("tools/list", {"_meta": META}),
                headers={**modern, "mcp-method": "tools/list"},
            ),
            _exchange(
                client,
                "call of 2026-07-28",
                _message(
                    "tools/call",
                    {"name": "whoami", "arguments": {}, "_meta": META},
                ),
                headers={**modern, "mcp-method": "tools/call", "mcp-name": "whoami"},
            ),
            _exchange(client, "ping", _message("ping")),
            _exchange(client, "an unknown method", _message("foo/bar")),
            _exchange(client, "whoami", _call("whoami", {})),
            _exchange(client, "another caller", _call("whoami", {}), headers={"x-user": "bia"}),
            _exchange(client, "an unknown tool", _call("nope", {})),
            _exchange(client, "no credential", _initialize("2025-06-18"), without=("x-user",)),
            _exchange(client, "broken JSON", "{oops"),
            _exchange(client, "not JSON-RPC", {"a": 1}),
            _exchange(
                client,
                "one media type accepted",
                _message("ping"),
                headers={"accept": "application/json"},
            ),
            _exchange(client, "not JSON", _message("ping"), headers={"content-type": "text/plain"}),
            _exchange(
                client,
                "notification",
                {"jsonrpc": "2.0", "method": "notifications/initialized"},
            ),
        ]
        cases += [
            _exchange(client, f"echo {text}", _call("echo_text", {"text": text}))
            for text in ("olá", "refuse", "slow", "art")
        ]
        cases.append(_exchange(client, "delete", "", method="DELETE"))
        cases.append(_exchange(client, "put", "", method="PUT"))
    anonymous = FastAPI()
    register_exception_handlers(anonymous)
    mount_mcp(anonymous, server, principal=_nobody)
    with TestClient(anonymous, base_url="http://localhost") as client:
        cases.append(_exchange(client, "a principal of None", _message("ping")))
    return cases


class Item(BaseModel):
    """A line of an order."""

    sku: str
    qty: int = 1


class Order(BaseModel):
    """An order."""

    items: list[Item] = Field(description="The lines.")
    note: str | None = None
    id: str | None = None


class Receipt(BaseModel):
    """What a created order answers."""

    path_id: int
    dry: bool
    order: Order


class Node(BaseModel):
    """A tree."""

    name: str
    children: list["Node"] = Field(default_factory=list)


def _route_app() -> FastAPI:
    """Build the app whose routes become tools.

    Returns:
        FastAPI: The app.
    """
    app = FastAPI(title="Orders", version="1.0.0")
    register_exception_handlers(app)

    @app.post("/orders/{id}", operation_id="create_order", tags=["orders"])
    async def create_order(
        id: int,
        body: Order,
        dry: bool = False,
        x_trace: Annotated[str | None, Header()] = None,
        authorization: Annotated[str | None, Header()] = None,
        session: Annotated[str | None, Cookie()] = None,
    ) -> Receipt:
        """Create an order.

        It is charged at once.
        """
        return Receipt(path_id=id, dry=dry, order=body)

    @app.get("/search", operation_id="search_orders", tags=["orders"])
    async def search_orders(
        request: Request,
        q: str,
        tag: Annotated[list[str], Query()] = [],  # noqa: B006
        kind: Literal["open", "closed"] = "open",
    ) -> list[str]:
        headers = request.headers
        return [q, *tag, kind, headers["host"], headers.get("authorization", "-")]

    @app.get("/text/{name}", operation_id="read-text", summary="Read a text")
    async def text(name: str) -> PlainTextResponse:
        return PlainTextResponse(f"hi {name}")

    @app.get("/boom", operation_id="boom")
    async def boom() -> dict[str, str]:
        raise RuntimeError("postgres://admin:hunter2@db/prod")

    @app.get("/conflict", operation_id="conflict")
    async def conflict() -> dict[str, str]:
        raise ConflictException()

    @app.delete("/gone", operation_id="gone", status_code=204)
    async def gone() -> None:
        return None

    @app.post("/sum", operation_id="sum_all")
    async def sum_all(body: list[int]) -> int:
        return sum(body)

    @app.post("/map", operation_id="map_all")
    async def map_all(body: dict[str, int]) -> dict[str, int]:
        return body

    @app.post("/tree", operation_id="tree")
    async def tree(body: Node) -> Node:
        return body

    @app.get("/hidden", operation_id="hidden")
    async def hidden() -> str:
        return "hidden"

    return app


def _record_routes() -> dict[str, Any]:
    """Record the tools made of routes, and their calls.

    Returns:
        dict[str, Any]: The document, the selection, the tools and the calls.
    """
    app = _route_app()
    server = FastMCP("routes", version="1", mask_error_details=True)
    operations = [
        "read-text",
        "boom",
        "conflict",
        "gone",
        "sum_all",
        "map_all",
        "tree",
    ]
    selected = add_fastapi_routes(server, app, operations=operations, tags=["orders"])
    document = app.openapi()
    mount_mcp(app, server, allow_unauthenticated=True)
    calls: list[tuple[str, dict[str, Any]]] = [
        (
            "create_order",
            {
                "id": "body",
                "id__path": 7,
                "dry": True,
                "items": [{"sku": "a"}],
                "authorization": "Bearer evil",
                "x-trace": "z",
            },
        ),
        ("create_order", {"id__path": 7}),
        ("create_order", {"items": [{"sku": "a"}]}),
        ("search_orders", {"q": "a b&c=d", "tag": ["x", "y"], "kind": None}),
        ("search_orders", {"q": "é", "unknown": 1}),
        ("search_orders", {"q": "x", "kind": "other"}),
        ("read_text", {"name": "a.b c"}),
        ("read_text", {"name": ".."}),
        ("read_text", {"name": "%2e%2e"}),
        ("boom", {}),
        ("conflict", {}),
        ("gone", {}),
        ("sum_all", {"body": [1, 2]}),
        ("map_all", {"body": {"a": 1}}),
        ("tree", {"name": "a", "children": [{"name": "b"}]}),
    ]
    with TestClient(app, base_url="http://localhost") as client:
        credential = {"authorization": "Bearer caller"}
        tools = _exchange(client, "list", _message("tools/list"))
        cases = [
            _exchange(client, name, _call(name, arguments), headers=credential)
            for name, arguments in calls
        ]
    return {
        "document": document,
        "operations": operations,
        "tags": ["orders"],
        "selected": selected,
        "tools": tools["messages"][0]["result"]["tools"],
        "calls": cases,
    }


def _refusal(attempt: Callable[[], Any]) -> str:
    """Run what must raise and return its text.

    Args:
        attempt (Callable[[], Any]): What must raise.

    Returns:
        str: The text of the ``ValueError``.
    """
    try:
        attempt()
    except ValueError as exc:
        return str(exc)
    raise AssertionError("nothing was raised")


def _record_refusals() -> list[dict[str, Any]]:
    """Record the selections of routes that raise.

    Returns:
        list[dict[str, Any]]: The selection and the text of each.
    """
    selections: list[tuple[list[str], list[str]]] = [
        ([], []),
        (["zeta", "boom", "alpha"], []),
        ([], ["orders", "zeta", "alpha"]),
    ]
    return [
        {
            "operations": operations,
            "tags": tags,
            "error": _refusal(
                lambda operations=operations, tags=tags: add_fastapi_routes(
                    FastMCP("r"), _route_app(), operations=operations, tags=tags
                )
            ),
        }
        for operations, tags in selections
    ]


class _ReplayClient:
    """A ``fastmcp.Client`` double that answers one prepared result."""

    def __init__(self, answer: dict[str, Any]) -> None:
        """Hold the answer.

        Args:
            answer (dict[str, Any]): A raw ``result`` or ``error``.
        """
        self._answer: dict[str, Any] = answer

    async def __aenter__(self) -> "_ReplayClient":
        """Open nothing.

        Returns:
            _ReplayClient: This client.
        """
        return self

    async def __aexit__(self, *_exc: object) -> None:
        """Close nothing."""

    async def list_tools(self) -> list[Tool]:
        """List the one tool.

        Returns:
            list[Tool]: ``draw``.
        """
        return [Tool(name="draw", description=None, input_schema=TEXT_PARAMETERS)]

    async def call_tool(self, *_args: Any, **_options: Any) -> ClientResult:
        """Answer what was prepared.

        Returns:
            ClientResult: The result.

        Raises:
            MCPError: When the prepared answer is an error.
        """
        error = self._answer.get("error")
        if error is not None:
            raise MCPError(error["code"], error["message"])
        result = CallToolResult.model_validate(self._answer["result"])
        return ClientResult(
            content=result.content,
            structured_content=result.structured_content,
            meta=None,
            is_error=bool(result.is_error),
        )


async def _translated(answer: dict[str, Any]) -> dict[str, Any]:
    """Record what the toolset makes of one raw answer.

    Args:
        answer (dict[str, Any]): A raw ``result`` or ``error``.

    Returns:
        dict[str, Any]: The answer with the text and artifacts, or the error.
    """
    async with MCPToolset(_ReplayClient(answer), name="art", prefix="art_") as toolset:
        (tool,) = await toolset.tools()
        context = AgentContext()
        context.artifacts["draw.png"] = AgentArtifact(
            name="draw.png", media_type="image/png", data=b"old"
        )
        case: dict[str, Any] = {**answer, "tool": tool.name, "description": tool.description}
        try:
            result = await tool.invoke({"text": "x"}, context)
        except AgentToolError as exc:
            return {**case, "refused": str(exc)}
        return {
            **case,
            "text": result.text,
            "artifacts": [
                {
                    "name": artifact.name,
                    "media_type": artifact.media_type,
                    "data": artifact.data.decode(),
                    "description": artifact.description,
                }
                for artifact in result.artifacts
            ],
        }


def _record_client() -> list[dict[str, Any]]:
    """Record the translations of the toolset.

    Returns:
        list[dict[str, Any]]: The cases.
    """

    def blob(uri: str, media_type: str | None) -> dict[str, Any]:
        """Build a binary resource block with the content ``hi``."""
        resource = {"uri": uri, "blob": "aGk="}
        if media_type is not None:
            resource["mimeType"] = media_type
        return {"type": "resource", "resource": resource}

    text = {"type": "text", "text": "one"}
    image = {"type": "image", "data": "aGk=", "mimeType": "image/png"}
    results: list[dict[str, Any]] = [
        {"content": [text, {"type": "text", "text": "two"}]},
        {"content": [image, image, {"type": "audio", "data": "aGk=", "mimeType": "audio/mpeg"}]},
        {"content": [{"type": "image", "data": "aGk=", "mimeType": "image/tiff"}]},
        {
            "content": [
                blob("file:///tmp/a%20b.tar.gz", "application/gzip"),
                blob("https://h.test/x/report?v=1#top", "application/pdf"),
                blob("https://h.test/", None),
                blob("mem://box/.env", "text/plain"),
            ]
        },
        {
            "content": [
                {"type": "resource", "resource": {"uri": "file:///n.txt", "text": "notes"}},
                {"type": "resource_link", "uri": "https://h.test/doc", "name": "doc"},
            ]
        },
        {"content": [], "structuredContent": {"ação": [1, 2.5, None, True]}},
        {"content": [text], "structuredContent": {"a": 1}},
        {"content": []},
        {"content": [text], "isError": True},
        {"content": [], "isError": True},
        {"content": [{"type": "image", "data": "***", "mimeType": "image/png"}]},
    ]
    answers: list[dict[str, Any]] = [{"result": result} for result in results]
    answers.append({"error": {"code": -32602, "message": "Unknown tool: draw"}})

    async def every() -> list[dict[str, Any]]:
        """Translate each answer in turn."""
        return [await _translated(answer) for answer in answers]

    return asyncio.run(every())


def record_mcp() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    logging.disable(logging.CRITICAL)
    try:
        return {
            "defaults": {
                "forwarded_headers": list(DEFAULT_FORWARDED_HEADERS),
                "call_timeout": DEFAULT_MCP_CALL_TIMEOUT,
                "tool_timeout": DEFAULT_MCP_TOOL_TIMEOUT,
            },
            "agent": _record_agent(),
            "routes": _record_routes(),
            "refusals": _record_refusals(),
            "client": _record_client(),
        }
    finally:
        logging.disable(logging.NOTSET)
