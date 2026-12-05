//! `#[derive(Schema)]`: parse a struct from input with Pydantic's rules.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::{Data, DeriveInput, Expr, Fields, LitInt};

/// What an absent field becomes.
#[derive(Default)]
enum FieldDefault {
    /// Required, unless the type is optional (`Option`, `Value`).
    #[default]
    Required,
    /// `#[schema(default)]`: `Default::default()`.
    Trait,
    /// `#[schema(default = expr)]`.
    Expr(Expr),
}

/// The per-field arguments of `#[schema(...)]`, shared with `#[settings(...)]`.
#[derive(Default)]
pub struct FieldArgs {
    bounds: Vec<(&'static str, Expr)>,
    min_length: Option<LitInt>,
    max_length: Option<LitInt>,
    default: FieldDefault,
    /// `#[settings(validate = path)]`: a `fn(T) -> Result<T, String>` run
    /// after the field parsed, as a Pydantic `field_validator`.
    pub validate: Option<Expr>,
}

impl FieldArgs {
    /// Read one `key` or `key = value` argument.
    ///
    /// # Errors
    ///
    /// A spanned error on an unknown key or a malformed value.
    pub fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        for name in ["gt", "ge", "lt", "le"] {
            if meta.path.is_ident(name) {
                self.bounds.push((name, meta.value()?.parse()?));
                return Ok(());
            }
        }
        if meta.path.is_ident("min_length") {
            self.min_length = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("max_length") {
            self.max_length = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("default") {
            self.default = if meta.input.peek(syn::Token![=]) {
                FieldDefault::Expr(meta.value()?.parse()?)
            } else {
                FieldDefault::Trait
            };
        } else {
            return Err(meta.error(
                "expected `gt`, `ge`, `lt`, `le`, `min_length`, `max_length` or `default`",
            ));
        }
        Ok(())
    }
}

/// The bound as Pydantic prints it in the message: the literal, no spaces.
fn bound_text(bound: &Expr) -> String {
    quote!(#bound).to_string().replace(' ', "")
}

/// The statement that parses one field into `let <ident>: Option<T>`,
/// reading the key `name` of `object` and reporting errors at `name`.
pub fn field_parse(
    field: &syn::Field,
    ident: &syn::Ident,
    name: &str,
    root: &TokenStream2,
    args: &FieldArgs,
) -> TokenStream2 {
    let ty: &syn::Type = &field.ty;
    let mut checks: Vec<TokenStream2> = Vec::new();
    for (kind, bound) in &args.bounds {
        let function: syn::Ident = syn::Ident::new(kind, proc_macro2::Span::call_site());
        let text: String = bound_text(bound);
        checks.push(quote! {
            #root::#function(*item, (#bound) as _, #text, &field_loc, raw, errors)
        });
    }
    if let Some(bound) = &args.min_length {
        checks.push(quote!(#root::min_length(item, #bound, &field_loc, raw, errors)));
    }
    if let Some(bound) = &args.max_length {
        checks.push(quote!(#root::max_length(item, #bound, &field_loc, raw, errors)));
    }
    let missing: TokenStream2 = match &args.default {
        FieldDefault::Expr(expr) => quote!(::core::option::Option::Some((#expr).into())),
        FieldDefault::Trait => quote!(::core::option::Option::Some(
            ::core::default::Default::default()
        )),
        FieldDefault::Required => quote! {
            match <#ty as #root::FromInput>::when_missing() {
                ::core::option::Option::Some(value) => ::core::option::Option::Some(value),
                ::core::option::Option::None => {
                    errors.missing(&field_loc, missing_input);
                    ::core::option::Option::None
                }
            }
        },
    };
    let constrain: TokenStream2 = if checks.is_empty() {
        quote!(parsed)
    } else {
        quote! {
            parsed.filter(|value| {
                let ::core::option::Option::Some(item) = #root::Constrained::constrained(value) else {
                    return true;
                };
                let mut passed: bool = true;
                #(passed &= #checks;)*
                passed
            })
        }
    };
    let validated: TokenStream2 = match &args.validate {
        None => quote!(constrained),
        Some(validator) => quote! {
            match constrained {
                ::core::option::Option::Some(value) => match (#validator)(value) {
                    ::core::result::Result::Ok(value) => ::core::option::Option::Some(value),
                    ::core::result::Result::Err(message) => {
                        #root::value_error(&field_loc, raw, &message, errors);
                        ::core::option::Option::None
                    }
                },
                ::core::option::Option::None => ::core::option::Option::None,
            }
        },
    };
    quote! {
        let #ident: ::core::option::Option<#ty> = {
            let field_loc = #root::field_loc(loc, #name);
            match object.get(#name) {
                ::core::option::Option::None => #missing,
                ::core::option::Option::Some(raw) => {
                    let parsed: ::core::option::Option<#ty> =
                        <#ty as #root::FromInput>::from_input(raw, &field_loc, errors);
                    let constrained: ::core::option::Option<#ty> = #constrain;
                    #validated
                }
            }
        };
    }
}

/// Whether the struct carries `#[schema(validate)]`.
fn container_validate(input: &DeriveInput) -> syn::Result<bool> {
    let mut validate: bool = false;
    for attribute in &input.attrs {
        if attribute.path().is_ident("schema") {
            attribute.parse_nested_meta(|meta| {
                if meta.path.is_ident("validate") {
                    validate = true;
                    Ok(())
                } else {
                    Err(meta.error("expected `validate`"))
                }
            })?;
        }
    }
    Ok(validate)
}

/// Expand the derive.
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(input, "Schema derives on a struct"));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(input, "Schema needs named fields"));
    };
    let validate: bool = container_validate(input)?;
    let root: TokenStream2 = quote!(::tempest_rust_sdk::schemas::input);
    let mut idents: Vec<syn::Ident> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut types: Vec<syn::Type> = Vec::new();
    let mut parses: Vec<TokenStream2> = Vec::new();
    for field in &fields.named {
        let ident: syn::Ident = field.ident.clone().expect("named field");
        let name: String = ident.to_string().trim_start_matches("r#").to_owned();
        let mut args: FieldArgs = FieldArgs::default();
        for attribute in &field.attrs {
            if attribute.path().is_ident("schema") {
                attribute.parse_nested_meta(|meta| args.parse(&meta))?;
            }
        }
        parses.push(field_parse(field, &ident, &name, &root, &args));
        idents.push(ident);
        names.push(name);
        types.push(field.ty.clone());
    }
    let name: &syn::Ident = &input.ident;
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    let after: TokenStream2 = if validate {
        quote! {
            if let ::core::result::Result::Err(error) = ::tempest_rust_sdk::Validate::validate(&value) {
                errors.absorb(loc, error);
                return ::core::option::Option::None;
            }
        }
    } else {
        quote!()
    };
    Ok(quote! {
        impl #impl_generics #root::Schema for #name #type_generics #where_clause {
            const FIELDS: &'static [(&'static str, bool)] = &[
                #((#names, <#types as #root::FromInput>::IS_SEQUENCE)),*
            ];

            fn from_object(
                object: &::tempest_rust_sdk::__private::serde_json::Map<::std::string::String, ::tempest_rust_sdk::__private::serde_json::Value>,
                loc: &[::tempest_rust_sdk::Loc],
                errors: &mut #root::InputErrors,
                missing_input: &::tempest_rust_sdk::__private::serde_json::Value,
            ) -> ::core::option::Option<Self> {
                #(#parses)*
                if errors.stopped() {
                    return ::core::option::Option::None;
                }
                let (#(::core::option::Option::Some(#idents),)*) = (#(#idents,)*) else {
                    return ::core::option::Option::None;
                };
                let value: Self = Self { #(#idents),* };
                #after
                ::core::option::Option::Some(value)
            }
        }

        impl #impl_generics #root::FromInput for #name #type_generics #where_clause {
            fn from_input(
                input: &::tempest_rust_sdk::__private::serde_json::Value,
                loc: &[::tempest_rust_sdk::Loc],
                errors: &mut #root::InputErrors,
            ) -> ::core::option::Option<Self> {
                match input {
                    ::tempest_rust_sdk::__private::serde_json::Value::Object(object) => {
                        <Self as #root::Schema>::from_object(object, loc, errors, input)
                    }
                    other => {
                        #root::not_an_object(loc, other, errors);
                        ::core::option::Option::None
                    }
                }
            }
        }
    })
}
