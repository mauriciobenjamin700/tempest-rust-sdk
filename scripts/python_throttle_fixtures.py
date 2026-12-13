"""Record ``AttemptThrottle`` and ``login_throttle_key`` for the Rust tests.

The ``throttle`` section of ``rate_limit.json``, split out of
``scripts/python_rate_limit_fixtures.py`` to keep both files under 1000
lines. The throttle backend takes the fake clock as argument.
"""

import asyncio
from typing import Any

from python_rate_limit_clock import FakeClock
from tempest_fastapi_sdk.exceptions import TooManyRequestsException
from tempest_fastapi_sdk.utils import AttemptThrottle, InMemoryThrottleBackend, login_throttle_key


class FailingBackend:
    """A throttle backend whose every verb fails."""

    async def incr(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def decr(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def expire(self, name: str, seconds: int, /) -> None:
        """Fail."""
        raise ConnectionError("down")

    async def ttl(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def get(self, name: str, /) -> None:
        """Fail."""
        raise ConnectionError("down")

    async def delete(self, name: str, /) -> None:
        """Fail."""
        raise ConnectionError("down")


class NoDecrBackend(InMemoryThrottleBackend):
    """An in-memory backend without ``decr``, like a minimal custom backend."""

    def __getattribute__(self, name: str) -> Any:
        """Hide ``decr``."""
        if name == "decr":
            raise AttributeError(name)
        return super().__getattribute__(name)


class SlowDownException(TooManyRequestsException):
    """A throttle refusal with its own code and message."""

    message: str = "slow down"
    code: str = "SLOW_DOWN"


THROTTLES: dict[str, dict[str, Any]] = {
    "login": {"backend": "memory", "max_attempts": 3, "window_seconds": 60},
    "otp": {"backend": "memory", "max_attempts": 1, "window_seconds": 5, "namespace": "otp"},
    "no decr": {"backend": "no_decr", "max_attempts": 2, "window_seconds": 60},
    "down": {"backend": "failing", "max_attempts": 1, "window_seconds": 60},
    "down, fail closed": {"backend": "failing", "max_attempts": 1, "window_seconds": 60, "fail_open": False},
}
"""Every throttle of the throttle scenario; ``backend`` names its backend."""

THROTTLE_STEPS: list[dict[str, Any]] = [
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"advance": 10.0},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k", "message": "Tente mais tarde"},
    {"throttle": "login", "op": "reserve", "key": "k"},
    {"throttle": "login", "op": "reserve", "key": "k", "exception": "slow_down"},
    {"throttle": "login", "op": "status", "key": "k"},
    {"advance": 0.5},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "reset", "key": "k"},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "status", "key": "j"},
    {"throttle": "login", "op": "peek", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "status", "key": "j"},
    {"throttle": "login", "op": "peek", "key": "j"},
    {"throttle": "otp", "op": "peek", "key": "j"},
    {"throttle": "login", "op": "release", "key": "absent"},
    {"throttle": "login", "op": "status", "key": "absent"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"advance": 59.75},
    {"throttle": "login", "op": "status", "key": "w"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"advance": 0.25},
    {"throttle": "login", "op": "status", "key": "w"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"advance": 5.0},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "no decr", "op": "reserve", "key": "n"},
    {"throttle": "no decr", "op": "release", "key": "n"},
    {"throttle": "no decr", "op": "status", "key": "n"},
    {"throttle": "down", "op": "status", "key": "d"},
    {"throttle": "down", "op": "hit", "key": "d"},
    {"throttle": "down", "op": "reserve", "key": "d"},
    {"throttle": "down", "op": "raise_if_blocked", "key": "d"},
    {"throttle": "down", "op": "reset", "key": "d"},
    {"throttle": "down", "op": "release", "key": "d"},
    {"throttle": "down, fail closed", "op": "status", "key": "d"},
    {"throttle": "down, fail closed", "op": "hit", "key": "d"},
    {"throttle": "down, fail closed", "op": "reserve", "key": "d"},
    {"throttle": "down, fail closed", "op": "reset", "key": "d"},
    {"throttle": "down, fail closed", "op": "release", "key": "d"},
]
"""Throttle operations in order, on one clock shared by every throttle."""

BACKEND_STEPS: list[dict[str, Any]] = [
    {"op": "ttl", "name": "a"},
    {"op": "get", "name": "a"},
    {"op": "incr", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"op": "expire", "name": "a", "seconds": 2},
    {"op": "ttl", "name": "a"},
    {"op": "get", "name": "a"},
    {"advance": 1.5},
    {"op": "ttl", "name": "a"},
    {"op": "incr", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"advance": 0.5},
    {"op": "get", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"op": "expire", "name": "a", "seconds": 9},
    {"op": "ttl", "name": "a"},
    {"op": "decr", "name": "b"},
    {"op": "get", "name": "b"},
    {"op": "ttl", "name": "b"},
    {"op": "decr", "name": "b"},
    {"op": "delete", "name": "b"},
    {"op": "get", "name": "b"},
    {"op": "delete", "name": "never"},
]
"""Raw ``InMemoryThrottleBackend`` verbs, in order, on one clock."""

LOGIN_IDENTIFIERS: list[str] = ["root@example.com", "  Root@Example.COM\n", "", "ÁNA@EXAMPLE.COM", "user\x1c"]
"""Identifiers fed to ``login_throttle_key``."""


def status_dict(status: Any) -> dict[str, Any]:
    """A ``ThrottleStatus`` as a dictionary.

    Args:
        status (Any): The status.

    Returns:
        dict[str, Any]: Its three fields.
    """
    return {
        "attempts": status.attempts,
        "blocked": status.blocked,
        "retry_after_seconds": status.retry_after_seconds,
    }


def build_throttle(options: dict[str, Any], clock: FakeClock) -> AttemptThrottle:
    """An ``AttemptThrottle`` from its description.

    Args:
        options (dict[str, Any]): ``backend`` plus the throttle arguments.
        clock (FakeClock): The clock of the in-memory backends.

    Returns:
        AttemptThrottle: The throttle.
    """
    backend: Any
    if options["backend"] == "memory":
        backend = InMemoryThrottleBackend(clock=clock)
    elif options["backend"] == "no_decr":
        backend = NoDecrBackend(clock=clock)
    else:
        backend = FailingBackend()
    arguments: dict[str, Any] = {key: value for key, value in options.items() if key != "backend"}
    return AttemptThrottle(backend, **arguments)


async def run_throttle_step(throttle: AttemptThrottle, step: dict[str, Any]) -> dict[str, Any]:
    """Run one throttle operation and describe its outcome.

    Args:
        throttle (AttemptThrottle): The throttle.
        step (dict[str, Any]): ``op``, ``key`` and the operation's options.

    Returns:
        dict[str, Any]: ``status``, ``none``, ``refused`` (with the
        exception's fields) or ``backend_error``; ``peek`` reads the
        backend's raw value and TTL under the namespaced key.
    """
    op: str = step["op"]
    if op == "peek":
        name: str = f"{throttle._namespace}:{step['key']}"
        return {"raw": await throttle._backend.get(name), "ttl": await throttle._backend.ttl(name)}
    try:
        if op in ("reserve", "raise_if_blocked"):
            exception: type[TooManyRequestsException] = (
                SlowDownException if step.get("exception") == "slow_down" else TooManyRequestsException
            )
            method = throttle.reserve if op == "reserve" else throttle.raise_if_blocked
            return {"status": status_dict(await method(step["key"], message=step.get("message"), exception=exception))}
        if op in ("status", "hit"):
            return {"status": status_dict(await getattr(throttle, op)(step["key"]))}
        await getattr(throttle, op)(step["key"])
        return {"none": True}
    except TooManyRequestsException as error:
        return {
            "refused": {
                "status_code": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
                "headers": error.headers,
            }
        }
    except ConnectionError:
        return {"backend_error": True}


async def run_backend_steps(clock: FakeClock) -> list[dict[str, Any]]:
    """Run :data:`BACKEND_STEPS` on one backend.

    Args:
        clock (FakeClock): The backend's clock.

    Returns:
        list[dict[str, Any]]: What each verb answered.
    """
    backend: InMemoryThrottleBackend = InMemoryThrottleBackend(clock=clock)
    answers: list[dict[str, Any]] = []
    for step in BACKEND_STEPS:
        if "advance" in step:
            clock.now += step["advance"]
            continue
        if step["op"] == "expire":
            result: Any = await backend.expire(step["name"], step["seconds"])
        else:
            result = await getattr(backend, step["op"])(step["name"])
        answers.append({"result": result})
    return answers


def record_throttle() -> dict[str, Any]:
    """Run the throttle and backend scenarios and hash the login keys.

    Returns:
        dict[str, Any]: The scenarios with their outcomes.
    """
    clock: FakeClock = FakeClock()
    throttles: dict[str, AttemptThrottle] = {name: build_throttle(options, clock) for name, options in THROTTLES.items()}

    async def run() -> list[dict[str, Any]]:
        """Run every throttle step in order."""
        outcomes: list[dict[str, Any]] = []
        for step in THROTTLE_STEPS:
            if "advance" in step:
                clock.now += step["advance"]
                continue
            outcomes.append(await run_throttle_step(throttles[step["throttle"]], step))
        return outcomes

    outcomes: list[dict[str, Any]] = asyncio.run(run())
    backend_answers: list[dict[str, Any]] = asyncio.run(run_backend_steps(FakeClock()))
    return {
        "throttles": THROTTLES,
        "steps": THROTTLE_STEPS,
        "outcomes": outcomes,
        "backend_steps": BACKEND_STEPS,
        "backend_answers": backend_answers,
        "login_keys": [{"identifier": item, "expected": login_throttle_key(item)} for item in LOGIN_IDENTIFIERS],
    }
