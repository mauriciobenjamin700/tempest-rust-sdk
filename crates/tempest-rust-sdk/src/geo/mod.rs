//! Geolocation without a paid API, the offline core: the port of the
//! network-free part of `tempest_fastapi_sdk.geo`, behind the `geo`
//! feature.
//!
//! - [`haversine_km`] and the spatial helpers ([`bounding_box`],
//!   [`within_radius`], [`nearest`], [`initial_bearing`],
//!   [`destination_point`], [`point_in_polygon`], [`polygon_area_km2`],
//!   [`path_length_km`]);
//! - the encoded polyline codec ([`encode_polyline`], [`decode_polyline`]);
//! - Brazil: [`uf_centroid`], [`extract_cep`], every IBGE municipality
//!   offline ([`municipality_by_ibge_code`], [`municipality_by_name`],
//!   [`search_municipalities`], [`find_municipalities_in_text`],
//!   [`resolve_br_municipality`]) and the state map
//!   ([`render_br_map_svg`], [`br_map_legend`], [`uf_at`],
//!   [`project_br`]);
//! - the decimal grid ([`round_to_grid`], [`cell_for`], [`generate_grid`],
//!   [`neighbor_cells`], [`GridCellSchema`]) and the offline travel
//!   estimate ([`estimate_travel`], [`estimate_route_through`]);
//! - where a row is: [`BrLocationSchema`] at the API edge and, with `db`,
//!   [`BrLocationMixin`] (`#[model(..., br_location)]`),
//!   [`br_location_distribution`] (D104), [`GeoPointMixin`]
//!   (`#[model(..., geo_point)]`), [`geo_point_index`],
//!   [`haversine_distance_sql`], [`GeoRepositoryMixin`] (`nearby`,
//!   `paginate_nearby`, [`NearbyMatch`]) and [`PostGisRepositoryMixin`]
//!   (D107).
//!
//! Routing (OSRM), geocoding (Nominatim) and its cache, live position,
//! fleet traffic and the trip vocabulary are not ported yet (D103, D105,
//! D107).

mod br;
mod br_map;
#[cfg(feature = "db")]
mod db;
mod decimal;
mod distance;
mod enums;
mod estimate;
mod geometry;
mod grid;
mod location;
#[cfg(feature = "db")]
mod location_db;
mod location_schema;
mod municipalities;
mod polyline;
mod schemas;
mod support;
mod text_search;

pub use br::{CEP_PATTERN, UF_CENTROIDS, extract_cep, uf_centroid};
pub use br_map::{
    BR_MAP_LEVELS, BR_MAP_MAX_RADIUS, BR_MAP_MIN_RADIUS, BR_MAP_PADDING, BR_MAP_WIDTH, BrMapError,
    BrMapLegendEntry, BrMapPoint, RenderBrMapSvgOptions, br_map_height, br_map_legend,
    br_state_outlines, project_br, render_br_map_svg, uf_at,
};
#[cfg(feature = "db")]
pub use db::{
    GeoDbError, GeoPointMixin, GeoRepositoryMixin, NearbyMatch, NearbyOptions,
    PaginateNearbyOptions, PostGisNearbyOptions, PostGisRepositoryMixin, geo_point_index,
    haversine_distance_sql,
};
pub use decimal::{GridDecimal, ParseGridDecimalError};
pub use distance::{EARTH_RADIUS_KM, haversine_km};
pub use enums::{TravelModeEnum, TripRoleEnum};
pub use estimate::{
    DEFAULT_CAR_SPEED_KMH, DEFAULT_CIRCUITY_FACTOR, DEFAULT_MODE_DURATION_FACTORS, EstimateError,
    EstimateRouteThroughOptions, EstimateTravelOptions, duration_factor, estimate_route_through,
    estimate_travel,
};
pub use geometry::{
    GeometryError, bounding_box, destination_point, initial_bearing, nearest, path_length_km,
    point_in_polygon, polygon_area_km2, within_radius,
};
pub use grid::{
    DEFAULT_GRID_DECIMAL_PLACES, GridCellSchema, GridError, GridValue, cell_for, generate_grid,
    neighbor_cells, round_to_grid,
};
pub use location::{
    BR_CITY_MAX_LENGTH, BrCityCountSchema, BrLocationDistributionSchema, BrStateCountSchema,
    ResolveMunicipalityError, UnknownMunicipalityError, resolve_br_municipality,
};
#[cfg(feature = "db")]
pub use location_db::{BrLocationDistributionOptions, BrLocationMixin, br_location_distribution};
pub use location_schema::BrLocationSchema;
pub use municipalities::{
    BR_CITY_NICKNAMES, BRASILIA_IBGE_CODE, FUZZY_EDGE_STOPWORDS, FindMunicipalitiesInTextOptions,
    LOCATIVE_CUES, MAX_NAME_TOKENS, Municipality, MunicipalityMatch, MunicipalityPoint,
    STATE_SEPARATORS, SearchMunicipalitiesOptions, UNCUED_SINGLE_WORD_FACTOR, br_municipalities,
    find_municipalities_in_text, municipality_by_ibge_code, municipality_by_name,
    search_municipalities,
};
pub use polyline::{
    DEFAULT_POLYLINE_PRECISION, PolylineDecodeError, decode_polyline, encode_polyline,
};
pub use schemas::{BoundingBox, Coordinate, DistanceMatrix, RouteThroughResult, TravelEstimate};
