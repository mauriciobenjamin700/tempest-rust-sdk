# Geolocalização: distância, municípios e mapa do Brasil

`tempest_rust_sdk::geo` é o núcleo offline do `tempest_fastapi_sdk.geo` da
1.0.0: matemática esférica, o codec de *polyline*, os 5571 municípios do
IBGE e o mapa do Brasil por estado em SVG. Nada aqui faz requisição nem
toca banco. Fica atrás da feature `geo`, o mesmo nome do extra do Python:

```toml
tempest-rust-sdk = { version = "0.1", features = ["geo"] }
```

Os estados (`UfEnum`, `RegionEnum`, `list_states`, `normalize_uf`) moram em
`tempest_rust_sdk::locations`, porte do `utils.locations`, e compilam em todo
build.

## Distância e geometria

`haversine_km` é a distância em linha reta sobre a esfera. Os outros
helpers usam a mesma esfera (raio médio IUGG, `EARTH_RADIUS_KM`), graus
decimais e quilômetros.

```rust
use tempest_rust_sdk::geo::{
    Coordinate, bounding_box, destination_point, haversine_km, initial_bearing, nearest,
    path_length_km, within_radius,
};

let sao_paulo = Coordinate::new(-23.5505, -46.6333);
let rio = Coordinate::new(-22.9068, -43.1729);
let brasilia = Coordinate::new(-15.7795, -47.9297);

assert_eq!(haversine_km(&sao_paulo, &rio).round(), 361.0);
assert_eq!(initial_bearing(&sao_paulo, &rio).round(), 79.0);

let norte = destination_point(&sao_paulo, 0.0, 10.0);
assert!(norte.latitude > sao_paulo.latitude);

let caixa = bounding_box(&sao_paulo, 50.0).unwrap();
assert!(caixa.contains(&sao_paulo));

let cidades = [rio, brasilia];
let perto = within_radius(&sao_paulo, cidades, 400.0, |ponto| *ponto);
assert_eq!(perto, [rio]);
let primeira = nearest(&sao_paulo, cidades, 1, |ponto| *ponto).unwrap();
assert_eq!(primeira, [rio]);

assert!(path_length_km(&[sao_paulo, rio, brasilia]) > 1000.0);
```

`within_radius` e `nearest` aceitam qualquer item: o `key` do Python vira a
closure que lê a coordenada (`|ponto| *ponto` para uma lista de
coordenadas). `point_in_polygon` e `polygon_area_km2` recebem o anel sem
repetir o primeiro vértice.

!!! note "Bit a bit"
    O contrato compara cada distância, rumo e ponto projetado pelos bits do
    `f64`. `path_length_km` soma como o `sum()` do Python 3.12+, que
    compensa o arredondamento (Neumaier), e não da esquerda para a direita.

## Polyline

O formato que OSRM e Google usam para a geometria de uma rota.
`precision` é `5` no padrão do Google e do OSRM e `6` no `polyline6`.

```rust
use tempest_rust_sdk::geo::{Coordinate, DEFAULT_POLYLINE_PRECISION, decode_polyline, encode_polyline};

let rota = [Coordinate::new(38.5, -120.2), Coordinate::new(40.7, -120.95)];
let texto = encode_polyline(&rota, DEFAULT_POLYLINE_PRECISION);
assert_eq!(texto, "_p~iF~ps|U_ulLnnqC");
assert_eq!(decode_polyline(&texto, 5).unwrap(), rota);
assert!(decode_polyline("_p~iF", 5).is_err());
```

## Municípios

Os 5571 municípios do IBGE vêm no crate, com código, nome oficial, estado,
coordenada da sede e a marca de capital. A busca é léxica
(`tempest_rust_sdk::text`): aceita erro de digitação, apelidos (`"bh"`,
`"sampa"`) e as regiões administrativas do DF, que apontam para Brasília.

```rust
use tempest_rust_sdk::geo::{
    FindMunicipalitiesInTextOptions, SearchMunicipalitiesOptions, find_municipalities_in_text,
    municipality_by_ibge_code, municipality_by_name, resolve_br_municipality,
    search_municipalities,
};

let sp = municipality_by_ibge_code(3550308).unwrap();
assert_eq!(sp.name, "São Paulo");

let sao_luis = municipality_by_name("SAO LUIS", "ma", None).unwrap().unwrap();
assert_eq!(sao_luis.ibge_code, 2111300);

let parecidos = search_municipalities("sao paolo", SearchMunicipalitiesOptions::default()).unwrap();
assert_eq!(parecidos[0].municipality.ibge_code, 3550308);

let achados = find_municipalities_in_text(
    "moro em sao jose dos campos - sp",
    FindMunicipalitiesInTextOptions::default(),
)
.unwrap();
assert_eq!(achados[0].municipality.name, "São José dos Campos");
assert!(achados[0].uf_confirmed);

let erro = resolve_br_municipality("Atlantis", "SP", None).unwrap_err();
assert_eq!(erro.to_string(), "SP has no municipality named 'Atlantis'");
```

`find_municipalities_in_text` lê frases como `"Campinas/SP"` ou
`"vou pra bh"`: o estado depois do nome confirma o município, e uma palavra
comum sem sinal de lugar (`"estou feliz"`) fica abaixo do `min_score`.

!!! warning "Cutoff fora de `(0, 1]`"
    Como no Python, o erro só aparece quando a busca com erro de digitação
    roda: um nome exato responde antes. Por isso as funções devolvem
    `Result<_, CutoffError>`, e `resolve_br_municipality` separa o
    município desconhecido (`ResolveMunicipalityError::Unknown`) do
    cutoff inválido (`ResolveMunicipalityError::Cutoff`).

## Estados e CEP

```rust
use tempest_rust_sdk::geo::{Coordinate, extract_cep, uf_centroid};
use tempest_rust_sdk::locations::{UfEnum, normalize_uf};

let uf = normalize_uf(" sp ").unwrap();
assert_eq!(uf, UfEnum::SP);
assert_eq!(uf_centroid(uf), Coordinate::new(-22.2, -48.7));
assert_eq!(normalize_uf("XX").unwrap_err().to_string(), "invalid UFEnum: 'XX'");

let cep = extract_cep(&[None, Some("Av. Paulista, 1578 - 01310200")]);
assert_eq!(cep.as_deref(), Some("01310-200"));
```

## Mapa do Brasil

`render_br_map_svg` desenha os 27 estados, cada um num tom pelo valor
(escala logarítmica), e uma bolha por ponto. O SVG só traz classes
(`tempest-br-map__state--l{n}`, `tempest-br-map__point`): a folha de estilo
da página pinta. Todo texto passa por escape de HTML.

```rust
use tempest_rust_sdk::geo::{
    BR_MAP_LEVELS, BrMapPoint, Coordinate, RenderBrMapSvgOptions, br_map_legend, render_br_map_svg,
    uf_at,
};
use tempest_rust_sdk::locations::UfEnum;

let valores = [("SP", 840), ("RJ", 310)];
let pontos = [BrMapPoint {
    label: "São Paulo (SP)".to_owned(),
    coordinate: Coordinate::new(-23.5505, -46.6333),
    value: 840,
}];
let opcoes = RenderBrMapSvgOptions {
    value_label: "usuários".to_owned(),
    ..RenderBrMapSvgOptions::default()
};
let svg = render_br_map_svg(valores, &pontos, &opcoes).unwrap();
assert!(svg.contains("data-uf=\"SP\""));
assert!(svg.contains("<title>São Paulo (SP): 840 usuários</title>"));

let legenda = br_map_legend(valores, BR_MAP_LEVELS).unwrap();
assert_eq!((legenda[4].low, legenda[4].high), (219, 840));

assert_eq!(uf_at(&Coordinate::new(-15.79, -47.88)), Some(UfEnum::DF));
```

O contrato compara o SVG byte a byte com o do Python. Os contornos são a
malha de menor qualidade do IBGE: certos para um mapa de distribuição, não
para dizer de que lado da divisa um ponto está.

## Ainda não portado

Roteamento (OSRM), geocodificação (Nominatim) e o cache dela,
`cep_to_coordinate` e `resolve_br_coordinate`, posição ao vivo, tráfego da
frota, a grade decimal, os mixins de banco (`GeoPointMixin`,
`BRLocationMixin`, `br_location_distribution`), `BRLocationSchema` e o
vocabulário de viagem (`parse_trip_intent`). Ficam para as próximas fatias
(D103).

## Recapitulando

- `haversine_km` e a geometria dão o mesmo `f64` que o Python.
- `encode_polyline` / `decode_polyline` leem a geometria do OSRM.
- Os municípios do IBGE estão no crate, com busca tolerante a erro e em
  texto livre.
- `render_br_map_svg` desenha o Brasil por estado, sem rede.
