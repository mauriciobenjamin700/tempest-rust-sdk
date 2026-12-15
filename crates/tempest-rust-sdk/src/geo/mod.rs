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
//!   [`project_br`]).
//!
//! Routing (OSRM), geocoding (Nominatim) and its cache, live position,
//! fleet traffic, the grid, the database mixins and the trip vocabulary
//! are not ported yet (D103).

mod br;
mod br_map;
mod distance;
mod enums;
mod geometry;
mod location;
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
pub use distance::{EARTH_RADIUS_KM, haversine_km};
pub use enums::{TravelModeEnum, TripRoleEnum};
pub use geometry::{
    GeometryError, bounding_box, destination_point, initial_bearing, nearest, path_length_km,
    point_in_polygon, polygon_area_km2, within_radius,
};
pub use location::{
    BR_CITY_MAX_LENGTH, BrCityCountSchema, BrLocationDistributionSchema, BrStateCountSchema,
    ResolveMunicipalityError, UnknownMunicipalityError, resolve_br_municipality,
};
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
pub use schemas::{BoundingBox, Coordinate};
