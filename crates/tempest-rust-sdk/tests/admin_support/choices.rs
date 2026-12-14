//! The form-rule scenarios: the tickets admin with its two fixed-value
//! columns (`scripts/python_admin_choices_fixtures.py`) and the items admin
//! with its row locks (`scripts/python_admin_locks_fixtures.py`), and the
//! items that duplicate (`scripts/python_admin_duplicate_fixtures.py`).

use indexmap::IndexMap;
use tempest_rust_sdk::admin::{
    AdminEditValidator, AdminModel, AdminModelOptions, AdminReadonlyFieldsFor, AdminValue,
};

use super::models::{ch_tickets, dp_items, dp_plain, lk_items, users};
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

fn closed(row: &tempest_rust_sdk::admin::AdminRow) -> bool {
    row.get("status") == Some(&AdminValue::Text("closed".to_owned()))
}

pub fn locks_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<lk_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "status", "reason"])),
            readonly_fields_for: Some(AdminReadonlyFieldsFor::new(|row| {
                if closed(row) {
                    strings(&["reason"])
                } else {
                    Vec::new()
                }
            })),
            validate_edit: Some(AdminEditValidator::new(|row, form| {
                let mut errors: IndexMap<String, String> = IndexMap::new();
                if closed(row) && form.get("note").is_some_and(|note| !note.trim().is_empty()) {
                    errors.insert(
                        "note".to_owned(),
                        "Um item fechado não recebe nota.".to_owned(),
                    );
                }
                errors
            })),
            ..AdminModelOptions::default()
        })
        .expect("lk_items"),
    ]
}

pub fn duplicate_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<dp_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "sku", "price"])),
            can_duplicate: true,
            ..AdminModelOptions::default()
        })
        .expect("dp_items"),
        AdminModel::new::<dp_plain::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name"])),
            ..AdminModelOptions::default()
        })
        .expect("dp_plain"),
    ]
}
