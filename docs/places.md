# Lugares: Google Places e Google Maps scraper

Dois provedores de pontos de interesse atrás do mesmo `PlacesBackend` do
[Overpass](geo.md): a Google Places API (New) v1, paga por campo pedido, e o
sidecar `gosom/google-maps-scraper`, hospedado por você. É o porte de
`tempest_fastapi_sdk.integrations.places`, comparado byte a byte com o Python
v1.0.0 em `tests/places_integrations_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["geo", "http", "settings"] }
```

`geo` e `http` bastam; `settings` só entra para ler as variáveis de ambiente.

## Uma regra de negócio, qualquer provedor

Escreva o serviço contra `&dyn PlacesBackend`. Trocar o Overpass pelo Google ou
pelo scraper muda só quem é construído no início do programa.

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
    google_places_http_client("chave", Default::default()).unwrap(),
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

`GooglePlacesSettings` lê `GOOGLE_PLACES_API_KEY`, `GOOGLE_PLACES_BASE_URL` e
`GOOGLE_PLACES_TIMEOUT`. A chave vai no header `X-Goog-Api-Key`, nunca na URL,
e não aparece em `Debug`, em erro nem em log.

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
    SettingsSources::new().with_env("GOOGLE_PLACES_API_KEY", "chave"),
)
.unwrap();
let kwargs = settings.google_places_http_kwargs();
let http = google_places_http_client(&kwargs.api_key, (&kwargs).into()).unwrap();
let client = GooglePlacesClient::new(http);
# drop(pharmacy_sites(&client));
```

- **Você paga pelo que pede.** O `field_mask` padrão traz só o que o
  `PlaceSchema` lê. `get_place_details` pede três campos e
  `get_place_website`, um.
- **Lugar que não existe é `None`.** Vale para as duas buscas por id. Um id
  vazio, com `/`, `\`, `..` ou caractere de controle é recusado antes da rede.
- **O resto é erro.** Resposta fora de `2xx`, rede, circuito aberto e corpo que
  não é objeto JSON viram `PlacesError::GooglePlaces`.

Para um payload guardado em cache, `parse_google_places` lê sem rede:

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

`scrape` cria um job no sidecar, consulta até ele ficar `ok`, baixa o CSV e
**sempre** apaga o job, também quando ele falha ou estoura o prazo.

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

- **Sem navegador por engano.** `fast_mode` é sempre `true`, `email` sempre
  `false`, e não há campo `proxies`: nenhuma opção liga isso.
- **Prazo mínimo.** `max_time_seconds` abaixo de `180` é recusado antes da rede.
- **Id do sidecar é conferido.** Um `id` com `/`, `..`, `%` ou espaço é recusado
  antes de virar URL.
- **Palavras-chave são suas.** No `search_nearby`, valem as
  `default_keywords`, ou os `included_types` de `search_nearby_with_options`.

!!! warning "Fora do caminho da requisição"
    Um job leva de segundos a minutos. Rode-o numa task, e deixe o sidecar só na
    rede interna: não publique a porta dele.

`parse_gmaps_csv` lê um CSV já baixado. Ele tira repetidos por `place_id`,
transforma o estado em UF e o telefone brasileiro em `+55 DD ...`, o formato do
Google Places:

```rust
use tempest_rust_sdk::integrations::places::gmaps_scraper::parse_gmaps_csv;

let csv = "place_id,title,latitude,longitude,phone,complete_address\n\
           p1,Padaria Central,-5.08,-42.80,(86)99407-0266,\"{\"\"state\"\": \"\"State of Piauí\"\"}\"\n";
let places = parse_gmaps_csv(csv).unwrap();
assert_eq!(places[0].phone.as_deref(), Some("+55 86 99407-0266"));
assert_eq!(places[0].state.as_deref(), Some("PI"));
```

## Erros

Os clientes devolvem `PlacesError`, e `?` num handler o converte em `AppError`:

| Variante | Quando | Resposta |
| --- | --- | --- |
| `GooglePlaces` | o Google recusou ou não respondeu | `502` `GOOGLE_PLACES_ERROR` |
| `GmapsScraperJob` | o job falhou ou estourou o prazo | `502` `GMAPS_SCRAPER_JOB_ERROR` |
| `Invalid` | argumento fora do domínio | `500` |
| `Status`, `Backend` | sidecar fora de `2xx`, rede ou resposta ilegível | `500` |

O `500` não mostra a causa: ela vai para o log.

## Diferente do Python

- `parse_gmaps_csv` devolve `Result`: um CSV quebrado, que no Python levanta
  `csv.Error`, é `PlacesError::Backend`.
- Largar o `scrape` no meio (o cliente foi embora, um `tokio::time::timeout`)
  apaga o job, como o `finally` do Python, mas numa task própria: o runtime
  precisa continuar vivo.
- Não há `transport=`: em teste, aponte a URL para um servidor local.

## Recapitulando

- Os dois clientes são `PlacesBackend`, então o serviço não sabe quem responde.
- `GooglePlacesClient` busca por raio, por id e só o site, pagando pelos campos
  pedidos.
- `GmapsScraperClient` cria, acompanha e sempre apaga o job do sidecar.
- `parse_google_places` e `parse_gmaps_csv` leem dados guardados, sem rede.
