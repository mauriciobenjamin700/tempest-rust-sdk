"""What the recorders of the testing fakes share: the driver of the steps.

Used by ``scripts/python_testing_fakes_fixtures.py`` and
``scripts/python_testing_fakes_geo_fixtures.py``.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import Any

import httpx

from tempest_fastapi_sdk.exceptions import ApifyRequestException, LinkedInUnauthorizedException

Operation = Callable[..., Awaitable[Any]]
Step = tuple[str, list[Any]]


def plain(value: Any) -> Any:
    """Turn a result into JSON.

    Args:
        value (Any): A model, a container of models, or a plain value.

    Returns:
        Any: The JSON value.
    """
    if hasattr(value, "model_dump"):
        return value.model_dump(mode="json")
    if isinstance(value, bytes):
        return value.decode()
    if isinstance(value, dict):
        return {key: plain(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(item) for item in value]
    return value


def failure(error: Exception) -> dict[str, Any]:
    """Name an exception so that both SDKs spell it the same way.

    Args:
        error (Exception): What the call raised.

    Returns:
        dict[str, Any]: One key saying the kind, with its detail.
    """
    if isinstance(error, httpx.HTTPStatusError):
        return {"status": error.response.status_code}
    if isinstance(error, httpx.ReadTimeout):
        return {"read_timeout": True}
    if isinstance(error, httpx.ConnectError):
        return {"connect": True}
    if isinstance(error, LinkedInUnauthorizedException):
        return {"status": 401}
    if isinstance(error, FileNotFoundError):
        return {"missing": str(error).removeprefix("NoSuchKey: ")}
    if isinstance(error, PermissionError):
        return {"denied": str(error)}
    if isinstance(error, ValueError):
        return {"invalid": str(error)}
    if isinstance(error, ApifyRequestException):
        return {"failed": error.message}
    return {"failed": str(error)}


def http_failure(kind: str) -> Exception:
    """Build what a test queues to make an HTTP call fail.

    Args:
        kind (str): ``read_timeout``, ``connect`` or a status.

    Returns:
        Exception: The ``httpx`` exception.
    """
    if kind == "read_timeout":
        return httpx.ReadTimeout("slow")
    if kind == "connect":
        return httpx.ConnectError("down")
    request = httpx.Request("GET", "http://fake")
    response = httpx.Response(int(kind), request=request)
    return httpx.HTTPStatusError("refused", request=request, response=response)


async def drive(operations: dict[str, Operation], steps: list[Step]) -> list[dict[str, Any]]:
    """Run ``steps`` and record what each one answered.

    Args:
        operations (dict[str, Operation]): What each ``op`` does.
        steps (list[Step]): The steps, in order.

    Returns:
        list[dict[str, Any]]: The steps with their results.
    """
    recorded: list[dict[str, Any]] = []
    for op, args in steps:
        try:
            result: dict[str, Any] = {"ok": plain(await operations[op](*args))}
        except Exception as error:
            result = {"error": failure(error)}
        recorded.append({"op": op, "args": args, "result": result})
    return recorded
