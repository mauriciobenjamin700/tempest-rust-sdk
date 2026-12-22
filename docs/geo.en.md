# Geolocation: distance, routing, geocoding and the map of Brazil

`tempest_rust_sdk::geo` ports `tempest_fastapi_sdk.geo` 1.0.0 with no paid
API: spherical math, the polyline codec, the 5571 IBGE municipalities, the map
of Brazil by state as SVG, the decimal grid, offline travel estimates, the
radius search in the database, OSRM routing, Nominatim geocoding, in-memory or
Redis caching, and Brazilian CEP/address resolution. What touches a database
also needs the `db` feature. It sits behind the `geo` feature, the same name as
the Python extra:

```toml
tempest-rust-sdk = { version = "0.2", features = ["geo"] }
```

The HTTP clients (`OsrmBackend`, `NominatimBackend`) reuse `HttpClient` behind
the `http` feature, and `RedisGeocodeCacheStore` reuses `RedisClient` behind
the `cache` feature; the traits (`RoutingBackend`, `GeocodingBackend`,
`GeocodeCacheStore`), `InMemoryGeocodeCacheStore`, `CachedGeocodingBackend`,
`cep_to_coordinate` and `resolve_br_coordinate` compile with `geo` alone.

The states (`UfEnum`, `RegionEnum`, `list_states`, `normalize_uf`) live in
`tempest_rust_sdk::locations`, the port of `utils.locations`, and compile in
every build.

## Distance and geometry

`haversine_km` is the straight-line distance on the sphere. The other
helpers use the same sphere (IUGG mean radius, `EARTH_RADIUS_KM`), decimal
degrees and kilometres.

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

let north = destination_point(&sao_paulo, 0.0, 10.0);
assert!(north.latitude > sao_paulo.latitude);

let area = bounding_box(&sao_paulo, 50.0).unwrap();
assert!(area.contains(&sao_paulo));

let cities = [rio, brasilia];
let close = within_radius(&sao_paulo, cities, 400.0, |point| *point);
assert_eq!(close, [rio]);
let first = nearest(&sao_paulo, cities, 1, |point| *point).unwrap();
assert_eq!(first, [rio]);

assert!(path_length_km(&[sao_paulo, rio, brasilia]) > 1000.0);
```

`within_radius` and `nearest` take any item: Python's `key` becomes the
closure that reads the coordinate (`|point| *point` for a list of
coordinates). `point_in_polygon` and `polygon_area_km2` take the ring
without repeating the first vertex.

!!! note "Bit for bit"
    The contract compares every distance, bearing and projected point by
    the bits of the `f64`. `path_length_km` adds up like Python 3.12+'s
    `sum()`, which compensates the rounding (Neumaier), not left to right.

## Polyline

The format OSRM and Google use for a route's geometry. `precision` is `5`
for the Google and OSRM default and `6` for `polyline6`.

```rust
use tempest_rust_sdk::geo::{Coordinate, DEFAULT_POLYLINE_PRECISION, decode_polyline, encode_polyline};

let route = [Coordinate::new(38.5, -120.2), Coordinate::new(40.7, -120.95)];
let encoded = encode_polyline(&route, DEFAULT_POLYLINE_PRECISION);
assert_eq!(encoded, "_p~iF~ps|U_ulLnnqC");
assert_eq!(decode_polyline(&encoded, 5).unwrap(), route);
assert!(decode_polyline("_p~iF", 5).is_err());
```

## Municipalities

The 5571 IBGE municipalities ship in the crate, with code, official name,
state, seat coordinate and capital flag. Lookup is lexical
(`tempest_rust_sdk::text`): it takes typos, nicknames (`"bh"`, `"sampa"`)
and the Federal District's administrative regions, which point at Brasília.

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

let similar = search_municipalities("sao paolo", SearchMunicipalitiesOptions::default()).unwrap();
assert_eq!(similar[0].municipality.ibge_code, 3550308);

let found = find_municipalities_in_text(
    "moro em sao jose dos campos - sp",
    FindMunicipalitiesInTextOptions::default(),
)
.unwrap();
assert_eq!(found[0].municipality.name, "São José dos Campos");
assert!(found[0].uf_confirmed);

let error = resolve_br_municipality("Atlantis", "SP", None).unwrap_err();
assert_eq!(error.to_string(), "SP has no municipality named 'Atlantis'");
```

`find_municipalities_in_text` reads phrases such as `"Campinas/SP"` or
`"vou pra bh"`: a state after the name confirms the municipality, and an
everyday word with no sign of being a place (`"estou feliz"`) scores below
`min_score`.

!!! warning "Cutoff outside `(0, 1]`"
    As in Python, the error only shows when the typo search runs: an exact
    name answers first. So the functions return `Result<_, CutoffError>`,
    and `resolve_br_municipality` keeps the unknown municipality
    (`ResolveMunicipalityError::Unknown`) apart from the invalid cutoff
    (`ResolveMunicipalityError::Cutoff`).

## States and CEP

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

## Map of Brazil

`render_br_map_svg` draws the 27 states, each in a shade set by its value
(logarithmic scale), and one bubble per point. The SVG carries class names
only (`tempest-br-map__state--l{n}`, `tempest-br-map__point`): the page's
stylesheet paints it. Every text is HTML-escaped.

```rust
use tempest_rust_sdk::geo::{
    BR_MAP_LEVELS, BrMapPoint, Coordinate, RenderBrMapSvgOptions, br_map_legend, render_br_map_svg,
    uf_at,
};
use tempest_rust_sdk::locations::UfEnum;

let values = [("SP", 840), ("RJ", 310)];
let points = [BrMapPoint {
    label: "São Paulo (SP)".to_owned(),
    coordinate: Coordinate::new(-23.5505, -46.6333),
    value: 840,
}];
let options = RenderBrMapSvgOptions {
    value_label: "users".to_owned(),
    ..RenderBrMapSvgOptions::default()
};
let svg = render_br_map_svg(values, &points, &options).unwrap();
assert!(svg.contains("data-uf=\"SP\""));
assert!(svg.contains("<title>São Paulo (SP): 840 users</title>"));

let legend = br_map_legend(values, BR_MAP_LEVELS).unwrap();
assert_eq!((legend[4].low, legend[4].high), (219, 840));

assert_eq!(uf_at(&Coordinate::new(-15.79, -47.88)), Some(UfEnum::DF));
```

The contract compares the SVG with Python's byte for byte. The outlines are
the IBGE's lowest-quality mesh: right for a distribution map, not for
telling which side of a border a point is on.

## Decimal grid

`generate_grid` covers a box with fixed-step cells (`10^-decimal_places`
degrees; the default, `DEFAULT_GRID_DECIMAL_PLACES = 2`, is about 1.11 km
per step of latitude). Each `GridCellSchema` holds two `GridDecimal`s, exact
decimals like Python's `Decimal`: stepping across the box never drifts, and
a cell is a `HashMap`/`HashSet` key for deduplication or per-area caching.

```rust
use std::collections::HashSet;

use tempest_rust_sdk::geo::{
    BoundingBox, Coordinate, GridCellSchema, cell_for, generate_grid, neighbor_cells, round_to_grid,
};

let bbox = BoundingBox {
    min_latitude: -23.56,
    max_latitude: -23.54,
    min_longitude: -46.64,
    max_longitude: -46.62,
};
let cells: Vec<GridCellSchema> = generate_grid(&bbox, 2).unwrap();
assert_eq!(cells.len(), 9);

let paulista = cell_for(&Coordinate::new(-23.5505, -46.6333), 2).unwrap();
assert_eq!(paulista.latitude.to_string(), "-23.55");
assert_eq!(serde_json::to_string(&paulista).unwrap(), r#"{"latitude":"-23.55","longitude":"-46.63"}"#);

let seen: HashSet<GridCellSchema> = cells.into_iter().collect();
assert!(seen.contains(&paulista));
assert_eq!(neighbor_cells(&paulista, 2).unwrap().len(), 9);

assert_eq!(round_to_grid(2.675, 2).unwrap().to_string(), "2.68");
assert_eq!(round_to_grid(-0.004, 2).unwrap().to_string(), "0.00");
```

Rounding is half up on the float's text (`2.675` becomes `2.68`, not
`2.67`), and `-0.00` becomes `0.00`. As in Python, a cell serializes both
numbers as text (`"-23.55"`), and `GridCellSchema` takes an integer, a float
or text as input, with Pydantic's errors. Near the poles and the
antimeridian, `neighbor_cells` leaves out a neighbor outside `[-90, 90]` /
`[-180, 180]` instead of wrapping.

!!! note "28 digits"
    Python's `Decimal` works with 28 digits. A resolution that needs more
    (`-23.5505` at 27 places) is `GridError::InvalidOperation`, where Python
    raises `decimal.InvalidOperation`.

## Offline travel estimate

With no routing server, `estimate_travel` estimates a trip from the
straight-line distance times the circuity factor (`1.3`), at 50 km/h,
scaled by the mode's factor (`DEFAULT_MODE_DURATION_FACTORS`: bus `1.6`,
bicycle `3.3`, pedestrian `10.0`). `estimate_route_through` does the same
leg by leg.

```rust
use tempest_rust_sdk::geo::{
    Coordinate, EstimateRouteThroughOptions, EstimateTravelOptions, TravelModeEnum,
    estimate_route_through, estimate_travel,
};

let sao_paulo = Coordinate::new(-23.5505, -46.6333);
let campinas = Coordinate::new(-22.9056, -47.0608);
let rio = Coordinate::new(-22.9068, -43.1729);

let car = estimate_travel(&sao_paulo, &rio, TravelModeEnum::Car, &EstimateTravelOptions::default()).unwrap();
assert_eq!(car.source, "heuristic");
assert_eq!(car.distance_km.round(), 469.0);

let factors = [(TravelModeEnum::Bus, 1.2)];
let options = EstimateRouteThroughOptions {
    with_geometry: true,
    mode_duration_factors: Some(&factors),
    ..EstimateRouteThroughOptions::default()
};
let route = estimate_route_through(&[campinas, sao_paulo, rio], TravelModeEnum::Bus, &options).unwrap();
assert_eq!(route.legs.len(), 2);
assert_eq!(route.geometry.len(), 3);

let error = estimate_route_through(&[rio], TravelModeEnum::Car, &EstimateRouteThroughOptions::default());
assert_eq!(error.unwrap_err().to_string(), "a route needs at least two points");
```

`TravelEstimate`, `RouteThroughResult` and `DistanceMatrix` are the schemas
routing will also answer with; the contract compares the numbers by the
bits of the `f64`.

## Where a row is: `BrLocationSchema` and `BrLocationMixin`

`BrLocationSchema` checks a city and state at the API edge: a city the
state does not have is a `value_error` at the root (`422` on a route), and
a valid one comes back with the official spelling and the IBGE code.

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::geo::BrLocationSchema;

let place = BrLocationSchema::model_validate(&json!({"city": "niteroi", "state": "RJ"})).unwrap();
assert_eq!(place.city, "Niterói");
assert_eq!(place.city_ibge_code, Some(3303302));
assert!(BrLocationSchema::model_validate(&json!({"city": "Recife", "state": "SP"})).is_err());
```

With the `db` feature, `#[model(..., br_location)]` adds the `city`,
`state` and `city_ibge_code` columns (Python's `BRLocationMixin`) and
implements `BrLocationMixin`: `set_br_location` writes the checked city,
`clear_br_location` erases it, `br_municipality` reads the municipality
record. `br_location_distribution` counts the rows per state and per city
in three `GROUP BY`s; it is what the [admin location map](admin.md) draws.

## Radius search: `GeoPointMixin` and `GeoRepositoryMixin`

With the `db` feature, `#[model(..., geo_point)]` adds the `latitude` and
`longitude` columns (`f64`, not null; Python's `GeoPointMixin`),
implements `GeoPointMixin` and gives `Model::coordinate`. The composite
`ix_<table>_lat_lon` index comes from `geo_point_index`.

`GeoRepositoryMixin` is implemented on every `BaseRepository`:

- `nearby` filters the radius' bounding box in SQL, then refines and sorts
  by the exact distance in Rust;
- `paginate_nearby` does it all in the database (distance, radius, order,
  count and page) with `haversine_distance_sql`, and returns `NearbyMatch`
  with the distance the database computed. Ties on distance break on `id`.

```rust
use sea_orm::entity::prelude::*;
use sea_orm::{ActiveValue, DbBackend, Schema as TableSchema};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::geo::{
    Coordinate, GeoRepositoryMixin, NearbyOptions, PaginateNearbyOptions, geo_point_index,
};

mod stores {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "StoreModel", geo_point)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "stores")]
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
    db.execute(&TableSchema::new(DbBackend::Sqlite).create_table_from_entity(stores::Entity))
        .await
        .unwrap();
    db.execute(&geo_point_index::<stores::Entity>()).await.unwrap();
    for (name, lat, lon) in [("Sé", -23.5505, -46.6333), ("Paulista", -23.5614, -46.6559), ("Rio", -22.9068, -43.1729)] {
        stores::ActiveModel {
            name: ActiveValue::Set(name.to_owned()),
            latitude: ActiveValue::Set(lat),
            longitude: ActiveValue::Set(lon),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }

    let repo = BaseRepository::<stores::Entity>::new(&db);
    let se = Coordinate::new(-23.5505, -46.6333);
    let near = repo.nearby(&se, 10.0, NearbyOptions::default()).await.unwrap();
    assert_eq!(near.iter().map(|store| store.name.as_str()).collect::<Vec<_>>(), ["Sé", "Paulista"]);

    let page = repo.paginate_nearby(&se, 10.0, PaginateNearbyOptions::default()).await.unwrap();
    assert_eq!(page.total, 2);
    assert!((page.items[1].distance_km - 2.603).abs() < 0.001);
}
```

`haversine_distance_sql` uses only `sin`, `cos`, `asin` and `sqrt`, no
PostGIS. PostgreSQL has all four; SQLite only with
`SQLITE_ENABLE_MATH_FUNCTIONS`, and the SQLite `sqlx-sqlite` bundles comes
without it. For `paginate_nearby` on SQLite, turn it on when SQLite is
compiled, in the application's `.cargo/config.toml`:

```toml
[env]
LIBSQLITE3_FLAGS = "-DSQLITE_ENABLE_MATH_FUNCTIONS"
```

Without it, the query fails with `no such function: sqrt`. `nearby` does
not need it: it computes its distance in Rust.

On PostgreSQL with the PostGIS extension, `PostGisRepositoryMixin::nearby`
runs the radius and the order with `ST_DWithin` / `ST_Distance` over the
same columns. Column names are checked against the model before they go
into the SQL; the centre and the radius are bound parameters.

## Routing (OSRM), geocoding (Nominatim) and cache

With the `http` feature, `OsrmBackend` implements `RoutingBackend` (`route`,
`route_through`, `matrix`) against any OSRM server using a caller-owned
`HttpClient`, and `NominatimBackend` implements `GeocodingBackend` (`geocode`,
`reverse`) against any Nominatim server (`format=jsonv2`, `addressdetails=1`,
`User-Agent` and `Accept-Language` headers, `countrycodes` and `featureType`
filters).

`CachedGeocodingBackend` wraps any `GeocodingBackend` in front of a
`GeocodeCacheStore` (`InMemoryGeocodeCacheStore` in-process or, with the
`cache` feature, `RedisGeocodeCacheStore` over `AsyncRedisManager::client_proxy`):

- `reverse` rounds the coordinate to `precision` decimal places (default `3`,
  ~111 m, collapsing `-0.0` to `0.0`) **before** building the key and before
  calling the wrapped backend — the exact GPS reading never leaves the process;
- `geocode` keys by `<prefix>:search:v1:<sha256>` over the trimmed, casefolded
  query so user search text never appears in cache keys;
- store read/write failures and unparseable payloads log at `WARN` and degrade
  to a cache miss; only the wrapped backend's own error reaches the caller.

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
        user_agent: "my-service/1.0".to_owned(),
        language: Some("pt-BR".to_owned()),
        country_codes: Some(vec!["BR".to_owned()]),
        ..NominatimBackendOptions::default()
    },
));
assert_eq!(nominatim.country_codes(), Some("br"));

let memory = Arc::new(InMemoryGeocodeCacheStore::new());
let cached = CachedGeocodingBackend::new(
    nominatim,
    memory,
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

let centroid = resolve_br_coordinate(None, "sp", &ResolveBrCoordinateOptions::default()).await;
assert_eq!(centroid, Some(Coordinate::new(-22.2, -48.7)));
# });
```

`cep_to_coordinate` resolves a Brazilian postal code through any
`GeocodingBackend`, and `resolve_br_coordinate` cascades CEP (in `address` or
`complement`) → full address (`"address, city, UF, country"`) → state
centroid, logging geocoder failures at `WARN`.

## A trip request in Portuguese: `parse_trip_intent`

`parse_trip_intent` reads what a passenger typed or said in Brazilian
Portuguese and returns origin, destination, date and part of the day, with no
model and no network.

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

- **Transcription errors.** `"teresinha"` matches by similarity, `"Sobrau"`
  by a phonetic key (`vocalized_key`: the syllable-final "l" spoken as "u")
  and `"pedro segundo"` by the Roman numeral said as a word.
- **Homonyms.** `"Batalha"` is in PI and AL: both come back in
  `CityMention::candidates`, `resolved()` is `None` and the app decides.
  `"Batalha no Piauí"` settles it.
- **A date that does not exist** (`"30/02"`) comes back in
  `unresolved_date`, to ask about instead of searching with no date.
- **Leaving now.** `"agora"`, `"já"`, `"o quanto antes"` set
  `departure_now` and today's date; a date said in the phrase wins.

!!! tip "Only the cities you serve"
    Build the index with `build_trip_city_index` once and reuse it. A real
    city outside it comes back in `unrecognized`. `TripCityIndex::country()`
    is the whole country, built on first use; there, a loose lowercase word
    is a city only when the phrase is nothing but cities (`"estou feliz"` is
    not Feliz, RS).

The words the parser knows are constants in
`tempest_rust_sdk::geo::trip_vocabulary`.

## Live position: `LivePositionStore` and `make_live_position_router`

A driver on the road, passengers watching the map. Whoever moves **sends**
the position; the service **throttles** it and keeps **only the latest** in
Redis; it reaches **only who may see it**, over SSE. It takes the features
`geo`, `cache` and `sse` (plus `http` for the ETA from OSRM):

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

The app gains `POST /api/rides/{channel_id}/position`, whose body is
`LivePositionSchema` (`lat`, `lng`, `accuracy_m`, `speed_kmh`, `heading`,
`recorded_at`). When the trip ends, call `store.clear("ride-42")`: it deletes
the position and tells the audience with `live_position_cleared`.

- **What is refused.** `publish` answers `false`, in this order, for a
  position no newer than the stored one, one that came before
  `min_interval_seconds` (5 s), or one that moved less than `min_distance_m`
  (10 m). The one refused for distance **renews the TTL**: a driver waiting
  at a stop does not vanish from the map.
- **Who gets it.** `broker` and `audience` only exist together, in
  `LivePositionDelivery`: "sent to everyone by omission" does not compile.
  Answer user ids, the default channels of `make_sse_router`.
- **Each one's ETA.** Every point goes in one `matrix` request. Without
  `routing`, or when it fails, `estimate_travel` answers, with
  `source: "heuristic"`. Someone in `targets` but not in `audience` is
  ignored.
- **The answers.** `authorize` refuses with its own error (a `403`);
  `channel_active` answering `false` is a `409` and nothing is stored.
  Success is only `{"accepted": true | false}`.

!!! warning "`recorded_at` needs a timezone"
    A timestamp with no timezone, or more than 30 s in the future
    (`LIVE_POSITION_MAX_CLOCK_SKEW`), is a `422`. The value is stored and sent
    in UTC (`Z`); Python keeps the offset the device sent. The instant is the
    same.

!!! tip "Several workers"
    Give the `SseBroker` a `pubsub` and a `channel_prefix` of your own, and
    run `broker.run()` at startup. The store does not change.

## Road network and map-matching: `RoadGraph` and `match_to_roads`

GPS is a few meters off and lands on the sidewalk or on the next street.
`match_to_roads` puts the whole trace on the roads it drove (Newson & Krumm,
2009), over a `RoadGraph` built from an OpenStreetMap extract:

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

- **Where the extract comes from.** `road_graph_from_osm_json` reads an
  Overpass answer (`way["highway"](bbox); (._;>;); out;`) or a GeoJSON
  `FeatureCollection`. `load_road_graph` reads from disk and keeps up to 8
  graphs in memory.
- **Which roads get in.** `OsmHighways::Drivable` (the default) is the ones a
  car drives; `All` and `Only(&["footway"])` change the filter. One-way
  streets follow `oneway`.
- **What comes back.** `matches` has one entry per fix, in order (`None` with
  no road nearby), and `routes` has the edges in travel order, including the
  ones between two fixes. `breaks` counts how often the chain restarted.
- **Sparse fixes.** With a fix every 5 to 30 s, pass the times (epoch
  seconds) as the last argument: the detour allowed grows with the interval.

!!! tip "Build once, use on every request"
    Building the graph is the expensive part. Keep it in an `Arc`, and match
    a long trace in `tokio::task::spawn_blocking`: it is CPU work.

`RoadGraph::to_dict` has the shape of `tempest-react-sdk`'s
`createRoadGraph`, so the app matches against the server's own graph.

## Fleet traffic: `TrafficAggregator`

The same live positions answer "how is traffic now": the median speed of each
stretch over the last minutes. A GPS trace is personal data, so the privacy
rules (LGPD) are code. The example puts five buses on one avenue (features
`geo` and `api`):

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

With four buses nothing comes out; with the fifth, the stretches in the middle
of the avenue show up. The app reads them with `GET /api/traffic` and the box
in the query (`min_latitude`, `max_latitude`, `min_longitude`,
`max_longitude`).

- **Start and end cut.** What is within `trim_radius_m` (200 m) of where the
  trip starts or ends is never added.
- **k-anonymity.** A stretch only comes out with `min_devices` (5) distinct
  devices in the window. Less than 2 is refused.
- **No trace and no id kept.** Positions stay in memory until they are added
  or dropped; the id becomes an HMAC whose salt changes every window.
- **Who calls what.** `add_position` on every position, `end_trip` when the
  trip is over, and `flush` every 30 to 60 s: it saves the snapshot and, with
  `delivery` (feature `sse`), tells the audience with `traffic_updated`.
- **Several workers.** Read the snapshot from a `RedisTrafficSnapshotStore`
  (feature `cache`), but send every position to a single aggregator: each one
  counts only the devices it sees.
- **Live position.** `LivePositionRouterOptions::traffic` hands the aggregator
  every position `make_live_position_router` receives.
- **Tiles.** With `graph`, `GET <prefix>/graph` answers the roads in the box,
  with the same ids as the traffic.

!!! tip "Large fleet"
    `process` is CPU work. Run it in `tokio::task::spawn_blocking` before
    `flush`, and `flush` finds little left to do.

### Does the matching work on this fleet?

With `quality`, the aggregator measures on that same match: breaks per 1000
positions, distance to the road (median and p90), matched and inferred share,
time between fixes and switches to a parallel road. Only the aggregate of a
closed window comes out (1 h by default), also with k devices.

`make_match_quality_router` serves the last one next to two reference
measurements (`match_quality_references`). It is separate so you can give it a
narrower `authorize`. `dimensions` splits the measure by something coarse, such
as the device's system; a small group is added into `other`, so nobody can be
found by subtraction.

## Roads the map lacks: `OffRoadDensity`

The fleet drives roads OpenStreetMap has not drawn yet. Give the aggregator an
`OffRoadDensity`: it counts, on a 5 m grid, the already trimmed positions that
fell more than 20 m from any road. In the example, five buses use a cross
street the graph does not have (feature `geo`):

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

- **The same protection.** A cell is only kept when its 25 m block had k
  distinct devices on the same day. Until then there are hashes under the
  day's salt, erased when it ends. That is why the example moves the clock.
- **What you can store.** `to_dict` has only `points` and `devices` per cell.
  Store it and come back with `from_dict`: what is in memory is gone on a
  restart.
- **From cells to a line.** `infer_road_candidates` thins the blot down to a
  line, cuts it at the junctions and joins its ends to the nearest road (up to
  40 m). A line only comes out with at least 80% of its length away from every
  road.

!!! warning "A candidate is not a road"
    Nothing enters the graph by itself: every `RoadCandidateSchema` comes out
    with `status: "candidate"`. Review the `road_candidates_geojson` in JOSM or
    QGIS before accepting it.

## What is around: `PlacesBackend`

Pharmacy, bakery, gas station: OpenStreetMap answers for free, through the
Overpass API. The service depends only on the `PlacesBackend` trait, and
`OverpassPlacesBackend` (features `geo` and `http`) is one of the sources:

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

- **Identify your app.** The `user_agent` is mandatory. The public server
  refuses `curl`, `python-httpx` and the like with `406`; here they do not get
  past `new`.
- **What is searched.** Shops (`shop`) and the `amenity_types` you list, only
  the ones with a name. Without the option, the 20 types of
  `DEFAULT_OVERPASS_AMENITY_TYPES` go.
- **Three searches.** By radius (`search_nearby`), by rectangle
  (`search_bbox`) and every tag of one element (`fetch_tags("node/101")`).
- **Busy server.** `429`, `502`, `503` and `504` are tried three times. If it
  goes on, you get `PlacesError::Status`. With your own `client`, its retries
  and circuit breaker apply.

Google Places and the Google Maps scraper are the same `PlacesBackend`: see
[Places](places.md).

!!! tip "The public server is a courtesy"
    `overpass-api.de` is shared and limits heavy users. Store the answers, or
    point `base_url` to a server of your own.

## Recap

- `haversine_km` and the geometry give the same `f64` as Python.
- `encode_polyline` / `decode_polyline` read OSRM's geometry.
- The IBGE municipalities ship in the crate, with typo-tolerant and
  free-text lookup.
- `render_br_map_svg` draws Brazil by state, with no network.
- `generate_grid` and `GridCellSchema` give the same decimal cells as
  Python; `estimate_travel` estimates a trip with no routing server.
- `OsrmBackend`, `NominatimBackend`, `CachedGeocodingBackend` (in-memory or
  Redis), `cep_to_coordinate` and `resolve_br_coordinate` cover routing and
  geocoding without a paid API.
- `parse_trip_intent` reads origin, destination, date and part of the day
  from a phrase.
- `LivePositionStore` keeps the latest position and delivers it only to the
  audience the service names; `make_live_position_router` receives it.
- `RoadGraph` holds the OpenStreetMap road network, and `match_to_roads` puts
  a GPS trace on the roads it drove.
- `TrafficAggregator` turns positions into speed per stretch, only with k
  devices; `make_traffic_router` and `make_match_quality_router` serve it.
- `OffRoadDensity` counts where the fleet drives off the map, and
  `infer_road_candidates` turns it into lines for human review.
- `OverpassPlacesBackend` finds shops and services nearby in OpenStreetMap,
  behind the `PlacesBackend` trait.
- `BrLocationSchema` and `#[model(br_location)]` keep the checked city, and
  `br_location_distribution` counts per state and city.
- `#[model(geo_point)]` stores the point, and `nearby` / `paginate_nearby`
  search by radius on any database; `PostGisRepositoryMixin` uses PostGIS.
