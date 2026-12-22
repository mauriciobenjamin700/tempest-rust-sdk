//! Geocoding, routing and places without a server: the port of
//! `testing/fakes/geo.py`.

use std::collections::HashMap;

use indexmap::IndexMap;

use super::control::{Shared, Steering, steerable};
use crate::geo::{
    BoundingBox, BoundingBoxPlacesBackend, Coordinate, DistanceMatrix, EstimateTravelOptions,
    GeocodeResult, GeocodingBackend, GeocodingError, GeocodingFuture, PlaceSchema, PlacesBackend,
    PlacesError, PlacesFuture, RouteOptions, RouteThroughOptions, RouteThroughResult,
    RoutingBackend, RoutingError, RoutingFuture, TravelEstimate, TravelModeEnum, estimate_travel,
    haversine_km, python_sum,
};
use crate::python::repr_float;
use crate::text::casefold;

/// The places of `places` within `radius_m` meters of `coordinate`; one
/// without a coordinate never matches.
pub(super) fn places_near(
    places: &[PlaceSchema],
    coordinate: &Coordinate,
    radius_m: u32,
) -> Vec<PlaceSchema> {
    places
        .iter()
        .filter(|place| {
            place.coordinate.as_ref().is_some_and(|point| {
                haversine_km(coordinate, point) * 1000.0 <= f64::from(radius_m)
            })
        })
        .cloned()
        .collect()
}

/// The optional arguments of [`FakeGeocodingBackend::add_place`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FakePlaceOptions {
    /// The label of the place. `None` uses the query.
    pub display_name: Option<String>,
    /// The category, such as `"city"`.
    pub place_type: Option<String>,
    /// The extent of the place.
    pub bounding_box: Option<BoundingBox>,
}

#[derive(Default)]
struct GeocodingState {
    steering: Steering<GeocodingError>,
    places: IndexMap<String, GeocodeResult>,
    queries: Vec<String>,
}

/// A [`GeocodingBackend`] that knows the places a test taught it.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, GeocodingBackend};
/// use tempest_rust_sdk::testing::fakes::{FakeGeocodingBackend, FakePlaceOptions};
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let geocoder = FakeGeocodingBackend::default();
/// let paulista = Coordinate::new(-23.5614, -46.6559);
/// geocoder.add_place("Avenida Paulista", paulista, FakePlaceOptions::default());
/// let found = geocoder.geocode("AVENIDA PAULISTA").await?.expect("a known place");
/// assert_eq!(found.coordinate, paulista);
/// assert!(geocoder.geocode("Atlantis").await?.is_none());
/// # Ok::<(), tempest_rust_sdk::geo::GeocodingError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeGeocodingBackend {
    state: Shared<GeocodingState>,
}

steerable!(FakeGeocodingBackend, GeocodingError);

impl FakeGeocodingBackend {
    /// Teach the fake one place. `query` matches in any case.
    pub fn add_place(&self, query: &str, coordinate: Coordinate, options: FakePlaceOptions) {
        let place: GeocodeResult = GeocodeResult {
            coordinate,
            display_name: options
                .display_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| query.to_owned()),
            place_type: options.place_type,
            address: None,
            bounding_box: options.bounding_box,
        };
        self.state.lock().places.insert(casefold(query), place);
    }

    /// Everything looked up, in order; a reverse lookup reads
    /// `"<latitude>,<longitude>"`.
    #[must_use]
    pub fn queries(&self) -> Vec<String> {
        self.state.lock().queries.clone()
    }

    fn find(&self, query: &str) -> Result<Option<GeocodeResult>, GeocodingError> {
        let mut state = self.state.lock();
        state.steering.record("geocode")?;
        state.queries.push(query.to_owned());
        Ok(state.places.get(&casefold(query)).cloned())
    }

    fn nearest(&self, coordinate: &Coordinate) -> Result<Option<GeocodeResult>, GeocodingError> {
        let mut state = self.state.lock();
        state.steering.record("reverse")?;
        state.queries.push(format!(
            "{},{}",
            repr_float(coordinate.latitude),
            repr_float(coordinate.longitude)
        ));
        let distance = |place: &GeocodeResult| haversine_km(coordinate, &place.coordinate);
        Ok(state
            .places
            .values()
            .min_by(|left, right| distance(left).total_cmp(&distance(right)))
            .cloned())
    }
}

impl GeocodingBackend for FakeGeocodingBackend {
    fn geocode<'a>(&'a self, query: &'a str) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(async move { self.find(query) })
    }

    /// The known place nearest to `coordinate`, at any distance; `None`
    /// only when the fake knows no place.
    fn reverse<'a>(
        &'a self,
        coordinate: &'a Coordinate,
    ) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(async move { self.nearest(coordinate) })
    }
}

/// The bits of two coordinates, `-0.0` being `0.0` as in Python's keys.
type RouteKey = [u64; 4];

fn route_key(origin: &Coordinate, destination: &Coordinate) -> RouteKey {
    [
        origin.latitude,
        origin.longitude,
        destination.latitude,
        destination.longitude,
    ]
    .map(|degrees| (degrees + 0.0).to_bits())
}

struct RoutingState {
    steering: Steering<RoutingError>,
    pinned: HashMap<RouteKey, TravelEstimate>,
    source: String,
    routes: Vec<(Coordinate, Coordinate)>,
}

impl RoutingState {
    /// Python's `FakeRoutingBackend.route`, which the legs and the cells of
    /// a matrix go through too.
    fn route(
        &mut self,
        origin: &Coordinate,
        destination: &Coordinate,
        options: RouteOptions,
    ) -> Result<TravelEstimate, RoutingError> {
        self.steering.record("route")?;
        self.routes.push((*origin, *destination));
        if let Some(pinned) = self.pinned.get(&route_key(origin, destination)) {
            return Ok(pinned.clone());
        }
        let mut estimate: TravelEstimate = estimate_travel(
            origin,
            destination,
            options.mode,
            &EstimateTravelOptions::default(),
        )
        .map_err(|error| RoutingError::InvalidInput(error.to_string()))?;
        estimate.source.clone_from(&self.source);
        if options.with_geometry {
            estimate.geometry = vec![*origin, *destination];
        }
        Ok(estimate)
    }
}

/// A [`RoutingBackend`] that answers the offline estimate, or the route a
/// test pinned.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, RouteOptions, RoutingBackend};
/// use tempest_rust_sdk::testing::fakes::FakeRoutingBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let router = FakeRoutingBackend::default();
/// let (home, work) = (Coordinate::new(-23.55, -46.63), Coordinate::new(-23.56, -46.65));
/// let trip = router.route(&home, &work, RouteOptions::default()).await?;
/// assert_eq!(trip.source, "fake");
/// assert_eq!(router.routes(), [(home, work)]);
/// # Ok::<(), tempest_rust_sdk::geo::RoutingError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeRoutingBackend {
    state: Shared<RoutingState>,
}

steerable!(FakeRoutingBackend, RoutingError);

impl Default for FakeRoutingBackend {
    fn default() -> Self {
        Self::new("fake")
    }
}

impl FakeRoutingBackend {
    /// A router whose estimates carry `source`; the default is `"fake"`.
    #[must_use]
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            state: Shared::new(RoutingState {
                steering: Steering::default(),
                pinned: HashMap::new(),
                source: source.into(),
                routes: Vec::new(),
            }),
        }
    }

    /// Answer `estimate`, as it is, from `origin` to `destination`.
    pub fn add_route(
        &self,
        origin: &Coordinate,
        destination: &Coordinate,
        estimate: TravelEstimate,
    ) {
        self.state
            .lock()
            .pinned
            .insert(route_key(origin, destination), estimate);
    }

    /// Every origin and destination routed, in order, legs and matrix cells
    /// included.
    #[must_use]
    pub fn routes(&self) -> Vec<(Coordinate, Coordinate)> {
        self.state.lock().routes.clone()
    }

    fn through(
        &self,
        points: &[Coordinate],
        options: RouteThroughOptions,
    ) -> Result<RouteThroughResult, RoutingError> {
        let mut state = self.state.lock();
        state.steering.record("route_through")?;
        if points.len() < 2 {
            return Err(RoutingError::InvalidInput(
                "a route needs at least two points".to_owned(),
            ));
        }
        let leg: RouteOptions = RouteOptions {
            mode: options.mode,
            with_geometry: false,
        };
        let legs: Vec<TravelEstimate> = points
            .windows(2)
            .map(|pair| state.route(&pair[0], &pair[1], leg))
            .collect::<Result<_, _>>()?;
        Ok(RouteThroughResult {
            mode: options.mode,
            distance_km: python_sum(legs.iter().map(|leg| leg.distance_km)),
            duration_minutes: python_sum(legs.iter().map(|leg| leg.duration_minutes)),
            source: state.source.clone(),
            geometry: if options.with_geometry {
                points.to_vec()
            } else {
                Vec::new()
            },
            legs,
        })
    }

    fn table(
        &self,
        sources: &[Coordinate],
        destinations: Option<&[Coordinate]>,
        mode: TravelModeEnum,
    ) -> Result<DistanceMatrix, RoutingError> {
        let mut state = self.state.lock();
        state.steering.record("matrix")?;
        if sources.is_empty() {
            return Err(RoutingError::InvalidInput(
                "sources must not be empty".to_owned(),
            ));
        }
        let targets: &[Coordinate] = destinations.unwrap_or(sources);
        let options: RouteOptions = RouteOptions {
            mode,
            with_geometry: false,
        };
        let rows: Vec<Vec<TravelEstimate>> = sources
            .iter()
            .map(|origin| {
                targets
                    .iter()
                    .map(|target| state.route(origin, target, options))
                    .collect()
            })
            .collect::<Result<_, _>>()?;
        let cells = |read: fn(&TravelEstimate) -> f64| -> Vec<Vec<f64>> {
            rows.iter()
                .map(|row| row.iter().map(read).collect())
                .collect()
        };
        Ok(DistanceMatrix {
            sources: sources.to_vec(),
            destinations: targets.to_vec(),
            distances_km: cells(|cell| cell.distance_km),
            durations_minutes: cells(|cell| cell.duration_minutes),
            mode,
            source_label: state.source.clone(),
        })
    }
}

impl RoutingBackend for FakeRoutingBackend {
    fn route<'a>(
        &'a self,
        origin: &'a Coordinate,
        destination: &'a Coordinate,
        options: RouteOptions,
    ) -> RoutingFuture<'a, TravelEstimate> {
        Box::pin(async move { self.state.lock().route(origin, destination, options) })
    }

    fn route_through<'a>(
        &'a self,
        points: &'a [Coordinate],
        options: RouteThroughOptions,
    ) -> RoutingFuture<'a, RouteThroughResult> {
        Box::pin(async move { self.through(points, options) })
    }

    fn matrix<'a>(
        &'a self,
        sources: &'a [Coordinate],
        destinations: Option<&'a [Coordinate]>,
        mode: TravelModeEnum,
    ) -> RoutingFuture<'a, DistanceMatrix> {
        Box::pin(async move { self.table(sources, destinations, mode) })
    }
}

#[derive(Default)]
struct PlacesState {
    steering: Steering<PlacesError>,
    places: Vec<PlaceSchema>,
    tags: HashMap<String, IndexMap<String, String>>,
    nearby_queries: Vec<(Coordinate, u32)>,
    bbox_queries: Vec<BoundingBox>,
    tag_queries: Vec<String>,
}

/// A [`PlacesBackend`] and [`BoundingBoxPlacesBackend`] over a list of
/// places, filtered by real distance.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, PlaceSchema, PlacesBackend};
/// use tempest_rust_sdk::testing::fakes::FakePlacesBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let here = Coordinate::new(-23.55, -46.63);
/// let bakery = PlaceSchema {
///     name: "Bakery".to_owned(),
///     coordinate: Some(here),
///     ..PlaceSchema::default()
/// };
/// let backend = FakePlacesBackend::new(vec![bakery.clone()]);
/// assert_eq!(backend.search_nearby(&here, 800).await?, [bakery]);
/// # Ok::<(), tempest_rust_sdk::geo::PlacesError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakePlacesBackend {
    state: Shared<PlacesState>,
}

steerable!(FakePlacesBackend, PlacesError);

impl FakePlacesBackend {
    /// A backend that knows `places`.
    #[must_use]
    pub fn new(places: Vec<PlaceSchema>) -> Self {
        Self {
            state: Shared::new(PlacesState {
                places,
                ..PlacesState::default()
            }),
        }
    }

    /// Add one place.
    pub fn add_place(&self, place: PlaceSchema) {
        self.state.lock().places.push(place);
    }

    /// Set what [`fetch_tags`](Self::fetch_tags) answers for `osm_id`.
    pub fn add_tags(&self, osm_id: impl Into<String>, tags: IndexMap<String, String>) {
        self.state.lock().tags.insert(osm_id.into(), tags);
    }

    /// The nearby searches accepted: center and radius in meters.
    #[must_use]
    pub fn nearby_queries(&self) -> Vec<(Coordinate, u32)> {
        self.state.lock().nearby_queries.clone()
    }

    /// The boxes searched.
    #[must_use]
    pub fn bbox_queries(&self) -> Vec<BoundingBox> {
        self.state.lock().bbox_queries.clone()
    }

    /// The ids whose tags were read.
    #[must_use]
    pub fn tag_queries(&self) -> Vec<String> {
        self.state.lock().tag_queries.clone()
    }

    /// The tags of one OSM element, empty when unknown: the
    /// `OverpassPlacesBackend::fetch_tags` of the fake.
    ///
    /// # Errors
    ///
    /// The queued [`PlacesError`].
    #[expect(clippy::unused_async, reason = "the signature of the real backend")]
    pub async fn fetch_tags(&self, osm_id: &str) -> Result<IndexMap<String, String>, PlacesError> {
        let mut state = self.state.lock();
        state.steering.record("fetch_tags")?;
        state.tag_queries.push(osm_id.to_owned());
        Ok(state.tags.get(osm_id).cloned().unwrap_or_default())
    }

    fn near(
        &self,
        coordinate: &Coordinate,
        radius_m: u32,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        let mut state = self.state.lock();
        state.steering.record("search_nearby")?;
        if radius_m == 0 {
            return Err(PlacesError::Invalid("radius_m must be > 0".to_owned()));
        }
        state.nearby_queries.push((*coordinate, radius_m));
        Ok(places_near(&state.places, coordinate, radius_m))
    }

    fn inside(&self, bbox: &BoundingBox) -> Result<Vec<PlaceSchema>, PlacesError> {
        let mut state = self.state.lock();
        state.steering.record("search_bbox")?;
        if bbox.min_latitude > bbox.max_latitude || bbox.min_longitude > bbox.max_longitude {
            return Err(PlacesError::Invalid(
                "bbox min coordinates must be <= max coordinates".to_owned(),
            ));
        }
        state.bbox_queries.push(*bbox);
        Ok(state
            .places
            .iter()
            .filter(|place| {
                place
                    .coordinate
                    .as_ref()
                    .is_some_and(|point| bbox.contains(point))
            })
            .cloned()
            .collect())
    }
}

impl PlacesBackend for FakePlacesBackend {
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a> {
        Box::pin(async move { self.near(coordinate, radius_m) })
    }
}

impl BoundingBoxPlacesBackend for FakePlacesBackend {
    fn search_bbox<'a>(&'a self, bbox: &'a BoundingBox) -> PlacesFuture<'a> {
        Box::pin(async move { self.inside(bbox) })
    }
}
