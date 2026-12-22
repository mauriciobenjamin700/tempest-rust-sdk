# Places: Google Places and Google Maps scraper

Two points-of-interest providers behind the same `PlacesBackend` as
[Overpass](geo.md): the Google Places API (New) v1, billed by the fields you ask
for, and the `gosom/google-maps-scraper` sidecar, hosted by you. It is the port
of `tempest_fastapi_sdk.integrations.places`, compared byte for byte with Python
v1.0.0 in `tests/places_integrations_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["geo", "http", "settings"] }
```

`geo` and `http` are enough; `settings` is only there to read the environment.

## One business rule, any provider

Write the service against `&dyn PlacesBackend`. Moving from Overpass to Google
or to the scraper only changes what is built when the program starts.

```rust
use tempest_rust_sdk::geo::{Coordinate, PlacesBackend, PlacesError};
use tempest_rust_sdk::integrations::places::gmaps_scraper::{
    GmapsScraperClient, GmapsScraperClientOptions, gmaps_scraper_http_client,
};
use tempest_rust_sdk::integrations::places::google_places::{
    GooglePlacesClient, google_places_http_client,
};

async fn names(places: &dyn PlacesBackend, here: Coordinate) -> Result<Vec<String>, PlacesError> {
    let found = places.search_nearby(&here, 800).await?;
    Ok(found.into_iter().map(|place| place.name).collect())
}

let google = GooglePlacesClient::new(
    google_places_http_client("key", Default::default()).unwrap(),
);
let scraper = GmapsScraperClient::new(
    gmaps_scraper_http_client("http://gmaps-scraper:8080", Default::default()).unwrap(),
    GmapsScraperClientOptions {
        default_keywords: vec!["padaria".to_owned()],
        ..Default::default()
    },
)
.unwrap();

let here = Coordinate::new(-5.0892, -42.8019);
# drop(
names(&google, here)
# );
# drop(
names(&scraper, here)
# );
```

## Google Places

`GooglePlacesSettings` reads `GOOGLE_PLACES_API_KEY`, `GOOGLE_PLACES_BASE_URL`
and `GOOGLE_PLACES_TIMEOUT`. The key goes out in the `X-Goog-Api-Key` header,
never in the URL, and shows up in no `Debug`, error or log line.

```rust
use tempest_rust_sdk::geo::{Coordinate, PlacesError};
use tempest_rust_sdk::integrations::places::google_places::{
    GooglePlacesClient, GooglePlacesNearbyOptions, google_places_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, GooglePlacesSettings, SettingsSources};

async fn pharmacy_sites(client: &GooglePlacesClient) -> Result<Vec<String>, PlacesError> {
    let found = client
        .search_nearby_with_options(
            &Coordinate::new(-23.5505, -46.6333),
            GooglePlacesNearbyOptions {
                radius_m: 1000,
                included_types: vec!["pharmacy".to_owned()],
                max_results: 10,
                ..Default::default()
            },
        )
        .await?;
    let mut sites: Vec<String> = Vec::new();
    for place in found {
        let site = match place.website_uri {
            Some(site) => Some(site),
            None => client.get_place_website(&place.external_id).await?,
        };
        sites.extend(site);
    }
    Ok(sites)
}

let settings = GooglePlacesSettings::load_from(
    SettingsSources::new().with_env("GOOGLE_PLACES_API_KEY", "key"),
)
.unwrap();
let kwargs = settings.google_places_http_kwargs();
let http = google_places_http_client(&kwargs.api_key, (&kwargs).into()).unwrap();
let client = GooglePlacesClient::new(http);
# drop(pharmacy_sites(&client));
```

- **You pay for what you ask.** The default `field_mask` only has what
  `PlaceSchema` reads. `get_place_details` asks for three fields and
  `get_place_website` for one.
- **A place that does not exist is `None`.** That holds for both lookups by id.
  An id that is empty or has a `/`, a `\`, a `..` or a control character is
  refused before the network.
- **Everything else is an error.** An answer that is not `2xx`, the network, an
  open circuit and a body that is not a JSON object become
  `PlacesError::GooglePlaces`.

For a payload kept in a cache, `parse_google_places` reads without network:

```rust
use tempest_rust_sdk::integrations::places::google_places::parse_google_places;

let payload = serde_json::json!({
    "places": [{
        "id": "ChIJN1t_tDeuEmsRUsoyG83frY4",
        "displayName": {"text": "Café da Avenida", "languageCode": "pt"},
        "location": {"latitude": -23.5614, "longitude": -46.6559},
        "types": ["cafe", "bakery"],
        "rating": 4.8,
    }],
});
let places = parse_google_places(payload.as_object().unwrap());
assert_eq!(places[0].name, "Café da Avenida");
assert_eq!(places[0].rating, Some(4.8));
```

## Google Maps scraper

`scrape` creates a job on the sidecar, polls it until it is `ok`, downloads the
CSV and **always** deletes the job, also when it fails or runs out of time.

```rust
use tempest_rust_sdk::geo::{Coordinate, PlaceSchema, PlacesError};
use tempest_rust_sdk::integrations::places::gmaps_scraper::{
    GmapsBuildJobOptions, GmapsScrapeOptions, GmapsScraperClient, GmapsScraperClientOptions,
    gmaps_scraper_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, GmapsScraperSettings, SettingsSources};

async fn bakeries(client: &GmapsScraperClient) -> Result<Vec<PlaceSchema>, PlacesError> {
    client
        .scrape(
            &Coordinate::new(-5.0892, -42.8019),
            &["padaria", "supermercado"],
            GmapsScrapeOptions::default(),
        )
        .await
}

let settings = GmapsScraperSettings::load_from(
    SettingsSources::new().with_env("GMAPS_SCRAPER_URL", "http://gmaps-scraper:8080"),
)
.unwrap();
let kwargs = settings.gmaps_scraper_http_kwargs();
let http = gmaps_scraper_http_client(&kwargs.base_url, (&kwargs).into()).unwrap();
let client = GmapsScraperClient::new(
    http,
    GmapsScraperClientOptions {
        max_time_seconds: settings.gmaps_scraper_max_time_seconds,
        poll_seconds: settings.gmaps_scraper_poll_seconds,
        wait_seconds: settings.gmaps_scraper_wait_seconds,
        ..Default::default()
    },
)
.unwrap();
# drop(bakeries(&client));

let job = GmapsScraperClient::build_job(
    &Coordinate::new(-23.5505, -46.6333),
    &["cafeteria"],
    &GmapsBuildJobOptions::default(),
)
.unwrap();
assert_eq!(job["fast_mode"], true);
assert_eq!(job["email"], false);
assert_eq!(job["max_time"], 180_000_000_000_i64);
```

- **No browser by accident.** `fast_mode` is always `true`, `email` always
  `false`, and there is no `proxies` field: no option turns them on.
- **A minimum budget.** `max_time_seconds` below `180` is refused before the
  network.
- **The sidecar's id is checked.** An `id` with a `/`, a `..`, a `%` or a blank
  is refused before it becomes a URL.
- **The keywords are yours.** `search_nearby` uses the `default_keywords`, or
  the `included_types` of `search_nearby_with_options`.

!!! warning "Keep it off the request path"
    A job takes from seconds to minutes. Run it in a task, and leave the sidecar
    on the internal network only: do not publish its port.

`parse_gmaps_csv` reads a CSV you already downloaded. It drops repeated
`place_id`s, turns the state into its UF and a Brazilian phone into
`+55 DD ...`, the Google Places format:

```rust
use tempest_rust_sdk::integrations::places::gmaps_scraper::parse_gmaps_csv;

let csv = "place_id,title,latitude,longitude,phone,complete_address\n\
           p1,Padaria Central,-5.08,-42.80,(86)99407-0266,\"{\"\"state\"\": \"\"State of Piauí\"\"}\"\n";
let places = parse_gmaps_csv(csv).unwrap();
assert_eq!(places[0].phone.as_deref(), Some("+55 86 99407-0266"));
assert_eq!(places[0].state.as_deref(), Some("PI"));
```

## Errors

The clients answer `PlacesError`, and `?` in a handler turns it into `AppError`:

| Variant | When | Response |
| --- | --- | --- |
| `GooglePlaces` | Google refused or did not answer | `502` `GOOGLE_PLACES_ERROR` |
| `GmapsScraperJob` | the job failed or ran out of time | `502` `GMAPS_SCRAPER_JOB_ERROR` |
| `Invalid` | an argument out of its domain | `500` |
| `Status`, `Backend` | a sidecar answer that is not `2xx`, the network or an unreadable answer | `500` |

The `500` does not show the cause: it goes to the log.

## Different from Python

- `parse_gmaps_csv` returns a `Result`: a broken CSV, which raises `csv.Error`
  in Python, is `PlacesError::Backend`.
- Dropping `scrape` halfway (the client went away, a `tokio::time::timeout`)
  deletes the job, as Python's `finally` does, but from a task of its own: the
  runtime has to stay alive.
- There is no `transport=`: in a test, point the URL at a local server.

## Recap

- Both clients are a `PlacesBackend`, so the service does not know who answers.
- `GooglePlacesClient` searches by radius, by id and for the website alone,
  paying for the fields it asks for.
- `GmapsScraperClient` creates, follows and always deletes the sidecar's job.
- `parse_google_places` and `parse_gmaps_csv` read stored data, with no network.
