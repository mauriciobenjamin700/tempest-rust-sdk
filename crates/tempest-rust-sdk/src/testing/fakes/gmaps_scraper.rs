//! The Google Maps scraper sidecar answered from memory: the port of
//! `testing/fakes/gmaps_scraper.py`.

use std::collections::HashMap;

use axum::body::Bytes;
use indexmap::IndexSet;
use serde_json::{Map, Value, json};

use super::control::{Shared, Steering, steerable};
use super::geo::places_near;
use super::http::{FakeHttpFailure, FakeRequest, Outcome, fake_http_client};
use crate::geo::{Coordinate, PlaceSchema, PlacesBackend, PlacesError, PlacesFuture};
use crate::http_client::HttpClientError;
use crate::integrations::places::gmaps_scraper::{
    GmapsBuildJobOptions, GmapsScraperClient, GmapsScraperClientOptions, parse_gmaps_csv,
};
use crate::python::repr_float;

const BASE_URL: &str = "http://gmaps-scraper.fake";
const JOBS_PATH: &str = "/api/v1/jobs";

/// One search the fake ran.
#[derive(Debug, Clone, PartialEq)]
pub struct GmapsScrapeCall {
    /// The center.
    pub coordinate: Coordinate,
    /// The search terms.
    pub keywords: Vec<String>,
    /// The radius, in meters.
    pub radius_m: u32,
}

/// How a job of the sidecar ended.
enum Job {
    /// With this CSV.
    Done(String),
    /// With this reason.
    Failed(Option<String>),
}

#[derive(Default)]
struct State {
    steering: Steering<PlacesError>,
    places: Vec<PlaceSchema>,
    jobs: Vec<Map<String, Value>>,
    scrape_calls: Vec<GmapsScrapeCall>,
    pending: HashMap<String, Job>,
}

/// A scraper sidecar that knows the places a test gave it.
///
/// Give the fake itself where the application takes a [`PlacesBackend`], and
/// [`client`](Self::client) where it takes a [`GmapsScraperClient`]. The
/// client reads the places from a CSV, as production does: a place built by
/// hand comes back with the `source` and the `raw_data` of the scraper, and
/// its phone and state normalized; one from [`add_csv`](Self::add_csv)
/// comes back equal. A search through the client is logged as `scrape`.
#[derive(Debug, Clone)]
pub struct FakeGmapsScraperClient {
    state: Shared<State>,
    client: GmapsScraperClient,
}

steerable!(FakeGmapsScraperClient, PlacesError);

impl FakeGmapsScraperClient {
    /// A sidecar that knows `places`.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] for the options [`GmapsScraperClient::new`]
    /// refuses.
    pub fn new(
        places: Vec<PlaceSchema>,
        options: GmapsScraperClientOptions,
    ) -> Result<Self, PlacesError> {
        let state: Shared<State> = Shared::new(State {
            places,
            ..State::default()
        });
        let served: Shared<State> = state.clone();
        let client: GmapsScraperClient = GmapsScraperClient::new(
            fake_http_client(BASE_URL, move |request| served.lock().answer(request)),
            options,
        )?;
        Ok(Self { state, client })
    }

    /// The client to give to an application that takes the concrete type.
    #[must_use]
    pub fn client(&self) -> GmapsScraperClient {
        self.client.clone()
    }

    /// Add one place.
    pub fn add_place(&self, place: PlaceSchema) {
        self.state.lock().places.push(place);
    }

    /// Add the places of an export of the sidecar, and return them.
    ///
    /// # Errors
    ///
    /// The [`PlacesError`] of [`parse_gmaps_csv`].
    pub fn add_csv(&self, text: &str) -> Result<Vec<PlaceSchema>, PlacesError> {
        let parsed: Vec<PlaceSchema> = parse_gmaps_csv(text)?;
        self.state.lock().places.extend(parsed.iter().cloned());
        Ok(parsed)
    }

    /// The jobs created, as the sidecar receives them.
    #[must_use]
    pub fn jobs(&self) -> Vec<Map<String, Value>> {
        self.state.lock().jobs.clone()
    }

    /// The searches run, in order.
    #[must_use]
    pub fn scrape_calls(&self) -> Vec<GmapsScrapeCall> {
        self.state.lock().scrape_calls.clone()
    }

    fn near(
        &self,
        coordinate: &Coordinate,
        radius_m: u32,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        let mut state = self.state.lock();
        state.steering.record("search_nearby")?;
        let options: &GmapsScraperClientOptions = self.client.options();
        if options.default_keywords.is_empty() {
            return Err(PlacesError::Invalid(
                "keywords must be non-empty; pass included_types or configure default_keywords \
                 on FakeGmapsScraperClient"
                    .to_owned(),
            ));
        }
        let job: Map<String, Value> = GmapsScraperClient::build_job(
            coordinate,
            &options.default_keywords,
            &GmapsBuildJobOptions {
                radius_m,
                zoom: options.zoom,
                depth: options.depth,
                lang: options.lang.clone(),
                max_time_seconds: options.max_time_seconds,
            },
        )?;
        Ok(state.run(
            job,
            GmapsScrapeCall {
                coordinate: *coordinate,
                keywords: options.default_keywords.clone(),
                radius_m,
            },
        ))
    }
}

impl PlacesBackend for FakeGmapsScraperClient {
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a> {
        Box::pin(async move { self.near(coordinate, radius_m) })
    }
}

/// The search a job asks for: the inverse of
/// [`GmapsScraperClient::build_job`].
fn call_of(job: &Map<String, Value>) -> Option<GmapsScrapeCall> {
    let degrees = |name: &str| job.get(name)?.as_str()?.parse::<f64>().ok();
    Some(GmapsScrapeCall {
        coordinate: Coordinate::new(degrees("lat")?, degrees("lon")?),
        keywords: job
            .get("keywords")?
            .as_array()?
            .iter()
            .filter_map(|keyword| keyword.as_str().map(str::to_owned))
            .collect(),
        radius_m: u32::try_from(job.get("radius")?.as_u64()?).ok()?,
    })
}

/// The row of the export a place came from, or the one that parses back to
/// it.
fn row_of(place: &PlaceSchema) -> Map<String, Value> {
    if ["place_id", "title", "latitude", "longitude"]
        .iter()
        .all(|column| place.raw_data.contains_key(*column))
    {
        return place.raw_data.clone();
    }
    let degrees = |read: fn(&Coordinate) -> f64| {
        place
            .coordinate
            .as_ref()
            .map(|point| repr_float(read(point)))
    };
    [
        ("place_id", json!(place.external_id)),
        ("title", json!(place.name)),
        ("latitude", json!(degrees(|point| point.latitude))),
        ("longitude", json!(degrees(|point| point.longitude))),
        ("address", json!(place.address)),
        ("categories", json!(json!(place.categories).to_string())),
        ("phone", json!(place.phone)),
        ("website", json!(place.website_uri)),
        ("review_rating", json!(place.rating.map(repr_float))),
        (
            "complete_address",
            json!(
                json!({
                    "borough": place.neighborhood,
                    "city": place.city,
                    "state": place.state,
                    "postal_code": place.postal_code,
                })
                .to_string()
            ),
        ),
    ]
    .into_iter()
    .map(|(column, value)| (column.to_owned(), value))
    .collect()
}

/// `places` as the export of the sidecar.
fn csv_of(places: &[PlaceSchema]) -> String {
    let rows: Vec<Map<String, Value>> = places.iter().map(row_of).collect();
    let header: IndexSet<&str> = rows
        .iter()
        .flat_map(|row| row.keys().map(String::as_str))
        .collect();
    let line = |cells: Vec<&str>| -> String {
        let quoted: Vec<String> = cells
            .iter()
            .map(|cell| format!("\"{}\"", cell.replace('"', "\"\"")))
            .collect();
        format!("{}\n", quoted.join(","))
    };
    let body = rows.iter().map(|row| {
        line(
            header
                .iter()
                .map(|column| row.get(*column).and_then(Value::as_str).unwrap_or_default())
                .collect(),
        )
    });
    std::iter::once(line(header.iter().copied().collect()))
        .chain(body)
        .collect()
}

impl State {
    /// Log a search and answer the places it finds.
    fn run(&mut self, job: Map<String, Value>, call: GmapsScrapeCall) -> Vec<PlaceSchema> {
        let found: Vec<PlaceSchema> = places_near(&self.places, &call.coordinate, call.radius_m);
        self.jobs.push(job);
        self.scrape_calls.push(call);
        found
    }

    fn answer(&mut self, request: &FakeRequest) -> Outcome {
        let job: Option<&str> = request.path.strip_prefix(JOBS_PATH);
        match (request.method.as_str(), job) {
            ("POST", Some("")) => self.create(request),
            ("GET", Some(path)) => {
                let path: &str = path.trim_start_matches('/');
                let (id, download): (&str, bool) = path
                    .strip_suffix("/download")
                    .map_or((path, false), |id| (id, true));
                match (self.pending.get(id), download) {
                    (Some(Job::Done(csv)), true) => {
                        Outcome::bytes(200, Bytes::from(csv.clone().into_bytes()))
                    }
                    (Some(Job::Done(_)), false) => Outcome::json(200, &json!({"status": "ok"})),
                    (Some(Job::Failed(reason)), false) => {
                        Outcome::json(200, &json!({"status": "failed", "error": reason}))
                    }
                    _ => Outcome::json(404, &json!({"message": "unknown job"})),
                }
            }
            ("DELETE", Some(path)) => {
                self.pending.remove(path.trim_start_matches('/'));
                Outcome::bytes(200, Bytes::new())
            }
            _ => request.unplayed("FakeGmapsScraperClient"),
        }
    }

    fn create(&mut self, request: &FakeRequest) -> Outcome {
        let job: Job = match self.steering.record("scrape") {
            Ok(()) => {
                let body: Map<String, Value> = request.json().unwrap_or_default();
                let Some(call) = call_of(&body) else {
                    return Outcome::json(422, &json!({"message": "unreadable job"}));
                };
                Job::Done(csv_of(&self.run(body, call)))
            }
            Err(PlacesError::Status { status, .. }) => {
                return FakeHttpFailure::status(status, Value::Null).outcome();
            }
            Err(PlacesError::GmapsScraperJob(error)) => Job::Failed(error.reason.or(error.message)),
            Err(error) => {
                return Outcome::Transport(HttpClientError::InvalidUrl(error.to_string()));
            }
        };
        let id: String = format!("fake-{}", self.steering.calls().len());
        self.pending.insert(id.clone(), job);
        Outcome::json(201, &json!({"id": id}))
    }
}
