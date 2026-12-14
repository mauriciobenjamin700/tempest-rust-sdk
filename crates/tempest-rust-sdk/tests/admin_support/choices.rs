//! The `choices` scenario: the tickets admin with its two fixed-value
//! columns, as `scripts/python_admin_choices_fixtures.py` declares them.

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};

use super::models::{ch_tickets, users};
use super::strings;

fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

pub fn choices_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<ch_tickets::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status", "priority"])),
            list_filter: strings(&["status"]),
            choices: vec![
                (
                    "status".to_owned(),
                    pairs(&[("open", "Aberto"), ("closed", "Fechado")]),
                ),
                (
                    "priority".to_owned(),
                    pairs(&[("low", "low"), ("high", "high")]),
                ),
            ],
            ..AdminModelOptions::default()
        })
        .expect("ch_tickets"),
    ]
}
