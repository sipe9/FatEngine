//! `#[derive(GpuStruct)]`: compile-time layout checks + HLSL declarations (see `fe_gpu_types`).

use proc_macro::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, parse_macro_input};

#[proc_macro_derive(GpuStruct)]
pub fn derive_gpu_struct(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn expand(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "GpuStruct does not support generic structs",
        ));
    }
    let repr_c = input.attrs.iter().any(|a| {
        a.path().is_ident("repr") && a.parse_args::<syn::Ident>().is_ok_and(|ident| ident == "C")
    });
    if !repr_c {
        return Err(syn::Error::new_spanned(
            name,
            "GpuStruct requires #[repr(C)] (the layout must be fixed to match HLSL)",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            name,
            "GpuStruct works on structs only",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            name,
            "GpuStruct needs named fields (they become HLSL member names)",
        ));
    };
    if fields.named.is_empty() {
        return Err(syn::Error::new_spanned(
            name,
            "GpuStruct needs at least one field",
        ));
    }

    let mut checks = Vec::new();
    let mut infos = Vec::new();
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        let field_name = ident.to_string();
        let message = format!(
            "GpuStruct {name}: field '{field_name}' is not where HLSL puts it (padding before it)"
        );
        checks.push(quote! {
            assert!(::core::mem::offset_of!(#name, #ident) == offset, #message);
            offset += <#ty as ::fe_gpu_types::GpuType>::SIZE;
        });
        infos.push(quote! {
            ::fe_gpu_types::GpuField {
                name: #field_name,
                decl: <#ty as ::fe_gpu_types::GpuType>::hlsl_decl(#field_name),
                offset: ::core::mem::offset_of!(#name, #ident),
                size: <#ty as ::fe_gpu_types::GpuType>::SIZE,
            }
        });
    }
    let size_message = format!("GpuStruct {name}: trailing padding (size differs from HLSL)");
    let align_message = format!("GpuStruct {name}: alignment must be 4 (32-bit fields only)");
    let name_str = name.to_string();
    Ok(quote! {
        const _: () = {
            let mut offset = 0usize;
            #(#checks)*
            assert!(::core::mem::size_of::<#name>() == offset, #size_message);
            assert!(::core::mem::align_of::<#name>() == 4, #align_message);
        };

        // SAFETY: every field is a `GpuType` (plain data, valid for every bit pattern, by that
        // trait's unsafe contract), the struct is #[repr(C)], and the const block above proves
        // there is no padding and 4-byte alignment.
        unsafe impl ::fe_gpu_types::GpuType for #name {
            const SIZE: usize = ::core::mem::size_of::<#name>();
            fn hlsl_decl(name: &str) -> ::std::string::String {
                ::std::format!("{} {}", #name_str, name)
            }
        }

        // SAFETY: #[repr(C)], GpuType fields only, and no padding: checked by the const block.
        unsafe impl ::fe_gpu_types::GpuStruct for #name {
            const NAME: &'static str = #name_str;
            fn fields() -> ::std::vec::Vec<::fe_gpu_types::GpuField> {
                ::std::vec![#(#infos),*]
            }
        }
    })
}
