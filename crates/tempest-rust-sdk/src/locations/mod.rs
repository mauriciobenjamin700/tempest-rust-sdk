//! Brazilian states (UF), regions and their municipalities: the part of
//! `tempest_fastapi_sdk.utils.locations` the `geo` module needs.
//!
//! Python's `utils` is ported on demand, with the code that uses it. The
//! dataset is Python's `utils/data/br_locations.json`, copied byte for byte
//! by `scripts/python_fixtures.py` and parsed on first use. The select
//! choices (`uf_choices`, `region_choices`, `city_choices`), the city
//! validators (`is_valid_city`, `normalize_city`) and the Pydantic fields
//! (`UFField`, `CityNameField`) join this module when a port needs them.

use std::fmt;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::python::{repr_str, strip};

/// The raw dataset, as Python ships it.
const BR_LOCATIONS_JSON: &str = include_str!("br_locations.json");

macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The member's value, as Python's `str()` writes it.
            #[must_use]
            pub const fn value(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose value is exactly `value`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS.iter().copied().find(|member| member.value() == value)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                formatter.write_str(self.value())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.value()
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.value())
            }
        }

        impl $crate::schemas::input::FromInput for $name {
            /// Pydantic's enum validation: the exact value, or an `enum`
            /// error listing every value.
            fn from_input(
                input: &::serde_json::Value,
                loc: &[$crate::schemas::Loc],
                errors: &mut $crate::schemas::input::InputErrors,
            ) -> Option<Self> {
                let choices: Vec<(&str, Self)> =
                    Self::MEMBERS.iter().map(|member| (member.value(), *member)).collect();
                $crate::schemas::input::enum_member(input, &choices, loc, errors)
            }

            fn json_schema(
                generator: &mut $crate::schemas::input::JsonSchemaGenerator,
            ) -> ::serde_json::Map<String, ::serde_json::Value> {
                let values: Vec<&str> = Self::MEMBERS.iter().map(|member| member.value()).collect();
                generator.string_enum::<Self>(stringify!($name), &values)
            }

            fn json_default(&self) -> Option<::serde_json::Value> {
                Some(::serde_json::Value::from(self.value()))
            }
        }
    };
}

pub(crate) use str_enum;

str_enum! {
    /// The 27 Brazilian federative units, keyed by their acronym: `UFEnum`.
    UfEnum {
        /// Acre.
        AC => "AC",
        /// Alagoas.
        AL => "AL",
        /// Amapá.
        AP => "AP",
        /// Amazonas.
        AM => "AM",
        /// Bahia.
        BA => "BA",
        /// Ceará.
        CE => "CE",
        /// Distrito Federal.
        DF => "DF",
        /// Espírito Santo.
        ES => "ES",
        /// Goiás.
        GO => "GO",
        /// Maranhão.
        MA => "MA",
        /// Mato Grosso.
        MT => "MT",
        /// Mato Grosso do Sul.
        MS => "MS",
        /// Minas Gerais.
        MG => "MG",
        /// Pará.
        PA => "PA",
        /// Paraíba.
        PB => "PB",
        /// Paraná.
        PR => "PR",
        /// Pernambuco.
        PE => "PE",
        /// Piauí.
        PI => "PI",
        /// Rio de Janeiro.
        RJ => "RJ",
        /// Rio Grande do Norte.
        RN => "RN",
        /// Rio Grande do Sul.
        RS => "RS",
        /// Rondônia.
        RO => "RO",
        /// Roraima.
        RR => "RR",
        /// Santa Catarina.
        SC => "SC",
        /// São Paulo.
        SP => "SP",
        /// Sergipe.
        SE => "SE",
        /// Tocantins.
        TO => "TO",
    }
}

str_enum! {
    /// The five official IBGE macro-regions of Brazil: `RegionEnum`.
    RegionEnum {
        /// `Norte`.
        North => "Norte",
        /// `Nordeste`.
        Northeast => "Nordeste",
        /// `Centro-Oeste`.
        CentralWest => "Centro-Oeste",
        /// `Sudeste`.
        Southeast => "Sudeste",
        /// `Sul`.
        South => "Sul",
    }
}

impl UfEnum {
    /// The IBGE macro-region of the state (Python's `_UF_TO_REGION`).
    #[must_use]
    pub const fn region(self) -> RegionEnum {
        match self {
            Self::AC | Self::AP | Self::AM | Self::PA | Self::RO | Self::RR | Self::TO => {
                RegionEnum::North
            }
            Self::AL
            | Self::BA
            | Self::CE
            | Self::MA
            | Self::PB
            | Self::PE
            | Self::PI
            | Self::RN
            | Self::SE => RegionEnum::Northeast,
            Self::DF | Self::GO | Self::MS | Self::MT => RegionEnum::CentralWest,
            Self::ES | Self::MG | Self::RJ | Self::SP => RegionEnum::Southeast,
            Self::PR | Self::RS | Self::SC => RegionEnum::South,
        }
    }
}

/// A Brazilian federative unit and its municipalities: `StateBR`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StateBr {
    /// The federative unit acronym.
    pub uf: UfEnum,
    /// The full state name (`"São Paulo"`).
    pub name: String,
    /// The IBGE macro-region.
    pub region: RegionEnum,
    /// The municipality names, sorted as Python's `sorted()` sorts them
    /// (by code point), in canonical proper case.
    pub cities: Vec<String>,
}

/// A value that names no federative unit: Python's `ValidationValueError`
/// with code `INVALID_UF`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidUfError {
    /// The value as given.
    pub value: String,
}

impl InvalidUfError {
    /// The error code, as Python's `ValidationValueError` carries it.
    pub const CODE: &'static str = "INVALID_UF";
}

impl fmt::Display for InvalidUfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid UFEnum: {}", repr_str(&self.value))
    }
}

impl std::error::Error for InvalidUfError {}

/// One entry of the raw dataset.
#[derive(Deserialize)]
struct RawState {
    /// The acronym.
    sigla: String,
    /// The state name.
    estado: String,
    /// The municipalities, unsorted.
    cidades: Vec<String>,
}

/// The raw dataset's top level.
#[derive(Deserialize)]
struct RawLocations {
    /// Every state.
    #[serde(rename = "dataLocals")]
    data_locals: Vec<RawState>,
}

/// Every state, ordered by acronym, parsed on first use.
static STATES: LazyLock<Vec<StateBr>> = LazyLock::new(|| {
    let raw: RawLocations = serde_json::from_str(BR_LOCATIONS_JSON).unwrap_or(RawLocations {
        data_locals: Vec::new(),
    });
    let mut states: Vec<StateBr> = raw
        .data_locals
        .into_iter()
        .filter_map(|entry| {
            let uf: UfEnum = UfEnum::from_value(&entry.sigla)?;
            let mut cities: Vec<String> = entry.cidades;
            cities.sort();
            Some(StateBr {
                uf,
                name: entry.estado,
                region: uf.region(),
                cities,
            })
        })
        .collect();
    states.sort_by(|left, right| left.uf.value().cmp(right.uf.value()));
    states
});

/// Whether `value` is a federative unit acronym, any case, surrounding
/// whitespace ignored: `is_valid_uf`.
///
/// ```
/// use tempest_rust_sdk::locations::is_valid_uf;
///
/// assert!(is_valid_uf(" sp "));
/// assert!(!is_valid_uf("XX"));
/// ```
#[must_use]
pub fn is_valid_uf(value: &str) -> bool {
    normalize_uf(value).is_ok()
}

/// The federative unit `value` names, any case, surrounding whitespace
/// ignored: `normalize_uf`.
///
/// # Errors
///
/// [`InvalidUfError`] when `value` is not a known acronym.
pub fn normalize_uf(value: &str) -> Result<UfEnum, InvalidUfError> {
    UfEnum::from_value(&strip(value).to_uppercase()).ok_or_else(|| InvalidUfError {
        value: value.to_owned(),
    })
}

/// Every Brazilian state, ordered by acronym: `list_states`.
#[must_use]
pub fn list_states() -> &'static [StateBr] {
    &STATES
}

/// The state of a federative unit: `get_state`. Takes the enum; parse an
/// acronym with [`normalize_uf`] first.
///
/// # Panics
///
/// Never: the bundled dataset carries all 27 states, which the contract
/// test checks.
#[must_use]
pub fn get_state(uf: UfEnum) -> &'static StateBr {
    STATES
        .iter()
        .find(|state| state.uf == uf)
        .expect("the bundled dataset has every state")
}

/// The sorted municipalities of a state: `cities_by_uf`.
#[must_use]
pub fn cities_by_uf(uf: UfEnum) -> &'static [String] {
    &get_state(uf).cities
}

/// Every state of a macro-region, ordered by acronym: `states_by_region`.
#[must_use]
pub fn states_by_region(region: RegionEnum) -> Vec<&'static StateBr> {
    STATES
        .iter()
        .filter(|state| state.region == region)
        .collect()
}
