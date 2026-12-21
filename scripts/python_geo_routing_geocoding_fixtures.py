"""Record Python OSRM routing, Nominatim geocoding, geocode cache and BR helpers.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_routing_geocoding.json``.
Needs ``TEMPEST_TEST_REDIS_URL`` pointing at the disposable frozen-clock Redis
for the ``RedisGeocodeCacheStore`` scenario (``scripts/with_redis.sh``).
"""

from __future__ import annotations

import asyncio
import json
from collections.abc import Callable
from typing import Any
from unittest.mock import patch

import httpx

from python_cache_fixtures import dump as redis_dump
from python_cache_fixtures import flush as redis_flush
from python_cache_fixtures import redis_url
from tempest_fastapi_sdk.cache import AsyncRedisManager
from tempest_fastapi_sdk.geo import (
    DEFAULT_GEOCODE_CACHE_KEY_PREFIX,
    DEFAULT_GEOCODE_CACHE_PRECISION,
    DEFAULT_GEOCODE_CACHE_TTL_SECONDS,
    DEFAULT_MODE_PROFILES,
    DEFAULT_NOMINATIM_BASE_URL,
    DEFAULT_OSRM_BASE_URL,
    DEFAULT_OSRM_MAX_POINTS,
    BoundingBox,
    CachedGeocodingBackend,
    Coordinate,
    GeocodeAddress,
    GeocodeResult,
    InMemoryGeocodeCacheStore,
    NominatimBackend,
    OSRMBackend,
    RedisGeocodeCacheStore,
    TravelModeEnum,
    cep_to_coordinate,
    resolve_br_coordinate,
)

SP: tuple[float, float] = (-23.5505, -46.6333)
RIO: tuple[float, float] = (-22.9068, -43.1729)
CAMPINAS: tuple[float, float] = (-22.9056, -47.0608)
INT_PT: tuple[float, float] = (-23.0, -46.0)
POLYLINE_SAMPLE: str = "_p~iF~ps|U_ulLnnqC"


def _coord(pair: tuple[float, float]) -> Coordinate:
    """Build a ``Coordinate`` from a ``(lat, lon)`` pair.

    Args:
        pair (tuple[float, float]): Latitude and longitude.

    Returns:
        Coordinate: The coordinate.
    """
    return Coordinate(latitude=pair[0], longitude=pair[1])


def _mode(name: str) -> TravelModeEnum:
    """Parse a travel mode string into ``TravelModeEnum``.

    Args:
        name (str): Mode value string.

    Returns:
        TravelModeEnum: The enum member.
    """
    return TravelModeEnum(name)


def _dump_model(model: Any) -> Any:
    """Dump a Pydantic model to plain JSON-compatible data.

    Args:
        model (Any): A Pydantic ``BaseModel`` or ``None``.

    Returns:
        Any: Parsed JSON value, or ``None``.
    """
    return None if model is None else json.loads(model.model_dump_json())


def _ok_reply(payload: Any) -> list[dict[str, Any]]:
    """Wrap a JSON-serializable payload as a single HTTP 200 reply.

    Args:
        payload (Any): JSON body object or list.

    Returns:
        list[dict[str, Any]]: One-element reply list.
    """
    return [{"status": 200, "body": json.dumps(payload)}]


def _make_mock_client(
    replies: list[dict[str, Any]],
    recorded: list[dict[str, Any]],
) -> httpx.AsyncClient:
    """Build an ``httpx.AsyncClient`` backed by a scripted ``MockTransport``.

    Args:
        replies (list[dict[str, Any]]): Ordered scripted HTTP replies.
        recorded (list[dict[str, Any]]): List where each request is appended.

    Returns:
        httpx.AsyncClient: The mock client.
    """
    queue: list[dict[str, Any]] = list(replies)

    def handler(request: httpx.Request) -> httpx.Response:
        """Record ``request`` and return the next scripted response.

        Args:
            request (httpx.Request): Outgoing request.

        Returns:
            httpx.Response: Scripted response.
        """
        target: str = request.url.path
        if request.url.query:
            target = f"{target}?{request.url.query.decode('ascii')}"
        headers: dict[str, str] = {
            name: request.headers[name]
            for name in ("user-agent", "accept-language")
            if name in request.headers
        }
        recorded.append({"method": request.method, "target": target, "headers": headers})
        step: dict[str, Any] = queue.pop(0) if queue else {"status": 200, "body": "{}"}
        return httpx.Response(
            status_code=int(step["status"]),
            content=step.get("body", "").encode("utf-8"),
            headers={"content-type": step.get("content_type", "application/json")},
            request=request,
        )

    return httpx.AsyncClient(transport=httpx.MockTransport(handler))


async def _run_osrm_case(spec: dict[str, Any]) -> dict[str, Any]:
    """Execute one OSRM scenario against a mock transport.

    Args:
        spec (dict[str, Any]): Case specification.

    Returns:
        dict[str, Any]: Recorded requests and result or error.
    """
    recorded: list[dict[str, Any]] = []
    client: httpx.AsyncClient = _make_mock_client(spec.get("replies", []), recorded)
    try:
        opts: dict[str, Any] = spec.get("options", {})
        kwargs: dict[str, Any] = {"base_url": opts.get("base_url", "http://osrm.local")}
        if "max_points" in opts:
            kwargs["max_points"] = opts["max_points"]
        if "mode_profiles" in opts:
            kwargs["mode_profiles"] = {_mode(k): v for k, v in opts["mode_profiles"].items()}
        if "mode_duration_factors" in opts:
            kwargs["mode_duration_factors"] = {
                _mode(k): float(v) for k, v in opts["mode_duration_factors"].items()
            }
        backend: OSRMBackend = OSRMBackend(http_client=client, **kwargs)
        call: str = spec["call"]
        if call == "route":
            result = await backend.route(
                _coord(tuple(spec["origin"])),
                _coord(tuple(spec["destination"])),
                mode=_mode(spec.get("mode", "car")),
                with_geometry=bool(spec.get("with_geometry", False)),
            )
        elif call == "route_through":
            result = await backend.route_through(
                [_coord(tuple(p)) for p in spec["points"]],
                mode=_mode(spec.get("mode", "car")),
                with_geometry=bool(spec.get("with_geometry", False)),
            )
        else:
            destinations = (
                [_coord(tuple(p)) for p in spec["destinations"]]
                if spec.get("destinations") is not None
                else None
            )
            result = await backend.matrix(
                [_coord(tuple(p)) for p in spec["sources"]],
                destinations=destinations,
                mode=_mode(spec.get("mode", "car")),
            )
        return {**spec, "requests": recorded, "ok": _dump_model(result)}
    except ValueError as error:
        return {**spec, "requests": recorded, "error_kind": "ValueError", "error": str(error)}
    except RuntimeError as error:
        return {**spec, "requests": recorded, "error_kind": "RuntimeError", "error": str(error)}
    finally:
        await client.aclose()


async def record_osrm() -> dict[str, Any]:
    """Record every OSRM config, route, route_through and matrix case.

    Returns:
        dict[str, Any]: The OSRM fixture section.
    """
    config_errors: list[dict[str, Any]] = []
    async with httpx.AsyncClient() as dummy:
        for max_points in (0, 1):
            try:
                OSRMBackend(http_client=dummy, max_points=max_points)
            except ValueError as error:
                config_errors.append({"max_points": max_points, "error": str(error)})
        trimmed_url: str = OSRMBackend(
            http_client=dummy, base_url="https://osrm.example.test///"
        ).base_url

    specs: list[dict[str, Any]] = [
        {
            "name": "route_car_basic", "call": "route",
            "origin": list(INT_PT), "destination": list(RIO),
            "mode": "car", "with_geometry": False,
            "replies": _ok_reply({"code": "Ok", "routes": [{"distance": 430500.0, "duration": 18000.0}]}),
        },
        {
            "name": "route_bus_default_factor", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "mode": "bus", "with_geometry": False,
            "replies": _ok_reply({"code": "Ok", "routes": [{"distance": 12400, "duration": 900}]}),
        },
        {
            "name": "route_custom_profile_and_factor", "call": "route",
            "options": {"mode_profiles": {"bicycle": "bike"}, "mode_duration_factors": {"bicycle": 2.5}},
            "origin": list(SP), "destination": list(CAMPINAS),
            "mode": "bicycle", "with_geometry": True,
            "replies": _ok_reply({
                "code": "Ok",
                "routes": [{"distance": 95000, "duration": 3600, "geometry": POLYLINE_SAMPLE}],
            }),
        },
        {
            "name": "route_with_geometry_missing_in_payload", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "mode": "car", "with_geometry": True,
            "replies": _ok_reply({"code": "Ok", "routes": [{"distance": 5000, "duration": 600}]}),
        },
        {
            "name": "route_invalid_polyline", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "mode": "car", "with_geometry": True,
            "replies": _ok_reply({
                "code": "Ok",
                "routes": [{"distance": 5000, "duration": 600, "geometry": "_p~iF"}],
            }),
        },
        {
            "name": "route_no_route_code", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "replies": _ok_reply({"code": "NoRoute", "routes": []}),
        },
        {
            "name": "route_empty_routes", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "replies": _ok_reply({"code": "Ok", "routes": []}),
        },
        {
            "name": "route_http_500", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "replies": [{"status": 500, "body": "server error"}],
        },
        {
            "name": "route_invalid_json", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "replies": [{"status": 200, "body": "not json"}],
        },
        {
            "name": "route_missing_duration", "call": "route",
            "origin": list(SP), "destination": list(RIO),
            "replies": _ok_reply({"code": "Ok", "routes": [{"distance": 100}]}),
        },
        {
            "name": "route_through_three_points", "call": "route_through",
            "points": [list(CAMPINAS), list(SP), list(RIO)],
            "mode": "motorcycle", "with_geometry": True,
            "replies": _ok_reply({
                "code": "Ok",
                "routes": [{
                    "distance": 525500.0,
                    "duration": 21600.0,
                    "geometry": POLYLINE_SAMPLE,
                    "legs": [
                        {"distance": 95000.0, "duration": 3600.0},
                        {"distance": 430500.0, "duration": 18000.0},
                    ],
                }],
            }),
        },
        {"name": "route_through_too_few_points", "call": "route_through", "points": [list(SP)]},
        {
            "name": "route_through_too_many_points", "call": "route_through",
            "options": {"max_points": 3},
            "points": [list(SP), list(CAMPINAS), list(RIO), list(INT_PT)],
        },
        {
            "name": "route_through_wrong_leg_count", "call": "route_through",
            "points": [list(CAMPINAS), list(SP), list(RIO)],
            "replies": _ok_reply({
                "code": "Ok",
                "routes": [{"distance": 1000, "duration": 60, "legs": [{"distance": 1000, "duration": 60}]}],
            }),
        },
        {
            "name": "route_through_missing_leg_distance", "call": "route_through",
            "points": [list(SP), list(RIO)],
            "replies": _ok_reply({
                "code": "Ok",
                "routes": [{"distance": 1000, "duration": 60, "legs": [{"duration": 60}]}],
            }),
        },
        {
            "name": "matrix_rectangular", "call": "matrix",
            "sources": [list(SP), list(CAMPINAS)],
            "destinations": [list(RIO), list(INT_PT), list(SP)],
            "mode": "bus",
            "replies": _ok_reply({
                "code": "Ok",
                "distances": [[430000, 1000, 0], [500000, 95000, 94000]],
                "durations": [[18000, 120, 0], [21000, 3600, 3500]],
            }),
        },
        {
            "name": "matrix_square_default_destinations", "call": "matrix",
            "sources": [list(SP), list(RIO)], "destinations": None, "mode": "car",
            "replies": _ok_reply({
                "code": "Ok",
                "distances": [[0, 430000], [431000, 0]],
                "durations": [[0, 18000], [18100, 0]],
            }),
        },
        {"name": "matrix_empty_sources", "call": "matrix", "sources": [], "destinations": None},
        {
            "name": "matrix_non_ok", "call": "matrix",
            "sources": [list(SP)], "destinations": None,
            "replies": _ok_reply({"code": "InvalidTable"}),
        },
        {
            "name": "matrix_http_502", "call": "matrix",
            "sources": [list(SP)], "destinations": None,
            "replies": [{"status": 502, "body": "bad gateway"}],
        },
    ]

    return {
        "config_errors": config_errors,
        "trimmed_base_url": trimmed_url,
        "cases": [await _run_osrm_case(spec) for spec in specs],
    }


async def _run_nominatim_case(spec: dict[str, Any]) -> dict[str, Any]:
    """Execute one Nominatim scenario against a mock transport.

    Args:
        spec (dict[str, Any]): Case specification.

    Returns:
        dict[str, Any]: Recorded requests, attributes, and result or error.
    """
    recorded: list[dict[str, Any]] = []
    client: httpx.AsyncClient = _make_mock_client(spec.get("replies", []), recorded)
    try:
        opts: dict[str, Any] = spec.get("options", {})
        kwargs: dict[str, Any] = {"base_url": opts.get("base_url", "http://nominatim.local")}
        for key in ("user_agent", "language", "country_codes", "feature_type"):
            if key in opts:
                kwargs[key] = opts[key]
        backend: NominatimBackend = NominatimBackend(http_client=client, **kwargs)
        if spec["call"] == "geocode":
            call_kwargs: dict[str, Any] = {
                k: spec[k] for k in ("country_codes", "feature_type") if k in spec
            }
            result = await backend.geocode(spec["query"], **call_kwargs)
        else:
            result = await backend.reverse(_coord(tuple(spec["coordinate"])))
        return {
            **spec,
            "backend_attrs": {
                "base_url": backend.base_url,
                "country_codes": backend.country_codes,
                "feature_type": backend.feature_type,
            },
            "requests": recorded,
            "ok": _dump_model(result),
        }
    except RuntimeError as error:
        return {**spec, "requests": recorded, "error_kind": "RuntimeError", "error": str(error)}
    finally:
        await client.aclose()


async def record_nominatim() -> dict[str, Any]:
    """Record every Nominatim geocode, reverse, address and bbox case.

    Returns:
        dict[str, Any]: The Nominatim fixture section.
    """
    full_entry: dict[str, Any] = {
        "lat": "-23.55052", "lon": "-46.633308",
        "display_name": "  São Paulo, Região Sudeste, Brasil  ",
        "type": "city", "addresstype": "municipality",
        "address": {
            "city": " São Paulo ", "town": "IgnoredTown", "state": "São Paulo",
            "ISO3166-2-lvl4": "BR-SP", "country": "Brasil", "country_code": "br",
            "postcode": "01000-000",
        },
        "boundingbox": ["-24.0082", "-23.3567", "-46.826", "-46.365"],
    }

    specs: list[dict[str, Any]] = [
        {
            "name": "geocode_default_full", "call": "geocode", "query": "São Paulo, Brasil",
            "replies": _ok_reply([full_entry]),
        },
        {
            "name": "geocode_custom_headers_and_filters", "call": "geocode",
            "options": {
                "base_url": "http://nominatim.local///", "user_agent": "my-app/2.0",
                "language": "pt-BR", "country_codes": ["BR", " AR "],
                "feature_type": " settlement ",
            },
            "query": "Teresina",
            "replies": _ok_reply([{
                "lat": "-5.0892", "lon": "-42.8019", "display_name": "São José da Tenda, PI",
                "type": "", "addresstype": "village",
                "address": {
                    "town": "Teresina", "village": "São José da Tenda", "hamlet": "Centro",
                    "state": "Piauí", "ISO3166-2-lvl4": "BR-PI",
                    "country": "Brasil", "country_code": "br",
                },
            }]),
        },
        {
            "name": "geocode_per_call_override", "call": "geocode",
            "options": {"user_agent": "my-app/2.0", "country_codes": ["BR"], "feature_type": "settlement"},
            "query": "Montevideo", "country_codes": ["UY, PY"], "feature_type": "city",
            "replies": _ok_reply([{
                "lat": "-34.9011", "lon": "-56.1645", "display_name": "Montevideo",
                "address": {"municipality": "Montevideo", "ISO3166-2-lvl4": "UY-", "country_code": "uy"},
            }]),
        },
        {
            "name": "geocode_disable_default_filters", "call": "geocode",
            "options": {"user_agent": "my-app/2.0", "country_codes": ["BR"], "feature_type": "settlement"},
            "query": "Lisboa", "country_codes": [], "feature_type": "   ",
            "replies": _ok_reply([{"lat": "38.7223", "lon": "-9.1393", "display_name": "Lisboa", "address": {}}]),
        },
        {
            "name": "geocode_empty_results", "call": "geocode",
            "options": {"user_agent": "my-app/2.0"}, "query": "Atlantis Nowhere",
            "replies": [{"status": 200, "body": "[]"}],
        },
        {
            "name": "geocode_http_429", "call": "geocode",
            "options": {"user_agent": "my-app/2.0"}, "query": "rate limited",
            "replies": [{"status": 429, "body": "too many requests"}],
        },
        {
            "name": "geocode_invalid_json", "call": "geocode",
            "options": {"user_agent": "my-app/2.0"}, "query": "bad json",
            "replies": [{"status": 200, "body": "<html>error</html>"}],
        },
        {
            "name": "reverse_full", "call": "reverse",
            "options": {"user_agent": "my-app/2.0", "language": "pt-BR"},
            "coordinate": list(INT_PT),
            "replies": _ok_reply(full_entry),
        },
        {
            "name": "reverse_unable_to_geocode", "call": "reverse",
            "options": {"user_agent": "my-app/2.0"}, "coordinate": [0.0, 0.0],
            "replies": _ok_reply({"error": "Unable to geocode"}),
        },
        {
            "name": "reverse_http_503", "call": "reverse",
            "options": {"user_agent": "my-app/2.0"}, "coordinate": list(SP),
            "replies": [{"status": 503, "body": "unavailable"}],
        },
    ]

    bad_bboxes: list[tuple[str, Any]] = [
        ("truncated", ["-24.0", "-23.0", "-46.0"]),
        ("non_numeric", ["abc", "-23.0", "-46.8", "-46.3"]),
        ("boolean", [True, 2, 3, 4]),
        ("nan", ["NaN", "1", "0", "1"]),
        ("inf", ["-inf", "1", "0", "1"]),
        ("inverted_lat", ["10", "-10", "0", "1"]),
        ("inverted_lon", ["0", "1", "10", "-10"]),
        ("out_of_range", ["-91", "10", "0", "1"]),
    ]
    for label, raw_bbox in bad_bboxes:
        specs.append({
            "name": f"bbox_malformed_{label}", "call": "geocode",
            "options": {"user_agent": "my-app/2.0"}, "query": label,
            "replies": _ok_reply([{
                "lat": "-23.55", "lon": "-46.63", "display_name": label, "boundingbox": raw_bbox,
            }]),
        })

    return {"cases": [await _run_nominatim_case(spec) for spec in specs]}


class _RecordingGeocoder:
    """Fake ``GeocodingBackend`` that records every call and returns scripted results."""

    def __init__(self, handler: Callable[[str, Any], GeocodeResult | None]) -> None:
        """Initialize with a dispatch callback.

        Args:
            handler (Callable[[str, Any], GeocodeResult | None]): Scripted callback.
        """
        self._handler: Callable[[str, Any], GeocodeResult | None] = handler
        self.calls: list[dict[str, Any]] = []

    async def geocode(self, query: str) -> GeocodeResult | None:
        """Record a forward geocode call.

        Args:
            query (str): Query text.

        Returns:
            GeocodeResult | None: Scripted answer.
        """
        self.calls.append({"op": "geocode", "query": query})
        return self._handler("geocode", query)

    async def reverse(self, coordinate: Coordinate) -> GeocodeResult | None:
        """Record a reverse geocode call.

        Args:
            coordinate (Coordinate): Point.

        Returns:
            GeocodeResult | None: Scripted answer.
        """
        self.calls.append({"op": "reverse", "latitude": coordinate.latitude, "longitude": coordinate.longitude})
        return self._handler("reverse", coordinate)


async def record_cache() -> dict[str, Any]:
    """Record cache key generation, in-memory TTL/failure behavior and Redis state.

    Returns:
        dict[str, Any]: The cache fixture section.
    """
    sample: GeocodeResult = GeocodeResult(
        coordinate=Coordinate(latitude=-23.5505, longitude=-46.6333),
        display_name="São Paulo, SP, Brasil",
        place_type="city",
        address=GeocodeAddress(
            city="São Paulo", state="São Paulo", state_code="SP",
            country="Brasil", country_code="BR", postcode="01000-000",
        ),
        bounding_box=BoundingBox(min_latitude=-24.0, max_latitude=-23.3, min_longitude=-46.8, max_longitude=-46.3),
    )

    dummy_backend: _RecordingGeocoder = _RecordingGeocoder(lambda _op, _arg: None)
    dummy_store: InMemoryGeocodeCacheStore = InMemoryGeocodeCacheStore()

    search_keys: list[dict[str, str]] = [
        {
            "prefix": prefix, "query": query,
            "key": CachedGeocodingBackend(
                backend=dummy_backend, store=dummy_store, key_prefix=prefix
            )._search_key(query),
        }
        for prefix, query in [
            ("geocoding", "Av. Paulista, 1000"),
            ("geocoding", "  av. paulista, 1000  "),
            ("geocoding", "  Straße  "),
            ("geocoding", "  İstanbul  "),
            ("geocoding", "SÃO PAULO"),
            ("geocoding", "\x1cSP\x1f"),
            ("custom", "Teresina, PI"),
        ]
    ]

    reverse_points: list[tuple[float, float]] = [
        (-23.5505, -46.6333), (-23.5504, -46.6334), (-0.0001, -0.0004),
        (0.0001, 0.0004), (2.675, 1.005), (1.125, 1.375), (-23.5, 0.0),
    ]
    reverse_keys: list[dict[str, Any]] = []
    for precision in (0, 2, 3, 4):
        wrapper: CachedGeocodingBackend = CachedGeocodingBackend(
            backend=dummy_backend, store=dummy_store, precision=precision, key_prefix="geocoding",
        )
        for lat, lon in reverse_points:
            rounded: Coordinate = wrapper._round(Coordinate(latitude=lat, longitude=lon))
            reverse_keys.append({
                "precision": precision, "input": [lat, lon],
                "rounded": [rounded.latitude, rounded.longitude],
                "key": wrapper._reverse_key(rounded),
            })

    now: list[float] = [100.0]
    memory_steps: list[dict[str, Any]] = []
    with patch("tempest_fastapi_sdk.geo.cache.time.monotonic", side_effect=lambda: now[0]):
        store: InMemoryGeocodeCacheStore = InMemoryGeocodeCacheStore()
        inner: _RecordingGeocoder = _RecordingGeocoder(lambda _op, arg: sample if arg != "nowhere" else None)
        cached: CachedGeocodingBackend = CachedGeocodingBackend(backend=inner, store=store, ttl_seconds=60)
        r1 = await cached.geocode("  São Paulo  ")
        r2 = await cached.geocode("SÃO PAULO")
        now[0] = 159.0
        r3 = await cached.geocode("são paulo")
        now[0] = 160.0
        r4 = await cached.geocode("são paulo")
        r5 = await cached.reverse(Coordinate(latitude=-23.55051, longitude=-46.63332))
        r6 = await cached.reverse(Coordinate(latitude=-23.55049, longitude=-46.63329))
        r7 = await cached.geocode("nowhere")
        r8 = await cached.geocode("nowhere")
        memory_steps.append({
            "name": "ttl_and_hits",
            "results": [_dump_model(r) for r in (r1, r2, r3, r4, r5, r6, r7, r8)],
            "backend_calls": list(inner.calls),
        })

        inner_misses: _RecordingGeocoder = _RecordingGeocoder(lambda _op, _arg: None)
        cached_misses: CachedGeocodingBackend = CachedGeocodingBackend(
            backend=inner_misses, store=InMemoryGeocodeCacheStore(), ttl_seconds=60, cache_misses=True,
        )
        m1 = await cached_misses.geocode("missing")
        m2 = await cached_misses.geocode("  MISSING  ")
        memory_steps.append({
            "name": "cache_misses_true",
            "results": [_dump_model(m1), _dump_model(m2)],
            "backend_calls": list(inner_misses.calls),
        })

        store_corrupt: InMemoryGeocodeCacheStore = InMemoryGeocodeCacheStore()
        inner_corrupt: _RecordingGeocoder = _RecordingGeocoder(lambda _op, _arg: sample)
        cached_corrupt: CachedGeocodingBackend = CachedGeocodingBackend(
            backend=inner_corrupt, store=store_corrupt, ttl_seconds=60,
        )
        await store_corrupt.set(cached_corrupt._search_key("corrupt"), "{not valid json", 60)
        c1 = await cached_corrupt.geocode("corrupt")
        c2 = await cached_corrupt.geocode("corrupt")
        memory_steps.append({
            "name": "corrupt_payload_heals",
            "results": [_dump_model(c1), _dump_model(c2)],
            "backend_calls": list(inner_corrupt.calls),
        })

    redis_flush()
    manager: AsyncRedisManager = AsyncRedisManager(redis_url())
    await manager.connect()
    try:
        redis_store: RedisGeocodeCacheStore = RedisGeocodeCacheStore(manager.client_proxy, prefix="svc:")
        redis_inner: _RecordingGeocoder = _RecordingGeocoder(
            lambda _op, arg: None if arg == "empty-place" else sample
        )
        redis_cached: CachedGeocodingBackend = CachedGeocodingBackend(
            backend=redis_inner, store=redis_store, precision=3, ttl_seconds=3600,
            key_prefix="geocoding", cache_misses=True,
        )
        g1 = await redis_cached.geocode("  São Paulo  ")
        g2 = await redis_cached.geocode("são paulo")
        rev1 = await redis_cached.reverse(Coordinate(latitude=-23.55051, longitude=-46.63332))
        rev2 = await redis_cached.reverse(Coordinate(latitude=-23.55049, longitude=-46.63329))
        miss1 = await redis_cached.geocode("empty-place")
        miss2 = await redis_cached.geocode("EMPTY-PLACE")
        redis_state: list[dict[str, Any]] = redis_dump()
    finally:
        await manager.disconnect()

    return {
        "search_keys": search_keys,
        "reverse_keys": reverse_keys,
        "memory_scenarios": memory_steps,
        "redis_scenario": {
            "results": [_dump_model(x) for x in (g1, g2, rev1, rev2, miss1, miss2)],
            "backend_calls": list(redis_inner.calls),
            "redis": redis_state,
        },
        "sample_result": _dump_model(sample),
    }


async def record_br() -> dict[str, Any]:
    """Record ``cep_to_coordinate`` and ``resolve_br_coordinate`` cases.

    Returns:
        dict[str, Any]: The BR helpers fixture section.
    """
    cep_point: Coordinate = Coordinate(latitude=-23.5614, longitude=-46.6559)
    addr_point: Coordinate = Coordinate(latitude=-23.5505, longitude=-46.6333)

    def make_geocoder(answers: dict[str, str | Coordinate | None]) -> _RecordingGeocoder:
        """Build a fake geocoder returning answers or raising ``RuntimeError``.

        Args:
            answers (dict[str, str | Coordinate | None]): Query mapping.

        Returns:
            _RecordingGeocoder: The fake geocoder.
        """

        def dispatch(_op: str, query: Any) -> GeocodeResult | None:
            """Resolve ``query`` from ``answers``.

            Args:
                _op (str): Operation name.
                query (Any): Query string.

            Returns:
                GeocodeResult | None: Wrapped result.

            Raises:
                RuntimeError: When mapped to ``"error"``.
            """
            target: Any = answers.get(str(query))
            if target == "error":
                raise RuntimeError("geocoder down")
            return None if target is None else GeocodeResult(coordinate=target, display_name=str(query))

        return _RecordingGeocoder(dispatch)

    cep_cases: list[dict[str, Any]] = []
    for name, cep, country, answers in [
        ("found", "01310-100", "Brasil", {"01310-100, Brasil": cep_point}),
        ("not_found", "99999-999", "Brasil", {}),
        ("custom_country", "01310100", "Brazil", {"01310100, Brazil": cep_point}),
        ("backend_error", "01310-100", "Brasil", {"01310-100, Brasil": "error"}),
    ]:
        geocoder: _RecordingGeocoder = make_geocoder(answers)
        try:
            coord = await cep_to_coordinate(cep, geocoder=geocoder, country=country)
            cep_cases.append({
                "name": name, "cep": cep, "country": country,
                "queries": [c["query"] for c in geocoder.calls], "ok": _dump_model(coord),
            })
        except RuntimeError as error:
            cep_cases.append({
                "name": name, "cep": cep, "country": country,
                "queries": [c["query"] for c in geocoder.calls], "error": str(error),
            })

    resolve_specs: list[dict[str, Any]] = [
        {"name": "cep_in_address", "uf": "sp", "address": "Av. Paulista, 1578 - 01310-200", "city": "São Paulo", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"01310-200, Brasil": "cep"}},
        {"name": "cep_in_complement", "uf": "SP", "address": "Av. Paulista, 1578", "city": "São Paulo", "complement": "CEP 01310200 sala 4", "country": "Brasil", "use_geocoder": True, "answers": {"01310-200, Brasil": "cep"}},
        {"name": "cep_miss_falls_through_to_address", "uf": "sp", "address": "Av. Paulista, 1578 - 01310-200", "city": "São Paulo", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"01310-200, Brasil": None, "Av. Paulista, 1578 - 01310-200, São Paulo, SP, Brasil": "addr"}},
        {"name": "cep_error_falls_through_to_address", "uf": "SP", "address": "Rua A, 01310-200", "city": "São Paulo", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"01310-200, Brasil": "error", "Rua A, 01310-200, São Paulo, SP, Brasil": "addr"}},
        {"name": "address_error_falls_back_to_centroid", "uf": "rj", "address": "Rua B", "city": "Rio de Janeiro", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"Rua B, Rio de Janeiro, RJ, Brasil": "error"}},
        {"name": "city_only_no_address", "uf": "pi", "address": "", "city": "Teresina", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"Teresina, PI, Brasil": "addr"}},
        {"name": "empty_address_and_city_skips_geocode", "uf": "mg", "address": "", "city": "", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {}},
        {"name": "no_geocoder_uses_centroid", "uf": "ba", "address": "Av. Sete, 01310-200", "city": "Salvador", "complement": None, "country": "Brasil", "use_geocoder": False, "answers": {}},
        {"name": "unknown_uf_no_geocoder", "uf": "XX", "address": "Rua C", "city": "Atlantis", "complement": None, "country": "Brasil", "use_geocoder": False, "answers": {}},
        {"name": "unknown_uf_geocoder_finds_address", "uf": "XX", "address": "Rua C", "city": "Atlantis", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {"Rua C, Atlantis, Brasil": "addr"}},
        {"name": "unknown_uf_geocoder_misses", "uf": "XX", "address": "Rua C", "city": "Atlantis", "complement": None, "country": "Brasil", "use_geocoder": True, "answers": {}},
    ]

    resolve_cases: list[dict[str, Any]] = []
    for spec in resolve_specs:
        mapped: dict[str, str | Coordinate | None] = {
            k: (cep_point if v == "cep" else addr_point if v == "addr" else v)
            for k, v in spec["answers"].items()
        }
        geocoder = make_geocoder(mapped) if spec["use_geocoder"] else None
        coord = await resolve_br_coordinate(
            geocoder=geocoder, uf=spec["uf"], address=spec["address"],
            city=spec["city"], complement=spec["complement"], country=spec["country"],
        )
        resolve_cases.append({
            **spec,
            "queries": [c["query"] for c in geocoder.calls] if geocoder is not None else [],
            "ok": _dump_model(coord),
        })

    return {
        "cep_point": _dump_model(cep_point),
        "addr_point": _dump_model(addr_point),
        "cep_to_coordinate": cep_cases,
        "resolve_br_coordinate": resolve_cases,
    }


def record_geo_routing_geocoding() -> dict[str, Any]:
    """Record every routing, geocoding, cache and BR geocoding helper fixture.

    Returns:
        dict[str, Any]: The complete fixture document.
    """
    return {
        "defaults": {
            "osrm_base_url": DEFAULT_OSRM_BASE_URL,
            "mode_profiles": {m.value: p for m, p in DEFAULT_MODE_PROFILES.items()},
            "osrm_max_points": DEFAULT_OSRM_MAX_POINTS,
            "nominatim_base_url": DEFAULT_NOMINATIM_BASE_URL,
            "geocode_cache_precision": DEFAULT_GEOCODE_CACHE_PRECISION,
            "geocode_cache_ttl_seconds": DEFAULT_GEOCODE_CACHE_TTL_SECONDS,
            "geocode_cache_key_prefix": DEFAULT_GEOCODE_CACHE_KEY_PREFIX,
        },
        "osrm": asyncio.run(record_osrm()),
        "nominatim": asyncio.run(record_nominatim()),
        "cache": asyncio.run(record_cache()),
        "br": asyncio.run(record_br()),
    }
