//! The `import` scenario: `im_items` imported from CSV under a row scope,
//! as `scripts/python_admin_import_fixtures.py` declares it.

use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRowScope};

use super::models::users;
use super::strings;

pub mod im_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ImItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "im_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))", unique)]
        pub title: String,
        pub qty: i64,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub fn import_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<im_items::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "qty", "owner"])),
            can_import: true,
            ..AdminModelOptions::default()
        })
        .expect("im_items"),
    ]
}

pub fn import_scope() -> AdminRowScope<users::Model> {
    Arc::new(|principal: &users::Model, admin: &AdminModel| {
        (admin.get_slug() == "im_items")
            .then(|| Condition::all().add(im_items::Column::Owner.eq(principal.email.clone())))
    })
}

/// Standard base64 with `=` padding: the `body_base64` of a step whose
/// upload is binary (an `.xlsx`).
fn decode_base64(encoded: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out: Vec<u8> = Vec::with_capacity(encoded.len() / 4 * 3);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in encoded.bytes().filter(|byte| *byte != b'=') {
        let value: u32 = u32::try_from(
            ALPHABET
                .iter()
                .position(|letter| *letter == byte)
                .expect("base64 letter"),
        )
        .expect("index");
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xFF).expect("byte"));
        }
    }
    out
}

/// The body a step sent: `body_base64` decoded, else the text `body`.
pub fn recorded_body(recorded: &serde_json::Value) -> Option<Vec<u8>> {
    recorded["body_base64"].as_str().map_or_else(
        || {
            recorded["body"]
                .as_str()
                .map(|text| text.as_bytes().to_vec())
        },
        |encoded| Some(decode_base64(encoded)),
    )
}

/// `body` with the value of its `payload` hidden input blanked: the
/// import preview's signed, zlib-compressed CSV.
pub fn without_payload(body: &str) -> String {
    const MARKER: &str = "name=\"payload\" value=\"";
    let Some(start) = body.find(MARKER).map(|index| index + MARKER.len()) else {
        return body.to_owned();
    };
    let end: usize = body[start..]
        .find('"')
        .map_or(body.len(), |index| start + index);
    format!("{}{}", &body[..start], &body[end..])
}
