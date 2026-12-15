"""Record the Python offline geo helpers for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo.json`` and the data the Rust
port embeds:

- ``crates/tempest-rust-sdk/src/geo/data/br_municipalities.json``: the rows
  of ``_br_municipalities_data.BR_MUNICIPALITIES_CSV`` as ``csv.reader``
  reads them, plus ``CENTROID_FALLBACK_IBGE_CODES`` and ``KELVINS_COMMIT``;
- ``crates/tempest-rust-sdk/src/geo/data/br_state_outlines.txt``:
  ``_br_states_geometry_data.BR_STATE_OUTLINES``, byte for byte;
- ``crates/tempest-rust-sdk/src/locations/br_locations.json``: the
  ``utils/data/br_locations.json`` the Python ships, byte for byte.

The fixture holds, for hand-picked inputs, what ``haversine_km``, the
``geometry`` helpers, the polyline codec, ``uf_centroid``, ``extract_cep``,
``utils.locations``, the municipality lookups and text search,
``resolve_br_municipality`` and the state map answer. The parsed datasets
are checked through SHA-256 digests over every row (floats by their IEEE-754
bits), and the SVG of the map byte for byte.
"""

from __future__ import annotations

import csv
import hashlib
import io
import json
import pathlib
import struct
from importlib import resources
from typing import Any

from tempest_fastapi_sdk.geo import (
    BR_CITY_NICKNAMES,
    BRMapPoint,
    Coordinate,
    UnknownMunicipalityError,
    bounding_box,
    br_map_height,
    br_map_legend,
    br_municipalities,
    br_state_outlines,
    decode_polyline,
    destination_point,
    encode_polyline,
    extract_cep,
    find_municipalities_in_text,
    haversine_km,
    initial_bearing,
    municipality_by_ibge_code,
    municipality_by_name,
    nearest,
    path_length_km,
    point_in_polygon,
    polygon_area_km2,
    project_br,
    render_br_map_svg,
    resolve_br_municipality,
    search_municipalities,
    uf_at,
    uf_centroid,
    within_radius,
)
from tempest_fastapi_sdk.geo import _br_municipalities_data as municipalities_data
from tempest_fastapi_sdk.geo import _br_states_geometry_data as outlines_data
from tempest_fastapi_sdk.geo.location import BRLocationDistributionSchema, BRStateCountSchema
from tempest_fastapi_sdk.utils.locations import UFEnum, is_valid_uf, list_states, normalize_uf

POINTS: list[tuple[float, float]] = [
    (-23.5505, -46.6333),
    (-22.9068, -43.1729),
    (-15.7795, -47.9297),
    (-3.7319, -38.5267),
    (-30.0346, -51.2177),
    (0.0, 0.0),
    (89.9, 10.0),
    (-89.99, -179.5),
    (51.5074, -0.1278),
    (35.6762, 139.6503),
    (-8.0476, -34.877),
    (-5.0892, -42.8019),
]
"""Coordinates the distance and bearing cases pair up."""

POLYGON: list[tuple[float, float]] = [
    (-23.0, -47.0),
    (-23.0, -46.0),
    (-24.0, -46.0),
    (-24.0, -47.0),
]
"""A square around São Paulo for the polygon cases."""


def _coordinate(point: tuple[float, float]) -> Coordinate:
    """Build a coordinate from a ``(latitude, longitude)`` pair.

    Args:
        point (tuple[float, float]): The pair.

    Returns:
        Coordinate: The coordinate.
    """
    return Coordinate(latitude=point[0], longitude=point[1])


def _pair(coordinate: Coordinate) -> list[float]:
    """Write a coordinate as ``[latitude, longitude]``.

    Args:
        coordinate (Coordinate): The coordinate.

    Returns:
        list[float]: The pair.
    """
    return [coordinate.latitude, coordinate.longitude]


def _bits(value: float) -> int:
    """Return the IEEE-754 bits of a float, for a digest both SDKs agree on.

    Args:
        value (float): The float.

    Returns:
        int: The 64 bits as an unsigned integer.
    """
    return struct.unpack("<Q", struct.pack("<d", value))[0]


def _error(call: Any) -> dict[str, Any]:
    """Run ``call`` and record its result or the ``ValueError`` it raised.

    Args:
        call (Any): A callable taking no argument.

    Returns:
        dict[str, Any]: ``{"result": ...}`` or ``{"error": message}``.
    """
    try:
        return {"result": call()}
    except ValueError as error:
        return {"error": str(error)}


def record_math() -> dict[str, Any]:
    """Record distance, geometry and polyline cases.

    Returns:
        dict[str, Any]: The cases by helper.
    """
    pairs = [(a, b) for a in POINTS for b in POINTS[::3]]
    polygon = [_coordinate(point) for point in POLYGON]
    path = [_coordinate(point) for point in POINTS[:6]]
    return {
        "haversine": [
            {"origin": list(a), "destination": list(b), "km": haversine_km(_coordinate(a), _coordinate(b))}
            for a, b in pairs
        ],
        "bearing": [
            {"origin": list(a), "destination": list(b), "degrees": initial_bearing(_coordinate(a), _coordinate(b))}
            for a, b in pairs
        ],
        "destination": [
            {
                "origin": list(a),
                "bearing": bearing,
                "km": km,
                "point": _pair(destination_point(_coordinate(a), bearing, km)),
            }
            for a in POINTS
            for bearing, km in [(0.0, 10.0), (90.0, 250.5), (225.0, 1000.0), (359.9, 0.0), (45.0, 20000.0)]
        ],
        "bounding_box": [
            {
                "center": list(a),
                "radius_km": radius,
                **_error(lambda a=a, radius=radius: bounding_box(_coordinate(a), radius).model_dump()),
            }
            for a in POINTS
            for radius in [0.0, 1.5, 50.0, 5000.0, -1.0]
        ],
        "within_radius": [
            {
                "center": list(a),
                "radius_km": radius,
                "points": [_pair(c) for c in within_radius(_coordinate(a), path, radius)],
            }
            for a in POINTS[:4]
            for radius in [0.0, 400.0, 1000.0, 20000.0]
        ],
        "nearest": [
            {
                "center": list(a),
                "k": k,
                **_error(lambda a=a, k=k: [_pair(c) for c in nearest(_coordinate(a), path, k=k)]),
            }
            for a in POINTS[:4]
            for k in [0, 1, 3, 10]
        ],
        "polygon": {
            "vertices": [list(point) for point in POLYGON],
            "contains": [
                {"point": list(point), **_error(lambda point=point: point_in_polygon(_coordinate(point), polygon))}
                for point in [(-23.5, -46.5), (-22.0, -46.5), (-23.0, -46.5), (-24.5, -47.5), (-23.9999, -46.0001)]
            ],
            "too_small": _error(lambda: point_in_polygon(_coordinate((0.0, 0.0)), polygon[:2])),
            "area_km2": polygon_area_km2(polygon),
            "area_reversed_km2": polygon_area_km2(polygon[::-1]),
            "area_too_small": _error(lambda: polygon_area_km2(polygon[:2])),
        },
        "path_length": [
            {"points": [_pair(c) for c in path[:size]], "km": float(path_length_km(path[:size]))}
            for size in range(len(path) + 1)
        ],
        "polyline": record_polyline(),
    }


def record_polyline() -> dict[str, Any]:
    """Record encode and decode cases at precisions 5 and 6.

    Returns:
        dict[str, Any]: ``encode`` and ``decode`` cases.
    """
    routes = [
        [],
        [(38.5, -120.2), (40.7, -120.95), (43.252, -126.453)],
        [(lat, lon) for lat, lon in POINTS],
        [(-23.000005, -46.000005), (-23.000015, -46.000025), (0.000005, 0.000015)],
    ]
    encode = [
        {
            "points": [list(point) for point in route],
            "precision": precision,
            "encoded": encode_polyline([_coordinate(point) for point in route], precision=precision),
        }
        for route in routes
        for precision in (5, 6)
    ]
    decode: list[dict[str, Any]] = []
    for encoded, precision in [
        ("", 5),
        ("_p~iF~ps|U_ulLnnqC_mqNvxq`@", 5),
        ("_p~iF~ps|U_ulLnnqC_mqNvxq`@", 6),
        ("??", 5),
        ("_p~iF", 5),
        ("_p~iF~ps|U_ulL", 5),
        ("~~~~~~~~~~~~~~~~~~~~~~~~~?", 5),
    ]:
        try:
            decode.append(
                {
                    "encoded": encoded,
                    "precision": precision,
                    "points": [_pair(point) for point in decode_polyline(encoded, precision=precision)],
                }
            )
        except (IndexError, ValueError) as error:
            decode.append({"encoded": encoded, "precision": precision, "error": type(error).__name__})
    return {"encode": encode, "decode": decode}


def record_br() -> dict[str, Any]:
    """Record the state centroids, CEP extraction and ``utils.locations``.

    Returns:
        dict[str, Any]: The cases.
    """
    cep_texts: list[list[str | None]] = [
        ["CEP 01310-100, sala 4"],
        ["123456789"],
        [None, "", "Av. Paulista, 1578 - 01310200"],
        ["sem cep", "outro 64001-490 e 01310-100"],
        ["0131-0100", "abc01310-100"],
        ["٠١٣١٠-١٠٠"],
        [],
    ]
    digest = hashlib.sha256()
    for state in list_states():
        digest.update(f"{state.uf.value}\t{state.name}\t{state.region.value}\t{'|'.join(state.cities)}\n".encode())
    return {
        "centroids": [{"uf": uf.value, "point": _pair(uf_centroid(uf))} for uf in UFEnum],
        "extract_cep": [{"texts": texts, "cep": extract_cep(*texts)} for texts in cep_texts],
        "normalize_uf": [
            {"value": value, "valid": is_valid_uf(value), **_error(lambda value=value: normalize_uf(value).value)}
            for value in ["SP", " sp ", "Df", "XX", "", "s p", "\tRJ\n"]
        ],
        "states": {
            "sha256": digest.hexdigest(),
            "summary": [
                {"uf": state.uf.value, "name": state.name, "region": state.region.value, "cities": len(state.cities)}
                for state in list_states()
            ],
        },
    }


def _match(match: Any) -> dict[str, Any]:
    """Write a ``MunicipalityMatch`` as JSON.

    Args:
        match (Any): The match.

    Returns:
        dict[str, Any]: Its fields, the municipality by IBGE code.
    """
    return {
        "ibge_code": match.municipality.ibge_code,
        "score": match.score,
        "matched_text": match.matched_text,
        "start": match.start,
        "end": match.end,
        "uf_confirmed": match.uf_confirmed,
    }


SEARCHES: list[tuple[str, dict[str, Any]]] = [
    ("sao paolo", {}),
    ("Bom Jesus", {"limit": None}),
    ("bom jesus", {"uf": "PI"}),
    ("campinas", {"uf": "SP", "limit": 1}),
    ("rio", {}),
    ("bh", {}),
    ("ceilandia", {}),
    ("xyzzy", {}),
    ("Assu", {}),
    ("feira de santana", {"cutoff": 1.0}),
    ("teresna", {"cutoff": 0.7, "limit": 3}),
    ("", {}),
    ("sao paulo", {"cutoff": 1.5}),
]
"""``search_municipalities`` inputs."""

TEXTS: list[tuple[str, dict[str, Any]]] = [
    ("moro em sao jose dos campos - sp", {}),
    ("Campinas, São Paulo", {}),
    ("campinas SP", {}),
    ("estou feliz", {}),
    ("moro em feliz", {}),
    ("Feliz/RS", {}),
    ("feliz", {}),
    ("vou pra bh amanhã", {}),
    ("o bh do time", {}),
    ("Rio", {}),
    ("Bom Jesus", {"limit": None}),
    ("Bom Jesus - PI", {}),
    ("nasci em teresna e moro em fortaleza (CE)", {}),
    ("viagem de Natal para Mossoró amanhã", {"limit": None, "min_score": 0.0}),
    ("Saí de Belo Horizonte, Minas Gerais rumo a Porto Alegre/RS", {}),
    ("está ao lado da estação", {}),
    ("ceilandia df", {}),
    ("São José do Vale do Rio Preto", {}),
    ("", {}),
    ("moro em curtiba", {"cutoff": 2.0}),
    ("moro em curitiba", {"cutoff": 2.0}),
]
"""``find_municipalities_in_text`` inputs."""


def record_municipalities() -> dict[str, Any]:
    """Record the dataset digest and every lookup.

    Returns:
        dict[str, Any]: The cases.
    """
    digest = hashlib.sha256()
    for item in br_municipalities():
        digest.update(
            (
                f"{item.ibge_code}\t{item.name}\t{item.uf.value}\t{_bits(item.coordinate.latitude)}\t"
                f"{_bits(item.coordinate.longitude)}\t{int(item.capital)}\t{'|'.join(item.aliases)}\t"
                f"{item.point}\n"
            ).encode()
        )
    by_name = [
        ("SAO LUIS", "ma", None),
        ("Assu", "RN", None),
        ("Brasília", UFEnum.DF, None),
        ("Ceilândia", "DF", None),
        ("bh", "MG", None),
        ("Alvorada do Oeste", "RO", None),
        ("Alvorada do Oeste", "RO", 0.85),
        ("Camacã", "BA", 0.85),
        ("Bom Jesus", "XX", None),
        ("Campinas", "RJ", 0.85),
        ("teresna", "PI", 0.5),
        ("Teresina", "PI", 1.5),
        ("teresna", "PI", 1.5),
    ]
    by_name_cases: list[dict[str, Any]] = []
    for name, uf, cutoff in by_name:
        outcome = _error(lambda name=name, uf=uf, cutoff=cutoff: municipality_by_name(name, uf, typo_cutoff=cutoff))
        if "result" in outcome:
            found = outcome["result"]
            outcome = {"result": found.ibge_code if found is not None else None}
        by_name_cases.append({"name": name, "uf": str(uf), "typo_cutoff": cutoff, **outcome})
    resolve_cases: list[dict[str, Any]] = []
    for city, state, cutoff in [
        ("sao paulo", "SP", None),
        ("SÃO PAULO", "sp", None),
        ("Atlantis", "SP", None),
        ("Campinas", "ZZ", None),
        ("Campinsa", "SP", 0.8),
        ("Campinsa", "SP", 0.0),
    ]:
        try:
            resolve_cases.append(
                {
                    "city": city,
                    "state": state,
                    "typo_cutoff": cutoff,
                    "result": resolve_br_municipality(city, state, typo_cutoff=cutoff).ibge_code,
                }
            )
        except UnknownMunicipalityError as error:
            resolve_cases.append(
                {"city": city, "state": state, "typo_cutoff": cutoff, "unknown": str(error)}
            )
        except ValueError as error:
            resolve_cases.append({"city": city, "state": state, "typo_cutoff": cutoff, "error": str(error)})
    return {
        "count": len(br_municipalities()),
        "sha256": digest.hexdigest(),
        "nicknames": list(BR_CITY_NICKNAMES.items()),
        "by_code": [
            {"code": code, "name": found.name if (found := municipality_by_ibge_code(code)) else None}
            for code in [1100015, 3550308, 5300108, 1505551, 9999999, 0]
        ],
        "by_name": by_name_cases,
        "search": [
            {
                "name": name,
                "options": options,
                **_error(lambda name=name, options=options: [_match(m) for m in search_municipalities(name, **options)]),
            }
            for name, options in SEARCHES
        ],
        "text": [
            {
                "text": text,
                "options": options,
                **_error(
                    lambda text=text, options=options: [_match(m) for m in find_municipalities_in_text(text, **options)]
                ),
            }
            for text, options in TEXTS
        ],
        "resolve": resolve_cases,
    }


def record_map() -> dict[str, Any]:
    """Record the outlines digest, the projection and the rendered maps.

    Returns:
        dict[str, Any]: The cases.
    """
    digest = hashlib.sha256()
    for uf, rings in br_state_outlines().items():
        for ring in rings:
            line = " ".join(f"{_bits(v.latitude)},{_bits(v.longitude)}" for v in ring)
            digest.update(f"{uf.value}\t{line}\n".encode())
    probes = [
        *POINTS,
        (-15.79, -47.88),
        (-16.68, -49.25),
        (-3.85, -32.42),
        (-20.5, -29.3),
        (-23.0, -43.0),
        (-27.6, -48.55),
        (-10.0, -67.81),
    ]
    points = [
        BRMapPoint(label="São Paulo (SP)", coordinate=_coordinate((-23.5505, -46.6333)), value=840),
        BRMapPoint(label="Rio <de> \"Janeiro\" & 'RJ'", coordinate=_coordinate((-22.9068, -43.1729)), value=310),
        BRMapPoint(label="Zero", coordinate=_coordinate((-3.7319, -38.5267)), value=0),
        BRMapPoint(label="Noronha", coordinate=_coordinate((-3.854, -32.4244)), value=1),
        BRMapPoint(label="Tie", coordinate=_coordinate((-30.0346, -51.2177)), value=310),
    ]
    maps: list[dict[str, Any]] = []
    for values, with_points, options in [
        ({"SP": 840, "rj": 310, " pi ": 7, UFEnum.DF: 1}, True, {}),
        ({}, False, {}),
        ({"SP": 184, "RJ": 40, "MG": 36, "BA": 1}, True, {"levels": 3, "title": "Usuários <ativos>", "value_label": "users & co"}),
        ({"SP": 0, "RJ": -5}, True, {"levels": 1}),
        ({"SP": 2}, False, {"levels": 7}),
        ({"SP": 1, "sp": 9}, False, {}),
        ({"SP": 10}, False, {"levels": 0}),
        ({"XX": 10}, False, {}),
    ]:
        outcome = _error(
            lambda values=values, with_points=with_points, options=options: render_br_map_svg(
                values, points if with_points else (), **options
            )
        )
        if "result" in outcome:
            svg = outcome.pop("result")
            outcome["sha256"] = hashlib.sha256(svg.encode()).hexdigest()
            outcome["length"] = len(svg)
            if not maps:
                outcome["svg"] = svg
        maps.append(
            {
                "values": [[str(key), value] for key, value in values.items()],
                "with_points": with_points,
                "options": options,
                **outcome,
            }
        )
    legends = [
        {
            "values": [[str(key), value] for key, value in values.items()],
            "levels": levels,
            **_error(
                lambda values=values, levels=levels: [
                    [entry.level, entry.low, entry.high] for entry in br_map_legend(values, levels=levels)
                ]
            ),
        }
        for values, levels in [
            ({"SP": 840, "RJ": 310}, 5),
            ({"SP": 184, "RJ": 40}, 5),
            ({"SP": 2}, 5),
            ({"SP": 1}, 5),
            ({"SP": 0}, 5),
            ({}, 5),
            ({"SP": 10**12}, 9),
            ({"SP": 999_999_937}, 13),
            ({"SP": 100}, 1),
            ({"SP": 100}, 0),
        ]
    ]
    distribution = BRLocationDistributionSchema(
        total=10,
        located=8,
        unlocated=2,
        states=[BRStateCountSchema(state="SP", count=5), BRStateCountSchema(state="RJ", count=3)],
    )
    return {
        "outlines": {
            "states": [uf.value for uf in br_state_outlines()],
            "rings": sum(len(rings) for rings in br_state_outlines().values()),
            "sha256": digest.hexdigest(),
        },
        "height": br_map_height(),
        "project": [{"point": list(point), "xy": list(project_br(_coordinate(point)))} for point in probes],
        "uf_at": [
            {"point": list(point), "uf": found.value if (found := uf_at(_coordinate(point))) else None}
            for point in probes
        ],
        "legend": legends,
        "maps": maps,
        "state_counts": distribution.state_counts(),
    }


def record_geo() -> dict[str, Any]:
    """Record every offline geo case.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "math": record_math(),
        "br": record_br(),
        "municipalities": record_municipalities(),
        "map": record_map(),
    }


def write_geo_data(crate: pathlib.Path) -> None:
    """Write the datasets the Rust ``geo`` and ``locations`` modules embed.

    Args:
        crate (pathlib.Path): The ``crates/tempest-rust-sdk`` directory.
    """
    data = crate / "src" / "geo" / "data"
    data.mkdir(parents=True, exist_ok=True)
    rows = list(csv.reader(io.StringIO(municipalities_data.BR_MUNICIPALITIES_CSV)))
    document = {
        "kelvins_commit": municipalities_data.KELVINS_COMMIT,
        "centroid_fallback_ibge_codes": sorted(municipalities_data.CENTROID_FALLBACK_IBGE_CODES),
        "rows": rows,
    }
    lines = [
        "{",
        f'"kelvins_commit":{json.dumps(document["kelvins_commit"])},',
        f'"centroid_fallback_ibge_codes":{json.dumps(document["centroid_fallback_ibge_codes"])},',
        '"rows":[',
        ",\n".join(json.dumps(row, ensure_ascii=False, separators=(",", ":")) for row in rows),
        "]}",
    ]
    (data / "br_municipalities.json").write_text("\n".join(lines) + "\n")
    (data / "br_state_outlines.txt").write_text(outlines_data.BR_STATE_OUTLINES)
    source = resources.files("tempest_fastapi_sdk.utils") / "data" / "br_locations.json"
    (crate / "src" / "locations" / "br_locations.json").write_bytes(source.read_bytes())
