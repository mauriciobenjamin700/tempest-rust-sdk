//! The `#[model]` attribute: the port of the Python `BaseModel` mixins.

mod tables;

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::{Expr, ExprArray, Field, Fields, ItemStruct, Lit, LitStr};

use tables::{TableKind, table_fields, table_impl};

/// The arguments of `#[model(...)]`.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per #[model] keyword, as the attribute is written"
)]
struct ModelArgs {
    name: Option<LitStr>,
    integer_pk: bool,
    soft_delete: bool,
    custom_behavior: bool,
    user: bool,
    mfa: bool,
    wallet_balance: bool,
    br_location: bool,
    geo_point: bool,
    secret_columns: Vec<LitStr>,
    audit_redact: Vec<LitStr>,
    table: Option<TableKind>,
    audit_request: bool,
}

/// Read a `["a", "b"]` list of string literals.
fn string_list(meta: &ParseNestedMeta<'_>) -> syn::Result<Vec<LitStr>> {
    let array: ExprArray = meta.value()?.parse()?;
    let mut items: Vec<LitStr> = Vec::new();
    for element in array.elems {
        match element {
            Expr::Lit(literal) => match literal.lit {
                Lit::Str(text) => items.push(text),
                other => return Err(syn::Error::new_spanned(other, "expected a string")),
            },
            other => return Err(syn::Error::new_spanned(other, "expected a string")),
        }
    }
    Ok(items)
}

impl ModelArgs {
    /// Read one `key` or `key = value` argument.
    fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        if meta.path.is_ident("name") {
            self.name = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("integer_pk") {
            self.integer_pk = true;
        } else if meta.path.is_ident("soft_delete") {
            self.soft_delete = true;
        } else if meta.path.is_ident("custom_behavior") {
            self.custom_behavior = true;
        } else if meta.path.is_ident("user") {
            self.user = true;
        } else if meta.path.is_ident("mfa") {
            self.mfa = true;
        } else if meta.path.is_ident("wallet_balance") {
            self.wallet_balance = true;
        } else if meta.path.is_ident("br_location") {
            self.br_location = true;
        } else if meta.path.is_ident("geo_point") {
            self.geo_point = true;
        } else if meta.path.is_ident("secret_columns") {
            self.secret_columns.extend(string_list(meta)?);
        } else if meta.path.is_ident("audit_redact") {
            self.audit_redact.extend(string_list(meta)?);
        } else if meta.path.is_ident("audit_request") {
            self.audit_request = true;
        } else if let Some(kind) = TableKind::of(&meta.path) {
            if self.table.is_some() {
                return Err(meta.error(format!(
                    "#[model] takes one table kind: {}",
                    TableKind::listed()
                )));
            }
            self.table = Some(kind);
        } else {
            return Err(meta.error(format!(
                "unknown #[model] argument: expected name, integer_pk, soft_delete, custom_behavior, user, mfa, wallet_balance, br_location, geo_point, secret_columns, audit_redact, audit_request, {}",
                TableKind::listed()
            )));
        }
        Ok(())
    }
}

/// Parse one field declaration written with `quote!`.
fn field(tokens: TokenStream2) -> syn::Result<Field> {
    Field::parse_named.parse2(tokens)
}

/// The columns `#[model(user)]` adds: Python's `BaseUserModel`.
fn user_fields(datetime: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Login identifier, unique and lowercased."] #[sea_orm(unique)] pub email: String },
        )?,
        field(quote! { #[doc = "Bcrypt hash of the password."] pub hashed_password: String })?,
        field(
            quote! { #[doc = "Whether the account reaches the admin site."] pub is_admin: bool },
        )?,
        field(
            quote! { #[doc = "The most recent successful login."] pub last_login_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "When ownership of the current e-mail was proven."] pub email_verified_at: Option<#datetime> },
        )?,
    ])
}

/// The columns `#[model(user, mfa)]` adds: Python's `MFAMixin`.
fn mfa_fields(datetime: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Base32 TOTP secret staged by enrollment; `None` until then."] pub totp_secret: Option<String> },
        )?,
        field(
            quote! { #[doc = "When enrollment was confirmed; `None` while MFA is not active."] pub totp_enabled_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "TOTP step of the last accepted code; a code at or below it is refused."] pub totp_last_step: Option<i32> },
        )?,
    ])
}

/// The columns `#[model(br_location)]` adds: Python's `BRLocationMixin`.
fn br_location_fields() -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Official IBGE name of the city."] #[sea_orm(column_type = "String(StringLen::N(64))", nullable)] pub city: Option<String> },
        )?,
        field(
            quote! { #[doc = "Two-letter acronym of the Brazilian state."] #[sea_orm(column_type = "String(StringLen::N(2))", nullable, indexed)] pub state: Option<String> },
        )?,
        field(
            quote! { #[doc = "Seven-digit IBGE code of the city."] #[sea_orm(nullable, indexed)] pub city_ibge_code: Option<i32> },
        )?,
    ])
}

/// `impl BrLocationMixin for Entity`, for `#[model(br_location)]`.
fn br_location_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::geo::BrLocationMixin for Entity {
            fn city_column() -> Column {
                Column::City
            }

            fn state_column() -> Column {
                Column::State
            }

            fn city_ibge_code_column() -> Column {
                Column::CityIbgeCode
            }
        }
    }
}

/// The columns `#[model(geo_point)]` adds: Python's `GeoPointMixin`.
fn geo_point_fields() -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(quote! { #[doc = "Latitude in decimal degrees (WGS84)."] pub latitude: f64 })?,
        field(quote! { #[doc = "Longitude in decimal degrees (WGS84)."] pub longitude: f64 })?,
    ])
}

/// `impl GeoPointMixin for Entity` and `Model::coordinate`, for
/// `#[model(geo_point)]`.
fn geo_point_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::geo::GeoPointMixin for Entity {
            fn latitude_column() -> Column {
                Column::Latitude
            }

            fn longitude_column() -> Column {
                Column::Longitude
            }
        }

        impl Model {
            /// Return this row's point as a [`Coordinate`](::tempest_rust_sdk::geo::Coordinate).
            #[must_use]
            pub const fn coordinate(&self) -> ::tempest_rust_sdk::geo::Coordinate {
                ::tempest_rust_sdk::geo::Coordinate::new(self.latitude, self.longitude)
            }
        }
    }
}

/// `impl BaseUserModel for Entity`, for `#[model(user)]`.
fn user_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::db::BaseUserModel for Entity {
            fn email_column() -> Column {
                Column::Email
            }

            fn hashed_password_column() -> Column {
                Column::HashedPassword
            }

            fn is_admin_column() -> Column {
                Column::IsAdmin
            }

            fn last_login_at_column() -> Column {
                Column::LastLoginAt
            }

            fn email_verified_at_column() -> Column {
                Column::EmailVerifiedAt
            }
        }
    }
}

/// The columns `#[model]` adds before the struct's own.
fn injected_fields(
    parsed: &ModelArgs,
    sea_orm: &TokenStream2,
    ident: &syn::Ident,
) -> syn::Result<Vec<Field>> {
    let datetime = quote!(#sea_orm::prelude::ChronoDateTimeUtc);
    let id: Field = if parsed.integer_pk {
        field(quote! { #[doc = "The primary key."] #[sea_orm(primary_key)] pub id: i64 })?
    } else {
        field(
            quote! { #[doc = "The primary key."] #[sea_orm(primary_key, auto_increment = false)] pub id: #sea_orm::prelude::Uuid },
        )?
    };
    let mut injected: Vec<Field> = vec![
        id,
        field(quote! { #[doc = "Whether the row is active."] pub is_active: bool })?,
        field(quote! { #[doc = "When the row was created."] pub created_at: #datetime })?,
        field(quote! { #[doc = "When the row last changed."] pub updated_at: #datetime })?,
    ];
    if parsed.soft_delete {
        injected.push(field(
            quote! { #[doc = "When the row was soft-deleted."] pub deleted_at: Option<#datetime> },
        )?);
    }
    if parsed.user {
        if parsed.integer_pk {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(user)] needs the UUID primary key of BaseUserModel",
            ));
        }
        injected.extend(user_fields(&datetime)?);
    }
    if parsed.mfa {
        if !parsed.user {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(mfa)] adds the MFAMixin columns to a user table: write #[model(..., user, mfa)]",
            ));
        }
        injected.extend(mfa_fields(&datetime)?);
    }
    if parsed.br_location {
        injected.extend(br_location_fields()?);
    }
    if parsed.geo_point {
        injected.extend(geo_point_fields()?);
    }
    if parsed.wallet_balance {
        injected.push(field(
            quote! { #[doc = "Wallet balance in integer cents."] #[sea_orm(default_value = 0)] pub wallet_cents: i64 },
        )?);
    }
    match parsed.table {
        Some(kind) => {
            if parsed.user {
                return Err(syn::Error::new_spanned(
                    ident,
                    "#[model] takes either user or an SDK table kind, not both",
                ));
            }
            if parsed.audit_request && kind != TableKind::AuditLog {
                return Err(syn::Error::new_spanned(
                    ident,
                    "#[model(audit_request)] adds the AuditRequestMixin columns to an audit table: write #[model(..., audit_log, audit_request)]",
                ));
            }
            injected.extend(table_fields(kind, parsed.audit_request, sea_orm)?);
        }
        None if parsed.audit_request => {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(audit_request)] adds the AuditRequestMixin columns to an audit table: write #[model(..., audit_log, audit_request)]",
            ));
        }
        None => {}
    }
    Ok(injected)
}

/// The column names in the order Python's mapper lists them
/// (`inspect(model).mapper.column_attrs`) for the class the model ports:
/// the model's own columns, then `BRLocationMixin`'s, then
/// `GeoPointMixin`'s, then `BaseUserModel`'s or the SDK table kind's, then
/// `BaseModel`'s, then `MFAMixin`'s, as
/// `class X(BRLocationMixin, GeoPointMixin, BaseUserModel, MFAMixin)` and
/// `class Y(BaseManualPayoutModel)` resolve them.
fn python_column_order(own: &[Field], injected: &[Field], parsed: &ModelArgs) -> Vec<LitStr> {
    const BASE: [&str; 5] = ["id", "is_active", "created_at", "updated_at", "deleted_at"];
    const MFA: [&str; 3] = ["totp_secret", "totp_enabled_at", "totp_last_step"];
    const BR: [&str; 3] = ["city", "state", "city_ibge_code"];
    const GEO_POINT: [&str; 2] = ["latitude", "longitude"];
    let name = |field: &Field| {
        field
            .ident
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    let injected_named = |keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        injected
            .iter()
            .map(name)
            .filter(|column| keep(column))
            .collect()
    };
    let mut order: Vec<String> = own.iter().map(name).collect();
    if parsed.br_location {
        order.extend(injected_named(&|column| BR.contains(&column)));
    }
    if parsed.geo_point {
        order.extend(injected_named(&|column| GEO_POINT.contains(&column)));
    }
    if parsed.user || parsed.table.is_some() {
        order.extend(injected_named(&|column| {
            !BASE.contains(&column)
                && !MFA.contains(&column)
                && !BR.contains(&column)
                && !GEO_POINT.contains(&column)
        }));
    }
    order.extend(injected_named(&|column| BASE.contains(&column)));
    order.extend(injected_named(&|column| {
        !BASE.contains(&column)
            && !BR.contains(&column)
            && !GEO_POINT.contains(&column)
            && ((parsed.user && MFA.contains(&column)) || (!parsed.user && parsed.table.is_none()))
    }));
    order
        .iter()
        .map(|column| LitStr::new(column, proc_macro2::Span::call_site()))
        .collect()
}

/// Refuse an `audit_redact` name that is not a column of the model.
fn check_audit_redact(
    redact: &[LitStr],
    columns: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
) -> syn::Result<()> {
    for redacted in redact {
        if !columns.iter().any(|column| {
            column
                .ident
                .as_ref()
                .is_some_and(|ident| *ident == redacted.value())
        }) {
            return Err(syn::Error::new_spanned(
                redacted,
                format!(
                    "audit_redact names a column the model does not have: {}",
                    redacted.value()
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse a struct that declares a column `#[model]` injects.
fn check_no_redeclared<'a>(
    declared: impl IntoIterator<Item = &'a Field>,
    injected: &[Field],
) -> syn::Result<()> {
    for existing in declared {
        if let Some(ident) = &existing.ident
            && injected
                .iter()
                .any(|added| added.ident.as_ref() == Some(ident))
        {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model] already declares this column",
            ));
        }
    }
    Ok(())
}

/// The trait impls of the flags that port a Python base class or mixin:
/// `user`, the SDK table kind, `br_location` and `geo_point`.
fn mixin_impls(parsed: &ModelArgs) -> TokenStream2 {
    let user_impl: TokenStream2 = if parsed.user { user_impl() } else { quote!() };
    let table_impl: TokenStream2 = table_impl(parsed.table);
    let br_location_impl: TokenStream2 = if parsed.br_location {
        br_location_impl()
    } else {
        quote!()
    };
    let geo_point_impl: TokenStream2 = if parsed.geo_point {
        geo_point_impl()
    } else {
        quote!()
    };
    quote! {
        #user_impl

        #table_impl

        #br_location_impl

        #geo_point_impl
    }
}

/// Expand `#[model(...)]` on a `SeaORM` `Model` struct.
pub fn expand(args: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let mut parsed: ModelArgs = ModelArgs::default();
    syn::meta::parser(|meta| parsed.parse(&meta)).parse2(args)?;
    let mut model: ItemStruct = syn::parse2(item)?;
    let Some(name) = parsed.name.clone() else {
        return Err(syn::Error::new_spanned(
            &model.ident,
            "#[model] needs name = \"...\": the Python class name, used in \"<name> not found\"",
        ));
    };
    let Fields::Named(named) = &mut model.fields else {
        return Err(syn::Error::new_spanned(
            &model.ident,
            "#[model] goes on a struct with named fields",
        ));
    };
    let sea_orm = quote!(::tempest_rust_sdk::__private::sea_orm);
    let injected: Vec<Field> = injected_fields(&parsed, &sea_orm, &model.ident)?;
    check_no_redeclared(&named.named, &injected)?;
    let own: Vec<Field> = std::mem::take(&mut named.named).into_iter().collect();
    let column_order: Vec<LitStr> = python_column_order(&own, &injected, &parsed);
    named.named.extend(injected);
    named.named.extend(own);
    check_audit_redact(&parsed.audit_redact, &named.named)?;
    let audit_redact: &Vec<LitStr> = &parsed.audit_redact;
    let deleted_at = if parsed.soft_delete {
        quote!(Some(Column::DeletedAt))
    } else {
        quote!(None)
    };
    let stamp = if parsed.user {
        quote!(::tempest_rust_sdk::db::stamp_user::<Entity, Self>(
            self, insert
        ))
    } else {
        quote!(::tempest_rust_sdk::db::stamp::<Entity, Self>(self, insert))
    };
    let mixin_impls: TokenStream2 = mixin_impls(&parsed);
    let behavior = if parsed.custom_behavior {
        quote!()
    } else {
        quote! {
            #[#sea_orm::prelude::async_trait::async_trait]
            impl #sea_orm::ActiveModelBehavior for ActiveModel {
                async fn before_save<C>(self, _db: &C, insert: bool) -> Result<Self, #sea_orm::DbErr>
                where
                    C: #sea_orm::ConnectionTrait,
                {
                    Ok(#stamp)
                }
            }
        }
    };
    let mut secret_columns: Vec<LitStr> = parsed.secret_columns.clone();
    if parsed.mfa {
        secret_columns.push(LitStr::new("totp_secret", proc_macro2::Span::call_site()));
    }
    let id_kind = if parsed.integer_pk {
        quote!(::tempest_rust_sdk::db::PrimaryKeyKind::Integer)
    } else {
        quote!(::tempest_rust_sdk::db::PrimaryKeyKind::Uuid)
    };
    Ok(quote! {
        #model

        impl ::tempest_rust_sdk::db::TempestModel for Entity {
            const MODEL_NAME: &'static str = #name;
            const PRIMARY_KEY: ::tempest_rust_sdk::db::PrimaryKeyKind = #id_kind;
            const SECRET_COLUMNS: &'static [&'static str] = &[#(#secret_columns),*];
            const AUDIT_REDACT: &'static [&'static str] = &[#(#audit_redact),*];
            const COLUMN_ORDER: &'static [&'static str] = &[#(#column_order),*];

            fn id_column() -> Column {
                Column::Id
            }

            fn is_active_column() -> Column {
                Column::IsActive
            }

            fn created_at_column() -> Column {
                Column::CreatedAt
            }

            fn updated_at_column() -> Column {
                Column::UpdatedAt
            }

            fn deleted_at_column() -> Option<Column> {
                #deleted_at
            }
        }

        #behavior

        #mixin_impls
    })
}
