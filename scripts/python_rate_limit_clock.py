"""The fake monotonic clock shared by the rate limit and throttle fixtures."""

START: float = 1000.0
"""The fake clock's first reading."""


class FakeClock:
    """A clock that only moves when told to."""

    def __init__(self) -> None:
        """Start at :data:`START`."""
        self.now: float = START

    def __call__(self) -> float:
        """The current reading."""
        return self.now
