"""Record the Python agent loop for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/agents.json``. Every model is a
script written here. Sections:

- ``defaults``: constants, default budget and the specs of the ready tools.
- ``schemas``: ``schema_of`` flat, nested and recursive.
- ``arguments`` / ``text_calls``: what is read out of a call, and the error
  text when it is not.
- ``runs``: scenarios as data (goal, script, tools, seeds) with everything
  the model was sent and the record of the run.
- ``media``: the tools over image, vision, speech and search fakes.
- ``structured`` / ``loops``: the wrappers over a whole agent.
- ``skills``, ``names``, ``moderation``, ``masked``: the helpers.
"""

import asyncio
import json
import logging
import pathlib
import tempfile
from collections.abc import Awaitable, Callable, Sequence
from typing import Any

from pydantic import BaseModel, Field

from tempest_fastapi_sdk import agents
from tempest_fastapi_sdk.agents import _tool_calls, skills, structured
from tempest_fastapi_sdk.agents.testing import FailingBackend, ScriptedBackend
from tempest_fastapi_sdk.genai.audio.schemas import Transcription
from tempest_fastapi_sdk.genai.moderation import RuleModerator
from tempest_fastapi_sdk.genai.schemas import GeneratedImage, ImageGenerationConfig
from tempest_fastapi_sdk.schemas import BaseSchema

SECRET_TEXTS: list[str] = [
    "401 for https://api.test/v1?apikey=abc123&page=2",
    "refused: https://api.test/v1?page=2&access_token=abc.def",
    'headers: {"Authorization": "Bearer abc.def", "Accept": "*/*"}',
    "Proxy-Authorization: Basic Zm9vOmJhcg==",
    "cannot reach postgresql://admin:hunter2@db:5432/app",
    "nothing to hide in /v1/items?page=2",
    "the key abc123 is in another shape",
]
"""Error texts, most with a credential in them."""

ARGUMENTS: list[str] = [
    "",
    "{}",
    ' {"a": 1, "b": [1.0, 2e3, -0, -1.5E-2, 18446744073709551615]} ',
    '{"a": 1, "a": 2, "b": null}',
    '{"a": "\\u00e9\\n\\ud83d\\ude00\\/"}',
    "[1]",
    "3",
    '"text"',
    "null",
    "oops",
    "{",
    "{a}",
    '{"a"',
    '{"a" 1}',
    '{"a":',
    '{"a": }',
    '{"a": 1',
    '{"a": 1 "b": 2}',
    '{"a": 1,}',
    '{"a": 1, b}',
    '{"a": [1,]}',
    '{"a": [1 2]}',
    '{"a": [',
    '{"a": "open',
    '{"a": "open\\',
    '{"a": "bad \\x"}',
    '{"a": "bad \\u12g4"}',
    '{"a": "bad \\u12',
    '{"a": "line\nbreak"}',
    '{"a": 1}\n\n{"b": 2}',
    '{\n  "a": 1,\n  "b": tru\n}',
    '{"a": 01}',
    '{"a": .5}',
    '{"a": 1.}',
    '{"a": -}',
    "\ufeff{}",
]
"""The ``arguments`` text of a call, good and bad."""

TEXT_CALLS: list[str] = [
    '{"name": "echo", "arguments": {"text": "hi"}}',
    '  {"name": "echo", "arguments": "{\\"text\\": \\"hi\\"}"}  ',
    '```json\n{"name": "echo", "arguments": {}}\n```',
    '```\r\n{"name": "echo", "arguments": {}}\r\n```',
    '```json {"name": "echo", "arguments": {}}```',
    'Sure:\n```json\n{"name": "echo", "arguments": {}}\n```',
    '[{"name": "echo", "arguments": {}}, {"name": "add", "arguments": {"a": 1}}]',
    '{"name": "echo", "arguments": {}}\n{"name": "add", "arguments": {}}',
    '{"name": "echo", "arguments": {}} and more',
    '{"name": "echo", "arguments": {}},{"name": "add", "arguments": {}}',
    '{"name": "other", "arguments": {}}',
    '[{"name": "echo", "arguments": {}}, {"name": "other", "arguments": {}}]',
    '{"name": "echo"}',
    '{"name": "echo", "arguments": null}',
    '{"name": "echo", "arguments": []}',
    '{"name": "echo", "arguments": "[1]"}',
    '{"name": "echo", "arguments": ""}',
    '{"name": 3, "arguments": {}}',
    '{"name": "echo", "arguments": {}, "id": "x"}',
    "[]",
    "{}",
    "[1, 2]",
    "plain text",
    "   ",
]
"""Replies, some of which are tool calls written as text."""

MODERATED: list[tuple[list[str], str]] = [
    (["secret"], "the SECRET plan"),
    (["secret"], "secretary"),
    (["secret"], "s\u200becret"),
    (["secret"], "\uff33\uff45\uff43\uff52\uff45\uff54"),
    (["strasse"], "Hauptstra\u00dfe is not it, STRA\u00dfE is"),
    (["$hit", "c++"], "I write c++, ok"),
    (["$hit"], "a$hit"),
    (["ab", "abc"], "xx abc"),
    (["a_b"], "a_bc a_b"),
    (["", "\u200b"], "anything"),
    ([], "anything"),
    (["pix"], "pix_key"),
    (["n\u00e3o"], "Na\u0303o!"),
]
"""``(blocklist, text)`` pairs."""


class Add(BaseModel):
    """Add two numbers."""

    a: int = Field(description="The first.")
    b: int = Field(default=1, ge=0, le=10)


class Leg(BaseModel):
    """One leg."""

    city: str
    nights: int = 1


class Trip(BaseModel):
    """A trip."""

    owner: str = Field(description="Who goes.")
    first: Leg
    legs: list[Leg] = Field(default_factory=list)


class Tree(BaseModel):
    """A tree."""

    label: str
    children: list["Tree"] = Field(default_factory=list)


class Forest(BaseModel):
    """Trees and one leg."""

    trees: list[Tree]
    leg: Leg | None = None


class Invoice(BaseSchema):
    """An invoice."""

    number: str = Field(min_length=2)
    total_cents: int = 0


def _echo_tool() -> agents.AgentTool:
    """Build ``echo``, which gives its text back.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(arguments: dict[str, Any], _context: agents.AgentContext) -> str:
        """Return the text."""
        return str(arguments["text"])

    return agents.text_tool("echo", "Give the text back.", handler)


def _add_tool() -> agents.AgentTool:
    """Build ``add``, a typed tool.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(args: Add, _context: agents.AgentContext) -> str:
        """Add."""
        return str(args.a + args.b)

    return agents.typed_tool("add", "Add two numbers.", Add, handler)


def _fail_tool() -> agents.AgentTool:
    """Build ``fail``: an :class:`AgentToolError`, or any other error.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(arguments: dict[str, Any], _context: agents.AgentContext) -> str:
        """Fail as asked."""
        if arguments.get("curated"):
            raise agents.AgentToolError("the ledger is closed")
        raise ValueError(str(arguments.get("message", "boom")))

    return agents.AgentTool("fail", "Fail.", {"type": "object", "properties": {}}, handler)


def _draw_tool() -> agents.AgentTool:
    """Build ``draw``: an artifact always called ``chart.png``.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(_arguments: dict[str, Any], _context: agents.AgentContext) -> agents.ToolResult:
        """Draw."""
        chart = agents.AgentArtifact(name="chart.png", media_type="image/png", data=b"\x89PNG", description="A chart")
        return agents.ToolResult(text=" Drew chart.png. ", artifacts=[chart])

    return agents.AgentTool("draw", "Draw a chart.", {"type": "object", "properties": {}}, handler)


def _submit_tool() -> agents.AgentTool:
    """Build ``submit``, whose result ends the run.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(arguments: dict[str, Any], _context: agents.AgentContext) -> agents.ToolResult:
        """Submit."""
        return agents.ToolResult(text=str(arguments.get("answer")), final=True)

    return agents.AgentTool("submit", "Submit.", {"type": "object", "properties": {}}, handler)


TOOLS: dict[str, Callable[[], agents.AgentTool]] = {
    "echo": _echo_tool,
    "add": _add_tool,
    "fail": _fail_tool,
    "draw": _draw_tool,
    "submit": _submit_tool,
    "save_text": agents.save_artifact_tool,
}
"""The tools a scenario names."""


def _call(name: str, arguments: Any, call_id: str | None = None) -> dict[str, Any]:
    """Build one tool call.

    Args:
        name (str): The tool.
        arguments (Any): Its arguments, an object or a JSON text.
        call_id (str | None): The provider's id.

    Returns:
        dict[str, Any]: The call.
    """
    call: dict[str, Any] = {"function": {"name": name, "arguments": arguments}}
    return {"id": call_id, "type": "function", **call} if call_id else call


def _says(content: str, *calls: dict[str, Any]) -> dict[str, Any]:
    """Build one reply of the model.

    Args:
        content (str): The text.
        *calls (dict[str, Any]): The calls.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"content": content, "tool_calls": list(calls)}


SCENARIOS: list[dict[str, Any]] = [
    {"name": "answers", "script": [_says("  Four.\n")]},
    {"name": "no_tools", "tools": [], "script": [_says("Four.")]},
    {
        "name": "one_tool",
        "script": [_says("Adding.", _call("add", {"a": 2, "b": 2})), _says("Four.")],
    },
    {
        "name": "call_ids_and_text_arguments",
        "script": [
            _says("", _call("add", '{"a": 2}', "call_1"), _call("echo", {"text": " hi "}, "call_2")),
            _says("Done."),
        ],
    },
    {
        "name": "bad_calls",
        "script": [
            _says(
                "",
                _call("draw_it", {}),
                _call("", {}),
                _call("add", "{oops}"),
                _call("add", "[1]"),
                _call("add", {"a": "x", "b": 11}),
                _call("add", {}),
            ),
            _says("Sorry."),
        ],
    },
    {
        "name": "tool_errors",
        "script": [
            _says("", _call("fail", {"curated": True}), _call("fail", {"message": SECRET_TEXTS[0]})),
            _says("Failed."),
        ],
    },
    {
        "name": "tool_errors_exposed",
        "options": {"expose_tool_errors": True},
        "script": [
            _says("", _call("fail", {"curated": True}), _call("fail", {"message": SECRET_TEXTS[0]})),
            _says("Failed."),
        ],
    },
    {
        "name": "artifacts",
        "seeds": ["chart.png"],
        "script": [
            _says("", _call("draw", {}), _call("draw", {}), _call("save_text", {"content": "x", "filename": "chart.png"})),
            _says("", _call("save_text", {"content": "ol\u00e1", "filename": "a.txt"}), _call("save_text", {"content": "y"})),
            _says("Drew."),
        ],
    },
    {"name": "text_call", "script": [_says('{"name": "echo", "arguments": {"text": "hi"}}'), _says("ok")]},
    {
        "name": "text_call_off",
        "options": {"parse_text_tool_calls": False},
        "script": [_says('{"name": "echo", "arguments": {"text": "hi"}}')],
    },
    {
        "name": "final_tool",
        "script": [_says("", _call("submit", {"answer": "42"}), _call("echo", {"text": "never"}))],
    },
    {"name": "empty", "script": [_says("  \n")]},
    {"name": "empty_after_text", "script": [_says("Looking.", _call("echo", {"text": "a"})), _says("")]},
    {
        "name": "max_steps",
        "budget": {"max_steps": 3},
        "script": [_says("Again.", _call("echo", {"text": "a"}), _call("echo", {"text": "b"}), _call("echo", {"text": "c"}))],
    },
    {
        "name": "max_tool_calls",
        "budget": {"max_tool_calls": 1},
        "script": [_says("", _call("echo", {"text": "a"}), _call("echo", {"text": "b"}))],
    },
    {"name": "backend_down", "failing": True, "script": []},
    {"name": "blocked_goal", "blocklist": ["bike"], "goal": "Draw a bike", "script": []},
    {"name": "blocked_answer", "blocklist": ["bike"], "script": [_says("A bike it is.")]},
    {"name": "moderated", "blocklist": ["bike"], "script": [_says("A car it is.")]},
    {
        "name": "skills",
        "skills": True,
        "script": [
            _says("", _call("echo", {"text": "a"}), _call("load_skill", {"name": "nope"})),
            _says("", _call("load_skill", {"name": " invoicing "}), _call("load_skill", {"name": "invoicing"})),
            _says("", _call("add", {"a": 1})),
            _says("ok"),
        ],
    },
    {
        "name": "delegation",
        "helper": [_says("", _call("draw", {})), _says("Bikes have two wheels.")],
        "script": [
            _says("", _call("ask_helper", {"goal": " Find facts. "}), _call("ask_helper", {"goal": " "})),
            _says("Two wheels."),
        ],
    },
    {
        "name": "delegation_cut",
        "helper": [_says("Half of it.", _call("echo", {"text": "a"}))],
        "helper_budget": {"max_steps": 1},
        "script": [_says("", _call("ask_helper", {"goal": "Find facts."})), _says("Half.")],
    },
    {
        "name": "delegation_too_deep",
        "helper": [],
        "depth": 3,
        "script": [_says("", _call("ask_helper", {"goal": "Find facts."})), _says("Alone.")],
    },
]
"""The runs, as data the Rust test builds the same agent from."""


def _step(step: dict[str, Any]) -> dict[str, Any]:
    """Drop the time of a step and of the ones under it.

    Args:
        step (dict[str, Any]): The dumped step.

    Returns:
        dict[str, Any]: The step without ``seconds``.
    """
    kept = {key: value for key, value in step.items() if key != "seconds"}
    return {**kept, "children": [_step(child) for child in step["children"]]}


def _run(run: agents.AgentRun) -> dict[str, Any]:
    """Dump what a run is, times and ids aside.

    Args:
        run (agents.AgentRun): The run.

    Returns:
        dict[str, Any]: The comparable record.
    """
    return {
        "goal": run.goal,
        "output": run.output,
        "stop_reason": str(run.stop_reason),
        "agent": run.agent,
        "owner": run.owner,
        "tool_calls": run.tool_calls,
        "steps": [_step(step.model_dump(mode="json")) for step in run.steps],
        "artifacts": [
            [item.name, item.media_type, item.data.decode("latin-1"), item.description] for item in run.artifacts
        ],
    }


def _seen(backend: Any) -> dict[str, Any]:
    """Return what a scripted model was sent.

    Args:
        backend (Any): The backend.

    Returns:
        dict[str, Any]: The conversations and the tools offered.
    """
    if not isinstance(backend, ScriptedBackend):
        return {"messages": [], "specs": []}
    return {"messages": backend.messages_seen, "specs": backend.specs_seen}


def _skill() -> agents.Skill:
    """Build the skill of the scenarios.

    Returns:
        agents.Skill: A skill with a tool of its own.
    """
    return agents.Skill(
        name="invoicing",
        description="Read invoices.",
        instructions="Check the total.",
        tools=[_add_tool()],
    )


async def _scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one scenario.

    Args:
        scenario (dict[str, Any]): Its description.

    Returns:
        dict[str, Any]: The description plus what happened.
    """
    backend: Any = FailingBackend() if scenario.get("failing") else ScriptedBackend(scenario["script"])
    names = scenario.get("tools", [name for name in TOOLS if not (scenario.get("skills") and name == "add")])
    tools = [TOOLS[name]() for name in names]
    helper = ScriptedBackend(scenario.get("helper", []))
    if "helper" in scenario:
        specialist = agents.Agent(
            helper,
            tools=[_draw_tool(), _echo_tool()],
            system_prompt="You help.",
            budget=agents.AgentBudget(**scenario.get("helper_budget", {})),
            name="helper",
        )
        tools.append(agents.agent_tool(specialist))
    agent = agents.Agent(
        backend,
        tools=tools,
        skills=[_skill()] if scenario.get("skills") else [],
        budget=agents.AgentBudget(**scenario.get("budget", {})),
        moderator=RuleModerator(scenario["blocklist"]) if "blocklist" in scenario else None,
        **scenario.get("options", {}),
    )
    context = agents.AgentContext(owner="user-42", depth=scenario.get("depth", 0))
    for name in scenario.get("seeds", []):
        context.artifacts[name] = agents.AgentArtifact(name=name, media_type="image/png", data=b"seed")
    run = await agent.run(scenario.get("goal", " What is it? "), context=context)
    return {**scenario, "tools": names, "seen": _seen(backend), "helper_seen": _seen(helper), "run": _run(run)}


class _Painter:
    """Draws the same image and remembers what it was asked."""

    def __init__(self, image_format: str = "png") -> None:
        """Configure the image.

        Args:
            image_format (str): The encoding it reports.
        """
        self.image_format = image_format
        self.asked: list[Any] = []

    async def generate(self, prompt: str, /, *, config: ImageGenerationConfig | None = None) -> Sequence[GeneratedImage]:
        """Draw."""
        assert config is not None
        self.asked.append([prompt, config.steps, config.seed])
        return [GeneratedImage(data=b"img", image_format=self.image_format, seed=7, width=512, height=256)]


class _Eyes:
    """Says what it was asked and how many bytes it saw."""

    async def generate(self, prompt: str, /, *, images: list[bytes | str]) -> str:
        """Look."""
        image = images[0]
        data = image if isinstance(image, bytes) else pathlib.Path(image).read_bytes()
        return f"{prompt} -> {data.decode()}"


class _Ears:
    """Transcribes to the language it was told."""

    async def transcribe(self, audio: Any, /, *, language: str | None = None, **_options: Any) -> Transcription:
        """Listen."""
        data = audio if isinstance(audio, bytes) else pathlib.Path(audio).read_bytes()
        return Transcription(text=data.decode(), language=language or "")


class _Voice:
    """Speaks the text as its bytes."""

    async def synthesize(self, text: str, /, *, language: str | None = None, speaker: str | None = None) -> bytes:
        """Speak."""
        return f"{language}:{speaker}:{text}".encode()


class _Corpus:
    """Answers a search with what it was asked."""

    async def retrieve(self, query: str, /, **options: int) -> str:
        """Search."""
        return "" if query == "nothing" else f"{query} {list(options.values())}"


MEDIA_CALLS: list[tuple[str, dict[str, Any]]] = [
    ("generate_image", {"prompt": " a bike ", "steps": 4, "seed": "7", "filename": "bike"}),
    ("generate_image", {"prompt": "a car"}),
    ("generate_image", {"prompt": "a bus", "filename": "photo.png"}),
    ("generate_image", {}),
    ("describe_image", {"artifact": "photo.png"}),
    ("describe_image", {"artifact": "photo.png", "question": "What color?"}),
    ("describe_image", {"artifact": "none.png"}),
    ("describe_image", {"path": "clip.txt"}),
    ("describe_image", {}),
    ("describe_rooted", {"path": "clip.txt"}),
    ("describe_rooted", {"path": "missing.txt"}),
    ("describe_rooted", {"path": "../clip.txt"}),
    ("describe_rooted", {"path": "/etc/passwd"}),
    ("describe_rooted", {"path": "."}),
    ("describe_rooted", {"path": "file://clip.txt"}),
    ("describe_rooted", {"path": "clip.txt\0"}),
    ("describe_rooted", {}),
    ("transcribe_audio", {"artifact": "photo.png", "language": "pt"}),
    ("transcribe_audio", {"artifact": "photo.png"}),
    ("speak", {"text": " Ol\u00e1 ", "filename": "hi", "language": "pt"}),
    ("speak", {"text": "Ol\u00e1"}),
    ("speak", {"text": ""}),
    ("search_documents", {"query": "pix"}),
    ("search_documents", {"query": "pix", "top_k": "3"}),
    ("search_documents", {"query": "nothing"}),
    ("search_documents", {"query": None}),
    ("search_documents", {}),
    ("search_web", {"query": "pix", "max_results": 2}),
    ("search_web", {"query": "nothing"}),
    ("save_text", {"content": "caf\u00e9", "filename": "a.txt"}),
    ("save_text", {"content": "caf\u00e9"}),
    ("save_text", {"content": "x", "filename": "photo.png"}),
    ("save_text", {}),
]
"""Calls to the ready tools, each on a fresh context with ``photo.png``."""


def _media_tools(root: str) -> dict[str, agents.AgentTool]:
    """Build the ready tools over the fakes.

    Args:
        root (str): The directory ``describe_rooted`` may read.

    Returns:
        dict[str, agents.AgentTool]: The tools by name.
    """
    tools = [
        agents.generate_image_tool(_Painter()),
        agents.describe_image_tool(_Eyes()),
        agents.describe_image_tool(_Eyes(), name="describe_rooted", path_root=root),
        agents.transcribe_audio_tool(_Ears()),
        agents.transcribe_audio_tool(_Ears(), name="transcribe_rooted", path_root=root),
        agents.speak_tool(_Voice()),
        agents.retrieve_tool(_Corpus()),
        agents.web_search_tool(_Corpus()),
        agents.save_artifact_tool(),
    ]
    return {tool.name: tool for tool in tools}


async def _outcome(work: Awaitable[Any]) -> dict[str, Any]:
    """Await a tool and keep its result or its error.

    Args:
        work (Awaitable[Any]): The invocation.

    Returns:
        dict[str, Any]: ``text`` and ``artifacts``, or ``error``.
    """
    try:
        result = await work
    except Exception as exc:
        return {"error": [type(exc).__name__, str(exc)]}
    return {
        "text": result.text,
        "artifacts": [
            [item.name, item.media_type, item.data.decode("latin-1"), item.description] for item in result.artifacts
        ],
    }


async def _media() -> dict[str, Any]:
    """Record the ready tools: specs and calls.

    Returns:
        dict[str, Any]: ``specs`` and ``calls``.
    """
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "root"
        root.mkdir()
        (root / "clip.txt").write_text("inside", encoding="utf-8")
        (pathlib.Path(directory) / "clip.txt").write_text("outside", encoding="utf-8")
        tools = _media_tools(str(root))
        calls: list[Any] = []
        for name, arguments in MEDIA_CALLS:
            context = agents.AgentContext()
            context.artifacts["photo.png"] = agents.AgentArtifact(
                name="photo.png", media_type="image/png", data=b"photo"
            )
            calls.append([name, arguments, await _outcome(tools[name].invoke(arguments, context))])
        return {"specs": [tool.to_spec() for tool in tools.values()], "calls": calls}


STRUCTURED: list[dict[str, Any]] = [
    {"name": "tool", "script": [_says("", _call("final_answer", {"number": " NF-1 ", "total_cents": 5}))]},
    {
        "name": "corrected",
        "script": [
            _says("", _call("final_answer", {"number": "N", "total_cents": "x"})),
            _says("", _call("final_answer", {"number": "NF-1"})),
        ],
    },
    {"name": "prose_json", "script": [_says('It is {"number": "NF-1"}, done.')]},
    {"name": "prose_bad_json", "retry": False, "script": [_says('It is {"number": }, done.')]},
    {"name": "prose_wrong_shape", "retry": False, "script": [_says('It is {"total_cents": "x"}, done.')]},
    {"name": "prose_reversed", "retry": False, "script": [_says("} nothing {")]},
    {"name": "prose_only", "retry": False, "script": [_says("It is NF-1.")]},
    {"name": "no_fallback", "fallback": False, "script": [_says("It is NF-1.")]},
    {
        "name": "extracted",
        "script": [_says("It is NF-1."), _says("", _call("final_answer", {"number": "NF-1"}))],
    },
    {"name": "extraction_prose", "script": [_says("It is NF-1."), _says("NF-1, I said.")]},
    {"name": "extraction_empty", "script": [_says("It is NF-1."), _says("")]},
    {"name": "empty", "script": [_says("")]},
    {
        "name": "cut",
        "budget": {"max_steps": 1},
        "script": [_says("Wait.", _call("final_answer", {"number": "NF-1"}))],
    },
]
"""Structured runs, as data."""


async def _structured(case: dict[str, Any]) -> dict[str, Any]:
    """Run one structured case.

    Args:
        case (dict[str, Any]): Its description.

    Returns:
        dict[str, Any]: The description plus what happened.
    """
    backend = ScriptedBackend(case["script"])
    agent = agents.Agent(backend, budget=agents.AgentBudget(**case.get("budget", {})))
    run = await structured.run_structured(
        agent,
        "Read it.",
        Invoice,
        allow_text_fallback=case.get("fallback", True),
        extraction_retry=case.get("retry", True),
    )
    return {
        **case,
        "seen": _seen(backend),
        "run": _run(run),
        "data": run.data.model_dump(mode="json") if run.data is not None else None,
        "parse_error": run.parse_error,
        "verdict": structured.structured_verdict(run),
    }


def _loop(result: agents.LoopResult) -> dict[str, Any]:
    """Dump a loop, times aside.

    Args:
        result (agents.LoopResult): The result.

    Returns:
        dict[str, Any]: The comparable record.
    """
    return {
        "goal": result.goal,
        "output": result.output,
        "accepted": result.accepted,
        "rounds": result.rounds,
        "iterations": [
            [item.index, item.run.goal, item.run.output, item.accepted, item.critique] for item in result.iterations
        ],
    }


async def _loops() -> dict[str, Any]:
    """Record ``run_until`` and ``refine``.

    Returns:
        dict[str, Any]: One entry per loop.
    """
    second = ScriptedBackend([_says("no"), _says("yes"), _says("never")])
    accepted = await agents.run_until(agents.Agent(second), "Say yes.", until=lambda run: run.output == "yes")
    never = await agents.run_until(
        agents.Agent(ScriptedBackend([_says("a"), _says("b")])),
        "Say yes.",
        until=lambda _run: False,
        max_rounds=2,
        feedback=lambda run, index: f"{index}: not {run.output}",
    )
    reviews = [_says("Too long."), _says(" approved ")]
    refined = await agents.refine(
        agents.Agent(ScriptedBackend([_says("draft"), _says("final")])),
        agents.Agent(ScriptedBackend(reviews)),
        "Write.",
    )
    hedged = await agents.refine(
        agents.Agent(ScriptedBackend([_says("draft")])),
        agents.Agent(ScriptedBackend([_says("APPROVED? No.")])),
        "Write.",
        max_rounds=1,
    )
    cut = await agents.refine(
        agents.Agent(
            ScriptedBackend([_says("half", _call("echo", {"text": "a"}))]),
            tools=[_echo_tool()],
            budget=agents.AgentBudget(max_steps=1),
        ),
        agents.Agent(ScriptedBackend([_says("APPROVED")])),
        "Write.",
        max_rounds=1,
    )
    results = {"accepted": accepted, "never": never, "refined": refined, "hedged": hedged, "cut": cut}
    return {name: _loop(result) for name, result in results.items()}


def _skills() -> dict[str, Any]:
    """Record the skill files and the texts of a skill.

    Returns:
        dict[str, Any]: The files with what is read from them.
    """
    files: dict[str, str] = {
        "invoicing": "---\nname: invoicing\ndescription: 'Read invoices: NF-e.'\n---\n\nCheck.\n\n---\nEnd.\n",
        "unnamed": "---\ndescription: \"No name.\"\nother: x\n---\nBody",
        "bare": "No frontmatter",
        "open": "---\nname: open\n",
    }
    read: dict[str, Any] = {}
    with tempfile.TemporaryDirectory() as directory:
        for name, text in files.items():
            path = pathlib.Path(directory) / name / "SKILL.md"
            path.parent.mkdir()
            path.write_text(text, encoding="utf-8")
            try:
                skill = agents.skill_from_markdown(path)
            except ValueError as exc:
                read[name] = {"error": str(exc).split(": ", 1)[1]}
            else:
                read[name] = [skill.name, skill.description, skill.instructions]
    return {
        "files": files,
        "read": read,
        "body": _skill().body(),
        "bare_body": agents.Skill(name="a", description="b").body(),
        "prompt": skills.skills_prompt([_skill()]),
        "loader": skills.load_skill_tool([_skill()]).to_spec(),
    }


def _names() -> list[Any]:
    """Record the free variants of names already taken.

    Returns:
        list[Any]: ``[name, first variant, second variant]``.
    """
    variants: list[Any] = []
    for name in ["chart.png", "a.tar.gz", "v1.2/report", ".env", "plain", "helper/bike.png"]:
        context = agents.AgentContext()
        found: list[str] = [name]
        for _ in range(2):
            taken = found[-1]
            context.artifacts[taken] = agents.AgentArtifact(name=taken, media_type="x/y", data=b"")
            found.append(context.unique_artifact_name(name))
        variants.append(found)
    return variants


async def _masked() -> list[Any]:
    """Record the error texts as ``expose_tool_errors`` shows them.

    Returns:
        list[Any]: ``[text, error]``.
    """
    shown: list[Any] = []
    for text in SECRET_TEXTS:
        backend = ScriptedBackend([_says("", _call("fail", {"message": text})), _says("ok")])
        agent = agents.Agent(backend, tools=[_fail_tool()], expose_tool_errors=True)
        run = await agent.run("Go.")
        shown.append([text, run.steps[1].error])
    return shown


async def record_agents_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    budget = agents.AgentBudget()
    return {
        "defaults": {
            "system_prompt": agents.DEFAULT_SYSTEM_PROMPT,
            "critic_prompt": agents.DEFAULT_CRITIC_PROMPT,
            "approval_token": agents.APPROVAL_TOKEN,
            "load_skill_tool": agents.LOAD_SKILL_TOOL,
            "final_answer_tool": agents.FINAL_ANSWER_TOOL,
            "max_depth": agents.DEFAULT_MAX_DEPTH,
            "budget": budget.model_dump(),
            "step_kinds": [str(kind.value) for kind in agents.StepKindEnum],
            "stop_reasons": [str(reason.value) for reason in agents.StopReasonEnum],
            "text_tool": _echo_tool().to_spec(),
            "answer_tool": structured.final_answer_tool(Invoice).to_spec(),
            "agent_tool": agents.agent_tool(agents.Agent(ScriptedBackend([]), name="helper")).to_spec(),
        },
        "schemas": {
            model.__name__: json.dumps(agents.schema_of(model)) for model in [Add, Trip, Tree, Forest, Invoice]
        },
        "arguments": [[text, list(_tool_calls.parse_arguments(text))] for text in ARGUMENTS],
        "text_calls": [[text, _tool_calls.parse_text_tool_calls(text, ["echo", "add"])] for text in TEXT_CALLS],
        "runs": [await _scenario(scenario) for scenario in SCENARIOS],
        "media": await _media(),
        "structured": [await _structured(case) for case in STRUCTURED],
        "loops": await _loops(),
        "skills": _skills(),
        "names": _names(),
        "moderation": [
            [terms, text, (await RuleModerator(terms).check(text)).model_dump()] for terms, text in MODERATED
        ],
        "masked": await _masked(),
    }


def record_agents() -> dict[str, Any]:
    """Run :func:`record_agents_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    logging.disable(logging.CRITICAL)
    try:
        return asyncio.run(record_agents_async())
    finally:
        logging.disable(logging.NOTSET)
