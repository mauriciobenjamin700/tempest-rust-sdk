//! Travel modes and trip roles: the port of
//! `tempest_fastapi_sdk.geo.enums`.

use std::fmt;

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::locations::str_enum;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, enum_member};

str_enum! {
    /// A way of travelling by road between two points: `TravelModeEnum`.
    ///
    /// Values are lowercase so they go straight into an OSRM profile or a
    /// query string.
    TravelModeEnum {
        /// `car`.
        Car => "car",
        /// `motorcycle`.
        Motorcycle => "motorcycle",
        /// `bus`.
        Bus => "bus",
        /// `bicycle`.
        Bicycle => "bicycle",
        /// `pedestrian`.
        Pedestrian => "pedestrian",
    }
}

str_enum! {
    /// The part a city plays in a trip request: `TripRoleEnum`.
    TripRoleEnum {
        /// `origin`.
        Origin => "origin",
        /// `destination`.
        Destination => "destination",
    }
}
