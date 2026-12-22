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
    /// `allow_inf_nan = false`: a float must be finite, checked before the
    /// bounds (Pydantic's `finite_number`).
    finite: bool,
    /// `validate = path`: a `fn(T) -> Result<T, String>` run after the
    /// field parsed, as a Pydantic `field_validator`.
    pub validate: Option<Expr>,
    /// `before = path`: a `fn(&Value) -> Value` run on the raw input before
    /// parsing, as a `field_validator(mode="before")`.
    pub before: Option<Expr>,
    /// `title = "..."`: the form label, Pydantic's `Field(title=...)`.
    title: Option<syn::LitStr>,
    /// `description = "..."`: Pydantic's `Field(description=...)`, for the
    /// JSON Schema.
    description: Option<syn::LitStr>,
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
        if meta.path.is_ident("allow_inf_nan") {
            let allowed: syn::LitBool = meta.value()?.parse()?;
            self.finite = !allowed.value;
        } else if meta.path.is_ident("min_length") {
            self.min_length = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("max_length") {
            self.max_length = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("validate") {
            self.validate = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("before") {
            self.before = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("title") {
            self.title = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("description") {
            self.description = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("default") {
            self.default = if meta.input.peek(syn::Token![=]) {
                FieldDefault::Expr(meta.value()?.parse()?)
            } else {
                FieldDefault::Trait
            };
        } else {
            return Err(meta.error(
                "expected `gt`, `ge`, `lt`, `le`, `allow_inf_nan`, `min_length`, `max_length`, \
                 `validate`, `before`, `title`, `description` or `default`",
            ));
        }
        Ok(())
    }
}

/// The `SchemaField` of one field: its title, whether it is required, its
/// control and its default as the form pre-fills it.
fn field_info(ty: &syn::Type, name: &str, root: &TokenStream2, args: &FieldArgs) -> TokenStream2 {
    let title: TokenStream2 = args.title.as_ref().map_or_else(
        || quote!(::core::option::Option::None),
        |title| quote!(::core::option::Option::Some(#title)),
    );
    let (required, default): (TokenStream2, TokenStream2) = match &args.default {
        FieldDefault::Required => (
            quote!(<#ty as #root::FromInput>::when_missing().is_none()),
            quote!(<#ty as #root::FromInput>::when_missing()
                .and_then(|value| #root::FromInput::input_text(&value))),
        ),
        FieldDefault::Trait => (
            quote!(false),
            quote!(#root::FromInput::input_text(&<#ty as ::core::default::Default>::default())),
        ),
        FieldDefault::Expr(expr) => (
            quote!(false),
            quote!({
                let value: #ty = (#expr).into();
                #root::FromInput::input_text(&value)
            }),
        ),
    };
    quote! {
        #root::SchemaField {
            name: #name,
            title: #title,
            required: #required,
            kind: <#ty as #root::FromInput>::input_kind(),
            default: #default,
        }
    }
}

/// The JSON Schema of one field, and its name when the input must carry it.
fn field_schema(ty: &syn::Type, name: &str, root: &TokenStream2, args: &FieldArgs) -> TokenStream2 {
    let optional = |text: Option<&syn::LitStr>| {
        text.map_or_else(
            || quote!(::core::option::Option::None),
            |text| quote!(::core::option::Option::Some(#text)),
        )
    };
    let title: TokenStream2 = optional(args.title.as_ref());
    let description: TokenStream2 = optional(args.description.as_ref());
    let default: TokenStream2 = match &args.default {
        FieldDefault::Required => quote! {
            <#ty as #root::FromInput>::when_missing()
                .and_then(|value| #root::FromInput::json_default(&value))
        },
        FieldDefault::Trait => {
            quote!(#root::FromInput::json_default(&<#ty as ::core::default::Default>::default()))
        }
        FieldDefault::Expr(expr) => quote!({
            let value: #ty = (#expr).into();
            #root::FromInput::json_default(&value)
        }),
    };
    let value: TokenStream2 = quote!(::tempest_rust_sdk::__private::serde_json::Value);
    let mut constraints: Vec<TokenStream2> = Vec::new();
    for (kind, bound) in &args.bounds {
        let keyword: &str = match *kind {
            "gt" => "exclusiveMinimum",
            "ge" => "minimum",
            "lt" => "exclusiveMaximum",
            _ => "maximum",
        };
        constraints.push(quote!((#keyword, #value::from(#bound))));
    }
    if let Some(bound) = &args.min_length {
        constraints.push(quote!(("minLength", #value::from(#bound))));
    }
    if let Some(bound) = &args.max_length {
        constraints.push(quote!(("maxLength", #value::from(#bound))));
    }
    quote! {
        (#name, #root::field_json_schema::<#ty>(generator, #root::FieldJsonSchema {
            name: #name,
            title: #title,
            description: #description,
            default: #default,
            constraints: ::std::vec![#(#constraints),*],
        }))
    }
}

/// Whether the input must carry the field, as an expression.
fn field_required(ty: &syn::Type, root: &TokenStream2, args: &FieldArgs) -> TokenStream2 {
    match args.default {
        FieldDefault::Required => quote!(<#ty as #root::FromInput>::when_missing().is_none()),
        FieldDefault::Trait | FieldDefault::Expr(_) => quote!(false),
    }
}

/// The documentation comment of the struct, without the leading blanks.
fn documentation(attributes: &[syn::Attribute]) -> String {
    let lines: Vec<String> = attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"))
        .filter_map(|attribute| match &attribute.meta {
            syn::Meta::NameValue(pair) => match &pair.value {
                Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
        .map(|line| {
            line.strip_prefix(' ')
                .unwrap_or(&line)
                .trim_end()
                .to_owned()
        })
        .collect();
    lines.join("\n").trim().to_owned()
}

/// The order pydantic-core checks the bounds in, reporting only the first
/// that fails (a NaN fails them all).
const BOUND_ORDER: [&str; 4] = ["le", "lt", "ge", "gt"];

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
    let mut bounds: Vec<&(&'static str, Expr)> = args.bounds.iter().collect();
    bounds.sort_by_key(|(kind, _)| BOUND_ORDER.iter().position(|name| name == kind));
    for (kind, bound) in bounds {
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
    let finite: TokenStream2 = if args.finite {
        quote! {
            if !#root::finite(*item, &field_loc, raw, errors) {
                return false;
            }
        }
    } else {
        quote!()
    };
    let constrain: TokenStream2 = if checks.is_empty() && !args.finite {
        quote!(parsed)
    } else {
        quote! {
            parsed.filter(|value| {
                let ::core::option::Option::Some(item) = #root::Constrained::constrained(value) else {
                    return true;
                };
                #finite
                true #(&& #checks)*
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
    let before: TokenStream2 = match &args.before {
        None => quote!(),
        Some(hook) => quote! {
            let transformed: ::tempest_rust_sdk::__private::serde_json::Value = (#hook)(raw);
            let raw: &::tempest_rust_sdk::__private::serde_json::Value = &transformed;
        },
    };
    quote! {
        let #ident: ::core::option::Option<#ty> = {
            let field_loc = #root::field_loc(loc, #name);
            match object.get(#name) {
                ::core::option::Option::None => #missing,
                ::core::option::Option::Some(raw) => {
                    #before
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

/// The local that holds one parsed field, named apart from the locals of
/// the generated code, so a field may be called `errors` or `object`.
fn field_local(name: &str) -> syn::Ident {
    syn::Ident::new(&format!("__field_{name}"), proc_macro2::Span::call_site())
}

/// `FromInput::json_schema` of the struct.
fn json_schema_method(
    input: &DeriveInput,
    root: &TokenStream2,
    names: &[String],
    required: &[TokenStream2],
    schemas: &[TokenStream2],
) -> TokenStream2 {
    let schema_name: String = input.ident.to_string();
    let description: String = documentation(&input.attrs);
    quote! {
        fn json_schema(
            generator: &mut #root::JsonSchemaGenerator,
        ) -> ::tempest_rust_sdk::__private::serde_json::Map<::std::string::String, ::tempest_rust_sdk::__private::serde_json::Value> {
            let required: ::std::vec::Vec<&'static str> = [#((#names, #required)),*]
                .into_iter()
                .filter_map(|(name, required): (&'static str, bool)| required.then_some(name))
                .collect();
            #root::model_schema::<Self>(
                generator,
                #schema_name,
                #description,
                &required,
                |generator| ::std::vec![#(#schemas),*],
            )
        }
    }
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
    let mut locals: Vec<syn::Ident> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut types: Vec<syn::Type> = Vec::new();
    let mut parses: Vec<TokenStream2> = Vec::new();
    let mut infos: Vec<TokenStream2> = Vec::new();
    let mut schemas: Vec<TokenStream2> = Vec::new();
    let mut required: Vec<TokenStream2> = Vec::new();
    for field in &fields.named {
        let ident: syn::Ident = field.ident.clone().expect("named field");
        let name: String = ident.to_string().trim_start_matches("r#").to_owned();
        let mut args: FieldArgs = FieldArgs::default();
        for attribute in &field.attrs {
            if attribute.path().is_ident("schema") {
                attribute.parse_nested_meta(|meta| args.parse(&meta))?;
            }
        }
        let local: syn::Ident = field_local(&name);
        parses.push(field_parse(field, &local, &name, &root, &args));
        locals.push(local);
        infos.push(field_info(&field.ty, &name, &root, &args));
        schemas.push(field_schema(&field.ty, &name, &root, &args));
        required.push(field_required(&field.ty, &root, &args));
        idents.push(ident);
        names.push(name);
        types.push(field.ty.clone());
    }
    let name: &syn::Ident = &input.ident;
    let json_schema: TokenStream2 = json_schema_method(input, &root, &names, &required, &schemas);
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
                let (#(::core::option::Option::Some(#locals),)*) = (#(#locals,)*) else {
                    return ::core::option::Option::None;
                };
                let value: Self = Self { #(#idents: #locals),* };
                #after
                ::core::option::Option::Some(value)
            }
        }

        impl #impl_generics #root::SchemaFields for #name #type_generics #where_clause {
            fn fields() -> ::std::vec::Vec<#root::SchemaField> {
                ::std::vec![#(#infos),*]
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

            #json_schema
        }
    })
}
