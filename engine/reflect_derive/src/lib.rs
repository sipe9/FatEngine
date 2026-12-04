//! `#[derive(Reflect)]`: a static description of a type's serde JSON form (see `fe_reflect`).
//!
//! The derive reads serde's attributes so the description matches what serde reads and
//! writes, and refuses serde attributes it does not model (a description that silently
//! disagreed with the file format would be worse than none). Editor hints come from
//! `#[reflect(...)]` on fields: `min`, `max`, `step` (numbers), `unit`, `widget`, `category`
//! (strings).

use proc_macro::TokenStream;
use proc_macro2::{Literal, TokenStream as Tokens};
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::{Attribute, Data, DeriveInput, Fields, LitStr, parse_macro_input};

#[proc_macro_derive(Reflect, attributes(reflect))]
pub fn derive_reflect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn expand(input: &DeriveInput) -> syn::Result<Tokens> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "Reflect does not support generic types yet (implement it by hand)",
        ));
    }
    let container = Container::parse(&input.attrs)?;
    no_reflect_attrs(&input.attrs)?;
    let type_doc = doc(&input.attrs);
    let type_name = name.to_string();
    let body = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) if !container.transparent => {
                container.only_struct_attrs(name)?;
                let fields = fields(
                    named.named.iter(),
                    container.rename_all.as_deref(),
                    container.default.then_some(ContainerDefault {
                        name,
                        path: container.default_path.as_deref(),
                    }),
                )?;
                let closed = container.deny_unknown_fields;
                quote! {
                    static INFO: ::fe_reflect::StructInfo = ::fe_reflect::StructInfo {
                        name: #type_name,
                        module: ::core::module_path!(),
                        doc: #type_doc,
                        fields: &[#(#fields),*],
                        closed: #closed,
                    };
                    ::fe_reflect::Type::Struct(&INFO)
                }
            }
            // A newtype (or `transparent`) is its one serialized field.
            fields => {
                let mut serialized = Vec::new();
                for field in fields {
                    if !FieldAttrs::parse(&field.attrs)?.skip {
                        serialized.push(field);
                    }
                }
                let [field] = serialized[..] else {
                    return Err(syn::Error::new_spanned(
                        name,
                        "Reflect supports structs with named fields, and newtypes \
                         (one field, or #[serde(transparent)])",
                    ));
                };
                let ty = &field.ty;
                quote! { <#ty as ::fe_reflect::Reflect>::reflect() }
            }
        },
        Data::Enum(data) => {
            container.only_enum_attrs(name)?;
            let tagging = match (&container.tag, &container.content, container.untagged) {
                (None, None, false) => quote! { ::fe_reflect::Tagging::External },
                (Some(tag), None, false) => {
                    quote! { ::fe_reflect::Tagging::Internal { tag: #tag } }
                }
                (Some(tag), Some(content), false) => {
                    quote! { ::fe_reflect::Tagging::Adjacent { tag: #tag, content: #content } }
                }
                (None, None, true) => quote! { ::fe_reflect::Tagging::Untagged },
                _ => {
                    return Err(syn::Error::new_spanned(
                        name,
                        "Reflect: unsupported combination of serde tag/content/untagged",
                    ));
                }
            };
            let mut variants = Vec::new();
            for variant in &data.variants {
                let attrs = VariantAttrs::parse(&variant.attrs)?;
                no_reflect_attrs(&variant.attrs)?;
                let serialized = attrs.rename.unwrap_or_else(|| {
                    rename_variant(&variant.ident.to_string(), container.rename_all.as_deref())
                });
                let doc = doc(&variant.attrs);
                let kind = match &variant.fields {
                    Fields::Unit => quote! { ::fe_reflect::VariantKind::Unit },
                    Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                        let ty = &f.unnamed[0].ty;
                        quote! {
                            ::fe_reflect::VariantKind::Newtype(<#ty as ::fe_reflect::Reflect>::reflect)
                        }
                    }
                    Fields::Named(f) => {
                        // serde's enum-level rename_all names variants, not their fields.
                        let fields = fields(f.named.iter(), None, None)?;
                        quote! { ::fe_reflect::VariantKind::Struct(&[#(#fields),*]) }
                    }
                    Fields::Unnamed(_) => {
                        return Err(syn::Error::new_spanned(
                            variant,
                            "Reflect does not support tuple variants with several fields",
                        ));
                    }
                };
                variants.push(quote! {
                    ::fe_reflect::Variant { name: #serialized, doc: #doc, kind: #kind }
                });
            }
            let closed = container.deny_unknown_fields;
            quote! {
                static INFO: ::fe_reflect::EnumInfo = ::fe_reflect::EnumInfo {
                    name: #type_name,
                    module: ::core::module_path!(),
                    doc: #type_doc,
                    tagging: #tagging,
                    variants: &[#(#variants),*],
                    closed: #closed,
                };
                ::fe_reflect::Type::Enum(&INFO)
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "Reflect does not support unions",
            ));
        }
    };
    Ok(quote! {
        impl ::fe_reflect::Reflect for #name {
            fn reflect() -> ::fe_reflect::Type {
                #body
            }
        }
    })
}

/// A struct's `#[serde(default)]` (or `default = "path"`): missing fields come from its
/// default value.
struct ContainerDefault<'a> {
    name: &'a syn::Ident,
    path: Option<&'a str>,
}

/// The fields' descriptions (skipped fields left out).
fn fields<'a>(
    fields: impl Iterator<Item = &'a syn::Field>,
    rename_all: Option<&str>,
    container_default: Option<ContainerDefault<'_>>,
) -> syn::Result<Vec<Tokens>> {
    let mut out = Vec::new();
    for field in fields {
        let attrs = FieldAttrs::parse(&field.attrs)?;
        if attrs.skip {
            continue;
        }
        let ident = field.ident.as_ref().expect("named field");
        let rust_name = ident.to_string();
        let rust_name = rust_name.strip_prefix("r#").unwrap_or(&rust_name);
        let name = attrs
            .rename
            .unwrap_or_else(|| rename_field(rust_name, rename_all));
        let ty = &field.ty;
        let doc = doc(&field.attrs);
        let default = attrs.default || container_default.is_some();
        let skip_if = attrs.skip_serializing_if;
        let hints = Hints::parse(&field.attrs)?.tokens();
        // The value serde fills in, as JSON: the field's own default first, else the struct's.
        let value = if let Some(path) = &attrs.default_path {
            let path: syn::ExprPath = syn::parse_str(path)?;
            Some(quote! { #path() })
        } else if attrs.default {
            Some(quote! { <#ty as ::core::default::Default>::default() })
        } else if let Some(c) = &container_default {
            let name = c.name;
            Some(match c.path {
                Some(path) => {
                    let path: syn::ExprPath = syn::parse_str(path)?;
                    quote! { #path().#ident }
                }
                None => quote! { <#name as ::core::default::Default>::default().#ident },
            })
        } else {
            None
        };
        let default_value = match value {
            Some(value) => quote! {
                ::core::option::Option::Some({
                    fn default_value() -> ::fe_reflect::serde_json::Value {
                        ::fe_reflect::default_json(&#value)
                    }
                    default_value as fn() -> ::fe_reflect::serde_json::Value
                })
            },
            None => quote! { ::core::option::Option::None },
        };
        out.push(quote! {
            ::fe_reflect::Field {
                name: #name,
                ty: <#ty as ::fe_reflect::Reflect>::reflect,
                doc: #doc,
                default: #default,
                default_value: #default_value,
                skip_if_default: #skip_if,
                hints: #hints,
            }
        });
    }
    Ok(out)
}

/// The doc comment: lines joined with newlines, one leading space and blank ends trimmed.
fn doc(attrs: &[Attribute]) -> String {
    let mut lines = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            continue;
        }
        if let syn::Meta::NameValue(nv) = &attr.meta
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = &nv.value
        {
            let line = s.value();
            lines.push(
                line.strip_prefix(' ')
                    .unwrap_or(&line)
                    .trim_end()
                    .to_owned(),
            );
        }
    }
    lines.join("\n").trim().to_owned()
}

fn unsupported(meta: &ParseNestedMeta<'_>, what: &str) -> syn::Error {
    let path = meta
        .path
        .get_ident()
        .map_or_else(|| "?".to_owned(), ToString::to_string);
    meta.error(format!(
        "Reflect does not model serde's `{path}` on {what} (the description would not \
         match the JSON); describe the type by hand"
    ))
}

/// Skips the value of a `key = value` serde attribute we accept but don't need.
fn ignore_value(meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    meta.value()?.parse::<LitStr>()?;
    Ok(())
}

#[derive(Default)]
struct Container {
    rename_all: Option<String>,
    deny_unknown_fields: bool,
    default: bool,
    default_path: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    transparent: bool,
}

impl Container {
    fn parse(attrs: &[Attribute]) -> syn::Result<Container> {
        let mut c = Container::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                let p = &meta.path;
                if p.is_ident("rename_all") {
                    let rule = meta.value()?.parse::<LitStr>()?;
                    if !RULES.contains(&rule.value().as_str()) {
                        return Err(syn::Error::new_spanned(rule, "unknown rename_all rule"));
                    }
                    c.rename_all = Some(rule.value());
                } else if p.is_ident("deny_unknown_fields") {
                    c.deny_unknown_fields = true;
                } else if p.is_ident("default") {
                    if meta.input.peek(syn::Token![=]) {
                        c.default_path = Some(meta.value()?.parse::<LitStr>()?.value());
                    }
                    c.default = true;
                } else if p.is_ident("tag") {
                    c.tag = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if p.is_ident("content") {
                    c.content = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if p.is_ident("untagged") {
                    c.untagged = true;
                } else if p.is_ident("transparent") {
                    c.transparent = true;
                } else if p.is_ident("rename") {
                    // The type's own name: not part of the JSON.
                    ignore_value(&meta)?;
                } else {
                    return Err(unsupported(&meta, "a type"));
                }
                Ok(())
            })?;
        }
        Ok(c)
    }

    fn only_struct_attrs(&self, name: &syn::Ident) -> syn::Result<()> {
        if self.tag.is_some() || self.content.is_some() || self.untagged {
            return Err(syn::Error::new_spanned(
                name,
                "serde tag/content/untagged are for enums",
            ));
        }
        Ok(())
    }

    fn only_enum_attrs(&self, name: &syn::Ident) -> syn::Result<()> {
        if self.default || self.transparent {
            return Err(syn::Error::new_spanned(
                name,
                "Reflect: serde default/transparent on an enum is not supported",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct FieldAttrs {
    rename: Option<String>,
    default: bool,
    default_path: Option<String>,
    skip_serializing_if: bool,
    skip: bool,
}

impl FieldAttrs {
    fn parse(attrs: &[Attribute]) -> syn::Result<FieldAttrs> {
        let mut f = FieldAttrs::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                let p = &meta.path;
                if p.is_ident("rename") {
                    f.rename = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if p.is_ident("default") {
                    if meta.input.peek(syn::Token![=]) {
                        f.default_path = Some(meta.value()?.parse::<LitStr>()?.value());
                    }
                    f.default = true;
                } else if p.is_ident("skip_serializing_if") {
                    ignore_value(&meta)?;
                    f.skip_serializing_if = true;
                } else if p.is_ident("skip") {
                    f.skip = true;
                } else {
                    return Err(unsupported(&meta, "a field"));
                }
                Ok(())
            })?;
        }
        Ok(f)
    }
}

#[derive(Default)]
struct VariantAttrs {
    rename: Option<String>,
}

impl VariantAttrs {
    fn parse(attrs: &[Attribute]) -> syn::Result<VariantAttrs> {
        let mut v = VariantAttrs::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    v.rename = Some(meta.value()?.parse::<LitStr>()?.value());
                    Ok(())
                } else {
                    Err(unsupported(&meta, "a variant"))
                }
            })?;
        }
        Ok(v)
    }
}

/// `#[reflect(...)]` is for fields only (for now).
fn no_reflect_attrs(attrs: &[Attribute]) -> syn::Result<()> {
    match attrs.iter().find(|a| a.path().is_ident("reflect")) {
        Some(attr) => Err(syn::Error::new_spanned(
            attr,
            "#[reflect(...)] hints go on fields",
        )),
        None => Ok(()),
    }
}

#[derive(Default)]
struct Hints {
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
    unit: Option<String>,
    widget: Option<String>,
    category: Option<String>,
}

impl Hints {
    fn parse(attrs: &[Attribute]) -> syn::Result<Hints> {
        let mut h = Hints::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("reflect")) {
            attr.parse_nested_meta(|meta| {
                let p = &meta.path;
                let number = |meta: &ParseNestedMeta<'_>| -> syn::Result<f64> {
                    let input = meta.value()?;
                    let negative = input.parse::<Option<syn::Token![-]>>()?.is_some();
                    let value = match input.parse::<syn::Lit>()? {
                        syn::Lit::Float(f) => f.base10_parse::<f64>()?,
                        syn::Lit::Int(i) => i.base10_parse::<f64>()?,
                        other => {
                            return Err(syn::Error::new_spanned(other, "expected a number"));
                        }
                    };
                    Ok(if negative { -value } else { value })
                };
                let text = |meta: &ParseNestedMeta<'_>| -> syn::Result<String> {
                    Ok(meta.value()?.parse::<LitStr>()?.value())
                };
                if p.is_ident("min") {
                    h.min = Some(number(&meta)?);
                } else if p.is_ident("max") {
                    h.max = Some(number(&meta)?);
                } else if p.is_ident("step") {
                    h.step = Some(number(&meta)?);
                } else if p.is_ident("unit") {
                    h.unit = Some(text(&meta)?);
                } else if p.is_ident("widget") {
                    h.widget = Some(text(&meta)?);
                } else if p.is_ident("category") {
                    h.category = Some(text(&meta)?);
                } else {
                    return Err(
                        meta.error("unknown reflect hint (min, max, step, unit, widget, category)")
                    );
                }
                Ok(())
            })?;
            if let (Some(min), Some(max)) = (h.min, h.max)
                && min > max
            {
                return Err(syn::Error::new_spanned(attr, "min is greater than max"));
            }
        }
        Ok(h)
    }

    fn tokens(&self) -> Tokens {
        let num = |v: Option<f64>| match v {
            Some(v) => {
                let lit = Literal::f64_unsuffixed(v);
                quote! { ::core::option::Option::Some(#lit) }
            }
            None => quote! { ::core::option::Option::None },
        };
        let text = |v: &Option<String>| match v {
            Some(v) => quote! { ::core::option::Option::Some(#v) },
            None => quote! { ::core::option::Option::None },
        };
        let (min, max, step) = (num(self.min), num(self.max), num(self.step));
        let (unit, widget, category) = (text(&self.unit), text(&self.widget), text(&self.category));
        quote! {
            ::fe_reflect::Hints {
                min: #min,
                max: #max,
                step: #step,
                unit: #unit,
                widget: #widget,
                category: #category,
            }
        }
    }
}

// serde's rename rules (serde_derive's `RenameRule`), for fields (snake_case in Rust) and
// variants (PascalCase in Rust).

const RULES: [&str; 8] = [
    "lowercase",
    "UPPERCASE",
    "PascalCase",
    "camelCase",
    "snake_case",
    "SCREAMING_SNAKE_CASE",
    "kebab-case",
    "SCREAMING-KEBAB-CASE",
];

fn rename_variant(variant: &str, rule: Option<&str>) -> String {
    let snake = || {
        let mut out = String::new();
        for (i, ch) in variant.char_indices() {
            if i > 0 && ch.is_uppercase() {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        }
        out
    };
    match rule {
        None | Some("PascalCase") => variant.to_owned(),
        Some("lowercase") => variant.to_ascii_lowercase(),
        Some("UPPERCASE") => variant.to_ascii_uppercase(),
        Some("camelCase") => variant[..1].to_ascii_lowercase() + &variant[1..],
        Some("snake_case") => snake(),
        Some("SCREAMING_SNAKE_CASE") => snake().to_ascii_uppercase(),
        Some("kebab-case") => snake().replace('_', "-"),
        Some("SCREAMING-KEBAB-CASE") => snake().to_ascii_uppercase().replace('_', "-"),
        Some(other) => unreachable!("rule {other} was checked"),
    }
}

fn rename_field(field: &str, rule: Option<&str>) -> String {
    let pascal = || {
        let mut out = String::new();
        let mut capitalize = true;
        for ch in field.chars() {
            if ch == '_' {
                capitalize = true;
            } else if capitalize {
                out.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                out.push(ch);
            }
        }
        out
    };
    match rule {
        None | Some("lowercase" | "snake_case") => field.to_owned(),
        Some("UPPERCASE" | "SCREAMING_SNAKE_CASE") => field.to_ascii_uppercase(),
        Some("PascalCase") => pascal(),
        Some("camelCase") => {
            let p = pascal();
            p[..1].to_ascii_lowercase() + &p[1..]
        }
        Some("kebab-case") => field.replace('_', "-"),
        Some("SCREAMING-KEBAB-CASE") => field.to_ascii_uppercase().replace('_', "-"),
        Some(other) => unreachable!("rule {other} was checked"),
    }
}
