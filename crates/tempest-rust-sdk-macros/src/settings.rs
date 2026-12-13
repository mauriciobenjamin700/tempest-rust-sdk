//! `#[derive(Settings)]`: read a struct from the environment the way
//! `pydantic-settings` builds a `BaseAppSettings`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Expr, Fields, LitStr};

use crate::schema::{FieldArgs, field_parse};

/// The per-field arguments of `#[settings(...)]`.
#[derive(Default)]
struct SettingsFieldArgs {
    schema: FieldArgs,
    env: Option<LitStr>,
    flatten: bool,
    environment: bool,
}

/// Read the `#[settings(...)]` attributes of one field.
fn parse_field(field: &syn::Field) -> syn::Result<SettingsFieldArgs> {
    let mut args: SettingsFieldArgs = SettingsFieldArgs::default();
    for attribute in &field.attrs {
        if !attribute.path().is_ident("settings") {
            continue;
        }
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("env") {
                args.env = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("flatten") {
                args.flatten = true;
            } else if meta.path.is_ident("environment") {
                args.environment = true;
            } else if meta.path.is_ident("validate") {
                args.schema.validate = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("before") {
                args.schema.before = Some(meta.value()?.parse()?);
            } else {
                args.schema.parse(&meta).map_err(|_| {
                    meta.error(
                        "expected `env`, `flatten`, `environment`, `validate`, `before`, `gt`, \
                         `ge`, `lt`, `le`, `allow_inf_nan`, `min_length`, `max_length` or `default`",
                    )
                })?;
            }
            Ok(())
        })?;
    }
    Ok(args)
}

/// The struct-level arguments of `#[settings(...)]`.
#[derive(Default)]
struct ContainerArgs {
    production_violations: Option<Expr>,
    production_violations_with_disabled: Option<Expr>,
    disabled_integrations: Option<Expr>,
    deprecated_env_aliases: Option<Expr>,
    deprecated_env_converters: Option<Expr>,
    removed_env_vars: Option<Expr>,
    model_validator: Option<Expr>,
}

/// Read the struct-level `#[settings(...)]` attributes.
fn parse_container(input: &DeriveInput) -> syn::Result<ContainerArgs> {
    let mut args: ContainerArgs = ContainerArgs::default();
    for attribute in &input.attrs {
        if !attribute.path().is_ident("settings") {
            continue;
        }
        attribute.parse_nested_meta(|meta| {
            let slot: &mut Option<Expr> = if meta.path.is_ident("production_violations") {
                &mut args.production_violations
            } else if meta.path.is_ident("production_violations_with_disabled") {
                &mut args.production_violations_with_disabled
            } else if meta.path.is_ident("disabled_integrations") {
                &mut args.disabled_integrations
            } else if meta.path.is_ident("deprecated_env_aliases") {
                &mut args.deprecated_env_aliases
            } else if meta.path.is_ident("deprecated_env_converters") {
                &mut args.deprecated_env_converters
            } else if meta.path.is_ident("removed_env_vars") {
                &mut args.removed_env_vars
            } else if meta.path.is_ident("model_validator") {
                &mut args.model_validator
            } else {
                return Err(meta.error(
                    "expected `production_violations`, `production_violations_with_disabled`, \
                     `disabled_integrations`, `deprecated_env_aliases`, \
                     `deprecated_env_converters`, `removed_env_vars` or `model_validator`",
                ));
            };
            *slot = Some(meta.value()?.parse()?);
            Ok(())
        })?;
    }
    Ok(args)
}

/// The generated pieces of every field, in declaration order.
#[derive(Default)]
struct Pieces {
    idents: Vec<syn::Ident>,
    parses: Vec<TokenStream2>,
    env_fields: Vec<TokenStream2>,
    environment_field: Vec<TokenStream2>,
    environment: Vec<TokenStream2>,
    aliases: Vec<TokenStream2>,
    converters: Vec<TokenStream2>,
    removed: Vec<TokenStream2>,
    violations: Vec<TokenStream2>,
    integrations: Vec<TokenStream2>,
    validators: Vec<TokenStream2>,
    dumps: Vec<TokenStream2>,
}

impl Pieces {
    /// Add a `#[settings(flatten)]` field: a fragment deriving `Settings`.
    fn flatten(&mut self, ident: &syn::Ident, ty: &syn::Type, root: &TokenStream2) {
        let settings: TokenStream2 = quote!(<#ty as #root::BaseAppSettings>);
        self.parses.push(quote! {
            let #ident: ::core::option::Option<#ty> =
                #settings::from_object(object, errors, missing_input);
        });
        self.env_fields.push(quote!(#settings::env_fields(fields);));
        self.environment_field.push(quote! {
            if found.is_none() {
                found = #settings::environment_field();
            }
        });
        self.environment.push(quote! {
            if found.is_none() {
                found = #root::BaseAppSettings::environment(&self.#ident);
            }
        });
        self.aliases
            .push(quote!(#settings::deprecated_env_aliases(aliases);));
        self.converters
            .push(quote!(#settings::deprecated_env_converters(converters);));
        self.removed
            .push(quote!(#settings::removed_env_vars(removed);));
        self.violations.push(quote! {
            violations.extend(#root::BaseAppSettings::production_violations_within(
                &self.#ident,
                disabled,
            ));
        });
        self.integrations.push(quote! {
            integrations.extend(#root::BaseAppSettings::disabled_integrations(&self.#ident));
        });
        self.validators
            .push(quote!(#settings::model_validators(&self.#ident, guard)?;));
        self.dumps.push(quote! {
            dump.extend(#root::BaseAppSettings::model_dump(&self.#ident));
        });
    }

    /// Add a field read from one environment variable.
    fn own(
        &mut self,
        field: &syn::Field,
        ident: &syn::Ident,
        args: &SettingsFieldArgs,
        root: &TokenStream2,
    ) {
        let ty: &syn::Type = &field.ty;
        let name: String = args.env.as_ref().map_or_else(
            || {
                ident
                    .to_string()
                    .trim_start_matches("r#")
                    .to_ascii_uppercase()
            },
            LitStr::value,
        );
        let input: TokenStream2 = quote!(::tempest_rust_sdk::schemas::input);
        self.parses
            .push(field_parse(field, ident, &name, &input, &args.schema));
        self.env_fields.push(quote! {
            fields.push(#root::EnvField {
                name: #name,
                decode: <#ty as #root::SettingsField>::ENV_DECODE,
            });
        });
        if args.environment {
            self.environment_field.push(quote! {
                if found.is_none() {
                    found = ::core::option::Option::Some(#name);
                }
            });
            self.environment.push(quote! {
                if found.is_none() {
                    let environment: #root::AppEnvironment = self.#ident;
                    found = ::core::option::Option::Some(environment);
                }
            });
            self.validators.push(quote!(guard()?;));
        }
        self.dumps.push(quote! {
            dump.insert(
                ::std::string::String::from(#name),
                ::tempest_rust_sdk::__private::serde_json::to_value(&self.#ident)
                    .unwrap_or(::tempest_rust_sdk::__private::serde_json::Value::Null),
            );
        });
    }

    /// Add the struct-level declarations and hooks.
    fn container(&mut self, container: &ContainerArgs, root: &TokenStream2) {
        if let Some(declared) = &container.deprecated_env_aliases {
            self.aliases.push(quote! {
                let declared: &[(&'static str, &'static str)] = #declared;
                aliases.extend_from_slice(declared);
            });
        }
        if let Some(declared) = &container.deprecated_env_converters {
            self.converters.push(quote! {
                let declared: &[#root::DeprecatedEnvConverter] = #declared;
                converters.extend_from_slice(declared);
            });
        }
        if let Some(declared) = &container.removed_env_vars {
            self.removed.push(quote! {
                let declared: &[(&'static str, &'static str)] = #declared;
                removed.extend_from_slice(declared);
            });
        }
        if let Some(hook) = &container.production_violations {
            self.violations
                .push(quote!(violations = (#hook)(self, violations);));
        }
        if let Some(hook) = &container.production_violations_with_disabled {
            self.violations
                .push(quote!(violations = (#hook)(self, violations, disabled);));
        }
        if let Some(hook) = &container.disabled_integrations {
            self.integrations
                .push(quote!(integrations = (#hook)(self, integrations);));
        }
        if let Some(hook) = &container.model_validator {
            self.validators.push(quote!((#hook)(self)?;));
        }
    }
}

/// Expand the derive.
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            input,
            "Settings derives on a struct",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            input,
            "Settings needs named fields",
        ));
    };
    let container: ContainerArgs = parse_container(input)?;
    let root: TokenStream2 = quote!(::tempest_rust_sdk::settings);
    let mut pieces: Pieces = Pieces::default();
    for field in &fields.named {
        let ident: syn::Ident = field.ident.clone().expect("named field");
        let args: SettingsFieldArgs = parse_field(field)?;
        if args.flatten {
            pieces.flatten(&ident, &field.ty, &root);
        } else {
            pieces.own(field, &ident, &args, &root);
        }
        pieces.idents.push(ident);
    }
    pieces.container(&container, &root);
    Ok(render(input, pieces, &root))
}

/// The `impl BaseAppSettings` block.
fn render(input: &DeriveInput, pieces: Pieces, root: &TokenStream2) -> TokenStream2 {
    let name: &syn::Ident = &input.ident;
    let title: String = name.to_string();
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    let Pieces {
        idents,
        parses,
        env_fields,
        environment_field,
        environment,
        aliases,
        converters,
        removed,
        violations,
        integrations,
        validators,
        dumps,
    } = pieces;
    let map: TokenStream2 = quote! {
        ::tempest_rust_sdk::__private::serde_json::Map<
            ::std::string::String,
            ::tempest_rust_sdk::__private::serde_json::Value,
        >
    };
    quote! {
        #[allow(unused_variables, unused_mut)]
        impl #impl_generics #root::BaseAppSettings for #name #type_generics #where_clause {
            const TITLE: &'static str = #title;

            fn env_fields(fields: &mut ::std::vec::Vec<#root::EnvField>) {
                #(#env_fields)*
            }

            fn environment_field() -> ::core::option::Option<&'static str> {
                let mut found: ::core::option::Option<&'static str> = ::core::option::Option::None;
                #(#environment_field)*
                found
            }

            fn deprecated_env_aliases(
                aliases: &mut ::std::vec::Vec<(&'static str, &'static str)>,
            ) {
                #(#aliases)*
            }

            fn deprecated_env_converters(
                converters: &mut ::std::vec::Vec<#root::DeprecatedEnvConverter>,
            ) {
                #(#converters)*
            }

            fn removed_env_vars(
                removed: &mut ::std::vec::Vec<(&'static str, &'static str)>,
            ) {
                #(#removed)*
            }

            fn from_object(
                object: &#map,
                errors: &mut ::tempest_rust_sdk::schemas::input::InputErrors,
                missing_input: &::tempest_rust_sdk::__private::serde_json::Value,
            ) -> ::core::option::Option<Self> {
                let loc: &[::tempest_rust_sdk::Loc] = &[];
                #(#parses)*
                let (#(::core::option::Option::Some(#idents),)*) = (#(#idents,)*) else {
                    return ::core::option::Option::None;
                };
                ::core::option::Option::Some(Self { #(#idents),* })
            }

            fn environment(&self) -> ::core::option::Option<#root::AppEnvironment> {
                let mut found: ::core::option::Option<#root::AppEnvironment> =
                    ::core::option::Option::None;
                #(#environment)*
                found
            }

            fn production_violations_within(
                &self,
                disabled: &[::std::string::String],
            ) -> ::std::vec::Vec<::std::string::String> {
                let mut violations: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #(#violations)*
                violations
            }

            fn disabled_integrations(&self) -> ::std::vec::Vec<::std::string::String> {
                let mut integrations: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #(#integrations)*
                integrations
            }

            fn model_validators(
                &self,
                guard: &dyn ::core::ops::Fn() -> ::core::result::Result<(), ::std::string::String>,
            ) -> ::core::result::Result<(), ::std::string::String> {
                #(#validators)*
                ::core::result::Result::Ok(())
            }

            fn model_dump(&self) -> #map {
                let mut dump: #map = <#map>::new();
                #(#dumps)*
                dump
            }
        }
    }
}
