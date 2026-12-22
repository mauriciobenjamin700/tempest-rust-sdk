//! Procedural macros of `tempest-rust-sdk`.
//!
//! Depend on `tempest-rust-sdk` and use the re-exports there: the generated
//! code names paths under `::tempest_rust_sdk`, so this crate is not usable
//! on its own.

mod model;
mod schema;
mod settings;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    Data, DeriveInput, Fields, GenericArgument, LitInt, LitStr, Path, PathArguments, Type,
    parse_macro_input,
};

/// Turn a `SeaORM` `Model` into the port of a Python `BaseModel`.
///
/// Goes **above** `#[derive(DeriveEntityModel)]`. Adds the columns the
/// Python mixins add, before the struct's own: `id` (UUID, or `i64` with
/// `integer_pk`), `is_active`, `created_at`, `updated_at`, and `deleted_at`
/// with `soft_delete`. Implements `tempest_rust_sdk::db::TempestModel` for
/// `Entity` and, unless `custom_behavior` is given, `ActiveModelBehavior`
/// for `ActiveModel`, filling the defaults through
/// `tempest_rust_sdk::db::stamp`.
///
/// `name = "..."` is **required**: the Python class name, which the
/// repository messages carry (`"ProductModel not found"`).
/// `secret_columns = ["..."]` lists the columns a text search refuses, as
/// `__secret_columns__`.
///
/// `user` makes it the port of `BaseUserModel`: it also adds `email`
/// (unique), `hashed_password`, `is_admin`, `last_login_at` and
/// `email_verified_at`, implements `tempest_rust_sdk::db::BaseUserModel`,
/// and fills the defaults through `tempest_rust_sdk::db::stamp_user`, which
/// clears `email_verified_at` when an update moves `email`.
///
/// `mfa`, next to `user`, is the port of `MFAMixin`: it adds `totp_secret`
/// (a secret column), `totp_enabled_at` and `totp_last_step`, the columns
/// the bundled MFA flow reads by name.
///
/// `br_location` is the port of `BRLocationMixin` (feature `geo`): it adds
/// the nullable `city`, `state` (indexed) and `city_ibge_code` (indexed)
/// columns right after the struct's own, and implements
/// `tempest_rust_sdk::geo::BrLocationMixin`, which writes them checked
/// against the IBGE municipalities and counts them per state and city.
///
/// `geo_point` is the port of `GeoPointMixin` (feature `geo`): it adds the
/// non-nullable `latitude` and `longitude` (`f64`) columns right after the
/// struct's own, implements `tempest_rust_sdk::geo::GeoPointMixin` on
/// `Entity`, and adds `Model::coordinate`. Create the composite index with
/// `tempest_rust_sdk::geo::geo_point_index`.
///
/// `audit_redact = ["..."]` lists the columns an audit entry records as
/// changed but never by value, as `__audit_redact__`; a name the model does
/// not have is a compile error.
///
/// One SDK table kind adds the columns of the abstract Python base it
/// ports and implements its marker trait: `audit_log`
/// (`BaseAuditLogModel`, with `audit_request` for the `AuditRequestMixin`
/// columns `event`, `ip` and `user_agent`), `outbox` (`BaseOutboxModel`),
/// `webhook_event` (`BaseWebhookEventModel`, the webhook inbox),
/// `event_log`, `event_stream`, `event_snapshot` and
/// `projection_checkpoint` (the event store tables), `comment` and
/// `rating` (`BaseCommentModel` and `BaseRatingModel` of the reviews
/// module), `app_error` (`BaseAppErrorModel` of the `app_errors` module)
/// `artifact_version` (`ArtifactVersionMixin` of the `artifacts` module),
/// `wallet_entry` (`BaseWalletEntryModel` of the `wallet` module),
/// `manual_payout` (`BaseManualPayoutModel`, also of `wallet`), the
/// five tables of the `chat` module (`conversation`,
/// `conversation_participant`, `message`, `message_attachment` and
/// `message_reaction`), `zap_inbound_message` and `zap_delivery`
/// (`ZapInboundMessageMixin` and `ZapDeliveryMixin` of
/// `integrations::messaging::zap`), `agent_fact` and `agent_run`
/// (`BaseFactModel` and `BaseAgentRunModel` of the `agents` module), and
/// `ai_usage` (`BaseAiUsageModel` of the `genai` module).
/// The struct keeps its
/// own columns: an `actor_id` or a domain column of an audit table is
/// declared there.
#[proc_macro_attribute]
pub fn model(args: TokenStream, item: TokenStream) -> TokenStream {
    model::expand(args.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `tempest_rust_sdk::schemas::input::Schema` for a struct: parse it
/// from JSON or query input with Pydantic's lax rules and error items.
///
/// Per field, `#[schema(...)]` takes the constraints of Pydantic's `Field`:
/// `gt`, `ge`, `lt`, `le` (numbers), `min_length`, `max_length` (strings
/// and lists), `default` / `default = expr`, and the Pydantic
/// `field_validator`s: `validate = path` (`fn(T) -> Result<T, String>`,
/// run after parsing; an `Err` becomes a `value_error`) and `before = path`
/// (`fn(&Value) -> Value`, run on the raw input). An `Option` field is
/// optional and defaults to `None`. On the struct, `#[schema(validate)]`
/// runs its `Validate` implementation once every field parsed, as a
/// Pydantic `model_validator(mode="after")`.
///
/// It also implements `SchemaFields`: each field's name, `title = "..."`
/// (Pydantic's `Field(title=...)`), whether it is required, the control its
/// type asks for and its default, so an admin form can be drawn from the
/// struct. `description = "..."` goes with the title into
/// `Schema::model_json_schema`, the JSON Schema of the struct.
#[proc_macro_derive(Schema, attributes(schema))]
pub fn derive_schema(input: TokenStream) -> TokenStream {
    let input: DeriveInput = parse_macro_input!(input as DeriveInput);
    schema::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `tempest_rust_sdk::settings::BaseAppSettings` for a struct: read
/// it from the environment and a `.env` file the way `pydantic-settings`
/// builds a Python `BaseAppSettings`.
///
/// Each field is read from the environment variable named after it in
/// upper case (`server_port` reads `SERVER_PORT`), parsed with Pydantic's
/// lax rules. Per field, `#[settings(...)]` takes:
///
/// - `env = "NAME"`: another variable name.
/// - `flatten`: the field is a settings fragment (a mixin) deriving
///   `Settings` itself; its variables are read at the top level.
/// - `default` / `default = expr`, `gt`, `ge`, `lt`, `le`, `min_length`,
///   `max_length`: as in `#[schema(...)]`. An `Option` field defaults to
///   `None`.
/// - `validate = path`: a `fn(T) -> Result<T, String>` run after parsing; an
///   `Err` becomes a Pydantic `value_error`.
/// - `before = path`: a `fn(&Value) -> Value` run on the raw value before
///   parsing, a `field_validator(mode="before")`.
/// - `allow_inf_nan = false`: a float must be finite (`finite_number`).
/// - `environment`: the field is the deployment environment
///   (`AppEnvironment`), which turns on the production guard.
///
/// On the struct, `#[settings(...)]` takes `production_violations = path`
/// and `disabled_integrations = path` (a `fn(&Self, Vec<String>) ->
/// Vec<String>` receiving the fragments' entries, the `super()` call of
/// the Python override), `production_violations_with_disabled = path` (a
/// `fn(&Self, Vec<String>, &[String]) -> Vec<String>` that also receives
/// the integrations the **whole** settings struct switched off, for a rule
/// that depends on a sibling fragment), `model_validator = path` (a
/// `fn(&Self) -> Result<(), String>`, Pydantic's
/// `model_validator(mode="after")`, run after the fragments' own),
/// `deprecated_env_aliases = &[("OLD", "NEW")]` and
/// `deprecated_env_converters = &[DeprecatedEnvConverter { .. }]`.
#[proc_macro_derive(Settings, attributes(settings))]
pub fn derive_settings(input: TokenStream) -> TokenStream {
    let input: DeriveInput = parse_macro_input!(input as DeriveInput);
    settings::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `tempest_rust_sdk::AppException` for a struct.
///
/// The port of a Python `AppException` subclass. Class-level attributes go
/// in `#[app_exception(...)]` on the struct:
///
/// - `code = "..."`: **required**. The Python SDK warns at class creation
///   when a subclass inherits a generic code (`InheritedErrorCodeWarning`);
///   here the missing code does not compile.
/// - `status = 409`, `message = "..."`: required without `parent`.
/// - `parent = SomeException`: inherit `status`, `message`, `field` and
///   `message_key` from another `AppException`, like a Python base class.
/// - `field = "..."`, `message_key = "..."`: optional.
/// - `summary = "..."`: the one-line summary of the OpenAPI example.
///   Defaults to the first line of the struct's doc comment, as Python
///   reads the docstring.
/// - `details_example = r#"{...}"#`: a representative `details`, as a JSON
///   object checked at compile time. Inherited from `parent` when absent.
///
/// Every named field becomes a `details` entry, in declaration order, keyed
/// by the field name. Per field, `#[app_exception(rename = "key")]` changes
/// the key, `#[app_exception(skip)]` leaves the field out and
/// `#[app_exception(param)]` also exposes it as a message param. An
/// `Option` field is left out of `details` when it is `None`.
///
/// Also generates `Display` (the message), `Error` and `IntoResponse`.
#[proc_macro_derive(AppException, attributes(app_exception))]
pub fn derive_app_exception(input: TokenStream) -> TokenStream {
    let input: DeriveInput = parse_macro_input!(input as DeriveInput);
    expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The class-level arguments of `#[app_exception(...)]`.
#[derive(Default)]
struct ClassArgs {
    code: Option<LitStr>,
    status: Option<LitInt>,
    message: Option<LitStr>,
    field: Option<LitStr>,
    message_key: Option<LitStr>,
    parent: Option<Path>,
    summary: Option<LitStr>,
    details_example: Option<LitStr>,
}

/// The per-field arguments of `#[app_exception(...)]`.
#[derive(Default)]
struct FieldArgs {
    rename: Option<LitStr>,
    skip: bool,
    param: bool,
}

/// Parse the struct-level attribute.
///
/// # Errors
///
/// Returns a spanned error on an unknown key or a malformed value.
fn parse_class_args(input: &DeriveInput) -> syn::Result<ClassArgs> {
    let mut args: ClassArgs = ClassArgs::default();
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("app_exception"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("code") {
                args.code = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("status") {
                args.status = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("message") {
                args.message = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("field") {
                args.field = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("message_key") {
                args.message_key = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("parent") {
                args.parent = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("summary") {
                args.summary = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("details_example") {
                let literal: LitStr = meta.value()?.parse()?;
                if !matches!(
                    serde_json::from_str::<serde_json::Value>(&literal.value()),
                    Ok(serde_json::Value::Object(_))
                ) {
                    return Err(syn::Error::new_spanned(
                        &literal,
                        "details_example must be a JSON object",
                    ));
                }
                args.details_example = Some(literal);
            } else {
                return Err(meta.error(
                    "unknown key: expected code, status, message, field, message_key, parent, \
                     summary or details_example",
                ));
            }
            Ok(())
        })?;
    }
    Ok(args)
}

/// Parse the attribute of one field.
///
/// # Errors
///
/// Returns a spanned error on an unknown key or a malformed value.
fn parse_field_args(field: &syn::Field) -> syn::Result<FieldArgs> {
    let mut args: FieldArgs = FieldArgs::default();
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("app_exception"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                args.rename = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("skip") {
                args.skip = true;
            } else if meta.path.is_ident("param") {
                args.param = true;
            } else {
                return Err(meta.error("unknown key: expected rename, skip or param"));
            }
            Ok(())
        })?;
    }
    Ok(args)
}

/// Whether a field type is spelled `Option<T>`.
///
/// Syntactic on purpose: a type alias of `Option` is not detected, and is
/// then serialized as `null` instead of being left out.
fn is_option(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    path.path.segments.last().is_some_and(|segment| {
        segment.ident == "Option"
            && matches!(&segment.arguments, PathArguments::AngleBracketed(args)
                if matches!(args.args.first(), Some(GenericArgument::Type(_))))
    })
}

/// The first non-blank line of the doc comment, trimmed: Python's
/// `__doc__.strip().splitlines()[0].strip()`. Empty without a doc.
fn first_doc_line(attrs: &[syn::Attribute]) -> String {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .filter_map(|attr| match &attr.meta {
            syn::Meta::NameValue(syn::MetaNameValue {
                value:
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(text),
                        ..
                    }),
                ..
            }) => Some(text.value()),
            _ => None,
        })
        .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<String>>())
        .map(|line| line.trim().to_owned())
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// The resolved class-level constants of the derive.
struct ClassConsts {
    code: LitStr,
    status: TokenStream2,
    message: TokenStream2,
    field: TokenStream2,
    message_key: TokenStream2,
    summary: String,
    details_example: TokenStream2,
}

/// Resolve each constant from the attribute, else from `parent`.
///
/// # Errors
///
/// Returns a spanned error when `code` is missing, or when `status` or
/// `message` is missing without a `parent`.
fn resolve_consts(
    args: &ClassArgs,
    input_attrs: &[syn::Attribute],
    name: &syn::Ident,
    root: &TokenStream2,
) -> syn::Result<ClassConsts> {
    let Some(code) = args.code.clone() else {
        return Err(syn::Error::new_spanned(
            name,
            "#[app_exception(code = \"...\")] is required: an exception without its own code \
             cannot be told apart from any other with the same status",
        ));
    };
    let parent_const = |konst: TokenStream2| -> Option<TokenStream2> {
        args.parent
            .as_ref()
            .map(|parent| quote!(<#parent as #root::exceptions::AppException>::#konst))
    };
    let status: TokenStream2 = match (&args.status, parent_const(quote!(STATUS_CODE))) {
        (Some(status), _) => quote!(#status),
        (None, Some(inherited)) => inherited,
        (None, None) => {
            return Err(syn::Error::new_spanned(
                name,
                "#[app_exception(status = ...)] is required without `parent`",
            ));
        }
    };
    let message: TokenStream2 = match (&args.message, parent_const(quote!(MESSAGE))) {
        (Some(message), _) => quote!(#message),
        (None, Some(inherited)) => inherited,
        (None, None) => {
            return Err(syn::Error::new_spanned(
                name,
                "#[app_exception(message = \"...\")] is required without `parent`",
            ));
        }
    };
    let optional_const = |value: &Option<LitStr>, konst: TokenStream2| -> TokenStream2 {
        match (value, parent_const(konst)) {
            (Some(value), _) => quote!(::core::option::Option::Some(#value)),
            (None, Some(inherited)) => inherited,
            (None, None) => quote!(::core::option::Option::None),
        }
    };
    let details_example: TokenStream2 = match (&args.details_example, &args.parent) {
        (Some(json), _) => quote! {
            #root::__private::serde_json::from_str(#json).unwrap_or_default()
        },
        (None, Some(parent)) => {
            quote!(<#parent as #root::exceptions::AppException>::details_example())
        }
        (None, None) => quote!(#root::exceptions::Details::new()),
    };
    Ok(ClassConsts {
        code,
        status,
        message,
        field: optional_const(&args.field, quote!(FIELD)),
        message_key: optional_const(&args.message_key, quote!(MESSAGE_KEY)),
        summary: args
            .summary
            .as_ref()
            .map_or_else(|| first_doc_line(input_attrs), LitStr::value),
        details_example,
    })
}

/// Build the `details` inserts and the `message_params` inserts.
///
/// # Errors
///
/// Returns a spanned error when the input is not a struct or a field
/// attribute is malformed.
fn field_entries(
    input: &DeriveInput,
    root: &TokenStream2,
) -> syn::Result<(Vec<TokenStream2>, Vec<TokenStream2>)> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "AppException can only be derived for a struct",
        ));
    };
    let mut detail_entries: Vec<TokenStream2> = Vec::new();
    let mut param_entries: Vec<TokenStream2> = Vec::new();
    let Fields::Named(named) = &data.fields else {
        return Ok((detail_entries, param_entries));
    };
    for item in &named.named {
        let field_args: FieldArgs = parse_field_args(item)?;
        let ident: &syn::Ident = item.ident.as_ref().expect("named field");
        let key: String = field_args
            .rename
            .as_ref()
            .map_or_else(|| ident.to_string(), LitStr::value);
        if field_args.param {
            param_entries.push(quote! {
                params.insert(::std::string::String::from(#key), ::std::string::ToString::to_string(&self.#ident));
            });
        }
        if field_args.skip {
            continue;
        }
        let insert: TokenStream2 = quote! {
            details.insert(
                ::std::string::String::from(#key),
                #root::__private::serde_json::to_value(value)
                    .unwrap_or(#root::__private::serde_json::Value::Null),
            );
        };
        detail_entries.push(if is_option(&item.ty) {
            quote! { if let ::core::option::Option::Some(value) = &self.#ident { #insert } }
        } else {
            quote! { { let value = &self.#ident; #insert } }
        });
    }
    Ok((detail_entries, param_entries))
}

/// Build the `impl` blocks for the derive.
///
/// # Errors
///
/// Returns a spanned error when a required argument is missing or the input
/// is not a struct.
fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let args: ClassArgs = parse_class_args(input)?;
    let name: &syn::Ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let root: TokenStream2 = quote!(::tempest_rust_sdk);
    let ClassConsts {
        code,
        status,
        message,
        field,
        message_key,
        summary,
        details_example,
    } = resolve_consts(&args, &input.attrs, name, &root)?;
    let (detail_entries, param_entries) = field_entries(input, &root)?;

    Ok(quote! {
        impl #impl_generics #root::exceptions::AppException for #name #ty_generics #where_clause {
            const STATUS_CODE: u16 = #status;
            const CODE: &'static str = #code;
            const MESSAGE: &'static str = #message;
            const FIELD: ::core::option::Option<&'static str> = #field;
            const MESSAGE_KEY: ::core::option::Option<&'static str> = #message_key;
            const SUMMARY: &'static str = #summary;

            fn details_example() -> #root::exceptions::Details {
                #details_example
            }

            fn details(&self) -> #root::exceptions::Details {
                #[allow(unused_mut)]
                let mut details = #root::exceptions::Details::new();
                #(#detail_entries)*
                details
            }

            fn message_params(&self) -> #root::exceptions::MessageParams {
                #[allow(unused_mut)]
                let mut params = #root::exceptions::MessageParams::new();
                #(#param_entries)*
                params
            }
        }

        impl #impl_generics ::core::fmt::Display for #name #ty_generics #where_clause {
            fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                formatter.write_str(<Self as #root::exceptions::AppException>::MESSAGE)
            }
        }

        impl #impl_generics ::std::error::Error for #name #ty_generics #where_clause {}

        impl #impl_generics #root::__private::axum::response::IntoResponse for #name #ty_generics #where_clause {
            fn into_response(self) -> #root::__private::axum::response::Response {
                #root::__private::axum::response::IntoResponse::into_response(
                    #root::exceptions::AppError::from(self),
                )
            }
        }
    })
}
