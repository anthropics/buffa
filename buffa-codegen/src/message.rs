//! Message struct code generation.

use crate::generated::descriptor::field_descriptor_proto::{Label, Type};
use crate::generated::descriptor::DescriptorProto;
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

use crate::context::{ancillary_prefix, AncillaryKind, CodeGenContext, MessageScope};
use crate::defaults::parse_default_value;
use crate::features::ResolvedFeatures;
use crate::impl_message::{is_explicit_presence_scalar, is_real_oneof_member};
use crate::CodeGenError;

/// Qualified paths to the per-message / per-extension registry `const` items
/// emitted alongside the structs, bubbled up to the file-level
/// `register_types` fn. Each vec is relative to the scope where the
/// corresponding consts land (see `generate_message`'s doc comment).
#[derive(Default)]
pub(crate) struct RegistryPaths {
    /// `__*_JSON_ANY` consts (relative to the struct's scope).
    pub json_any: Vec<TokenStream>,
    /// `__*_TEXT_ANY` consts (relative to the struct's scope).
    pub text_any: Vec<TokenStream>,
    /// `__*_JSON_EXT` consts (relative to the message's module scope).
    pub json_ext: Vec<TokenStream>,
    /// `__*_TEXT_EXT` consts (relative to the message's module scope).
    pub text_ext: Vec<TokenStream>,
}

impl RegistryPaths {
    /// True when no entries were collected — gates whether the package
    /// stitcher emits `register_types` at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.json_any.is_empty()
            && self.text_any.is_empty()
            && self.json_ext.is_empty()
            && self.text_ext.is_empty()
    }
}

/// Separated output streams for a single message (and its nested messages,
/// already wrapped in `pub mod {nested_name} {}` blocks at each level).
///
/// Each `*_tree` stream mirrors the message-nesting structure: a top-level
/// message `Foo` with nested `Bar` produces an `oneof_tree` containing
/// `pub mod foo { /* Foo's oneofs */ pub mod bar { /* Bar's oneofs */ } }`.
/// The package-level assembler in `lib.rs` places each tree under its
/// `__buffa::<kind>::` root.
#[derive(Default)]
pub(crate) struct MessageOutput {
    /// Owned struct + impls — emitted at the message's owned-tree position.
    pub owned_top: TokenStream,
    /// Nested types (enums, nested-message structs, nested extensions) —
    /// emitted inside the message's `pub mod {name} {}` in the owned tree.
    pub owned_mod: TokenStream,
    /// Oneof enum definitions, wrapped in `pub mod {msg_name} { … }`.
    /// Destined for `__buffa::oneof::`.
    pub oneof_tree: TokenStream,
    /// View struct + impls, wrapped per-message-level. Destined for
    /// `__buffa::view::`.
    pub view_tree: TokenStream,
    /// Lazy view struct + impls (`lazy_views` option), wrapped
    /// per-message-level. Destined for `__buffa::lazy_view::`, its own
    /// module beside the eager views.
    pub lazy_view_tree: TokenStream,
    /// Oneof view enum definitions, wrapped per-message-level. Destined
    /// for `__buffa::view::oneof::`.
    pub view_oneof_tree: TokenStream,
    /// Registry const paths (relative to the package root).
    pub reg: RegistryPaths,
}

/// Generate Rust code for a message type (and its nested types).
///
/// `current_package` is the proto package of the file being generated.
/// Types belonging to this package are referenced without the module prefix
/// since the generated code will be wrapped in `pub mod pkg { ... }`.
///
/// `rust_name` is the Rust struct name to emit.  For top-level messages this
/// is the proto message name; for nested messages it is the simple proto name
/// (e.g. `Inner`) since module nesting provides scoping.
///
/// `proto_fqn` is the fully-qualified proto type name without a leading dot
/// (e.g. `google.protobuf.Timestamp`, `my.package.Outer.Inner`).  It is used
/// to emit the `TYPE_URL` constant.
/// Returns a [`MessageOutput`] bundling the separated owned / oneof /
/// view / view-oneof token streams plus registry-const paths.
pub(crate) fn generate_message(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    current_package: &str,
    rust_name: &str,
    proto_fqn: &str,
    features: &ResolvedFeatures,
    resolver: &crate::imports::ImportResolver,
) -> Result<MessageOutput, CodeGenError> {
    let scope = MessageScope {
        ctx,
        current_package,
        proto_fqn,
        features,
        nesting: 0,
    };
    generate_message_with_nesting(scope, msg, rust_name, resolver)
}

fn generate_message_with_nesting(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    rust_name: &str,
    resolver: &crate::imports::ImportResolver,
) -> Result<MessageOutput, CodeGenError> {
    let MessageScope {
        ctx,
        current_package,
        proto_fqn,
        features,
        nesting,
    } = scope;
    let name_ident = format_ident!("{}", rust_name);

    // MessageSet wire format: legacy Google encoding that wraps each extension
    // in a group at field 1. protoc enforces the "no regular fields" invariant
    // on the descriptor, so we don't re-check it here. The flag is read again
    // inside `generate_message_impl` to branch the unknown-fields snippets.
    let is_message_set = msg
        .options
        .as_option()
        .and_then(|o| o.message_set_wire_format)
        .unwrap_or(false);
    if is_message_set && !ctx.config.allow_message_set {
        return Err(CodeGenError::MessageSetNotSupported {
            message_name: proto_fqn.to_string(),
        });
    }
    // Its items live only in `__buffa_unknown_fields`, which the MessageSet
    // snippets in `generate_message_impl` read and write unconditionally, so
    // a MessageSet that drops unknown fields could hold no data and its
    // generated impls would name a field the struct does not have.
    if is_message_set && !ctx.preserve_unknown_fields(proto_fqn) {
        return Err(CodeGenError::MessageSetWithoutUnknownFields {
            message_name: proto_fqn.to_string(),
        });
    }

    // Nested enums — prefixed simple name, emitted inside the message's
    // module.
    let nested_enums = msg
        .enum_type
        .iter()
        .map(|e| {
            let enum_name = e.name.as_deref().unwrap_or("");
            let enum_fqn = format!("{}.{}", proto_fqn, enum_name);
            let enum_rust_name = ctx.config.prefixed_type_name(enum_name);
            crate::enumeration::generate_enum(
                scope.nested(&enum_fqn, features),
                e,
                &enum_rust_name,
                resolver,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Nested messages (skip map entry synthetics) — simple name, emitted
    // inside the message's module.
    //
    let nested_msgs = msg
        .nested_type
        .iter()
        .filter(|nested| {
            !nested
                .options
                .as_option()
                .and_then(|o| o.map_entry)
                .unwrap_or(false)
        })
        .map(|nested| {
            let nested_proto_name = nested.name.as_deref().unwrap_or("");
            let nested_fqn = format!("{}.{}", proto_fqn, nested_proto_name);
            let nested_rust_name = ctx.config.prefixed_type_name(nested_proto_name);
            let msg_features = crate::features::message_scope_features(features, nested, false);
            generate_message_with_nesting(
                scope.nested(&nested_fqn, &msg_features),
                nested,
                &nested_rust_name,
                resolver,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Direct struct fields (real oneof fields are excluded; they go in the oneof enum).
    // Type resolution uses the package path since the struct sits at the
    // package level, not inside the message's module.
    let generated_fields: Vec<GeneratedField> = msg
        .field
        .iter()
        .map(|f| generate_field(scope, msg, f, resolver))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    let direct_fields: Vec<&TokenStream> = generated_fields.iter().map(|f| &f.tokens).collect();

    // Collect (identifier, redacted) pairs for the manual Debug impl
    // (excludes __buffa_ internals).
    let mut debug_fields: Vec<(&Ident, bool)> = generated_fields
        .iter()
        .map(|f| (&f.ident, f.debug_redact))
        .collect();

    let setter_methods: TokenStream = generated_fields
        .iter()
        .filter_map(|f| f.setter.as_ref().map(|s| (f, s)))
        .map(|(f, s)| {
            let field_ident = &f.ident;
            let setter_ident = &s.ident;
            let field_name = field_ident.to_string();
            // Raw identifiers (e.g. `r#type`) don't resolve as intra-doc
            // links, so fall back to plain code formatting for those.
            let doc = if let Some(stripped) = field_name.strip_prefix("r#") {
                format!("Sets `{stripped}` to `Some(value)`, consuming and returning `self`.")
            } else {
                format!(
                    "Sets [`Self::{field_name}`] to `Some(value)`, consuming and returning `self`."
                )
            };
            let body = if s.use_into {
                quote! { Some(value.into()) }
            } else {
                quote! { Some(value) }
            };
            let param = &s.param_type;
            // The setter writes the deprecated field, so it is deprecated too:
            // without this, `msg.with_x(v)` stays silent while `msg.x = v`
            // warns, and the builder API becomes the quiet way to reach a
            // deprecated field. The impl-level guard covers the assignment.
            let setter_deprecated = f.deprecated.then(|| quote! { #[deprecated] });
            quote! {
                #[must_use = "with_* setters return `self` by value; assign or chain the result"]
                #[inline]
                #[doc = #doc]
                #setter_deprecated
                pub fn #setter_ident(mut self, value: #param) -> Self {
                    self.#field_ident = #body;
                    self
                }
            }
        })
        .collect();

    // The module that holds this message's nested types: the caller wraps
    // `owned_mod` in it, and each `__buffa` ancillary tree (view/oneof) has a
    // module of the same name. The owned Any-registry paths bubbled from
    // nested messages are prefixed with it.
    let proto_name = msg.name.as_deref().unwrap_or(rust_name);
    let mod_ident = make_field_ident(&ctx.message_module_name(proto_fqn));

    // Compute oneof enum identifiers for all non-synthetic oneofs up front.
    let oneof_idents = crate::oneof::resolve_oneof_idents(msg, proto_fqn)?;

    // Path prefix from this struct's emission scope to its oneof enums at
    // `__buffa::oneof::<msg_path>::`. The owned struct sits at `nesting`
    // levels below the package root.
    let oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::Oneof,
        current_package,
        proto_fqn,
        nesting,
    );

    let gates = ctx.config.feature_gates();

    // One `Option<OneofEnum>` field in the struct per non-synthetic oneof.
    let oneof_serde_attr = if ctx.config.generate_json {
        crate::feature_gates::cfg_attr(quote! { serde(flatten) }, gates.json)
    } else {
        quote! {}
    };
    let mut oneof_generated: Vec<(TokenStream, Ident)> = Vec::new();
    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        let (Some(enum_ident), Some(oneof_name)) = (oneof_idents.get(&idx), oneof.name.as_deref())
        else {
            continue;
        };
        let field_ident = ctx.oneof_ident(oneof_name);
        let opt = resolver.option_at(ctx, nesting);
        let rename_note = ctx
            .oneof_rename_note(oneof_name)
            .map(|note| quote! { #[doc = #note] });
        let custom_attrs = CodeGenContext::matching_attributes(
            &ctx.config.oneof_struct_field_attributes,
            &format!("{proto_fqn}.{oneof_name}"),
        )?;
        let tokens = quote! {
            #rename_note
            #oneof_serde_attr
            #custom_attrs
            pub #field_ident: #opt<#oneof_prefix #enum_ident>,
        };
        oneof_generated.push((tokens, field_ident));
    }
    let oneof_struct_fields: Vec<&TokenStream> = oneof_generated.iter().map(|(t, _)| t).collect();
    // Redaction of oneof payloads is handled by the oneof enum's own Debug impl.
    debug_fields.extend(oneof_generated.iter().map(|(_, id)| (id, false)));

    // When JSON is on, `__buffa_unknown_fields` becomes a `#[serde(flatten)]`
    // newtype wrapper whose Serialize/Deserialize route through the extension
    // registry. The wrapper has `Deref<Target = UnknownFields>` so all binary
    // encode/decode paths in impl_message.rs are unaffected (method-call
    // auto-deref and `&wrapper` → `&UnknownFields` coercion both apply).
    //
    // Gated on `has_extension_ranges`: protoc rejects `extend Foo { ... }`
    // when `Foo` lacks an `extensions N to M;` declaration, so a message
    // without one can never have a registry entry naming it as extendee.
    // Without this gate, the wrapper is pure overhead — `#[serde(flatten)]`
    // on derive-Deserialize buffers every unknown key through serde's
    // `Content::Map` (a `String` key and a buffered value) before the
    // wrapper can discard it. With the gate, extension-range-free messages
    // keep the pre-extensions `#[serde(skip)]` behavior (zero-alloc
    // `IgnoredAny` skip for unknown keys).
    let has_extension_ranges = !msg.extension_range.is_empty();
    let use_ext_json_wrapper =
        ctx.config.generate_json && ctx.preserve_unknown_fields(proto_fqn) && has_extension_ranges;
    let ext_json_wrapper_ident = format_ident!("__{}ExtJson", rust_name);
    let (unknown_fields_field, ext_json_wrapper_def) = if use_ext_json_wrapper {
        let arbitrary_attr = if ctx.config.generate_arbitrary {
            quote! { #[cfg_attr(feature = "arbitrary", derive(::arbitrary::Arbitrary))] }
        } else {
            quote! {}
        };
        let proto_fqn_lit = proto_fqn;
        // The wrapper struct and its Deref/DerefMut/From impls are
        // unconditional: encode/decode reach `__buffa_unknown_fields.push(..)`
        // through `DerefMut`, so the wrapper is part of the message's wire
        // codec, not just its JSON codec. Only the `Serialize` / `Deserialize`
        // impls (which reach into `extension_registry`, requiring
        // `buffa/json`) are feature-gated. This keeps the field's *type*
        // stable across feature combinations — a struct field can't change
        // type behind a `cfg`.
        let serde_impls = crate::feature_gates::cfg_block(
            quote! {
                impl ::serde::Serialize for #ext_json_wrapper_ident {
                    fn serialize<__S: ::serde::Serializer>(&self, s: __S)
                        -> ::core::result::Result<__S::Ok, __S::Error>
                    {
                        ::buffa::extension_registry::serialize_extensions(#proto_fqn_lit, &self.0, s)
                    }
                }
            },
            gates.json,
        );
        let serde_de_impl = crate::feature_gates::cfg_block(
            quote! {
                impl<'de> ::serde::Deserialize<'de> for #ext_json_wrapper_ident {
                    fn deserialize<__D: ::serde::Deserializer<'de>>(d: __D)
                        -> ::core::result::Result<Self, __D::Error>
                    {
                        ::buffa::extension_registry::deserialize_extensions(#proto_fqn_lit, d).map(Self)
                    }
                }
            },
            gates.json,
        );
        let wrapper = quote! {
            #[doc(hidden)]
            #[derive(Clone, Debug, Default, PartialEq)]
            #[repr(transparent)]
            #arbitrary_attr
            pub struct #ext_json_wrapper_ident(pub ::buffa::UnknownFields);

            impl ::core::ops::Deref for #ext_json_wrapper_ident {
                type Target = ::buffa::UnknownFields;
                fn deref(&self) -> &::buffa::UnknownFields { &self.0 }
            }
            impl ::core::ops::DerefMut for #ext_json_wrapper_ident {
                fn deref_mut(&mut self) -> &mut ::buffa::UnknownFields { &mut self.0 }
            }
            impl ::core::convert::From<::buffa::UnknownFields> for #ext_json_wrapper_ident {
                fn from(u: ::buffa::UnknownFields) -> Self { Self(u) }
            }
            #serde_impls
            #serde_de_impl
        };
        let flatten_attr = crate::feature_gates::cfg_attr(quote! { serde(flatten) }, gates.json);
        let field = quote! {
            #flatten_attr
            #[doc(hidden)]
            pub __buffa_unknown_fields: #ext_json_wrapper_ident,
        };
        (field, wrapper)
    } else if ctx.preserve_unknown_fields(proto_fqn) {
        // No wrapper — either generate_json is off, or this message has no
        // extension ranges. In the latter case the serde derive is present
        // and we must `#[serde(skip)]` to exclude the field from JSON; in
        // the former the attribute is harmless (no derive to read it).
        let skip_attr = if ctx.config.generate_json {
            crate::feature_gates::cfg_attr(quote! { serde(skip) }, gates.json)
        } else {
            quote! {}
        };
        let field = quote! {
            #skip_attr
            #[doc(hidden)]
            pub __buffa_unknown_fields: ::buffa::UnknownFields,
        };
        (field, quote! {})
    } else {
        (quote! {}, quote! {})
    };

    // Does this message have real (non-synthetic) oneofs?
    let has_real_oneofs = !oneof_struct_fields.is_empty();

    // Messages get a generated Deserialize impl, see
    // `generate_custom_deserialize`. Only a message with serde attributes from
    // the user derives it, because the generated impl can't honour them. Oneofs
    // and extension ranges always need the generated impl: the derive would
    // flatten them, which swallows errors in a oneof and buffers every
    // extension key.
    let needs_custom_deserialize = ctx.config.generate_json
        && (has_real_oneofs
            || (has_extension_ranges && ctx.preserve_unknown_fields(proto_fqn))
            || !has_user_serde_attribute(ctx, msg, proto_fqn)?);

    // Per-message JSON strictness: the derive path turns it into a serde
    // attribute, the custom visitor into a strict terminal arm. Both ask
    // `MessageScope`, which also applies the `generate_json` gate.
    let deny_unknown_json_fields = scope.deny_unknown_json_fields();

    // Oneof enum definitions — emitted inside the message's module.
    // Pass the file-level package as current_package, since
    // nesting=1 in the oneof codegen handles the module depth.
    let oneof_enums = msg
        .oneof_decl
        .iter()
        .enumerate()
        .map(|(idx, oneof)| {
            crate::oneof::generate_oneof_enum(
                ctx,
                msg,
                idx,
                oneof,
                current_package,
                proto_fqn,
                features,
                resolver,
                &oneof_idents,
                nesting,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    let table_impl = if ctx.uses_table_codec(proto_fqn) {
        Some(crate::table_codec::generate_table_impl(
            scope, msg, rust_name, resolver,
        )?)
    } else {
        None
    };
    let message_impl = crate::impl_message::generate_message_impl(
        ctx,
        msg,
        ctx.preserve_unknown_fields(proto_fqn),
        rust_name,
        current_package,
        proto_fqn,
        features,
        &oneof_idents,
        &oneof_prefix,
        nesting,
        table_impl,
    )?;

    let text_impl = crate::impl_text::generate_text_impl(
        ctx,
        msg,
        rust_name,
        current_package,
        proto_fqn,
        features,
        has_extension_ranges,
        &oneof_idents,
        &oneof_prefix,
        nesting,
    )?;

    let type_url = format!("type.googleapis.com/{proto_fqn}");
    // From the name before `escape_type_name`: the suffix would give `bool`
    // (`bool_`) and `Bool_` one constant name, and two siblings that
    // snake_case alike are already rejected as a module conflict.
    let upper =
        crate::oneof::to_snake_case(&format!("{}{proto_name}", ctx.config.type_name_prefix))
            .to_uppercase();

    // JSON Any entry — one per message with `generate_json`. Always
    // `is_wkt: false`: WKTs live in buffa-types and register themselves via
    // the hand-written `register_wkt_types` which knows which types get
    // `"value"` wrapping in Any JSON. The `any_to_json::<M>` /
    // `any_from_json::<M>` monomorphizations coerce to fn pointers in const
    // context (same pattern as enum_to_json<E> in extension_registry).
    let (json_any_const, json_any_ident) = if ctx.config.generate_json {
        let ident = format_ident!("__{}_JSON_ANY", upper);
        let tokens = crate::feature_gates::cfg_block(
            quote! {
                #[doc(hidden)]
                pub const #ident: ::buffa::type_registry::JsonAnyEntry
                    = ::buffa::type_registry::JsonAnyEntry {
                        type_url: #type_url,
                        to_json: ::buffa::type_registry::any_to_json::<#name_ident>,
                        from_json: ::buffa::type_registry::any_from_json::<#name_ident>,
                        is_wkt: false,
                    };
            },
            gates.json,
        );
        (tokens, Some(ident))
    } else {
        (quote! {}, None)
    };

    // Text Any entry — one per message with `generate_text`. Independent of
    // `generate_json`: M implements TextFormat iff `generate_text` was on,
    // and the monomorphization only typechecks then. No `Option<fn>`
    // placeholder — JSON and text entries are separate consts in
    // feature-split maps, so presence in the text map means text-capable.
    let (text_any_const, text_any_ident) = if ctx.config.generate_text {
        let ident = format_ident!("__{}_TEXT_ANY", upper);
        let tokens = crate::feature_gates::cfg_block(
            quote! {
                #[doc(hidden)]
                pub const #ident: ::buffa::type_registry::TextAnyEntry
                    = ::buffa::type_registry::TextAnyEntry {
                        type_url: #type_url,
                        text_encode: ::buffa::type_registry::any_encode_text::<#name_ident>,
                        text_merge: ::buffa::type_registry::any_merge_text::<#name_ident>,
                    };
            },
            gates.text,
        );
        (tokens, Some(ident))
    } else {
        (quote! {}, None)
    };

    let serde_struct_derive = if ctx.config.generate_json {
        let derives = if needs_custom_deserialize {
            // Only derive Serialize; Deserialize is generated separately.
            quote! { derive(::serde::Serialize) }
        } else {
            quote! { derive(::serde::Serialize, ::serde::Deserialize) }
        };
        let derive_attr = crate::feature_gates::cfg_attr(derives, gates.json);
        let default_attr = crate::feature_gates::cfg_attr(quote! { serde(default) }, gates.json);
        // Strictness on the derive path is serde's own attribute. The custom
        // impl reads the same config value instead (it has no derive to
        // attach to), so one option covers both paths.
        //
        // Invariant: `deny_unknown_fields` is never emitted on a struct with a
        // `#[serde(flatten)]` field. serde documents the combination as
        // unsupported but compiles it, so `codegen_integration.rs` asserts
        // this on emitted output. Both flattened fields (the extension-JSON
        // wrapper and each oneof) imply `needs_custom_deserialize`.
        let deny_unknown_attr = if !needs_custom_deserialize && deny_unknown_json_fields {
            crate::feature_gates::cfg_attr(quote! { serde(deny_unknown_fields) }, gates.json)
        } else {
            quote! {}
        };
        quote! {
            #derive_attr
            #default_attr
            #deny_unknown_attr
        }
    } else {
        quote! {}
    };
    let arbitrary_derive = if ctx.config.generate_arbitrary {
        quote! { #[cfg_attr(feature = "arbitrary", derive(::arbitrary::Arbitrary))] }
    } else {
        quote! {}
    };
    let custom_type_attrs =
        CodeGenContext::matching_attributes(&ctx.config.type_attributes, proto_fqn)?;
    let custom_message_attrs =
        CodeGenContext::matching_attributes(&ctx.config.message_attributes, proto_fqn)?;
    let custom_deserialize = if needs_custom_deserialize {
        crate::feature_gates::cfg_block(
            generate_custom_deserialize(
                scope,
                msg,
                &name_ident,
                &oneof_prefix,
                resolver,
                has_extension_ranges,
                &oneof_idents,
            )?,
            gates.json,
        )
    } else {
        quote! {}
    };

    // ProtoElemJson impl for use in proto_seq / proto_map containers.
    // Delegates to the derived/generated Serialize + Deserialize.
    let proto_elem_json_impl = if ctx.config.generate_json {
        crate::feature_gates::cfg_block(
            quote! {
                impl ::buffa::json_helpers::ProtoElemJson for #name_ident {
                    fn serialize_proto_json<__S: ::serde::Serializer>(
                        v: &Self,
                        s: __S,
                    ) -> ::core::result::Result<__S::Ok, __S::Error> {
                        ::serde::Serialize::serialize(v, s)
                    }
                    fn deserialize_proto_json<'de, __D: ::serde::Deserializer<'de>>(
                        d: __D,
                    ) -> ::core::result::Result<Self, __D::Error> {
                        <Self as ::serde::Deserialize>::deserialize(d)
                    }
                }
            },
            gates.json,
        )
    } else {
        quote! {}
    };

    // Check if any non-optional field has a custom default value, which
    // requires a hand-written `impl Default` instead of `#[derive(Default)]`.
    let custom_default_impl = generate_custom_default(
        ctx,
        msg,
        &name_ident,
        current_package,
        proto_fqn,
        features,
        nesting,
    )?;
    let derive_default = if custom_default_impl.is_some() {
        quote! {}
    } else {
        quote! { Default, }
    };
    let custom_default_impl = custom_default_impl.unwrap_or_default();

    // Build module items from nested messages. Each nested message contributes:
    // - Its struct + impls (top_level) go directly into our module
    // - Its nested types (owned_mod) go into a sub-module in the owned tree
    // - Its ancillary trees nest under `pub mod {nested_name}` in each tree
    // - Its registry const paths bubble up, prefixed appropriately
    let mut nested_items = TokenStream::new();
    let mut nested_oneof_tree = TokenStream::new();
    let mut nested_view_tree = TokenStream::new();
    let mut nested_lazy_view_tree = TokenStream::new();
    let mut nested_view_oneof_tree = TokenStream::new();
    // Any-entry paths are relative to THIS struct's scope (top_level).
    // Our own consts land alongside our struct; nested messages' consts land
    // in our owned_mod, which the caller wraps in `pub mod #mod_ident`, so
    // their returned paths get prefixed with `#mod_ident::`.
    // Extension-entry paths are relative to the message's MODULE scope.
    let mut reg_paths = RegistryPaths::default();
    if let Some(id) = &json_any_ident {
        reg_paths.json_any.push(quote! { #id });
    }
    if let Some(id) = &text_any_ident {
        reg_paths.text_any.push(quote! { #id });
    }
    let non_map_nested: Vec<&DescriptorProto> = msg
        .nested_type
        .iter()
        .filter(|n| {
            !n.options
                .as_option()
                .and_then(|o| o.map_entry)
                .unwrap_or(false)
        })
        .collect();
    for (nested_desc, nested_out) in non_map_nested.iter().zip(nested_msgs) {
        nested_items.extend(nested_out.owned_top);
        let nested_name = nested_desc.name.as_deref().unwrap_or("");
        let nested_mod_name = ctx.message_module_name(&format!("{proto_fqn}.{nested_name}"));
        let nested_mod = make_field_ident(&nested_mod_name);
        let nested_mod_doc = module_rename_doc(nested_name, &nested_mod_name);
        // Extension paths: nested's module-scope → our module-scope = prefix
        // with the nested message's own module ident.
        for p in nested_out.reg.json_ext {
            reg_paths.json_ext.push(quote! { #nested_mod :: #p });
        }
        for p in nested_out.reg.text_ext {
            reg_paths.text_ext.push(quote! { #nested_mod :: #p });
        }
        // Any paths: nested's struct-scope → our struct-scope = prefix with the
        // module our owned_mod is wrapped in.
        for p in nested_out.reg.json_any {
            reg_paths.json_any.push(quote! { #mod_ident :: #p });
        }
        for p in nested_out.reg.text_any {
            reg_paths.text_any.push(quote! { #mod_ident :: #p });
        }

        if !nested_out.owned_mod.is_empty() {
            let inner = nested_out.owned_mod;
            nested_items.extend(quote! {
                #nested_mod_doc
                pub mod #nested_mod {
                    #[allow(unused_imports)]
                    use super::*;
                    #inner
                }
            });
        }
        // Ancillary trees: each nested message's tree is already wrapped in
        // its own `pub mod {nested_name}`; we collect them as siblings.
        nested_oneof_tree.extend(nested_out.oneof_tree);
        nested_view_tree.extend(nested_out.view_tree);
        nested_lazy_view_tree.extend(nested_out.lazy_view_tree);
        nested_view_oneof_tree.extend(nested_out.view_oneof_tree);
    }

    // `extend` declarations nested inside this message. The consts land in
    // the message's `pub mod`, one `super::` hop from package level.
    // `proto_fqn` is the scope for JSON full_name construction.
    let (nested_extensions, nested_ext_json, nested_ext_text) =
        crate::extension::generate_extensions(
            ctx,
            &msg.extension,
            current_package,
            // Extensions declared inside this message live in its module
            // (`pub mod {msg} { pub fn register_extensions() { ... } }`),
            // so type references inside them need one additional `super::`
            // hop beyond the current message's own nesting.
            nesting + 1,
            features,
            proto_fqn,
        )?;
    for id in nested_ext_json {
        reg_paths.json_ext.push(quote! { #id });
    }
    for id in nested_ext_text {
        reg_paths.text_ext.push(quote! { #id });
    }

    // "Natural-path" re-exports of this message's ancillary types — `pub use`
    // lines pointing into the canonical `__buffa::` tree. Skipped when the
    // natural name would collide with a real nested item (or another
    // re-export); see `collect_natural_reexports`.
    let natural_reexports = collect_natural_reexports(scope, msg, &oneof_idents, &non_map_nested);

    // Owned-module items: nested enums, nested message structs + sub-modules,
    // and message-nested extensions. Oneof enums move out to `oneof_tree`.
    // Natural-path re-exports come last so that, if a message has only
    // re-exports (no nested types), the surrounding `pub mod {msg}` block is
    // still emitted.
    let owned_mod = quote! {
        #(#nested_enums)*
        #nested_items
        #nested_extensions
        #natural_reexports
    };

    // This message's view (struct + view-oneof enums), emitted with
    // `nesting` = msg-nesting; view.rs adds the +2/+3 kind-depth offsets.
    let (own_view_top, own_view_oneofs) = if ctx.config.generate_views {
        crate::view::generate_view_with_nesting(scope, msg, rust_name)?
    } else {
        (TokenStream::new(), TokenStream::new())
    };
    let (own_lazy_top, own_lazy_oneofs) = if ctx.config.generate_views && ctx.config.lazy_views {
        (
            crate::lazy_view::generate_lazy_view_with_nesting(scope, msg, rust_name)?,
            crate::lazy_view::generate_lazy_oneof_enums(scope, msg, &oneof_idents)?,
        )
    } else {
        (TokenStream::new(), TokenStream::new())
    };

    // Wrap ancillary streams in this message's `pub mod {snake_name}`.
    // View structs sit *beside* their message's module (so `Foo`'s view is
    // at `view::FooView`, `Foo.Bar`'s at `view::foo::BarView`); oneof and
    // view-oneof enums sit *inside* it (so `Foo`'s oneof `kind` is at
    // `oneof::foo::Kind`).
    let wrap = |attr: &TokenStream, body: TokenStream| -> TokenStream {
        if body.is_empty() {
            return TokenStream::new();
        }
        quote! {
            #attr
            pub mod #mod_ident {
                #[allow(unused_imports)]
                use super::*;
                #body
            }
        }
    };
    // The impls and derives beside a oneof enum name its variants. The guard
    // for a deprecated one goes on the module, because `derive(Arbitrary)` and
    // a derive the caller attaches take no lint attribute of their own. The
    // module holds generated code only. (The table codec's `OneofEnum` impl is
    // emitted beside the message, so `table_codec.rs` guards it there.)
    let oneof_mod_allow = if has_deprecated_oneof_member(ctx, msg, proto_fqn) {
        quote! { #[allow(deprecated)] }
    } else {
        TokenStream::new()
    };
    let no_attr = TokenStream::new();
    let oneof_tree = wrap(
        &oneof_mod_allow,
        quote! { #(#oneof_enums)* #nested_oneof_tree },
    );
    let view_oneof_tree = wrap(
        &oneof_mod_allow,
        quote! { #own_view_oneofs #nested_view_oneof_tree },
    );
    let view_tree = {
        let nested_wrapped = wrap(&no_attr, nested_view_tree);
        quote! { #own_view_top #nested_wrapped }
    };
    let lazy_view_tree = {
        // This module also holds the lazy views of the nested messages, so it
        // takes the guard only where it has oneof enums of this message.
        let attr = if own_lazy_oneofs.is_empty() {
            &no_attr
        } else {
            &oneof_mod_allow
        };
        let nested_wrapped = wrap(attr, quote! { #own_lazy_oneofs #nested_lazy_view_tree });
        quote! { #own_lazy_top #nested_wrapped }
    };

    // Generate a manual Debug impl that excludes internal __buffa_ fields.
    // Fields marked `[debug_redact = true]` print DEBUG_REDACT_PLACEHOLDER
    // instead of their value, mirroring protobuf's DebugString redaction.
    // Omitted when a `skip_debug` rule covers the message.
    let struct_name_str = name_ident.to_string();
    // Labels match what `#[derive(Debug)]` prints: raw-ident fields (`r#type`)
    // show as `type`, consistent with the view struct's Debug impl.
    let debug_field_names: Vec<String> = debug_fields
        .iter()
        .map(|(id, _)| id.to_string().trim_start_matches("r#").to_string())
        .collect();
    let debug_field_values: Vec<TokenStream> = debug_fields
        .iter()
        .map(|(id, redacted)| {
            if *redacted {
                quote! { &::core::format_args!(#DEBUG_REDACT_PLACEHOLDER) }
            } else {
                quote! { &self.#id }
            }
        })
        .collect();
    // Generated impls that have to visit every field would otherwise warn on
    // their own deprecated fields; see `deprecated_field_allow`.
    let deprecated_field_allow = deprecated_field_allow(ctx, msg, proto_fqn);
    let debug_impl = if ctx.skip_debug(proto_fqn) {
        quote! {}
    } else {
        quote! {
            #deprecated_field_allow
            impl ::core::fmt::Debug for #name_ident {
                fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    f.debug_struct(#struct_name_str)
                        #(.field(#debug_field_names, #debug_field_values))*
                        .finish()
                }
            }
        }
    };

    let message_doc = crate::comments::doc_attrs_resolved(ctx.comment(proto_fqn), scope);

    // Scoped #[allow(non_snake_case)] for messages whose emitted member
    // names are non-snake (verbatim camelCase protos, or the collision
    // plan's verbatim fallback under idiomatic_field_names). Empty for
    // conforming messages, so their output is unchanged. Applied to the
    // struct and to the impls that define per-field methods.
    let non_snake_attr = ctx.message_non_snake_attr(msg);
    let with_setters_impl = if ctx.config.generate_with_setters && !setter_methods.is_empty() {
        quote! {
            #non_snake_attr
            #deprecated_field_allow
            impl #name_ident {
                #setter_methods
            }
        }
    } else {
        quote! {}
    };

    let top_level = quote! {
        #message_doc
        #[derive(Clone, PartialEq, #derive_default)]
        #serde_struct_derive
        #arbitrary_derive
        #custom_type_attrs
        #custom_message_attrs
        #non_snake_attr
        pub struct #name_ident {
            #(#direct_fields)*
            #(#oneof_struct_fields)*
            #unknown_fields_field
        }

        #debug_impl

        #custom_default_impl

        impl #name_ident {
            /// Protobuf type URL for this message, the same as
            /// [`::buffa::MessageName::TYPE_URL`].
            ///
            /// Most callers want `Any::pack_message`, which packs under this URL,
            /// and `Any::unpack_message`, which matches the message's full name
            /// under any prefix (`Any` is in `buffa_types`). `Any::pack` and
            /// `Any::unpack_if` take a URL argument; `unpack_if` compares the
            /// whole URL, prefix included, so it returns `Ok(None)` for this
            /// message packed under another prefix.
            ///
            /// Format: `type.googleapis.com/<fully.qualified.TypeName>`
            pub const TYPE_URL: &'static str = #type_url;
        }

        #with_setters_impl

        #message_impl

        #text_impl

        #custom_deserialize

        #proto_elem_json_impl

        #ext_json_wrapper_def

        #json_any_const
        #text_any_const
    };

    Ok(MessageOutput {
        owned_top: top_level,
        owned_mod,
        oneof_tree,
        view_tree,
        lazy_view_tree,
        view_oneof_tree,
        reg: reg_paths,
    })
}

/// Returns the doc attribute for a nested-types module named `mod_name`, or
/// an empty stream when that is `snake_case(message_name)`, the name that
/// needs no explanation.
pub(crate) fn module_rename_doc(message_name: &str, mod_name: &str) -> TokenStream {
    let base = crate::oneof::to_snake_case(message_name);
    if mod_name == base {
        return TokenStream::new();
    }
    let summary = format!("Nested items of `{message_name}`.");
    let reason = format!(
        "The module is named `{mod_name}` because `{base}` is not available \
         in this scope: a sub-package or a generated type has that name, or \
         it is one of `self`, `super`, `crate`, `arbitrary` and `oneof`."
    );
    quote! {
        #[doc = #summary]
        #[doc = ""]
        #[doc = #reason]
    }
}

// ── Natural-path re-exports ──────────────────────────────────────────────────
//
// Ancillary types (views, oneof enums, view-oneof enums) live unconditionally
// under the canonical `__buffa::` tree so their paths can never collide with
// user proto types. As an ergonomic convenience we *also* `pub use` each one
// at the "natural" location a user would look for first — the message's
// snake_case module — but only when the natural name is unambiguous. The
// canonical path is the source of truth: generated method signatures, field
// types, and downstream codegen always use `__buffa::…`.
//
// Natural names within `pub mod {msg} { … }`:
// - nested message `Bar`'s view  → `BarView` ← `__buffa::view::<msg>::BarView`
// - oneof `kind`'s enum          → `Kind`    ← `__buffa::oneof::<msg>::Kind`
// - oneof `kind`'s view enum     → `KindView`← `__buffa::view::oneof::<msg>::Kind`
//
// A re-export is silently skipped when its natural name is already occupied
// by a real nested item (message, enum, extension const, or the snake_case
// sub-module of a nested message), or by another candidate re-export. Both
// participants in a candidate↔candidate collision are skipped — never
// "first one wins" — so the result is order-independent.

/// One candidate `pub use` re-export targeting a generated Rust module.
pub(crate) struct ReexportCandidate {
    /// Natural name at the target location (the leaf the user will write).
    pub(crate) name: String,
    /// `pub use` statement, ready to splice into the target module.
    pub(crate) tokens: TokenStream,
}

/// Build the `pub use` re-export block for a message's `pub mod {msg} { … }`.
///
/// Returns an empty stream when there are no surviving candidates (so the
/// caller's `owned_mod.is_empty()` check still works for messages with no
/// nested items and no re-exports).
fn collect_natural_reexports(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    oneof_idents: &std::collections::HashMap<usize, Ident>,
    non_map_nested: &[&DescriptorProto],
) -> TokenStream {
    use std::collections::BTreeSet;

    let MessageScope {
        ctx,
        current_package,
        proto_fqn,
        nesting,
        ..
    } = scope;

    if !ctx.config.generate_views && oneof_idents.is_empty() {
        // Nothing in the `__buffa::` tree relates to this message's module.
        return TokenStream::new();
    }

    // Names already occupied inside `pub mod {msg} { … }` by real items.
    let mut occupied: BTreeSet<String> = BTreeSet::new();
    for nested in non_map_nested {
        let name = nested.name.as_deref().unwrap_or("");
        // Both the nested struct (`Bar`, declared with the configured
        // prefix) and its sub-module (`bar`, proto-derived) reserve a
        // type-namespace slot. The sub-module name only matters when it
        // happens to be PascalCase (e.g. proto `message X` → `pub mod x`
        // is benign, but proto `message FooView` → `pub mod foo_view` is
        // also benign). We track both for safety with no real cost.
        occupied.insert(ctx.config.prefixed_type_name(name));
        occupied.insert(ctx.message_module_name(&format!("{proto_fqn}.{name}")));
    }
    for e in &msg.enum_type {
        occupied.insert(
            ctx.config
                .prefixed_type_name(e.name.as_deref().unwrap_or("")),
        );
    }
    for ext in &msg.extension {
        occupied.insert(
            crate::extension::extension_const_ident(ext.name.as_deref().unwrap_or("")).to_string(),
        );
    }

    // The `pub use` statements live one module level deeper than the struct.
    let from_nesting = nesting + 1;
    let view_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::View,
        current_package,
        proto_fqn,
        from_nesting,
    );
    let oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::Oneof,
        current_package,
        proto_fqn,
        from_nesting,
    );
    let view_oneof_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::ViewOneof,
        current_package,
        proto_fqn,
        from_nesting,
    );
    let lazy_view_prefix = ancillary_prefix(
        ctx,
        AncillaryKind::LazyView,
        current_package,
        proto_fqn,
        from_nesting,
    );

    let mut candidates: Vec<ReexportCandidate> = Vec::new();

    // `#[doc(inline)]` makes rustdoc render the full type page at the
    // natural path instead of a "Re-export of …" stub pointing back at
    // `__buffa::`. The re-exports are the documented entry point; the
    // canonical path is the spelled-out fallback.
    let inline = quote! { #[doc(inline)] };

    // Owned oneof enums: `__buffa::oneof::<msg>::Kind` → `Kind`.
    let mut oneof_pairs: Vec<(usize, &Ident)> = oneof_idents.iter().map(|(k, v)| (*k, v)).collect();
    oneof_pairs.sort_by_key(|(idx, _)| *idx);
    for (_, enum_ident) in &oneof_pairs {
        candidates.push(ReexportCandidate {
            name: enum_ident.to_string(),
            tokens: quote! { #inline pub use #oneof_prefix #enum_ident; },
        });
    }

    if ctx.config.generate_views {
        let views_gate = ctx.config.feature_gates().views;
        // Nested-message views: `__buffa::view::<msg>::BarView` → `BarView`.
        // The owned-view wrapper rides along: `BarOwnedView` → `BarOwnedView`.
        for nested in non_map_nested {
            let nested_name = nested.name.as_deref().unwrap_or("");
            let nested_rust_name = ctx.config.prefixed_type_name(nested_name);
            let nested_fqn = format!("{proto_fqn}.{nested_name}");
            let view_ident = format_ident!("{nested_rust_name}View");
            candidates.push(ReexportCandidate {
                name: view_ident.to_string(),
                tokens: crate::feature_gates::cfg_block(
                    quote! { #inline pub use #view_prefix #view_ident; },
                    views_gate,
                ),
            });
            let owned_view_ident = ctx.owned_view_ident(&nested_fqn, &nested_rust_name);
            candidates.push(ReexportCandidate {
                name: owned_view_ident.to_string(),
                tokens: crate::feature_gates::cfg_block(
                    quote! { #inline pub use #view_prefix #owned_view_ident; },
                    views_gate,
                ),
            });
            if ctx.config.lazy_views {
                let lazy_ident = format_ident!("{nested_rust_name}LazyView");
                candidates.push(ReexportCandidate {
                    name: lazy_ident.to_string(),
                    tokens: crate::feature_gates::cfg_block(
                        quote! { #inline pub use #lazy_view_prefix #lazy_ident; },
                        views_gate,
                    ),
                });
            }
        }
        // View oneof enums: `__buffa::view::oneof::<msg>::Kind` → `KindView`.
        for (_, enum_ident) in &oneof_pairs {
            let view_ident = format_ident!("{}View", enum_ident);
            candidates.push(ReexportCandidate {
                name: view_ident.to_string(),
                tokens: crate::feature_gates::cfg_block(
                    quote! { #inline pub use #view_oneof_prefix #enum_ident as #view_ident; },
                    views_gate,
                ),
            });
        }
        // Lazy view oneof enums: `__buffa::lazy_view::<msg>::Kind` → `KindLazyView`.
        // A nested message `Kind` keeps that name for its own lazy view.
        if ctx.config.lazy_views {
            for (idx, fields) in crate::lazy_view::oneof_groups(msg) {
                let Some(enum_ident) = oneof_idents.get(&idx) else {
                    continue;
                };
                if !crate::lazy_view::has_lazy_variant(scope, &fields) {
                    continue;
                }
                let lazy_ident = format_ident!("{}LazyView", enum_ident);
                if candidates.iter().any(|c| lazy_ident == c.name) {
                    continue;
                }
                candidates.push(ReexportCandidate {
                    name: lazy_ident.to_string(),
                    tokens: crate::feature_gates::cfg_block(
                        quote! { #inline pub use #lazy_view_prefix #enum_ident as #lazy_ident; },
                        views_gate,
                    ),
                });
            }
        }
    }

    emit_surviving_reexports(candidates, &occupied)
}

/// Filter `candidates` against `occupied` and against each other, emitting
/// only the unambiguous ones.
///
/// A candidate survives iff its name is absent from `occupied` and it is the
/// only candidate targeting that name. When two or more candidates collide
/// with each other, *all* of them are dropped — never "first one wins" — so
/// the result is order-independent and stable across descriptor reordering.
pub(crate) fn emit_surviving_reexports(
    candidates: Vec<ReexportCandidate>,
    occupied: &std::collections::BTreeSet<String>,
) -> TokenStream {
    use std::collections::BTreeMap;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for c in &candidates {
        *counts.entry(c.name.clone()).or_insert(0) += 1;
    }
    let mut out = TokenStream::new();
    for c in candidates {
        if occupied.contains(&c.name) || counts[&c.name] > 1 {
            continue;
        }
        out.extend(c.tokens);
    }
    out
}

/// Whether `type_attribute`, `message_attribute` or `field_attribute` puts a
/// serde attribute on the message or one of its fields.
fn has_user_serde_attribute(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    proto_fqn: &str,
) -> Result<bool, CodeGenError> {
    let config = &ctx.config;
    let mut attrs = CodeGenContext::matching_attributes(&config.type_attributes, proto_fqn)?;
    attrs.extend(CodeGenContext::matching_attributes(
        &config.message_attributes,
        proto_fqn,
    )?);
    for field in &msg.field {
        let field_fqn = format!("{proto_fqn}.{}", field.name.as_deref().unwrap_or(""));
        attrs.extend(CodeGenContext::matching_attributes(
            &config.field_attributes,
            &field_fqn,
        )?);
    }
    Ok(attrs.to_string().contains("serde"))
}

// ── Generated Deserialize ────────────────────────────────────────────────────

/// Generate the `Deserialize` impl of a message.
///
/// It reads each field straight into the message (`deserialize_in_place`), and
/// a nested message straight into its place in the parent. serde's derive
/// passes messages by value, which takes several times their size in stack at
/// each level of nesting.
///
/// Regular fields are deserialized using the same serde helpers as the
/// derive-based approach.  Oneof fields are handled inline with
/// `NullableDeserializeSeed` (null -> variant not set) and duplicate
/// detection (error on second non-null variant).
fn generate_custom_deserialize(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    name_ident: &proc_macro2::Ident,
    oneof_prefix: &TokenStream,
    resolver: &crate::imports::ImportResolver,
    has_extension_ranges: bool,
    oneof_idents: &std::collections::HashMap<usize, Ident>,
) -> Result<TokenStream, CodeGenError> {
    let MessageScope {
        ctx,
        current_package,
        proto_fqn,
        features,
        nesting,
        ..
    } = scope;
    let mut arms = Vec::new();
    for field in &msg.field {
        if !is_real_oneof_member(field) {
            arms.push(custom_deser_regular_field(scope, msg, field, resolver)?);
        }
    }
    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        arms.extend(custom_deser_oneof_group(
            ctx,
            msg,
            idx,
            oneof,
            current_package,
            proto_fqn,
            oneof_prefix,
            features,
            resolver,
            oneof_idents,
            nesting,
        )?);
    }
    let field_count = arms.len();
    let accepted_keys: Vec<&String> = arms.iter().flat_map(|(keys, _)| keys).collect();
    let match_arms = arms.iter().enumerate().map(|(i, (keys, read))| {
        let name = &keys[0];
        let i = proc_macro2::Literal::usize_unsuffixed(i);
        quote! {
            #(#keys)|* => {
                ::buffa::json_helpers::check_duplicate(&mut __seen[#i], #name)?;
                #read
            }
        }
    });

    // `"[pkg.ext]"` keys.
    // Emitted only when the message declares `extensions N to M;` AND
    // preserve_unknown_fields is on (otherwise there's nowhere to store them).
    let ext_arm = if has_extension_ranges && ctx.preserve_unknown_fields(proto_fqn) {
        let proto_fqn_lit = proto_fqn;
        // Both brackets, matching `deserialize_extension_key`'s own
        // `strip_prefix('[')?.strip_suffix(']')?`. A key like `"[oops"`
        // is not an extension key, so it must fall through to the
        // terminal arm rather than be swallowed here: under
        // `deny_unknown_json_fields` that is the difference between
        // rejecting it and silently accepting it, and in the lenient case
        // the fall-through is also cheaper — an `IgnoredAny` skip instead
        // of buffering the value.
        //
        // The value is buffered with `BufferedValue`, never with
        // `serde_json::Value`'s own `Deserialize`: see
        // `buffa::json_helpers::buffered`.
        quote! {
            __k if __k.starts_with('[') && __k.ends_with(']') => {
                let ::buffa::json_helpers::buffered::BufferedValue(__v) =
                    map.next_value()?;
                match ::buffa::extension_registry::deserialize_extension_key(
                    #proto_fqn_lit, __k, __v,
                ) {
                    ::core::option::Option::Some(::core::result::Result::Ok(__recs)) => {
                        for __rec in __recs {
                            __r.__buffa_unknown_fields.push(__rec);
                        }
                    }
                    ::core::option::Option::Some(::core::result::Result::Err(__e)) => {
                        return ::core::result::Result::Err(
                            <__A::Error as ::serde::de::Error>::custom(__e),
                        );
                    }
                    ::core::option::Option::None => {}
                }
            }
        }
    } else {
        quote! {}
    };

    // Terminal arm for keys no field, oneof variant or extension arm claimed.
    //
    // Under `deny_unknown_json_fields` this reports through serde's own
    // `unknown_field`, which is what `#[serde(deny_unknown_fields)]` calls on
    // the derive path — so a message with a oneof and one without produce the
    // same diagnostic for the same typo. `"[pkg.ext]"` keys are claimed by
    // `#ext_arm` above, so extension handling is untouched either way.
    //
    // Lenient (the default) skips the value with `IgnoredAny`, which costs no
    // allocation.
    let terminal_arm = if scope.deny_unknown_json_fields() {
        quote! {
            __unknown => {
                return ::core::result::Result::Err(
                    <__A::Error as ::serde::de::Error>::unknown_field(
                        __unknown,
                        &[#(#accepted_keys),*],
                    ),
                );
            }
        }
    } else {
        quote! { _ => { map.next_value::<::serde::de::IgnoredAny>()?; } }
    };

    // `Serialize` writes a message with a flattened field (a oneof, or the
    // extensions) as a map, so read it as one. If a user's type flattens the
    // message, this also passes every key that is left to the terminal arm, and
    // not only the listed ones.
    let deserialize = if oneof_idents.is_empty() && ext_arm.is_empty() {
        let name = name_ident.to_string();
        quote! { deserialize_struct(#name, &[#(#accepted_keys),*], __visitor) }
    } else {
        quote! { deserialize_map(__visitor) }
    };

    // The strict terminal arm returns. If it is the only arm, a loop would trip
    // `clippy::never_loop`.
    let for_each_key = if arms.is_empty() && ext_arm.is_empty() && scope.deny_unknown_json_fields()
    {
        quote! { if }
    } else {
        quote! { while }
    };

    // Assemble the impl block. The non-snake allow covers the fields that the
    // visitor names.
    let expecting_msg = format!("struct {name_ident}");
    let non_snake_attr = ctx.message_non_snake_attr(msg);
    let deprecated_field_allow = deprecated_field_allow(ctx, msg, proto_fqn);

    // An explicit json_name may legally use this spelling. Known fields must
    // retain their schema mapping rather than being mistaken for a number.
    let has_number_key = accepted_keys
        .iter()
        .any(|key| key.as_str() == "$serde_json::private::Number");
    let number_key_arm = if has_number_key {
        quote! {}
    } else {
        quote! {
            ::buffa::json_helpers::SERDE_JSON_NUMBER_KEY => {
                return ::core::result::Result::Err(
                    <__A::Error as ::serde::de::Error>::invalid_type(
                        ::serde::de::Unexpected::Other("number"), &#expecting_msg,
                    ),
                );
            }
        }
    };

    // A flattened field needs the map entry point for map-only formats.
    // An explicit number-token field also needs a typed object boundary so
    // a synthetic arbitrary-precision number cannot pass as a real field.
    let typed = has_number_key || !oneof_idents.is_empty() || !ext_arm.is_empty();
    let expectation_field = typed.then(|| quote! { , &'a ::core::cell::Cell<bool> });
    let mark_expectation = typed.then(|| quote! { self.1.set(true); });
    let deserialize_body = if typed {
        // Serde has no generic error classification API. When a typed
        // deserializer formats this visitor's expectation, it may include
        // the rejected scalar. I/O, syntax and EOF errors do not ask for
        // that expectation and must retain their original classification.
        quote! {
            let __expected = ::core::cell::Cell::new(false);
            let __visitor = __BuffaVisitor(place, &__expected);
            let __human = d.is_human_readable();
            d.#deserialize.map_err(|error| {
                if __human && __expected.get() {
                    <__D::Error as ::serde::de::Error>::invalid_type(
                        ::serde::de::Unexpected::Other("non-object"), &#expecting_msg,
                    )
                } else {
                    error
                }
            })
        }
    } else {
        quote! {
            let __visitor = __BuffaVisitor(place);
            if d.is_human_readable() { d.deserialize_any(__visitor) }
            else { d.#deserialize }
        }
    };

    Ok(quote! {
        #non_snake_attr
        #deprecated_field_allow
        impl<'de> ::serde::Deserialize<'de> for #name_ident {
            fn deserialize<__D: ::serde::Deserializer<'de>>(d: __D) -> ::core::result::Result<Self, __D::Error> {
                let mut __r = <Self as ::core::default::Default>::default();
                <Self as ::serde::Deserialize>::deserialize_in_place(d, &mut __r)?;
                Ok(__r)
            }

            fn deserialize_in_place<__D: ::serde::Deserializer<'de>>(
                d: __D,
                place: &mut Self,
            ) -> ::core::result::Result<(), __D::Error> {
                struct __BuffaVisitor<'a>(&'a mut #name_ident #expectation_field);
                impl<'de> ::serde::de::Visitor<'de> for __BuffaVisitor<'_> {
                    type Value = ();

                    fn expecting(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                        #mark_expectation
                        f.write_str(#expecting_msg)
                    }

                    ::buffa::json_helpers::reject_other_json_kinds!(
                        bool, i64, u64, i128, u128, f64, str, bytes
                    );

                    // An empty YAML value reaches `deserialize_any` as
                    // `visit_none`; `deserialize_map` read it as an empty
                    // map. JSON never sends it.
                    fn visit_none<__E: ::serde::de::Error>(self) -> ::core::result::Result<(), __E> {
                        ::core::result::Result::Ok(())
                    }

                    fn visit_enum<__A: ::serde::de::EnumAccess<'de>>(self, tagged: __A) -> ::core::result::Result<Self::Value, __A::Error> {
                        ::buffa::json_helpers::deserialize_tagged(self, tagged)
                    }

                    fn visit_map<__A: ::serde::de::MapAccess<'de>>(
                        self,
                        mut map: __A,
                    ) -> ::core::result::Result<(), __A::Error> {
                        let __r = self.0;
                        let mut __seen = [false; #field_count];

                        #for_each_key let Some(key) = map.next_key::<::buffa::json_helpers::FieldName>()? {
                            match key.as_str() {
                                #number_key_arm
                                #(#match_arms)*
                                #ext_arm
                                #terminal_arm
                            }
                        }

                        Ok(())
                    }
                }
                ::buffa::Message::clear(place);
                #deserialize_body
            }
        }
    })
}

/// Generate a `DeserializeSeed` wrapper that calls `inner` inside `deserialize`.
///
/// Produces a block expression:
/// ```ignore
/// { struct __BuffaSeed; impl DeserializeSeed for __BuffaSeed { ... } map.next_value_seed(__BuffaSeed)? }
/// ```
/// where the body of `deserialize` is `inner`, which should return
/// `Result<rust_type, __D::Error>` using `d` as the deserializer binding.
pub(crate) fn deser_seed_expr(rust_type: &TokenStream, inner: TokenStream) -> TokenStream {
    quote! {{
        struct __BuffaSeed;
        impl<'de> ::serde::de::DeserializeSeed<'de> for __BuffaSeed {
            type Value = #rust_type;
            fn deserialize<__D: ::serde::Deserializer<'de>>(self, d: __D)
                -> ::core::result::Result<#rust_type, __D::Error>
            {
                #inner
            }
        }
        map.next_value_seed(__BuffaSeed)?
    }}
}

/// The JSON keys of a field (its JSON name, then its proto name if that
/// differs), and the statements that read its value from `map` into `__r`.
type DeserArm = (Vec<String>, TokenStream);

/// One regular (non-oneof) field's arm of a generated `Deserialize` impl.
fn custom_deser_regular_field(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    resolver: &crate::imports::ImportResolver,
) -> Result<DeserArm, CodeGenError> {
    let MessageScope { ctx, features, .. } = scope;
    let field_name = field
        .name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.name"))?;
    let json_name = field.json_name.as_deref().unwrap_or(field_name);
    let field_ident = ctx.field_ident(field_name, field.number.unwrap_or(0));

    let info = classify_field(scope, msg, field, resolver)?;
    let rust_type = &info.rust_type;

    let field_features = crate::features::resolve_field(ctx, field, features);
    let field_type = crate::impl_message::effective_type(ctx, field, features);
    let is_message = matches!(field_type, Type::TYPE_MESSAGE | Type::TYPE_GROUP);
    let (with_module, null_deser) = field_deser_modules(field_type, &info, &field_features);

    let read_with = |deserialize: TokenStream| {
        quote! {
            ::buffa::__next_value_into!(map, __r.#field_ident, #rust_type, #deserialize);
        }
    };
    let read = if is_value_field(field, info.is_repeated, info.is_map) {
        // MessageField<Value> must forward null to Value::deserialize
        // rather than treating it as "field absent".
        read_with(quote! { ::buffa::json_helpers::message_field_always_present })
    } else if matches!(info.map_value_type, Some(Type::TYPE_MESSAGE))
        && match with_module {
            // A custom map reads itself, as it writes itself.
            None => {
                !info.map_key_custom_string && !matches!(info.map_repr, crate::MapRepr::Custom(_))
            }
            Some(module) => module == "::buffa::json_helpers::string_key_map",
        }
    {
        read_with(quote! { ::buffa::json_helpers::string_key_map::deserialize_messages })
    } else if let Some(module) = with_module {
        let module_path: syn::Path = syn::parse_str(module)
            .map_err(|_| CodeGenError::InvalidTypePath(module.to_string()))?;
        read_with(quote! { #module_path::deserialize })
    } else if is_message && info.is_repeated && !info.is_map && !info.is_custom_list {
        read_with(quote! { ::buffa::json_helpers::repeated_message })
    } else if null_deser.is_some() {
        // repeated / map without a specific helper -> null_as_default
        read_with(quote! { ::buffa::json_helpers::null_as_default })
    } else {
        quote! { ::buffa::json_helpers::next_value_into(&mut map, &mut __r.#field_ident)?; }
    };
    let mut keys = vec![json_name.to_string()];
    if json_name != field_name {
        keys.push(field_name.to_string());
    }
    Ok((keys, read))
}

/// One oneof group's arms of a generated `Deserialize` impl, one per variant.
/// A oneof without real (non-synthetic) fields has none.
#[allow(clippy::too_many_arguments)]
fn custom_deser_oneof_group(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    idx: usize,
    oneof: &crate::generated::descriptor::OneofDescriptorProto,
    current_package: &str,
    proto_fqn: &str,
    oneof_prefix: &TokenStream,
    features: &ResolvedFeatures,
    resolver: &crate::imports::ImportResolver,
    oneof_idents: &std::collections::HashMap<usize, Ident>,
    nesting: usize,
) -> Result<Vec<DeserArm>, CodeGenError> {
    let oneof_name = oneof
        .name
        .as_deref()
        .ok_or(CodeGenError::MissingField("oneof.name"))?;

    let enum_ident = match oneof_idents.get(&idx) {
        Some(id) => id.clone(),
        None => return Ok(Vec::new()),
    };

    let field_ident = ctx.oneof_ident(oneof_name);

    let mut arms = Vec::new();

    for field in &msg.field {
        if !is_real_oneof_member(field) || field.oneof_index != Some(idx as i32) {
            continue;
        }
        let proto_name = field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?;
        let json_name = field.json_name.as_deref().unwrap_or(proto_name);
        let variant_ident = crate::oneof::oneof_variant_ident(proto_name);
        let field_type = crate::impl_message::effective_type(ctx, field, features);
        // bytes_fields override: feeds #variant_type into the __BuffaSeed
        // return type, which pins the generic T in json_helpers::bytes::
        // deserialize to Bytes (vs the Vec<u8> default). No downstream
        // shim needed — the helper is generic over T: From<Vec<u8>>.
        let variant_string_repr = if field_type == Type::TYPE_STRING {
            crate::impl_message::field_string_repr(ctx, proto_fqn, proto_name)
        } else {
            crate::StringRepr::String
        };
        let variant_bytes_repr = if field_type == Type::TYPE_BYTES {
            crate::impl_message::field_bytes_repr(ctx, proto_fqn, proto_name)
        } else {
            crate::BytesRepr::Vec
        };
        let variant_type = if field_type == Type::TYPE_BYTES && !variant_bytes_repr.is_default() {
            variant_bytes_repr.type_path(resolver, ctx, nesting)?
        } else if field_type == Type::TYPE_STRING && !variant_string_repr.is_default() {
            variant_string_repr.type_path(resolver, ctx, nesting)?
        } else {
            scalar_or_message_type_nested(ctx, field, current_package, nesting, features, resolver)?
        };

        let qualified_enum: TokenStream = quote! { #oneof_prefix #enum_ident };
        let variant_fqn = format!(".{proto_fqn}.{oneof_name}.{proto_name}");
        let variant_pointer_repr = ctx.pointer_repr(&variant_fqn);
        let deser_input = crate::oneof::OneofVariantDeserInput {
            variant_ident: &variant_ident,
            variant_type: &variant_type,
            json_name,
            proto_name,
            field_type,
            custom_string: !variant_string_repr.is_default(),
            is_closed_enum: is_closed_enum(&crate::features::resolve_field(ctx, field, features)),
            null_forward: crate::oneof::null_is_valid_value(field),
            is_boxed: crate::oneof::variant_boxed(ctx, field_type, &variant_fqn),
            pointer_repr: &variant_pointer_repr,
            enum_ident: &qualified_enum,
            result: &quote! { __r.#field_ident },
            oneof_name,
        };
        arms.push((
            deser_input.accepted_keys(),
            crate::oneof::oneof_variant_deser(&deser_input)?,
        ));
    }

    Ok(arms)
}

/// Returns `true` for singular `google.protobuf.Value` fields.
///
/// For these fields, JSON `null` represents a valid `NullValue` rather than
/// "field absent", so deserialization must forward null to `Value::deserialize`.
fn is_value_field(
    field: &crate::generated::descriptor::FieldDescriptorProto,
    is_repeated: bool,
    is_map: bool,
) -> bool {
    field.r#type.unwrap_or_default() == Type::TYPE_MESSAGE
        && !is_repeated
        && !is_map
        && field.type_name.as_deref() == Some(".google.protobuf.Value")
}

fn is_wkt_wrapper_type(type_name: Option<&str>) -> bool {
    // Keep this list in sync with `WktKind::from_full_name` in
    // `buffa-descriptor/src/reflect/json_wkt.rs`.
    matches!(
        type_name,
        Some(
            ".google.protobuf.BoolValue"
                | ".google.protobuf.BytesValue"
                | ".google.protobuf.DoubleValue"
                | ".google.protobuf.FloatValue"
                | ".google.protobuf.Int32Value"
                | ".google.protobuf.Int64Value"
                | ".google.protobuf.StringValue"
                | ".google.protobuf.UInt32Value"
                | ".google.protobuf.UInt64Value"
        )
    )
}

/// Resolved Rust type and map-entry metadata for a single field.
#[derive(Debug)]
pub(crate) struct FieldInfo {
    pub(crate) rust_type: TokenStream,
    /// Type to use in the struct field declaration. Differs from `rust_type`
    /// only for self-referential message fields, where it uses `Self` instead
    /// of the concrete name. `rust_type` stays concrete for serde-deserialize
    /// codegen, which runs inside a local Visitor impl where `Self` binds to
    /// the wrong type.
    struct_field_type: TokenStream,
    is_repeated: bool,
    /// Whether a `repeated` field is stored in a collection that the user
    /// supplies, not in a `Vec`.
    is_custom_list: bool,
    is_map: bool,
    /// Whether the field's resolved presence is explicit: proto3 `optional`
    /// scalars and proto2 `optional` (non-required) scalars, which use
    /// `Option<T>`. Not true for message fields (which use `MessageField<T>`)
    /// or proto2 `required` fields.
    ///
    /// Also true for a `repeated` field of a file whose resolved
    /// `field_presence` is explicit (proto2, and the editions default),
    /// although its type is `Vec<T>`. `is_repeated` distinguishes the two, and
    /// `inner_opt_type` is set only for an `Option<T>` field.
    is_optional: bool,
    /// The owned Rust type used for this field when it is proto type `bytes`
    /// (singular, optional, or repeated; map values use `map_value_bytes_repr`).
    /// [`BytesRepr::Vec`] for non-bytes fields and for bytes fields with no
    /// matching `bytes_fields` rule.
    bytes_repr: crate::BytesRepr,
    /// The owned Rust representation for a `map<K, bytes>` value (`Vec` / `Bytes`
    /// / custom), resolved by `map_value_bytes_repr` (with the `map<bytes,bytes>`
    /// carve-out). [`BytesRepr::Vec`] when the field is not a `map<_, bytes>` or
    /// has no matching rule.
    map_value_bytes_repr: crate::BytesRepr,
    /// The owned Rust type used for this field when it is proto type `string`
    /// (singular, optional, or repeated). Map keys and values resolve theirs
    /// through `map_string_repr`.
    /// [`StringRepr::String`] for non-string fields and for string fields with
    /// no matching `string_fields` rule.
    string_repr: crate::StringRepr,
    /// The owned Rust map collection for a `map` field (`HashMap` / `BTreeMap` /
    /// custom), resolved by `map_repr`. [`MapRepr::HashMap`](crate::MapRepr::HashMap)
    /// when the field is not a map or has no matching rule.
    map_repr: crate::MapRepr,
    /// Proto2 `required` (or editions `LEGACY_REQUIRED`). Required fields
    /// must always appear in JSON output regardless of value, matching the
    /// binary encoder's always-encode semantics.
    is_required: bool,
    map_key_type: Option<Type>,
    map_value_type: Option<Type>,
    /// Whether this field's message type is one of the well-known scalar
    /// wrappers. Wrapper values have scalar JSON representations, so their
    /// repeated fields need the ProtoElemJson container path to reject null
    /// elements.
    is_wkt_wrapper: bool,
    /// Whether a map's message value is a well-known scalar wrapper.
    map_value_is_wkt_wrapper: bool,
    /// Closedness of the **value enum** when `map_value_type == TYPE_ENUM`.
    /// Resolved from the map entry's value-field descriptor (which is
    /// TYPE_ENUM, so `resolve_field` correctly overlays the referenced
    /// enum's `enum_type`). Cannot be derived from the map field's own
    /// features — that field is TYPE_MESSAGE so the overlay doesn't fire.
    /// See `map_serde_module`.
    map_value_enum_closed: Option<bool>,
    /// Whether the field's enum type, or a map's value enum type, is
    /// `google.protobuf.NullValue`, whose JSON form is `null`.
    is_null_value: bool,
    /// `true` when the map **key** is proto `string` *and* a custom
    /// `string_type` representation is configured for the field. The JSON
    /// `proto_map` module stringifies keys via `Display` / `FromStr`, which a
    /// `ProtoString` newtype need not implement, so such a key routes through
    /// `proto_str_key_map` (serde-based key handling) instead. See
    /// `map_serde_module`.
    map_key_custom_string: bool,
    /// `true` when the map **value** is proto `string` *and* a custom
    /// `string_type` representation is configured for the field.
    map_value_custom_string: bool,
    /// The bare inner type `T` when `is_optional = true` (`rust_type` is `Option<T>`).
    /// `None` for all non-optional fields.
    inner_opt_type: Option<TokenStream>,
}

/// Resolve the Rust type and map-entry metadata for a single field.
///
/// Shared by `generate_field` (struct declaration) and the custom
/// deserialize codegen to avoid duplicating the type-resolution
/// if/else chain.
pub(crate) fn classify_field(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    resolver: &crate::imports::ImportResolver,
) -> Result<FieldInfo, CodeGenError> {
    let MessageScope {
        ctx,
        current_package,
        proto_fqn,
        features,
        nesting,
    } = scope;
    let label = field.label.unwrap_or_default();
    let field_type = crate::impl_message::effective_type(ctx, field, features);
    let is_repeated = label == Label::LABEL_REPEATED;
    let map_entry = if is_repeated {
        find_map_entry(msg, field)
    } else {
        None
    };
    let is_map = map_entry.is_some();
    let is_optional = is_explicit_presence_scalar(field, field_type, features);
    let is_required = crate::impl_message::is_required_field(field, features);

    // Resolve the configurable owned representation for this `bytes` field.
    let field_name = field.name.as_deref().unwrap_or("");
    let field_fqn = format!(".{}.{}", proto_fqn, field_name);
    let bytes_repr = if field_type == Type::TYPE_BYTES {
        ctx.bytes_repr(&field_fqn)
    } else {
        crate::BytesRepr::Vec
    };

    // For `map<K, bytes>`, the outer field type is MESSAGE (synthetic entry),
    // so `bytes_repr` is `Vec`; the value representation is decided by the shared
    // `map_value_bytes_repr` (also used by the binary/text decoders and the
    // view→owned conversion, so all sites stay in agreement). The bytes-key
    // carve-out is documented there.
    let map_value_bytes_repr = map_entry.map_or(crate::BytesRepr::Vec, |e| {
        crate::impl_message::map_value_bytes_repr(
            ctx,
            map_entry_key_type(ctx, e, features),
            map_entry_value_type(ctx, e, features),
            proto_fqn,
            field_name,
        )
    });

    // Lazy: the import-collection pass records every requested path, so
    // computing these eagerly for non-bytes/non-string fields would record
    // `Vec`/`String` requests with no use site — and the emitted `use`
    // block would trip `unused_imports` in the consumer crate.
    let bytes_type = || bytes_repr.type_path(resolver, ctx, nesting);

    // Configurable owned representation for `string` fields (default `String`).
    // The same `string_type` rule (keyed on the field path) also covers a map's
    // `string` key/value slots — see `map_string_repr` below. (The bytes path
    // propagates `bytes_fields` to map values via `map_value_bytes_repr`.)
    let string_repr = if field_type == Type::TYPE_STRING {
        ctx.string_repr(&field_fqn)
    } else {
        crate::StringRepr::String
    };
    let string_type = || string_repr.type_path(resolver, ctx, nesting);

    // String representation for a map field's `string` slots (key and/or value).
    // The outer map field's `field_type` is MESSAGE (synthetic entry), so the
    // `string_repr` above is `String`; this looks the rule up on the same field
    // path. It is a no-op for any non-`string` slot inside `map_rust_type_from_entry`.
    let map_string_repr = if is_map {
        ctx.string_repr(&field_fqn)
    } else {
        crate::StringRepr::String
    };

    // Configurable owned map collection for `map` fields (default `HashMap`).
    let map_repr = if is_map {
        ctx.map_repr(&field_fqn)
    } else {
        crate::MapRepr::HashMap
    };

    // Configurable owned pointer for singular message fields (default `Box`).
    // `Inline` is recursion-aware: a recursive field is silently demoted to
    // `Box` under a prefix/blanket rule, but an *exact-path* `Inline` rule
    // naming a recursive field is a hard error — the user asked for something
    // impossible. Mirrors the `unbox_oneof_in` exact-path check in `oneof.rs`.
    let pointer_repr = ctx.pointer_repr(&field_fqn);
    if pointer_repr != crate::PointerRepr::Inline
        && ctx
            .config
            .pointer_fields
            .iter()
            .rev()
            .find(|(prefix, _)| crate::context::matches_proto_prefix(prefix, &field_fqn))
            .is_some_and(|(p, r)| *p == field_fqn && *r == crate::PointerRepr::Inline)
    {
        return Err(CodeGenError::Other(format!(
            "message field `{field_fqn}` is recursive and cannot be stored \
             inline: it would make the generated struct unsized. Remove the \
             exact `box_type_in(PointerRepr::Inline, &[\"{field_fqn}\"])` rule \
             — the default keeps recursive fields boxed automatically."
        )));
    }

    // Configurable owned collection for `repeated` (non-map) fields (default
    // `Vec<T>`). Map fields keep their configured map collection.
    let repeated_repr = if is_repeated && !is_map {
        ctx.repeated_repr(&field_fqn)
    } else {
        crate::RepeatedRepr::Vec
    };

    let mut inner_opt_type: Option<TokenStream> = None;
    let rust_type = if let Some(entry) = map_entry {
        map_rust_type_from_entry(
            scope,
            entry,
            &map_value_bytes_repr,
            &map_string_repr,
            &map_repr,
            resolver,
        )?
    } else if is_repeated {
        let elem = if field_type == Type::TYPE_BYTES {
            bytes_type()?
        } else if field_type == Type::TYPE_STRING {
            string_type()?
        } else {
            scalar_or_message_type_nested(ctx, field, current_package, nesting, features, resolver)?
        };
        repeated_repr.type_path(&elem, resolver, ctx, nesting)?
    } else if field_type == Type::TYPE_MESSAGE || field_type == Type::TYPE_GROUP {
        let inner = resolve_message_type(scope, field)?;
        let mf = resolver.message_field_at(ctx, nesting);
        pointer_repr.type_path(&mf, &inner)?
    } else if is_optional {
        let inner = if field_type == Type::TYPE_ENUM {
            resolve_enum_type(scope, field, resolver)?
        } else if field_type == Type::TYPE_BYTES {
            bytes_type()?
        } else if field_type == Type::TYPE_STRING {
            string_type()?
        } else {
            scalar_rust_type(field_type, resolver, ctx, nesting)?
        };
        inner_opt_type = Some(inner.clone());
        {
            let opt = resolver.option_at(ctx, nesting);
            quote! { #opt<#inner> }
        }
    } else if field_type == Type::TYPE_ENUM {
        resolve_enum_type(scope, field, resolver)?
    } else if field_type == Type::TYPE_BYTES {
        bytes_type()?
    } else if field_type == Type::TYPE_STRING {
        string_type()?
    } else {
        scalar_rust_type(field_type, resolver, ctx, nesting)?
    };

    // Self-referential struct fields (e.g. DescriptorProto.nested_type) can
    // use `Self` in the struct declaration. Only message-typed, non-map
    // fields qualify. `rust_type` stays concrete for the serde-deserialize
    // path — that codegen runs inside `impl Visitor for __BuffaVisitor` where `Self`
    // means `__BuffaVisitor`, not the message.
    let self_fqn = format!(".{proto_fqn}");
    let is_self_ref = field.type_name.as_deref() == Some(self_fqn.as_str()) && !is_map;
    let struct_field_type = if is_self_ref {
        if is_repeated {
            repeated_repr.type_path(&quote! { Self }, resolver, ctx, nesting)?
        } else {
            let mf = resolver.message_field_at(ctx, nesting);
            pointer_repr.type_path(&mf, &quote! { Self })?
        }
    } else {
        rust_type.clone()
    };

    let map_key_type = map_entry.and_then(|e| map_entry_key_type(ctx, e, features));
    let map_value_type = map_entry.and_then(|e| map_entry_value_type(ctx, e, features));
    let map_value_type_name = map_entry
        .and_then(|e| e.field.iter().find(|f| f.number == Some(2)))
        .and_then(|f| f.type_name.as_deref());
    let is_wkt_wrapper = is_wkt_wrapper_type(field.type_name.as_deref());
    let map_value_is_wkt_wrapper =
        map_value_type == Some(Type::TYPE_MESSAGE) && is_wkt_wrapper_type(map_value_type_name);

    // For enum-valued maps, resolve closedness via the MapEntry's value
    // field descriptor (TYPE_ENUM — resolve_field overlays the referenced
    // enum's enum_type). Matches what map_rust_type_from_entry →
    // resolve_enum_type does for the Rust type, so serde module selection
    // and Rust type agree even when a per-enum CLOSED override differs
    // from the file-level default (editions only).
    let map_value_enum_closed = if map_value_type == Some(Type::TYPE_ENUM) {
        map_entry
            .and_then(|e| e.field.iter().find(|f| f.number == Some(2)))
            .map(|val_fd| {
                let val_features = crate::features::resolve_field(ctx, val_fd, features);
                is_closed_enum(&val_features)
            })
    } else {
        None
    };
    let is_null_value = if is_map {
        map_value_type_name == Some(".google.protobuf.NullValue")
    } else {
        crate::oneof::is_null_value_field(field)
    };

    let map_string_is_custom = !map_string_repr.is_default();
    let map_key_custom_string = map_key_type == Some(Type::TYPE_STRING) && map_string_is_custom;
    let map_value_custom_string = map_value_type == Some(Type::TYPE_STRING) && map_string_is_custom;

    Ok(FieldInfo {
        rust_type,
        struct_field_type,
        is_repeated,
        is_custom_list: !repeated_repr.is_default(),
        is_map,
        is_optional,
        is_required,
        bytes_repr,
        map_value_bytes_repr,
        string_repr,
        map_repr,
        map_key_type,
        map_value_type,
        is_wkt_wrapper,
        map_value_is_wkt_wrapper,
        map_value_enum_closed,
        is_null_value,
        map_key_custom_string,
        map_value_custom_string,
        inner_opt_type,
    })
}

/// The `::buffa::__private` function that builds this field in the generated
/// `Arbitrary` impl, or `None` when the field type's own impl builds it.
///
/// A custom `string` type or a non-default `bytes` type gets a builder that
/// makes the canonical `String` / `Vec<u8>` and converts it through `From`, so
/// the substituted type needs no `Arbitrary` impl. In a `map` field each slot
/// (key, value) converts or not independently, and the builder is named for
/// the slots that convert.
fn arbitrary_builder(info: &FieldInfo) -> Option<&'static str> {
    /// What a `map` value converts from.
    enum Value {
        Native,
        String,
        Bytes,
    }

    if info.is_map {
        // A value is `string` or `bytes`, never both, so the order is free.
        let value = if info.map_value_custom_string {
            Value::String
        } else if !info.map_value_bytes_repr.is_default() {
            Value::Bytes
        } else {
            Value::Native
        };
        return match (info.map_key_custom_string, value) {
            (false, Value::Native) => None,
            (true, Value::Native) => Some("arbitrary_proto_string_map_key"),
            (false, Value::String) => Some("arbitrary_proto_string_map_value"),
            (true, Value::String) => Some("arbitrary_proto_string_map"),
            (false, Value::Bytes) => Some("arbitrary_proto_bytes_map"),
            (true, Value::Bytes) => Some("arbitrary_proto_string_bytes_map"),
        };
    }

    let [singular, optional, repeated] = if !info.bytes_repr.is_default() {
        [
            "arbitrary_proto_bytes",
            "arbitrary_proto_bytes_opt",
            "arbitrary_proto_bytes_vec",
        ]
    } else if !info.string_repr.is_default() {
        [
            "arbitrary_proto_string",
            "arbitrary_proto_string_opt",
            "arbitrary_proto_string_vec",
        ]
    } else {
        return None;
    };
    // `is_repeated` first: see `FieldInfo::is_optional`.
    Some(if info.is_repeated {
        repeated
    } else if info.is_optional {
        optional
    } else {
        singular
    })
}

/// Setter method info for a single explicit-presence field.
struct SetterInfo {
    ident: Ident,
    param_type: TokenStream,
    /// `true`  → emit `Some(value.into())` and take `impl Into<T>`.
    ///   Set for `string` (accepts `&str`), `bytes` (accepts `b"..."`
    ///   array literals via `From<&[u8; N]> for Vec<u8>`, or `Vec<u8>`
    ///   for `bytes_fields`-tagged `bytes::Bytes`), and `enum`
    ///   (accepts the bare variant via `From<E> for EnumValue<E>`).
    /// `false` → emit `Some(value)` and take `T` directly.
    ///   Set for numeric scalars and `bool` — `impl Into<i32>` would
    ///   make integer literals ambiguous (`30` could be `i8`/`i16`/...);
    ///   the bare type lets inference settle them.
    use_into: bool,
}

/// Generate a single field declaration.
///
/// Returns `None` for fields that belong to a real oneof — those are
/// represented by the `Option<OneofEnum>` field added by `generate_message`.
/// Result of generating a single struct field: the field declaration tokens
/// and the field identifier (for use in the manual `Debug` impl).
struct GeneratedField {
    tokens: TokenStream,
    ident: Ident,
    setter: Option<SetterInfo>,
    /// Field carries `[debug_redact = true]`; the generated `Debug` impl
    /// prints [`DEBUG_REDACT_PLACEHOLDER`] instead of the value.
    debug_redact: bool,
    /// Field ends up deprecated — from `[deprecated = true]` or from a
    /// caller-supplied `#[deprecated]` via `field_attribute`. Its declaration
    /// and its `with_*` setter carry `#[deprecated]`, and the message's
    /// field-visiting impls carry `#[allow(deprecated)]`.
    deprecated: bool,
}

fn generate_field(
    scope: MessageScope<'_>,
    msg: &DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    resolver: &crate::imports::ImportResolver,
) -> Result<Option<GeneratedField>, CodeGenError> {
    let MessageScope {
        ctx,
        proto_fqn,
        features,
        ..
    } = scope;
    let field_name = field
        .name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.name"))?;
    let field_number = field.number.unwrap_or(0);

    // Real oneof fields are excluded from the struct body.
    if is_real_oneof_member(field) {
        return Ok(None);
    }

    let info = classify_field(scope, msg, field, resolver)?;
    let rust_name = ctx.field_ident(field_name, field_number);

    let field_fqn = format!("{}.{}", proto_fqn, field_name);
    let tag_line = format!("Field {field_number}: `{field_name}`");
    let doc =
        crate::comments::doc_attrs_with_tag_resolved(ctx.comment(&field_fqn), &tag_line, scope);
    let serde_attr = if ctx.config.generate_json {
        serde_field_attr(ctx, field, field_name, &info, features)
    } else {
        quote! {}
    };
    let custom_field_attrs =
        CodeGenContext::matching_attributes(&ctx.config.field_attributes, &field_fqn)?;
    // Deprecation reaches a generated field from two sources: the
    // `[deprecated = true]` option, and a caller-supplied `#[deprecated]` from
    // `field_attribute` (the documented workaround for the option having been
    // dropped). rustc permits only one `deprecated` attribute per item, so when
    // both apply the caller's — which can carry a note naming the replacement —
    // wins. Either source marks the field and its `with_*` setter, and either
    // one makes the generated items that visit this message's fields need a
    // guard, so neither the field nor the setter can be reached quietly.
    let option_deprecated = is_deprecated(ctx, field);
    let caller_deprecated = caller_deprecated_attr(ctx, &field_fqn);
    let deprecated_attr =
        (option_deprecated && !caller_deprecated).then(|| quote! { #[deprecated] });
    let arbitrary_field_attr = ctx
        .config
        .generate_arbitrary
        .then(|| arbitrary_builder(&info))
        .flatten()
        .map(|builder| {
            let builder = format_ident!("{builder}");
            quote! {
                #[cfg_attr(feature = "arbitrary", arbitrary(with = ::buffa::__private::#builder))]
            }
        });
    let rust_type = &info.struct_field_type;
    // Collision-plan surfacing: a doc note on adjusted names (parity with
    // the enum-alias doc note). Empty in the common (non-collision) case
    // and always empty with the flag off. Non-snake fallback names are
    // covered by the struct-level `message_non_snake_attr`.
    let rename_note = match ctx.field_rename_note(field_name, field_number) {
        Some(note) => quote! { #[doc = ""] #[doc = #note] },
        None => quote! {},
    };
    let tokens = quote! {
        #doc
        #rename_note
        #deprecated_attr
        #serde_attr
        #arbitrary_field_attr
        #custom_field_attrs
        pub #rust_name: #rust_type,
    };

    // Use inner_opt_type as the gate: it is set only when classify_field
    // actually took the is_optional branch (i.e. the struct field is Option<T>).
    // is_optional alone is not sufficient — proto2 repeated fields can have
    // is_optional=true (explicit-presence default) while is_repeated=true.
    let setter = if let Some(inner) = &info.inner_opt_type {
        let field_type = crate::impl_message::effective_type(ctx, field, features);
        let setter_ident = format_ident!("with_{}", ctx.field_rust_name(field_name, field_number));
        // impl Into<T> where a common conversion exists:
        //   String: &str. Vec<u8>: &[u8; N] (From<&[T; N]> stable since Rust 1.74).
        //   bytes::Bytes: Vec<u8>. EnumValue<E>: E (From<E> impl on EnumValue).
        let (param_type, use_into) = match field_type {
            Type::TYPE_STRING | Type::TYPE_BYTES | Type::TYPE_ENUM => {
                (quote! { impl ::core::convert::Into<#inner> }, true)
            }
            _ => (quote! { #inner }, false),
        };
        Some(SetterInfo {
            ident: setter_ident,
            param_type,
            use_into,
        })
    } else {
        None
    };

    Ok(Some(GeneratedField {
        tokens,
        ident: rust_name,
        setter,
        debug_redact: is_hidden_in_debug(scope, field),
        deprecated: option_deprecated || caller_deprecated,
    }))
}

pub(crate) fn is_map_field(
    msg: &DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> bool {
    field.r#type.unwrap_or_default() == Type::TYPE_MESSAGE && find_map_entry(msg, field).is_some()
}

/// Marker emitted by generated `Debug` impls in place of values whose field is
/// annotated `[debug_redact = true]`. Interpolated into `format_args!` as the
/// format string, so it must not contain `{` or `}`.
pub(crate) const DEBUG_REDACT_PLACEHOLDER: &str = "[REDACTED]";

/// True when generated `Debug` output must hide this field of `scope`'s
/// message. That includes the payload of an `Any`, which can hold
/// `debug_redact` fields in encoded form.
pub(crate) fn is_hidden_in_debug(
    scope: MessageScope<'_>,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> bool {
    is_debug_redacted(field)
        || (scope.proto_fqn == "google.protobuf.Any" && field.number == Some(2))
}

/// True when the field carries `[debug_redact = true]`, i.e. its value must
/// not appear in generated `Debug` output.
pub(crate) fn is_debug_redacted(
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> bool {
    field
        .options
        .as_option()
        .and_then(|o| o.debug_redact)
        .unwrap_or(false)
}

/// True when the owned struct's field for `field` ends up `#[deprecated]`: from
/// `[deprecated = true]`, or from a `#[deprecated]` that the caller attaches
/// with `field_attribute`. `field_fqn` is `<message FQN>.<field name>`.
///
/// `field` is a struct field of the message. For a member of a real oneof, which
/// is a variant of the oneof enum, use [`oneof_member_is_deprecated`].
///
/// Every other generated way to reach the field carries a bare `#[deprecated]`
/// when this holds: the `with_*` setter, the field on the view structs, the
/// `OwnedView` accessor and the view's `has_*` method.
pub(crate) fn field_is_deprecated(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    field_fqn: &str,
) -> bool {
    is_deprecated(ctx, field) || caller_deprecated_attr(ctx, field_fqn)
}

/// [`field_is_deprecated`] for a member of the real oneof `oneof_name`: true when
/// its variant of the owned oneof enum ends up `#[deprecated]`. The variant
/// takes its `field_attribute` under `<message FQN>.<oneof name>.<field name>`.
///
/// The variant of the view oneof enum, and of the lazy view's own enum where it
/// has one, carries a bare `#[deprecated]` when this holds.
pub(crate) fn oneof_member_is_deprecated(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    proto_fqn: &str,
    oneof_name: &str,
) -> bool {
    let name = field.name.as_deref().unwrap_or_default();
    field_is_deprecated(ctx, field, &format!("{proto_fqn}.{oneof_name}.{name}"))
}

/// The name of the real oneof that `field` is a member of, if it is one.
fn real_oneof_name<'a>(
    msg: &'a DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> Option<&'a str> {
    if !crate::impl_message::is_real_oneof_member(field) {
        return None;
    }
    let idx = usize::try_from(field.oneof_index?).ok()?;
    msg.oneof_decl.get(idx)?.name.as_deref()
}

/// Whether a oneof enum of `msg` has a variant that ends up `#[deprecated]`.
fn has_deprecated_oneof_member(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    proto_fqn: &str,
) -> bool {
    msg.field.iter().any(|f| {
        real_oneof_name(msg, f)
            .is_some_and(|oneof| oneof_member_is_deprecated(ctx, f, proto_fqn, oneof))
    })
}

/// True when the field carries `[deprecated = true]` and
/// [`CodeGenConfig::deprecated_markers`](crate::CodeGenConfig::deprecated_markers)
/// is on.
pub(crate) fn is_deprecated(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> bool {
    ctx.config.deprecated_markers
        && field
            .options
            .as_option()
            .and_then(|o| o.deprecated)
            .unwrap_or(false)
}

/// True when a caller-supplied `field_attribute` that matches `fqn` already
/// carries a `#[deprecated]` marker.
///
/// rustc rejects an item with two `deprecated` attributes, so the option-
/// derived marker has to yield to a hand-restored one rather than stack on top
/// of it. Unparseable attribute strings are ignored here — they are reported
/// by [`CodeGenContext::matching_attributes`] on the way to the same field.
pub(crate) fn caller_deprecated_attr(ctx: &CodeGenContext, fqn: &str) -> bool {
    rules_deprecate(&ctx.config.field_attributes, fqn)
}

/// True when one of the caller's `(path, attribute)` rules matches `fqn` and
/// carries a `#[deprecated]` marker.
fn rules_deprecate(rules: &[(String, String)], fqn: &str) -> bool {
    if rules.is_empty() {
        return false;
    }
    let fqn_dotted = format!(".{fqn}");
    rules.iter().any(|(prefix, attr)| {
        crate::context::matches_proto_prefix(prefix, &fqn_dotted) && is_deprecated_attr_str(attr)
    })
}

/// True when an attribute string contains a built-in `#[deprecated]` — at any
/// position, since `matching_attributes` accepts a stream of attributes such as
/// `#[serde(skip)] #[deprecated(note = "x")]`, and in any `cfg_attr` arm, since
/// `#[cfg_attr(feature = "x", deprecated)]` expands to the same attribute.
///
/// Matched by token shape rather than substring; see [`names_deprecated`].
pub(crate) fn is_deprecated_attr_str(attr: &str) -> bool {
    let Ok(tokens) = syn::parse_str::<proc_macro2::TokenStream>(attr) else {
        return false;
    };
    let mut iter = tokens.into_iter().peekable();
    while let Some(tree) = iter.next() {
        let proc_macro2::TokenTree::Punct(punct) = tree else {
            continue;
        };
        if punct.as_char() != '#' {
            continue;
        }
        // `#![…]` is an inner attribute: a `!` sits between the `#` and the
        // group. Skip that pair and keep scanning — the caller's string is a
        // stream, and stopping here would miss a later `#[deprecated]`.
        if matches!(iter.peek(), Some(proc_macro2::TokenTree::Punct(bang)) if bang.as_char() == '!')
        {
            let _ = iter.next();
        }
        let Some(proc_macro2::TokenTree::Group(group)) = iter.next() else {
            continue;
        };
        if group.delimiter() == proc_macro2::Delimiter::Bracket
            && names_deprecated(group.stream().into_iter())
        {
            return true;
        }
    }
    false
}

/// Whether an attribute body is the built-in `deprecated` attribute, or a
/// `cfg_attr` that expands to it in one of its arms.
///
/// Only `cfg_attr` is looked into, and its first argument, the predicate, is
/// skipped. A tool attribute's own `deprecated` argument is that tool's
/// business: `#[schema(deprecated)]` does not deprecate the Rust field.
/// `#[deprecated_alias]` is a different ident, and `#[some_tool::deprecated]`
/// starts with `some_tool`.
fn names_deprecated(iter: impl Iterator<Item = proc_macro2::TokenTree>) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    let body: Vec<TokenTree> = iter.collect();
    let mut it = body.iter();
    let Some(TokenTree::Ident(id)) = it.next() else {
        return false;
    };
    if id == "deprecated" {
        return !matches!(it.next(), Some(TokenTree::Punct(p)) if p.as_char() == ':');
    }
    if id != "cfg_attr" {
        return false;
    }
    let Some(TokenTree::Group(args)) = it.next() else {
        return false;
    };
    if args.delimiter() != Delimiter::Parenthesis {
        return false;
    }
    let args: Vec<TokenTree> = args.stream().into_iter().collect();
    args.split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
        .skip(1)
        .any(|attr| names_deprecated(attr.iter().cloned()))
}

/// True when generating code for `field` emits a reference to a *deprecated*
/// enum variant, which warns exactly like a field read does.
///
/// This is the `[default = DEPRECATED_VALUE]` case: `defaults.rs` spells the
/// default out as `Enum::DEPRECATED_VALUE` inside the containing message's
/// `Default` impl and `merge_field` arm, so a message can need the guard
/// without owning a single deprecated field.
pub(crate) fn default_names_deprecated_value(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> bool {
    if field.r#type.unwrap_or_default() != Type::TYPE_ENUM {
        return false;
    }
    // protoc rejects `default` on repeated and map fields, so only a singular
    // field can spell a variant out. An explicit-presence (`optional`) field is
    // `Option<T>` in the generated struct and its default never appears as an
    // expression, which makes the guard slightly wider than strictly needed for
    // that shape — cheaper than threading per-field features through every
    // call site, and it can only silence a lint inside code that visits fields.
    if field.label.unwrap_or_default() == Label::LABEL_REPEATED {
        return false;
    }
    match (field.type_name.as_deref(), field.default_value.as_deref()) {
        (Some(type_name), Some(default)) => ctx.enum_value_is_deprecated(type_name, default),
        _ => false,
    }
}

/// Whether generated code for `msg` touches anything marked deprecated: one of
/// its own fields or oneof members (from the option or from a caller's
/// `field_attribute`), a struct field holding a oneof (from a caller's
/// `oneof_struct_field_attribute`), or an enum variant named by a field's
/// `[default = …]`.
fn references_deprecated(ctx: &CodeGenContext, msg: &DescriptorProto, proto_fqn: &str) -> bool {
    let oneof_rules = &ctx.config.oneof_struct_field_attributes;
    msg.field.iter().any(|f| {
        if crate::impl_message::is_real_oneof_member(f) {
            // The member is a variant; the struct field is its oneof's.
            return real_oneof_name(msg, f).is_some_and(|oneof| {
                oneof_member_is_deprecated(ctx, f, proto_fqn, oneof)
                    || rules_deprecate(oneof_rules, &format!("{proto_fqn}.{oneof}"))
            });
        }
        let field_fqn = format!("{proto_fqn}.{}", f.name.as_deref().unwrap_or_default());
        field_is_deprecated(ctx, f, &field_fqn) || default_names_deprecated_value(ctx, f)
    })
}

/// `#[allow(deprecated)]` for the generated items of `msg` that must visit its
/// own deprecated members, on the owned message and on its views: the codec
/// impls, the manual `Debug` and `Default` impls, the `with_*` setters, the
/// JSON and reflection impls, the view and lazy-view conversions, and a table
/// message's static.
///
/// Those visits are structural (an encoder has to touch every field), so
/// without the guard a single `[deprecated = true]` field makes the generated
/// module itself warn. Empty unless `msg` needs it, so unaffected messages
/// keep byte-identical output.
///
/// Inside these impls the lint is quiet for every item, so a *foreign*
/// deprecated item reached through a `string_type`/`extern_path` remap or a
/// custom default expression is not reported from generated code. Narrowing
/// the guard to per-field statements would touch every statement builder in
/// `impl_message.rs`.
///
/// The impls and derives on a oneof enum sit in the oneof's module, which has a
/// guard of its own (see [`has_deprecated_oneof_member`]). The exception is the
/// table codec's `OneofEnum` impl, which `table_codec.rs` guards.
pub(crate) fn deprecated_field_allow(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    proto_fqn: &str,
) -> TokenStream {
    if references_deprecated(ctx, msg, proto_fqn) {
        quote! { #[allow(deprecated)] }
    } else {
        TokenStream::new()
    }
}

/// Find the synthetic map-entry nested message for a map field.
///
/// Returns `None` if the field is not a map field (no matching nested type
/// with `map_entry = true`).  Used by all map-related helpers to avoid
/// duplicating the lookup predicate.
///
/// The entry is the nested `map_entry` message that `type_name` names as
/// `<this message>.<entry>`. A repeated field whose type is an unrelated
/// message with the same short name as a local entry (`Other.ItemsEntry`
/// next to a map field `items`) is a list, not a map.
///
/// The parent is compared by `msg`'s short name, because the callers do not
/// have its fully-qualified name. A regular message named like a local entry
/// is taken for the entry when it is declared in another message, or in a
/// package, whose last name segment is this message's short name.
pub(crate) fn find_map_entry<'a>(
    msg: &'a DescriptorProto,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> Option<&'a DescriptorProto> {
    let type_name = field.type_name.as_deref()?;
    let msg_name = msg.name.as_deref()?;
    msg.nested_type.iter().find(|nested| {
        nested
            .options
            .as_option()
            .and_then(|o| o.map_entry)
            .unwrap_or(false)
            && nested.name.as_deref().is_some_and(|entry_name| {
                type_name
                    .strip_suffix(entry_name)
                    .and_then(|rest| rest.strip_suffix('.'))
                    .and_then(|parent| parent.strip_suffix(msg_name))
                    .is_some_and(|scope| scope.is_empty() || scope.ends_with('.'))
            })
    })
}

/// Return the effective proto `Type` of a map entry's key field.
pub(crate) fn map_entry_key_type(
    ctx: &CodeGenContext,
    entry: &DescriptorProto,
    features: &ResolvedFeatures,
) -> Option<Type> {
    let key_field = entry.field.iter().find(|f| f.number == Some(1))?;
    Some(crate::impl_message::effective_type_in_map_entry(
        ctx, key_field, features,
    ))
}

/// Return the effective proto `Type` of a map entry's value field.
pub(crate) fn map_entry_value_type(
    ctx: &CodeGenContext,
    entry: &DescriptorProto,
    features: &ResolvedFeatures,
) -> Option<Type> {
    let value_field = entry.field.iter().find(|f| f.number == Some(2))?;
    Some(crate::impl_message::effective_type_in_map_entry(
        ctx,
        value_field,
        features,
    ))
}

/// Build the `HashMap<K, V>` Rust type from an already-resolved map entry descriptor.
///
/// `value_use_bytes` overrides the default `Vec<u8>` for a `bytes`-valued
/// map when the outer map field matches `bytes_fields`. Computed by the
/// caller (`classify_field`) so map and non-map paths share the same check.
fn map_rust_type_from_entry(
    scope: MessageScope<'_>,
    entry: &DescriptorProto,
    value_bytes_repr: &crate::BytesRepr,
    string_repr: &crate::StringRepr,
    map_repr: &crate::MapRepr,
    resolver: &crate::imports::ImportResolver,
) -> Result<TokenStream, CodeGenError> {
    let MessageScope {
        ctx,
        current_package,
        features,
        nesting,
        ..
    } = scope;
    let key_field = entry
        .field
        .iter()
        .find(|f| f.number == Some(1))
        .ok_or(CodeGenError::MissingField("map_entry.key"))?;
    let value_field = entry
        .field
        .iter()
        .find(|f| f.number == Some(2))
        .ok_or(CodeGenError::MissingField("map_entry.value"))?;

    // A custom `string_type` applies to whichever slot is proto `string`; the
    // same outer-field-path rule covers both slots of a `map<string, string>`.
    let key_type = if crate::impl_message::effective_type_in_map_entry(ctx, key_field, features)
        == Type::TYPE_STRING
        && !string_repr.is_default()
    {
        string_repr.type_path(resolver, ctx, nesting)?
    } else {
        scalar_or_message_type_nested(ctx, key_field, current_package, nesting, features, resolver)?
    };
    let value_effective =
        crate::impl_message::effective_type_in_map_entry(ctx, value_field, features);
    let value_type = if value_effective == Type::TYPE_BYTES && !value_bytes_repr.is_default() {
        // Custom / Bytes map-value representation (Vec<u8> falls through to the
        // default scalar path below).
        value_bytes_repr.type_path(resolver, ctx, nesting)?
    } else if value_effective == Type::TYPE_STRING && !string_repr.is_default() {
        string_repr.type_path(resolver, ctx, nesting)?
    } else {
        scalar_or_message_type_nested(
            ctx,
            value_field,
            current_package,
            nesting,
            features,
            resolver,
        )?
    };

    map_repr.type_path(&key_type, &value_type, resolver, ctx, nesting)
}

/// Resolve the Rust type for a scalar, message, or enum field.
///
/// `current_package` is used to produce unqualified names for types in the
/// same proto package (they will be in the same generated `pub mod`).
/// `nesting` is the module depth of the *consumer* of this type (every
/// `pub mod` step away from the package root adds one hop). Used by both
/// this module and `oneof.rs`.
pub(crate) fn scalar_or_message_type_nested(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    current_package: &str,
    nesting: usize,
    features: &ResolvedFeatures,
    resolver: &crate::imports::ImportResolver,
) -> Result<TokenStream, CodeGenError> {
    let scope = MessageScope {
        ctx,
        current_package,
        proto_fqn: "",
        features,
        nesting,
    };
    match crate::impl_message::effective_type(ctx, field, features) {
        Type::TYPE_MESSAGE | Type::TYPE_GROUP => resolve_message_type(scope, field),
        Type::TYPE_ENUM => resolve_enum_type(scope, field, resolver),
        other => scalar_rust_type(other, resolver, ctx, nesting),
    }
}

fn resolve_message_type(
    scope: MessageScope<'_>,
    field: &crate::generated::descriptor::FieldDescriptorProto,
) -> Result<TokenStream, CodeGenError> {
    let type_name = field
        .type_name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.type_name"))?;
    let path_str = scope
        .ctx
        .rust_type_relative(type_name, scope.current_package, scope.nesting)
        .ok_or_else(|| {
            CodeGenError::Other(format!(
                "message type '{type_name}' not found in descriptor set; \
                 ensure all imports are included with --include_imports"
            ))
        })?;
    let ty = rust_path_to_tokens(&path_str);
    Ok(quote! { #ty })
}

fn resolve_enum_type(
    scope: MessageScope<'_>,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    resolver: &crate::imports::ImportResolver,
) -> Result<TokenStream, CodeGenError> {
    let type_name = field
        .type_name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.type_name"))?;
    let path_str = scope
        .ctx
        .rust_type_relative(type_name, scope.current_package, scope.nesting)
        .ok_or_else(|| {
            CodeGenError::Other(format!(
                "enum type '{type_name}' not found in descriptor set; \
                 ensure all imports are included with --include_imports"
            ))
        })?;
    let ty = rust_path_to_tokens(&path_str);
    let field_features = crate::features::resolve_field(scope.ctx, field, scope.features);
    if is_closed_enum(&field_features) {
        Ok(quote! { #ty })
    } else {
        let ev = resolver.enum_value_at(scope.ctx, scope.nesting);
        Ok(quote! { #ev<#ty> })
    }
}

/// Returns `true` when `features.enum_type` is CLOSED.
///
/// **Important:** `enum_type` is a property of the ENUM DECLARATION, not the
/// field. For this to return the correct value, the caller must have already
/// resolved the enum's own features into the passed `features` — see
/// [`crate::features::resolve_field`] which does this automatically for
/// enum-typed fields by looking up the referenced enum's closedness.
pub(crate) fn is_closed_enum(features: &ResolvedFeatures) -> bool {
    features.enum_type == crate::features::EnumType::Closed
}

fn scalar_rust_type(
    t: Type,
    resolver: &crate::imports::ImportResolver,
    ctx: &CodeGenContext,
    nesting: usize,
) -> Result<TokenStream, CodeGenError> {
    match t {
        Type::TYPE_DOUBLE => Ok(quote! { f64 }),
        Type::TYPE_FLOAT => Ok(quote! { f32 }),
        Type::TYPE_INT64 | Type::TYPE_SINT64 | Type::TYPE_SFIXED64 => Ok(quote! { i64 }),
        Type::TYPE_UINT64 | Type::TYPE_FIXED64 => Ok(quote! { u64 }),
        Type::TYPE_INT32 | Type::TYPE_SINT32 | Type::TYPE_SFIXED32 => Ok(quote! { i32 }),
        Type::TYPE_UINT32 | Type::TYPE_FIXED32 => Ok(quote! { u32 }),
        Type::TYPE_BOOL => Ok(quote! { bool }),
        Type::TYPE_STRING => Ok(resolver.string_at(ctx, nesting)),
        Type::TYPE_BYTES => {
            let vec = resolver.vec_at(ctx, nesting);
            Ok(quote! { #vec<u8> })
        }
        Type::TYPE_GROUP | Type::TYPE_MESSAGE | Type::TYPE_ENUM => Err(CodeGenError::Other(
            format!("scalar_rust_type called for non-scalar type {:?}", t),
        )),
    }
}

/// Determine the `with` module and `null_as_default` deserializer for a
/// non-oneof field.  Shared between `serde_field_attr` (for derive-based
/// deserialization) and `generate_custom_deserialize` (for hand-generated
/// Deserialize impls on messages with oneofs).
fn field_deser_modules(
    field_type: Type,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> (Option<&'static str>, Option<&'static str>) {
    let with_module = if info.is_map {
        map_serde_module(info)
    } else if info.is_repeated {
        repeated_serde_module(field_type, info, features)
    } else if info.is_optional {
        if field_type == Type::TYPE_STRING && !info.string_repr.is_default() {
            // Custom representations retain their native Serde conversions.
            None
        } else {
            optional_serde_module(field_type, info, features)
        }
    } else {
        singular_serde_module(field_type, info, features)
    };

    let null_deser = if with_module.is_none() && (info.is_repeated || info.is_map) {
        Some("::buffa::json_helpers::null_as_default")
    } else {
        None
    };

    (with_module, null_deser)
}

/// Does this scalar type need proto3-JSON helpers in containers?
///
/// Integers accept quoted strings and integral decimal/exponent forms;
/// int64/uint64 serialize as quoted strings; float/double use NaN/Inf tokens;
/// bytes use base64. Native serde accepts the same bool/string inputs, but
/// its diagnostics echo a wrong-kind value, so the container callers route
/// those through the helpers as well.
fn value_needs_proto_json(ty: Type) -> bool {
    matches!(
        ty,
        Type::TYPE_INT32
            | Type::TYPE_SINT32
            | Type::TYPE_SFIXED32
            | Type::TYPE_UINT32
            | Type::TYPE_FIXED32
            | Type::TYPE_INT64
            | Type::TYPE_SINT64
            | Type::TYPE_SFIXED64
            | Type::TYPE_UINT64
            | Type::TYPE_FIXED64
            | Type::TYPE_FLOAT
            | Type::TYPE_DOUBLE
            | Type::TYPE_BYTES
    )
}

/// Serde module for map fields (keyed by key/value types).
///
/// Uses `proto_map`, or `proto_str_key_map` for a string key (both generic
/// over `V: ProtoElemJson`), only when the value type needs proto3-JSON
/// parsing or encoding (integer numeric forms, int64→quoted, float→NaN
/// token, bytes→base64), or is a bool or default `String` (whose native
/// diagnostics would echo a wrong-kind value). A
/// custom `string_type` value with a string key returns `None` to use derive;
/// with a non-string key it uses `string_key_map` for key stringification.
///
/// Open-enum map values keep `map_enum` for its ignore-unknown-values
/// filtering behavior (a `JsonParseOptions` feature proto_map doesn't have).
///
/// `google.protobuf.NullValue` values use `map_null_value` (or
/// `bytes_key_null_value_map`), which writes each value as `null`.
///
/// Values that are `google.protobuf.*Value` wrappers also use `proto_map`
/// (or `proto_str_key_map` for a custom string key): their JSON is a bare
/// scalar, so the derived serde path would accept `null` as a value, which
/// ProtoJSON forbids inside a map.
///
/// Key stringification: serde_json's `MapKeySerializer` auto-stringifies
/// all proto map key types (i32/i64/u32/u64/bool → `"42"`/`"true"`/etc.)
/// and parses them back, so `map_enum`/`map_closed_enum` delegating to
/// `HashMap`'s default serde is correct for non-string keys without an
/// explicit `string_key_map` wrapper.
fn map_serde_module(info: &FieldInfo) -> Option<&'static str> {
    // Bytes key (from strict_utf8_mapping normalizing string→bytes):
    // keys are base64-encoded, not Display-stringified. proto_map's
    // Display-based key serialization doesn't work here. The bytes-key helper
    // still uses ProtoElemJson for values so wrapper null rejection is kept.
    if matches!(info.map_key_type, Some(Type::TYPE_BYTES)) {
        return Some(if matches!(info.map_value_type, Some(Type::TYPE_BYTES)) {
            "::buffa::json_helpers::bytes_key_bytes_val_map"
        } else if info.is_null_value && info.map_value_enum_closed == Some(false) {
            "::buffa::json_helpers::bytes_key_null_value_map"
        } else {
            "::buffa::json_helpers::bytes_key_map"
        });
    }

    // Enum values (both open and closed) need the unknown-value filtering
    // behavior of map_enum / map_closed_enum (ignore_unknown_enum_values
    // option). proto_map lacks this.
    //
    // Closedness MUST come from info.map_value_enum_closed (resolved from
    // the MapEntry value field, which is TYPE_ENUM), NOT from the map
    // field's own features (TYPE_MESSAGE → resolve_field skips the
    // enum_type overlay → stale file-level default). See classify_field.
    if let Some(closed) = info.map_value_enum_closed {
        return Some(if closed {
            "::buffa::json_helpers::map_closed_enum"
        } else if info.is_null_value {
            "::buffa::json_helpers::map_null_value"
        } else {
            "::buffa::json_helpers::map_enum"
        });
    }

    if info.map_value_is_wkt_wrapper {
        return Some(if info.map_key_custom_string {
            "::buffa::json_helpers::proto_str_key_map"
        } else {
            "::buffa::json_helpers::proto_map"
        });
    }

    // Other message values: derived Serialize/Deserialize is already
    // proto-JSON. Default serde for HashMap<String, Message> works.
    // Non-string keys still need stringification via string_key_map.
    if matches!(info.map_value_type, Some(Type::TYPE_MESSAGE)) {
        let is_string_key = matches!(info.map_key_type, Some(Type::TYPE_STRING));
        return if is_string_key {
            None
        } else {
            Some("::buffa::json_helpers::string_key_map")
        };
    }

    // Scalar value types: route through proto_map if the value needs
    // proto-JSON parsing or encoding. Bool and default `String` values go
    // there too, so a wrong-kind value is rejected without echoing it. A
    // custom `string_type` value has no `ProtoElemJson` impl and keeps its
    // own serde.
    let value_ty = info.map_value_type.unwrap_or(Type::TYPE_STRING);
    let is_string_key = matches!(info.map_key_type, Some(Type::TYPE_STRING));
    let value_uses_proto_map = match value_ty {
        Type::TYPE_BOOL => true,
        Type::TYPE_STRING => !info.map_value_custom_string,
        ty => value_needs_proto_json(ty),
    };
    if value_uses_proto_map {
        // Bool/default-string values used native Serde before the redacting
        // routing. A custom container may validate or encode its own shape.
        if matches!(value_ty, Type::TYPE_BOOL | Type::TYPE_STRING)
            && is_string_key
            && matches!(info.map_repr, crate::MapRepr::Custom(_))
        {
            return None;
        }
        // Value needs special parsing or encoding.
        // A string key, custom `ProtoString` or not, goes through the
        // serde-keyed twin: a custom key lacks the `Display`/`FromStr` that
        // `proto_map` requires, and a `String` key read through `FromStr`
        // would be copied once more.
        Some(if is_string_key {
            if matches!(value_ty, Type::TYPE_BOOL | Type::TYPE_STRING) {
                "::buffa::json_helpers::native_str_key_map"
            } else {
                "::buffa::json_helpers::proto_str_key_map"
            }
        } else {
            "::buffa::json_helpers::proto_map"
        })
    } else if is_string_key {
        // String key + simple value: derive is proto-JSON compliant, zero overhead.
        None
    } else {
        // Non-string key + simple value: need key stringification only.
        Some("::buffa::json_helpers::string_key_map")
    }
}

/// Serde module for repeated fields.
///
/// Uses `proto_seq` (generic over `T: ProtoElemJson`) for scalar element
/// types, except a custom `string_type` element, which has no
/// `ProtoElemJson` impl and keeps its own serde.
///
/// Enums keep the `_enum` / `_closed_enum` modules for their
/// ignore-unknown-values filtering behavior (JsonParseOptions).
fn repeated_serde_module(
    field_type: Type,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> Option<&'static str> {
    match field_type {
        // Enums need ignore_unknown_enum_values filtering.
        Type::TYPE_ENUM => Some(if is_closed_enum(features) {
            "::buffa::json_helpers::repeated_closed_enum"
        } else if info.is_null_value {
            "::buffa::json_helpers::repeated_null_value"
        } else {
            "::buffa::json_helpers::repeated_enum"
        }),
        // WKT wrappers use scalar JSON representations. Route them through
        // ProtoElemJson so repeated null elements are rejected.
        Type::TYPE_MESSAGE | Type::TYPE_GROUP if info.is_wkt_wrapper => {
            Some("::buffa::json_helpers::proto_seq")
        }
        // Other messages/groups: derived Serialize is already proto-JSON.
        Type::TYPE_MESSAGE | Type::TYPE_GROUP => None,
        // Route scalar types needing special parsing or encoding through
        // proto_seq. Bool and default `String` elements go there too, so a
        // wrong-kind element is rejected without echoing it. A custom
        // `string_type` element has no `ProtoElemJson` impl and keeps its
        // own serde.
        ty if value_needs_proto_json(ty) => Some("::buffa::json_helpers::proto_seq"),
        Type::TYPE_BOOL if !info.is_custom_list => Some("::buffa::json_helpers::native_seq"),
        Type::TYPE_STRING if info.string_repr.is_default() && !info.is_custom_list => {
            Some("::buffa::json_helpers::native_seq")
        }
        _ => None,
    }
}

/// Serde module for explicit-presence (optional) fields.
fn optional_serde_module(
    field_type: Type,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> Option<&'static str> {
    match field_type {
        Type::TYPE_INT32 | Type::TYPE_SINT32 | Type::TYPE_SFIXED32 => {
            Some("::buffa::json_helpers::opt_int32")
        }
        Type::TYPE_UINT32 | Type::TYPE_FIXED32 => Some("::buffa::json_helpers::opt_uint32"),
        Type::TYPE_INT64 | Type::TYPE_SINT64 | Type::TYPE_SFIXED64 => {
            Some("::buffa::json_helpers::opt_int64")
        }
        Type::TYPE_UINT64 | Type::TYPE_FIXED64 => Some("::buffa::json_helpers::opt_uint64"),
        Type::TYPE_FLOAT => Some("::buffa::json_helpers::opt_float"),
        Type::TYPE_DOUBLE => Some("::buffa::json_helpers::opt_double"),
        Type::TYPE_BYTES => Some("::buffa::json_helpers::opt_bytes"),
        Type::TYPE_BOOL => Some("::buffa::json_helpers::opt_bool"),
        Type::TYPE_STRING => Some("::buffa::json_helpers::opt_string"),
        Type::TYPE_ENUM => Some(if is_closed_enum(features) {
            "::buffa::json_helpers::opt_closed_enum"
        } else if info.is_null_value {
            "::buffa::json_helpers::opt_null_value"
        } else {
            "::buffa::json_helpers::opt_enum"
        }),
        _ => None,
    }
}

/// Serde module for singular (non-optional, non-repeated) fields.
fn singular_serde_module(
    field_type: Type,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> Option<&'static str> {
    match field_type {
        Type::TYPE_BOOL => Some("::buffa::json_helpers::proto_bool"),
        Type::TYPE_STRING => Some("::buffa::json_helpers::proto_string"),
        Type::TYPE_INT32 | Type::TYPE_SINT32 | Type::TYPE_SFIXED32 => {
            Some("::buffa::json_helpers::int32")
        }
        Type::TYPE_UINT32 | Type::TYPE_FIXED32 => Some("::buffa::json_helpers::uint32"),
        Type::TYPE_INT64 | Type::TYPE_SINT64 | Type::TYPE_SFIXED64 => {
            Some("::buffa::json_helpers::int64")
        }
        Type::TYPE_UINT64 | Type::TYPE_FIXED64 => Some("::buffa::json_helpers::uint64"),
        Type::TYPE_FLOAT => Some("::buffa::json_helpers::float"),
        Type::TYPE_DOUBLE => Some("::buffa::json_helpers::double"),
        Type::TYPE_BYTES => Some("::buffa::json_helpers::bytes"),
        Type::TYPE_ENUM => Some(if is_closed_enum(features) {
            "::buffa::json_helpers::closed_enum"
        } else if info.is_null_value {
            "::buffa::json_helpers::null_value"
        } else {
            "::buffa::json_helpers::proto_enum"
        }),
        _ => None,
    }
}

/// Determine the `skip_serializing_if` predicate for a field.
fn skip_serializing_predicate(
    field_type: Type,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> Option<&'static str> {
    if info.is_required {
        // Proto2 required fields must always be present in JSON, even at
        // their default value — mirrors the binary encoder's always-encode
        // semantics (impl_message.rs is_proto2_required check).
        None
    } else if info.is_map {
        // The default `HashMap` keeps `HashMap::is_empty` (byte-identical
        // output). A `BTreeMap` or custom map is empty-checked through the
        // generic `MapStorage` surface, since `HashMap::is_empty` would not
        // typecheck against a different container.
        if info.map_repr.is_default() {
            Some("::buffa::__private::HashMap::is_empty")
        } else {
            Some("::buffa::json_helpers::skip_if::is_empty_map")
        }
    } else if info.is_repeated {
        Some("::buffa::json_helpers::skip_if::is_empty_vec")
    } else if info.is_optional {
        Some("::core::option::Option::is_none")
    } else {
        Some(singular_skip_predicate(field_type, features))
    }
}

/// Determine the `skip_serializing_if` predicate for a singular field.
///
/// Every singular type has a default-value predicate, so this always
/// returns one — the caller [`skip_serializing_predicate`] supplies the
/// `None` cases (required/repeated/map/optional fields).
fn singular_skip_predicate(field_type: Type, features: &ResolvedFeatures) -> &'static str {
    match field_type {
        Type::TYPE_MESSAGE | Type::TYPE_GROUP => {
            "::buffa::json_helpers::skip_if::is_unset_message_field"
        }
        Type::TYPE_ENUM => {
            if is_closed_enum(features) {
                "::buffa::json_helpers::skip_if::is_default_closed_enum"
            } else {
                "::buffa::json_helpers::skip_if::is_default_enum_value"
            }
        }
        Type::TYPE_INT64 | Type::TYPE_SINT64 | Type::TYPE_SFIXED64 => {
            "::buffa::json_helpers::skip_if::is_zero_i64"
        }
        Type::TYPE_UINT64 | Type::TYPE_FIXED64 => "::buffa::json_helpers::skip_if::is_zero_u64",
        Type::TYPE_INT32 | Type::TYPE_SINT32 | Type::TYPE_SFIXED32 => {
            "::buffa::json_helpers::skip_if::is_zero_i32"
        }
        Type::TYPE_UINT32 | Type::TYPE_FIXED32 => "::buffa::json_helpers::skip_if::is_zero_u32",
        Type::TYPE_BOOL => "::buffa::json_helpers::skip_if::is_false",
        Type::TYPE_FLOAT => "::buffa::json_helpers::skip_if::is_zero_f32",
        Type::TYPE_DOUBLE => "::buffa::json_helpers::skip_if::is_zero_f64",
        Type::TYPE_STRING => "::buffa::json_helpers::skip_if::is_empty_str",
        Type::TYPE_BYTES => "::buffa::json_helpers::skip_if::is_empty_bytes",
    }
}

/// Build a `#[serde(...)]` attribute for a direct (non-oneof) field.
///
/// Emits `rename` using the proto JSON name, `skip_serializing_if` for
/// default-value suppression (proto3 JSON omits fields at their default),
/// and `with` for types that require special proto JSON encoding (int64,
/// uint64, float, double, bytes).
/// Repeated, map, and optional wrappers dispatch to container-specific
/// helper modules that handle per-element encoding.
fn serde_field_attr(
    ctx: &CodeGenContext,
    field: &crate::generated::descriptor::FieldDescriptorProto,
    field_name: &str,
    info: &FieldInfo,
    features: &ResolvedFeatures,
) -> TokenStream {
    let field_type = crate::impl_message::effective_type(ctx, field, features);
    let field_features = crate::features::resolve_field(ctx, field, features);
    let json_name = field.json_name.as_deref().unwrap_or(field_name);
    let (with_module, null_deser) = field_deser_modules(field_type, info, &field_features);

    let skip_if = skip_serializing_predicate(field_type, info, &field_features);

    // Proto3 JSON spec: parsers must accept both the camelCase json_name
    // and the original proto field name.  Emit `alias` when they differ.
    let needs_alias = json_name != field_name;

    // Build the attribute parts list to avoid a combinatorial match.
    let alias_part = if needs_alias {
        quote! { , alias = #field_name }
    } else {
        quote! {}
    };
    let with_part = if let Some(module) = with_module {
        quote! { , with = #module }
    } else {
        quote! {}
    };
    let skip_part = if let Some(skip) = skip_if {
        quote! { , skip_serializing_if = #skip }
    } else {
        quote! {}
    };
    let deser_part = if is_value_field(field, info.is_repeated, info.is_map) {
        quote! { , deserialize_with = "::buffa::json_helpers::message_field_always_present" }
    } else if let Some(deser) = null_deser {
        quote! { , deserialize_with = #deser }
    } else {
        quote! {}
    };

    crate::feature_gates::cfg_attr(
        quote! { serde(rename = #json_name #alias_part #with_part #skip_part #deser_part) },
        ctx.config.feature_gates().json,
    )
}

/// Generate a custom `impl Default` for a message when any non-optional field
/// has a custom `default_value`.
///
/// Returns `Some(impl_block)` if a custom default is needed, `None` otherwise
/// (in which case the struct should `#[derive(Default)]`).
fn generate_custom_default(
    ctx: &CodeGenContext,
    msg: &DescriptorProto,
    name_ident: &Ident,
    current_package: &str,
    proto_fqn: &str,
    features: &ResolvedFeatures,
    nesting: usize,
) -> Result<Option<TokenStream>, CodeGenError> {
    // Custom defaults only apply when field presence is explicit (proto2,
    // or editions with explicit presence). With enum-type overrides configured,
    // a required opened enum field can need a custom default even inside an
    // implicit-presence file (editions LEGACY_REQUIRED), so the message-level
    // check is only a fast path — the per-field logic below decides. The
    // `presence_explicit` guard on the `default_value` arm keeps output for
    // implicit-presence messages identical to the pre-override
    // behavior unless a rule actually opens one of their fields.
    let presence_explicit = features.field_presence == crate::features::FieldPresence::Explicit;
    if !presence_explicit && !ctx.config.has_enum_type_overrides() {
        return Ok(None);
    }

    // First pass: check if any field has a custom default that matters.
    let mut has_custom = false;
    for field in &msg.field {
        if is_real_oneof_member(field) {
            continue;
        }
        let field_type = crate::impl_message::effective_type(ctx, field, features);
        let is_optional = is_explicit_presence_scalar(field, field_type, features);
        let is_repeated = field.label.unwrap_or_default() == Label::LABEL_REPEATED;
        if is_optional
            || is_repeated
            || field_type == Type::TYPE_MESSAGE
            || field_type == Type::TYPE_GROUP
        {
            continue;
        }
        if (presence_explicit
            && field
                .default_value
                .as_deref()
                .is_some_and(|s| !s.is_empty()))
            || (ctx.config.has_enum_type_overrides()
                && crate::defaults::open_enum_bare_default_value(
                    field,
                    ctx,
                    current_package,
                    &crate::features::resolve_field(ctx, field, features),
                    nesting,
                )?
                .is_some())
        {
            has_custom = true;
            break;
        }
    }

    if !has_custom {
        return Ok(None);
    }

    // Second pass: build field initializers.
    let mut field_inits = Vec::new();

    for field in &msg.field {
        if is_real_oneof_member(field) {
            continue;
        }
        let field_name = field
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("field.name"))?;
        let field_ident = ctx.field_ident(field_name, field.number.unwrap_or(0));
        let field_type = crate::impl_message::effective_type(ctx, field, features);
        let is_optional = is_explicit_presence_scalar(field, field_type, features);
        let is_repeated = field.label.unwrap_or_default() == Label::LABEL_REPEATED;

        if is_optional
            || is_repeated
            || field_type == Type::TYPE_MESSAGE
            || field_type == Type::TYPE_GROUP
        {
            field_inits.push(quote! { #field_ident: ::core::default::Default::default(), });
            continue;
        }

        // Default-value parsing needs the *field-resolved* features: the
        // enum arm's `EnumValue` wrapping keys off the referenced enum's
        // (possibly override-opened) openness.
        let field_features = crate::features::resolve_field(ctx, field, features);
        if let Some(expr) = parse_default_value(
            field,
            ctx,
            current_package,
            &field_features,
            nesting,
            crate::impl_message::field_string_repr(ctx, proto_fqn, field_name),
            &crate::impl_message::field_bytes_repr(ctx, proto_fqn, field_name),
        )? {
            field_inits.push(quote! { #field_ident: #expr, });
        } else if let Some(expr) = crate::defaults::open_enum_bare_default_value(
            field,
            ctx,
            current_package,
            &field_features,
            nesting,
        )? {
            field_inits.push(quote! { #field_ident: #expr, });
        } else {
            field_inits.push(quote! { #field_ident: ::core::default::Default::default(), });
        }
    }

    // Oneof fields default to None.
    for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
        let oneof_name = oneof
            .name
            .as_deref()
            .ok_or(CodeGenError::MissingField("oneof.name"))?;
        let has_real = msg
            .field
            .iter()
            .any(|f| is_real_oneof_member(f) && f.oneof_index == Some(idx as i32));
        if has_real {
            let ident = ctx.oneof_ident(oneof_name);
            field_inits.push(quote! { #ident: ::core::default::Default::default(), });
        }
    }

    let unknown_fields_init = if ctx.preserve_unknown_fields(proto_fqn) {
        quote! { __buffa_unknown_fields: ::core::default::Default::default(), }
    } else {
        quote! {}
    };
    let deprecated_field_allow = deprecated_field_allow(ctx, msg, proto_fqn);

    Ok(Some(quote! {
        #deprecated_field_allow
        impl ::core::default::Default for #name_ident {
            fn default() -> Self {
                Self {
                    #(#field_inits)*
                    #unknown_fields_init
                }
            }
        }
    }))
}

// Ident/path helpers re-exported from the public `idents` module so existing
// `crate::message::*` imports continue to work unchanged.
pub(crate) use crate::idents::{make_field_ident, rust_path_to_tokens};
