//! Code generation for the lazy view family (`FooLazyView<'a>`).
//!
//! Generated **additively** under the `lazy_views` option: the eager
//! `FooView` family is unchanged, and each message additionally gets a
//! `FooLazyView<'a>` implementing `buffa::LazyMessageView` — a single
//! non-recursive decode pass that records nested/repeated message fields as
//! undecoded byte ranges (`LazyMessageFieldView` / `LazyRepeatedView`) and
//! decodes them only on access.
//!
//! Everything that is not a singular/repeated message field reuses the eager
//! machinery verbatim: scalars/strings/bytes borrow identically, groups and
//! editions `DELIMITED` fields decode eagerly into the eager view types,
//! oneofs without a deferred variant reuse the eager view-oneof enums, and map
//! fields reuse `MapView` with eager value views. The lazy structs are emitted
//! into their own `__buffa::lazy_view::` tree, beside the eager
//! `__buffa::view::` tree. A oneof with message variants gets an enum there too,
//! inside its message's module.

use crate::generated::descriptor::field_descriptor_proto::{Label, Type};
use crate::generated::descriptor::{DescriptorProto, FieldDescriptorProto};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::context::{ancillary_prefix, AncillaryKind, MessageScope};
use crate::impl_message::{
    effective_type, field_arm_pattern, is_real_oneof_member, is_supported_field_type,
    validated_field_number,
};
use crate::message::{is_map_field, rust_path_to_tokens};
use crate::view::{
    custom_view_default_impl, map_decode_arm, map_to_owned_expr, message_view_anchors_lifetime,
    oneof_decode_arms, oneof_variant_to_owned, oneof_view_struct_fields, repeated_decode_arm,
    repeated_to_owned, required_presence, resolve_lazy_view_path, resolve_lazy_view_ty_tokens,
    resolve_owned_path, resolve_owned_self_path, scalar_decode_arm, singular_to_owned,
    view_field_serialize_stmt, view_map_type, view_repeated_type, view_singular_type,
};
use crate::CodeGenError;

/// Is this field stored lazily on the lazy view? Singular/repeated message
/// fields and oneof message variants only — groups and editions `DELIMITED`
/// fields resolve to `TYPE_GROUP` via `effective_type` and stay eager (no length prefix to
/// defer), and map message values are reached through eager types.
/// Fields resolving to **extern** types (WKTs via `buffa-types`,
/// `extern_path`-mapped crates) also stay eager: the target crate may not
/// ship a lazy family, and WKT JSON needs the hand-written eager impls.
pub(crate) fn is_lazy_field(scope: MessageScope<'_>, field: &FieldDescriptorProto) -> bool {
    let features = crate::features::resolve_field(scope.ctx, field, scope.features);
    if effective_type(scope.ctx, field, &features) != Type::TYPE_MESSAGE {
        return false;
    }
    let Some(type_name) = field.type_name.as_deref() else {
        return false;
    };
    scope
        .ctx
        .rust_type_relative_split(type_name, scope.current_package, scope.nesting)
        .is_some_and(|split| !split.is_extern)
}

/// Does the lazy view defer any of these variants of one oneof? It then needs an
/// enum of its own.
pub(crate) fn has_lazy_variant(scope: MessageScope<'_>, fields: &[&FieldDescriptorProto]) -> bool {
    fields.iter().any(|f| is_lazy_field(scope, f))
}

/// The oneofs of `msg` that have members, each with its index.
pub(crate) fn oneof_groups(
    msg: &DescriptorProto,
) -> impl Iterator<Item = (usize, Vec<&FieldDescriptorProto>)> {
    (0..msg.oneof_decl.len()).filter_map(|idx| {
        let fields: Vec<_> = msg
            .field
            .iter()
            .filter(|f| is_real_oneof_member(f) && f.oneof_index == Some(idx as i32))
            .collect();
        (!fields.is_empty()).then_some((idx, fields))
    })
}

/// Generate the enums of the oneofs that have a deferred variant, for the
/// message's module in the `__buffa::lazy_view::` tree.
pub(crate) fn generate_lazy_oneof_enums(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    oneof_idents: &std::collections::HashMap<usize, proc_macro2::Ident>,
) -> Result<TokenStream, CodeGenError> {
    oneof_groups(msg)
        .filter(|(_, fields)| has_lazy_variant(scope, fields))
        .map(|(idx, _)| crate::view::generate_oneof_view_enum(scope, msg, idx, oneof_idents, true))
        .collect()
}

/// Generate the `FooLazyView` struct + impls for `msg`.
///
/// Returns the top-level token stream, destined for the mirrored
/// `__buffa::lazy_view::` position. The oneof enums that aren't shared with the
/// eager family come from [`generate_lazy_oneof_enums`].
pub(crate) fn generate_lazy_view_with_nesting(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    rust_name: &str,
) -> Result<TokenStream, CodeGenError> {
    let MessageScope {
        ctx,
        current_package,
        proto_fqn,
        features,
        nesting,
    } = scope;
    let preserve_unknown_fields = scope.preserve_unknown_fields();

    let oneof_idents = crate::oneof::resolve_oneof_idents(msg, proto_fqn)?;
    let deprecated_field_allow = crate::message::deprecated_field_allow(ctx, msg, proto_fqn);
    let lazy_ident = format_ident!("{}LazyView", rust_name);

    let view_depth = nesting + 2;
    let view_scope = MessageScope {
        nesting: view_depth,
        ..scope
    };
    let view_oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::ViewOneof,
        current_package,
        proto_fqn,
        view_depth,
    );
    let lazy_oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::LazyView,
        current_package,
        proto_fqn,
        view_depth,
    );
    let oneof_prefix = |fields: &[&FieldDescriptorProto]| {
        if has_lazy_variant(scope, fields) {
            lazy_oneof_prefix.clone()
        } else {
            view_oneof_prefix.clone()
        }
    };
    let owned_oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::Oneof,
        current_package,
        proto_fqn,
        view_depth,
    );

    let lazy_fields = msg
        .field
        .iter()
        .filter(|f| is_supported_field_type(f.r#type.unwrap_or_default()))
        .map(|f| lazy_struct_field(view_scope, msg, f))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let direct_fields: Vec<&TokenStream> =
        lazy_fields.iter().map(|(tokens, _, _)| tokens).collect();

    let oneof_view_fields =
        oneof_view_struct_fields(ctx, msg, &oneof_prefix, features, &oneof_idents)?;
    let oneof_struct_fields: Vec<&TokenStream> =
        oneof_view_fields.iter().map(|(tokens, _)| tokens).collect();

    // Required-field presence tracking (#170) — same parts as the eager view,
    // so eager and lazy views answer `has_*` identically.
    let required = required_presence(view_scope, msg);
    let required_seen_struct_fields = &required.struct_fields;
    let required_has_methods = &required.has_methods;

    let (scalar_arms, repeated_arms, oneof_arms) = build_lazy_decode_arms(
        view_scope,
        msg,
        &oneof_prefix,
        &oneof_idents,
        &required.bit_stmts,
    )?;

    let owned_fields = build_lazy_to_owned_fields(
        view_scope,
        msg,
        &oneof_prefix,
        &owned_oneof_prefix,
        &oneof_idents,
    )?;

    let unknown_fields_field = if preserve_unknown_fields {
        quote! { pub __buffa_unknown_fields: ::buffa::UnknownFieldsView<'a>, }
    } else {
        quote! {}
    };
    let is_lazy = |f: &FieldDescriptorProto| is_lazy_field(view_scope, f);
    let view_encode_methods = crate::impl_message::build_view_encode_methods(
        ctx,
        msg,
        preserve_unknown_fields,
        features,
        &oneof_idents,
        &oneof_prefix,
        Some(&is_lazy),
        &quote! { pub },
    )?;

    let message_name_impl = crate::impl_message::message_name_impl(
        current_package,
        proto_fqn,
        &quote! { <'a> },
        &quote! { #lazy_ident<'a> },
    );

    let serialize_impl = if ctx.config.generate_json {
        crate::feature_gates::cfg_block(
            generate_lazy_view_serialize(
                view_scope,
                msg,
                &lazy_ident,
                &oneof_prefix,
                &oneof_idents,
            )?,
            ctx.config.feature_gates().json,
        )
    } else {
        quote! {}
    };

    let before_tag_capture = if preserve_unknown_fields {
        quote! { let before_tag = cur; }
    } else {
        quote! {}
    };
    let unknown_field_handling = if preserve_unknown_fields {
        quote! {
            let span_len = before_tag.len() - cur.len();
            view.__buffa_unknown_fields.push_record(before_tag, span_len, ctx)?;
        }
    } else {
        quote! {}
    };

    // Lazy views differ from eager ones only in the message field: a lazy
    // singular message field is `LazyMessageFieldView<'a, V>`, which borrows the
    // buffer itself, so it anchors `'a` and needs no marker. See
    // `message_view_anchors_lifetime`.
    let has_phantom_field =
        !message_view_anchors_lifetime(ctx, msg, features, preserve_unknown_fields, true);
    let phantom_field = if has_phantom_field {
        quote! { #[doc(hidden)] pub __buffa_phantom: ::core::marker::PhantomData<&'a ()>, }
    } else {
        quote! {}
    };

    let owned_path = resolve_owned_self_path(view_scope)?;

    let doc = format!(
        " Lazy view of `{proto_fqn}`: nested and repeated message fields are\n \
         recorded as undecoded byte ranges and decoded on access. See\n \
         [`::buffa::LazyMessageView`] for the deferred-validation contract;\n \
         the eager, whole-tree-validated counterpart is named `{rust_name}View`.\n\n \
         Map values, groups, and extern-typed fields (e.g. well-known types)\n \
         hold eagerly-decoded `{rust_name}View`-family types; only\n \
         singular/repeated message fields and oneof message variants defer.\n\n \
         # Examples\n\n \
         ```rust,ignore\n \
         use buffa::LazyMessageView;\n\n \
         let view = {rust_name}LazyView::decode_lazy(&bytes)?;\n \
         ```"
    );

    // Lazy field types never leak redacted payloads through Debug (they print
    // fragment counts), but scalar/string/bytes fields can — reuse the same
    // redaction policy as the eager view.
    let custom_default_impl =
        custom_view_default_impl(view_scope, msg, &lazy_ident, has_phantom_field)?;
    let has_custom_default_impl = custom_default_impl.is_some();
    let any_redacted = lazy_fields.iter().any(|(_, _, redacted)| *redacted);
    let redacted_derive = if has_custom_default_impl {
        quote! { #[derive(Clone)] }
    } else {
        quote! { #[derive(Clone, Default)] }
    };
    let (debug_derive, debug_impl) = if ctx.skip_debug(proto_fqn) {
        (
            redacted_derive,
            crate::view::fully_redacted_debug(&lazy_ident, &quote! { <'a> }),
        )
    } else if any_redacted {
        let placeholder = crate::message::DEBUG_REDACT_PLACEHOLDER;
        let name_str = lazy_ident.to_string();
        let mut names: Vec<String> = Vec::new();
        let mut values: Vec<TokenStream> = Vec::new();
        for (_, ident, redacted) in &lazy_fields {
            names.push(ident.to_string().trim_start_matches("r#").to_string());
            values.push(if *redacted {
                quote! { &::core::format_args!(#placeholder) }
            } else {
                quote! { &self.#ident }
            });
        }
        for (_, ident) in &oneof_view_fields {
            names.push(ident.to_string().trim_start_matches("r#").to_string());
            values.push(quote! { &self.#ident });
        }
        (
            redacted_derive,
            quote! {
                #deprecated_field_allow
                impl<'a> ::core::fmt::Debug for #lazy_ident<'a> {
                    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                        f.debug_struct(#name_str)
                            #(.field(#names, #values))*
                            .finish()
                    }
                }
            },
        )
    } else if has_custom_default_impl {
        (quote! { #[derive(Clone, Debug)] }, quote! {})
    } else {
        (quote! { #[derive(Clone, Debug, Default)] }, quote! {})
    };

    // Scoped #[allow(non_snake_case)] for non-snake member names (verbatim
    // camelCase protos or collision fallbacks); empty otherwise. Applied to
    // the inherent impl too, which holds the `has_<name>` methods.
    let non_snake_attr = ctx.message_non_snake_attr(msg);
    let wire_type_mismatch_arms = crate::impl_message::wire_type_mismatch_arms(ctx, msg, features)?;

    Ok(quote! {
        #[doc = #doc]
        #debug_derive
        #non_snake_attr
        pub struct #lazy_ident<'a> {
            #(#direct_fields)*
            #(#oneof_struct_fields)*
            #unknown_fields_field
            #(#required_seen_struct_fields)*
            #phantom_field
        }

        #debug_impl

        #custom_default_impl

        #non_snake_attr
        #deprecated_field_allow
        impl<'a> #lazy_ident<'a> {
            /// Decode from `buf` under the limits carried by `ctx`, recording
            /// nested/repeated message fields as byte ranges.
            ///
            /// **Not part of the public API.**
            #[doc(hidden)]
            pub fn _decode_lazy_ctx(
                buf: &'a [u8],
                ctx: ::buffa::DecodeContext<'_>,
            ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
                let mut view = Self::default();
                view._merge_lazy(buf, ctx)?;
                ::core::result::Result::Ok(view)
            }

            /// Merge fields from `buf` into this view (proto merge semantics;
            /// deferred message fragments accumulate).
            ///
            /// **Not part of the public API.**
            #[doc(hidden)]
            pub fn _merge_lazy(
                &mut self,
                buf: &'a [u8],
                ctx: ::buffa::DecodeContext<'_>,
            ) -> ::core::result::Result<(), ::buffa::DecodeError> {
                let _ = ctx;
                #[allow(unused_variables)]
                let view = self;
                let mut cur: &'a [u8] = buf;
                while !cur.is_empty() {
                    #before_tag_capture
                    let tag = ::buffa::encoding::Tag::decode(&mut cur)?;
                    match (tag.field_number(), tag.wire_type()) {
                        #(#scalar_arms)*
                        #(#repeated_arms)*
                        #(#oneof_arms)*
                        #wire_type_mismatch_arms
                        _ => {
                            ::buffa::encoding::skip_field_depth(tag, &mut cur, ctx.depth())?;
                            #unknown_field_handling
                        }
                    }
                }
                ::core::result::Result::Ok(())
            }

            #(#required_has_methods)*
        }

        impl<'a> ::buffa::LazyMessageView<'a> for #lazy_ident<'a> {
            type Owned = #owned_path;

            fn decode_lazy(
                buf: &'a [u8],
            ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
                let __limit = ::core::cell::Cell::new(::buffa::DEFAULT_UNKNOWN_FIELD_LIMIT);
                let __elem = ::core::cell::Cell::new(::buffa::DEFAULT_ELEMENT_MEMORY_LIMIT);
                Self::_decode_lazy_ctx(
                    buf,
                    ::buffa::DecodeContext::new(::buffa::RECURSION_LIMIT, &__limit)
                        .with_element_memory(&__elem),
                )
            }

            fn decode_lazy_with_ctx(
                buf: &'a [u8],
                ctx: ::buffa::DecodeContext<'_>,
            ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
                Self::_decode_lazy_ctx(buf, ctx)
            }

            fn merge_lazy(
                &mut self,
                buf: &'a [u8],
                ctx: ::buffa::DecodeContext<'_>,
            ) -> ::core::result::Result<(), ::buffa::DecodeError> {
                self._merge_lazy(buf, ctx)
            }

            #[allow(clippy::useless_conversion, clippy::needless_update)]
            #deprecated_field_allow
            fn to_owned_message(
                &self,
            ) -> ::core::result::Result<#owned_path, ::buffa::DecodeError> {
                #[allow(unused_imports)]
                use ::buffa::alloc::string::ToString as _;
                #[allow(unused_imports)]
                use ::buffa::MessageView as _;
                // Lazy views have no backing `Bytes` source; eager to_owned
                // helpers are reused with the copy fallback.
                let __buffa_src: ::core::option::Option<&::buffa::bytes::Bytes> =
                    ::core::option::Option::None;
                let _ = __buffa_src;
                ::core::result::Result::Ok(#owned_path {
                    #(#owned_fields)*
                    ..::core::default::Default::default()
                })
            }
        }

        /// Re-encoding: recorded fragments are replayed byte-for-byte
        /// **without validation** — wire-equivalent to the merged value, and
        /// a never-accessed malformed deferred field round-trips silently.
        /// Inherent rather than [`::buffa::ViewEncode`] (whose `MessageView`
        /// supertrait carries the eager whole-tree-validated contract); the
        /// fuller `ViewEncode` set (`encode_length_delimited`,
        /// `encode_with_cache`) lives on the eager view.
        #deprecated_field_allow
        impl<'a> #lazy_ident<'a> {
            #view_encode_methods

            /// Compute size, then write. Primary encode entry point.
            ///
            /// # Panics
            ///
            /// Panics if the encoded size exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]) — see
            /// [`try_encode`](Self::try_encode) for the error-returning
            /// variant.
            #[inline]
            pub fn encode(&self, buf: &mut impl ::buffa::EncodeSink) {
                self.try_encode(buf)
                    .unwrap_or_else(|_| ::buffa::encode_size_overflow())
            }

            /// Encode, returning an error instead of panicking if the
            /// encoded size exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]).
            ///
            /// On `Err`, nothing is written to `buf`.
            ///
            /// # Errors
            ///
            /// Returns [`::buffa::EncodeError::MessageTooLarge`] if the
            /// encoded size exceeds the limit.
            pub fn try_encode(
                &self,
                buf: &mut impl ::buffa::EncodeSink,
            ) -> ::core::result::Result<(), ::buffa::EncodeError> {
                let mut __cache = ::buffa::SizeCache::new();
                ::buffa::checked_encode_size(self.compute_size(&mut __cache))?;
                self.write_to(&mut __cache, buf);
                ::core::result::Result::Ok(())
            }

            /// Encoded byte size of this view.
            ///
            /// # Panics
            ///
            /// Panics if the encoded size exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]) — see
            /// [`try_encoded_len`](Self::try_encoded_len) for the
            /// error-returning variant.
            #[inline]
            #[must_use]
            pub fn encoded_len(&self) -> u32 {
                self.try_encoded_len()
                    .unwrap_or_else(|_| ::buffa::encode_size_overflow())
            }

            /// Encoded byte size, returning an error instead of panicking
            /// if it exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]).
            ///
            /// # Errors
            ///
            /// Returns [`::buffa::EncodeError::MessageTooLarge`] if the
            /// encoded size exceeds the limit.
            pub fn try_encoded_len(
                &self,
            ) -> ::core::result::Result<u32, ::buffa::EncodeError> {
                ::buffa::checked_encode_size(
                    self.compute_size(&mut ::buffa::SizeCache::new()),
                )
            }

            /// Encode this view to a new `Vec<u8>`.
            ///
            /// # Panics
            ///
            /// Panics if the encoded size exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]) — see
            /// [`try_encode_to_vec`](Self::try_encode_to_vec) for the
            /// error-returning variant. In debug builds, also panics if the
            /// two encode passes disagree on the byte count.
            #[inline]
            #[must_use]
            pub fn encode_to_vec(&self) -> ::buffa::alloc::vec::Vec<u8> {
                let mut __cache = ::buffa::SizeCache::new();
                let __size = match ::buffa::checked_encode_size(
                    self.compute_size(&mut __cache),
                ) {
                    ::core::result::Result::Ok(__size) => __size as usize,
                    ::core::result::Result::Err(_) => ::buffa::encode_size_overflow(),
                };
                let mut __buf = ::buffa::alloc::vec::Vec::with_capacity(__size);
                self.write_to(&mut __cache, &mut __buf);
                ::buffa::debug_assert_two_pass(__buf.len(), __size);
                __buf
            }

            /// Encode to a new `Vec<u8>`, returning an error instead of
            /// panicking if the encoded size exceeds the 2 GiB protobuf
            /// limit ([`::buffa::MAX_MESSAGE_BYTES`]).
            ///
            /// # Errors
            ///
            /// Returns [`::buffa::EncodeError::MessageTooLarge`] if the
            /// encoded size exceeds the limit.
            ///
            /// # Panics
            ///
            /// In debug builds, panics if the two encode passes disagree
            /// on the byte count.
            pub fn try_encode_to_vec(
                &self,
            ) -> ::core::result::Result<::buffa::alloc::vec::Vec<u8>, ::buffa::EncodeError>
            {
                let mut __cache = ::buffa::SizeCache::new();
                let __size =
                    ::buffa::checked_encode_size(self.compute_size(&mut __cache))? as usize;
                let mut __buf = ::buffa::alloc::vec::Vec::with_capacity(__size);
                self.write_to(&mut __cache, &mut __buf);
                ::buffa::debug_assert_two_pass(__buf.len(), __size);
                ::core::result::Result::Ok(__buf)
            }

            /// Encode this view to a new [`::buffa::bytes::Bytes`].
            ///
            /// # Panics
            ///
            /// Panics if the encoded size exceeds the 2 GiB protobuf limit
            /// ([`::buffa::MAX_MESSAGE_BYTES`]) — see
            /// [`try_encode_to_bytes`](Self::try_encode_to_bytes) for the
            /// error-returning variant. In debug builds, also panics if the
            /// two encode passes disagree on the byte count.
            #[inline]
            #[must_use]
            pub fn encode_to_bytes(&self) -> ::buffa::bytes::Bytes {
                ::buffa::bytes::Bytes::from(self.encode_to_vec())
            }

            /// Encode to a new [`::buffa::bytes::Bytes`], returning an
            /// error instead of panicking if the encoded size exceeds the
            /// 2 GiB protobuf limit ([`::buffa::MAX_MESSAGE_BYTES`]).
            ///
            /// # Errors
            ///
            /// Returns [`::buffa::EncodeError::MessageTooLarge`] if the
            /// encoded size exceeds the limit.
            ///
            /// # Panics
            ///
            /// In debug builds, panics if the two encode passes disagree
            /// on the byte count.
            pub fn try_encode_to_bytes(
                &self,
            ) -> ::core::result::Result<::buffa::bytes::Bytes, ::buffa::EncodeError> {
                self.try_encode_to_vec().map(::buffa::bytes::Bytes::from)
            }
        }

        #serialize_impl

        #message_name_impl
    })
}

/// One struct field declaration: lazy types for singular/repeated message
/// fields, the eager view types for everything else.
fn lazy_struct_field(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    field: &FieldDescriptorProto,
) -> Result<Option<(TokenStream, proc_macro2::Ident, bool)>, CodeGenError> {
    let MessageScope { ctx, proto_fqn, .. } = scope;
    if is_real_oneof_member(field) {
        return Ok(None);
    }

    let field_name = field
        .name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.name"))?;
    let ident = ctx.field_ident(field_name, field.number.unwrap_or(0));
    let number = field.number.unwrap_or(0);
    let is_repeated = field.label.unwrap_or_default() == Label::LABEL_REPEATED;
    let field_fqn = format!("{}.{}", proto_fqn, field_name);
    let proto_comment = ctx.comment(&field_fqn);

    if is_repeated && is_map_field(msg, field) {
        let tag_line = format!("Field {number}: `{field_name}` (map)");
        let doc = crate::comments::doc_attrs_with_tag_resolved(proto_comment, &tag_line, scope);
        let map_ty = view_map_type(scope, msg, field, &quote! { 'a })?;
        let deprecated_attr = crate::view::view_field_deprecated_attr(ctx, field, &field_fqn);
        return Ok(Some((
            quote! { #doc #deprecated_attr pub #ident: #map_ty, },
            ident,
            crate::message::is_hidden_in_debug(scope, field),
        )));
    }

    let tag_line = format!("Field {number}: `{field_name}`");
    let doc = crate::comments::doc_attrs_with_tag_resolved(proto_comment, &tag_line, scope);

    let lazy = is_lazy_field(scope, field);
    let self_fqn = format!(".{proto_fqn}");
    let is_self = field.type_name.as_deref() == Some(self_fqn.as_str());
    let rust_type = match (lazy, is_repeated) {
        (true, true) => {
            let elem = if is_self {
                quote! { Self }
            } else {
                resolve_lazy_view_ty_tokens(scope, field, &quote! { 'a })?
            };
            quote! { ::buffa::LazyRepeatedView<'a, #elem> }
        }
        (true, false) => {
            let sub = if is_self {
                quote! { Self }
            } else {
                resolve_lazy_view_ty_tokens(scope, field, &quote! { 'a })?
            };
            quote! { ::buffa::LazyMessageFieldView<'a, #sub> }
        }
        (false, true) => view_repeated_type(scope, field, &quote! { 'a })?,
        (false, false) => view_singular_type(scope, field, &quote! { 'a })?,
    };

    let deprecated_attr = crate::view::view_field_deprecated_attr(ctx, field, &field_fqn);
    Ok(Some((
        quote! { #doc #deprecated_attr pub #ident: #rust_type, },
        ident,
        crate::message::is_hidden_in_debug(scope, field),
    )))
}

/// Decode match arms: lazy record arms for message fields, the eager arms for
/// everything else (scalars, strings, bytes, enums, groups, maps).
#[allow(clippy::type_complexity)]
fn build_lazy_decode_arms(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    view_oneof_prefix: crate::view::OneofPrefix<'_>,
    oneof_idents: &std::collections::HashMap<usize, proc_macro2::Ident>,
    required_bit_stmts: &std::collections::HashMap<u32, TokenStream>,
) -> Result<(Vec<TokenStream>, Vec<TokenStream>, Vec<TokenStream>), CodeGenError> {
    let scalar_arms = msg
        .field
        .iter()
        .filter(|f| {
            !is_real_oneof_member(f)
                && f.label.unwrap_or_default() != Label::LABEL_REPEATED
                && is_supported_field_type(f.r#type.unwrap_or_default())
        })
        .map(|f| {
            if is_lazy_field(scope, f) {
                lazy_singular_message_arm(scope, f)
            } else {
                let bit_stmt = f.number.and_then(|n| required_bit_stmts.get(&(n as u32)));
                scalar_decode_arm(scope, f, bit_stmt)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut repeated_arms = msg
        .field
        .iter()
        .filter(|f| {
            f.label.unwrap_or_default() == Label::LABEL_REPEATED
                && !is_map_field(msg, f)
                && is_supported_field_type(f.r#type.unwrap_or_default())
        })
        .map(|f| {
            if is_lazy_field(scope, f) {
                lazy_repeated_message_arm(scope, f)
            } else {
                repeated_decode_arm(scope, f)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;

    let map_arms = msg
        .field
        .iter()
        .filter(|f| f.label.unwrap_or_default() == Label::LABEL_REPEATED && is_map_field(msg, f))
        .map(|f| map_decode_arm(scope, msg, f))
        .collect::<Result<Vec<_>, _>>()?;
    repeated_arms.extend(map_arms);

    let mut oneof_arms: Vec<TokenStream> = Vec::new();
    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        let base_ident = match oneof_idents.get(&idx) {
            Some(id) => id,
            None => continue,
        };
        let oneof_name = oneof
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("oneof.name"))?;
        let fields: Vec<_> = msg
            .field
            .iter()
            .filter(|f| is_real_oneof_member(f) && f.oneof_index == Some(idx as i32))
            .collect();
        let prefix = view_oneof_prefix(&fields);
        let (lazy, eager): (Vec<_>, Vec<_>) =
            fields.into_iter().partition(|f| is_lazy_field(scope, f));
        let field_ident = scope.ctx.oneof_ident(oneof_name);
        for f in lazy {
            oneof_arms.push(lazy_oneof_message_arm(
                f,
                &field_ident,
                &quote! { #prefix #base_ident },
            )?);
        }
        oneof_arms.extend(oneof_decode_arms(
            scope, base_ident, oneof_name, &eager, &prefix,
        )?);
    }

    Ok((scalar_arms, repeated_arms, oneof_arms))
}

/// Lazy: record the byte range and remaining budgets; `get()` merges
/// multiple occurrences and charges the budgets on access.
fn lazy_singular_message_arm(
    scope: MessageScope<'_>,
    field: &FieldDescriptorProto,
) -> Result<TokenStream, CodeGenError> {
    let field_number = validated_field_number(field)?;
    let ident = scope.ctx.field_ident(
        field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?,
        field.number.unwrap_or(0),
    );
    let pattern = field_arm_pattern(field_number, Type::TYPE_MESSAGE);
    Ok(quote! {
        #pattern => {
            let __sub_ctx = ctx.descend()?;
            let sub = ::buffa::types::borrow_bytes(&mut cur)?;
            // Charged for the same reason the repeated arm is. A singular
            // message field repeated on the wire accumulates one retained
            // byte range per occurrence, because the lazy path defers the
            // merge the eager decoder performs in place — so this `Vec` is
            // an amplification the eager path does not have.
            ctx.register_element_memory(
                ::core::mem::size_of::<&'a [u8]>(),
            )?;
            view.#ident.push_fragment(sub, __sub_ctx);
        }
    })
}

/// Like [`lazy_singular_message_arm`]: occurrences of the variant that is
/// already set accumulate, and another variant replaces it.
fn lazy_oneof_message_arm(
    field: &FieldDescriptorProto,
    field_ident: &proc_macro2::Ident,
    view_enum: &TokenStream,
) -> Result<TokenStream, CodeGenError> {
    let variant = crate::oneof::oneof_variant_ident(
        field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?,
    );
    let pattern = field_arm_pattern(validated_field_number(field)?, Type::TYPE_MESSAGE);
    Ok(quote! {
        #pattern => {
            let __sub_ctx = ctx.descend()?;
            let sub = ::buffa::types::borrow_bytes(&mut cur)?;
            ctx.register_element_memory(
                ::core::mem::size_of::<&'a [u8]>(),
            )?;
            if let ::core::option::Option::Some(#view_enum::#variant(ref mut existing)) =
                view.#field_ident
            {
                existing.push_fragment(sub, __sub_ctx);
            } else {
                let mut value = ::buffa::LazyMessageFieldView::unset();
                value.push_fragment(sub, __sub_ctx);
                view.#field_ident = ::core::option::Option::Some(#view_enum::#variant(value));
            }
        }
    })
}

fn lazy_repeated_message_arm(
    scope: MessageScope<'_>,
    field: &FieldDescriptorProto,
) -> Result<TokenStream, CodeGenError> {
    let field_number = validated_field_number(field)?;
    let ident = scope.ctx.field_ident(
        field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?,
        field.number.unwrap_or(0),
    );
    let pattern = field_arm_pattern(field_number, Type::TYPE_MESSAGE);
    Ok(quote! {
        #pattern => {
            let __sub_ctx = ctx.descend()?;
            let sub = ::buffa::types::borrow_bytes(&mut cur)?;
            // A deferred element still occupies a slot in the `Vec` of raw
            // byte ranges right now, whatever it costs later on access.
            ctx.register_element_memory(
                ::core::mem::size_of::<&'a [u8]>(),
            )?;
            view.#ident.push_bytes(sub, __sub_ctx);
        }
    })
}

/// `to_owned_message` field initialisers: lazy fields decode-then-convert
/// (errors propagate); everything else reuses the eager helpers.
fn build_lazy_to_owned_fields(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    view_oneof_prefix: crate::view::OneofPrefix<'_>,
    owned_oneof_prefix: &TokenStream,
    oneof_idents: &std::collections::HashMap<usize, proc_macro2::Ident>,
) -> Result<Vec<TokenStream>, CodeGenError> {
    let MessageScope { ctx, features, .. } = scope;
    let mut out = Vec::new();

    for field in &msg.field {
        if is_real_oneof_member(field) {
            continue;
        }
        let name = field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?;
        let ident = ctx.field_ident(name, field.number.unwrap_or(0));
        let is_repeated = field.label.unwrap_or_default() == Label::LABEL_REPEATED;
        if is_repeated && is_map_field(msg, field) {
            let expr = map_to_owned_expr(scope, msg, field, &ident)?;
            out.push(quote! { #ident: #expr, });
            continue;
        }
        let ty = effective_type(ctx, field, features);
        let init = if is_lazy_field(scope, field) {
            if is_repeated {
                // A custom `repeated_type` takes the built `Vec` through its
                // `From<Vec<T>>` (a `ProtoList` supertrait); the default `Vec`
                // returns it as is, so the output is unchanged without the knob.
                let finish = if crate::impl_message::field_repeated_repr(ctx, scope.proto_fqn, name)
                    .is_default()
                {
                    quote! { __out }
                } else {
                    quote! { ::core::convert::From::from(__out) }
                };
                quote! {
                    {
                        let mut __out =
                            ::buffa::alloc::vec::Vec::with_capacity(self.#ident.len());
                        for __r in self.#ident.iter() {
                            __out.push(__r?.to_owned_message()?);
                        }
                        #finish
                    }
                }
            } else {
                let owned_path = resolve_owned_path(scope, field)?;
                let owned_ty = rust_path_to_tokens(&owned_path);
                let some_path =
                    crate::impl_message::field_pointer_repr(scope.ctx, scope.proto_fqn, name)
                        .some_path(&owned_ty)?;
                quote! {
                    match self.#ident.get()? {
                        ::core::option::Option::Some(v) => {
                            #some_path::some(v.to_owned_message()?)
                        }
                        ::core::option::Option::None => ::buffa::MessageField::none(),
                    }
                }
            }
        } else if is_repeated {
            repeated_to_owned(scope, ty, &ident, name)
        } else {
            singular_to_owned(scope, field, ty, &ident, name)?
        };
        out.push(quote! { #ident: #init, });
    }

    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        let base_ident = match oneof_idents.get(&idx) {
            Some(id) => id,
            None => continue,
        };
        let oneof_name = oneof
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("oneof.name"))?;
        let group: Vec<_> = msg
            .field
            .iter()
            .filter(|f| is_real_oneof_member(f) && f.oneof_index == Some(idx as i32))
            .collect();
        if group.is_empty() {
            continue;
        }
        let field_ident = ctx.oneof_ident(oneof_name);
        let prefix = view_oneof_prefix(&group);
        let view_enum: TokenStream = quote! { #prefix #base_ident };
        let owned_enum: TokenStream = quote! { #owned_oneof_prefix #base_ident };

        let match_arms = group
            .iter()
            .map(|f| {
                let fname = f
                    .name
                    .as_deref()
                    .ok_or(CodeGenError::MissingField("field.name"))?;
                let variant = crate::oneof::oneof_variant_ident(fname);
                let ty = effective_type(ctx, f, features);
                let conv = if is_lazy_field(scope, f) {
                    crate::view::wrap_owned_variant(
                        scope,
                        ty,
                        oneof_name,
                        fname,
                        quote! { v.get_or_default()?.to_owned_message()? },
                    )
                } else {
                    oneof_variant_to_owned(scope, ty, oneof_name, fname)
                };
                Ok(quote! {
                    #view_enum::#variant(v) => #owned_enum::#variant(#conv),
                })
            })
            .collect::<Result<Vec<_>, CodeGenError>>()?;

        // Same split as the eager view's to_owned: message-typed variants
        // convert fallibly (`?` inside the arm), which a closure-based
        // `Option::map` cannot propagate — use a `match` for those groups.
        // Scalar-only groups keep `map` (clippy::manual_map fires on the
        // match form when no `?` is present).
        let has_fallible_variant = group.iter().any(|f| {
            let t = effective_type(ctx, f, features);
            t == Type::TYPE_MESSAGE || t == Type::TYPE_GROUP
        });
        if has_fallible_variant {
            out.push(quote! {
                #field_ident: match self.#field_ident.as_ref() {
                    ::core::option::Option::Some(v) => {
                        ::core::option::Option::Some(match v { #(#match_arms)* })
                    }
                    ::core::option::Option::None => ::core::option::Option::None,
                },
            });
        } else {
            out.push(quote! {
                #field_ident: self.#field_ident.as_ref().map(|v| match v { #(#match_arms)* }),
            });
        }
    }

    if scope.preserve_unknown_fields() {
        out.push(quote! {
            __buffa_unknown_fields: self
                .__buffa_unknown_fields
                .to_owned()?
                .into(),
        });
    }

    Ok(out)
}

/// `impl serde::Serialize`: lazy message fields decode-on-serialize (errors
/// become serde errors); everything else reuses the eager stmt builder.
fn generate_lazy_view_serialize(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    lazy_ident: &proc_macro2::Ident,
    view_oneof_prefix: crate::view::OneofPrefix<'_>,
    oneof_idents: &std::collections::HashMap<usize, proc_macro2::Ident>,
) -> Result<TokenStream, CodeGenError> {
    let mut stmts: Vec<TokenStream> = Vec::new();

    for field in &msg.field {
        if is_real_oneof_member(field) {
            continue;
        }
        if !is_supported_field_type(field.r#type.unwrap_or_default()) {
            continue;
        }
        let is_map =
            field.label.unwrap_or_default() == Label::LABEL_REPEATED && is_map_field(msg, field);
        if !is_map && is_lazy_field(scope, field) {
            stmts.push(lazy_field_serialize_stmt(scope, field)?);
        } else {
            stmts.push(view_field_serialize_stmt(scope, msg, field)?);
        }
    }

    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        let base_ident = match oneof_idents.get(&idx) {
            Some(id) => id,
            None => continue,
        };
        let oneof_name = oneof
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("oneof.name"))?;
        let field_ident = scope.ctx.oneof_ident(oneof_name);
        let fields: Vec<_> = msg
            .field
            .iter()
            .filter(|f| is_real_oneof_member(f) && f.oneof_index == Some(idx as i32))
            .collect();
        if fields.is_empty() {
            continue;
        }
        let prefix = view_oneof_prefix(&fields);
        let view_enum = quote! { #prefix #base_ident };
        let arms = fields
            .iter()
            .map(|f| crate::view::view_oneof_serialize_arm(scope, f, &view_enum, true))
            .collect::<Result<Vec<_>, _>>()?;
        stmts.push(quote! {
            if let ::core::option::Option::Some(ref __ov) = self.#field_ident {
                match __ov { #(#arms)* }
            }
        });
    }

    let deprecated_field_allow =
        crate::message::deprecated_field_allow(scope.ctx, msg, scope.proto_fqn);
    Ok(quote! {
        /// Serializes this lazy view as protobuf JSON, decoding deferred
        /// message fields on the fly. Malformed or over-budget deferred
        /// bytes surface as a serializer error.
        #deprecated_field_allow
        impl<'__a> ::serde::Serialize for #lazy_ident<'__a> {
            fn serialize<__S: ::serde::Serializer>(
                &self,
                __s: __S,
            ) -> ::core::result::Result<__S::Ok, __S::Error> {
                use ::serde::ser::SerializeMap as _;
                let mut __map = __s.serialize_map(::core::option::Option::None)?;
                #(#stmts)*
                __map.end()
            }
        }
    })
}

/// Lazy: decode-on-serialize; malformed bytes become a serde error.
fn lazy_field_serialize_stmt(
    scope: MessageScope<'_>,
    field: &FieldDescriptorProto,
) -> Result<TokenStream, CodeGenError> {
    let field_name = field
        .name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.name"))?;
    let json_name = field.json_name.as_deref().unwrap_or(field_name);
    let ident = scope.ctx.field_ident(field_name, field.number.unwrap_or(0));
    let is_repeated = field.label.unwrap_or_default() == Label::LABEL_REPEATED;

    if is_repeated {
        let path = resolve_lazy_view_path(scope, field)?;
        let elem_ty = quote! { #path <'__a> };
        return Ok(quote! {
            if !self.#ident.is_empty() {
                struct _WSeq<'__x, '__a>(
                    &'__x ::buffa::LazyRepeatedView<'__a, #elem_ty>,
                );
                impl<'__a> ::serde::Serialize for _WSeq<'_, '__a> {
                    fn serialize<__S: ::serde::Serializer>(&self, __s: __S) -> ::core::result::Result<__S::Ok, __S::Error> {
                        use ::serde::ser::SerializeSeq as _;
                        let mut __seq = __s.serialize_seq(::core::option::Option::Some(self.0.len()))?;
                        for __r in self.0.iter() {
                            match __r {
                                ::core::result::Result::Ok(__v) => __seq.serialize_element(&__v)?,
                                ::core::result::Result::Err(__e) => {
                                    return ::core::result::Result::Err(
                                        <__S::Error as ::serde::ser::Error>::custom(__e),
                                    );
                                }
                            }
                        }
                        __seq.end()
                    }
                }
                __map.serialize_entry(#json_name, &_WSeq(&self.#ident))?;
            }
        });
    }

    Ok(quote! {
        {
            match self.#ident.get() {
                ::core::result::Result::Ok(::core::option::Option::Some(__v)) => {
                    __map.serialize_entry(#json_name, &__v)?;
                }
                ::core::result::Result::Ok(::core::option::Option::None) => {}
                ::core::result::Result::Err(__e) => {
                    return ::core::result::Result::Err(
                        <__S::Error as ::serde::ser::Error>::custom(__e),
                    );
                }
            }
        }
    })
}
