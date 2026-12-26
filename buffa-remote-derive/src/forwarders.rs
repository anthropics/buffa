//! Optional impls for the trait families outside buffa's binary codec.
//!
//! A family is selected with a bare `#[buffa(<name>)]` key and its impl is
//! emitted unconditionally. The crate docs show how a consumer makes it
//! conditional with `cfg_attr`.

use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use syn::{parse_quote, GenericParam, Lifetime, LifetimeParam, WherePredicate};

use crate::remote_field::RemoteField;

/// Which optional impls a newtype asked for.
#[derive(Default)]
pub struct Flags {
    /// The span of the `arbitrary` key, when the newtype carries
    /// `#[buffa(arbitrary)]` — see [`arbitrary`].
    pub arbitrary: Option<Span>,
    /// The span of the `serde` key, when the newtype carries
    /// `#[buffa(serde)]` — see [`serde`].
    pub serde: Option<Span>,
    /// The span of the `reflect` key, when the newtype carries
    /// `#[buffa(reflect)]` — see [`reflect_list`] and [`reflect_map`]. The
    /// string, bytes and box derives reject it, see [`reject_reflect`].
    pub reflect: Option<Span>,
}

/// The JSON form the `serde` impls give a newtype, chosen per family.
#[derive(Clone, Copy)]
pub enum SerdeForm {
    /// A JSON string, for the string family.
    String,
    /// A base64 JSON string, for the bytes family.
    Bytes,
    /// The wrapped field's own serde representation, for the list, box and
    /// map families.
    Wrapped,
}

/// Emits `impl serde::Serialize` and `impl serde::Deserialize` for the
/// newtype, or nothing when `#[buffa(serde)]` is absent.
///
/// The string and bytes forms deserialize from a string only and reject
/// `null`. The crate docs' section on the key gives the reason.
///
/// The wrapped form bounds each impl on the field type's own serde impl. So
/// the binary codec can use the newtype when that bound does not hold.
pub fn serde(remote: &RemoteField, form: SerdeForm) -> TokenStream {
    let Some(span) = remote.flags.serde else {
        return quote! {};
    };
    let RemoteField {
        ident,
        generics,
        field_ty,
        accessor,
        ..
    } = remote;
    let krate = Ident::new("serde", span);
    let lifetime: Lifetime = parse_quote!('__buffa_de);
    let mut ser_generics = generics.clone();
    let mut de_generics = generics.clone();
    de_generics.params.insert(
        0,
        GenericParam::Lifetime(LifetimeParam::new(lifetime.clone())),
    );

    let (serialize, deserialize) = match form {
        SerdeForm::String => (
            quote! {
                ::#krate::Serializer::serialize_str(
                    __buffa_serializer,
                    <Self as ::core::convert::AsRef<::core::primitive::str>>::as_ref(self),
                )
            },
            string_only_deserialize(
                &krate,
                &lifetime,
                &quote! { ::buffa::ProtoString },
                "a string",
                // An owned string moves into the newtype without a copy.
                &quote! {
                    fn visit_str<__BuffaError: ::#krate::de::Error>(
                        self,
                        __buffa_value: &::core::primitive::str,
                    ) -> ::core::result::Result<__BuffaValue, __BuffaError> {
                        ::core::result::Result::Ok(
                            <__BuffaValue as ::buffa::ProtoString>::copy_from_str(__buffa_value),
                        )
                    }
                    fn visit_string<__BuffaError: ::#krate::de::Error>(
                        self,
                        __buffa_value: ::buffa::alloc::string::String,
                    ) -> ::core::result::Result<__BuffaValue, __BuffaError> {
                        ::core::result::Result::Ok(<__BuffaValue as ::core::convert::From<
                            ::buffa::alloc::string::String,
                        >>::from(__buffa_value))
                    }
                },
            ),
        ),
        SerdeForm::Bytes => (
            quote! { ::buffa::json_helpers::bytes::serialize(self, __buffa_serializer) },
            string_only_deserialize(
                &krate,
                &lifetime,
                &quote! { ::core::convert::From<::buffa::alloc::vec::Vec<::core::primitive::u8>> },
                "a base64-encoded string",
                // `bytes::deserialize` owns the base64 alphabets and padding
                // rules that proto3 JSON accepts. It reads `null` as empty, so
                // it is handed the string and never the caller's deserializer.
                &quote! {
                    fn visit_str<__BuffaError: ::#krate::de::Error>(
                        self,
                        __buffa_value: &::core::primitive::str,
                    ) -> ::core::result::Result<__BuffaValue, __BuffaError> {
                        ::buffa::json_helpers::bytes::deserialize(
                            <&::core::primitive::str as ::#krate::de::IntoDeserializer<'_, __BuffaError>>
                                ::into_deserializer(__buffa_value),
                        )
                    }
                },
            ),
        ),
        SerdeForm::Wrapped => {
            ser_generics
                .make_where_clause()
                .predicates
                .push(parse_quote! { #field_ty: ::#krate::Serialize });
            de_generics
                .make_where_clause()
                .predicates
                .push(parse_quote! { #field_ty: ::#krate::Deserialize<#lifetime> });
            let construct = remote.construct(quote! {
                <#field_ty as ::#krate::Deserialize<#lifetime>>::deserialize(__buffa_deserializer)?
            });
            (
                quote! { ::#krate::Serialize::serialize(&#accessor, __buffa_serializer) },
                quote! { ::core::result::Result::Ok(#construct) },
            )
        }
    };
    let (ser_impl, ty_generics, ser_where) = ser_generics.split_for_impl();
    let (de_impl, _, de_where) = de_generics.split_for_impl();
    quote! {
        impl #ser_impl ::#krate::Serialize for #ident #ty_generics #ser_where {
            fn serialize<__BuffaSerializer: ::#krate::Serializer>(
                &self,
                __buffa_serializer: __BuffaSerializer,
            ) -> ::core::result::Result<__BuffaSerializer::Ok, __BuffaSerializer::Error> {
                #serialize
            }
        }
        impl #de_impl ::#krate::Deserialize<#lifetime> for #ident #ty_generics #de_where {
            fn deserialize<__BuffaDeserializer: ::#krate::Deserializer<#lifetime>>(
                __buffa_deserializer: __BuffaDeserializer,
            ) -> ::core::result::Result<Self, __BuffaDeserializer::Error> {
                #deserialize
            }
        }
    }
}

/// The body of a `deserialize` that accepts a string and rejects every other
/// input, `null` included.
///
/// `visit_methods` are the `Visitor` methods that build a `__BuffaValue` from
/// the string, and `bound` is what they need of `__BuffaValue`. The visitor
/// is generic over the value it builds, because an item in a function body
/// cannot name the newtype's generic parameters.
fn string_only_deserialize(
    krate: &Ident,
    lifetime: &Lifetime,
    bound: &TokenStream,
    expecting: &str,
    visit_methods: &TokenStream,
) -> TokenStream {
    quote! {
        struct __BuffaVisitor<__BuffaValue>(::core::marker::PhantomData<__BuffaValue>);
        impl<#lifetime, __BuffaValue: #bound> ::#krate::de::Visitor<#lifetime>
            for __BuffaVisitor<__BuffaValue>
        {
            type Value = __BuffaValue;
            fn expecting(
                &self,
                __buffa_formatter: &mut ::core::fmt::Formatter<'_>,
            ) -> ::core::fmt::Result {
                __buffa_formatter.write_str(#expecting)
            }
            #visit_methods
        }
        // `deserialize_string` hands over text of any length, owned or
        // borrowed. `deserialize_str` can refuse long text: ciborium's reads
        // only what fits its scratch buffer. A visitor that has `visit_str`
        // alone still receives an owned string, because serde's default
        // `visit_string` forwards to it.
        ::#krate::Deserializer::deserialize_string(
            __buffa_deserializer,
            __BuffaVisitor::<Self>(::core::marker::PhantomData),
        )
    }
}

/// Whether the impl overrides `arbitrary_take_rest`, chosen per family so
/// the newtype consumes input as the representation it replaces does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TakeRest {
    /// Forward to the seed's. `String`, `Vec<u8>`, `Vec<T>` and `Vec<(K, V)>`
    /// override `arbitrary_take_rest` to run to the end of the input, where
    /// the trait default stops short.
    Seed,
    /// Leave the trait default, for the box family. `Box<T>` does not
    /// override `arbitrary_take_rest`, so forwarding to the pointee's would
    /// consume more input than `Box<T>` does for every pointee that
    /// overrides it, which is every derived message whose last field is a
    /// `String`, `Vec` or map.
    TraitDefault,
}

/// Emits `impl arbitrary::Arbitrary` for the newtype, or nothing when
/// `#[buffa(arbitrary)]` is absent.
///
/// The impl builds `seed`, the canonical owned type for the family, and
/// converts it with `build`, an expression over the `__buffa_seed` binding.
/// The crate docs give the reason for going through the canonical type.
///
/// `extra_predicates` join `seed: Arbitrary<'_>` and the struct's own `where`
/// clause. A family whose `build` calls an impl the user writes
/// (`MapStorage`'s `FromIterator`) names its bound there, so the impl applies
/// exactly where that one does.
///
/// `size_hint` stays at the trait default `(0, None)` in every family. That
/// is what `String` and the `Vec` seeds report. `Box<T>` reports the
/// pointee's hint under a recursion guard, which from `arbitrary` 1.4 runs
/// through `try_size_hint` and propagates `MaxRecursionReached`. The
/// expansion compiles against every 1.x, so it cannot implement
/// `try_size_hint`, and a plain forward to the pointee's `size_hint` swallows
/// that error at each box and walks a recursive message's other fields again
/// at every level.
pub fn arbitrary(
    remote: &RemoteField,
    seed: &TokenStream,
    build: &TokenStream,
    take_rest: TakeRest,
    extra_predicates: &[WherePredicate],
) -> TokenStream {
    let Some(key_span) = remote.flags.arbitrary else {
        return quote! {};
    };
    let RemoteField {
        ident, generics, ..
    } = remote;

    // The crate name carries the key's span, so a missing `arbitrary`
    // dependency is reported at the key and not at the derive.
    let krate = Ident::new("arbitrary", key_span);

    // A fresh lifetime for `Arbitrary<'a>`, inserted ahead of the struct's own
    // parameters (lifetimes must precede types) and named so it cannot collide
    // with one the newtype declares.
    let lifetime: Lifetime = parse_quote!('__buffa_arb);
    let mut arb_generics = generics.clone();
    arb_generics.params.insert(
        0,
        GenericParam::Lifetime(LifetimeParam::new(lifetime.clone())),
    );
    {
        let predicates = &mut arb_generics.make_where_clause().predicates;
        // Bounding the seed rather than the element types covers both: for a
        // generic seed (`Vec<T>`, `Vec<(K, V)>`) it implies the element bounds,
        // and for a concrete one (`String`) it is satisfied outright.
        predicates.push(parse_quote! { #seed: ::#krate::Arbitrary<#lifetime> });
        predicates.extend(extra_predicates.iter().cloned());
    }
    let (impl_generics, _, arb_where_clause) = arb_generics.split_for_impl();
    let (_, ty_generics, _) = generics.split_for_impl();

    let take_rest_fn = match take_rest {
        TakeRest::Seed => quote! {
            #[inline]
            fn arbitrary_take_rest(
                __buffa_unstructured: ::#krate::Unstructured<#lifetime>,
            ) -> ::#krate::Result<Self> {
                let __buffa_seed: #seed =
                    ::#krate::Arbitrary::arbitrary_take_rest(__buffa_unstructured)?;
                ::core::result::Result::Ok(#build)
            }
        },
        TakeRest::TraitDefault => quote! {},
    };

    quote! {
        impl #impl_generics ::#krate::Arbitrary<#lifetime> for #ident #ty_generics
        #arb_where_clause
        {
            #[inline]
            fn arbitrary(
                __buffa_unstructured: &mut ::#krate::Unstructured<#lifetime>,
            ) -> ::#krate::Result<Self> {
                let __buffa_seed: #seed = ::#krate::Arbitrary::arbitrary(__buffa_unstructured)?;
                ::core::result::Result::Ok(#build)
            }

            #take_rest_fn
        }
    }
}

/// Emits `impl buffa_descriptor::reflect::ReflectList` for a list newtype, or
/// nothing when `#[buffa(reflect)]` is absent.
///
/// The impl reads the elements through the newtype's own `Deref<Target = [T]>`,
/// so the remote collection needs no reflection support. A forward to the
/// remote type's `ReflectList` would work only for `Vec` and for collections
/// whose own crate implements the trait, because of the orphan rule.
pub fn reflect_list(remote: &RemoteField, element_ty: &Ident) -> TokenStream {
    let Some(span) = remote.flags.reflect else {
        return quote! {};
    };
    let RemoteField {
        ident, generics, ..
    } = remote;
    let krate = Ident::new("buffa_descriptor", span);
    let mut list_generics = generics.clone();
    {
        let predicates = &mut list_generics.make_where_clause().predicates;
        predicates.push(parse_quote! { #element_ty: ::#krate::reflect::ReflectElement });
        predicates.push(parse_quote! { Self: ::core::fmt::Debug });
    }
    let (impl_generics, ty_generics, where_clause) = list_generics.split_for_impl();
    let elements = quote! { <Self as ::core::ops::Deref>::deref(self) };
    let as_value_ref = quote! { ::#krate::reflect::ReflectElement::as_value_ref };

    quote! {
        impl #impl_generics ::#krate::reflect::ReflectList for #ident #ty_generics #where_clause {
            fn len(&self) -> ::core::primitive::usize {
                <[#element_ty]>::len(#elements)
            }

            fn get(
                &self,
                __buffa_index: ::core::primitive::usize,
            ) -> ::core::option::Option<::#krate::reflect::ValueRef<'_>> {
                <[#element_ty]>::get(#elements, __buffa_index).map(#as_value_ref)
            }

            fn for_each(
                &self,
                __buffa_visit: &mut dyn ::core::ops::FnMut(::#krate::reflect::ValueRef<'_>),
            ) {
                for __buffa_element in #elements {
                    __buffa_visit(#as_value_ref(__buffa_element));
                }
            }
        }
    }
}

/// Emits `impl buffa_descriptor::reflect::ReflectMap` for a map newtype, or
/// nothing when `#[buffa(reflect)]` is absent.
///
/// The impl reads the entries through the newtype's own `MapStorage`, for the
/// reason given on [`reflect_list`]. `get` and `get_str` scan the entries, as
/// the `HashMap` and `BTreeMap` impls in `buffa-descriptor` do: a reflective
/// key is compared as a `MapKeyRef`, not as the map's own key type.
pub fn reflect_map(remote: &RemoteField, key_ty: &Ident, value_ty: &Ident) -> TokenStream {
    let Some(span) = remote.flags.reflect else {
        return quote! {};
    };
    let RemoteField {
        ident, generics, ..
    } = remote;
    let krate = Ident::new("buffa_descriptor", span);
    let mut map_generics = generics.clone();
    {
        let predicates = &mut map_generics.make_where_clause().predicates;
        predicates.push(parse_quote! { #key_ty: ::#krate::reflect::ReflectMapKey });
        predicates.push(parse_quote! { #value_ty: ::#krate::reflect::ReflectElement });
        predicates.push(parse_quote! { Self: ::core::fmt::Debug });
    }
    let (impl_generics, ty_generics, where_clause) = map_generics.split_for_impl();
    let entries = quote! { <Self as ::buffa::MapStorage>::storage_iter(self) };
    let as_map_key_ref = quote! { ::#krate::reflect::ReflectMapKey::as_map_key_ref };
    let as_value_ref = quote! { ::#krate::reflect::ReflectElement::as_value_ref };
    let value_ref = quote! { ::#krate::reflect::ValueRef<'_> };

    quote! {
        impl #impl_generics ::#krate::reflect::ReflectMap for #ident #ty_generics #where_clause {
            fn len(&self) -> ::core::primitive::usize {
                <Self as ::buffa::MapStorage>::storage_len(self)
            }

            fn get(
                &self,
                __buffa_key: &::#krate::reflect::MapKey,
            ) -> ::core::option::Option<#value_ref> {
                let __buffa_want = ::#krate::reflect::MapKey::as_ref(__buffa_key);
                for (__buffa_entry_key, __buffa_value) in #entries {
                    if #as_map_key_ref(__buffa_entry_key) == __buffa_want {
                        return ::core::option::Option::Some(#as_value_ref(__buffa_value));
                    }
                }
                ::core::option::Option::None
            }

            fn get_str(
                &self,
                __buffa_key: &::core::primitive::str,
            ) -> ::core::option::Option<#value_ref> {
                let __buffa_want = ::#krate::reflect::MapKeyRef::String(__buffa_key);
                for (__buffa_entry_key, __buffa_value) in #entries {
                    if #as_map_key_ref(__buffa_entry_key) == __buffa_want {
                        return ::core::option::Option::Some(#as_value_ref(__buffa_value));
                    }
                }
                ::core::option::Option::None
            }

            fn for_each(
                &self,
                __buffa_visit: &mut dyn ::core::ops::FnMut(
                    ::#krate::reflect::MapKeyRef<'_>,
                    #value_ref,
                ),
            ) {
                for (__buffa_entry_key, __buffa_value) in #entries {
                    __buffa_visit(#as_map_key_ref(__buffa_entry_key), #as_value_ref(__buffa_value));
                }
            }
        }
    }
}

/// Rejects the `reflect` key on a derive that has no reflection impl to emit.
/// For a string, bytes or box newtype, codegen covers reflection itself, so a
/// second impl here would conflict with it.
pub fn reject_reflect(remote: &RemoteField) -> syn::Result<()> {
    match remote.flags.reflect {
        Some(span) => Err(syn::Error::new(
            span,
            "`reflect` applies to the `ProtoList` and `MapStorage` derives only; codegen \
             emits any reflection impl that this newtype needs",
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    #[test]
    fn serde_opt_in_is_per_type_and_repeatable() {
        let plain: syn::DeriveInput = parse_quote! {
            #[buffa(remote = Remote)]
            struct S(Remote);
        };
        assert!(!crate::string::derive(plain)
            .unwrap()
            .to_string()
            .contains("serde"));
        let keyed: syn::DeriveInput = parse_quote! {
            #[buffa(remote = Remote, serde)]
            #[buffa(serde)]
            struct S(Remote);
        };
        let output = crate::string::derive(keyed).unwrap().to_string();
        assert_eq!(output.matches(":: serde :: Serialize for").count(), 1);
        assert!(!output.contains("cfg"));
    }

    #[test]
    fn serde_rejects_a_value() {
        let input = parse_quote! {
            #[buffa(remote = Remote, serde = true)]
            struct S(Remote);
        };
        assert!(crate::string::derive(input)
            .unwrap_err()
            .to_string()
            .contains("`serde` takes no value; write it as a bare key"));
    }

    /// Expands the two derives that accept the `reflect` key. Returns
    /// `(family, expansion)`.
    fn reflect_expansions() -> [(&'static str, String); 2] {
        let list = parse_quote! {
            #[buffa(remote = Remote, reflect)]
            #[buffa(reflect)]
            struct L<T>(Remote);
        };
        let map = parse_quote! {
            #[buffa(remote = Remote, reflect)]
            #[buffa(reflect)]
            struct M<K, V>(Remote);
        };
        [
            ("list", crate::list::derive(list).unwrap().to_string()),
            ("map", crate::map::derive(map).unwrap().to_string()),
        ]
    }

    /// The impl appears once per key, a repeated key included, and not at all
    /// without the key.
    #[test]
    fn reflect_opt_in_is_per_type_and_repeatable() {
        for (name, keyed) in reflect_expansions() {
            let header = match name {
                "list" => ":: buffa_descriptor :: reflect :: ReflectList for L < T >",
                _ => ":: buffa_descriptor :: reflect :: ReflectMap for M < K , V >",
            };
            assert_eq!(keyed.matches(header).count(), 1, "{name}:\n{keyed}");
            assert!(
                !keyed.contains("cfg") && !keyed.contains("std ::"),
                "{name}"
            );
        }
        let plain = parse_quote! {
            #[buffa(remote = Remote)]
            struct L<T>(Remote);
        };
        assert!(!crate::list::derive(plain)
            .unwrap()
            .to_string()
            .contains("buffa_descriptor"));
    }

    #[test]
    fn reflect_rejects_a_value() {
        let input = parse_quote! {
            #[buffa(remote = Remote, reflect = true)]
            struct L<T>(Remote);
        };
        assert!(crate::list::derive(input)
            .unwrap_err()
            .to_string()
            .contains("`reflect` takes no value; write it as a bare key"));
    }

    #[test]
    fn reflect_is_rejected_where_there_is_no_impl_to_emit() {
        let string = parse_quote! {
            #[buffa(remote = Remote, reflect)]
            struct S(Remote);
        };
        let bytes = parse_quote! {
            #[buffa(remote = Remote, reflect)]
            struct B(Remote);
        };
        let pointer = parse_quote! {
            #[buffa(remote = Remote, reflect)]
            struct P<T>(Remote);
        };
        for result in [
            crate::string::derive(string),
            crate::bytes::derive(bytes),
            crate::box_ptr::derive(pointer),
        ] {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("applies to the `ProtoList` and `MapStorage` derives only"));
        }
    }

    /// Expands every derive with the `serde` key. Returns `(family, expansion)`.
    fn serde_expansions() -> Vec<(&'static str, String)> {
        macro_rules! keyed {
            ($name:literal, $derive:path, { $($decl:tt)* }) => {{
                let input: syn::DeriveInput = parse_quote! {
                    #[buffa(remote = Remote, serde)]
                    $($decl)*
                };
                ($name, $derive(input).expect("keyed expansion").to_string())
            }};
        }
        vec![
            keyed!("string", crate::string::derive, {
                struct S(Remote);
            }),
            keyed!("bytes", crate::bytes::derive, {
                struct B(Remote);
            }),
            keyed!("list", crate::list::derive, {
                struct L<T>(Remote);
            }),
            keyed!("box", crate::box_ptr::derive, {
                struct P<T>(Remote);
            }),
            keyed!("map", crate::map::derive, {
                struct M<K, V>(Remote);
            }),
        ]
    }

    /// Every name a serde expansion introduces starts with `__buffa` or
    /// `__Buffa`: the lifetime, the generic parameters, the bindings, and the
    /// visitor type of the string and bytes forms.
    #[test]
    fn serde_impls_use_the_reserved_names() {
        for (name, keyed) in serde_expansions() {
            let mut wants = vec![
                ":: serde :: Deserialize < '__buffa_de > for",
                "fn serialize < __BuffaSerializer : :: serde :: Serializer >",
                "__buffa_serializer : __BuffaSerializer",
                "fn deserialize < __BuffaDeserializer : :: serde :: Deserializer < '__buffa_de >>",
                "__buffa_deserializer : __BuffaDeserializer",
            ];
            if matches!(name, "string" | "bytes") {
                wants.extend([
                    "struct __BuffaVisitor < __BuffaValue >",
                    "fn expecting (& self , __buffa_formatter :",
                    "fn visit_str < __BuffaError : :: serde :: de :: Error > (self , __buffa_value : & :: core :: primitive :: str ,)",
                ]);
            }
            for want in wants {
                assert!(keyed.contains(want), "{name}: expected `{want}`:\n{keyed}");
            }
        }
    }

    /// Expands every derive with each optional impl, over tuple structs and
    /// over a named field with every override key. Returns
    /// `(family, expansion)`.
    fn every_expansion() -> Vec<(&'static str, String)> {
        // A named field and every override key, beside the tuple structs
        // without overrides that the other helpers expand.
        type Derive = fn(syn::DeriveInput) -> syn::Result<proc_macro2::TokenStream>;
        let overridden: [(&'static str, Derive, syn::DeriveInput); 5] = [
            (
                "string",
                crate::string::derive,
                parse_quote! {
                    #[buffa(remote = Remote, arbitrary, serde)]
                    struct S { inner: Remote }
                },
            ),
            (
                "bytes",
                crate::bytes::derive,
                parse_quote! {
                    #[buffa(remote = Remote, as_shared = shared, arbitrary, serde)]
                    struct B { inner: Remote }
                },
            ),
            (
                "list",
                crate::list::derive,
                parse_quote! {
                    #[buffa(remote = Remote, arbitrary, serde, reflect)]
                    struct L<T> { inner: Remote }
                },
            ),
            (
                "box",
                crate::box_ptr::derive,
                parse_quote! {
                    #[buffa(remote = Remote, new = make, into_inner = take, arbitrary, serde)]
                    struct P<T> { inner: Remote }
                },
            ),
            (
                "map",
                crate::map::derive,
                parse_quote! {
                    #[buffa(
                        remote = Remote, len = count, insert = put, clear = wipe, iter = entries,
                        arbitrary, serde, reflect,
                    )]
                    struct M<K, V> { inner: Remote }
                },
            ),
        ];
        let overridden = overridden.into_iter().map(|(name, derive, input)| {
            (
                name,
                derive(input).expect("overridden expansion").to_string(),
            )
        });
        let arbitrary = expansions()
            .into_iter()
            .map(|(name, _, keyed)| (name, keyed));
        arbitrary
            .chain(serde_expansions())
            .chain(reflect_expansions())
            .chain(overridden)
            .collect()
    }

    /// Every binding an expansion introduces starts with `__buffa_`: the
    /// parameters, the closure parameters and the `let` bindings. A plain
    /// name becomes a constant pattern beside a constant of that name, and
    /// takes the place of a one-segment override path with that name (#652).
    #[test]
    fn every_binding_starts_with_the_reserved_prefix() {
        struct Bindings(Vec<syn::Ident>);
        impl<'ast> syn::visit::Visit<'ast> for Bindings {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.push(pat.ident.clone());
                syn::visit::visit_pat_ident(self, pat);
            }
        }
        for (name, expansion) in every_expansion() {
            let file: syn::File = syn::parse_str(&expansion).expect("the expansion parses");
            let mut bindings = Bindings(Vec::new());
            syn::visit::Visit::visit_file(&mut bindings, &file);
            assert!(!bindings.0.is_empty(), "{name}: no bindings:\n{expansion}");
            for binding in bindings.0 {
                assert!(
                    binding.to_string().starts_with("__buffa_"),
                    "{name}: binding `{binding}`:\n{expansion}"
                );
            }
        }
    }

    /// Every primitive type an expansion names is spelled
    /// `::core::primitive::<name>`. A bare `str`, `u8` or `usize` names a
    /// type or alias of that name in scope at the derive instead (#707).
    #[test]
    fn every_primitive_is_named_through_core_primitive() {
        const PRIMITIVES: [&str; 17] = [
            "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32",
            "i64", "i128", "isize", "f32", "f64",
        ];
        struct BarePrimitives(Vec<String>);
        impl<'ast> syn::visit::Visit<'ast> for BarePrimitives {
            fn visit_path(&mut self, path: &'ast syn::Path) {
                if path.leading_colon.is_none() && path.segments.len() == 1 {
                    let name = path.segments[0].ident.to_string();
                    if PRIMITIVES.contains(&name.as_str()) {
                        self.0.push(name);
                    }
                }
                syn::visit::visit_path(self, path);
            }
        }
        for (name, expansion) in every_expansion() {
            let file: syn::File = syn::parse_str(&expansion).expect("the expansion parses");
            let mut bare = BarePrimitives(Vec::new());
            syn::visit::Visit::visit_file(&mut bare, &file);
            assert!(
                bare.0.is_empty(),
                "{name}: bare primitive paths {:?}:\n{expansion}",
                bare.0
            );
            // The string, bytes and map impls name a primitive.
            if matches!(name, "string" | "bytes" | "map") {
                assert!(
                    expansion.contains(":: core :: primitive ::"),
                    "{name}: no `::core::primitive` path:\n{expansion}"
                );
            }
        }
    }

    /// `from_wire` calls `WirePayload::to_str` and `WirePayload::as_slice` by
    /// path. With method-call syntax, a by-value method of the same name on a
    /// trait in scope at the derive is found first (#707).
    #[test]
    fn the_wire_payload_is_never_a_method_receiver() {
        #[derive(Default)]
        struct PayloadUses {
            method_calls: Vec<String>,
            reads: usize,
        }
        impl<'ast> syn::visit::Visit<'ast> for PayloadUses {
            fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
                let mut receiver = &*call.receiver;
                while let syn::Expr::Paren(inner) = receiver {
                    receiver = &inner.expr;
                }
                if let syn::Expr::Path(receiver) = receiver {
                    if receiver.path.is_ident("__buffa_payload") {
                        self.method_calls.push(call.method.to_string());
                    }
                }
                syn::visit::visit_expr_method_call(self, call);
            }
            fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
                if expr.path.is_ident("__buffa_payload") {
                    self.reads += 1;
                }
                syn::visit::visit_expr_path(self, expr);
            }
        }
        for (name, expansion) in every_expansion() {
            let file: syn::File = syn::parse_str(&expansion).expect("the expansion parses");
            let mut uses = PayloadUses::default();
            syn::visit::Visit::visit_file(&mut uses, &file);
            assert!(
                uses.method_calls.is_empty(),
                "{name}: method calls on `__buffa_payload` {:?}:\n{expansion}",
                uses.method_calls
            );
            if matches!(name, "string" | "bytes") {
                assert!(
                    uses.reads > 0,
                    "{name}: `from_wire` does not read `__buffa_payload`:\n{expansion}"
                );
            }
        }
    }

    /// The string impls call `serde` and the `ProtoString` surface only, so a
    /// crate can use the key on a string newtype without `buffa/json`. The
    /// bytes impls take base64 from `buffa::json_helpers`.
    #[test]
    fn only_the_bytes_form_uses_json_helpers() {
        for (name, keyed) in serde_expansions() {
            assert_eq!(
                keyed.contains("json_helpers"),
                name == "bytes",
                "{name}:\n{keyed}"
            );
        }
    }

    /// A `#![no_std]` crate can use the key: the expansions name `core`,
    /// `buffa::alloc` and `serde`, and never `std`.
    #[test]
    fn serde_expansions_do_not_name_std() {
        for (name, keyed) in serde_expansions() {
            assert!(
                !keyed.contains("std ::"),
                "{name}: expansion names `std`:\n{keyed}"
            );
        }
    }

    /// The string and bytes impls build the value in a visitor that has only
    /// string methods, so `null` reaches serde's default `invalid type` error.
    /// The visitor is driven by `deserialize_string` in both forms. The
    /// container impls call the wrapped type's `Deserialize`.
    #[test]
    fn string_and_bytes_deserialize_through_a_string_only_visitor() {
        for (name, keyed) in serde_expansions() {
            let wants_visitor = matches!(name, "string" | "bytes");
            for visitor_part in [
                "de :: Visitor < '__buffa_de > for __BuffaVisitor",
                ":: serde :: Deserializer :: deserialize_string (__buffa_deserializer ,",
            ] {
                assert_eq!(
                    keyed.contains(visitor_part),
                    wants_visitor,
                    "{name}: `{visitor_part}`:\n{keyed}"
                );
            }
            assert!(
                !keyed.contains("deserialize_str ("),
                "{name}: expansion calls `deserialize_str`:\n{keyed}"
            );
            for absent in [
                "fn visit_unit",
                "fn visit_none",
                "proto_string :: deserialize",
            ] {
                assert!(
                    !keyed.contains(absent),
                    "{name}: expansion contains `{absent}`:\n{keyed}"
                );
            }
        }
    }

    /// Expands every derive over the same newtype shapes the integration tests
    /// use. Returns `(family, without_key, with_key)` per derive.
    fn expansions() -> Vec<(&'static str, String, String)> {
        macro_rules! pair {
            ($name:literal, $derive:path, { $($decl:tt)* }) => {{
                let plain: syn::DeriveInput = parse_quote! {
                    #[buffa(remote = Remote)]
                    $($decl)*
                };
                let keyed: syn::DeriveInput = parse_quote! {
                    #[buffa(remote = Remote, arbitrary)]
                    $($decl)*
                };
                (
                    $name,
                    $derive(plain).expect("plain expansion").to_string(),
                    $derive(keyed).expect("keyed expansion").to_string(),
                )
            }};
        }
        vec![
            pair!("string", crate::string::derive, {
                struct S(Remote);
            }),
            pair!("bytes", crate::bytes::derive, {
                struct B(Remote);
            }),
            pair!("list", crate::list::derive, {
                struct L<T>(Remote);
            }),
            pair!("box", crate::box_ptr::derive, {
                struct P<T>(Remote);
            }),
            pair!("map", crate::map::derive, {
                struct M<K, V>(Remote);
            }),
        ]
    }

    /// Without the key, an expansion does not mention `Arbitrary`, so a
    /// newtype that did not ask for the impl does not depend on the
    /// `arbitrary` crate.
    #[test]
    fn key_absent_emits_no_arbitrary() {
        for (name, plain, _) in expansions() {
            assert!(
                !plain.contains("Arbitrary"),
                "{name}: expansion without the key mentions Arbitrary:\n{plain}"
            );
        }
    }

    /// The expansion contains the impl and no `cfg` attribute, which is the
    /// crate docs' contract.
    #[test]
    fn key_present_emits_an_unconditional_impl() {
        for (name, _, keyed) in expansions() {
            assert!(
                keyed.contains(":: arbitrary :: Arbitrary < '__buffa_arb > for"),
                "{name}: no Arbitrary impl emitted:\n{keyed}"
            );
            assert!(
                !keyed.contains("cfg"),
                "{name}: the expansion carries a cfg:\n{keyed}"
            );
        }
    }

    /// The seed is each family's canonical owned type, and the expansion
    /// does not name the remote type's `Arbitrary`.
    #[test]
    fn seed_is_the_canonical_type_not_the_remote() {
        let expected = [
            (
                "string",
                "__buffa_seed : :: buffa :: alloc :: string :: String",
            ),
            (
                "bytes",
                "__buffa_seed : :: buffa :: alloc :: vec :: Vec < :: core :: primitive :: u8 >",
            ),
            (
                "list",
                "__buffa_seed : :: buffa :: alloc :: vec :: Vec < T >",
            ),
            ("box", "__buffa_seed : T"),
            (
                "map",
                "__buffa_seed : :: buffa :: alloc :: vec :: Vec < (K , V) >",
            ),
        ];
        for (name, _, keyed) in expansions() {
            let want = expected
                .iter()
                .find(|(n, _)| *n == name)
                .expect("every family has an expected seed")
                .1;
            assert!(
                keyed.contains(want),
                "{name}: expected seed `{want}`:\n{keyed}"
            );
            assert!(
                !keyed.contains("Remote as :: arbitrary"),
                "{name}: the impl uses the remote type's own Arbitrary:\n{keyed}"
            );
        }
    }

    /// See [`super::TakeRest`]: only the box family keeps the trait default.
    /// No family overrides `size_hint`.
    #[test]
    fn only_the_box_family_keeps_the_default_take_rest() {
        for (name, _, keyed) in expansions() {
            assert_eq!(
                keyed.contains("fn arbitrary_take_rest"),
                name != "box",
                "{name}: wrong `arbitrary_take_rest` decision:\n{keyed}"
            );
            assert!(
                !keyed.contains("fn size_hint"),
                "{name}: the expansion overrides size_hint:\n{keyed}"
            );
        }
    }

    /// The map impl builds through the `FromIterator` the user writes, so its
    /// bound has to be on the impl: a map whose `FromIterator` is narrower
    /// than the struct (`CustomMap<K, V>` with `impl<K: Ord, V>`) otherwise
    /// fails to compile.
    #[test]
    fn map_impl_is_bounded_on_from_iterator() {
        let (_, _, keyed) = expansions()
            .into_iter()
            .find(|(n, _, _)| *n == "map")
            .expect("map family expands");
        assert!(
            keyed.contains("Self : :: core :: iter :: FromIterator < (K , V) >"),
            "map: FromIterator bound missing from the Arbitrary impl:\n{keyed}"
        );
    }

    #[test]
    fn arbitrary_key_rejects_a_value() {
        let input: syn::DeriveInput = parse_quote! {
            #[buffa(remote = Remote, arbitrary = Something)]
            struct S(Remote);
        };
        let err = crate::string::derive(input).expect_err("a valued key is an error");
        assert!(
            err.to_string().contains("takes no value"),
            "unexpected error: {err}"
        );
    }

    /// Two `cfg_attr`s that both hold reach the derive as two keys.
    #[test]
    fn a_repeated_arbitrary_key_emits_one_impl() {
        let input: syn::DeriveInput = parse_quote! {
            #[buffa(remote = Remote, arbitrary)]
            #[buffa(arbitrary)]
            struct S(Remote);
        };
        let keyed = crate::string::derive(input)
            .expect("a repeated key is accepted")
            .to_string();
        assert_eq!(
            keyed
                .matches(":: arbitrary :: Arbitrary < '__buffa_arb > for")
                .count(),
            1,
            "{keyed}"
        );
    }

    #[test]
    fn unsupported_key_error_lists_the_arbitrary_key() {
        let input: syn::DeriveInput = parse_quote! {
            #[buffa(remote = Remote, nonsense = Something)]
            struct S(Remote);
        };
        let err = crate::string::derive(input).expect_err("an unknown key is an error");
        assert!(
            err.to_string().contains("`arbitrary`"),
            "unexpected error: {err}"
        );
    }
}
