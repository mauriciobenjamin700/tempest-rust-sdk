//! Attempts to get a Mercado Pago simulation into production.
//!
//! `ENV` belongs to the whole process, so each attempt runs in a child: this
//! same binary, with the environment and the `.env` of the case. The child
//! tries every way in and prints which ones opened.
#![cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;

use serde_json::{Value, json};
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoCardProvider, MercadoPagoConfigError, MercadoPagoPixProvider,
    MercadoPagoProviderForOptions, MercadoPagoProviderOptions, MercadoPagoRouterOptions,
    MercadoPagoSimulationSource, MercadoPagoSimulator, MercadoPagoSimulatorOptions,
    RemoteMercadoPagoSimulation, ensure_simulation_allowed, make_mercado_pago_router,
    mercado_pago_provider_for,
};
use tempest_rust_sdk::settings::{
    AppEnvironment, BaseAppSettings, MercadoPagoSettings, SecretStr, SettingsSources,
};
use tempest_rust_sdk::testing::fakes::FakeMercadoPagoOrdersApi;

const MARK: &str = "guard-report:";

fn opened<T>(attempt: Result<T, MercadoPagoConfigError>) -> bool {
    match attempt {
        Ok(_) => true,
        Err(MercadoPagoConfigError::NotAllowed(message)) => {
            assert!(
                message.contains("needs ENV=development or ENV=test"),
                "{message}"
            );
            false
        }
        Err(error) => panic!("another refusal: {error}"),
    }
}

/// Every way to a simulation, given `settings` and `environment`.
fn attempts(settings: Option<&MercadoPagoSettings>, environment: Option<AppEnvironment>) -> Value {
    let api: FakeMercadoPagoOrdersApi = FakeMercadoPagoOrdersApi::default();
    let provider: MercadoPagoPixProvider =
        MercadoPagoPixProvider::new(api.http_client(), MercadoPagoProviderOptions::default());
    let remote: RemoteMercadoPagoSimulation =
        RemoteMercadoPagoSimulation::new("http://127.0.0.1:9", None).expect("a client");
    let options = || MercadoPagoProviderForOptions {
        simulate: true,
        environment,
        ..MercadoPagoProviderForOptions::default()
    };
    let secret = || Some(SecretStr::new("guard".to_owned()));
    let routes = |simulation: MercadoPagoSimulationSource| {
        make_mercado_pago_router::<()>(
            Arc::new(provider.clone()),
            Arc::new(|_| Box::pin(async { Ok(()) })),
            MercadoPagoRouterOptions {
                secret: secret(),
                settings: settings.cloned(),
                environment,
                simulation: Some(simulation),
                ..MercadoPagoRouterOptions::default()
            },
        )
    };
    let simulator = MercadoPagoSimulator::new(
        Arc::new(api.clone()),
        MercadoPagoSimulatorOptions {
            secret: secret(),
            settings: settings.cloned(),
            environment,
            target: None,
        },
    );
    json!([
        opened(mercado_pago_provider_for::<MercadoPagoPixProvider>(
            settings,
            options()
        )),
        opened(mercado_pago_provider_for::<MercadoPagoCardProvider>(
            settings,
            MercadoPagoProviderForOptions {
                simulation_api: Some(api.clone()),
                ..options()
            }
        )),
        opened(routes(MercadoPagoSimulationSource::Backend(Arc::new(
            api.clone()
        )))),
        opened(routes(MercadoPagoSimulationSource::Backend(Arc::new(
            remote
        )))),
        opened(simulator),
        opened(ensure_simulation_allowed(settings, environment, "a test")),
    ])
}

/// What runs in the child. Alone, it does nothing.
#[test]
fn guard_child() {
    if std::env::var_os("TEMPEST_MP_GUARD_CHILD").is_none() {
        return;
    }
    let settings: MercadoPagoSettings = MercadoPagoSettings::load_from(
        SettingsSources::new().with_env("MERCADOPAGO_WEBHOOK_SECRET", "guard"),
    )
    .expect("settings");
    let report: Value = json!({
        "nothing": attempts(None, None),
        "settings": attempts(Some(&settings), None),
        "production": attempts(None, Some(AppEnvironment::Production)),
        "development": attempts(Some(&settings), Some(AppEnvironment::Development)),
    });
    println!("{MARK}{report}");
}

/// Which attempts opened with `ENV` and a `.env` as given: all, none, or a
/// panic when the ways in disagree.
fn ways_in(process: Option<&str>, dotenv: Option<&str>) -> Vec<(String, bool)> {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("tempest-mp-guard-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&folder).expect("a folder");
    if let Some(dotenv) = dotenv {
        std::fs::write(folder.join(".env"), dotenv).expect("a file");
    }
    let mut child: Command = Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args(["--exact", "guard_child", "--nocapture", "--test-threads=1"])
        .env_remove("ENV")
        .env_remove("MERCADOPAGO_WEBHOOK_SECRET")
        .env("TEMPEST_MP_GUARD_CHILD", "1")
        .current_dir(&folder);
    if let Some(process) = process {
        child.env("ENV", process);
    }
    let output: Output = child.output().expect("the child ran");
    std::fs::remove_dir_all(&folder).expect("removes");
    let printed: String = String::from_utf8_lossy(&output.stdout).into_owned();
    let report: &str = printed
        .split_once(MARK)
        .unwrap_or_else(|| panic!("{printed} {}", String::from_utf8_lossy(&output.stderr)))
        .1
        .lines()
        .next()
        .expect("a line");
    let report: Value = serde_json::from_str(report).expect("JSON");
    report
        .as_object()
        .expect("object")
        .iter()
        .map(|(name, found)| {
            let found: &Vec<Value> = found.as_array().expect("array");
            assert!(
                found.iter().all(|one| *one == found[0]),
                "{name}: {found:?}"
            );
            (name.clone(), found[0] == true)
        })
        .collect()
}

fn assert_ways(process: Option<&str>, dotenv: Option<&str>, expected: &[&str]) {
    let open: Vec<String> = ways_in(process, dotenv)
        .into_iter()
        .filter(|(_, open)| *open)
        .map(|(name, _)| name)
        .collect();
    assert_eq!(open, expected, "ENV={process:?} .env={dotenv:?}");
}

/// A host that forgot `ENV` is production, unless the service says
/// otherwise itself.
#[test]
fn without_env_only_the_service_can_allow_it() {
    assert_ways(None, None, &["development"]);
    assert_ways(None, Some("OTHER=1\n"), &["development"]);
}

/// Nothing the code passes opens a simulation in a process whose `ENV` is
/// not development or test, whatever a forgotten `.env` says.
#[test]
fn a_production_process_never_simulates() {
    for process in [
        "production",
        "",
        " ",
        "Development",
        "TEST",
        "test ",
        "staging",
        "development\n",
        "dev",
    ] {
        assert_ways(Some(process), None, &[]);
        assert_ways(Some(process), Some("ENV=development\n"), &[]);
    }
}

/// `ENV=development` in the process opens it, but not for a service that
/// says it is production.
#[test]
fn a_development_process_simulates() {
    for process in ["development", "test"] {
        assert_ways(Some(process), None, &["nothing", "settings", "development"]);
    }
}

/// The `.env` counts only when the caller gives no settings of its own.
#[test]
fn a_dotenv_is_read_as_the_settings_read_it() {
    assert_ways(None, Some("ENV=test\n"), &["nothing", "development"]);
    assert_ways(None, Some("ENV=production\n"), &["development"]);
    assert_ways(None, Some("ENV=staging\n"), &["development"]);
}
