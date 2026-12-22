"""The port of the scenarios where nothing answers."""

import functools
import socket


@functools.cache
def _held() -> socket.socket:
    """Bind a free loopback port and never listen on it.

    Returns:
        socket.socket: The socket, kept until the recorder ends.
    """
    held = socket.socket()
    held.bind(("127.0.0.1", 0))
    return held


def closed_port() -> int:
    """A loopback port that refuses every connection while this process runs.

    A port bound, read and released is not closed: the system gives it to the
    next process that asks, whose server then answers the scenario and records
    its requests. A fixed one such as ``1`` is not refused everywhere: WSL
    with mirrored networking sends it to Windows, where it times out.

    Returns:
        int: The port.
    """
    return int(_held().getsockname()[1])
