"""Record how Python reads trip phrases in Brazilian Portuguese.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_trip_intent.json``.

The fixture holds the vocabulary of ``trip_vocabulary``, the phonetic key and
the spoken names of every municipality (by SHA-256, the ones with a Roman
numeral in full), ``next_weekday`` and ``day_of_month`` over a grid of dates,
and the whole ``TripIntent`` of each phrase: hand-written ones, the phrases
over a restricted index, and a few hundred assembled from the vocabulary with
a fixed seed and typos.
"""

from __future__ import annotations

import hashlib
import random
from datetime import date, timedelta
from typing import Any

from tempest_fastapi_sdk.geo import (
    CityMention,
    TripCityIndex,
    br_municipalities,
    build_trip_city_index,
    municipality_by_name,
    parse_trip_intent,
    trip_vocabulary,
)
from tempest_fastapi_sdk.geo.trip_intent import (
    day_of_month,
    next_weekday,
    spoken_names,
    vocalized_key,
)

TODAY: date = date(2026, 10, 14)
"""Reference date of most phrases, a Wednesday."""

SERVED: list[tuple[str, str]] = [
    ("Teresina", "PI"),
    ("Picos", "PI"),
    ("Sobral", "CE"),
    ("Pedro II", "PI"),
    ("Brasília", "DF"),
    ("Batalha", "PI"),
    ("Batalha", "AL"),
]
"""Cities of the restricted index."""

SEED: int = 20261221
"""Seed of the assembled phrases."""

ASSEMBLED: int = 400
"""How many phrases are assembled."""

PHRASES: list[str] = [
    "",
    "   ",
    "|",
    "quero ir de Teresina pra Parnaíba sexta de manhã",
    "Teresinha para Sao Luis amanhã",
    "Parnaíba pra Teresina hoje",
    "saindo de picos indo para floriano depois de amanhã a noite",
    "passagem de ônibus para Fortaleza dia 20",
    "de Batalha no Piauí para Teresina",
    "de Batalha pra Teresina",
    "Batalha PI pra Batalha AL",
    "teresina parnaiba",
    "quero uma carona pro rio de janero hoje",
    "vou viajar de carro pra Picos 20/10",
    "indo para Belém do Pará sábado que vem",
    "Belém para Teresina",
    "de teresina até campo maior na próxima segunda feira à tarde",
    "bom dia, tem vaga de Teresina para Altos?",
    "de Fortaleza para Juazeiro do Norte dia 5 de novembro",
    "Picos Floriano 25/12/2026",
    "Picos Floriano 25/12/27",
    "Picos Floriano 25/12/2",
    "Picos Floriano 25/12/20261",
    "Picos Floriano 25/12/123",
    "Picos Floriano 01/01/0000",
    "Picos Floriano 125/12",
    "Picos Floriano x25/12",
    "Picos Floriano 25/13",
    "Picos Floriano 13/10",
    "amanha\u030320/10 pra Picos",
    "pra Picos dia 20/12",
    "partindo de São Raimundo Nonato até Teresina quinta-feira",
    "teresina pra parnaíba quarta",
    "teresina pra parnaíba quarta que vem",
    "próxima quarta feira que vem pra Picos",
    "de Floriano para Oeiras de madrugada",
    "de teresina para parnaiba dia 31 de fevereiro",
    "de Teresina pra Picos 30/02",
    "pra Picos dia 31 de abril",
    "pra Picos dia 0",
    "pra Picos dia 31 de dezembro",
    "pra Picos dia 3 de",
    "parnaiba amanhã",
    "de Teresina",
    "chegando em Teresina hoje à noite saindo de Parnaíba",
    "Teresina - PI para Picos - PI",
    "de Belém da Paraíba para Teresina",
    "de Dourados no Mato Grosso do Sul pra Cuiabá Mato Grosso",
    "de Teresina pra Sobrau",
    "de Autos pra Teresina",
    "pra Paumas no Tocantins",
    "pra Paumas",
    "de Teresina pra Auto Longa",
    "de floripa pra sampa",
    "de bh pra bsb",
    "de campinas/sp pra são paulo",
    "de taguatinga pra ceilandia",
    "picos sobral",
    "Picos, Sobral e Fortaleza",
    "estou feliz",
    "Estou Feliz",
    "estou feliz de ir pra fortaleza",
    "de pedro segundo pra piripiri",
    "vou de esperantina pra campo maior no sabado",
    "de novo pra Picos",
    "pra casa",
    "pra lá amanhã",
    "de xyzwq pra qwzxy",
    "de Teresina pra Atlantis Perdida do Fundo do Mar",
    " ".join(["de xyzwq pra qwzxy"] * 40),
    " ".join(["de teresinha pra sobraal"] * 10),
    "quero ir de picos para teresina agora",
    "De Picos pra Teresina, JÁ!",
    "picos teresina agora mesmo",
    "de picos pra teresina o mais rápido possível",
    "de picos pra teresina o quanto antes",
    "nesse momento quero ir de picos pra teresina",
    "de picos pra teresina hoje agora",
    "agora quero ver de picos pra teresina amanhã",
    "já de picos pra teresina 20/10",
    "agora de picos pra teresina dia 31 de fevereiro",
    "de picos pra teresina agora à noite",
    "de picos pra teresina agorafobia",
    "de jaqueira pra recife",
    "quero picos sobral amanha",
    "de Teresina pra Natal",
    "de Teresina pra sampa",
    "saindo de Teresina destino Teresina",
    "voltar",
    "de",
    "pra",
    "ir pra a em na Picos",
]
"""Hand-written phrases, each read over both indexes."""


def _mention(mention: CityMention | None) -> dict[str, Any] | None:
    """Return a city as JSON.

    Args:
        mention (CityMention | None): The city.

    Returns:
        dict[str, Any] | None: What was said, the candidates by code, and
        the two properties.
    """
    if mention is None:
        return None
    return {
        "spoken": mention.spoken,
        "candidates": [city.ibge_code for city in mention.candidates],
        "resolved": mention.resolved.ibge_code if mention.resolved else None,
        "name": mention.name,
    }


def _parse(text: str, today: date, index: TripCityIndex | None) -> dict[str, Any]:
    """Return a phrase and what Python reads in it.

    Args:
        text (str): The phrase.
        today (date): The reference date.
        index (TripCityIndex | None): The cities, ``None`` for the country.

    Returns:
        dict[str, Any]: The case.
    """
    intent = parse_trip_intent(text, today, municipalities=index)
    return {
        "text": text,
        "today": today.isoformat(),
        "origin": _mention(intent.origin),
        "destination": _mention(intent.destination),
        "departure_date": intent.departure_date.isoformat() if intent.departure_date else None,
        "period": intent.period,
        "period_start": intent.period_start.isoformat() if intent.period_start else None,
        "period_end": intent.period_end.isoformat() if intent.period_end else None,
        "unresolved_date": intent.unresolved_date,
        "unrecognized": {role.value: said for role, said in intent.unrecognized.items()},
        "departure_now": intent.departure_now,
    }


def _typo(name: str, rng: random.Random) -> str:
    """Return a name with one letter dropped, doubled, swapped or replaced.

    Args:
        name (str): The name.
        rng (random.Random): The seeded generator.

    Returns:
        str: The misspelled name.
    """
    at = rng.randrange(len(name) - 1)
    return rng.choice(
        [
            name[:at] + name[at + 1 :],
            name[:at] + name[at] + name[at:],
            name[:at] + name[at + 1] + name[at] + name[at + 2 :],
            name[:at] + rng.choice("aeioumnrs") + name[at + 1 :],
        ]
    )


def _assembled() -> list[tuple[str, date]]:
    """Assemble phrases from the vocabulary and random municipalities.

    Returns:
        list[tuple[str, date]]: Each phrase and its reference date.
    """
    rng = random.Random(SEED)
    cities = br_municipalities()
    openers = ["", "quero ir", "queria uma passagem", "tem vaga", "vou", "bom dia,"]
    origins = ["de", "da", "saindo de", "partindo de", "saio de", "desde", ""]
    destinations = ["pra", "para", "até", "indo para", "chegando em", "rumo a", "voltar pra", ""]
    whens = [
        "", "hoje", "amanhã", "depois de amanhã", "agora", "já", "sexta", "próximo sábado",
        "domingo que vem", "terça-feira", "dia 31", "dia 29 de fevereiro", "dia 7 de março",
        "15/08", "29/02/2028", "31/04", "o quanto antes",
    ]
    periods = ["", "", "de manhã", "à tarde", "à noite", "pela madrugada"]
    phrases: list[tuple[str, date]] = []
    for _ in range(ASSEMBLED):
        names: list[str] = []
        for _ in range(2):
            city = rng.choice(cities)
            name = city.name
            if rng.random() < 0.4:
                name = _typo(name, rng)
            if rng.random() < 0.3:
                name = name.lower()
            if rng.random() < 0.2:
                name += rng.choice([f" {city.uf.value}", f"/{city.uf.value}", f" - {city.uf.value}"])
            names.append(name)
        first = [rng.choice(origins), names[0]]
        second = [rng.choice(destinations), names[1]]
        roles = [first, second] if rng.random() < 0.8 else [second, first]
        parts = [rng.choice(openers), *roles[0], *roles[1], rng.choice(whens), rng.choice(periods)]
        today = date(2026, 1, 1) + timedelta(days=rng.randrange(1000))
        phrases.append((" ".join(part for part in parts if part), today))
    return phrases


def _vocabulary() -> dict[str, Any]:
    """Return the vocabulary tables, sets sorted and patterns left out.

    Returns:
        dict[str, Any]: Name to value.
    """
    recorded: dict[str, Any] = {}
    for name in trip_vocabulary.__all__:
        value = getattr(trip_vocabulary, name)
        if name in {"VOCALIZED_L", "NUMERIC_DATE"}:
            continue
        if isinstance(value, frozenset):
            recorded[name] = sorted(value)
        elif name == "PERIODS":
            recorded[name] = {
                key: [start.isoformat(), end.isoformat()] for key, (start, end) in value.items()
            }
        else:
            recorded[name] = value
    return recorded


def record_geo_trip_intent() -> dict[str, Any]:
    """Record every trip phrase case.

    Returns:
        dict[str, Any]: The fixture.
    """
    names = {city.ibge_code: spoken_names(city) for city in br_municipalities()}
    lines = "\n".join(
        f"{code}:{'|'.join(spoken)}:{'|'.join(map(vocalized_key, spoken))}"
        for code, spoken in names.items()
    )
    served = [municipality_by_name(name, uf) for name, uf in SERVED]
    index = build_trip_city_index([city for city in served if city is not None])
    country = build_trip_city_index()
    days = [date(2026, 10, 14), date(2026, 4, 14), date(2027, 12, 31), date(2028, 2, 29), date(9999, 12, 20)]
    return {
        "vocabulary": _vocabulary(),
        "vocalized_key": {
            word: vocalized_key(word)
            for word in ["sobral", "altos", "ilha", "natal", "l", "ll", "mel la", "palha", "l1", "l_", "bela", ""]
        },
        "spoken_names_sha256": hashlib.sha256(lines.encode()).hexdigest(),
        "spoken_names": {
            str(code): spoken
            for code, spoken in names.items()
            if any(name.split()[-1] in trip_vocabulary.ROMAN_ORDINALS for name in spoken)
        },
        "next_weekday": [
            [day.isoformat(), weekday, strictly, next_weekday(day, weekday, strictly_after=strictly).isoformat()]
            for day in days[:4]
            for weekday in range(7)
            for strictly in (False, True)
        ],
        "day_of_month": [
            [day.isoformat(), number, month, found.isoformat() if found else None]
            for day in days
            for number in (0, 1, 14, 20, 28, 29, 30, 31, 32)
            for month in (None, 0, 1, 2, 4, 10, 12, 13)
            for found in [day_of_month(day, number, month)]
        ],
        "country": {"max_words": country.max_words, "restricted": country.restricted},
        "restricted": {"max_words": index.max_words, "restricted": index.restricted},
        "empty_max_words": build_trip_city_index([]).max_words,
        "served": [city.ibge_code for city in served if city is not None],
        "country_phrases": [
            *(_parse(text, TODAY, None) for text in PHRASES),
            *(_parse(text, today, None) for text, today in _assembled()),
        ],
        "restricted_phrases": [_parse(text, TODAY, index) for text in PHRASES],
        "empty_phrases": [_parse(text, TODAY, build_trip_city_index([])) for text in PHRASES[:12]],
    }
