//! The `metrics` scenarios: dashboard cards and indicator areas over the
//! users table, as `scripts/python_admin_metrics_fixtures.py` declares
//! them.

use std::sync::Arc;

use chrono::{Datelike, Duration, NaiveDate};
use indexmap::IndexMap;
use sea_orm::{EntityTrait, PaginatorTrait};
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminModel, AdminModelOptions, AdminSiteOptions, AdminSurface, AdminSurfacePolicy, AdminValue,
    CardData, DateRange, DateRangeFilter, MetricCard, MetricField, MetricFieldValue,
    MetricPartition, MetricSeries, MetricSeriesKind, MetricTrend, MetricValue, MetricsArea,
    MetricsAreaOptions, MetricsRecord, SeriesLabel, Threshold,
};
use tempest_rust_sdk::exceptions::AppError;

use super::models::users;
use super::{site_options, strings};

pub fn metrics_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
    ]
}

fn failure(message: &str) -> AppError {
    AppError {
        message: message.to_owned(),
        ..AppError::default()
    }
}

fn day(year: i32, month: u32, date: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, date).expect("date")
}

fn series(points: Vec<(SeriesLabel, f64)>, kind: MetricSeriesKind) -> MetricSeries {
    MetricSeries::new(points, kind).expect("finite")
}

fn partition(segments: &[(&str, f64)]) -> MetricPartition {
    MetricPartition::new(
        segments
            .iter()
            .map(|(label, value)| ((*label).to_owned(), *value))
            .collect(),
    )
}

fn constant(label: &str, data: CardData) -> MetricCard {
    MetricCard::new(label, move |_db| {
        let data: CardData = data.clone();
        async move { Ok(data) }
    })
}

fn signups() -> CardData {
    let first: NaiveDate = day(2025, 12, 24);
    let points: Vec<(SeriesLabel, f64)> = (0..10_i32)
        .map(|offset| {
            (
                SeriesLabel::from(first + Duration::days(i64::from(offset))),
                f64::from((offset * 5) % 7) + 0.5,
            )
        })
        .collect();
    series(points, MetricSeriesKind::Line)
        .with_unit("users")
        .with_total()
        .with_average()
        .into()
}

fn cards() -> Vec<MetricCard> {
    vec![
        MetricCard::new("Users", |db| async move {
            let count: u64 = users::Entity::find()
                .count(&db)
                .await
                .map_err(AppError::from)?;
            Ok(
                MetricValue::new(AdminValue::Int(i64::try_from(count).unwrap_or_default()))
                    .with_unit("accounts")
                    .into(),
            )
        })
        .with_help_text("Every account"),
        constant(
            "Revenue",
            MetricTrend::new(1250.5, 1000.0).with_unit("BRL").into(),
        ),
        constant("Refunds", MetricTrend::new(3.0, 0.0).into()),
        constant("Churn", MetricTrend::new(2.0, 4.0).into()),
        constant("Steady", MetricTrend::new(5.0, 5.0).into()),
        constant(
            "Plans",
            partition(&[("Free", 3.0), ("Pro", 1.0), ("Team", 0.0)]).into(),
        ),
        MetricCard::new("Broken", |_db| async { Err(failure("card exploded")) }),
        constant("Signups", signups()).with_help_text("Per day"),
        constant("Nobody", partition(&[]).into()),
        constant(
            "Status",
            MetricValue::new(AdminValue::Text("ok".to_owned())).into(),
        ),
    ]
}

fn ride_fields() -> Vec<MetricField> {
    vec![
        MetricField::new("created")
            .with_title("Rides created")
            .with_description("Since launch"),
        MetricField::new("wait").with_title("Wait"),
        MetricField::new("trend").with_title("Trend"),
        MetricField::new("rating"),
        MetricField::new("label").with_title("Label"),
        MetricField::new("parts").with_title("Parts"),
        MetricField::new("daily")
            .with_title("Daily balance")
            .with_description("Last three days"),
    ]
}

fn ride_record() -> MetricsRecord {
    MetricsRecord::from([
        ("created".to_owned(), MetricFieldValue::from(120_i64)),
        ("wait".to_owned(), 7.5.into()),
        (
            "trend".to_owned(),
            MetricTrend::new(3.0, 4.0).with_unit("pts").into(),
        ),
        ("rating".to_owned(), 3.9.into()),
        ("label".to_owned(), "beta".into()),
        (
            "parts".to_owned(),
            partition(&[("Car", 2.0), ("Bike", 6.0)]).into(),
        ),
        (
            "daily".to_owned(),
            series(
                vec![
                    (SeriesLabel::from("Mon"), 4.0),
                    (SeriesLabel::from("Tue"), -2.0),
                    (SeriesLabel::from("Wed"), 1.5),
                ],
                MetricSeriesKind::Bar,
            )
            .with_unit("BRL")
            .with_total()
            .into(),
        ),
    ])
}

fn threshold(green: f64, yellow: f64, lower_is_better: bool) -> Threshold {
    Threshold::new(green, yellow, lower_is_better).expect("ordered")
}

fn rides() -> MetricsArea {
    MetricsArea::new(
        "Rides",
        ride_fields(),
        |_db, _period| async { Ok(ride_record()) },
        MetricsAreaOptions {
            thresholds: IndexMap::from([
                ("created".to_owned(), threshold(100.0, 40.0, false)),
                ("wait".to_owned(), threshold(5.0, 10.0, true)),
                ("trend".to_owned(), threshold(10.0, 5.0, false)),
                ("rating".to_owned(), threshold(4.5, 4.0, false)),
                ("parts".to_owned(), threshold(1.0, 0.0, false)),
            ]),
            units: IndexMap::from([
                ("created".to_owned(), "rides".to_owned()),
                ("wait".to_owned(), "min".to_owned()),
            ]),
            date_range: None,
        },
    )
    .expect("rides")
}

fn access_record(period: Option<DateRange>) -> MetricsRecord {
    let period: DateRange = period.expect("a period");
    let days: i64 = period.days();
    let points: Vec<(SeriesLabel, f64)> = (0..days)
        .map(|offset| {
            let value: i64 = ((i64::from(period.start.day()) + offset) * 7) % 11;
            #[expect(clippy::cast_precision_loss, reason = "small test values")]
            let value: f64 = value as f64;
            (
                SeriesLabel::from(period.start + Duration::days(offset)),
                value,
            )
        })
        .collect();
    MetricsRecord::from([
        (
            "accesses".to_owned(),
            series(points.clone(), MetricSeriesKind::Line)
                .with_unit("hits")
                .with_total()
                .into(),
        ),
        ("days".to_owned(), MetricFieldValue::from(days)),
        (
            "weekly".to_owned(),
            series(points, MetricSeriesKind::Bar).with_average().into(),
        ),
    ])
}

fn accesses() -> MetricsArea {
    MetricsArea::new(
        "Accesses per day",
        vec![
            MetricField::new("accesses").with_title("Accesses per day"),
            MetricField::new("days").with_title("Days"),
            MetricField::new("weekly").with_title("Accesses (bars)"),
        ],
        |_db, period| async move { Ok(access_record(period)) },
        MetricsAreaOptions {
            units: IndexMap::from([("days".to_owned(), "days".to_owned())]),
            date_range: Some(DateRangeFilter::new(7, 40).expect("lengths")),
            ..MetricsAreaOptions::default()
        },
    )
    .expect("accesses")
}

fn empty_record() -> MetricsRecord {
    MetricsRecord::from([
        (
            "series".to_owned(),
            series(Vec::new(), MetricSeriesKind::Line).into(),
        ),
        ("total".to_owned(), MetricFieldValue::from(0_i64)),
        ("parts".to_owned(), partition(&[]).into()),
    ])
}

fn areas() -> Vec<MetricsArea> {
    vec![
        rides(),
        accesses(),
        MetricsArea::new(
            "Empty",
            vec![
                MetricField::new("series").with_title("Nothing yet"),
                MetricField::new("total").with_title("Total"),
                MetricField::new("parts").with_title("No parts"),
            ],
            |_db, _period| async { Ok(empty_record()) },
            MetricsAreaOptions::default(),
        )
        .expect("empty"),
        MetricsArea::new(
            "Broken!",
            ride_fields(),
            |_db, _period| async { Err(failure("service exploded")) },
            MetricsAreaOptions::default(),
        )
        .expect("broken"),
        MetricsArea::new(
            "Mismatch",
            ride_fields(),
            |_db, _period| async { Ok(empty_record()) },
            MetricsAreaOptions::default(),
        )
        .expect("mismatch"),
    ]
}

/// The site options of a scenario: the recorded ones, plus the cards and
/// areas of a metrics scenario.
pub fn scenario_site_options(scenario: &Value) -> AdminSiteOptions {
    let mut options: AdminSiteOptions = site_options(&scenario["site"]);
    if scenario["name"]
        .as_str()
        .is_some_and(|name| name.starts_with("metrics"))
    {
        options.dashboard_cards = cards();
        options.metrics_areas = areas();
    }
    #[cfg(feature = "geo")]
    super::location_map::add_location_maps(scenario, &mut options);
    options
}

/// The `surface_policy` opening only the metrics areas, when the scenario
/// recorded one.
pub fn scenario_surface_policy(scenario: &Value) -> Option<AdminSurfacePolicy<users::Model>> {
    (scenario["surface_policy"] == true).then(|| -> AdminSurfacePolicy<users::Model> {
        Arc::new(|_principal: &users::Model, surface: AdminSurface| {
            surface == AdminSurface::Metrics
        })
    })
}
