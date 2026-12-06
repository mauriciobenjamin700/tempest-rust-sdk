//! The `#[model]` attribute: the port of the Python `BaseModel` mixins.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::{Expr, ExprArray, Field, Fields, ItemStruct, Lit, LitStr};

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
    secret_columns: Vec<LitStr>,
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
        } else if meta.path.is_ident("secret_columns") {
            let array: ExprArray = meta.value()?.parse()?;
            for element in array.elems {
                match element {
                    Expr::Lit(literal) => match literal.lit {
                        Lit::Str(text) => self.secret_columns.push(text),
                        other => return Err(syn::Error::new_spanned(other, "expected a string")),
                    },
                    other => return Err(syn::Error::new_spanned(other, "expected a string")),
                }
            }
        } else {
            return Err(meta.error(
                "unknown #[model] argument: expected name, integer_pk, soft_delete, custom_behavior, user, mfa or secret_columns",
            ));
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
    Ok(injected)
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
    for existing in &named.named {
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
    let own: Vec<Field> = std::mem::take(&mut named.named).into_iter().collect();
    named.named.extend(injected);
    named.named.extend(own);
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
    let user_impl: TokenStream2 = if parsed.user { user_impl() } else { quote!() };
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

        #user_impl
    })
}
