"""Record the Python speech backends for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_speech.json``. Sections:

- ``constants`` / ``languages``: the wire constants and the language codes.
- ``openai`` / ``ollama``: every call against a scripted transport, with the
  requests it sent and what it answered. The multipart boundary, which is
  random, is written as ``BOUNDARY``.
- ``responses``: what ``speech_response`` serves.
- ``router``: what ``/transcribe`` and ``/tts`` of ``make_genai_router`` answer to
  raw requests, and what they asked of the backend.
- ``wavs``: ``fix_streamed_wav_sizes``, byte by byte.
- ``aligned``: the pieces of ``PCMAligner``.

No request leaves the process: the HTTP client runs on a ``MockTransport``.
"""

import asyncio
import json
import struct
import tempfile
from collections.abc import AsyncIterator, Callable
from pathlib import Path
from typing import Any

import httpx
from fastapi import FastAPI

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions.base import AppException
from tempest_fastapi_sdk.exceptions.validation import ValidationException
from tempest_fastapi_sdk.genai import make_genai_router, ollama_speech, openai_compat_speech
from tempest_fastapi_sdk.genai.audio.language import LanguageEnum, whisper_language
from tempest_fastapi_sdk.genai.audio.pcm import PCMAligner
from tempest_fastapi_sdk.genai.audio.schemas import Transcription, TranscriptionSegment, TranscriptionWord
from tempest_fastapi_sdk.genai.hosted import HostedAPIError
from tempest_fastapi_sdk.genai.ollama import OllamaError
from tempest_fastapi_sdk.genai.schemas import GenAIRequestLimits
from tempest_fastapi_sdk.utils.retry import RetryPolicy

KEY: str = "test-key"
SERVER: str = "http://speech.local"
SENT_HEADERS: tuple[str, ...] = ("authorization", "content-type", "x-extra")
AUDIO: str = "RIFF gravação"

HEARD: dict[str, Any] = {
    "text": " Olá, Conceição. ",
    "language": "portuguese",
    "duration": 2.5,
    "segments": [
        {"id": 0, "start": 0, "end": 1.25, "text": " Olá,"},
        {"start": None, "end": "2.5", "text": None},
        {},
    ],
    "words": [
        {"word": " Olá,", "start": 0.0, "end": 0.5, "probability": 0.75},
        {"word": "Conceição.", "end": 2, "probability": True},
        "not a word",
        {"probability": "0.5"},
        {"word": "x", "probability": 1},
    ],
}


def _reply(body: Any, status: int = 200) -> dict[str, Any]:
    """Build a scripted reply.

    Args:
        body (Any): The body; a string goes as it is.
        status (int): The status.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)}


def _error(status: int, message: Any = "no such voice", **fields: Any) -> dict[str, Any]:
    """Build a scripted refusal in the ``OpenAI`` shape.

    Args:
        status (int): The status.
        message (Any): The message.
        **fields (Any): More fields of the error.

    Returns:
        dict[str, Any]: The reply.
    """
    return _reply({"error": {"message": message, **fields}}, status)


NO_RETRY: dict[str, Any] = {"max_attempts": 1}

OPENAI_CALLS: list[dict[str, Any]] = [
    {"name": "defaults", "call": "transcribe", "replies": [_reply(HEARD)]},
    {
        "name": "every hint", "call": "transcribe", "replies": [_reply(HEARD)],
        "kwargs": {"language": "pt", "prompt": "São João del-Rei\r\n--x", "temperature": 0.0, "with_words": True},
    },
    {
        "name": "words without segments", "call": "transcribe", "replies": [_reply(HEARD)],
        "kwargs": {"with_words": True, "with_segments": False, "temperature": 0.25},
    },
    {"name": "without segments", "call": "transcribe", "replies": [_reply(HEARD)], "kwargs": {"with_segments": False}},
    {
        "name": "the language asked for", "call": "transcribe", "replies": [_reply({"text": None, "language": None})],
        "kwargs": {"language": "pt", "prompt": ""},
    },
    {"name": "empty language", "call": "transcribe", "replies": [_reply({})], "kwargs": {"language": ""}},
    {"name": "odd lists", "call": "transcribe", "replies": [_reply({"text": 5, "segments": ["x"], "words": {}})]},
    {
        "name": "extra headers", "call": "transcribe", "replies": [_reply({"text": "a"})],
        "options": {"extra_headers": {"X-Extra": "1", "Authorization": "no"}},
    },
    {"name": "retried", "call": "transcribe", "replies": [_error(429), _reply({}, 503), _reply({"text": "a"})]},
    {"name": "bad audio", "call": "transcribe", "replies": [_error(400, "cannot decode", code="invalid_audio")]},
    {
        "name": "sdk refusal", "call": "transcribe",
        "replies": [_reply({"detail": "Audio vazio", "code": "VALIDATION_ERROR", "details": {}}, 422)],
    },
    {"name": "too large there", "call": "transcribe", "replies": [_error(413, "over 25 MB", code=413)]},
    {"name": "a text error", "call": "transcribe", "replies": [_reply({"error": "nope"}, 400)]},
    {"name": "a page", "call": "transcribe", "replies": [_reply("<html>secret audio</html>", 400)], "raw": True},
    {"name": "a list", "call": "transcribe", "replies": [_reply({"detail": [{"msg": "x"}]}, 422)], "raw": True},
    *[
        {"name": f"file {name}", "call": "transcribe", "filename": name, "replies": [_reply({})]}
        for name in ("clip.mp3", "gravação 1.wav", 'a"\r\nX-Evil: 1.mp3', "noext")
    ],
    {"name": "refused key", "call": "transcribe", "replies": [_error(401, "bad key", type="auth")]},
    {"name": "server down", "call": "transcribe", "retry": NO_RETRY, "replies": [_error(503, "later")]},
    {"name": "not an object", "call": "transcribe", "replies": [_reply("[1]")], "broken": True},
    {"name": "not json", "call": "transcribe", "replies": [_reply("oi")], "broken": True},
    {"name": "speak", "call": "synthesize", "text": "Olá, ção", "replies": [_reply("áudio")]},
    {
        "name": "speak, everything", "call": "synthesize", "text": "Olá", "replies": [_reply("audio")],
        "kwargs": {"voice": "alloy", "language": "zh-cn", "response_format": "mp3"}, "clip": "clip é",
        "options": {"speech_model": "tts-1"},
    },
    {
        "name": "speak, empty language", "call": "synthesize", "text": "a", "kwargs": {"language": ""},
        "replies": [_reply("x")],
    },
    {"name": "speak, no audio", "call": "synthesize", "text": "a", "replies": [_reply("")], "broken": True},
    {
        "name": "speak, unknown voice", "call": "synthesize", "text": "a", "kwargs": {"voice": "x"},
        "options": {"provider": "openai"}, "replies": [_error(400, code="voice")],
    },
    {"name": "stream", "call": "synthesize_stream", "text": "Olá", "replies": [_reply("abcdefgh")]},
    {
        "name": "stream, everything", "call": "synthesize_stream", "text": "Olá", "replies": [_reply("abcd")],
        "kwargs": {"voice": "ana", "language": "pt"}, "clip": "clip",
    },
    {"name": "stream, refused", "call": "synthesize_stream", "text": "", "replies": [_error(422, "blank")]},
    {"name": "stream, no key", "call": "synthesize_stream", "text": "a", "replies": [_error(403, "no")]},
    {
        "name": "stream, retried on open", "call": "synthesize_stream", "text": "a",
        "replies": [_reply({}, 503), _reply("ab")],
    },
    {"name": "stream, empty", "call": "synthesize_stream", "text": "a", "replies": [_reply("")]},
]

OLLAMA_CALLS: list[dict[str, Any]] = [
    {"name": "defaults", "call": "transcribe", "replies": [_reply(HEARD)]},
    {"name": "empty", "call": "transcribe", "replies": [_reply({"text": None, "segments": None})]},
    {"name": "a file", "call": "transcribe", "filename": "clip.wav", "replies": [_reply({})]},
    {"name": "language refused", "call": "transcribe", "kwargs": {"language": "pt"}},
    {"name": "prompt refused", "call": "transcribe", "kwargs": {"prompt": "", "temperature": 0.5}},
    {"name": "temperature refused", "call": "transcribe", "kwargs": {"temperature": 0.0}},
    {"name": "bad audio", "call": "transcribe", "replies": [_error(400, "cannot decode audio")]},
    {"name": "not pulled", "call": "transcribe", "replies": [_error(404, "model 'm' not found")]},
    {"name": "retried", "call": "transcribe", "replies": [_reply({}, 503), _reply({"text": "a"})]},
    {"name": "not an object", "call": "transcribe", "replies": [_reply("[1]")], "broken": True},
    {"name": "not json", "call": "transcribe", "replies": [_reply("oi")], "broken": True},
    {"name": "speak", "call": "synthesize", "text": "Olá, ção", "replies": [_reply("áudio")]},
    {
        "name": "speak, pcm", "call": "synthesize", "text": "a", "replies": [_reply("abc")],
        "kwargs": {"voice": "female-portuguese", "response_format": "pcm"},
    },
    {"name": "speak, language refused", "call": "synthesize", "text": "a", "kwargs": {"language": "pt"}},
    {
        "name": "speak, unknown voice", "call": "synthesize", "text": "a", "kwargs": {"voice": "x"},
        "replies": [_error(400)],
    },
    {
        "name": "speak, native error", "call": "synthesize", "text": "a",
        "replies": [_reply({"error": "no speech"}, 400)],
    },
    {
        "name": "speak, a page", "call": "synthesize", "text": "a",
        "replies": [_reply("<html>a</html>", 400)], "raw": True,
    },
    {"name": "stream", "call": "stream_speech", "text": "Olá", "replies": [_reply("abcdefg")]},
    {
        "name": "stream, wav", "call": "stream_speech", "text": "a", "replies": [_reply("RIFFxxxx")],
        "kwargs": {"voice": "v", "response_format": "wav"},
    },
    {"name": "stream, refused", "call": "stream_speech", "text": "", "replies": [_error(400, "empty input")]},
    {"name": "stream, not pulled", "call": "stream_speech", "text": "a", "replies": [_error(404, "not found")]},
    {"name": "stream, language refused", "call": "stream_speech", "text": "a", "kwargs": {"language": "pt"}},
    {"name": "voices", "call": "voices", "replies": [_reply({"voices": ["ana", "Conceição", 3]})]},
    {"name": "no voices", "call": "voices", "replies": [_reply({"voices": None})]},
    {"name": "voices, not pulled", "call": "voices", "replies": [_reply({"error": "model 'm' not found"}, 404)]},
]

RESPONSES: list[dict[str, Any]] = [
    {"name": "pcm", "replies": [_reply("abcdef")]},
    {"name": "wav", "kwargs": {"response_format": "wav"}, "replies": [_reply("RIFF")]},
    {"name": "no audio", "replies": [_reply("")]},
    {"name": "refused", "kwargs": {"voice": "x"}, "replies": [_error(400)]},
]


def _part(name: str, value: str, filename: str | None = None) -> str:
    """Build a part of a form.

    Args:
        name (str): Its field.
        value (str): Its content.
        filename (str | None): The name of the file, for a file.

    Returns:
        str: The part.
    """
    file = "" if filename is None else f'; filename="{filename}"\r\nContent-Type: audio/wav'
    return f'--B\r\nContent-Disposition: form-data; name="{name}"{file}\r\n\r\n{value}\r\n'


def _form(*parts: str, query: str = "") -> list[str]:
    """Build a request to ``/transcribe``.

    Args:
        *parts (str): The parts.
        query (str): The query string, with its ``?``.

    Returns:
        list[str]: The path, the media type and the body.
    """
    return [f"/api/genai/transcribe{query}", "multipart/form-data; boundary=B", "".join(parts) + "--B--\r\n"]


def _speak(**body: Any) -> list[str]:
    """Build a request to ``/tts``.

    Args:
        **body (Any): The fields.

    Returns:
        list[str]: The path, the media type and the body.
    """
    return ["/api/genai/tts", "application/json", json.dumps(body, ensure_ascii=False)]


ROUTER_LIMITS: dict[str, int] = {"max_prompt_chars": 5, "max_tts_chars": 5, "max_upload_bytes": 16}
CLIP: str = _part("file", "gravação", "clip.wav")

ROUTER_REQUESTS: list[list[str]] = [
    _form(CLIP),
    _form(CLIP, query="?language=pt"),
    _form(CLIP, query="?language="),
    _form(CLIP, query="?language=pt&language=en&other=1"),
    _form(CLIP, _part("prompt", " ação")),
    _form(_part("prompt", "ação"), CLIP),
    _form(CLIP, _part("prompt", "")),
    _form(CLIP, _part("prompt", "a"), _part("prompt", "b")),
    _form(CLIP, _part("prompt", "açãoção")),
    _form(CLIP, _part("language", "pt"), _part("other", "x")),
    _form(_part("file", "a" * 16, "a.wav")),
    _form(_part("file", "a" * 17, "a.wav")),
    _form(_part("file", "", "a.wav")),
    _form(CLIP, _part("file", "last", "b.wav")),
    _form(_part("file", "not a file")),
    _form(_part("prompt", "a")),
    _form(),
    _form(_part("file", "refuse", "a.wav")),
    ["/api/genai/transcribe", "multipart/form-data", CLIP],
    ["/api/genai/transcribe", "multipart/form-data; boundary=B", "not a form"],
    ["/api/genai/transcribe", "application/json", '{"file": "a"}'],
    ["/api/genai/transcribe", "audio/wav", "RIFF"],
    _speak(text="Olá"),
    _speak(text=" ação ", language="pt", speaker="ana"),
    _speak(text="Olá", language=None, speaker=""),
    _speak(text=""),
    _speak(text="açãoçã"),
    _speak(text="não"),
    _speak(language="pt"),
    _speak(text=5),
]
"""The requests to a router with the ceilings of ``ROUTER_LIMITS``."""


class Speech:
    """Hears and says what a script tells it, and keeps what it was asked."""

    def __init__(self) -> None:
        """Start without calls."""
        self.calls: list[list[Any]] = []

    async def transcribe(
        self,
        audio: bytes,
        /,
        *,
        language: str | None = None,
        prompt: str | None = None,
        temperature: float | None = None,
    ) -> Transcription:
        """Hear ``audio``."""
        self.calls.append(["transcribe", audio.decode(), language, prompt, temperature])
        if audio == b"refuse":
            raise ValidationException(message="cannot decode", details={"backend": "x"})
        return Transcription(
            text="Olá",
            language="pt",
            language_probability=0.5,
            duration=1,
            segments=[TranscriptionSegment(start=0, end=1, text="Olá")],
            words=[TranscriptionWord(word="Olá", start=0, end=1)],
        )

    async def synthesize(self, text: str, /, *, language: str | None = None, speaker: str | None = None) -> bytes:
        """Say ``text``."""
        self.calls.append(["synthesize", text, language, speaker])
        if text == "não":
            raise ValidationException(message="no such voice")
        return f"RIFF {text}".encode()


async def _router() -> dict[str, Any]:
    """Drive the speech routes of ``make_genai_router``.

    Returns:
        dict[str, Any]: The limits, the requests, the answers and the calls.
    """
    speech = Speech()
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_genai_router(speech_to_text=speech, text_to_speech=speech, limits=GenAIRequestLimits(**ROUTER_LIMITS))
    )
    answers: list[dict[str, Any]] = []
    transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        for path, kind, body in ROUTER_REQUESTS:
            before = len(speech.calls)
            response = await client.post(path, headers={"content-type": kind}, content=body.encode())
            answers.append(
                {
                    "status": response.status_code,
                    "content_type": response.headers["content-type"],
                    "body": response.text,
                    "calls": speech.calls[before:],
                }
            )
    defaults = GenAIRequestLimits().model_dump()
    return {
        "limits": ROUTER_LIMITS,
        "default_limits": {name: defaults[name] for name in ROUTER_LIMITS},
        "requests": ROUTER_REQUESTS,
        "answers": answers,
    }


def _transport(replies: list[dict[str, Any]], sent: list[Any]) -> httpx.MockTransport:
    """Answer ``replies`` in order and keep the requests.

    Args:
        replies (list[dict[str, Any]]): The scripted replies.
        sent (list[Any]): Where the requests go.

    Returns:
        httpx.MockTransport: The transport.
    """
    left = iter(replies)

    def answer(request: httpx.Request) -> httpx.Response:
        """Answer one request.

        Args:
            request (httpx.Request): The request.

        Returns:
            httpx.Response: The scripted reply.
        """
        headers = {name: request.headers[name] for name in SENT_HEADERS if name in request.headers}
        body = request.content.decode()
        kind, _, boundary = headers.get("content-type", "").partition("boundary=")
        if boundary:
            headers["content-type"] = f"{kind}boundary=BOUNDARY"
            body = body.replace(boundary, "BOUNDARY")
        sent.append([request.method, request.url.path, headers, body])
        reply = next(left)
        return httpx.Response(reply["status"], content=reply["body"].encode())

    return httpx.MockTransport(answer)


def _failure(error: Exception) -> dict[str, Any]:
    """Render what a call raised.

    Args:
        error (Exception): The exception.

    Returns:
        dict[str, Any]: Its fields.
    """
    if isinstance(error, AppException):
        return {
            "refused": {
                "status": error.status_code, "code": error.code, "message": error.message, "details": error.details,
            },
        }
    if isinstance(error, HostedAPIError):
        return {"hosted": {"status": error.status_code, "detail": error.detail, "message": str(error)}}
    if isinstance(error, OllamaError):
        return {"ollama": str(error)}
    return {"error": str(error)}


async def _answer(result: Any) -> Any:
    """Render what a call answered.

    Args:
        result (Any): A coroutine or an async iterator.

    Returns:
        Any: The JSON of it.
    """
    if isinstance(result, AsyncIterator):
        return (b"".join([piece async for piece in result])).decode()
    value = await result
    if isinstance(value, bytes):
        return value.decode()
    return value.model_dump(mode="json") if hasattr(value, "model_dump") else value


async def _run(build: Callable[..., Any], case: dict[str, Any]) -> dict[str, Any]:
    """Run one call.

    Args:
        build (Callable[..., Any]): Builds the backend from its transport.
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case with the requests and the outcome.
    """
    sent: list[Any] = []
    policy = RetryPolicy(backoff_initial_seconds=0.0, retry_on_read_timeout=False, **case.get("retry", {}))
    backend = build(
        base_url=f"{SERVER}/", transport=_transport(case.get("replies", []), sent), retry_policy=policy,
        **case.get("options", {}),
    )
    kwargs = dict(case.get("kwargs", {}))
    if "clip" in case:
        kwargs["speaker_wav"] = case["clip"].encode()
    with tempfile.TemporaryDirectory() as folder:
        audio: bytes | Path = AUDIO.encode()
        if "filename" in case:
            audio = Path(folder) / case["filename"]
            audio.write_bytes(AUDIO.encode())
        arguments = {"transcribe": [audio], "voices": []}.get(case["call"], [case.get("text")])
        try:
            outcome = {"result": await _answer(getattr(backend, case["call"])(*arguments, **kwargs))}
        except Exception as error:
            outcome = {"failure": _failure(error)}
    return {**case, "sent": sent, **outcome}


async def _respond(case: dict[str, Any]) -> dict[str, Any]:
    """Serve one text with ``speech_response``.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case with the media type and the body, or the
        failure.
    """
    backend = ollama_speech.OllamaSpeech("m", base_url=SERVER, transport=_transport(case["replies"], []))
    try:
        response = await backend.speech_response("a", **case.get("kwargs", {}))
    except AppException as error:
        return {**case, "failure": _failure(error)}
    body = b"".join([bytes(piece) async for piece in response.body_iterator])
    return {**case, "content_type": response.headers["content-type"], "result": body.decode()}


def _chunk(name: bytes, size: int, data: bytes = b"") -> bytes:
    """Build a RIFF chunk.

    Args:
        name (bytes): Its four letters.
        size (int): The size it declares.
        data (bytes): What it holds.

    Returns:
        bytes: The chunk.
    """
    return name + struct.pack("<I", size) + data


def _wavs() -> list[dict[str, Any]]:
    """Fix the sizes of files good and bad.

    Returns:
        list[dict[str, Any]]: The bytes before and after.
    """
    unknown = 0xFFFFFFFF
    fmt = _chunk(b"fmt ", 16, struct.pack("<HHIIHH", 1, 1, 24000, 48000, 2, 16))
    files = [
        _chunk(b"RIFF", unknown, b"WAVE" + fmt + _chunk(b"data", unknown, b"\x01\x02\x03\x04")),
        _chunk(b"RIFF", unknown, b"WAVE" + _chunk(b"LIST", 3, b"abc\x00") + _chunk(b"data", unknown, b"\x01\x02")),
        _chunk(b"RIFF", 40, b"WAVE" + fmt + _chunk(b"data", 4, b"\x01\x02\x03\x04")),
        _chunk(b"RIFF", unknown, b"WAVE" + fmt + _chunk(b"data", 9000, b"\x01\x02")),
        _chunk(b"RIFF", unknown, b"WAVE" + _chunk(b"junk", unknown) + _chunk(b"data", unknown, b"\x01")),
        _chunk(b"RIFF", unknown, b"WAVE" + _chunk(b"junk", unknown - 1) + _chunk(b"data", unknown, b"\x01")),
        _chunk(b"RIFF", unknown, b"WAVE" + _chunk(b"data", unknown)),
        _chunk(b"RIFF", unknown, b"WAVEdata\xff\xff\xff"),
        _chunk(b"RIFF", unknown, b"WAVE"),
        _chunk(b"RIFF", unknown, b"WAV"),
        _chunk(b"RIFF", unknown, b"AVI " + _chunk(b"data", unknown)),
        _chunk(b"RIFX", unknown, b"WAVE" + _chunk(b"data", unknown)),
        b"\x01\x02",
        b"",
    ]
    return [
        {"streamed": list(audio), "fixed": list(ollama_speech.fix_streamed_wav_sizes(audio))} for audio in files
    ]


def _aligned() -> list[dict[str, Any]]:
    """Cut streams in whole samples.

    Returns:
        list[dict[str, Any]]: The chunks, the pieces and what is left.
    """
    rows = []
    for chunks in (["abc", "d"], ["a", "", "b", "c"], ["ab", "cd"], ["a"], [""], ["abc", "def", "g"]):
        aligner = PCMAligner()
        pieces = [aligner.feed(chunk.encode()).decode() for chunk in chunks]
        rows.append({"chunks": chunks, "pieces": pieces, "pending": aligner.pending.decode()})
    return rows


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """

    def openai(**options: Any) -> openai_compat_speech.OpenAICompatSpeech:
        """Build the hosted backend.

        Args:
            **options (Any): Its options.

        Returns:
            openai_compat_speech.OpenAICompatSpeech: The backend.
        """
        return openai_compat_speech.OpenAICompatSpeech("whisper-x", api_key=KEY, **options)

    def ollama(**options: Any) -> ollama_speech.OllamaSpeech:
        """Build the daemon's backend.

        Args:
            **options (Any): Its options.

        Returns:
            ollama_speech.OllamaSpeech: The backend.
        """
        return ollama_speech.OllamaSpeech("m", **options)

    return {
        "audio": AUDIO,
        "constants": {
            "DEFAULT_SPEECH_MODEL": openai_compat_speech.DEFAULT_SPEECH_MODEL,
            "SPEECH_RESPONSE_FORMAT": openai_compat_speech.SPEECH_RESPONSE_FORMAT,
            "STREAM_FORMAT": openai_compat_speech.STREAM_FORMAT,
            "STREAM_RESPONSE_FORMAT": openai_compat_speech.STREAM_RESPONSE_FORMAT,
            "TRANSCRIPTION_RESPONSE_FORMAT": openai_compat_speech.TRANSCRIPTION_RESPONSE_FORMAT,
            "PCM_MEDIA_TYPE": ollama_speech.PCM_MEDIA_TYPE,
            "STREAMED_WAV_SIZE": ollama_speech.STREAMED_WAV_SIZE,
        },
        "languages": [[member.value, whisper_language(member)] for member in LanguageEnum],
        "openai": [await _run(openai, case) for case in OPENAI_CALLS],
        "ollama": [await _run(ollama, case) for case in OLLAMA_CALLS],
        "responses": [await _respond(case) for case in RESPONSES],
        "router": await _router(),
        "wavs": _wavs(),
        "aligned": _aligned(),
    }


def record_genai_speech() -> dict[str, Any]:
    """Record the speech backends.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
