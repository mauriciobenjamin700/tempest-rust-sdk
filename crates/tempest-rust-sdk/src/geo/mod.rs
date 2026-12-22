//! Geolocation without a paid API: the port of `tempest_fastapi_sdk.geo`,
//! behind the `geo` feature.
//!
//! - [`haversine_km`] and the spatial helpers ([`bounding_box`],
//!   [`within_radius`], [`nearest`], [`initial_bearing`],
//!   [`destination_point`], [`point_in_polygon`], [`polygon_area_km2`],
//!   [`path_length_km`]);
//! - the encoded polyline codec ([`encode_polyline`], [`decode_polyline`]);
//! - Brazil: [`uf_centroid`], [`extract_cep`], [`cep_to_coordinate`],
//!   [`resolve_br_coordinate`], every IBGE municipality offline
//!   ([`municipality_by_ibge_code`], [`municipality_by_name`],
//!   [`search_municipalities`], [`find_municipalities_in_text`],
//!   [`resolve_br_municipality`]) and the state map
//!   ([`render_br_map_svg`], [`br_map_legend`], [`uf_at`],
//!   [`project_br`]);
//! - the decimal grid ([`round_to_grid`], [`cell_for`], [`generate_grid`],
//!   [`neighbor_cells`], [`GridCellSchema`]) and the offline travel
//!   estimate ([`estimate_travel`], [`estimate_route_through`]);
//! - routing ([`RoutingBackend`] and, with `http`, `OsrmBackend`),
//!   geocoding ([`GeocodingBackend`] and, with `http`, `NominatimBackend`),
//!   and geocoding cache ([`CachedGeocodingBackend`], [`GeocodeCacheStore`],
//!   [`InMemoryGeocodeCacheStore`] and, with `cache`, `RedisGeocodeCacheStore`)
//!   (D109);
//! - where a row is: [`BrLocationSchema`] at the API edge and, with `db`,
//!   [`BrLocationMixin`] (`#[model(..., br_location)]`),
//!   [`br_location_distribution`] (D104), [`GeoPointMixin`]
//!   (`#[model(..., geo_point)]`), [`geo_point_index`],
//!   [`haversine_distance_sql`], [`GeoRepositoryMixin`] (`nearby`,
//!   `paginate_nearby`, [`NearbyMatch`]) and [`PostGisRepositoryMixin`]
//!   (D107);
//! - what a passenger typed or said: [`parse_trip_intent`] reads origin,
//!   destination, date and part of the day ([`TripIntent`]) over a
//!   [`TripCityIndex`], with the words in [`trip_vocabulary`] (D110);
//! - who is moving now: [`LivePositionSchema`] and, with `cache` and `sse`,
//!   `LivePositionStore` (the latest position per channel, delivered to the
//!   audience with each one's ETA) and `make_live_position_router` (D111);
//! - the road network: [`RoadGraph`], built by hand or from an
//!   OpenStreetMap extract ([`road_graph_from_osm_json`],
//!   [`load_road_graph`]), and [`match_to_roads`], which puts a GPS trace on
//!   the roads it drove (D112);
//! - the fleet's traffic: [`TrafficAggregator`] turns live positions into
//!   k-anonymous speed per road ([`TrafficSnapshotSchema`], kept in a
//!   [`TrafficSnapshotStore`]), measures the map-matching
//!   ([`MatchQualityOptions`]) and, with `api`, is read through
//!   `make_traffic_router` and `make_match_quality_router` (D113);
//! - the roads the map lacks: [`OffRoadDensity`] counts, k-anonymously,
//!   where the fleet drives off the graph, and [`infer_road_candidates`]
//!   turns it into lines for human review (D114);
//! - what is around: [`PlaceSchema`] behind [`PlacesBackend`] and, with
//!   `http`, `OverpassPlacesBackend` over OpenStreetMap (D115).

mod br;
mod br_map;
mod cache;
#[cfg(feature = "db")]
mod db;
mod distance;
mod enums;
mod estimate;
mod geocoding;
mod geometry;
mod grid;
#[cfg(all(feature = "cache", feature = "sse"))]
mod live;
#[cfg(all(feature = "cache", feature = "sse"))]
mod live_router;
mod live_schemas;
mod location;
#[cfg(feature = "db")]
mod location_db;
mod location_schema;
mod map_matching;
mod match_quality;
mod match_quality_schemas;
mod municipalities;
mod off_road_density;
mod osm;
#[cfg(feature = "http")]
mod overpass;
mod places;
mod polyline;
mod road_graph;
mod road_inference;
mod routing;
mod schemas;
mod support;
mod text_search;
mod traffic;
mod traffic_privacy;
#[cfg(feature = "api")]
mod traffic_router;
mod traffic_store;
mod trip_dates;
mod trip_index;
mod trip_intent;
pub mod trip_vocabulary;

pub use crate::decimal::{Decimal as GridDecimal, ParseDecimalError as ParseGridDecimalError};
pub use br::{
    CEP_PATTERN, CepToCoordinateOptions, ResolveBrCoordinateOptions, UF_CENTROIDS,
    cep_to_coordinate, extract_cep, resolve_br_coordinate, uf_centroid,
};
pub use br_map::{
    BR_MAP_LEVELS, BR_MAP_MAX_RADIUS, BR_MAP_MIN_RADIUS, BR_MAP_PADDING, BR_MAP_WIDTH, BrMapError,
    BrMapLegendEntry, BrMapPoint, RenderBrMapSvgOptions, br_map_height, br_map_legend,
    br_state_outlines, project_br, render_br_map_svg, uf_at,
};
pub use cache::{
    CachedGeocodingBackend, CachedGeocodingBackendOptions, DEFAULT_GEOCODE_CACHE_KEY_PREFIX,
    DEFAULT_GEOCODE_CACHE_PRECISION, DEFAULT_GEOCODE_CACHE_TTL_SECONDS, GeocodeCacheError,
    GeocodeCacheFuture, GeocodeCacheStore, InMemoryGeocodeCacheStore,
};
#[cfg(feature = "cache")]
pub use cache::{RedisGeocodeCacheStore, RedisGeocodeCacheStoreOptions};
#[cfg(feature = "db")]
pub use db::{
    GeoDbError, GeoPointMixin, GeoRepositoryMixin, NearbyMatch, NearbyOptions,
    PaginateNearbyOptions, PostGisNearbyOptions, PostGisRepositoryMixin, geo_point_index,
    haversine_distance_sql,
};
pub use distance::{EARTH_RADIUS_KM, haversine_km};
pub use enums::{TravelModeEnum, TripRoleEnum};
pub use estimate::{
    DEFAULT_CAR_SPEED_KMH, DEFAULT_CIRCUITY_FACTOR, DEFAULT_MODE_DURATION_FACTORS, EstimateError,
    EstimateRouteThroughOptions, EstimateTravelOptions, duration_factor, estimate_route_through,
    estimate_travel,
};
pub use geocoding::{
    DEFAULT_NOMINATIM_BASE_URL, GeocodingBackend, GeocodingError, GeocodingFuture,
};
#[cfg(feature = "http")]
pub use geocoding::{NominatimBackend, NominatimBackendOptions, NominatimGeocodeOptions};
pub use geometry::{
    GeometryError, bounding_box, destination_point, initial_bearing, nearest, path_length_km,
    point_in_polygon, polygon_area_km2, within_radius,
};
pub use grid::{
    DEFAULT_GRID_DECIMAL_PLACES, GridCellSchema, GridError, GridValue, cell_for, generate_grid,
    neighbor_cells, round_to_grid,
};
#[cfg(all(feature = "cache", feature = "sse"))]
pub use live::{
    AudienceResolver, EtaTargetsResolver, LivePositionDelivery, LivePositionEta, LivePositionStore,
    LivePositionStoreError, LivePositionStoreOptions,
};
#[cfg(all(feature = "cache", feature = "sse"))]
pub use live_router::{
    LIVE_POSITION_INACTIVE_ERROR, LivePositionAuthorize, LivePositionChannelActive,
    LivePositionPublishResponseSchema, LivePositionRouterOptions, LivePositionTraffic,
    TrafficDimensionsResolver, make_live_position_router,
};
pub use live_schemas::{
    DEFAULT_LIVE_POSITION_CLEARED_EVENT, DEFAULT_LIVE_POSITION_EVENT,
    DEFAULT_LIVE_POSITION_INTERVAL_SECONDS, DEFAULT_LIVE_POSITION_KEY_PREFIX,
    DEFAULT_LIVE_POSITION_MIN_DISTANCE_M, DEFAULT_LIVE_POSITION_TTL_SECONDS,
    LIVE_POSITION_MAX_CLOCK_SKEW, LiveEtaSchema, LivePositionEventSchema, LivePositionSchema,
};
pub use location::{
    BR_CITY_MAX_LENGTH, BrCityCountSchema, BrLocationDistributionSchema, BrStateCountSchema,
    ResolveMunicipalityError, UnknownMunicipalityError, resolve_br_municipality,
};
#[cfg(feature = "db")]
pub use location_db::{BrLocationDistributionOptions, BrLocationMixin, br_location_distribution};
pub use location_schema::BrLocationSchema;
pub use map_matching::{
    MatchedFix, MatchedRoute, ROAD_MATCH_DEFAULTS, RoadMatchError, RoadMatchOptions,
    RoadMatchResult, RoadTraversal, match_to_roads,
};
pub use match_quality::{
    DEFAULT_MATCH_QUALITY_WINDOW_SECONDS, MATCH_QUALITY_MAX_DIMENSIONS, MatchQualityError,
    MatchQualityOptions, MatchQualityTracker, PARALLEL_MAX_DEG, PARALLEL_MIN_OFFSET_M,
    QualityHistogram, QualityTrackPoint, SAMPLING_INTERVAL_BUCKETS_S, SNAP_DISTANCE_BUCKETS_M,
    STRAIGHT_HALF_M, STRAIGHT_MAX_TURN_DEG, UNKNOWN_DIMENSION_VALUE,
};
pub use match_quality_schemas::{
    MatchQualityCellSchema, MatchQualityIndicatorsSchema, MatchQualityReferenceSchema,
    MatchQualityReportSchema, MatchQualitySnapshotSchema, match_quality_reference_brazil_osm,
    match_quality_reference_kubicka, match_quality_references,
};
pub use municipalities::{
    BR_CITY_NICKNAMES, BRASILIA_IBGE_CODE, FUZZY_EDGE_STOPWORDS, FindMunicipalitiesInTextOptions,
    LOCATIVE_CUES, MAX_NAME_TOKENS, Municipality, MunicipalityMatch, MunicipalityPoint,
    STATE_SEPARATORS, SearchMunicipalitiesOptions, UNCUED_SINGLE_WORD_FACTOR, br_municipalities,
    find_municipalities_in_text, municipality_by_ibge_code, municipality_by_name,
    search_municipalities,
};
pub use off_road_density::{
    DEFAULT_DENSITY_BLOCK_CELLS, DEFAULT_DENSITY_CELL_M, DEFAULT_DENSITY_EPOCH_SECONDS,
    DEFAULT_OFF_ROAD_M, OffRoadDensity, OffRoadDensityError, OffRoadDensityOptions,
};
pub use osm::{
    OSM_DRIVABLE_HIGHWAYS, OSM_GEOJSON_COORDINATE_DIGITS, OSM_GRAPH_CACHE_SIZE, OsmError,
    OsmHighways, load_road_graph, road_graph_from_geojson, road_graph_from_osm_json,
    road_graph_from_overpass,
};
#[cfg(feature = "http")]
pub use overpass::{
    DEFAULT_OVERPASS_AMENITY_TYPES, DEFAULT_OVERPASS_RETRY_STATUSES, DEFAULT_OVERPASS_URL,
    OverpassNearbyOptions, OverpassPlacesBackend, OverpassPlacesBackendOptions,
};
pub use places::{
    BoundingBoxPlacesBackend, PlaceSchema, PlacesBackend, PlacesError, PlacesFuture,
    parse_overpass_places,
};
#[cfg(feature = "http")]
pub(crate) use places::{clean, joined, trimmed_object};
pub use polyline::{
    DEFAULT_POLYLINE_PRECISION, PolylineDecodeError, decode_polyline, encode_polyline,
};
pub use road_graph::{
    ROAD_GRID_CELL_M, RoadCandidate, RoadEdge, RoadGraph, RoadGraphError, ShortestPaths,
};
pub use road_inference::{
    InferRoadCandidatesOptions, RoadCandidateSchema, RoadCandidateStatus, infer_road_candidates,
    road_candidates_geojson,
};
pub use routing::{
    DEFAULT_MODE_PROFILES, DEFAULT_OSRM_BASE_URL, DEFAULT_OSRM_MAX_POINTS, RouteOptions,
    RouteThroughOptions, RoutingBackend, RoutingError, RoutingFuture,
};
#[cfg(feature = "http")]
pub use routing::{OsrmBackend, OsrmBackendOptions};
pub use schemas::{
    BoundingBox, Coordinate, DistanceMatrix, GeocodeAddress, GeocodeResult, RouteThroughResult,
    TravelEstimate,
};
#[cfg(feature = "testing")]
pub(crate) use support::python_sum;
#[cfg(feature = "sse")]
pub use traffic::TrafficDelivery;
pub use traffic::{
    DEFAULT_TRAFFIC_EVENT, TrafficAggregator, TrafficAggregatorOptions, TrafficAudienceResolver,
};
pub use traffic_privacy::{
    DEFAULT_TRAFFIC_PRIVACY, TRAFFIC_MIN_DEVICES_FLOOR, TrafficError, TrafficPrivacy,
};
#[cfg(feature = "api")]
pub use traffic_router::{
    MatchQualityRouterOptions, RoadGraphTileSchema, TRAFFIC_INVALID_BBOX_ERROR, TrafficAuthorize,
    TrafficRouterOptions, make_match_quality_router, make_traffic_router,
};
#[cfg(feature = "cache")]
pub use traffic_store::RedisTrafficSnapshotStore;
pub use traffic_store::{
    DEFAULT_TRAFFIC_SNAPSHOT_KEY, InMemoryTrafficSnapshotStore, TrafficEdgeSchema,
    TrafficSnapshotSchema, TrafficSnapshotStore,
};
pub use trip_dates::{day_of_month, next_weekday};
pub use trip_index::{TripCityIndex, build_trip_city_index, spoken_names, vocalized_key};
pub use trip_intent::{CityMention, TripIntent, parse_trip_intent};
