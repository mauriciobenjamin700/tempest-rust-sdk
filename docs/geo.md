# Geolocalização: distância, rotas, geocodificação e mapa do Brasil

`tempest_rust_sdk::geo` porta o `tempest_fastapi_sdk.geo` da 1.0.0 sem API
paga: matemática esférica, codec de *polyline*, os 5571 municípios do IBGE,
mapa do Brasil por estado em SVG, grade decimal, estimativa de viagem offline,
busca por raio no banco, roteamento (OSRM), geocodificação (Nominatim), cache
em memória ou Redis e resolução de CEP/endereço no Brasil. O que toca banco
pede também a feature `db`. Fica atrás da feature `geo`, o mesmo nome do extra
do Python:

```toml
tempest-rust-sdk = { version = "0.1", features = ["geo"] }
```

Os clientes HTTP (`OsrmBackend`, `NominatimBackend`) usam o `HttpClient` da
feature `http`, e `RedisGeocodeCacheStore` usa o `RedisClient` da feature
`cache`; os traits (`RoutingBackend`, `GeocodingBackend`, `GeocodeCacheStore`),
`InMemoryGeocodeCacheStore`, `CachedGeocodingBackend`, `cep_to_coordinate` e
`resolve_br_coordinate` compilam só com `geo`.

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

## Grade decimal

`generate_grid` cobre uma caixa com células de passo fixo
(`10^-decimal_places` graus; o padrão, `DEFAULT_GRID_DECIMAL_PLACES = 2`, dá
cerca de 1,11 km por passo de latitude). Cada `GridCellSchema` guarda dois
`GridDecimal`, decimais exatos como o `Decimal` do Python: andar pela caixa
não acumula erro de float, e a célula serve de chave de `HashMap`/`HashSet`
para deduplicar ou fazer cache por região.

```rust
use std::collections::HashSet;

use tempest_rust_sdk::geo::{
    BoundingBox, Coordinate, GridCellSchema, cell_for, generate_grid, neighbor_cells, round_to_grid,
};

let caixa = BoundingBox {
    min_latitude: -23.56,
    max_latitude: -23.54,
    min_longitude: -46.64,
    max_longitude: -46.62,
};
let celulas: Vec<GridCellSchema> = generate_grid(&caixa, 2).unwrap();
assert_eq!(celulas.len(), 9);

let paulista = cell_for(&Coordinate::new(-23.5505, -46.6333), 2).unwrap();
assert_eq!(paulista.latitude.to_string(), "-23.55");
assert_eq!(serde_json::to_string(&paulista).unwrap(), r#"{"latitude":"-23.55","longitude":"-46.63"}"#);

let vistas: HashSet<GridCellSchema> = celulas.into_iter().collect();
assert!(vistas.contains(&paulista));
assert_eq!(neighbor_cells(&paulista, 2).unwrap().len(), 9);

assert_eq!(round_to_grid(2.675, 2).unwrap().to_string(), "2.68");
assert_eq!(round_to_grid(-0.004, 2).unwrap().to_string(), "0.00");
```

O arredondamento é *half up* sobre o texto do float (`2.675` vira `2.68`,
não `2.67`), e `-0.00` vira `0.00`. Como no Python, a célula serializa os
dois números como texto (`"-23.55"`), e o `GridCellSchema` aceita na entrada
inteiro, float ou texto, com os erros do Pydantic. Perto dos polos e do
antimeridiano, `neighbor_cells` omite o vizinho fora de `[-90, 90]` /
`[-180, 180]` em vez de dar a volta.

!!! note "28 dígitos"
    O `Decimal` do Python trabalha com 28 dígitos. Uma resolução que pede mais
    do que isso (`-23.5505` com 27 casas) é `GridError::InvalidOperation`,
    onde o Python levanta `decimal.InvalidOperation`.

## Estimativa de viagem offline

Sem servidor de rota, `estimate_travel` estima a viagem pela distância em
linha reta vezes o fator de circuidade (`1.3`), a 50 km/h, escalada pelo
fator do modo (`DEFAULT_MODE_DURATION_FACTORS`: ônibus `1.6`, bicicleta
`3.3`, a pé `10.0`). `estimate_route_through` faz o mesmo trecho a trecho.

```rust
use tempest_rust_sdk::geo::{
    Coordinate, EstimateRouteThroughOptions, EstimateTravelOptions, TravelModeEnum,
    estimate_route_through, estimate_travel,
};

let sao_paulo = Coordinate::new(-23.5505, -46.6333);
let campinas = Coordinate::new(-22.9056, -47.0608);
let rio = Coordinate::new(-22.9068, -43.1729);

let carro = estimate_travel(&sao_paulo, &rio, TravelModeEnum::Car, &EstimateTravelOptions::default()).unwrap();
assert_eq!(carro.source, "heuristic");
assert_eq!(carro.distance_km.round(), 469.0);

let fatores = [(TravelModeEnum::Bus, 1.2)];
let opcoes = EstimateRouteThroughOptions {
    with_geometry: true,
    mode_duration_factors: Some(&fatores),
    ..EstimateRouteThroughOptions::default()
};
let rota = estimate_route_through(&[campinas, sao_paulo, rio], TravelModeEnum::Bus, &opcoes).unwrap();
assert_eq!(rota.legs.len(), 2);
assert_eq!(rota.geometry.len(), 3);

let erro = estimate_route_through(&[rio], TravelModeEnum::Car, &EstimateRouteThroughOptions::default());
assert_eq!(erro.unwrap_err().to_string(), "a route needs at least two points");
```

`TravelEstimate`, `RouteThroughResult` e `DistanceMatrix` são os schemas que
o roteamento também vai devolver; o contrato compara os números pelos bits
do `f64`.

## Onde a linha está: `BrLocationSchema` e `BrLocationMixin`

`BrLocationSchema` confere cidade e estado na borda da API: cidade que o
estado não tem é um `value_error` na raiz (`422` numa rota), e a válida
volta com a grafia oficial e o código do IBGE.

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::geo::BrLocationSchema;

let lugar = BrLocationSchema::model_validate(&json!({"city": "niteroi", "state": "RJ"})).unwrap();
assert_eq!(lugar.city, "Niterói");
assert_eq!(lugar.city_ibge_code, Some(3303302));
assert!(BrLocationSchema::model_validate(&json!({"city": "Recife", "state": "SP"})).is_err());
```

Com a feature `db`, `#[model(..., br_location)]` põe na tabela as colunas
`city`, `state` e `city_ibge_code` (o `BRLocationMixin` do Python) e
implementa `BrLocationMixin`: `set_br_location` grava a cidade conferida,
`clear_br_location` apaga, `br_municipality` lê o registro do município. A
`br_location_distribution` conta as linhas por estado e por cidade em três
`GROUP BY`; é o que o [mapa de localização do admin](admin.md) desenha.

## Busca por raio: `GeoPointMixin` e `GeoRepositoryMixin`

Com a feature `db`, `#[model(..., geo_point)]` põe na tabela as colunas
`latitude` e `longitude` (`f64`, não nulas; o `GeoPointMixin` do Python),
implementa `GeoPointMixin` e dá `Model::coordinate`. O índice composto
`ix_<tabela>_lat_lon` sai de `geo_point_index`.

`GeoRepositoryMixin` vem implementado em todo `BaseRepository`:

- `nearby` filtra a caixa do raio em SQL e refina e ordena pela distância
  exata em Rust;
- `paginate_nearby` faz tudo no banco (distância, raio, ordem, contagem e
  página) com `haversine_distance_sql` e devolve `NearbyMatch` com a
  distância que o banco calculou. Empate na distância desempata por `id`.

```rust
use sea_orm::entity::prelude::*;
use sea_orm::{ActiveValue, DbBackend, Schema as TableSchema};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::geo::{
    Coordinate, GeoRepositoryMixin, NearbyOptions, PaginateNearbyOptions, geo_point_index,
};

mod lojas {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "StoreModel", geo_point)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "lojas")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

#[tokio::main]
async fn main() {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.unwrap();
    let db = manager.connection().unwrap();
    db.execute(&TableSchema::new(DbBackend::Sqlite).create_table_from_entity(lojas::Entity))
        .await
        .unwrap();
    db.execute(&geo_point_index::<lojas::Entity>()).await.unwrap();
    for (nome, lat, lon) in [("Sé", -23.5505, -46.6333), ("Paulista", -23.5614, -46.6559), ("Rio", -22.9068, -43.1729)] {
        lojas::ActiveModel {
            name: ActiveValue::Set(nome.to_owned()),
            latitude: ActiveValue::Set(lat),
            longitude: ActiveValue::Set(lon),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }

    let repo = BaseRepository::<lojas::Entity>::new(&db);
    let se = Coordinate::new(-23.5505, -46.6333);
    let perto = repo.nearby(&se, 10.0, NearbyOptions::default()).await.unwrap();
    assert_eq!(perto.iter().map(|loja| loja.name.as_str()).collect::<Vec<_>>(), ["Sé", "Paulista"]);

    let pagina = repo.paginate_nearby(&se, 10.0, PaginateNearbyOptions::default()).await.unwrap();
    assert_eq!(pagina.total, 2);
    assert!((pagina.items[1].distance_km - 2.603).abs() < 0.001);
}
```

`haversine_distance_sql` usa só `sin`, `cos`, `asin` e `sqrt`, sem PostGIS.
O PostgreSQL tem as quatro; o SQLite só com `SQLITE_ENABLE_MATH_FUNCTIONS`,
e o SQLite que o `sqlx-sqlite` embute vem sem. Para o `paginate_nearby` no
SQLite, ligue a opção na compilação do SQLite, no `.cargo/config.toml` da
aplicação:

```toml
[env]
LIBSQLITE3_FLAGS = "-DSQLITE_ENABLE_MATH_FUNCTIONS"
```

Sem ela, a consulta falha com `no such function: sqrt`. O `nearby` não
precisa: a distância dele é calculada em Rust.

Com PostgreSQL e a extensão PostGIS, `PostGisRepositoryMixin::nearby` faz
o raio e a ordem com `ST_DWithin` / `ST_Distance` sobre as mesmas colunas.
O nome das colunas é conferido contra o modelo antes de entrar no SQL; o
centro e o raio vão como parâmetros.

## Roteamento (OSRM), geocodificação (Nominatim) e cache

Com a feature `http`, `OsrmBackend` implementa `RoutingBackend` (`route`,
`route_through`, `matrix`) contra qualquer servidor OSRM usando o `HttpClient`
injetado pelo chamador, e `NominatimBackend` implementa `GeocodingBackend`
(`geocode`, `reverse`) contra qualquer servidor Nominatim (`format=jsonv2`,
`addressdetails=1`, cabeçalhos `User-Agent` e `Accept-Language`, filtros
`countrycodes` e `featureType`).

`CachedGeocodingBackend` envolve qualquer `GeocodingBackend` com um
`GeocodeCacheStore` (`InMemoryGeocodeCacheStore` no processo ou, com a feature
`cache`, `RedisGeocodeCacheStore` sobre `AsyncRedisManager::client_proxy`):

- `reverse` arredonda a coordenada para `precision` casas (padrão `3`, ~111 m,
  colapsando `-0.0` em `0.0`) **antes** de montar a chave e antes de chamar o
  backend — o GPS exato não sai do processo;
- `geocode` usa a chave `<prefix>:search:v1:<sha256>` sobre a consulta sem
  espaços nas pontas e em `casefold`, sem gravar o texto buscado na chave;
- qualquer falha de leitura ou escrita no store é logada em `WARN` e degrada
  para *miss*; só o erro do backend envolvido sobe ao chamador.

```rust
use std::sync::Arc;

use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::geo::{
    CachedGeocodingBackend, CachedGeocodingBackendOptions, Coordinate, InMemoryGeocodeCacheStore,
    NominatimBackend, NominatimBackendOptions, OsrmBackend, OsrmBackendOptions,
    RedisGeocodeCacheStore, RedisGeocodeCacheStoreOptions, ResolveBrCoordinateOptions,
    resolve_br_coordinate,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let http = HttpClient::new(HttpClientOptions::default()).unwrap();

let osrm = OsrmBackend::new(http.clone(), OsrmBackendOptions::default()).unwrap();
assert_eq!(osrm.max_points(), 500);

let nominatim = Arc::new(NominatimBackend::new(
    http,
    NominatimBackendOptions {
        user_agent: "meu-servico/1.0".to_owned(),
        language: Some("pt-BR".to_owned()),
        country_codes: Some(vec!["BR".to_owned()]),
        ..NominatimBackendOptions::default()
    },
));
assert_eq!(nominatim.country_codes(), Some("br"));

let memoria = Arc::new(InMemoryGeocodeCacheStore::new());
let cached = CachedGeocodingBackend::new(
    nominatim,
    memoria,
    CachedGeocodingBackendOptions::default(),
);
assert_eq!(cached.precision(), 3);

let redis = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
let redis_store = RedisGeocodeCacheStore::new(
    redis.client_proxy(),
    RedisGeocodeCacheStoreOptions {
        prefix: "app:".to_owned(),
    },
);
assert_eq!(redis_store.prefix(), "app:");

let centroide = resolve_br_coordinate(None, "sp", &ResolveBrCoordinateOptions::default()).await;
assert_eq!(centroide, Some(Coordinate::new(-22.2, -48.7)));
# });
```

`cep_to_coordinate` resolve um CEP via qualquer `GeocodingBackend`, e
`resolve_br_coordinate` tenta em cascata CEP (em `address` ou `complement`) →
endereço completo (`"address, city, UF, country"`) → centroide da UF,
engolindo falhas do geocodificador em `WARN`.

## Pedido de viagem em português: `parse_trip_intent`

`parse_trip_intent` lê o que o passageiro digitou ou falou e devolve origem,
destino, data e período do dia, sem modelo e sem rede.

```rust
use chrono::NaiveDate;
use tempest_rust_sdk::geo::{
    TripCityIndex, TripRoleEnum, build_trip_city_index, municipality_by_name, parse_trip_intent,
};

let today = NaiveDate::from_ymd_opt(2026, 10, 14).unwrap();
let country = TripCityIndex::country();

let intent = parse_trip_intent("quero ir de teresinha pra Sobrau sexta de manhã", today, country);
assert_eq!(intent.origin.unwrap().name(), Some("Teresina"));
assert_eq!(intent.destination.unwrap().name(), Some("Sobral"));
assert_eq!(intent.departure_date.unwrap().to_string(), "2026-10-16");
assert_eq!(intent.period, Some("manha"));

let now = parse_trip_intent("picos teresina agora mesmo", today, country);
assert!(now.departure_now);
assert_eq!(now.departure_date, Some(today));

let served = [("Teresina", "PI"), ("Picos", "PI"), ("Sobral", "CE")]
    .into_iter()
    .filter_map(|(name, uf)| municipality_by_name(name, uf, None).ok().flatten());
let index = build_trip_city_index(served);
let outside = parse_trip_intent("de Teresina pra Natal amanhã", today, &index);
assert_eq!(outside.destination, None);
assert_eq!(outside.unrecognized[&TripRoleEnum::Destination], "natal");
```

- **Erro de fala transcrita.** `"teresinha"` casa por semelhança, `"Sobrau"`
  por chave fonética (`vocalized_key`: o "l" de fim de sílaba que se fala
  "u") e `"pedro segundo"` pelo numeral romano dito por extenso.
- **Homônimo.** `"Batalha"` existe no PI e em AL: os dois voltam em
  `CityMention::candidates`, `resolved()` é `None` e a decisão é do app.
  `"Batalha no Piauí"` resolve.
- **Data que não existe** (`"30/02"`) volta em `unresolved_date`, para
  perguntar em vez de buscar sem data.
- **Sair agora.** `"agora"`, `"já"`, `"o quanto antes"` ligam
  `departure_now` e põem a data de hoje; uma data dita na frase ganha.

!!! tip "Só as cidades que você atende"
    Monte o índice com `build_trip_city_index` uma vez e reaproveite. Cidade
    real fora dele volta em `unrecognized`. `TripCityIndex::country()` é o
    país inteiro, montado no primeiro uso; nele, uma palavra minúscula solta
    só vira cidade quando a frase é só cidades (`"estou feliz"` não é Feliz,
    RS).

As palavras que o parser conhece são constantes de
`tempest_rust_sdk::geo::trip_vocabulary`.

## Posição ao vivo: `LivePositionStore` e `make_live_position_router`

Motorista dirigindo, passageiros acompanhando no mapa. Quem se move **envia**
a posição; o serviço **limita** a frequência e guarda **só a última** no
Redis; ela chega **apenas a quem pode ver**, por SSE. Pede as features `geo`,
`cache` e `sse` (mais `http` para a ETA pelo OSRM):

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::exceptions::{AppError, ForbiddenException};
use tempest_rust_sdk::geo::{
    Coordinate, LivePositionDelivery, LivePositionEta, LivePositionRouterOptions,
    LivePositionStore, LivePositionStoreOptions, OsrmBackend, OsrmBackendOptions,
    make_live_position_router,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::sse::{SseBroker, SseBrokerOptions};

let redis = AsyncRedisManager::new("redis://localhost:6379/0");
let osrm = OsrmBackend::new(
    HttpClient::new(HttpClientOptions::default()).unwrap(),
    OsrmBackendOptions::default(),
)
.unwrap();

let store = LivePositionStore::new(
    redis.client_proxy(),
    LivePositionStoreOptions {
        key_prefix: "rides:live".to_owned(),
        delivery: Some(LivePositionDelivery {
            broker: SseBroker::new(SseBrokerOptions::default()),
            audience: Arc::new(|_ride_id| {
                Box::pin(async { Ok(vec!["ana".to_owned(), "bruno".to_owned()]) })
            }),
            eta: Some(LivePositionEta {
                targets: Arc::new(|_ride_id| {
                    Box::pin(async {
                        Ok(BTreeMap::from([("ana".to_owned(), Coordinate::new(-5.0381, -42.4608))]))
                    })
                }),
                routing: Some(Arc::new(osrm)),
            }),
        }),
        ..Default::default()
    },
)
.unwrap();

let app: Router = make_live_position_router(
    store.clone(),
    Arc::new(|parts: &Parts, ride_id: String| {
        let driver = parts.headers.get("x-user-id").is_some_and(|id| id == "driver-1");
        Box::pin(async move {
            if driver && ride_id == "ride-42" {
                Ok(())
            } else {
                Err(AppError::from(ForbiddenException::default()))
            }
        })
    }),
    Arc::new(|_parts: &Parts, ride_id: String| Box::pin(async move { Ok(ride_id == "ride-42") })),
    &LivePositionRouterOptions { prefix: "/api/rides".to_owned(), ..Default::default() },
);
# let _ = app;
# });
```

O app ganha `POST /api/rides/{channel_id}/position`, com o corpo
`LivePositionSchema` (`lat`, `lng`, `accuracy_m`, `speed_kmh`, `heading`,
`recorded_at`). Quando a viagem termina, chame `store.clear("ride-42")`: ele
apaga a posição e avisa o público com `live_position_cleared`.

- **O que é recusado.** `publish` devolve `false`, nesta ordem, para posição
  que não é mais nova que a guardada, que chegou antes de
  `min_interval_seconds` (5 s) ou que andou menos de `min_distance_m`
  (10 m). A recusada por distância **renova o TTL**: motorista parado no
  ponto não some do mapa.
- **Quem recebe.** `broker` e `audience` só existem juntos, em
  `LivePositionDelivery`: "mandar para todo mundo por esquecimento" não
  compila. Devolva ids de usuário, que são os canais padrão do
  `make_sse_router`.
- **ETA de cada um.** Todos os pontos vão numa requisição só ao `matrix`. Sem
  `routing`, ou se ele falhar, a conta sai do `estimate_travel`, com
  `source: "heuristic"`. Quem está em `targets` e não em `audience` é
  ignorado.
- **As respostas.** `authorize` recusa com o erro dela (`403`);
  `channel_active` em `false` dá `409` e nada é guardado. O sucesso é só
  `{"accepted": true | false}`.

!!! warning "`recorded_at` precisa de fuso"
    Data sem fuso, ou mais de 30 s no futuro
    (`LIVE_POSITION_MAX_CLOCK_SKEW`), é `422`. O valor é guardado e enviado em
    UTC (`Z`); o Python mantém o offset que o aparelho mandou. O instante é o
    mesmo.

!!! tip "Vários workers"
    Dê ao `SseBroker` um `pubsub` e um `channel_prefix` seu, e rode
    `broker.run()` na subida do app. O store não muda.

## Rede viária e casamento de GPS: `RoadGraph` e `match_to_roads`

O GPS erra alguns metros e cai na calçada ou na rua do lado. `match_to_roads`
põe o rastro inteiro nas ruas por onde ele passou (Newson & Krumm, 2009), num
`RoadGraph` montado de um recorte do OpenStreetMap:

```rust
use serde_json::json;
use tempest_rust_sdk::geo::{
    Coordinate, OsmHighways, ROAD_MATCH_DEFAULTS, match_to_roads, road_graph_from_osm_json,
};

let extract = json!({"elements": [
    {"type": "node", "id": 1, "lat": -5.0900, "lon": -42.8000},
    {"type": "node", "id": 2, "lat": -5.0900, "lon": -42.7980},
    {"type": "node", "id": 3, "lat": -5.0880, "lon": -42.7980},
    {"type": "way", "id": 10, "nodes": [1, 2], "tags": {"highway": "primary", "name": "Av. Sul"}},
    {"type": "way", "id": 11, "nodes": [2, 3], "tags": {"highway": "residential"}},
]});
let graph = road_graph_from_osm_json(&extract, OsmHighways::Drivable).unwrap();

let trace = [
    Coordinate::new(-5.09004, -42.7995),
    Coordinate::new(-5.08997, -42.7985),
    Coordinate::new(-5.08900, -42.79796),
];
let result = match_to_roads(&trace, &graph, &ROAD_MATCH_DEFAULTS, None).unwrap();

let driven: Vec<&str> = result.routes[0]
    .edges
    .iter()
    .filter_map(|step| step.edge.id.as_deref())
    .collect();
assert_eq!(driven, ["way/10:0", "way/11:0"]);
assert_eq!(result.matches[0].unwrap().edge.data["name"], "Av. Sul");
```

- **De onde vem o recorte.** `road_graph_from_osm_json` lê a resposta do
  Overpass (`way["highway"](bbox); (._;>;); out;`) ou um `FeatureCollection`
  GeoJSON. `load_road_graph` lê do disco e guarda até 8 grafos em memória.
- **Que ruas entram.** `OsmHighways::Drivable` (padrão) são as de carro;
  `All` e `Only(&["footway"])` mudam o filtro. Mão única segue o `oneway`.
- **O que volta.** `matches` tem um item por ponto, na ordem (`None` sem rua
  por perto), e `routes` tem as arestas na ordem do trajeto, com as que
  ficaram entre dois pontos. `breaks` conta quantas vezes a cadeia recomeçou.
- **Pontos espaçados.** Com um ponto a cada 5 a 30 s, passe os horários
  (segundos desde a época) no último argumento: o desvio permitido cresce com
  o intervalo.

!!! tip "Monte uma vez, use em toda requisição"
    Montar o grafo é a parte cara. Guarde-o num `Arc` e rode o casamento de
    rastro longo em `tokio::task::spawn_blocking`: é conta de CPU.

O formato de `RoadGraph::to_dict` é o do `createRoadGraph` do
`tempest-react-sdk`, então o app casa contra o mesmo grafo do servidor.

## Trânsito da frota: `TrafficAggregator`

As mesmas posições ao vivo respondem "como está o trânsito agora": a
velocidade mediana de cada trecho, nos últimos minutos. Rastro de GPS é dado
pessoal, então as regras de privacidade (LGPD) são código. O exemplo põe
cinco ônibus na mesma avenida (features `geo` e `api`):

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::Router;
use axum::http::request::Parts;
use chrono::DateTime;
use tempest_rust_sdk::exceptions::{AppError, ForbiddenException};
use tempest_rust_sdk::geo::{
    Coordinate, InMemoryTrafficSnapshotStore, LivePositionSchema, MatchQualityOptions, RoadEdge,
    RoadGraph, TrafficAggregator, TrafficAggregatorOptions, TrafficPrivacy, TrafficRouterOptions,
    make_traffic_router,
};

let nodes = (0..31).map(|n| Coordinate::new(-5.09, -42.80 + 0.0009 * f64::from(n))).collect();
let blocks = (0..30)
    .map(|n| RoadEdge { id: Some(format!("way/100:{n}")), ..RoadEdge::new(n, n + 1) })
    .collect();
let graph = Arc::new(RoadGraph::new(nodes, blocks, true).unwrap());

let store = Arc::new(InMemoryTrafficSnapshotStore::new());
let now = Arc::new(AtomicI64::new(1_793_534_400));
let reading = Arc::clone(&now);
let traffic = TrafficAggregator::new(
    Arc::clone(&graph),
    TrafficAggregatorOptions {
        privacy: TrafficPrivacy { min_devices: 5, ..Default::default() },
        quality: Some(MatchQualityOptions::default()),
        store: Some(store.clone()),
        clock: Arc::new(move || reading.load(Ordering::SeqCst) as f64),
        ..Default::default()
    },
)
.unwrap();

for bus in 0..5 {
    for second in 0..200_i32 {
        let at = 1_793_534_400 + i64::from(second);
        now.store(at, Ordering::SeqCst);
        let position = LivePositionSchema {
            lat: -5.09,
            lng: -42.80 + 0.00009 * f64::from(second),
            accuracy_m: Some(5.0),
            speed_kmh: None,
            heading: None,
            recorded_at: DateTime::from_timestamp(at, 0).unwrap(),
        };
        traffic.add_position(&format!("bus-{bus}"), &position, None).unwrap();
    }
    traffic.end_trip(&format!("bus-{bus}"));
    let snapshot = traffic.flush().await.unwrap();
    assert_eq!(snapshot.edges.is_empty(), bus < 4);
}

let app: Router = make_traffic_router(
    store,
    Arc::new(|parts: &Parts| {
        let ops = parts.headers.get("x-user-id").is_some_and(|id| id == "ops");
        Box::pin(async move {
            if ops { Ok(()) } else { Err(AppError::from(ForbiddenException::default())) }
        })
    }),
    &TrafficRouterOptions { graph: Some(graph), prefix: "/api/traffic".to_owned() },
);
# let _ = app;
# });
```

Com quatro ônibus nada sai; com o quinto, os trechos do meio da avenida
aparecem. O app lê com `GET /api/traffic` e a caixa na query
(`min_latitude`, `max_latitude`, `min_longitude`, `max_longitude`).

- **Começo e fim cortados.** O que está a menos de `trim_radius_m` (200 m) da
  origem ou do fim da viagem nunca é somado.
- **k-anonimato.** Um trecho só sai com `min_devices` (5) aparelhos distintos
  na janela. Menos de 2 é recusado.
- **Nenhum rastro nem id guardado.** As posições ficam na memória até serem
  somadas ou descartadas; o id vira um HMAC com sal que troca a cada janela.
- **Quem chama o quê.** `add_position` em toda posição, `end_trip` quando a
  viagem acaba e `flush` a cada 30 a 60 s: ele salva o retrato no store e,
  com `delivery` (feature `sse`), avisa o público com `traffic_updated`.
- **Vários workers.** Leia o retrato de um `RedisTrafficSnapshotStore`
  (feature `cache`), mas mande todas as posições para um agregador só: cada
  um conta apenas os aparelhos que vê.
- **Posição ao vivo.** `LivePositionRouterOptions::traffic` entrega ao
  agregador cada posição que o `make_live_position_router` recebe.
- **Tiles.** Com `graph`, `GET <prefix>/graph` devolve as ruas da caixa, com
  os mesmos ids do trânsito.

!!! tip "Frota grande"
    `process` é conta de CPU. Rode-o em `tokio::task::spawn_blocking` antes
    do `flush`, e o `flush` acha pouco a fazer.

### O casamento funciona nesta frota?

Com `quality`, o agregador mede no mesmo casamento: quebras por 1000
posições, distância até a rua (mediana e p90), fração casada e inferida,
intervalo entre pontos e trocas para uma rua paralela. Só sai o agregado de
uma janela fechada (1 h por padrão), também com k aparelhos.

`make_match_quality_router` serve o último retrato ao lado de duas medições de
referência (`match_quality_references`). Ele é separado para você dar um
`authorize` mais restrito. `dimensions` divide a medida por algo grosso, como
o sistema do aparelho; grupo pequeno é somado em `other`, para ninguém sair
por subtração.

## Ruas que o mapa não tem: `OffRoadDensity`

A frota passa por ruas que o OpenStreetMap ainda não desenhou. Dê um
`OffRoadDensity` ao agregador: ele conta, numa grade de 5 m, as posições já
cortadas que caíram a mais de 20 m de qualquer rua. No exemplo, cinco ônibus
usam uma travessa que não está no grafo (feature `geo`):

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::DateTime;
use tempest_rust_sdk::geo::{
    Coordinate, InferRoadCandidatesOptions, LivePositionSchema, OffRoadDensity,
    OffRoadDensityOptions, RoadEdge, RoadGraph, TrafficAggregator, TrafficAggregatorOptions,
    infer_road_candidates, road_candidates_geojson,
};

let at = |x: f64, y: f64| Coordinate::new(-5.09 + y / 111_195.0, -42.80 + x / 110_757.0);
let graph = RoadGraph::new(
    vec![at(0.0, 0.0), at(600.0, 0.0), at(0.0, 600.0), at(600.0, 600.0)],
    vec![RoadEdge::new(0, 1), RoadEdge::new(2, 3)],
    true,
)
.unwrap();

let density = Arc::new(
    OffRoadDensity::new(at(0.0, 0.0), OffRoadDensityOptions::default()).unwrap(),
);
let now = Arc::new(AtomicI64::new(1_793_534_400));
let reading = Arc::clone(&now);
let traffic = TrafficAggregator::new(
    Arc::new(graph),
    TrafficAggregatorOptions {
        density: Some(Arc::clone(&density)),
        clock: Arc::new(move || reading.load(Ordering::SeqCst) as f64),
        ..Default::default()
    },
)
.unwrap();

for bus in 0..5 {
    for second in 0..=120_i32 {
        let driven = 10.0 * f64::from(second);
        let point = if driven <= 300.0 {
            at(driven, 0.0)
        } else if driven <= 900.0 {
            at(300.0, driven - 300.0)
        } else {
            at(driven - 600.0, 600.0)
        };
        let time = 1_793_534_400 + i64::from(second);
        now.store(time, Ordering::SeqCst);
        let position = LivePositionSchema {
            lat: point.latitude,
            lng: point.longitude,
            accuracy_m: None,
            speed_kmh: None,
            heading: None,
            recorded_at: DateTime::from_timestamp(time, 0).unwrap(),
        };
        traffic.add_position(&format!("bus-{bus}"), &position, None).unwrap();
    }
    traffic.end_trip(&format!("bus-{bus}"));
}

now.fetch_add(86_400, Ordering::SeqCst);
traffic.process();
let options = InferRoadCandidatesOptions::default();
let roads = infer_road_candidates(&density, traffic.graph(), &options);
assert_eq!(roads.len(), 1);
assert!((roads[0].length_m - 600.0).abs() < 10.0);

let review = serde_json::to_string(&road_candidates_geojson(&roads)).unwrap();
assert!(review.contains("LineString"));
```

- **A mesma proteção.** Uma célula só é gravada quando o bloco de 25 m dela
  teve k aparelhos distintos no mesmo dia. Até lá são hashes com o sal do dia,
  apagados quando ele acaba. Por isso o exemplo avança o relógio.
- **O que dá para guardar.** `to_dict` tem só `points` e `devices` por célula.
  Guarde-o e volte com `from_dict`: o que está em memória some no restart.
- **De célula a linha.** `infer_road_candidates` afina a mancha até uma linha,
  corta nos cruzamentos e liga as pontas à rua mais próxima (até 40 m). Só sai
  a linha com pelo menos 80% do comprimento longe de toda rua.

!!! warning "Candidata não é rua"
    Nada entra no grafo sozinho: toda `RoadCandidateSchema` sai com
    `status: "candidate"`. Revise o `road_candidates_geojson` no JOSM ou no
    QGIS antes de aceitar.

## O que há por perto: `PlacesBackend`

Farmácia, padaria, posto: o OpenStreetMap responde de graça, pela API
Overpass. O serviço depende só do trait `PlacesBackend`, e o
`OverpassPlacesBackend` (features `geo` e `http`) é uma das fontes:

```rust
# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
use tempest_rust_sdk::geo::{
    Coordinate, OverpassPlacesBackend, OverpassPlacesBackendOptions, PlaceSchema, PlacesBackend,
    PlacesError, parse_overpass_places,
};

async fn names(places: &dyn PlacesBackend, here: Coordinate) -> Result<Vec<String>, PlacesError> {
    let found = places.search_nearby(&here, 800).await?;
    Ok(found.into_iter().map(|place| place.name).collect())
}

let overpass = OverpassPlacesBackend::new(
    "myapp/1.0 (https://myapp.example.com)",
    OverpassPlacesBackendOptions {
        amenity_types: vec!["pharmacy".to_owned(), "hospital".to_owned()],
        ..Default::default()
    },
)
.unwrap();
let search = names(&overpass, Coordinate::new(-5.0892, -42.8019));
# drop(search);

let payload = serde_json::json!({
    "elements": [{
        "type": "node", "id": 101, "lat": -5.0892, "lon": -42.8019,
        "tags": {"name": "Farmácia Central", "amenity": "pharmacy", "addr:city": "Teresina"},
    }],
});
let places: Vec<PlaceSchema> = parse_overpass_places(payload.as_object().unwrap());
assert_eq!(places[0].external_id, "node/101");
assert_eq!(places[0].categories, ["pharmacy"]);

let refused = OverpassPlacesBackend::new("curl/8.0", OverpassPlacesBackendOptions::default());
assert!(refused.is_err());
# });
```

- **Identifique o app.** O `user_agent` é obrigatório. O servidor público
  recusa `curl`, `python-httpx` e parecidos com `406`; aqui eles nem passam do
  `new`.
- **O que é buscado.** Lojas (`shop`) e os `amenity_types` que você listar, só
  as que têm nome. Sem a opção, vão os 20 tipos de
  `DEFAULT_OVERPASS_AMENITY_TYPES`.
- **Três buscas.** Por raio (`search_nearby`), por retângulo (`search_bbox`) e
  todas as tags de um elemento (`fetch_tags("node/101")`).
- **Servidor ocupado.** `429`, `502`, `503` e `504` são tentados três vezes. Se
  continuar, vem `PlacesError::Status`. Com o seu próprio `client`, valem as
  tentativas e o circuit breaker dele.

Google Places e o scraper do Google Maps são o mesmo `PlacesBackend`: veja
[Lugares](places.md).

!!! tip "Servidor público é cortesia"
    O `overpass-api.de` é compartilhado e limita quem abusa. Guarde as
    respostas, ou aponte `base_url` para um servidor seu.

## Recapitulando

- `haversine_km` e a geometria dão o mesmo `f64` que o Python.
- `encode_polyline` / `decode_polyline` leem a geometria do OSRM.
- Os municípios do IBGE estão no crate, com busca tolerante a erro e em
  texto livre.
- `render_br_map_svg` desenha o Brasil por estado, sem rede.
- `generate_grid` e `GridCellSchema` dão as mesmas células decimais do
  Python; `estimate_travel` estima a viagem sem servidor de rota.
- `OsrmBackend`, `NominatimBackend`, `CachedGeocodingBackend` (memória ou
  Redis), `cep_to_coordinate` e `resolve_br_coordinate` fecham roteamento e
  geocodificação sem API paga.
- `parse_trip_intent` lê origem, destino, data e período de uma frase.
- `LivePositionStore` guarda a última posição e a entrega só ao público que o
  serviço nomeia; `make_live_position_router` a recebe.
- `RoadGraph` guarda a rede viária do OpenStreetMap, e `match_to_roads` põe um
  rastro de GPS nas ruas por onde passou.
- `TrafficAggregator` transforma as posições em velocidade por trecho, só com
  k aparelhos; `make_traffic_router` e `make_match_quality_router` a servem.
- `OffRoadDensity` conta onde a frota anda fora do mapa, e
  `infer_road_candidates` vira isso em linhas para revisão humana.
- `OverpassPlacesBackend` acha lojas e serviços por perto no OpenStreetMap,
  atrás do trait `PlacesBackend`.
- `BrLocationSchema` e `#[model(br_location)]` guardam a cidade conferida, e
  `br_location_distribution` conta por estado e cidade.
- `#[model(geo_point)]` guarda o ponto, e `nearby` / `paginate_nearby`
  buscam por raio em qualquer banco; `PostGisRepositoryMixin` usa o PostGIS.
