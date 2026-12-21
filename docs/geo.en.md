# Geolocation: distance, municipalities and the map of Brazil

`tempest_rust_sdk::geo` is the offline core of `tempest_fastapi_sdk.geo`
1.0.0: spherical math, the polyline codec, the 5571 IBGE municipalities and
the map of Brazil by state as SVG. Nothing here makes a request or touches a
database. It sits behind the `geo` feature, the same name as the Python
extra:

```toml
tempest-rust-sdk = { version = "0.1", features = ["geo"] }
```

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

## Not ported yet

Routing (OSRM), geocoding (Nominatim) and its cache, `cep_to_coordinate`
and `resolve_br_coordinate`, live position, fleet traffic, `GeoPointMixin`
and the radius repositories, `match_quality` and the trip vocabulary
(`trip_vocabulary`, `parse_trip_intent`). They come in the next slices
(D103, D104, D105).

## Recap

- `haversine_km` and the geometry give the same `f64` as Python.
- `encode_polyline` / `decode_polyline` read OSRM's geometry.
- The IBGE municipalities ship in the crate, with typo-tolerant and
  free-text lookup.
- `render_br_map_svg` draws Brazil by state, with no network.
- `generate_grid` and `GridCellSchema` give the same decimal cells as
  Python; `estimate_travel` estimates a trip with no routing server.
- `BrLocationSchema` and `#[model(br_location)]` keep the checked city, and
  `br_location_distribution` counts per state and city.
