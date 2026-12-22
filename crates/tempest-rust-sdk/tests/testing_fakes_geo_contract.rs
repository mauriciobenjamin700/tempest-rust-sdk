//! Contract of the geocoding, routing and places fakes with the Python SDK,
//! recorded by `scripts/python_testing_fakes_fixtures.py`.
#![cfg(all(feature = "testing", feature = "geo", feature = "http"))]

mod testing_support;

use indexmap::IndexMap;
use serde_json::{Value, json};
use tempest_rust_sdk::geo::{
    BoundingBox, BoundingBoxPlacesBackend, Coordinate, GeocodingBackend, GeocodingError,
    PlaceSchema, PlacesBackend, PlacesError, RouteOptions, RouteThroughOptions, RoutingBackend,
    RoutingError, TravelEstimate, TravelModeEnum,
};
use tempest_rust_sdk::integrations::places::gmaps_scraper::{
    GmapsScrapeOptions, GmapsScraperClientOptions,
};
use tempest_rust_sdk::testing::fakes::{
    FakeGeocodingBackend, FakeGmapsScraperClient, FakePlaceOptions, FakePlacesBackend,
    FakeRoutingBackend,
};

use testing_support::{failed, invalid, optional, replay, section, text};

fn number(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

fn metres(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("metres")).expect("u32")
}

fn at(point: &Value) -> Coordinate {
    Coordinate::new(number(&point[0]), number(&point[1]))
}

fn points(value: &Value) -> Vec<Coordinate> {
    value.as_array().expect("points").iter().map(at).collect()
}

fn pair(point: &Coordinate) -> Value {
    json!([point.latitude, point.longitude])
}

fn mode(value: &Value) -> TravelModeEnum {
    match text(value).as_str() {
        "car" => TravelModeEnum::Car,
        "bus" => TravelModeEnum::Bus,
        other => panic!("unknown mode {other}"),
    }
}

async fn geocoding_step(
    fake: FakeGeocodingBackend,
    op: String,
    args: Value,
) -> Result<Value, GeocodingError> {
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(GeocodingError::Backend(text(&args[0])));
            Value::Null
        }
        "add_place" => {
            let options: FakePlaceOptions = FakePlaceOptions {
                display_name: optional(&args[2]),
                place_type: optional(&args[3]),
                bounding_box: None,
            };
            fake.add_place(&text(&args[0]), at(&args[1]), options);
            Value::Null
        }
        "geocode" => json!(fake.geocode(&text(&args[0])).await?),
        "reverse" => json!(fake.reverse(&at(&args[0])).await?),
        other => panic!("unknown op {other}"),
    })
}

#[tokio::test]
async fn geocoding_fake() {
    let recorded: Value = section("geocoding");
    let fake: FakeGeocodingBackend = FakeGeocodingBackend::default();
    replay(&recorded, |op, args| {
        let step = geocoding_step(fake.clone(), op, args);
        async move { step.await.map_err(failed) }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(json!(fake.queries()), recorded["state"]);
}

async fn routing_step(
    fake: FakeRoutingBackend,
    op: String,
    args: Value,
) -> Result<Value, RoutingError> {
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(RoutingError::Backend(text(&args[0])));
            Value::Null
        }
        "add_route" => {
            let estimate: TravelEstimate = TravelEstimate {
                mode: TravelModeEnum::Bus,
                distance_km: number(&args[2]),
                duration_minutes: 9.5,
                source: "pinned".to_owned(),
                geometry: Vec::new(),
            };
            fake.add_route(&at(&args[0]), &at(&args[1]), estimate);
            Value::Null
        }
        "route" => {
            let options: RouteOptions = RouteOptions {
                mode: mode(&args[2]),
                with_geometry: false,
            };
            json!(fake.route(&at(&args[0]), &at(&args[1]), options).await?)
        }
        "route_through" => {
            let options: RouteThroughOptions = RouteThroughOptions {
                mode: mode(&args[1]),
                with_geometry: args[2].as_bool().expect("a flag"),
            };
            json!(fake.route_through(&points(&args[0]), options).await?)
        }
        "matrix" => {
            let targets: Option<Vec<Coordinate>> = args[1].is_array().then(|| points(&args[1]));
            json!(
                fake.matrix(&points(&args[0]), targets.as_deref(), TravelModeEnum::Car)
                    .await?
            )
        }
        other => panic!("unknown op {other}"),
    })
}

#[tokio::test]
async fn routing_fake() {
    let recorded: Value = section("routing");
    let fake: FakeRoutingBackend = FakeRoutingBackend::new("road");
    replay(&recorded, |op, args| {
        let step = routing_step(fake.clone(), op, args);
        async move {
            step.await.map_err(|error| match error {
                RoutingError::InvalidInput(message) => invalid(message),
                RoutingError::Backend(message) => failed(message),
                other => panic!("unexpected {other:?}"),
            })
        }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let routes: Value = fake
        .routes()
        .iter()
        .map(|(origin, destination)| json!([pair(origin), pair(destination)]))
        .collect();
    assert_eq!(routes, recorded["state"]);
}

fn place(identity: &str, name: &str, coordinate: Option<Coordinate>) -> PlaceSchema {
    PlaceSchema {
        source: "test".to_owned(),
        external_id: identity.to_owned(),
        name: name.to_owned(),
        coordinate,
        ..PlaceSchema::default()
    }
}

fn places_error(error: PlacesError) -> Value {
    match error {
        PlacesError::Invalid(message) => invalid(message),
        PlacesError::Backend(message) => failed(message),
        other => panic!("unexpected {other:?}"),
    }
}

async fn places_step(
    fake: FakePlacesBackend,
    op: String,
    args: Value,
) -> Result<Value, PlacesError> {
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(PlacesError::Backend(text(&args[0])));
            Value::Null
        }
        "add_place" => {
            let (id, name): (&str, &str) = match text(&args[0]).as_str() {
                "far" => ("far", "Far"),
                _ => ("block away", "Block Away"),
            };
            fake.add_place(place(id, name, Some(at(&args[1]))));
            Value::Null
        }
        "add_tags" => {
            let tags: IndexMap<String, String> =
                serde_json::from_value(args[1].clone()).expect("tags");
            fake.add_tags(text(&args[0]), tags);
            Value::Null
        }
        "search_nearby" => json!(fake.search_nearby(&at(&args[0]), metres(&args[1])).await?),
        "search_bbox" => {
            let bbox: BoundingBox = BoundingBox {
                min_latitude: number(&args[0]),
                max_latitude: number(&args[1]),
                min_longitude: number(&args[2]),
                max_longitude: number(&args[3]),
            };
            json!(fake.search_bbox(&bbox).await?)
        }
        "fetch_tags" => json!(fake.fetch_tags(&text(&args[0])).await?),
        other => panic!("unknown op {other}"),
    })
}

fn nearby(calls: &[(Coordinate, u32)]) -> Vec<Value> {
    calls
        .iter()
        .map(|(point, radius)| json!([pair(point), radius]))
        .collect()
}

#[tokio::test]
async fn places_fake() {
    let recorded: Value = section("places");
    let here: Coordinate = Coordinate::new(-23.5505, -46.6333);
    let fake: FakePlacesBackend = FakePlacesBackend::new(vec![
        place("near", "Near", Some(here)),
        place("nowhere", "Nowhere", None),
    ]);
    replay(&recorded, |op, args| {
        let step = places_step(fake.clone(), op, args);
        async move { step.await.map_err(places_error) }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(
        json!({
            "nearby_queries": nearby(&fake.nearby_queries()),
            "bbox_queries": fake.bbox_queries(),
            "tag_queries": fake.tag_queries(),
        }),
        recorded["state"]
    );
}

async fn gmaps_step(
    fake: FakeGmapsScraperClient,
    op: String,
    args: Value,
) -> Result<Value, PlacesError> {
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(PlacesError::Backend(text(&args[0])));
            Value::Null
        }
        "add_csv" => json!(fake.add_csv(&text(&args[0]))?),
        "search_nearby" => json!(fake.search_nearby(&at(&args[0]), metres(&args[1])).await?),
        "scrape" => {
            let keywords: Vec<String> = args[1]
                .as_array()
                .expect("keywords")
                .iter()
                .map(text)
                .collect();
            let options: GmapsScrapeOptions = GmapsScrapeOptions {
                radius_m: metres(&args[2]),
                depth: Some(metres(&args[3])),
                ..GmapsScrapeOptions::default()
            };
            json!(
                fake.client()
                    .scrape(&at(&args[0]), &keywords, options)
                    .await?
            )
        }
        other => panic!("unknown op {other}"),
    })
}

/// The recorder's `PlacesError::Backend` crosses the client as an unreachable
/// sidecar, whose message says so before the queued one.
fn gmaps_error(error: PlacesError) -> Value {
    match error {
        PlacesError::Backend(message) => {
            let queued: &str = message.rsplit(": ").next().unwrap_or_default();
            failed(queued)
        }
        other => places_error(other),
    }
}

/// The keywords of `scrape_calls` are the ones the sidecar received: Python
/// keeps the default ones stripped, and so does the fake.
#[tokio::test]
async fn gmaps_scraper_fake() {
    let recorded: Value = section("gmaps_scraper");
    let fake: FakeGmapsScraperClient = FakeGmapsScraperClient::new(
        Vec::new(),
        GmapsScraperClientOptions {
            default_keywords: vec![" padaria ".to_owned(), "cafe".to_owned()],
            zoom: 14,
            ..GmapsScraperClientOptions::default()
        },
    )
    .expect("valid options");
    replay(&recorded, |op, args| {
        let step = gmaps_step(fake.clone(), op, args);
        async move { step.await.map_err(gmaps_error) }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let scrape_calls: Vec<Value> = fake
        .scrape_calls()
        .iter()
        .map(|call| json!([pair(&call.coordinate), call.keywords, call.radius_m]))
        .collect();
    assert_eq!(
        json!({"jobs": fake.jobs(), "scrape_calls": scrape_calls}),
        recorded["state"]
    );
    let without_keywords: FakeGmapsScraperClient =
        FakeGmapsScraperClient::new(Vec::new(), GmapsScraperClientOptions::default())
            .expect("valid options");
    let refused: PlacesError = without_keywords
        .search_nearby(&Coordinate::new(-23.5505, -46.6333), 800)
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), recorded["missing_keywords"]);
}
