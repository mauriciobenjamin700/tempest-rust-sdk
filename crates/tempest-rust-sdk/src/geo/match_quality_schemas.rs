//! What the map-matching quality publishes: the schemas and the reference
//! measurements of `tempest_fastapi_sdk.geo.match_quality`.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::schemas::input::{AwareDatetime, FromInput, InputErrors};
use crate::schemas::utc_datetime;

/// Refuse a datetime with no timezone, as Pydantic's `AwareDatetime`: it is
/// replaced by a value the datetime parser rejects.
pub(super) fn require_aware(input: &Value) -> Value {
    let aware: bool = input.is_null()
        || AwareDatetime::from_input(input, &[], &mut InputErrors::default()).is_some();
    if aware {
        input.clone()
    } else {
        Value::Bool(false)
    }
}

/// Declares a schema that starts with the quality indicators: Python's
/// subclasses of `MatchQualityIndicatorsSchema`.
macro_rules! indicators_schema {
    ($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident: $ty:ty,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Default, Serialize, crate::Schema)]
        pub struct $name {
            /// Positions measured.
            #[schema(title = "Positions", ge = 0, default)]
            pub positions: u64,
            /// Kilometers of straight track, the denominator of
            /// `parallel_switches_per_km`.
            #[schema(title = "Straight km", ge = 0, default)]
            pub straight_km: f64,
            /// Times the matched chain broke (no possible move between two
            /// positions) per 1000 positions.
            #[schema(title = "Breaks per 1000 positions", ge = 0)]
            pub breaks_per_1000_positions: Option<f64>,
            /// Share of positions with a road within the candidate radius,
            /// 0 to 1.
            #[schema(title = "Matched share", ge = 0, le = 1)]
            pub matched_share: Option<f64>,
            /// Share of positions the matcher skipped by spacing and
            /// projected on the previous one's edge.
            #[schema(title = "Inferred share", ge = 0, le = 1)]
            pub inferred_share: Option<f64>,
            /// Median distance from a position to its matched point, in
            /// meters.
            #[schema(title = "Snap distance median (m)", ge = 0)]
            pub snap_distance_median_m: Option<f64>,
            /// 90th percentile of the same distance.
            #[schema(title = "Snap distance p90 (m)", ge = 0)]
            pub snap_distance_p90_m: Option<f64>,
            /// Median time between two consecutive kept positions of a
            /// trip, in seconds.
            #[schema(title = "Sampling interval median (s)", ge = 0)]
            pub sampling_interval_median_s: Option<f64>,
            /// 90th percentile of the same time.
            #[schema(title = "Sampling interval p90 (s)", ge = 0)]
            pub sampling_interval_p90_s: Option<f64>,
            /// Switches of matched road to a parallel one while the GPS
            /// track is straight, per km of straight track.
            #[schema(title = "Parallel switches per km", ge = 0)]
            pub parallel_switches_per_km: Option<f64>,
            $($(#[$field_meta])* pub $field: $ty,)*
        }
    };
}

indicators_schema! {
    /// The map-matching quality indicators, as `tempest-react-sdk#667`
    /// defines them: `MatchQualityIndicatorsSchema`.
    ///
    /// Every rate has the denominator the reference measurements used, so a
    /// window compares directly with [`match_quality_references`]. `None`
    /// means not measured, or no denominator.
    MatchQualityIndicatorsSchema {}
}

indicators_schema! {
    /// The indicators of one published cell of a window:
    /// `MatchQualityCellSchema`.
    MatchQualityCellSchema {
        /// The cell's dimension values; empty for the total and for
        /// `other`.
        #[schema(title = "Dimensions", default)]
        dimensions: IndexMap<String, String>,
        /// Distinct devices in the cell, at least the k.
        #[schema(title = "Devices", ge = 2)]
        devices: u64,
    }
}

indicators_schema! {
    /// A published measurement to compare a window with:
    /// `MatchQualityReferenceSchema`.
    MatchQualityReferenceSchema {
        /// Short name.
        #[schema(title = "Name")]
        name: String,
        /// Where the numbers come from, with the command.
        #[schema(title = "Source")]
        source: String,
        /// What differs from the aggregator's own measure.
        #[schema(title = "Note", default)]
        note: String,
    }
}

/// The quality of the last closed window, k-anonymous by construction:
/// `MatchQualitySnapshotSchema`.
///
/// `overall` minus the published `cells` is exactly `other`: cells below k
/// are suppressed together (and, when their union is still below k, with the
/// smallest published cells), so the difference never isolates a group
/// smaller than k. The default is the answer before any window closed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, crate::Schema)]
pub struct MatchQualitySnapshotSchema {
    /// Start of the window; `None` before the first window closed.
    #[schema(title = "Window start", before = require_aware)]
    #[serde(with = "utc_datetime::option")]
    pub window_start: Option<DateTime<Utc>>,
    /// End of the window.
    #[schema(title = "Window end", before = require_aware)]
    #[serde(with = "utc_datetime::option")]
    pub window_end: Option<DateTime<Utc>>,
    /// The k it was published under.
    #[schema(title = "k", ge = 2)]
    pub min_devices: Option<u64>,
    /// The dimension names the cells are split by.
    #[schema(title = "Dimensions", default)]
    pub dimensions: Vec<String>,
    /// Every measured position of the window; `None` with fewer than k
    /// devices.
    #[schema(title = "Overall")]
    pub overall: Option<MatchQualityCellSchema>,
    /// One per published combination of dimension values.
    #[schema(title = "Cells", default)]
    pub cells: Vec<MatchQualityCellSchema>,
    /// The suppressed cells together, when there are any.
    #[schema(title = "Other")]
    pub other: Option<MatchQualityCellSchema>,
}

/// What `GET <prefix>` of `make_match_quality_router` answers:
/// `MatchQualityReportSchema`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, crate::Schema)]
pub struct MatchQualityReportSchema {
    /// The last closed window.
    #[schema(title = "Snapshot", default)]
    pub snapshot: MatchQualitySnapshotSchema,
    /// The measurements to compare it with.
    #[schema(title = "References", default)]
    pub references: Vec<MatchQualityReferenceSchema>,
}

/// The Kubicka et al. dataset (worldwide, about 1 Hz), as matched in
/// `tempest-react-sdk#667`: `MATCH_QUALITY_REFERENCE_KUBICKA`.
///
/// Ported from `tempest-react-sdk#667` (comment "Fase 2" and the Brazil
/// table's Kubicka column, measured 2026-11-19).
#[must_use]
pub fn match_quality_reference_kubicka() -> MatchQualityReferenceSchema {
    MatchQualityReferenceSchema {
        name: "kubicka".to_owned(),
        source: "tempest-react-sdk#667, phase 2 (2026-11-19): Kubicka et al., Zenodo 57731, 100 \
                 drives, 247 251 fixes; node scripts/bench-map-matching.mjs"
            .to_owned(),
        note: "breaks: 48 in 247 251 fixes. The snap distance there is position to the true \
               route, not to the matched point."
            .to_owned(),
        positions: 247_251,
        breaks_per_1000_positions: Some(0.19),
        snap_distance_median_m: Some(3.7),
        sampling_interval_median_s: Some(1.0),
        ..MatchQualityReferenceSchema::default()
    }
}

/// Public OSM traces of five Brazilian cities, as matched in
/// `tempest-react-sdk#667`: `MATCH_QUALITY_REFERENCE_BRAZIL_OSM`.
///
/// Ported from `tempest-react-sdk#667` (comment "Validação no Brasil",
/// column "Brasil (todas)", measured 2026-11-19).
#[must_use]
pub fn match_quality_reference_brazil_osm() -> MatchQualityReferenceSchema {
    MatchQualityReferenceSchema {
        name: "brazil-osm".to_owned(),
        source: "tempest-react-sdk#667, Brazil validation (2026-11-19): public OSM GPS traces of \
                 Sao Paulo, Rio, Teresina, Sao Carlos and Parnaiba, 161 vehicle runs, 19 806 \
                 positions; node scripts/bench-br-osm.mjs"
            .to_owned(),
        note: "Measured over whole runs, without the 200 m trim; the aggregator measures \
               released stretches, so straight stretches at a stretch edge are shorter."
            .to_owned(),
        positions: 19_806,
        straight_km: 119.7,
        breaks_per_1000_positions: Some(1.06),
        matched_share: Some(1.0),
        inferred_share: Some(0.551),
        snap_distance_median_m: Some(3.7),
        snap_distance_p90_m: Some(11.6),
        sampling_interval_median_s: Some(1.0),
        sampling_interval_p90_s: Some(4.0),
        parallel_switches_per_km: Some(0.109),
    }
}

/// Every reference `make_match_quality_router` answers with:
/// `MATCH_QUALITY_REFERENCES`.
#[must_use]
pub fn match_quality_references() -> Vec<MatchQualityReferenceSchema> {
    vec![
        match_quality_reference_kubicka(),
        match_quality_reference_brazil_osm(),
    ]
}
