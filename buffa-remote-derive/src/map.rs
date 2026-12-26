use proc_macro2::TokenStream;
use quote::quote;
use syn::{parse_quote, DeriveInput};

use crate::forwarders;
use crate::remote_field::{self, RemoteField};

pub fn derive(input: DeriveInput) -> syn::Result<TokenStream> {
    let (remote, overrides) =
        remote_field::parse_with_overrides(&input, &["len", "insert", "clear", "iter"])?;
    let RemoteField {
        ident,
        generics,
        field_ty,
        accessor,
        ..
    } = &remote;

    let (key_ty, value_ty) = remote_field::two_type_params(generics)?;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    // Defaults assume the near-universal map naming convention (`HashMap`,
    // `BTreeMap`, `indexmap::IndexMap`, `dashmap::DashMap` all use these
    // names); override with `#[buffa(remote = ..., insert = path, ...)]` for
    // a remote map that names them differently.
    let len_call = remote_field::overridable_call(&overrides, "len", field_ty, "len");
    let insert_call = remote_field::overridable_call(&overrides, "insert", field_ty, "insert");
    let clear_call = remote_field::overridable_call(&overrides, "clear", field_ty, "clear");
    let iter_call = remote_field::overridable_call(&overrides, "iter", field_ty, "iter");

    // `Vec<(Key, Value)>` consumes the same bytes as `HashMap<Key, Value>`:
    // both collect `Unstructured::arbitrary_iter`.
    let from_iter = quote! {
        <Self as ::core::iter::FromIterator<(#key_ty, #value_ty)>>::from_iter(__buffa_seed)
    };
    let arbitrary_impl = forwarders::arbitrary(
        &remote,
        &quote! { ::buffa::alloc::vec::Vec<(#key_ty, #value_ty)> },
        &from_iter,
        forwarders::TakeRest::Seed,
        &[parse_quote! { Self: ::core::iter::FromIterator<(#key_ty, #value_ty)> }],
    );

    let serde_impl = forwarders::serde(&remote, forwarders::SerdeForm::Wrapped);
    let reflect_impl = forwarders::reflect_map(&remote, &key_ty, &value_ty);

    Ok(quote! {
        impl #impl_generics ::buffa::MapStorage for #ident #ty_generics #where_clause {
            type Key = #key_ty;
            type Value = #value_ty;

            #[inline]
            fn storage_len(&self) -> ::core::primitive::usize {
                #len_call(&#accessor)
            }

            #[inline]
            fn storage_insert(&mut self, __buffa_key: #key_ty, __buffa_value: #value_ty) {
                #insert_call(&mut #accessor, __buffa_key, __buffa_value);
            }

            #[inline]
            fn storage_clear(&mut self) {
                #clear_call(&mut #accessor);
            }

            #[inline]
            fn storage_iter<'__buffa_iter>(
                &'__buffa_iter self,
            ) -> impl ::core::iter::Iterator<Item = (&'__buffa_iter #key_ty, &'__buffa_iter #value_ty)>
            where
                #key_ty: '__buffa_iter,
                #value_ty: '__buffa_iter,
            {
                #iter_call(&#accessor)
            }
        }

        #arbitrary_impl
        #serde_impl
        #reflect_impl
    })
}
