# Changelog

All notable changes to buffa will be documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html) with the [Rust 0.x convention](https://doc.rust-lang.org/cargo/reference/semver.html): breaking changes increment the minor version (0.1 → 0.2), additive changes increment the patch version.

Entries for unreleased changes live as fragment files under [`.changes/unreleased/`](.changes/unreleased/); run `task changelog-new` to add one. This file is assembled at release time — do not edit it directly.

## [0.10.0] - 2026-12-25

0.10.0 is a large breaking release, with about 300 pull requests since 0.9.2. It fixes several ways in which untrusted input could crash a process or use more memory than the limits allow. If your service reads JSON, textproto or binary protobuf from the network, this is the release to take.

*Regenerate your code with `buffa-codegen` 0.10, even if the old code still compiles.* Several of the fixes are in generated code, such as the one for a crash on deeply nested JSON. Code generated without views by 0.9 compiles against this runtime, but doesn't have them. Code generated with views doesn't compile. `buffa-build` users get new code on the next build. Users of `protoc-gen-buffa` and `buf generate` must update the plugin and regenerate.

What most users will notice:

- *New warnings:* fields, oneof members and enum values with `[deprecated = true]` now carry `#[deprecated]`. A crate that denies warnings needs `#[allow(deprecated)]` where it uses them, or the option `deprecated_markers(false)`.
- *Presence counts in comparisons:* an unset message field no longer equals one set to its default value.
- *Unexpected wire types:* a known field sent with the wrong wire type is kept as an unknown field, so the field itself reads as its default. `reject_wire_type_mismatch(true)` returns an error instead.
- *Stricter limits:* the element-memory limit now covers messages in oneofs and recursive fields, and nested extensions and `Any` values have a depth limit of about 10 in JSON and text format. `DecodeOptions::with_element_memory_limit` raises the first. The depth limit is fixed.
- *Stricter `DescriptorPool`:* it rejects many descriptor sets that protoc also rejects. Sets written by protoc load as before. A file must import what it refers to, unless you turn that off with `LinkOptions::with_import_visibility(false)`.
- *Null enum elements:* `null` inside a JSON list or map of an open enum is an error.

**If you check messages by reflection:** a field that reflection can't decode no longer causes a panic. Reject a snapshot for which `DynamicMessage::has_undecoded_fields()` is `true`, because the snapshot may not show everything that the message holds.

**Known limitation:** without the `std` feature, writing very deeply nested `Any` values or extensions as JSON can still overflow a small stack.

**New:** a table-driven codec that makes generated code smaller (`codec_strategy`), custom options for buffa in `.proto` files (the new crate `buffa-proto-options`), and path-scoped rules for unknown fields and custom types.

The minimum supported Rust version is still 1.75. The table-driven codec needs 1.77.

### Breaking changes

- **`MapView::iter_unique` and `MapView::len_unique` require `K: Ord` instead of `K: PartialEq`** (#340), and `iter_unique` now returns `impl ExactSizeIterator`. Every key type a generated view uses (the integral types, `bool`, `&str`, `&[u8]`) already satisfies `Ord`, and `ReflectMapKey` keeps its `PartialEq` bound — the extra `Ord` sits only on the `ReflectMap` impl for `MapView` — so generated code, custom `string_type` map keys and `#[derive(ProtoString)]` newtypes need no change and no regeneration. Only a hand-built `MapView` over a key type without `Ord` is affected.

- **`json_helpers::bytes_key_map` now requires its values to implement `buffa::json_helpers::ProtoElemJson`, and ProtoJSON parsing of primitive wrapper values follows the generated-field rules** (#368). `bytes_key_map` is the serde helper for `map<string, V>` fields whose key is mapped to `Vec<u8>` (`utf8_validation = NONE` under strict UTF-8 mapping); its value bound was `serde::Serialize` and `serde::Deserialize`, and `ProtoElemJson` replaces it. Generated messages and enums, the built-in scalar types and the primitive wrappers implement it, so those need no change. A value type that implements only serde, such as an external message routed through `extern_path`, must implement `ProtoElemJson` to keep compiling; the impl can delegate to the type's serde impls. The other container helpers (`proto_seq`, `proto_map`, `proto_str_key_map`) already had this requirement.
  Primitive wrappers now use the same scalar parsing rules as generated fields, including direct deserialization of `null` as the default value. Repeated and map wrapper values reject null elements. Maps with such keys now apply the same ProtoJSON encoding to values as other maps do, including quoted `int64` values.

- **`OwnedView<V>` now requires `V: ViewLifetimeParametric`, a new `unsafe` marker trait** (#381, closes #376). To upgrade: (1) regenerate all code with buffa 0.10 codegen — every generated view gets the impl, and code generated by 0.9 or earlier no longer compiles against 0.10 (`error[E0277]: FooView<'static> does not implement ViewLifetimeParametric`); (2) generic code that calls `HasMessageView::decode_view_handle` adds `M::View<'static>: buffa::ViewLifetimeParametric` at the use site (it implies `ViewReborrow`; the bound cannot live on `HasMessageView` itself); (3) a hand-written view used through `OwnedView` directly must implement `Debug` and `ViewReborrow`, then, after auditing it against the trait's `# Safety` section, add `buffa::unsafe_impl_view_lifetime_parametric!(MyView);` (or the literal `unsafe impl buffa::ViewLifetimeParametric for MyView<'static> {}`). `ViewReborrow::Reborrowed` gains a `Debug` bound; `OwnedView`'s `Debug` is now bounded on `V: ViewReborrow`, its `PartialEq`/`Eq`/`Serialize` on `V: ViewReborrow` plus `for<'b> V::Reborrowed<'b>: Trait`, its `Clone` additionally on the marker, and `to_owned_message`/`reborrow` on `V: ViewReborrow`; all but `Clone` now call the view's impls at the real buffer lifetime rather than on the `'static`-typed value. Generic code that itself carries the `for<'b> V::Reborrowed<'b>: Serialize` (or `PartialEq`) bound may need the view type spelled with a turbofish at the call site on older toolchains, the 1.75 MSRV among them; current rustc infers it.

- **`DescriptorPool` enforces import visibility when linking** (#428, closes #423). A `type_name`, `extendee`, or method input/output type must now resolve to a definition in the referring file itself, a file in its `dependency` list, or a file those re-export through `import public`; a reference into any other file fails with the new `PoolError::TypeNotImported`, as it does under `protoc`. Previously every name resolved against the whole pool, so a file could use types it never imported. Descriptor sets from `protoc --include_imports`, `buf build`, and buffa's own embedded `FILE_DESCRIPTOR_SET_BYTES` are unaffected; a hand-built `FileDescriptorProto` that references another file must now list it in `dependency`, and two files with the same name in one set are now `PoolError::DuplicateFileName`. A listed dependency that is absent from the pool is still tolerated unless something it defines is referenced.
  To keep the old behaviour, build the pool with `DescriptorPool::decode_with_link_options(bytes, &DecodeOptions::new(), LinkOptions::new().with_import_visibility(false))` (or `DescriptorPool::with_link_options` for an empty pool); `LinkOptions::with_required_dependencies(true)` instead makes an absent non-weak import an error (`PoolError::DependencyNotFound`).

- **`ProtoString` uses `copy_from_str(&str)` instead of requiring `for<'a> From<&'a str>`** (#442, closes #441). This lets string libraries retain borrowing `From<&str>` conversions while copying temporary JSON inputs for non-optional singular fields, and borrowed view text in view-to-owned conversions of custom-representation string fields, into owned storage. The new method defaults to `From<String>`; override it to avoid the intermediate allocation for inline/shared strings. The remote derive and `buffa-smolstr` example preserve their direct borrowed-text construction path.
  A custom string type that relied on an efficient `From<&str>` (for example inline storage for short strings) and does not override `copy_from_str` now pays an intermediate `String` allocation when a view converts to an owned message (singular, optional, repeated and oneof string fields; map keys and values already went through `From<String>`) and when JSON deserialization of a non-optional singular field receives borrowed text, because the default can no longer call `From<&str>`; such a type still compiles and produces the same values. Override `copy_from_str` to restore the fast path. Types that use `#[derive(buffa_remote_derive::ProtoString)]` need no change: the derive forwards `copy_from_str` to the remote type's `From<&str>`.
  Generic callers that relied on `S: ProtoString` to imply `From<&str>` should use `S::copy_from_str(value)` or add an explicit conversion bound. `json_helpers::proto_string::deserialize` now requires `ProtoString`, not just the two `From` conversions; hand-written users of that helper must implement the trait or use their own deserializer. Regenerate custom-string view code before using a representation without the old bound. Binary decoding, wire format, and default `String` code generation are unchanged.

- **`ReflectCow` is now `#[non_exhaustive]` and has a new variant, `Empty(EmptyMessage<'a>)`, which `DynamicMessage::get` returns for an unset singular message field instead of allocating** (#443, #452, closes #435). The read used to box a fresh `DynamicMessage` and clone the pool's `Arc`, a write to its shared reference count, on every call. `EmptyMessage` borrows the pool and holds the message's `MessageIndex`; it implements `ReflectMessage` as the empty message (no fields set, no unknown fields, and a nested `get` returns another `EmptyMessage`), with no allocation and no reference-count change. Because `ReflectCow` is `#[non_exhaustive]`, it can gain further variants without breaking matches again. To upgrade, add an `Empty(e)` arm and a wildcard arm to any exhaustive `match` on `ReflectCow`, or replace the `match` with `&*cow` when its arms only need a `&dyn ReflectMessage`. Every variant, including future ones, implements `ReflectMessage`, so the wildcard arm should read through `&*cow` or `cow.to_dynamic()` rather than panic: `Empty` is the ordinary result for an unset field. `e.to_dynamic()` on an `Empty(e)` arm yields a `DynamicMessage` by value (with `ReflectMessage` in scope), so an arm that returned the `Box<DynamicMessage>` from `Owned` needs `Box::new`. Code that reads nested messages through `Deref` (`cow.get(fd)`, `&*cow`), `ReflectCow::to_dynamic` or `ValueRef::to_owned` needs no change.

- **Views now compile recursive schemas with `preserve_unknown_fields(false)`** (#449). Eagerly, a singular message field is emitted as `MessageFieldView<V>`, which carries no lifetime of its own, so a message whose fields reach `'a` only through another view left its struct with a recursive-only lifetime parameter and codegen failed to build — for a direct self-reference, for a self-reference behind a `oneof`, for a self-reference through a nested message, and for two messages that reference each other. Those structs now carry the same `#[doc(hidden)]` zero-sized `PhantomData<&'a ()>` anchor the all-scalar lean case already used. Fields that borrow the decode buffer themselves — `&'a str`, `&'a [u8]`, `RepeatedView<'a, T>`, `MapView<'a, K, V>` — and a `oneof` with a `string` or `bytes` variant still anchor the lifetime and emit nothing new, and lazy views are unaffected because `LazyMessageFieldView<'a, V>` borrows the buffer itself.
  Two consequences for consumers of lean views. A view whose fields are all message- or group-typed gains the `__buffa_phantom` member even when the reference is not recursive: separating those cases would mean resolving the message graph, which codegen cannot do for `extern_path` and cross-crate views anyway. The member is zero-sized and absent from serialized output, but it is a public field and views are not `#[non_exhaustive]`, so code that constructs or destructures such a view exhaustively must add `..Default::default()`, and its `{:?}` now ends with `__buffa_phantom: PhantomData<&()>`. Views built with unknown-field preservation on — the default — are unchanged, and so is the checked-in well-known-type output.

- **`google.protobuf.Any` registries match a registered message under any type-URL prefix** (#485). A type registered as `type.googleapis.com/pkg.Message` is now also found for `company.example/v1/pkg.Message`: when a URL is not itself registered, JSON and text lookups use the message full name after its last `/`, which is how `Any` identifies its message. A registered URL still finds its own entry. When one message is registered under several URLs, a lookup under any other prefix uses the most recently registered one. The `Any` keeps the `type_url` it was given, on parse and on output.
  This changes what is written and how existing input is read. An `Any` whose prefix is unregistered but whose message is registered used to serialize in the fallback form (base64 `value` in JSON, `type_url` and `value` fields in text) and now serializes expanded. Text expands only a URL made of ASCII letters, digits and `-._~/:%`; any other URL, registered or not, prints as a quoted `type_url` field. JSON that an earlier release wrote in the fallback form for such an `Any` is now read as the expanded form of the registered message, so its payload is dropped, rejected or misread: re-serialize stored documents, and upgrade readers and writers together. A payload under another prefix is decoded as the registered message: one that does not decode as it now fails to serialize as JSON, and one that does is written with that message's fields. `Any::is_type` and `Any::unpack_if` are unchanged and compare the whole URL; `Any::is_message` and `Any::unpack_message` (#499) match by name under any prefix.
  `TextDecoder::read_any_expansion` returns the type URL as `Cow<'a, str>` instead of `&'a str`, owned when whitespace or comments were removed from it. Only a hand-written `TextFormat` impl calls this method. One that converts the URL with `.into()` or `.to_string()` compiles unchanged; one that keeps it as `&'a str` needs `.into_owned()` or a borrow.

- **`bytes_type_in`, `string_type_in`, `map_type_in` and `repeated_type_in` normalize their paths, so a rule written without its leading dot takes effect** (#494). `"my.pkg.Msg.field"` was stored as written and matched no field, and the field kept its default Rust type with no diagnostic. The four methods, with `use_bytes_type_in` and the `*_custom_in` forms, now add a missing leading dot, trim whitespace and trailing dots, and skip a blank entry with a `cargo:warning`, as `preserve_unknown_fields_in` does. `box_type_in` and `unbox_oneof_in` already added the dot and now share the rest.
  If a build passes one of these methods a path without a leading dot, with a trailing dot, or with surrounding whitespace, that rule now applies and the matching fields change Rust type on upgrade (for example `Vec<u8>` to `bytes::Bytes`). Delete the rule to keep the current types. An empty path (`""`) used to match every field and is now skipped; write `"."`.

- **JSON serialization of a `google.protobuf.Value` with no kind set returns an error** (#532). It was written as `null`, which reads back as a `Value` holding `NullValue`, so the round trip changed the message. `struct.proto` defines a `Value` without a kind as an error, and protobuf-go rejects it the same way. The error comes from the generated type, its view and the reflective serializer, and also for such a `Value` inside a `ListValue`, a `Struct` or an `Any`.
  `Value::default()` is such a value: replace it with `Value::null()` where a JSON `null` is meant. A `Value` decoded from binary can be one as well (an empty payload, or a kind that this version of `struct.proto` lacks), and serializing the message that holds it to JSON now fails.

- **A message or enum named `bool`, `i32`, `i64`, `f32`, `f64`, `usize`, `u8` or `gen` is generated with a trailing underscore** (#556). A type named after one of the primitives compiled before only when the generated code around it did not use that primitive, for example `message bool` in a package with no `bool` field. `gen` compiled in a crate on edition 2021 or earlier. Rename uses of the generated type: `pkg::bool` becomes `pkg::bool_`, and its view `boolView` becomes `bool_View`. A crate that reaches such a type through a prefix-mapped `extern_path` regenerates together with the crate that owns it.

- **Some nested-types module paths change** (#560). For a message beside a sub-package of the same snake_case name (`message Oof` beside `package foo.oof`), the modules under `__buffa` take the name the owned module already had: `foo::__buffa::oneof::oof::Kind` becomes `foo::__buffa::oneof::oof_::Kind`, and likewise under `__buffa::view`, `__buffa::view::oneof` and `__buffa::lazy_view`. The re-exports in the owned module (`foo::oof_::Kind`, `foo::oof_::InnerView`) keep their paths. The nested types of a message named `Arbitrary`, and of a top-level message named `Oneof`, move from `arbitrary::` and `oneof::` to `arbitrary_::` and `oneof_::`, whatever the configuration; such a message compiled before with the `arbitrary` feature off, or with views off. A crate that reaches these types through `extern_path` regenerates together with the crate that owns them.

- **`MessageField` and `MessageFieldView` equality includes presence** (#559, refs #558). An unset field no longer equals one set to its default value, matching Go's `proto.Equal`, C++'s `MessageDifferencer::Equals`, prost's `Option<T>`, and buffa's own `optional` scalars, oneofs and `DynamicMessage`. The two encode differently (a set field is on the wire even when empty), so the old `==` could call two messages equal whose bytes and `is_set()` differ, for example a `google.protobuf.Int32Value` field set to `0` and one left null.
  This is a silent change: code compiles unchanged and only the result of comparisons differs. The usual break is a test comparing a decoded message with one built from `..Default::default()` when the input carried an empty sub-message (`address {}` in text format, `"address": {}` in JSON, or a sender that set the field without filling it); `assert_eq!` then shows `MessageField::Unset` on one side and `MessageField::Set(..)` on the other. Set the field in the expected value (`address: Address::default().into()`) or compare the fields you care about. Likewise, a field reached through `get_or_insert_default()` or `modify()` is set even if its contents stay default, so the message no longer equals its untouched clone. Outside tests the same difference reaches an emptiness check (`msg == Msg::default()`), change detection (`if old != new`), and `contains` or `dedup` over messages; ask `is_set()` where the question is presence. To compare one field's value with unset treated as the default, deref it: `*a.address == *b.address`. This ignores presence at that level only: message fields nested inside still compare it, and there is no presence-blind comparison of whole messages. Generated views do not implement `PartialEq`, so the `MessageFieldView` change affects only hand-written views. The `T: DefaultInstance` bound on `MessageField`'s `PartialEq`/`Eq` and the `DefaultViewInstance` bound on `MessageFieldView`'s are dropped. The change is in the runtime, so it needs no regeneration and also applies to the message types in `buffa-types` and `buffa-descriptor`.

- **Fields, oneof members and enum values with `[deprecated = true]` carry `#[deprecated]`, in generated code and in buffa's published types** (#564, #591, #935). Using one from your crate now warns: reading or assigning the field (on the owned message, on a `FooView` or `FooLazyView`, or through its `FooOwnedView` accessor), calling a required field's `has_*` method on a view, naming it in a struct literal or pattern, calling its `with_*` setter, or naming the enum value or the oneof variant (on the owned oneof enum, the view's or the lazy view's). That covers code generated from your own `.proto` files and from vendored ones, and these published items: `google.protobuf.Method::{syntax, edition}` in `buffa-types`, and in `buffa-descriptor` the option fields `FieldOptions::weak`, `FileOptions::java_generate_equals_and_hash`, `MessageOptions::deprecated_legacy_json_field_conflicts` and `EnumOptions::deprecated_legacy_json_field_conflicts`, each on the owned type, its view and its `OwnedView` accessor (`MethodView::syntax`, `MethodOwnedView::syntax()`). A crate built with `-D warnings` or `#![deny(warnings)]` fails after the upgrade until `#[allow(deprecated)]` is on each use that it keeps. `.deprecated_markers(false)` (`deprecated_markers=false` for the plugin) turns the markers off in the code that you generate. A `#[deprecated]` that you attach to a oneof variant with `field_attribute` now marks the variant on the view oneof enums too.

- **`Extension::new` and `Extension::with_default` panic on a field number that is 0 or greater than `i32::MAX`** (#674). Both are `const fn`, so in a `const` item the panic is a compile error. Before, they accepted any `u32`, and the documentation said that 0 was accepted and inert ("a descriptor constructed with `0` will never match valid wire data"). A hand-written `const` extension numbered 0 therefore compiled and now fails to compile; so does one numbered above `i32::MAX`. `set_extension` with an extension numbered 0 stored a field that encodes with a tag decoders reject.
  The upper bound is `i32::MAX`, not `MAX_FIELD_NUMBER`, so that a hand-written constant for an extension of a message with `option message_set_wire_format = true`, whose number can pass 2^29 - 1, still compiles. Codegen rejects an extension number above 2^29 - 1 before it emits the constant, so generated code is unaffected. A number in the implementation-reserved band, 19000 to 19999, is accepted: that is a schema rule, which `DescriptorPool` applies when it loads a descriptor set.

- **A custom attribute string must be one or more `#[...]` attributes** (#711, closes #698). A string given to `type_attribute`, `field_attribute`, `message_attribute`, `enum_attribute`, `oneof_attribute` or `oneof_struct_field_attribute` was checked only for balanced delimiters and then written into the generated code. An empty string was accepted and added nothing, and a string such as `pub extra: u32,` given to `field_attribute` added a field to the generated struct. Both are now `CodeGenError::InvalidCustomAttribute`, which names the rule's path and the string, whether or not the path matches a generated item. So is `serde(skip)` without its brackets, which failed before with `CodeGenError::InvalidSyntax`. A build script that passes an empty string on one branch of a condition has to skip the call on that branch. A string that holds several attributes, or a `///` doc comment, is accepted as before.

- **`FromIterator` for `Struct` and `ListValue` accepts the item types `Extend` does** (#715). `Struct` collects from `(K, V)` pairs with `K: Into<String>` and `V: Into<Value>`, and `ListValue` from items that are `Into<Value>`, so `[("a", 1.0)].into_iter().collect::<Struct>()` and `[1.0, 2.5].into_iter().collect::<ListValue>()` compile; before, the items had to be `(String, Value)` and `Value`. `FromIterator` for `FieldMask`, added in this release (#608), has the same shape. Code that collects `Value` or `(String, Value)` items compiles unchanged. Code that left the item type for `collect` to infer no longer compiles; the error is "type annotations needed" (E0282 or E0283), or E0790 for an item written as `Default::default()`. The patterns are `.map(Into::into).collect::<ListValue>()`, `.map(|(k, v)| (k.to_string(), v.into())).collect::<Struct>()`, an item built by `Default::default()` or `serde_json::from_str`, and an empty `[]` or `iter::empty()` source. Name the type at the conversion, as in `.map(Value::from)`, `(k.to_string(), Value::from(v))` or `iter::empty::<Value>()`, or delete the `map` where the items already convert. The same holds for `Struct::from_iter`, `ListValue::from_iter`, and collecting into an `Option` or `Result` of either type.

- **`UnescapeError::BadEscape` carries a byte offset** (#893, closes #648). The variant is now `{ reason, offset }` instead of a bare string; `Display` includes the offset, and `TextDecoder` adds it to the token position so a bad escape in a later concatenated literal is reported on the correct line and column.

- **JSON and text serialization of a message with deeply nested extensions or `google.protobuf.Any` payloads could overflow the stack** (#900). Only programs that install a type registry and serialize messages decoded from untrusted input are affected. Registered message extensions had no depth limit, and up to 100 nested `Any` payloads were expanded although each could itself nest 100 levels. `MAX_ANY_EXPANSION_DEPTH` is now 10 instead of 100 (without the `std` feature it stays 100, but then applies only to JSON serialization) and counts both. Past it, JSON serialization returns an error, and text format writes an `Any` unexpanded and an extension as a bytes literal of its records in wire format. That literal keeps the data, but a parser refuses it, so the text does not read back as a message with that extension empty.

- **A `null` element in a `repeated` open-enum field, or a `null` value in an open-enum map, is a JSON parse error** (#902), as it is for a closed enum. It was read as the value 0. A list or map of `google.protobuf.NullValue` still accepts `null`. If you deserialize an `EnumValue` outside a generated message, it rejects `null` too.

- **Nested messages in untrusted JSON could overflow the stack and abort the process** (#943). Each level of nesting took several times the size of the message's struct, so JSON within `serde_json`'s limit of 128 levels could overflow a 2 MiB stack if a message of about 2 KB or more could contain itself. Generated messages are now read in place, which takes much less stack. These messages are still read by value: in an extension or a `google.protobuf.Any`, in a oneof variant stored inline (`unbox_oneof`), in a map with `bytes` keys or keys of a custom string type, and in a custom list type or a custom map type with string keys, which read their own JSON.
  An array in place of a message is now an error in JSON and in any other serde format, and so is a field given twice in a message that has a oneof or an extension range.
  The fix is in generated code, which needs the `buffa` runtime of this release or later. `buffa-build` users get it on the next build; `protoc-gen-buffa` and `buf generate` users must reinstall the plugin and regenerate. Messages to which you add serde attributes still derive `Deserialize`, so they keep the old behaviour unless they have a oneof or preserve extensions.

- **A known field that arrives with an unexpected wire type is kept as an unknown field** (#914, closes #717). It failed the decode with `DecodeError::WireTypeMismatch`, where other protobuf implementations keep it. The field itself keeps its default or an earlier value, so a status code, for example, can now read as 0 where the decode used to fail. Code that does not use the table codec must be regenerated to get the change. A map entry whose key or value has the wrong wire type is still an error. `DynamicMessage` no longer reads a message field from a group, or a group field from a length-delimited record: both are unknown fields.

- **The element-memory limit covers singular messages that the owned type stores behind a pointer** (#911). By default these are oneof members and recursive fields. Decoding an owned message or a view charges each one at its size. It can reject input that earlier releases decoded: at the default of 32 MiB, a list whose elements each hold a 600-byte message in a oneof can have about 50,000 elements, and previously it could have a million. To accept more, raise the limit with `DecodeOptions::with_element_memory_limit`. `DynamicMessage::to_message` has a separate limit for these messages, 128 bytes for each encoded byte or 256 MiB if that is more. It can return `ElementMemoryLimitExceeded` for a message over that limit, which earlier releases converted. A lazy view still charges a deferred field for its byte range alone.
  The charge is in generated code, so regenerate to get it. `Struct` and `Value` in `buffa-types` have it as soon as you upgrade. Regenerated code needs this release of `buffa`. A hand-written `Message` should call the new `DecodeContext::register_boxed_message` before it allocates such a message (#926).

- **Lazy views decode a oneof's message variants on access** (#916). They were decoded in full together with the view, even if nothing read them. Such a variant now holds a `LazyMessageFieldView`, so reading it needs `.get_or_default()?`, and malformed bytes in it fail there and not in `decode_lazy`. If another variant follows on the wire and replaces it, they aren't noticed at all. A oneof `kind` with such a variant has an enum of its own on the lazy view, `KindLazyView` in the message's module, where it used `KindView`. Groups, well-known types and other extern types are still decoded with the view, and eager views don't change.
  The limits of `DecodeOptions` apply to such a variant anew each time it's read or converted, as for other deferred messages, and no longer across the whole view. `to_owned_message` can thus use more memory for untrusted input than `decode_view`, which shares its limits across the whole message.
  Encoding a lazy view writes such a variant as it was received. That includes unknown fields, which were dropped with `preserve_unknown_fields(false)`. With `lazy_views(true)`, a message that has a nested message `In` and a oneof `in_lazy_view` with a message variant no longer compiles, because the two get the same name.

- **Parsing JSON limits how deeply message extensions and `google.protobuf.Any` payloads nest** (#947). JSON that nests them more than 10 levels deep, counted together, is now an error for a generated message. The limit applies to every serde format, so also to YAML that `buffa-yaml` reads. Only the parser's own limit of 128 levels applied before. Each level takes stack in proportion to the size of the message's struct, so untrusted JSON could overflow the stack of a program that installs a type registry. Serialization of a generated message has the same limit with the `std` feature. JSON from a `DynamicMessage`, from a build without `std` or from release 0.9.2 can nest deeper: read it with `DynamicMessage::from_json` and convert the result with `to_message`. The descriptor pool must have the type of every nested `Any`, and unknown fields are an error unless you use `from_json_ignoring_unknown`. The limit does not count ordinary message fields. Most of them now take much less stack, and the entry for #943 lists the cases that don't.

- **Text format charges each occurrence of a message or group extension to the element-memory limit** (#948). Text may repeat a singular extension, and each occurrence adds a record. Only those of repeated extensions were charged, so a singular one could use more memory than the limit allows. The fields inside a group extension are charged too, because a group is stored as a list of them. At the default of 32 MiB, text with more than about 800,000 occurrences or such fields is now an error. With a lower limit from `decode_from_str_with_element_memory_limit`, each costs `size_of::<UnknownField>()`, 40 bytes on a 64-bit target.

- **Parsing text format limits how deeply message extensions and `google.protobuf.Any` payloads nest** (#947). Text that nests them more than 10 levels deep, counted together, now fails with `ParseErrorKind::RecursionLimitExceeded`. Only the limit of 100 levels for messages applied before. Each level takes stack in proportion to the size of the message's struct, so untrusted text could overflow the stack of a program that installs a type registry. The limit is the same without the `std` feature. Serialization in this release expands at most 10 levels too, and writes an extension past them as a bytes literal, which does not parse. Release 0.9.2 could write text that nests deeper, and no option raises the limit to read it.

### Added

- **Path-scoped unknown-field preservation** (#395, closes #281). `buffa_build::Config::preserve_unknown_fields_in` (plugin option `unknown_fields_in=<path>`, repeatable; `CodeGenConfig::preserve_unknown_fields_in`, a `Vec<(String, bool)>` of `(path, enabled)` rules) re-enables unknown-field preservation for matching messages on top of the global `preserve_unknown_fields` default, so a build can keep the memory savings of `preserve_unknown_fields(false)` while selected types still round-trip. Paths use the same proto-segment prefix matching as `unbox_oneof_in` and the last matching rule wins: a rule covers the message it names and the messages nested inside it, but not the enclosing message. A message that does not preserve unknown fields also has no `ExtensionSet` impl, `ReflectMessage::unknown_fields`, textproto extension round-trip, or JSON `[ext]` keys. A rule that matches no generated message produces a new `CodeGenWarning::PreserveUnknownFieldsRuleMatchedNothing`.

- **`MessageIndex::index`, `EnumIndex::index` and `ExtensionIndex::index`** (#438, closes #433) return the ordinal an index holds within the pool that issued it. The ordinal is dense in `0..len` and equal to the descriptor's position in `DescriptorPool::messages` / `enums` / `extensions`, so a consumer building a per-type side table can size a `Vec` from that slice and index it directly instead of keeping a `HashMap<MessageIndex, T>` or binary-searching a sorted `Vec`. Cross-pool use is meaningless, the same caveat the types already document for comparison.

- **`DynamicMessage::iter_set_fields`** (#454, refs #432) iterates over a dynamic message's set fields as `(&FieldDescriptor, &Value)` pairs in ascending field-number order, covering the same fields as `ReflectMessage::for_each_set`. The items borrow from the message, so a non-recursive walk can keep a nested `Value::Message` on a worklist after the loop that yielded it, which the `for_each_set` callback does not allow.

- **`protoc-gen-buffa` accepts an `idiomatic_enum_aliases` option** (#458). It is the plugin spelling of `buffa_build::Config::idiomatic_enum_aliases`: `idiomatic_enum_aliases=false` stops protoc and Buf builds from generating the `UpperCamelCase` associated-const aliases for enum values, which are emitted by default.

- **`DynamicMessage::take_field`** (#459) removes a field and returns its owned `Value`, so a submessage, list or map can be moved out of a dynamic message without a clone. "Set" follows `has`: an implicit-presence default or an empty list or map is removed but returns `None`. `try_take_field` is the checked variant, and `take_field_by_number` takes by field number.

- **Opt-in rejection of unknown JSON keys** (#464, refs #444). `buffa_build::Config::deny_unknown_json_fields` makes generated JSON deserializers return an error for a key that matches no field, and `deny_unknown_json_fields_in` does the same for selected messages or packages; the `protoc-gen-buffa` options are `deny_unknown_json_fields=true` and the repeatable `deny_unknown_json_fields_in=<path>`. The default is unchanged: unknown keys are still ignored. Strictness is fixed at code-generation time, so code that uses a generated type cannot change it at run time. On a strict message, a key that starts with `[` but has no closing `]` is rejected as an ordinary unknown key rather than skipped as a malformed extension key.

- **`DynamicMessageSeed::with_element_memory_limit`, `parse_json` and `is_element_memory_limit_error`** (#466). `DynamicMessageSeed::new(pool, index).with_element_memory_limit(n).parse_json(json)` parses reflective JSON under a limit other than the 32 MiB default; pass `usize::MAX` for no limit. `parse_json` is `DynamicMessage::from_json` with the seed's options, and rejects input after the document as `from_json` does. `DynamicMessageSeed::is_element_memory_limit_error(&err)` tells the over-limit error from a malformed-input one, for a server that answers the two differently. `DynamicMessageSeed` is now `Clone`.

- **Table-driven message codec** (#469, refs #463). `buffa_build::Config::codec_strategy(CodecStrategy::Table)` (plugin option `codec_strategy=table`, `CodeGenConfig::codec_strategy`) generates each message's binary `Message` implementation from a static table and interpreters that every message shares, instead of code specialised to the message's fields. The compiled code is substantially smaller, and messages made of many small fields are slower. `CodecStrategy::Unrolled` stays the default. `codec_strategy_in(strategy, &[paths])` (plugin option `codec_strategy_in=<path>=<strategy>`, repeatable) chooses the strategy for matching messages and the messages nested in them, and the last matching rule wins. The wire format does not change, and a message with a `oneof` or a `map` field uses the table, including when a member or value is a message that has no table. Messages the table cannot handle stay unrolled, and `CodeGenWarning::TableCodecFallbackSummary` counts them. A rule that selects the table, by exact path, for a message that cannot use it is an error. The generated code needs Rust 1.77 or later, which `buffa-build` checks, and compiles in a crate with `#![forbid(unsafe_code)]`. The guide's "Smaller generated code" section has the measurements, the messages that stay unrolled and the behavioural differences.

- **`buffa-remote-derive`: an `arbitrary` key that derives `Arbitrary` for the newtype** (#472, refs #290). A bare `arbitrary` key, as in `#[buffa(remote = ecow::EcoString, arbitrary)]`, makes any of the five derives (`ProtoString`, `ProtoBytes`, `ProtoList`, `ProtoBox`, `MapStorage`) emit `impl arbitrary::Arbitrary` for the newtype. This removes the hand-written impl a fuzzed build needs for a custom `repeated` collection or map container, for a box pointer around a oneof variant, and for a custom `string` type used as a map key or value. The impl is emitted unconditionally, so a crate whose `arbitrary` dependency is optional puts the key behind the same condition: `#[cfg_attr(feature = "arbitrary", buffa(arbitrary))]` next to `#[buffa(remote = ...)]`.
  The remote type does not need an `Arbitrary` impl (`ecow::EcoString` and `flexstr::SharedStr` have none). The impl builds the canonical owned type (`String`, `Vec<u8>`, `Vec<T>`, `Vec<(Key, Value)>` or the pointee `T`) and converts through the `From`/`FromIterator`/`ProtoBox::new` surface the derive already generates. Byte consumption therefore matches the default representation the newtype replaces, `arbitrary_take_rest` included, and a fuzz corpus carries across. Without the key the expansion is unchanged.
  `ReflectList`/`ReflectMap` impls are still written by hand (#290). The `serde` key (#590) supplies serde impls. The crate docs say which newtypes need each, and `examples/custom-types/README.md` tabulates the serde cases.

- **`buffa::json_helpers::buffered`** (#483) deserializes a `serde_json::Value` with every object key read as data. `BufferedValue` and `BufferedObject` are the types that `buffa` buffers untrusted JSON through, for a hand-written visitor. `value`, `opt_value` and `object` are functions for `#[serde(deserialize_with = "...")]` on a field of a derived impl. Use the module in any type of your own that keeps untrusted JSON as a `serde_json::Value`: in a build with `serde_json`'s `raw_value` feature, `Value`'s own impl parses the string under the key `$serde_json::private::RawValue` as JSON.

- **`skip_debug` omits the generated `Debug` for selected messages and enums, so a crate can write its own** (#484, #887, closes #448). The option is `buffa_build::Config::skip_debug`, `skip_debug=<path>` in `protoc-gen-buffa`, and `CodeGenConfig::skip_debug`; each takes fully-qualified proto paths such as `".demo.Uuid4"`. A message path covers that message, its oneof enums and the messages nested in it, and a package path or `"."` covers every message under it. An enum loses its `Debug` only when a path is its exact name, and the crate must then implement `Debug` for it, because `buffa::Enumeration` requires it. A matched message needs an impl when an unmatched message or oneof holds it or when reflection is generated. The view types of a matched message, and their oneof enums, keep a generated `Debug` that prints only the type name and `[REDACTED]`, so they don't show a value that your own impl hides. A rule that matches no generated type produces a `SkipDebugRuleMatchedNothing` warning.

- **In-memory descriptor sets for buffa-build** (#488, closes #407). `Config::descriptor_set_bytes` takes a serialized `FileDescriptorSet` as a `Vec<u8>`, so a build script that compiles protos in-process (for example with protox) no longer writes a temporary descriptor file for `descriptor_set` to read back. The build script must print its own `cargo:rerun-if-changed` lines for the inputs the bytes came from, because buffa-build cannot see them.

- **A `bytes_type_in`, `string_type_in`, `map_type_in` or `repeated_type_in` rule that matches no field produces a build warning** (#494). The warning is `CodeGenWarning::FieldTypeRuleMatchedNothing`, which `buffa-build` prints as a `cargo:warning`. It catches a typo, a path without its package, and a prost-style bare name such as `"items"`; a rule that matches only messages the run does not generate (an imported file, or a package under `extern_path` or `exclude_package`) gets its own wording. The check compares paths, so a rule on a field of another type does not warn.

- **`buffa-proto-options` crate and `buffa/ext/options.proto`** (#496). The new file declares buffa's own custom options, one for each kind of element that buffa generates Rust for: `(buffa.ext.file)`, `(buffa.ext.message)`, `(buffa.ext.field)`, `(buffa.ext.oneof)`, `(buffa.ext.enum)` and `(buffa.ext.enum_value)`. Each option is a message and each message is empty in this release, so setting one has no effect yet: a later release adds a setting as a field of the message. All six use extension number 1381, from the range 1381-1390 that buffa has reserved in the protobuf global extension registry. The `buffa-proto-options` crate ships the `.proto` file, in its `protos/` directory and as the constant `buffa_proto_options::OPTIONS_PROTO`, and the Rust types generated from it: the option messages and the extension constants (`buffa_proto_options::FIELD` and the rest) that read an option from a descriptor through `buffa::ExtensionSet`. The view, JSON, text, `arbitrary` and reflection impls need the `views`, `json`, `text`, `arbitrary` and `reflect` crate features.

- **`Any::pack_message`, `try_pack_message`, `unpack_message`, `is_message` and `type_name`** (#499). The first four pack and match an `Any` by message type in place of a type URL string. `pack_message` and `try_pack_message` store `MessageName::TYPE_URL`. `is_message::<T>()` and `unpack_message::<T>()` compare the name after the last `/` of the URL with `MessageName::FULL_NAME`, so they accept an `Any` packed under any URL prefix; the JSON and text registries match by the same name after trying the exact URL first. `type_name()` returns that name. A URL without a `/` is read as a bare name (#692). `is_type` and `unpack_if` still compare the whole URL.

- **A custom string type used as a `map` key or value needs no `Arbitrary` impl under `generate_arbitrary`** (#500). Codegen attaches a builder that makes a `String` and converts it through `From<String>`, as it already did for singular, optional, repeated and oneof fields. Before, a message with such a `map` field implemented `Arbitrary` only when the custom type did, and a crate cannot add that impl to a string type it takes from another crate. The builders are generic over the map container, so a custom map type on such a field needs no `Arbitrary` impl either. A custom string type or custom map type that does implement `Arbitrary` is now built through the converting builder on these fields, so a fuzz corpus decodes to different values for them.

- **`ServiceIndex::index`** (#503) returns the ordinal a service index holds within the pool that issued it, equal to the service's position in `DescriptorPool::services`. It completes the set started by `MessageIndex::index`, `EnumIndex::index` and `ExtensionIndex::index` (#438).

- **`DynamicMessage::from_json_with_element_memory_limit`** (#506) parses reflective JSON under a limit other than the 32 MiB default that `from_json` applies: `from_json_with_element_memory_limit(pool, index, json, n)`, with `usize::MAX` for no limit. It is `DynamicMessageSeed::new(pool, index).with_element_memory_limit(n).parse_json(json)` in one call. Use the seed to combine a limit with `ignore_unknown_fields`.

- **`ProtoBytes::PREFERS_OWNED_PAYLOAD`: a custom `bytes` type can decode without a copy** (#509). The const defaults to `false`. A type that sets it to `true` receives every field as an owned `WirePayload`, so a `from_wire` that keeps `WirePayload::into_bytes()` shares a `Bytes` input where it copied before. `Bytes` sets it, so a direct call to `decode_bytes_to::<Bytes>` now shares the input too; generated `bytes::Bytes` fields already did.
  A value that shares the input keeps the whole input buffer allocated until the value and every clone of it are dropped. `#[derive(ProtoBytes)]` from `buffa-remote-derive` leaves the const at `false`.

- **`text::UnescapeError` implements `Display` and `Error`** (#518). An error from `text::unescape` or `text::unescape_str` can now be returned with `?` from a function whose error type is `Box<dyn Error>`, and wrapped by error libraries, without an adapter. The message is the text that `BadEscape` carries, or `unescaped bytes are not valid UTF-8`.

- **`FieldMask::covers` and `FieldMask::normalize` in `buffa-types`** (#512). `covers(path)` is true when the mask contains `path` or one of its ancestors, so a mask of `user` covers `user.name` and does not cover `username`; the existing `contains` is an exact match. `normalize()` sorts the paths by their dot-separated components and removes duplicates and paths that another path covers, in place. Both read a mask as a list of paths: an empty mask covers nothing, `*` is an ordinary path, paths are compared in proto field-name spelling and are not checked against a descriptor, and a backtick-quoted map key is not parsed.

- **Codegen emits `#[deprecated]` for `[deprecated = true]`** (#564, #591, #935). A field, oneof member or enum value with the option was generated without the attribute, so a migration from prost lost every deprecation warning. The attribute now goes on the field and its `with_*` setter, on the matching field of `FooView` and `FooLazyView`, on the matching `FooOwnedView` accessor, on a required field's `has_*` method on the views, on a oneof member's variant of the owned oneof enum and those of the views, on the variant of a deprecated enum value, and on each `allow_alias` value and idiomatic `CamelCase` const that names a deprecated value. The generated impls that visit every field, and the generated module of a oneof enum with a deprecated variant, carry `#[allow(deprecated)]`, so the generated code itself does not warn. Under `generate_arbitrary`, an enum with a deprecated variant gets a generated `Arbitrary` impl in place of the derive, which would warn; the impl maps input to variants as the derive does. A field or oneof variant that already has `#[deprecated(...)]` from `field_attribute` keeps that attribute and its note on the owned type; its setter, its counterparts on the views and its accessors carry a bare `#[deprecated]`. Encoding is unchanged: a deprecated value still round-trips in binary, JSON and text, and stays in `Enumeration::values()`. Whole messages and enums are not marked, as in prost.

- **Generated messages can encode map entries as prost does** (#562). The option is `buffa_build::Config::map_entries_omit_defaults`, `map_entries_omit_defaults=true` in `protoc-gen-buffa`, and `CodeGenConfig::map_entries_omit_defaults`; it is off by default. A key or value at its default (zero, `false`, empty, an open enum's 0, a closed enum's first value, or a message value that encodes to nothing) is left out of the entry by the owned, view and lazy view encoders; the entry itself is kept. Decoding is unchanged; as with prost, a `-0.0` float value is left out and so decodes as `0.0`. A message value that equals its default but still encodes a field, such as a `required` field at its default, is written, where prost leaves it out. For maps with several entries to come out in prost's `btree_map` order, also use `map_type(MapRepr::BTreeMap)`. Each crate's types encode as that crate was generated; the well-known types and `DynamicMessage` write both fields, and under `CodecStrategy::Table` messages with a map field keep the unrolled codec, and a `codec_strategy_in` rule that selects the table for such a message by its exact path is an error.

- **`MessageField` and `MessageFieldView` implement `Hash`** (#563, refs #559) when their message or view does, hashing presence and the value as `Option<&T>` does, so that it agrees with the presence-aware `==`. A message holding a singular message field can now derive `Hash` like one holding only scalars, provided the nested message implements `Hash` too (the well-known types in `buffa-types` that hold no floating-point value do). `UnknownFields`, `UnknownField` and `UnknownFieldData` now implement `Eq` as well as `Hash`, so a message that preserves unknown fields can derive `Eq` and be a `HashMap` or `HashSet` key when its own fields allow it.
  `field.hash(state)` used to reach `T::hash` through `Deref` when `T: Hash`, ignoring presence; it now resolves to the new impl. Hash `*field` to keep hashing the value alone, matching `*a == *b`.

- **`Config::oneof_struct_field_attribute` / `CodeGenConfig::oneof_struct_field_attributes`** (#561) put a custom attribute on the message struct's field holding a oneof (the `Option<OneofEnum>` member), matched against the oneof's path (`.pkg.Message.oneof_name`). `field_attribute` never reached that field: on the oneof's path it matches only the variants, where an attribute such as `#[serde(skip_serializing_if = "...")]` is rejected. prost-build puts such a `field_attribute` on the struct field as well. A `#[deprecated]` given through `oneof_struct_field_attribute` marks the owned struct's field only, and the generated items that visit it carry `#[allow(deprecated)]`.

- **`FieldMask::union` and `FieldMask::intersection`** (#571). Each returns a normalized mask. A parent path covers its children, so the union of `a` and `a.b` is `a` and their intersection is `a.b`. Both work without `std` and leave their inputs unchanged; the result carries the paths only, without the inputs' unknown fields.

- **`Duration` converts to and from `core::time::Duration` without the `std` feature** (#573). `TryFrom<Duration> for core::time::Duration` and `From<core::time::Duration> for Duration` were compiled only with `std`, although they use `core` types alone. `std::time::Duration` is the same type, so `std` builds are unchanged. `Timestamp` and `SystemTime` conversions still require `std`.

- **`Timestamp` and `Duration` convert by reference** (#582, #586). `TryFrom<&Timestamp>` is implemented for `std::time::SystemTime`, `chrono::DateTime<Utc>` and `jiff::Timestamp`, and `TryFrom<&Duration>` for `core::time::Duration`, `chrono::TimeDelta` and `jiff::SignedDuration`, beside the by-value conversions and with the same errors and feature gates. Both types are `Clone` and not `Copy`, so a caller holding a reference had to clone the message to convert it.

- **`buffa-remote-derive`: a `serde` key that derives `Serialize` and `Deserialize` for the newtype** (#590, refs #290). A bare `serde` key, as in `#[buffa(remote = ecow::EcoString, serde)]`, makes any of the five derives emit both serde impls. A `ProtoString` newtype reads and writes a JSON string and a `ProtoBytes` newtype a base64 string, so the remote type needs no serde support of its own. Both reject JSON `null`, which proto3 JSON forbids as a `repeated` element or a map value. `ProtoList`, `ProtoBox` and `MapStorage` newtypes call the remote type's own serde impls, so the remote type's crate needs its `serde` feature.
  Message code generated with `generate_json(true)` calls a custom string type's serde impls when the type is a `repeated` element, a field with explicit presence (`optional`, or a singular field under the edition 2023 default), a oneof variant, or a map key or value. It calls a custom list's impls for a `repeated` field of strings, bools or messages other than the `google.protobuf` wrapper types, and a custom map's impls for a string-keyed map of those. The key replaces the hand-written impls those positions needed; remove an existing `#[derive(serde::Serialize, serde::Deserialize)]` and `#[serde(transparent)]` when adding it. The impls are emitted unconditionally, so a crate that puts JSON behind a feature writes `#[cfg_attr(feature = "json", buffa(serde))]`. The crate that defines the newtype depends on `serde` directly, and a `ProtoBytes` newtype also needs `buffa` with its `json` feature.

- **The numeric and bool wrappers convert to their primitive from a reference** (#604): `From<&BoolValue> for bool`, and the same for `Int32Value`, `Int64Value`, `UInt32Value`, `UInt64Value`, `FloatValue` and `DoubleValue`. `i32::from(&wrapper)` copies the value and leaves the message in place, so `.map(i32::from)` works on an `Option<&Int32Value>`; `wrapper.value` is the equivalent on the public field. `StringValue` and `BytesValue` have no such conversion, since it would clone.

- **`ListValue::iter_mut` and `IntoIterator for &mut ListValue`** (#605) iterate over the values of a list by mutable reference, so `for value in &mut list` edits them in place. They complete the set that `ListValue::iter` and the two existing `IntoIterator` impls started; `list.values.iter_mut()` is the equivalent on the public field.

- **`Struct::get_mut` and `Struct::remove`** (#606, #607). `get_mut` returns a mutable reference to the value of a field, for editing it in place, and `remove` takes a field out and returns its `Value`. Both take the key as `&str` and return `None` for a missing key, leaving the struct unchanged. They sit beside `Struct::insert` and `Struct::get`; `s.fields.get_mut(key)` and `s.fields.remove(key)` are the equivalents on the public field.

- **`FieldMask` implements `FromIterator<T>` for every `T: Into<String>`** (#608), so an iterator of `&str` or `String` paths ends in `.collect::<FieldMask>()`. It forwards to `FieldMask::from_paths`: the paths keep their order and duplicates and are not validated or normalized.

- **`UnknownFields` implements `FromIterator<UnknownField>` and `Extend<UnknownField>`** (#612). An iterator of unknown fields collects into an `UnknownFields`, and `extend` appends to one, both keeping the order and any repeated field numbers. Building one by hand used to take a `push` per field.

- **`StringValue` implements `AsMut<str>` and `BytesValue` implements `AsMut<[u8]>`** (#610), beside their existing `AsRef` impls, so both can be passed to a function that is generic over `AsMut`. The borrow allows in-place edits that keep the length; `&mut wrapper.value` gives the whole `String` or `Vec<u8>`.

- **`buffa_yaml::Error::io_error_kind` returns the `std::io::ErrorKind` of a failed read or write** (#661, closes #649).
  An error from `from_reader`, `to_writer` or `to_writer_view` used to carry only the message of the I/O failure, so a caller could not match on its kind. The method returns `None` for an error that did not come from the reader or writer, such as malformed YAML.

- **The well-known types that hold no floating-point value implement `Eq` and `Hash`** (#685, closes #651). `Timestamp`, `Duration`, `FieldMask`, `Empty`, `Any`, `SourceContext`, the integer, bool, string and bytes wrappers, and the `type.proto` and `api.proto` messages (`Type`, `Field`, `Enum`, `EnumValue`, `google.protobuf.Option`, `Api`, `Method`, `Mixin`) can be `HashMap` and `HashSet` keys, and a message that holds them can derive `Eq` and `Hash` when its other fields allow it. Equality and hashing include unknown fields. `DoubleValue`, `FloatValue`, `Value`, `Struct` and `ListValue` stay `PartialEq` only. The view types derive only `Clone`, `Debug` and `Default`; convert a view with `to_owned_message` to compare or hash it.

- **`JsonParseOptions::strict_any_type_urls` and `DynamicMessageSeed::strict_any_type_urls`** (#692) reject a `google.protobuf.Any` `@type` that has no `/` when parsing JSON, as C++ and Java do. Both are off by default, and the default accepts a bare message full name that resolves. The first covers generated messages and the second a `DynamicMessage`; each covers an `Any` nested at any depth.

- **`FieldMask::overlaps(path)` reports whether a mask selects `path` or anything under it** (#710, closes #646). It is true when a mask path equals `path`, is an ancestor of it, or is a descendant of it, so a mask of `settings.theme` overlaps `settings` though it does not cover it. A handler that updates a sub-message as a unit no longer needs to call `covers` once per field or build a second mask for `intersection`. Paths follow the rules `covers` documents. An empty mask overlaps nothing, so a handler that treats an absent update mask as every field must check `is_empty` first.

- **`Struct` gains `len`, `iter`, `IntoIterator` and related methods, and `Struct`, `ListValue` and `FieldMask` gain `Extend`** (#712, closes #704). `Struct` gains `len`, `is_empty`, `contains_key`, `iter`, `iter_mut`, `IntoIterator` for `&Struct`, `&mut Struct` and `Struct` (yielding the new `StructIter`, `StructIterMut` and `StructIntoIter`), and `Extend<(K, V)>` with the bounds of `from_fields`; an extended key that is already present takes the new value, as `insert` does. `ListValue` gains `Extend<V: Into<Value>>` and `FieldMask` gains `Extend<T: Into<String>>`, which appends without normalizing, as `from_paths` does. `Struct::fields` is a hash map, so `Struct`'s iteration order is unspecified.

- **`LinkOptions::with_redacted_strings`** (#904) hides all `string` and `bytes` values in the `Debug` output of a pool's `DynamicMessage`s, for schemas that do not mark their secrets with `debug_redact`.

- **`reject_wire_type_mismatch` makes generated code return an error for a field with an unexpected wire type** (#915), rather than treat it as an unknown field. It's for code that doesn't preserve unknown fields, or where the field's default isn't safe.

- **Generated textproto parsers can read the names that earlier versions wrote for DELIMITED fields** (#895). Since #805, an editions DELIMITED field whose name is the lowercased type name, but whose type is not nested in the field's own message, is written and read under the field name (`payload { ... }`), where buffa 0.9 and earlier wrote the type name (`Payload { ... }`). With the new option the parser also accepts the type name for those fields; the output is unchanged. The option is `buffa_build::Config::text_accept_delimited_type_names`, `text_accept_delimited_type_names=true` in `protoc-gen-buffa`, and `CodeGenConfig::text_accept_delimited_type_names`; it is off by default. If another field of the message has the type name as its own name, the name keeps selecting that field; a `reserved` name that is also the type name is read as the field instead of being skipped. Set without `generate_text`, the option changes nothing and codegen warns.

- **`DynamicMessage::to_message_with_options`** (#926) converts a dynamic message to a generated one under your `DecodeOptions`. It charges element memory as a decode from protobuf does, with one limit for list and map elements and for singular messages behind a pointer. It applies the limits as given, so `DecodeOptions::new()` can reject a large message that `to_message` converts.

- **`ExtensionSet::extension_with_options`** (#927) reads an extension under your `DecodeOptions`. It returns an error for a value over the element-memory, recursion or unknown-field limit, which `extension` reads as `None` or as a shorter list. It applies the limits as given, so `DecodeOptions::new()` can reject a large value that `extension` returns whole. A hand-written `ExtensionCodec` that decodes messages should override the new provided method `decode_with_options`, which ignores the options by default. A repeated extension with a hand-written `SingularCodec` can still skip an element over a limit without an error.

### Changed

- **`encode_to_bytes` / `try_encode_to_bytes` encode into a `Vec<u8>` and convert with `Bytes::from` instead of writing through a `BytesMut`** (#437), on `Message`, `ViewEncode`, and generated lazy views; `Rope`'s tail writes go through `BytesMut::extend_from_slice` for the same reason. `bytes` does not inline `<BytesMut as BufMut>::put_slice`, so every tag and varint byte written through a `BytesMut` was an out-of-line call: `encode_to_bytes` was 3–4× slower than `encode_to_vec` on the tag-dense benchmark shapes (`log_record`, `api_response`, `google_message1`), with or without LTO, and 1.7× slower on the bytes-heavy `media_frame` shape; it is now within ~5% of `encode_to_vec` on all of them. Output bytes and the returned `Bytes` representation are unchanged (`BytesMut::freeze` on a vec-backed buffer already went through `Bytes::from(Vec<u8>)`). See `benchmarks/buffa/benches/encode_sink.rs`.

- **`DynamicMessage::for_each_set` resolves each stored field once instead of twice** (#440, item 1 of #432). The loop already holds the `Value` for the field number it is visiting, but called `has(fd)`, which looked the same value up again in the field map to apply the implicit-presence rule. That rule now lives in one helper taking the value directly, so the second `BTreeMap` lookup is gone and `has` and `for_each_set` can no longer drift apart. Behaviour is unchanged: repeated and map fields are visited when non-empty, implicit-presence singular fields only when non-default, everything else whenever it appears in the field map. On a `Scalars` message with 15 stored fields a full `for_each_set` walk goes from ~288 ns to ~174 ns in a release build.

- **Reflective decode of packed fixed-width fields reserves list capacity once** (#456). When `DynamicMessage` decodes a packed `float`, `double`, `fixed32`, `sfixed32`, `fixed64`, or `sfixed64` field, it reserves room for the payload's element count up front instead of reallocating as the list grows. The reservation is capped at the number of elements the remaining element-memory limit allows.

- **`MessageField` equality is inlined into its callers** (#455, refs #450). `PartialEq::eq` compared an unset field with a set one through `DefaultInstance::default_instance()`, whose one-time initialisation was inlined into `eq` and kept `eq` itself a function call, even for two set fields. `eq` is now `#[inline(always)]` and no longer reaches `default_instance()` (#553, refs #550): with plain `#[inline]`, LLVM inlined a larger `T`'s own `eq` into it first and then kept the grown body a call, paid even when both fields are unset. The keyed-list diff reported in #450, which compares message-typed keys in a loop, went from about 8.7 µs to 3.6 µs per operation in the reporter's measurement, level with the same code on prost.

- **The encode entry points write every `BufMut` through one pre-sized cursor** (#467).
  `encode`, `encode_to_vec` and their `try_`, `_with_cache`, bounded and length-delimited variants on `Message` and `ViewEncode` compute the exact size first, then write a `Vec<u8>`, `BytesMut`, slice or other `BufMut` into that many contiguous bytes of its spare capacity, using stores that are bounds-checked but never grow the sink. Each message's `write_to` is compiled once for all `BufMut` sinks instead of once per sink type, and `encode` into a `BytesMut` with room no longer makes a call per tag and varint byte. A sink with less room than the message (an empty `Vec::new()` offers 64 bytes) is filled through a scratch `Vec` and appended with one `put_slice`, so reserving `encoded_len()` bytes first avoids an extra allocation and copy. `Rope` and any type that implements `EncodeSink` and not `BufMut` still receive every write individually, and generated lazy views and `DynamicMessage` are unchanged.
  Behaviour changes for `BufMut` sinks: a manual `write_to` that produces more bytes than its `compute_size` declared now panics with `write_to produced more bytes than compute_size declared` in release builds as well as debug builds; in debug builds a `write_to` that produces fewer bytes panics too, in every encode entry point and not only in the `*_to_vec` and `*_to_bytes` ones; a `BufMut` wrapper that observes bytes in its own `put_*` overrides no longer sees them individually and can observe them in `advance_mut` instead; and a `Vec::new()` retains at least 64 bytes of capacity after encoding into it. `EncodeSink` gains the `#[doc(hidden)]` items `__PRE_SIZED` and `__write_pre_sized`, and the module gains the `#[doc(hidden)]` type `PreSized`; existing implementations need not change.

- **Generated binary and text encoders bind singular message and group fields with `as_option()` instead of testing `is_set()` and dereferencing** (#471). Dereferencing an unset `MessageField` falls back to `T::default_instance()`, which linked a lazily initialised static default, its initialiser and drop glue into every binary for each message type reachable from an encoder. The encoded bytes and `encoded_len` are unchanged, and only regenerated code benefits, so regenerate to pick this up. On the `waproto` schema from whatsapp-rust, built with fat LTO and `panic = "abort"`, the `.text` of a binary that encodes every owned message type shrinks by 5.4% (89 KB) at `opt-level = "z"`, and by 3.5% when views are generated too; at `opt-level = 3` it grows by 0.02%.

- **`decode_varint` decodes a one-byte varint inline in speed-optimised builds** (#474). Length prefixes and small scalars skip the out-of-line call, which puts decode time at 0.80–0.96× on the tag-dense benchmark shapes (bare metal, ±5% run-to-run floor). Decoded values, errors and bytes consumed are unchanged.

- **`text::unescape_str` borrows a literal that is followed by a comment** (#528). An escape-free literal followed only by whitespace was already returned as `Cow::Borrowed`; one followed by a `#` comment was copied. The textproto decoder passes the literal without what follows it, so this changes only direct calls to `unescape_str`.

- **A lazy repeated view's iterator skips elements without decoding them** (#530). `nth`, `nth_back`, `count` and `last` on `LazyRepeatedIter`, and the adapters built on them (`skip`, `step_by`), decoded every element they skipped and dropped the result. They now advance over the recorded bytes, so `iter().nth(n)` costs one decode. A skipped element is not validated; a malformed element is reported when it is yielded, as before.

- **`MapValue::from_entries` sorts and removes duplicate keys in place** (#540). Normalizing a reflective map built a second vector as large as the first; it now reuses the entry buffer. The last value for a duplicate key still wins.

- **FieldMask JSON path conversion builds each path in one `String`** (#545). Converting a path between `snake_case` and `lowerCamelCase` allocated a `String` for each dotted component, a `Vec` and the joined result; it now writes the whole path in one pass. The converted text is the same for every input.

- **Cloning a message no longer copies the storage of unset nested message fields** (#552). `MessageField::clone` cloned the inner `Option` into a temporary and moved it, which copied the whole inline payload of every nested message field, set or not. It now builds each arm in place, so an unset field writes only its discriminant. A `Box` field saves a pointer-sized copy. Behaviour is unchanged; the measurements are in #549.

- **`encoding::varint_len` is branch-free** (#554). It now uses the formula of protobuf's `VarintSize64`, `((63 - (value | 1).leading_zeros()) * 9 + 73) / 64`, in place of a zero check and `div_ceil(7)`, and returns the same length for every input. The function runs for every length prefix and varint-typed scalar in every size pass. On a `c7i.metal-24xl`, with the isolated `task bench-iso` builds of `log_record`, `api_response` and `google_message1_proto3`, `compute_size` takes 44% to 51% less time and `encode` 5% to 14% less; the decode benchmarks of the same builds, which do not call it, moved by at most 2.2%.

- **`StringValueView` and `BytesValueView` serialize to JSON from the borrowed payload** (#579). Each view was converted to its owned message first, which copied the payload and any unknown fields. The string view now serializes without allocating, and the bytes view allocates only the base64 text. The JSON output is the same.

- **`RopeBuf::copy_to_bytes` returns a shared slice when the read fits in the front segment** (#583). The `Buf` default allocated a buffer and copied the bytes for every call. A read that lies within one segment now takes a reference-counted slice of the segment's backing allocation, which stays alive until the slice is dropped. A read that spans segments is copied into one contiguous buffer, as before.

- **FieldMask JSON validates each path in one pass, without allocating** (#585). Checking that a path survives the `snake_case` to `lowerCamelCase` round trip built two `String`s per path; the check now reads the path's bytes once. The typed and the reflective JSON codecs accept and reject the same paths as before.

- **`StructView`, `ValueView` and `ListValueView` serialize to JSON by walking the view, without building an owned copy first** (#617). Their `Serialize` impls converted the whole tree with `to_owned_message()`, which allocated a `HashMap`, a `String` per key and an owned `Value` per entry for every `Struct` node; keys and string values are now written from the borrowed buffer. The JSON value is the same, with the last occurrence winning for a duplicated `Struct` key, and an unset `kind` or a non-finite number is still an error. The keys of a `Struct` object are written in wire order, where the owned path wrote them in `HashMap` iteration order. `AnyView` still converts to an owned `Any`.

- **`buffa-remote-derive` rejects an override key given twice with different paths** (#678).
  With `#[buffa(remote = ..., new = A, new = B)]`, in one attribute or spread over several, the derive used the last path and ignored the first. The derive reports a compile error that points at both paths. A key repeated with the same path is accepted, because two `cfg_attr`s whose conditions both hold reach the derive in that form. Two `cfg_attr`s that select different paths, for example one per cargo feature, compiled with both features on (the last one won) and are an error in that configuration: make the conditions mutually exclusive, as in `cfg_attr(all(feature = "a", not(feature = "b")), ...)`.

- **A `google.protobuf.Any` whose `type_url` is a bare message full name is read as that message** (#692). `any.proto` requires a `/` in a type URL, but protobuf-go and Python resolve a string without one as a full name, and so did `DynamicMessage`. The generated `Any` now does the same. Its JSON parser accepts `{"@type": "pkg.Message", ...}` when the type registry has a JSON entry for `pkg.Message`, `AnyRegistry::lookup` and `TypeRegistry::json_any_by_url` find a registered message by its bare name, and an entry registered under a bare name is found under any URL prefix.
  This changes JSON output. An `Any` with a bare name and a registered message was written as `{"@type": "pkg.Message", "value": "<base64>"}`, which the generated parser rejected, and is now written with the fields of the message; a payload that does not decode as that message now fails to serialize. A bare name without a JSON entry is still a parse error, and so is an `@type` that is empty or ends in `/`. Text format is unchanged: it does not resolve a bare name to a registered message, because `[pkg.Message] { ... }` is the syntax of an extension field.

- **Document that converting from `core::time::Duration` can exceed the protobuf `Duration` ProtoJSON range.** (#727)

- **`PoolError::InvalidJsonName` now carries a typed reason** (#641). Callers can distinguish JSON names containing NUL from names that look like extension keys without inspecting the name or the error message.

- Use faster duplicate checks when parsing dynamic JSON messages with many fields (#761).

- Textproto string encoding now writes long UTF-8 strings without escapes in one chunk instead of calling the writer for every character (#773).

- **JSON serialization of 64-bit integers no longer allocates a string for each value** (#786).

- Long plain runs at the start of a textproto string literal are copied in bulk, reducing vector growth for long string and bytes literals (#774).

- Descriptor reflection uses indexed enum lookups for larger enums, avoiding repeated linear scans while preserving value order and first-declared aliases (#776).

- **`Rope::to_contiguous_bytes` no longer copies a rope that is already one shared segment** (#787). The result then shares the memory of that segment.

- **Setting a member of a oneof on a `DynamicMessage` no longer allocates to clear the other members** (#939), when it's set, decoded or parsed from JSON.

- Counting distinct MapView keys and reflective map lengths now avoids temporary allocations for small maps and unnecessary index sorting for larger maps (#778).

- **Count packed varint view elements a word at a time for large fields.** (#892) The view decoder still reserves the exact number of elements, but counts the terminator bits eight bytes at a time for long packed payloads. Small fields keep their scalar counter.

- **Reduce allocations in packed extension encoding and decoding.** (#937) Packed extension encoding starts with a conservative one-byte-per-element output capacity, and large fixed-width packed decoders reserve space for complete elements before appending. Incomplete trailing bytes retain their existing behavior.

- **`PoolError::MissingTypeName` no longer reports extensions and methods as fields** (#641). An extension with no `extendee` now reports `MissingExtendee { extension }` as `extension <name> has no extendee`, and a method with no `input_type` or `output_type` reports `MissingMethodInputType { method }` or `MissingMethodOutputType { method }` as `method <name> has no input_type` or `has no output_type`. `MissingTypeName { field }` keeps its existing shape and message and is now emitted only for fields. The new variants are additive on the non-exhaustive `PoolError` enum.

- **`DescriptorPool` is over-aligned to a cache line** (refs #434): 128 bytes on aarch64 and 64 bytes on other targets. Inside an `Arc<DescriptorPool>`, the reference counts no longer share a cache line with the pool's `Vec` headers. Every `DynamicMessage` node clones the pool `Arc`, so the counts are written per node, and `DescriptorPool::message` reads those headers on most reflective accesses. With several threads sharing one pool, the count writes slowed down the reads. The measurements are in the PR. The count itself is still shared between threads. On 64-bit targets `size_of::<DescriptorPool>()` grows from 344 to 384 bytes.

- **`Debug` prints `[REDACTED]` for the `value` of an `Any`** (#904). It printed the encoded bytes, including those of any `debug_redact` field of the packed message. This applies to `Any`, `AnyView` and `DynamicMessage`. Format `any.value` directly to see the bytes.

- **A `DynamicMessage` with few fields takes less memory** (#910). On 64-bit targets, its first field allocated 760 bytes and now allocates 72. Decoding many small messages is about 4% slower. Field order and decode limits are unchanged.

- **`DescriptorPool` looks names up in hash maps instead of `BTreeMap`s** (#862, closes #809). `message_by_name`, `enum_by_name`, `message_index`, `enum_index`, `service_by_name`, `extension_by_name`, `extension_index`, `file_by_name` and `file_containing_symbol`, and the linker's own type-name resolution, read six tables keyed by a full name or a file name. Each was a `BTreeMap<String, _>`, so every lookup compared the key with several stored names on its way down the tree. They are now `hashbrown` maps, which `buffa` already depends on, since nothing reads them in key order. `extension_by_extendee` stays a `BTreeMap` because `extensions_of` scans a range of it. On a pool of 5,000 messages across 50 files, `message_by_name` goes from about 114 ns to about 22 ns per lookup in a release build, and building the pool is no slower. Every lookup returns what it did before; only the `Debug` output of a `DescriptorPool` now lists these tables in hash order.

- **The textproto tokenizer skips comments and long runs of whitespace faster** (#938). Other text parses at the same speed.

### Fixed

- **`MapView::iter_unique` / `len_unique` are `O(n log n)` instead of `O(n^2)`** (#340). The pairwise scan short-circuited only when it *found* a duplicate, so a map with all-distinct keys — ordinary well-formed input — was the worst case rather than the benign one: 802 KB of wire data cost 5.3 s of CPU to serialize a decoded view as JSON against 0.9 ms to decode it, now 9.5 ms. This is reachable from any service that serializes a decoded view (or walks it through vtable reflection) on wire data a peer controls. Deduplication sorts rather than hashes, so attacker-controlled keys cannot be made to collide; the generated view `Serialize` now passes the exact survivor count as the map size hint, and `ReflectMap::is_empty` on a `MapView` no longer pays for the deduplication.

- **Generated textproto parsers now reject unknown field names by default**, matching upstream protobuf text-format parsers and surfacing spelling mistakes instead of silently discarding values. Previously accepted unknown names now return `ParseErrorKind::UnknownField` (#371). Declared reserved field names remain accepted and their values are discarded with `TextDecoder::skip_value()`. A populated `message_set_wire_format` body in textproto input (all `[type.url] { ... }` entries) is now rejected by the stub parser rather than skipped, since the text encoder writes nothing for those messages and cannot round-trip them. Hand-written `TextFormat` implementations can also opt into lenient parsing with the public `skip_value()` method.

- **`DynamicMessage` now checks the wire type of every map entry key and value** (#387). An entry field tagged with a wire type other than the one its declared type uses — a `Fixed32` tag on an `int32` value, a length-delimited `int32` key, or a group-encoded message value — was decoded as if it carried the right one, where the generated owned and view decoders reject the entry with `DecodeError::WireTypeMismatch`. Reflective decoding now returns that error too, so the three decoders agree on crafted input.

- **ProtoJSON `float` and `double` fields now reject a quoted number outside the type's range instead of decoding it as infinity** (#403). `"3.5e38"` on a `float` and `"1e400"` on either type used to become `Infinity`; both are now errors, as the same values unquoted already were. `"inf"`, `"nan"` and other spellings that Rust's float parser accepts but ProtoJSON does not are rejected too, so only `"NaN"`, `"Infinity"` and `"-Infinity"` name a non-finite value. The check applies to singular, repeated, map-value, optional and oneof fields, the `FloatValue` and `DoubleValue` wrappers, `DynamicMessage`, and extensions decoded through `ExtensionRegistry`, whose unquoted `float` values are now range-checked as well.

- **Generated proto2 `inf`, `-inf` and `nan` defaults no longer resolve against a generated module named `f32` or `f64`** (#406). They were emitted as `f32::INFINITY` and so on, so a message named `F32` or `F64` with nested types (whose nested-types module is `f32` / `f64`), alongside an extension named `infinity`, `neg_infinity` or `nan`, made the path resolve to the extension constant and the generated code failed to compile. They are now emitted as `::core::primitive::f32::INFINITY` and so on, which is also `no_std`-clean.

- **`DescriptorPool` rejects overlapping extension ranges within a message** (#417), as `protoc` does. Touching half-open ranges (`10 to 19` then `20 to 29`) stay valid. Only hand-built or synthesized descriptor sets can reach this state; the rejection is the new `PoolError::OverlappingExtensionRange` variant, which names both ranges.

- **`DescriptorPool` rejects duplicate oneof names within a message** (#415), as `protoc` does. Only hand-built or synthesized descriptor sets can reach this state; the rejection is the new `PoolError::DuplicateOneofName` variant.

- **`DescriptorPool` validates reserved-range bounds as `protoc` does** (#418), instead of silently dropping a malformed range and reserving nothing. An unset bound reads as 0; a message reserved range must then satisfy `0 < start < end` (so a missing, zero, negative, empty, or reversed range is `PoolError::InvalidMessageReservedRange`), and an enum reserved range, which is inclusive and may be negative, must satisfy `start <= end` (`PoolError::InvalidEnumReservedRange`). Only hand-built or synthesized descriptor sets can reach either.

- **`DescriptorPool` rejects duplicate message and enum reserved names** (#419), instead of silently deduplicating them while collecting `reserved_name` entries. The new `PoolError::DuplicateMessageReservedName` and `DuplicateEnumReservedName` variants identify the owner and repeated name.

- **`DescriptorPool` rejects a message field whose number lies inside one of the message's own extension ranges** (#420), as `protoc` does ("Extension range ... includes field ..."). Only hand-built or synthesized descriptor sets can reach this state; the rejection is the new `PoolError::FieldNumberInExtensionRange` variant.

- **`DescriptorPool` rejects empty enum declarations** (#421), as `protoc` does ("Enums must contain at least one value"). Only hand-built or synthesized descriptor sets can reach this state; the rejection is the new `PoolError::EmptyEnum` variant.

- **`DescriptorPool` rejects extension ranges that do not satisfy `0 < start < end`** (#416), as `protoc` does, instead of accepting an empty or reversed range and silently dropping one with a missing bound. An unset bound reads as 0, so a missing `start` or `end` is the same error; a negative bound, previously reported as `PoolError::InvalidFieldNumber` with a synthetic field name, now reports here too. One-element ranges up to `MAX_FIELD_NUMBER..MAX_FIELD_NUMBER + 1` stay valid. Only hand-built or synthesized descriptor sets can reach this. The new `PoolError::InvalidExtensionRange` variant carries the message and the bounds as declared.

- **`DescriptorPool` rejects out-of-range `public_dependency` and `weak_dependency` indices** (#422), instead of linking a file whose import indices name no import. Both fields are `repeated int32` positions in the file's own `dependency` list, so a negative index or one past the end resolves to nothing; protoc rejects such a file with "Invalid public dependency index." Only hand-built or synthesized descriptor sets can reach this, in practice one whose `dependency` list was pruned or reordered without renumbering the index lists; protoc and buf output is unaffected. The new `PoolError::InvalidPublicDependencyIndex` and `InvalidWeakDependencyIndex` variants name the file, the offending index and how many dependencies it declares.

- **`DynamicMessage::from_json`, `from_json_ignoring_unknown`, and `to_json` are available without the `std` feature.** (#430) They were gated on `std` although they only need `serde_json`'s `alloc` support, so a `no_std` build of `buffa-descriptor` with `json` + `reflect` had the reflective serde impls but not the convenience entry points. CI now builds `buffa-descriptor` with `--no-default-features --features json,reflect,text,views`.

- **`examples/bsr-quickstart` builds again** (#427). Its checked-in generated code had been hand-patched since it was generated from the v0.5.2 plugin, so it matched neither that plugin nor the current runtime. It is now regenerated from the `buf.build/anthropics/buffa:v0.9.2` plugin and depends on `buffa` / `buffa-types` 0.9.2 from crates.io, and CI builds it.

- **Bridge-mode reflection left its `ReflectElement` impl ungated under `gate_impls_on_crate_features` and `gate_reflect_on_crate_feature`** (#446, closes #445).
  `cfg_block` attaches its `#[cfg(feature = "reflect")]` only to the first of the two sibling impls it wraps, so `ReflectElement` was emitted unconditionally and named `::buffa_descriptor` even with the `reflect` feature off, which failed the consuming crate with `E0433`; a code generator built with debug assertions instead panicked on `cfg_block`'s single-item assertion. Both impls now sit inside one gated anonymous `const _: () = { ... };` block, as the vtable-mode branch already did.

- **`parse_timestamp` rejects RFC 3339 components that are not digits** (#447). Integer `from_str` accepts a leading `+` even for the unsigned types, and nothing required a component to be digits before parsing it, so `"+999-01-01T00:00:00Z"`, `"2021-+1-01T00:00:00Z"` and `"2021-01-01T00:00:00++1:00"` parsed successfully and produced silently wrong values — year 999, month 1 and a +1h offset respectively. All eight components were affected; only the fractional-seconds component already carried the check. Both the typed `Timestamp` `Deserialize` in `buffa-types` and `DynamicMessage`'s reflective JSON codec go through this parser, so a payload carrying a signed component that previously deserialized now fails.
  Some inputs that already failed now fail earlier, at the component rather than at a range check: `"2021-01-01T-1:00:00Z"` reports `bad hour` where it reported `time component out of range`. Every pre-existing message stays reachable, and no valid RFC 3339 input is newly rejected.

- **A oneof whose name PascalCases to `Self` no longer breaks code generation** (#465). A oneof named `self`, `self_` or `_self` produced `pub enum Self`, which does not parse, so `generate` failed with `InvalidSyntax` and named no oneof. The enum is now `Self_`, the same escape its variants and the `self_` struct field already used. No other generated name changes.

- **Textproto accepts `#` comments between adjacent string literals** (#461). Adjacent quoted literals are concatenated into one value, but the lexer skipped only whitespace between them, so `value: "foo" # note` followed on the next line by `"bar"` failed to parse. That input now decodes as `"foobar"`, as it does in protobuf-go and C++.

- **Textproto extension and `Any` names accept whitespace and `#` comments anywhere inside the brackets** (#462). protobuf-go and C++ read `[ pkg . ext ]` as `pkg.ext`, and also accept a comment after any part of the name. buffa trimmed only the whitespace next to the brackets, so such a name missed the type registry and failed as an unknown field, and a `]` inside a comment ended the name early. Only textproto whitespace is stripped, so a Unicode space such as U+00A0 next to a bracket, which was trimmed before, is now part of the name and the lookup fails.

- **`DescriptorPool` rejects a scalar field that carries a `type_name`** (#460). Linking fails with the new `PoolError::UnexpectedTypeName` instead of silently ignoring the name; this applies to message fields, extensions, and map values alike. `protoc` never emits this shape, so only hand-built or synthesized descriptor sets can hit it. An empty `type_name` is not affected. A field with no `type` is outside this check: it takes its kind from the name (#514).

- **The reflective JSON parser limits element memory, so `DynamicMessage::from_json` and `DynamicMessageSeed` may reject input that parsed in earlier releases** (#466, refs #330). A parse whose repeated elements, map entries, `Struct` members, `ListValue` elements and `FieldMask` paths add up to more than `DEFAULT_ELEMENT_MEMORY_LIMIT` fails with a `serde_json::Error` that reads `element memory limit exceeded at line L column C`. The default is 32 MiB, about half a million repeated elements on a 64-bit target. To accept such input, parse with `DynamicMessage::from_json_with_element_memory_limit(pool, index, json, n)`. Before, nothing bounded the repeated elements and map entries the JSON path built, while `DecodeOptions` bounded them for the same message decoded from protobuf: an empty repeated message element is three JSON bytes and about 64 bytes built, so about 1.5 MB of JSON built 32 MiB. One budget covers the whole parse, nested messages and `google.protobuf.Any` payloads included, with the charges the reflective binary decoder applies.
  The buffer an `Any` payload is read into is charged too; see the #507 entry under Security. Generated-message JSON is unchanged and still unbounded; #330 stays open for it.

- **`MapValue::get_str` no longer panics in debug builds on a map whose keys are not strings** (#470). It returns `None`, as documented and as release builds already did; a `debug_assert!` rejected the call instead. The same applies to `ReflectMap::get_str` on the map of a `DynamicMessage` field, which now behaves like the other `ReflectMap` implementations.

- **`PointerRepr`'s type-level doc said the default is `Box`** (#429). It has been `Inline` since 0.9; the variant docs on the same enum already said so, so the type-level line contradicted them and told readers their singular message fields are heap-allocated when they are stored inline.

- **`DescriptorPool` rejects a malformed `proto3_optional` field** (#480). protoc gives each `proto3_optional` message field a synthetic oneof of its own, placed after the message's real oneofs, and sets the flag only on `optional` fields and extensions in proto3 files. A descriptor set that departs from this shape now fails to link with one of five new `PoolError` variants (`Proto3OptionalOutsideProto3`, `InvalidProto3OptionalCardinality`, `Proto3OptionalWithoutOneof`, `Proto3OptionalOneofHasMultipleMembers`, `RealOneofAfterSyntheticOneof`). Before, such a field linked, and a oneof it shared with other fields was treated as an ordinary oneof. Descriptor sets written by protoc or buf are unaffected.

- **`ignore_unknown_enum_values` drops unknown enum names from `optional`, `repeated` and map open-enum fields in `no_std` builds** (#486). With the option set through `set_global_json_parse_options`, an unknown name in one of these fields was a parse error; only singular fields and closed enums honoured the option. Now the field is left unset or the entry is dropped, as in `std` builds. An unknown number still parses to `EnumValue::Unknown(n)`.

- **Reflective JSON prints and parses `float` fields the way generated messages do** (#489). `DynamicMessage::to_json` widened each `f32` to `f64` before printing, so `0.1` came out as `0.10000000149011612` where a generated message writes `0.1`. The reflective parser also rejected `3.4028235e+38`, the canonical text of `f32::MAX`, as well as the widened text it wrote for that value itself. Both directions now go through `buffa::json_helpers::float`, the module generated `float` fields use.
  The JSON text of a reflective `float` changes wherever the widened `f64` printed digits the `f32` does not have (`0.1`, not `0.5`), in singular, repeated, map-value and `FloatValue` positions alike. It is now the shortest decimal that round-trips as an `f32`. The values are unchanged, but golden files written from the old output will differ. On input, an unquoted number above `f32::MAX` that rounds to `f32::MAX` is now accepted, as it is for generated messages; every input that parsed before still parses.

- **Reflective JSON keeps extensions set on a message packed in `google.protobuf.Any`.** (#491) `DynamicMessage` serialization writes a message's extensions as `"[full.name]"` keys, but the `Any` path spread only the declared fields of the payload, so an extension on the packed message was silently dropped. Parsing already accepted those keys inside `Any`, so a JSON round-trip through `Any` now keeps them.

- **Rustdoc and `DESIGN.md` said that `map` keys and values keep `String` and `Vec<u8>` under a `string_type` or `bytes_type` rule** (#494). A rule that matches a `map` field applies to its `string` key and value and to its `bytes` value. The docs on the `string_type` methods, `StringRepr`, `BytesRepr` and `generate_arbitrary` now say so, and list what a custom string type in a `map` must implement: `Hash + Eq` or `Ord` as a key, `serde` under JSON, and a crate-local type under vtable reflection.

- **`Any` JSON parsing no longer drops data it cannot read for a type with no registry entry** (#498, closes #487). `Any` has an expanded JSON form, `{"@type": "...", "field": ...}`, which carries the message's own JSON and needs the message's JSON entry in the `TypeRegistry`. For a type without that entry, a `value` that was not a string and any key other than `@type` and `value` were dropped silently, so the expanded form parsed to an `Any` without its fields. Both are now errors, and a `value` string that is not base64 reports the same cause; the messages contain `has no JSON entry in the type registry` or `no type registry is installed`.
  The error applies whether or not the surrounding message ignores unknown JSON keys, and it is not configurable, so one `Any` of an unregistered type in expanded form fails the whole parse (an entry in `google.rpc.Status.details`, for example). Register every message type the input can carry in an `Any`: each package's generated `__buffa::register_types` and `buffa_types::register_wkt_types`, then `buffa::type_registry::set_type_registry`; the guide's "Any" section has the details.
  Unchanged: the buffa-specific form `{"@type": "...", "value": "<base64>"}` that buffa writes for such a type still parses, a missing or `null` `value` is an empty payload, and a string `value` that is valid base64 is always taken as the encoded message.

- **The reflective JSON parser decodes `bytes` with the base64 decoder generated messages use** (#501). `DynamicMessage::from_json`, `from_json_ignoring_unknown` and `DynamicMessageSeed` had their own decoder, which accepted three kinds of input that a generated message rejects. They now fail on it too: a string that mixes the standard and URL-safe alphabets (`"+_"`), padding beyond what the final group takes (`"Zg==="`, `"Zm9v="`), and padding with no data (`"="`, which parsed as empty). Every other string decodes to the same bytes as before, and reflective JSON output is unchanged.

- **`text::unescape` and `text::unescape_str` return an error for content outside a quoted literal** (#502). Called directly with unquoted input such as `hello`, they returned empty output in a release build and panicked in a debug build, and content after the last literal (`"a" b`) was dropped. Both now return `UnescapeError::BadEscape`. Text-format parsing is unchanged, because the parser passes these functions only quoted tokens.

- **Under `generate_arbitrary`, a `repeated string` or `repeated bytes` field with a non-default type did not compile in a proto2 file, or an editions file with explicit presence (the default)** (#500). Codegen attached the builder for an `optional` field, which returns `Option<T>` for the `Vec<T>` field. Proto3 files were unaffected.

- **Under `generate_arbitrary`, a `repeated string` or `repeated bytes` field with a custom collection and a non-default element type did not compile** (#500). The builder for a custom string type or a non-default `bytes` type returned `Vec<T>` whatever `repeated_type` rule the field had. It now returns the field's collection, made through `From<Vec<T>>`, so a custom collection needs no `Arbitrary` impl on such a field.

- **`text::Tokenizer::line_col` accepts a byte offset inside a multi-byte UTF-8 character** (#508). It panicked on such an offset; it now reports the line and column of the character the offset falls in. The textproto decoder passes token starts, which are character boundaries, so the panic was reachable only by calling `line_col` with an offset of your own.

- **Two oneofs of one message whose names give the same Rust enum name are now a codegen error** (#510). `oneof foo_bar` beside `oneof foo__bar` (both `FooBar`), or `oneof self` beside `oneof self_` (both `Self_`), generated two enums of one name, and the output did not compile. `generate` now returns the new `CodeGenError::OneofEnumNameConflict`, which names the message, both oneofs and the Rust name. protoc accepts such a schema, so the remedy is to rename one of the oneofs; a oneof's name is in neither the wire format nor JSON, so the rename changes generated code only.

- **`buffa_yaml::Error::source()` forwards the source of the underlying YAML error** (#511). It returned `None` for every error. The source is present when a reader or writer fails with an `io::Error` whose payload has a source of its own; the `io::Error` itself is not in the chain. A malformed-YAML error still has no source, because its message is already the whole diagnostic. `buffa-yaml` is not yet published.

- **Text format prints a `float` field with `f32` digits** (#519). `TextEncoder::write_f32` widened the value to `f64` before formatting, so a `float` field holding `0.1` was written as `0.10000000149011612`. It is now written as `0.1`, the shortest decimal that identifies the `f32`. JSON output already uses those digits for the field, and protobuf-go and protobuf C++ also print `0.1`.
  The text of a `float` changes wherever the widened `f64` printed digits the `f32` does not have: `0.1` changes, and `0.5` does not. The values are unchanged and earlier releases read the new text back to the same `f32`, but golden files written from the old output differ. Two values keep the widened digits, the `f32` with bits `0x15ae43fd` (`7.038531e-26`) and its negation: a reader that parses a `float` as an `f64` and narrows it, as protobuf C++, protobuf-go and earlier buffa releases do, would read their short digits one ulp off.

- **`Timestamp::from(SystemTime)` keeps `i64::MIN` seconds** (#523). The conversion clamped a pre-epoch magnitude to `i64::MAX` seconds, so a time at `i64::MIN` seconds (2^63 seconds before the epoch) came back as `i64::MIN + 1`, and a `Timestamp` at that boundary did not survive a round trip through `SystemTime` on a platform whose `SystemTime` reaches that far (Unix targets). The whole negative range now converts exactly, and a time earlier than `i64::MIN` seconds saturates to `(i64::MIN, 0)`.

- **`buffa-codegen` returns an error for a message or enum descriptor with no name or an empty name, where it panicked** (#513). For such a type in a file being generated, `generate` now returns `CodeGenError::MissingField("message.name")` or `MissingField("enum.name")`. Only a hand-built or synthesized descriptor set can omit a type name; protoc always sets it.

- **`DescriptorPool` takes a field's kind from `type_name` when `type` is unset** (#514). A `FieldDescriptorProto` may leave `type` unset and name a message or enum in `type_name`; protoc and protobuf-go then take the kind from the type that the name resolves to. The pool linked such a field as `double`. It now links it as that message or enum, whether the field is singular, repeated, a map, a map value, a oneof member or an extension. The name must be fully qualified, as protoc writes it; the pool does not resolve a name relative to the field's scope.
  A `type_name` on such a field that resolves to no type is now `PoolError::UnresolvedTypeName`, and one that names a type the file does not import is `PoolError::TypeNotImported`; both linked before. protoc always sets `type`, so its output links as it did. `buffa-codegen` now infers the kind too, from a `type_name` that starts with `.` (#625).

- **`ignore_unknown_enum_values` no longer hides enum values of the wrong JSON type** (#515). With the option on, an `optional`, `repeated` or `map` enum field dropped every value it could not decode: `true`, `{}`, `[]`, `1.5`, and a number outside `i32`. Those are now parse errors, as they already were for a singular field. The option still drops an unknown enum name, and for a closed enum a number in `i32` range that the enum does not declare. (`no_std` builds dropped such values for closed enums only; their open-enum fields already rejected them.)
  Input that parsed under the option in 0.9 can now fail: a lenient caller whose peers send a non-enum value in one of these fields gets an error where the value used to disappear. The option has no setting that restores the old behaviour, so correct the sender or remove the value before parsing.

- **Text format reads a `float` field with one rounding** (#520). `TextDecoder::read_f32` read the number as an `f64` and narrowed it, which rounds twice: a decimal just off the midpoint of two `f32` values came out one ulp from the nearest `f32`. `7.038531e-26`, the shortest decimal for the `f32` with bits `0x15ae43fd`, read back as `0x15ae43fe`. The number is now parsed as an `f32` directly, as protobuf-java parses it; protobuf C++ and protobuf-go parse an `f64` and narrow it.
  Some `float` values read from text therefore differ by one ulp from earlier releases. The same applies at the ends of the range: a decimal just inside the overflow threshold now reads as `f32::MAX` where it read as infinity, and one just above half the smallest subnormal reads as that subnormal where it read as zero. `double` fields are unchanged.

- **A member named `self`, `super`, `crate` or `Self` next to a member that has the escaped name (`self_`) generates code that compiles** (#521). Both members were generated as `self_`, which rustc rejects. The keyword member is now `self__`, with more underscores while that name is taken too; its setter, view field and `OwnedView` accessor follow (`with_self__`, `view.self__`). The member whose proto name is `self_` keeps its name. The two members are a field and a oneof in either order, in any syntax, or two fields, which protoc accepts in proto2 or with `features.json_format = LEGACY_BEST_EFFORT`.
  Code generation records the new `CodeGenWarning::KeywordEscapedNamesAdjusted` for each affected message. A field is matched by its name and number, and a oneof by its name, across the files that the run generates, so another generated message that declares the same member gets the same Rust name and the warning.

- **The civil-calendar helpers in `json_helpers` handle every `i64` day count** (#526). `days_to_date` overflowed for a day count within 719,468 of `i64::MAX`, and `date_to_days` overflowed for a year near either end of `i64`: a debug build panicked and a release build returned a wrong date. `date_to_days` now returns `None` when the result is outside `i64`. The helpers are `#[doc(hidden)]`, and buffa's own `Timestamp` code checks the range first, so only a direct call could reach the overflow.

- **Text format requires the `:` before a scalar value** (#527). `id 7` and `tags ["a"]` parsed, although the colon is optional only before a message value or a list of message values, and the C++ and Go parsers reject both. Each is now an `UnexpectedToken` error at the value, so input that omits the colon before a scalar no longer parses. `address { ... }` and `addresses [{ ... }]` need no colon, as before. An empty list `[]` on a message or map field needs no colon either; for one on a scalar field see the #614 entry.

- **`DescriptorPool` rejects a file with an unrecognized `syntax`, and an `editions` file without an `edition`** (#529). The pool linked a file whose `syntax` was any string other than `proto2`, `proto3` or `editions` with proto2 semantics, and an `editions` file whose `edition` was unset or `EDITION_UNKNOWN` with the edition 2023 defaults. Field presence, enum openness and packing could then differ from the schema the descriptor came from. The first is now `PoolError::UnrecognizedSyntax` and the second `PoolError::MissingEdition`; protoc and protobuf-go reject both. An absent or empty `syntax` still means proto2. Descriptor sets written by protoc or `buf build` are unaffected.

- **Textproto accepts the `\X` hex escape** (#531). `"\X41"` was rejected as an unrecognised escape; it now reads as `A`, like `"\x41"`, with one or two hex digits. The C++ text-format parser accepts both spellings; protobuf-go accepts only `\x`.

- **`DescriptorPool` rejects a oneof member that is `required` or `repeated`** (#533). A field with a `oneof_index` and a label other than `optional` linked, and reflection then described a repeated or required field as a member of the oneof. It is now `PoolError::InvalidOneofCardinality`, as protoc and protobuf-go reject it. An extension's `oneof_index` is ignored, as before.

- **A repeated message field whose type shares its short name with a local map entry is a list** (#534). In `message Holder { map<string, int32> items = 1; repeated Other.ItemsEntry records = 2; }`, both `DescriptorPool` and the code generator matched `records` to `Holder`'s own `ItemsEntry` by the last segment of the type name and treated it as a `map<string, int32>`. The reflective binary and JSON codecs and the generated struct now use a list of `Other.ItemsEntry`. The code generator compares the containing message by its short name, so it still takes a regular message for the entry when that message is named like the entry and declared in another message, or in a package, whose last name segment is the same short name.

- **`buffa-build` names a `.proto` file by the first include directory that contains it, as protoc does** (#536). It used the longest matching include, so with `includes(["proto", "proto/vendor"])` the file `proto/vendor/ext.proto` was looked up as `ext.proto` while protoc's descriptor set names it `vendor/ext.proto`, and generation failed with `FileNotFound`. On Windows the name now uses `/` separators, as protoc's does.

- **Reflection reads an absent enum field as the enum's first declared value** (#535). `ReflectMessage::get` returned 0 for an unset `optional` enum field or an inactive oneof member, both through `DynamicMessage` and through generated vtable reflection. For a proto2 enum whose first value is nonzero (`enum E { A = 5; B = 6; }`), 0 is a number the enum does not declare; protobuf C++ and protobuf-go return 5. Encoded bytes and JSON output are unchanged, because an absent field is not written. A default declared on an `optional` field (`[default = B]`) is still ignored by reflection: `DescriptorPool` does not store it.

- **`DescriptorPool` rejects a `required` label outside proto2, and a required extension** (#537). A field with `LABEL_REQUIRED` linked in a proto3 or editions file, where protoc refuses it: proto3 has no required fields, and an edition expresses them with `features.field_presence = LEGACY_REQUIRED`. It is now `PoolError::RequiredLabelOutsideProto2`. An extension that is required, by its label in proto2 or by that feature in an edition, also linked, and is now `PoolError::RequiredExtension`. A proto2 `required` field and an editions `LEGACY_REQUIRED` field of a message link as before.

- **`DescriptorPool` rejects a map entry whose fields are not exactly `key` and `value`** (#541). A message with the `map_entry` option linked as a map when it had a third field, when field 1 or 2 had another name or was `repeated` or `required`, or when the value was declared before the key; the extra or mislabelled data was then read as an ordinary map. Each is now `PoolError::MalformedMapEntry`, as protoc and protobuf-go reject them. The error text now names the map field and states the rule.

- **`DescriptorPool` rejects a oneof that has no fields** (#538). A `oneof_decl` entry that no field's `oneof_index` names linked as a oneof without members, which protoc and protobuf-go refuse. It is now `PoolError::EmptyOneof`, in every syntax and for nested messages.

- **Reflective JSON parsing accepts `null` for a wrapper message** (#539). `DynamicMessage::from_json` rejected `null` where the message itself is a wrapper (`google.protobuf.Int32Value` and the other eight): a wrapper parsed directly, and a wrapper carried as an `Any` payload (`{"@type": "type.googleapis.com/google.protobuf.Int32Value", "value": null}`). Both now produce the default wrapper, as the generated types do. A `null` wrapper field inside another message was already read as unset.

- **`DescriptorPool` rejects a packed setting on a field that cannot be packed** (#542). `packed = true` on a singular field, or on a repeated string, bytes, message or group field, linked and was ignored; it is now `PoolError::InvalidPackedOption`, as protoc rejects it. The editions spelling is checked too: a field's own `features.repeated_field_encoding` is `PoolError::InvalidRepeatedFieldEncoding` when the field is not repeated, or when the value is `PACKED` and the elements cannot be packed. A value inherited from the file or message applies to the fields it fits, and the fields of a map entry may carry the map field's value. protobuf-go ignores `packed = true` on such a field.

- **`DescriptorPool` rejects a field `json_name` that contains NUL or has the form `[x]`** (#543). A message field with a custom `json_name` such as `[x]` linked and was serialized under that key, which the reflective JSON parser reads as the key of an extension, so the message could not parse its own output. That name, and a `json_name` containing NUL on a field or an extension, are now `PoolError::InvalidJsonName`, as protoc rejects both. As in protoc, a message that sets `deprecated_legacy_json_field_conflicts` keeps the bracketed name.

- **`DescriptorPool::file_containing_symbol` finds an enum value in a file without a package** (#546). The value was indexed with a leading dot (`.STATE_READY`), so a lookup by its name returned `None`.

- **`buffa-build` creates `out_dir` before it writes the include file** (#547). When a build generated no per-package file (an empty descriptor set, or every selected package excluded) and `out_dir` did not exist, writing the include file or the shared descriptor sidecar failed with a not-found error.

- **A message named `From` or `Into`, a oneof named `from`, a message named `D` or an enum named `E` no longer breaks the generated code** (#555). The oneof `From` impls and the `with_*` setters named the `From` and `Into` traits with no path, and the generated serde impls declared generic parameters `S`, `D`, `E` and `A`, so a schema type of the same name replaced them. They are now `::core::convert::From`, `::core::convert::Into`, `__S`, `__D`, `__E` and `__A`. Checked-in generated code changes in those spellings.

- **A message or enum named after a Rust keyword, or after a primitive type that generated code uses, now generates** (#556). The Rust type gets a trailing underscore: `message type` generates `pub struct type_`, `message Self` generates `pub struct Self_`, and `message bool` generates `pub struct bool_`; the same suffix applies to `str`, `u8`, `usize`, `i32`, `i64`, `u32`, `u64`, `f32` and `f64`. Two types in one package or one message that end up with one Rust name are rejected with `CodeGenError::TypeNameConflict`. The proto name is unchanged in JSON, the text format, type URLs and reflection.

- **A message whose nested-types module name is not available now generates code that compiles** (#560). The module that holds a message's nested types is `snake_case(Name)`. It now gets a trailing underscore when a generated type in the same scope has that name (`message item` declares `pub struct item`, so its nested types are in `item_`), when the name is `self`, `super`, `crate` or `arbitrary` (`message Crate`: `crate_`), and for a top-level message when it is `oneof`. Each of these failed to compile once the message contained a nested message, a nested enum, an `extend` block or a oneof: `Arbitrary` under `generate_arbitrary` with the `arbitrary` feature on, and `Oneof` with views on. A per-type `extern_path` entry for such a message resolves its nested types to the same module.

- **`DescriptorPool` rejects a field that has the name of a oneof in its message** (#565). A message that declares `oneof kind` and a field named `kind` linked, although the two names share one scope and protoc reports the second as already defined. It is now `PoolError::DuplicateName`, which also covers a field named like the synthetic oneof of a proto3 `optional` field.

- **`DescriptorPool` rejects a `default_value` on a repeated field** (#566). A repeated field, a map field or a repeated extension with `default_value` set linked, and the value was ignored. It is now `PoolError::RepeatedFieldWithDefault`, as protoc and protobuf-go reject it.

- **`DescriptorPool` rejects a `default_value` on a message or group field** (#567). A singular message field, group or message-typed extension with `default_value` set linked, and the value was ignored. It is now `PoolError::MessageFieldWithDefault`, as protoc and protobuf-go reject it.

- **`DescriptorPool` rejects a `default_value` where the syntax has no explicit defaults** (#568). A proto3 field or extension with `default_value` set linked, and so did an editions field whose presence resolves to `IMPLICIT`; protoc refuses both. An extension always has presence, so the editions rule leaves it alone. The proto3 case is now `PoolError::Proto3FieldWithDefault` and the editions case `PoolError::ImplicitPresenceFieldWithDefault`. The proto3 rule also covers `optional` fields and oneof members, as protoc's does; protobuf-go accepts a default on those two.

- **A quoted JSON integer with a long significand and a negative exponent parses when its value is in range** (#569). `"1000000000000000000000000000000000000000e-39"` is 1, and was rejected because the 40-digit significand overflowed the exact parser. Trailing zeros of the significand now move into the exponent first. This is the quoted form; an unquoted number still goes through `f64`.

- **A `required bytes` field with a declared default compiles under `use_bytes_type()` and custom bytes types** (#570). For `required bytes token = 1 [default = "abc"]`, the generated `Default` impl and `clear()` built the default as a `Vec<u8>` whatever the field's Rust type, so the generated code failed with a type mismatch (E0308) when the field was `bytes::Bytes` or a `bytes_type` of your own. The default now converts through `From<Vec<u8>>`, which `ProtoBytes` requires. A `string` field that is generated as bytes gets the same conversion.

- **`repeated` and `map` fields of 32-bit integers accept every ProtoJSON number form** (#572). Generated code parsed `repeated int32`, `map<string, int32>` and the other 32-bit integer collections (`uint32`, `sint32`, `fixed32`, `sfixed32`) with derived serde, which takes only a JSON number without a fraction or exponent: `["1"]`, `[1.0]` and `[1e0]` were rejected. Singular, `optional` and oneof fields, the reflective parser and protobuf-go accept those forms, and the collections now do too, through the helpers that 64-bit collections use. The cost is on parsing a map with a string key and a 32-bit integer value: each key is now read as a `String` and then converted to the key type, as for a map with a 64-bit value.

- **An empty `bytes` field at the end of a `Bytes` input keeps the input allocated** (#509). `decode_bytes_to_bytes`, which generated `bytes::Bytes` fields call, split zero bytes off the exhausted input and got back a handle to the whole buffer, so the buffer lived as long as the empty field. An empty field is now a fresh empty `Bytes`.

- **The generated `Any` JSON parser requires the `value` key for a well-known type** (#575). `{"@type": "type.googleapis.com/google.protobuf.BoolValue"}` parsed as a `BoolValue` of `false`, and the same input for `google.protobuf.Value` as a null value, because a missing `value` was read as `null`. It is now an error, as in the reflective parser and in protobuf-go, so input that omits the key no longer parses. An explicit `"value": null` keeps its meaning, and a message without a special JSON mapping, `Empty` included, still needs no `value` key.

- **A singular string extension whose newest record is not valid UTF-8 reads as absent** (#576). `ExtensionSet::extension` returned the value of an older valid record at the same field number. It now returns `None`, as its documentation says for malformed data, and `extension_or_default` returns the declared default. Serializing such a message to JSON fails with `no value present` where it printed the older value. Records with another wire type are skipped as before.

- **`#[derive(MapStorage)]` accepts a newtype with a lifetime parameter named `'a`** (#578). The generated `storage_iter` declared a lifetime `'a` of its own, so `struct Borrowed<'a, K, V>(HashMap<K, V, Hasher<'a>>)` failed with E0496. The method's lifetime is now `'__buffa_iter`. Names that start with `__buffa` or `__Buffa` are reserved for the code the remote derives generate, and the crate documentation now says so.

- **An implicit-presence `float` or `double` field holding `-0.0` is written to JSON and reported as set by generated reflection** (#577). An implicit-presence field (a proto3 field without `optional`, or an editions field with `field_presence = IMPLICIT`) is omitted from JSON only at its default, and for a floating-point field the default is `+0.0` alone. The predicates that the generated `Serialize` impls of messages and views call, `json_helpers::skip_if::is_zero_f32` and `is_zero_f64`, compared the value with `0.0`, so `-0.0` was omitted and a JSON round trip turned it into `+0.0`; vtable-mode `ReflectMessage::has` and `for_each_set` reported the field unset for the same reason. The predicates and the reflection code now compare the bit pattern, as the binary and text encoders and `DynamicMessage` already did, and as protobuf-go and C++ do.
  JSON output changes only for a message holding `-0.0` in such a field: `{}` becomes `{"ratio":-0.0}`. Output for `+0.0`, for `optional` fields, and for repeated and map elements is unchanged. Arithmetic can produce `-0.0` (`-1.0 * 0.0`, negating `0.0`, a negative value that rounds to zero), so a golden file can change for a computed field; store `x + 0.0` where the sign carries no meaning. The JSON change is in the runtime, so it reaches code generated by an earlier release without regenerating. The reflection change needs regenerated code; it also covers `FloatValue` and `DoubleValue` in `buffa-types`.

- **`DescriptorPool` rejects extension ranges above the maximum field number** (#598). An exclusive range end above `MAX_FIELD_NUMBER + 1` now returns `PoolError::ExtensionRangeEndTooLarge`, matching `protoc`. Messages with `message_set_wire_format` enabled keep their larger ranges.

- **`protoc-gen-buffa-packaging` accepts whitespace around option keys** (#664).
  An option written as `filter = services` was rejected as an unknown plugin option, while `protoc-gen-buffa` accepts the same spelling. The packaging plugin trims each key before matching it, so one `opt:` list works for both plugins.

- **`DescriptorPool` rejects an extension range in a proto3 message** (#589). A `syntax = "proto3"` message with an `extension_range` entry linked, which protoc and protobuf-go refuse. It is now `PoolError::ExtensionRangeInProto3`, which names the message, for nested messages too. proto2 and editions messages keep their extension ranges.

- **`buffa-build` names a `.proto` file as protoc does when a path has `.` components or the includes overlap** (#580). The descriptor name was computed by stripping the raw include prefix, so `files(["./proto/a.proto"])` with `includes(["proto"])` or an include written `./proto` gave a name protoc never emits, and generation failed with `FileNotFound` after protoc had succeeded. Paths are now normalized lexically, as protoc's are: `.` components are dropped, `..` is kept, and symlinks are left unresolved. An include of `.` contains every relative path, so listed first it names `proto/a.proto` in full. An include that would leave `..` in the name is skipped in favour of the next one.

- **`DescriptorPool` rejects overlapping reserved ranges** (#581). Two `reserved` ranges of one message, or of one enum, that share a number used to link and were merged into one; protoc and protobuf-go reject them. The pool now returns `PoolError::OverlappingMessageReservedRange` or `PoolError::OverlappingEnumReservedRange`, each carrying both ranges: the later-declared one in `start`/`end`, the earlier one in `other_start`/`other_end`. Adjacent ranges (`reserved 1 to 4, 5 to 9;`) still link. Only a hand-built or synthesized descriptor set can hold overlapping reserved ranges, since protoc refuses to emit one.

- **Text format keeps the elements of a repeated message or group extension apart** (#584). For a repeated extension whose elements are messages or groups, the text encoder merged every element into one message and printed only that, and the decoder rejected the list form `[pkg.ext]: [{..}, {..}]`. Each element is now printed as its own `[pkg.ext] { .. }` entry, as C++ and Go print them, and the decoder accepts the list form as well as one entry per element. Binary and JSON already kept the elements apart. Text output for such an extension with two or more elements changes, so golden files that hold the merged form need updating.
  The fix is in generated code: regenerate any crate that declares such an extension with `generate_text` enabled. Until then it keeps printing the merged message and rejecting the list form. Regenerated code needs this release of `buffa`, because it calls four new functions in `type_registry` (`repeated_message_encode_text`, `repeated_group_encode_text`, `repeated_message_merge_text`, `repeated_group_merge_text`) and does not compile against an earlier one. Code generated by an earlier release reads the per-element output as separate elements. The one output it rejects is `[pkg.ext]: []`, which the new encoder writes when the message holds records at the extension's number and every one fails to decode as the element type; earlier releases printed `[pkg.ext] {}` there, which read back as one empty element.

- **A `null` element in a `repeated` closed-enum field, or a `null` value in a closed-enum map, is a JSON parse error** (#594). For a closed enum (proto2, or `enum_type = CLOSED` in editions), `{"tiers": [null]}` parsed as a list that held the enum's default value. It is now an error with `ignore_unknown_enum_values` on or off, so a sender that puts `null` inside such a list or map gets a parse error. A `null` in place of the whole list or map still reads as empty, and an `optional` field set to `null` is still unset.

- **`DescriptorPool` rejects map entries with nested declarations** (#595). A message with the `map_entry` option could contain nested messages, enums, extension ranges, or extension declarations and still link as a map. These entries now return `PoolError::MalformedMapEntry`, matching protoc.

- **`DescriptorPool` rejects a singular enum field with implicit presence whose enum is closed** (#609). Such a field linked. It is a field of an editions file whose `features.field_presence` resolves to `IMPLICIT`, which protoc rejects with "Implicit presence enum fields must always be open." A map whose value type is a closed enum is rejected the same way when its entry has implicit presence, and the error names the `value` field of the entry message. Recent versions of buf accept such a map, and generated `reflect()` now panics for it. The rejection is the new `PoolError::ImplicitPresenceClosedEnum` variant.
  Repeated fields, oneof members and extensions of an editions file that name a closed enum are valid and link as before. A proto3 file is held to a wider rule: every field and extension that names a closed enum is rejected as `PoolError::Proto3ClosedEnumField` (#695).

- **Reject group fields in proto3 descriptor files.** (#596) `DescriptorPool` now returns `PoolError::GroupFieldInProto3` for fields and extensions with `TYPE_GROUP`, matching protoc. Proto2 groups and editions delimited message fields still link.

- **`DescriptorPool` rejects a field or oneof whose full name is the full name of another symbol** (#597). A message whose field or oneof was named like one of its nested messages or enums, a value of one of its nested enums, or an extension declared in its scope linked, although those names share one scope and protoc reports the second as already defined. Each case is `PoolError::DuplicateName`, for proto2, proto3 and editions files alike.

- **`DescriptorPool` rejects a MessageSet message that declares fields** (#599). A message with `message_set_wire_format = true` and an ordinary field linked, although a MessageSet holds extensions only and protoc reports "MessageSets cannot have fields, only extensions." It is `PoolError::MessageSetWithFields`, for top-level and nested messages. A MessageSet with extension ranges and no fields links as before.

- **`DescriptorPool` rejects an extension of a MessageSet that is not an optional message** (#600). An extension of a message with `message_set_wire_format = true` linked whatever its type and label, although protoc reports "Extensions of MessageSets must be optional messages." A scalar, enum, group or repeated extension of a MessageSet is rejected, and so is a message extension in an editions file whose `features.message_encoding` resolves to `DELIMITED`. Only hand-built or synthesized descriptor sets can reach this, because protoc rejects the file. The rejection is the new `PoolError::InvalidMessageSetExtension` variant, which names the extension.

- **`DescriptorPool` rejects a map whose enum value type does not declare zero as its first value** (#601). A `map<K, E>` field linked when the first value of `E` was nonzero, which a closed enum allows for an ordinary field. protoc reports "Enum value in map must define 0 as the first value." in every syntax. The enum is checked wherever it is declared: after the map, in another file of the set, or in a file already in the pool. buf accepts such a file, and generated `reflect()` now panics for it until the enum starts at zero. The rejection is the new `PoolError::MapEnumFirstValueNotZero` variant, which names the map field, the enum and its first number.

- **`DescriptorPool` rejects a proto3 message that sets `message_set_wire_format`** (#602). A message in a proto3 file with the option set and no extension range linked, although proto3 has no MessageSet and protoc reports "MessageSet is not supported in proto3." The rejection is the new `PoolError::MessageSetInProto3` variant; a proto3 message that also declares an extension range is still `PoolError::ExtensionRangeInProto3`. The rule applies to proto3 files only, as in protoc. Only hand-built or synthesized descriptor sets can reach this, because protoc rejects the file.

- **`buffa_build::Config::compile` rejects a path-qualified `include_file` with `shared_descriptor_pool`, and with an explicit `out_dir`** (#611).
  The shared pool's sidecar is named after the include file's stem alone and written at the output root. In `$OUT_DIR` mode, `a/gen.rs` and `b/gen.rs` from two `compile` calls therefore shared one sidecar, and one tree read the other's descriptors; the documented bare-file-name requirement is enforced, so a single nested include file with the shared pool, which built, is rejected too. With an explicit `out_dir` the include file names the package files by paths relative to itself, so `.out_dir("src/gen").include_file("nested/mod.rs")` wrote an include file whose `include!` paths did not resolve, with the shared pool on or off; `compile` returns an error for that as well. In both cases the rule is a bare file name, optionally after `./`, so an absolute path into `out_dir` and `sub/../mod.rs`, which named a file in `out_dir` and worked, are rejected too: pass the file name. In `$OUT_DIR` mode without the shared pool a nested include file is accepted as before, and `compile` creates its directory.

- **`extension()` on a repeated message or group extension stops at an element-memory budget and returns the elements decoded before it** (#613). Each element is charged its `size_of` against a budget before it is built, as the generated decoder charges a repeated message field, and one budget covers every record of the extension together with what the elements allocate inside. Before, only the allocations inside each element were charged, so a list of empty messages could grow the returned `Vec` past the limit. The getter has no error channel, so a list that exceeds the budget comes back shorter instead of failing: the getter stops at the first element that exceeds the budget. To detect that, use `extension_with_options` (#927). The budget is 32 bytes for each encoded byte of the records, but at least `DEFAULT_ELEMENT_MEMORY_LIMIT` (32 MiB) and at most 256 MiB. It does not depend on the `DecodeOptions` that decoded the carrier. A malformed element is skipped, as before. A charge is never refunded, also for a skipped element, so the budget bounds the element storage that one call builds; the contents of strings and bytes are outside it.

- **Text format requires the `:` before an empty list on a repeated scalar field** (#614). `tags []` parsed for a repeated field of a scalar, enum, string or bytes type, although the C++ and Go parsers require the colon before any value of such a field, the empty list included; #527 added the check for a list that has elements. It is now an `UnexpectedToken` error at the `[`, so input that omits the colon there no longer parses. `addresses []` on a repeated message field and `stock []` on a map field need no colon, as before.
  The check is in generated code: regenerate any crate built with `generate_text` to get it. Regenerated code needs this release of `buffa`, because it calls the new `TextDecoder::read_repeated_scalar_into`: against an earlier `buffa` it fails to compile with ``no method named `read_repeated_scalar_into` found`` (E0599). Code generated by an earlier release, and a hand-written `TextFormat` impl that calls `read_repeated_into`, keep accepting `tags []`; a hand-written impl gets the check by calling `read_repeated_scalar_into` for its scalar fields.

- **The generated `Any` JSON parser rejects a key beside `@type` and `value` when the payload is a well-known type** (#654). `{"@type": "type.googleapis.com/google.protobuf.Duration", "value": "1.5s", "extra": true}` parsed, and `extra` was dropped. It is now an error that names the key, for a bare `@type` name too and whether or not the surrounding message ignores unknown keys, so a sender of such a key gets a parse error. The protobuf C++ parser rejects the key in every mode; protobuf-go rejects it unless `DiscardUnknown` is set.

- **`generate_module_tree` writes each `include!` path as an escaped string literal** (#653).
  A file name or `IncludeMode::Relative` prefix that contains a quote, a backslash or a control character produced a module tree that was not valid Rust. `buffa-build` and the plugins pass package-derived file names, so their output is unchanged; the fix affects direct callers of `generate_module_tree`.

- **`DescriptorPool` reports file-level extension errors without a leading dot when the declaring file has no package** (#639). Errors raised while linking the extension's field now name it `flag` instead of `.flag`, matching its registration name. Qualified names for packaged and nested fields, extension registration, and lookups are unchanged.

- **A JSON `Duration` with a decimal point and no fraction digits, such as `"1.s"`, is an error** (#665). `"1.s"` parsed as one second, because an empty fraction was read as zero nanoseconds. A decimal point must be followed by 1 to 9 digits, as in `"1.0s"`, in the generated and the reflective parser alike, so a sender of `"1.s"` gets a parse error. The protobuf C++ JSON parser rejects the form as well; protobuf-go accepts it.

- **Extension constants carry their proto source comments** (#666).
  A comment on a file-level or message-nested `extend` field was dropped from the generated code. The generated `Extension` const has the proto comment as its doc comment, followed by the generated summary line.

- **Text output of unknown fields stops descending into nested groups at `RECURSION_LIMIT`** (#667). `TextEncoder::write_unknown_fields` recursed into every unknown group without a depth check, and `UnknownFields::push` can build groups nested deeper than a decode allows, so the printer followed such a tree to its full depth. It now follows at most `RECURSION_LIMIT` (100) nested groups. A group nested past that depth is written with an empty body, so the text omits what is under it and the group reads the same as an empty one. Only unknown-field output is affected, which `emit_unknown(true)` turns on and which is debug output.

- **`DynamicMessage::merge` keeps the known values of a packed closed-enum list that it read before a decode error** (#670). When a packed record of a repeated closed-enum field failed part-way, for example on a truncated varint, the reflective decoder dropped the known values it had already read from that record, while the unknown values from the same record stayed in the unknown fields. Each known value is now stored as it is read, which is what the reflective decoder does for every other packed field. The contents of a message after a failed merge are not part of the documented contract; the change makes the closed-enum path agree with its siblings.

- **The `jiff` and `chrono` conversion docs give the valid `Timestamp` and `Duration` ranges as the protobuf spec states them** (#673). The `From<jiff::Timestamp>` docs said that every `jiff::Timestamp` fits the proto range and attributed the limit of years 0001–9999 to the JSON mapping. `timestamp.proto` sets that limit for the type, and jiff reaches back to about year -9999, so an instant before year 0001 converts to a `Timestamp` outside the valid range. The `TryFrom<&Timestamp> for jiff::Timestamp` docs give the jiff range: it ends at `9999-12-30T22:00:00.999999999Z`, about 26 hours before the last valid `Timestamp`, so a valid `Timestamp` in the last 26 hours of year 9999 returns `TimestampError::Overflow`. The conversions behave as before.

- **Code generation rejects two inputs that map to one output file, with `CodeGenError::OutputFileNameConflict`** (#676).
  A content file is named after its `.proto` path with `/` replaced by `.`, so `foo/bar.proto` and `foo.bar.proto` both produced `foo.bar.rs`, and `foo/mod.proto` in package `foo` produced the same `foo.mod.rs` as the package's module file; `buffa-build` wrote one over the other. `generate` returns an error that names the output path and both inputs. Output under `file_per_package` has no per-proto files and is unaffected. A file listed twice in `files_to_generate` is generated once.

- **`protoc-gen-buffa` and `buffa-build` reject a malformed `extern_path` proto name** (#677).
  A name with an empty segment (`.my..common`) or with a segment that is not a protobuf identifier (`.my.common-name`) was accepted and matched no type, so the mapping was silently unused. The plugin reports it as an option error and `buffa_build::Config::compile` returns an error; both quote the name as given, and say either that it has an empty segment or which segment is not an identifier. One trailing dot is ignored, so `.my.common.` maps the package `my.common`, and surrounding whitespace is trimmed. In `buffa-build`, `extern_path("", ...)` used to gain a leading dot and become the `.` catch-all; it is an error, so write `"."` for the catch-all. Both front ends call the new `buffa_codegen::normalize_extern_path_proto_name`.

- **A refused `Any` JSON expansion leaves the nesting depth counter unchanged** (#680). JSON serialization refuses to expand an `Any` nested more than `MAX_ANY_EXPANSION_DEPTH` levels deep, and that refusal decremented the depth counter although it had not incremented it. With `std` the counter is per thread and the refusal ends the serialization with an error, so the miscount stayed inside the failing call. Without `std` the counter is shared by the whole process, so each refusal let a serialization running on another thread expand one level past the cap.

- **`DescriptorPool` rejects oneofs whose member fields are not declared consecutively** (#636). Hand-built or synthesized descriptors with another field separating the members now fail with `PoolError::NonconsecutiveOneofFields`, matching protoc. Only declaration order matters; adjacent members with nonconsecutive or unsorted field numbers remain valid.

- **descriptor: `FieldDescriptor::presence()` reports `Explicit` for a singular extension and `LegacyRequired` for an editions `LEGACY_REQUIRED` message field** (#632).
  A singular scalar or enum extension in a proto3 file, or in an editions file whose features resolve to implicit presence, took the file's presence and reported `Implicit`, so `DynamicMessage` treated an extension set to its default value as absent and skipped it on encode. An editions message field with `features.field_presence = LEGACY_REQUIRED` hit the singular-message arm first and reported `Explicit` while the same feature on a scalar reported `LegacyRequired`. Every singular extension now has explicit presence, as in protoc, and the required check runs ahead of the message arm.

- **codegen: two members of one oneof whose Rust variant names collide are rejected with `CodeGenError::OneofVariantNameConflict`** (#690, closes #622).
  The PascalCase conversion of a member name is lossy, so `foo` and `foo_`, `foo_bar` and `foo__bar`, or `self` and `self_` in one oneof produced a duplicate enum variant, and generation succeeded while the consumer's build failed with E0428 in generated code. Code generation now rejects the message with an error that names the message, the oneof, both members and the shared variant name, as it already did for two sibling oneofs with one enum name.

- **An unknown enum name in JSON is reported as `invalid value: string "X", expected a known enum variant name` on every path** (#645). `EnumValue<E>`, the generated `Deserialize` of every enum and the `closed_enum` / `opt_closed_enum` / `repeated_closed_enum` / `map_closed_enum` helpers reported it as "unknown variant `X`, there are no variants", which is false: the expected-variant list passed to serde was empty. The reflective parser said `unknown enum value "X"`. All of them now use the wording `proto_enum` already produced.

- **`buffa-remote-derive`: a constant or const generic named `iter`, `v`, `s`, `payload`, `value`, `key` or `u` no longer breaks the derives** (#693). The generated methods bound parameters with those names, and an identifier pattern that names a constant in scope is a constant pattern, so `#[derive(ProtoList)]` on `struct L<T, const iter: usize>(Vec<T>)`, or any derive beside a `const v: u8`, failed with E0308 inside the derive. A static, unit struct or tuple struct with one of those names failed the same way. Every name the generated impls bind now starts with `__buffa_`, like the derives' other generated names. A one-segment override path such as `new = value` or `insert = key` now calls the function of that name instead of resolving to a generated parameter.

- **`DescriptorPool` rejects a proto3 extension of a message that is not an options message, and a proto3 field or extension that names a closed enum** (#695). The pool linked both kinds of file without an error. protoc allows an `extend` block in a proto3 file only for the nine options messages of `descriptor.proto`, in package `google.protobuf` or `proto2`. An extension of any other message is the new `PoolError::Proto3ExtensionTargetNotOptions`, which names the extension and its extendee.
  protoc also rejects every field and extension of a proto3 file whose enum is closed, as every enum of a proto2 file is. The pool reports one as the new `PoolError::Proto3ClosedEnumField`, which names the field and the enum; for a map it names the `value` field of the entry message.
  Only hand-built or synthesized descriptor sets can reach either rule, because protoc rejects the file. A test fixture that declares an extension in a proto3 file must extend one of the nine options messages, or declare the extension in a proto2 or editions file. Proto2 and editions files link as before.

- **`DynamicMessage` parses a `google.protobuf.Any` from JSON without the `std` feature** (#696, closes #644). In a build of `buffa-descriptor` without `std`, the reflective JSON parser (`DynamicMessage::from_json` and its siblings) failed on any `Any` value with ``Any JSON deserialization requires the `std` feature``, although the parser needs only `alloc`. It now parses `Any` in that configuration as it does with `std`.

- **A repeated enum field with a custom `repeated_type` compiles under `generate_json(true)`** (#714, closes #628). The `repeated_enum` and `repeated_closed_enum` JSON helpers returned a `Vec`, so a field typed `CustomList<EnumValue<E>>` or `CustomList<E>` failed with E0308. They now return any collection that is `From<Vec<_>>`, as `proto_seq` does, so a `Vec` field is unchanged. Code that names their type parameters with a turbofish now passes the collection type as well: `repeated_enum::deserialize::<E, Vec<_>, _>`.

- **A message with two fields that share a field number is a codegen error** (#716, closes #706).
  protoc rejects such a message, but a descriptor built in code or edited after protoc can have one, and codegen accepted it. The generated crate compiled, with an `unreachable_patterns` warning in the decoder, and lost data: both fields were written with one field number and every record with that number was decoded into one of them, so with two `int32` fields `{a: 5, b: 7}` came back as `{a: 7, b: 0}`. `buffa_build::Config::compile`, the plugin and `buffa_codegen::generate` now fail with the new `CodeGenError::DuplicateFieldNumber`, which names the message, both fields and the number, whichever codec is selected. A hand-built descriptor or test fixture must give each field of a message its own number. Files that are only imported, and packages under `exclude_package`, are not checked. `DescriptorPool` already rejected the same descriptor (#626 covers the other descriptors that codegen accepts and the pool rejects).

- **`apply_companions` writes each companion name into the stitcher as an escaped string literal, and rejects a name with `/` or `\` in release builds too** (#718, closes #708). The name went into `include!("…")` unescaped, so a name with a `"` gave a stitcher that did not compile or named a different file, and the only check on the name was a `debug_assert!`, which the release build of a code generator skips. The `include!` is now written with an escaped literal, as at buffa's own include sites. A name that contains `/` or `\`, or that is empty, `.` or `..`, panics in every build, before any output is changed; a generator that used such a name in a release build should switch to a bare name such as `<stem>.__myplugin.rs`.

- **`buffa-remote-derive`: a type or alias named `str`, `u8` or `usize`, or a trait in scope with a by-value `to_str` or `as_slice` method for `WirePayload`, no longer breaks the derives or changes what `from_wire` reads** (#719, closes #707). The expansions spelled those primitive types without a path, so an item of that name in scope at the derive took their place, and `#[derive(MapStorage)]` beside `type usize = u32;` failed inside the derive with E0053. The `from_wire` of `ProtoString` and `ProtoBytes` called `WirePayload::to_str` and `WirePayload::as_slice` with method-call syntax, which finds a by-value trait method of the same name before the inherent `&self` one, so such a trait in scope made `from_wire` call it instead of reading the payload. The expansions now name `::core::primitive::str`, `::core::primitive::u8` and `::core::primitive::usize`, and call both `WirePayload` methods by path.

- **`DescriptorPool` rejects a map entry message used as the type of anything but its map field** (#720, closes #637). A message with `map_entry = true` can be the type of one field only: a repeated message field of the message the entry is nested in, whose name gives the entry's name. The entry of field `foo_bar` must be `FooBarEntry`: drop each `_`, upper-case the first character and each character that followed a `_`, keep the case of the rest, and append `Entry`. Every other field or group whose type is a map entry fails with the new `PoolError::InvalidMapEntryUse`, which carries the entry name a map field of that name requires. Before, the pool did not compare the names, so a second repeated field of an entry's type linked as a second map, and a singular field or a field of another message linked as an ordinary message field.
  protoc rejects these fields. The one that protobuf 33.5 still accepts when it builds a descriptor, a repeated group named for its entry, cannot be written in a `.proto` file. So only hand-built or synthesized descriptor sets are affected. One such shape linked as a working map before: an entry nested in the right message under another name (field `f1`, entry `E1`). Rename the entry, or clear `map_entry` on a message that is not a map's entry. `buffa-codegen` does not check the entry name, so it still generates a map field for such a set, and with `generate_reflection` the generated `descriptor_pool()` then panics on first use (#626 covers the descriptors that codegen accepts and the pool rejects).
  An extension whose type is a map entry fails with the new `PoolError::ExtensionWithMapEntryType`. One shape that protoc compiles is rejected too, so this rule can affect a protoc-built set loaded at runtime: `extend Holder { repeated Holder.EntriesEntry entries = 100; }`, which protoc treats as a map and the pool linked as a list of entry messages before. Give such an extension an ordinary message type with `key = 1` and `value = 2`, which has the same wire form. Generated code never supported the shape: the code `buffa-codegen` emits for it names the entry's struct, which is not generated.

- **The vtable-mode `ReflectMessage::has` of a generated owned message reports a `required` scalar, string, bytes or enum field as set when it holds its type's default value** (#721, closes #627). The owned message stores such a field as a bare value and always encodes it, but its generated `has` applied the implicit-presence test, so `x = 0.0`, `n = 0` or `s = ""` reported the field unset, and the generated `for_each_set` skipped a field the encoder writes. `has` now returns `true` for these fields, proto2 `required` and editions `LEGACY_REQUIRED` alike, as the `DynamicMessage` from `to_dynamic()` and `ReflectMode::Bridge` already did. A `required` message field still reports `MessageField::is_set`, and the view still reports wire presence; the `ReflectMessage::has` docs now say so.

- **Codegen infers the type of a field or extension that has `type_name` set and `type` unset, instead of generating it as an `f64`** (#722, closes #625). `FieldDescriptorProto.type` need not be set when `type_name` is, and `buffa_build::Config::descriptor_set` and `descriptor_set_bytes` accept a set built by a tool that leaves it out, but codegen read the unset `type` as `TYPE_DOUBLE`: such a message field generated an `f64` with fixed64 encoding, with no error. `generate` now sets `TYPE_MESSAGE` or `TYPE_ENUM` from the message or enum that the fully qualified `type_name` names, as protoc and `DescriptorPool` do, before feature overrides and generation read it, and the shared descriptor set from `encode_descriptor_set` carries the same types. When the name is not fully qualified or matches neither, `generate` returns a `CodeGenError::Other` naming the field. A set in which every field has its `type`, which is all protoc output, generates as before.

- **Document the protobuf year-range behavior of conversions between `Timestamp` and `SystemTime`.** (#724)

- **`DurationError` names `core::time::Duration` in its negative-duration message.** (#728) The conversion is available without `std`, so the message no longer incorrectly refers to `std::time::Duration`.

- **`box_type_in` and `unbox_oneof_in` rules that match nothing now warn** (#619). A `CodeGenConfig::pointer_fields` or `CodeGenConfig::unboxed_oneof_fields` rule that matches no generated field or oneof variant now produces `CodeGenWarning::FieldTypeRuleMatchedNothing`, as the other field-type rule lists already did. Both lists address a oneof variant as `.pkg.Msg.oneof.member`, so a rule written as the member's field path (`.pkg.Msg.member`) is reported too.

- **The generated `TYPE_URL` doc points at `Any::pack_message` and `Any::unpack_message`** (#736, closes #621). It named only `Any::pack` and `Any::unpack_if`, the forms that take the URL as an argument, and `unpack_if` compares the whole URL, prefix included, so `any.unpack_if::<Msg>(Msg::TYPE_URL)` returns `Ok(None)` for a `Msg` packed under another prefix. The doc now names `pack_message`, which packs under the type URL, and `unpack_message`, which matches the message's full name under any prefix, ahead of `pack` and `unpack_if`, and says the const equals `MessageName::TYPE_URL`.

- **Failed textproto lookahead no longer advances the tokenizer state.** (#740) When an invalid token followed whitespace, a comment, comma, or semicolon, `Tokenizer::peek()` could consume the preceding input before returning an error. Peeking now restores its cursor, nesting depth, and parser state on both success and failure, so retrying or calling `read()` sees the original input.

- **Conformance runner detects truncated request length headers.** (#745) A clean EOF still ends the input stream, but receiving only one to three bytes of a four-byte header now reports an input error instead of silently skipping a request.

- **A MessageSet message that does not preserve unknown fields is a codegen error instead of generated code that does not compile** (#623). A MessageSet stores its items only as unknown fields, so with `allow_message_set(true)` and unknown-field preservation off for the message, its generated `compute_size`, `write_to` and `merge_field` named a `__buffa_unknown_fields` field the struct did not have (and `write_to` wrote to `buf` while its parameter was `_buf`). Codegen now returns `CodeGenError::MessageSetWithoutUnknownFields` naming the message; turn preservation on for it, for example with `preserve_unknown_fields_in(&[".pkg.MySet"])` when it is off globally.

- **Textproto errors report the correct column with a leading UTF-8 BOM.** (#755) The tokenizer skipped the BOM when reading the file, but its diagnostic positions counted it as a visible column.

- **Conformance request parser rejects oversized length-delimited fields.** (#754) The declared protobuf length is checked against the remaining bytes before converting to usize, preventing wrapped lengths from accepting malformed requests on 32-bit platforms.

- **DescriptorPool rejects unsupported protobuf editions** (#634). Unrecognized and reserved edition values now return UnsupportedEdition instead of silently using the edition 2023 feature defaults. Edition 2026, which has the same runtime defaults, still links.

- **`buffa-codegen`: accept pre-escaped raw identifiers in Rust type paths.** (#768) A valid path segment such as `r#type` in an `extern_path` mapping no longer panics during tokenization; unescaped keywords continue to be escaped automatically.

- **Correct the `skip_field` documentation for protobuf groups** (#769). It already skips well-formed group fields, rejects malformed delimiters, and enforces the recursion limit. The error description incorrectly claimed group fields were unsupported.

- **`DescriptorPool` rejects misplaced features and legacy syntax in editions files** (#800, part of #633). The pool linked these editions files, which protoc rejects, without an error. Each case is a new `PoolError` variant that names the field or file. A group field is `PoolError::GroupFieldInEditions`: editions declare a message field with `features.message_encoding = DELIMITED` instead. A group field that also has this feature links, because some gRPC reflection servers send one. The `packed` option, set to either value, is `PoolError::PackedOptionInEditions`: editions spell `packed = true` as `features.repeated_field_encoding = PACKED`, the edition default, and `packed = false` as `EXPANDED`. `PoolError::InvalidFieldPresence` is `features.field_presence` set on a oneof member, a repeated or map field or an extension, or set to `IMPLICIT` on a message field; an extension set to `LEGACY_REQUIRED` still reports `PoolError::RequiredExtension`. `PoolError::InvalidUtf8Validation` is `features.utf8_validation` on a field that is neither a string field nor a map with a string key or value. `PoolError::InvalidMessageEncoding` is `features.message_encoding` on a map field or on a field that is not a message field. `PoolError::LegacyRequiredFileDefault` is `features.field_presence = LEGACY_REQUIRED` in the file's own options.
  As in protoc, a field rule counts only a feature that the field sets itself, so a file default applies to the fields it fits and passes over the rest. A field rule also skips the `key` and `value` fields of a map entry, which carry a copy of the map field's features. The rules apply to edition 2023 and later; like protoc, the pool does not apply them to a file with syntax `editions` and an earlier edition.
  protoc rejects each of these files, so only hand-built or synthesized descriptor sets are affected. `buffa-codegen` does not apply these rules, so with `generate_reflection` the generated `descriptor_pool()` panics on first use for such a set (#626 covers the descriptors that codegen accepts and the pool rejects).

- **`extension_or_default` returns a closed enum's first value for an extension that declares no default** (#801). A singular extension of a closed enum (any proto2 enum, or an editions enum with `enum_type = CLOSED`) without `[default = ...]` read as 0 when absent, and 0 need not be a value of the enum: for `enum Level { LOW = 1; HIGH = 2; }` it is not. Generated code now gives such an extension the enum's first declared value as its default, the number an unset field of that enum already reads as. Extensions of open enums, whose first value is always 0, and repeated extensions are unchanged, and `extension()` still returns `None` for an absent extension.

- **Textproto writes an editions DELIMITED field under its type name only when the field is group-like, that is when its name is the lowercased type name and the type is nested in the field's message** (#805). A DELIMITED field whose name was the lowercased name of its type, such as `Payload payload = 1`, was written as `Payload { ... }` whatever the scope of `Payload`. C++ and protobuf-go treat a field as group-like, and use the type name, only when the type is also nested in the field's own message, so for a top-level, sibling-nested or imported type they write `payload { ... }` and reject `Payload` as an unknown field, and could not read what buffa wrote. Generated code now uses the same rule, and its parser accepts the type name only for a group-like field, as theirs do. Proto2 groups are unaffected. To read text that an earlier version wrote, generate with the `text_accept_delimited_type_names` option.

- **Generated JSON writes a `google.protobuf.NullValue` field as `null` outside a oneof too, and `null` sets an optional one** (#806). `optional`, `required`, repeated and map fields of type `NullValue` wrote the enum name `"NULL_VALUE"` in owned and view serialization, an implicit-presence field holding an unknown number wrote the number, and `{"f": null}` left an explicit-presence field unset, so the value was lost on the next binary encode. Only oneof members and extensions followed ProtoJSON, which writes every `NullValue` as `null` and reads `null` as a present `NULL_VALUE`. Generated code and `DynamicMessage` now agree for all field shapes. The parse side still accepts `"NULL_VALUE"` and `0`. Codegen routes these fields through new `json_helpers` modules (`null_value`, `opt_null_value`, `repeated_null_value`, `map_null_value` and `bytes_key_null_value_map`), so code generated by this version needs a matching `buffa`.

- **Views give a missing required field its declared `[default = ...]`, as owned messages do** (#807).
  The owned struct of a message with a proto2 `required` or editions `LEGACY_REQUIRED` field that declares a default starts from that default, so `Message::decode` of input without the field returns it. The eager and lazy views derived `Default` instead and held the type's zero value: `0`, `false`, `""`, empty bytes or the enum's first value. So for one input the view, the view's re-encoding, its JSON and `to_owned_message()` all disagreed with `Message::decode`. With `required int32 count = 1 [default = 42]` and an empty buffer, owned decode gave `count: 42` while `decode_view(..).to_owned_message()` gave `count: 0`, and re-encoding the view wrote `0` onto the wire. Generated views now start from the same declared defaults, and `FooView::default()` returns them too.

- **`DescriptorPool` resolves a type name without a leading dot as protoc does** (#934, closes #635).
  protoc always writes the leading dot, but a hand-built descriptor may leave it out. The pool looked such a name up as fully qualified, so `type_name: "M"` on a field of `a.Holder` failed with `UnresolvedTypeName`, or linked to a root-level `M` from an imported file with no package where protoc and protobuf-go link `a.M`. A field's `type_name`, an extension's `extendee` and a method's `input_type` and `output_type` without a leading dot are now resolved against each enclosing scope, innermost first, and then as written; a compound name `A.B` stops at the innermost scope that has a type `A`, and a match in a file that is not imported is passed over for one further out. A name with a leading dot, which is everything protoc writes, links as before. With `LinkOptions::with_import_visibility(false)`, every name is still looked up as fully qualified.

- **`MessageDescriptor::field_by_name` and the reflective JSON parser no longer resolve a name shared by two fields to an arbitrary one of them** (#818, closes #817).
  Where JSON-name conflicts are allowed (proto2, or `deprecated_legacy_json_field_conflicts`), one name can belong to two fields: in a proto2 message with fields `fooBar = 1` and `foo_bar = 2`, both have the JSON name `fooBar`. Proto names and JSON names shared one index, sorted with an unstable sort and searched with a plain binary search, so the field a shared name resolved to was unspecified: with `fooBar` declared first, `field_by_name("fooBar")` returned `foo_bar` in practice and `DynamicMessage::from_json` set field 2 for `{"fooBar": 5}`.
  `field_by_name` now returns the field with that proto name over another field that only has it as its JSON name, as C++'s `FindFieldByName` and protobuf-go's `ByName` return it, and among fields that share a JSON name returns the first declared. The reflective JSON parser resolves an object key JSON name first instead, as protobuf-go's protojson does: the first declared field with that JSON name, else the field with that proto name. Messages without such a conflict resolve as before.

- **The plugins' error responses declare the supported editions, so buf shows the error.** (#820) When `protoc-gen-buffa` or `protoc-gen-buffa-packaging` failed, for example on an unknown option, it wrote a `CodeGeneratorResponse` with `error` and `FEATURE_SUPPORTS_EDITIONS` set but without `minimum_edition` and `maximum_edition`. buf rejected that response with `FEATURE_SUPPORTS_EDITIONS specified but no minimum_edition set` and did not show the plugin's message. Both plugins now build their success and error responses from the new `buffa_codegen::plugin_response()`, which sets the supported features and the edition range.

- Make the `buffa-types` and `buffa-descriptor` `arbitrary` features enable the standard-library support required by their generated derives and map representations (#886). Builds with defaults disabled and arbitrary enabled now compile independently on native and Wasm targets; ordinary builds without these features retain no_std support. The isolated feature-check script uses the repository's toolchain and configuration even when invoked from another directory.

- **Avoid duplicate Rust types when generating borrowed and owned views.** (#843) If sibling messages such as `Item` and `ItemOwned` would both generate a view type named `ItemOwnedView`, the owned wrapper for `Item` is named `ItemOwnedView_`. The wrapper stays accessible through `HasMessageView::ViewHandle`.

- **A proto comment line that holds only spaces or tabs is a blank line in the generated docs** (#844).
  protoc keeps everything after `//`, so a `//` separator with a trailing space reaches codegen as `" "`. The indented-code fencing took such a line for text: inside an indented code example it closed the `text` code fence and opened a second one, splitting the example in two, and a line of four or more spaces opened an empty code block. Codegen now treats a line of only spaces and tabs as blank, as CommonMark and rustdoc do.

- **Validate and normalize `CodeGenConfig::extern_paths` in `generate` / `generate_with_diagnostics`** (closes #703). Direct callers that populate `CodeGenConfig::extern_paths` now have each proto name normalized and validated through `normalize_extern_path_proto_name` (matching `protoc-gen-buffa` and `buffa-build`), so missing leading dots or trailing dots match types as expected and malformed names return `CodeGenError::Other` quoting the invalid entry instead of silently matching nothing. `CodeGenContext::for_generate` reads the paths the same way (#933).

- **`buffa_build::Config::compile` no longer watches files in the build script's own `OUT_DIR`**: neither `.proto` files with protoc nor a `descriptor_set` file (#852, closes #851). A script that writes such a file into `OUT_DIR` on each run made it newer than Cargo's record of that run, so Cargo reran the script and recompiled the crate on every build. A file counts as in `OUT_DIR` once symlinks and `..` are resolved. A script that generates protos or a descriptor set there must print `cargo:rerun-if-changed` for their real inputs.

- **A name that breaks protobuf's grammar is a codegen error.** (#855)
  protoc rejects a message named `two words`, but a descriptor built in code or edited after protoc can have one. `buffa_build::Config::compile`, `protoc-gen-buffa` and `buffa_codegen::generate` now fail with the new `CodeGenError::InvalidName`, which gives the file, the kind of element and the name. Files that are only imported are checked too, and a filename must fit on one line. `generate_module_tree` and `idents::escape_mod_ident` panic if a package segment is not an identifier; the new `idents::is_proto_identifier` checks one.

- **`cargo test --doc` skips every code block in a proto comment, including those in lists.** (#855)
  If a list item starts with a fence, the docs now show the item's marker as text and the code block below it. Indented code there becomes text. Each line of a fence in a list item is indented at least as far as the fence. A word with unusual punctuation is left out of a fence's info string, because rustdoc could miss an `ignore` next to it. Other comments come out as before, unless they are oddly indented or contain a bare carriage return.

- **`decode_view` charges an element of a view at its size in the owned message if that is larger** (#856). So the element-memory limit also covers the owned elements that converting the view creates. The charge applies to repeated message, group, string and bytes elements and to map entries. It can reject input that earlier releases decoded: at the default of 32 MiB on a 64-bit target, a view can hold 1,398,101 strings, and previously it could hold 2,097,152. To accept more, raise the limit with `DecodeOptions::with_element_memory_limit`. `OwnedView::from_owned` no longer applies the limit, because the owned elements already exist. A lazy view still charges a deferred element for its byte range alone.
  The charge is in generated code, so regenerate to get it. The views in `buffa-types` and `buffa-descriptor` have it as soon as you upgrade. Regenerated code needs this release of `buffa`.

- **`DynamicMessage` JSON writes a field as `null` if it holds a message of another type or pool** (#898), as the docs say. It wrote the message in full. Only `field_mut` and `field_by_number_mut` can store one.
  In release builds, `get` on an unset field also accepts a descriptor from the same message type in another pool. It could panic or give the wrong type.

- **Serializing an `Any` that has a `value` but no `type_url` to JSON is an error** (#901). It was written as `{}`, which lost the value. An empty `Any` is still written as `{}`.

- **With `ignore_unknown_enum_values`, an unknown value of an enum in a `oneof` leaves the `oneof` unset** (#897), as it does an `optional` field. An unknown name of an open enum selected that member with the value 0 (a parse error in `no_std` builds), and an unknown name or number of a closed enum was a parse error.

- **`DynamicMessage` decodes a message with a large oneof faster** (#907). Each value of a oneof member used to look up every other member of that oneof.

- **An array or object in place of an enum value is rejected before its contents are read** (#944). `optional`, `repeated` and map enum fields first built the whole array or object in memory, which could take over 90 times its size in the JSON text, and then returned the error. Fields inside a `google.protobuf.Any` or an extension are still built first.

- **The `buffa-descriptor`, `buffa-remote-derive` and `protoc-gen-buffa-packaging` packages include the license** (#905).

- Correct the prost migration guide’s singular message field examples for both inline and boxed fields, and show how nested field presence affects equality (#650).

- **Unknown fields in groups and views take less memory** (#908). An unknown group with one field takes about 80 bytes instead of 200. A view whose unknown fields are next to each other takes 72 bytes less, and an owned message converted from a view up to 120 bytes less. At the default limits, the unknown groups in one message now take at most about 80 MB, and previously 160 MB, besides their strings and bytes. No input is newly rejected.

- **Words that start with `.`, `+` or `#` are left out of the info string of a fence in a proto comment** (#912).
  `cargo doc` warned about them, and failed with `-D warnings`.

- **Links between types in proto comments work wherever the generated code is mounted** (#896).
  Links to a type in another module only worked if the code was at the crate root, and never for packages with a keyword in their name, such as `google.type`. `ALLOW_LINTS` now includes `rustdoc::redundant_explicit_links`, which some links set off.

- **`FieldMask` paths with map keys such as `labels.us-east1` can be read and written as JSON again** (#890). 0.9.2 rejected them. An uppercase letter right after a hyphen, at the start of a key with a hyphen, or in a part of the key that starts with a digit is still an error in JSON (`labels.us-East1`), because it could stand for another key. So is the key that it would be read as, such as `us-_east1` or `2024_q1`, when a mask is written. Other uppercase letters are read as an underscore and the lowercase letter, as in field names.

- **The `buffa-descriptor` and `buffa-types` packages include the license of Google's `.proto` files** (#906).

- **`buffa-build` watches the resolved path of a protoc input given relative to an include directory.** (#863) With `.files(&["api.proto"]).includes(&["proto"])`, Cargo used to rerun the build script on every build because it also watched a missing `api.proto` at the crate root. If such a script lists a directory to find its files, it now has to print `cargo:rerun-if-changed=<directory>` to notice new ones.

- **`buffa-build` now rejects `include_file` paths that match generated Rust files.** (#871) Previously the include file could overwrite a generated file and cause `include!` to recurse during compilation.

- **`buffa_build::Config::compile` no longer fails on Windows when the list of `.proto` files is long** (#877): every file was passed to protoc as an argument, and Windows limits a command line to 32,767 characters, so a few hundred files with long paths failed with "The filename or extension is too long. (os error 206)". Arguments that would not fit are now passed in a temporary file (`protoc @file`) on every platform, so another compiler that `PROTOC` names has to support that. Shorter argument lists are passed as before.

- **JSON decoding works in a build with `serde_json`'s `arbitrary_precision` feature** (closes #482). Cargo unifies features, so any crate in the build can turn the feature on. `buffa` then rejected every number with a fraction or an exponent and every whole number outside the `i64` and `u64` ranges, read such a number in a `google.protobuf.Value` as a struct, and read one given for a `map` field as an entry of the map. Generated messages, the well-known types, `Any` payloads, extensions and `DynamicMessage` now decode a number as they do without the feature. `buffa::json_helpers::buffered` keeps the text of a number, as `serde_json::Value` does. Builds without the feature decode as before.

- **JSON keeps group-encoded extensions (#909).** Generated code left out extensions that are groups or use `DELIMITED` encoding when it wrote JSON, and ignored them when it read JSON. Like other extensions, they need a type registry. Regenerate your code to get the fix.

- **Reflection no longer accepts an `Any` whose type name starts with a dot** (#949).

- **A large `Any` or message extension no longer reads as empty when it exceeds the element-memory limit** (#927). Textproto printed `{}` for it, and text and JSON dropped the end of a repeated extension. Textproto now writes such an `Any` in its `type_url`/`value` form and such an extension as a bytes literal that holds its records in wire format, which does not parse as a message. JSON serialization fails with an error that names the limit. Textproto also writes an `Any` over the recursion or unknown-field limit in its `type_url`/`value` form. A malformed value still prints `{}` in textproto.
  The element-memory limit for these values, and for `ExtensionSet::extension`, is now 32 bytes for each encoded byte, but at least 32 MiB and at most 256 MiB, so more valid data fits. A 4 MiB value can use 128 MiB, and one of 8 MiB or more 256 MiB. When JSON or textproto writes an `Any` or extension that is inside another one, the limit of the inner one stays 32 MiB. It also stays 32 MiB for JSON without the `std` feature.

- **Messages named `_V` or `_S` compile with JSON on** (#940). Generated deserializers declared helper types with these names, which hid the messages.

### Security

- **A hand-written `MessageView` used through `OwnedView` could produce a use-after-free from safe code** (#381, closes #376). `OwnedView::decode` hands the view a buffer slice whose lifetime is forged to `'static`, and `MessageView` is a safe, unsealed trait with no requirement that an implementation be parametric in that lifetime; a hand-written `impl MessageView<'static> for MyView` — or its own `Debug`, `PartialEq`, `Serialize` or `Clone`, which `OwnedView` invoked on the `'static`-typed value — could copy a `&'static str` out of the buffer into longer-lived storage and read it after the `OwnedView` dropped. Every `OwnedView` constructor now requires the `unsafe` marker `ViewLifetimeParametric`, so the forged slice never reaches a view that has not asserted the contract, and `OwnedView`'s own trait impls route through `reborrow()`. Generated views were never exposed: every codegen-emitted `FooView<'a>` is parametric in `'a`, and no wire input reaches this. Reported by HackerOne researcher waynezinn.

- **Untrusted JSON could pass the recursion limit and abort the process in a build with `serde_json`'s `raw_value` feature** (#483). Builds without that feature were not affected. `buffa` does not enable it, but any crate in a build can: run `cargo tree -e features -i serde_json` and look for `raw_value`. With the feature on, `serde_json::Value` reads an object whose first key is `$serde_json::private::RawValue` as the JSON text in the string under that key, and parses that text with a new recursion limit. `buffa` decoded some JSON through `serde_json::Value`, so a sender could nest such strings to any depth, and could supply a value that differs from the one a filter, a log or a signature check sees in the request: a 2.1 MB request overflowed a 384 KiB thread stack and aborted the process. The affected shapes were repeated, map-valued and explicit-presence enum fields, the value of any `"[...]"` key on a message that declares an extension range, and `google.protobuf.Any`, in generated messages and in `DynamicMessage`. They now buffer through a type that reads every object key as data, so the `serde_json` recursion limit bounds the depth of a decode again.
  Updating `buffa`, `buffa-types` and `buffa-descriptor` fixes every shape except the `"[...]"` key, whose fix is in generated code and which affects only messages that declare `extensions N to M;` and are generated with JSON and unknown-field preservation on. `buffa-build` users get it on the next build; `protoc-gen-buffa` and `buf generate` users must reinstall the plugin and regenerate. Code generated by this release needs the `buffa` runtime of this release or later.

- **GitHub Actions and the conformance tools image no longer follow movable upstream refs.** (#479) Workflow `uses:` lines are pinned to commit SHAs, and `conformance/Dockerfile.tools` builds Alpine, jsoncpp, and protobuf from a digest and two commits instead of floating tags. A retag of those refs can no longer change what CI or the published tools image runs without a review of this repository.

- **The reflective JSON parser charges a `google.protobuf.Any` payload's buffer to the element memory limit, so `DynamicMessage::from_json` and `DynamicMessageSeed` may reject input that parsed in earlier releases** (#507, fixes #493). An `Any` is read in full before its `@type` is known, so its object is buffered as a `serde_json::Value` tree, and until now only the input length bounded that tree. While the buffer is held, each object member of the payload now costs what a map entry costs and each array element what a repeated element costs (88 and 64 bytes on a 64-bit target with a current compiler), at every depth. The members include `@type`, singular fields and unknown fields. A parse that exceeds the limit fails with the element-memory error before the rest of the payload is buffered.
  The parser returns the buffer's charge after it decodes the payload, and it charges the elements that the decode builds while it still holds the buffer. So a payload needs room for its buffer and its message together, on top of what the parse has kept when it reaches the `Any`: an `Any` that follows a large repeated field has less room than one that precedes it. Each enclosing `Any` buffers a nested `Any` again, so a value at `Any` depth d is charged in d buffers while the innermost payload is decoded. With the default 32 MiB and those sizes, a payload of singular fields can buffer 381,300 members, and a payload that is one repeated field of scalars can have about 262,000 elements. To accept more, raise the limit with `DynamicMessageSeed::with_element_memory_limit`. Generated-message JSON still has no element limit (#330).

- **descriptor: an enum in a package such as `.a` no longer replaces the one in `a`** (#945).
  Where `a` had none, `DescriptorPool` panicked, also in `decode`, which is meant for untrusted descriptor sets.

- **descriptor: `DynamicMessage::from_message` no longer panics on a field that it can't decode** (#945).
  It keeps the field as an unknown field. Previously it panicked, and with it generated `to_dynamic()` and, in bridge mode, `reflect()`. A received message could cause that with a `string` that isn't UTF-8 under `strict_utf8_mapping`, with a malformed extension, or with messages or groups nested over 100 deep. `set` adopts a message with such a field from another pool, where it also panicked.
  Reflection doesn't show such a field, so a check that must see every field should reject a snapshot for which the new `DynamicMessage::has_undecoded_fields()` returns `true`. `try_from_message` still returns an error.

- **The release workflows compile only in jobs that can't publish, and build the plugin binaries only from tags** (#917). A re-run now skips a crate only if crates.io has the same package, not any package of that name and version. The guide's `cosign` command now names the release workflow and the tag, because the pattern it had also matched some identities outside this repository.

- **`DynamicMessage` decodes and encodes nested messages in linear time** (#899). Since 0.9.2, a decode sorted the maps of a nested message again for each piece in which the message arrived. An encode measured a nested message again for every level above it. Both also checked each extension against every extension range of its message.

- **The guide's `gh attestation verify` commands now name the release workflow and the tag** (#919). Before, they accepted a binary built by any workflow on any branch of the repository.

- **Releases are built from the files as they were committed** (#942). A `.gitattributes` file could make Git change source files when the release workflows checked them out.

- **codegen: generated files stay in the output directory on Windows.** (#913)
  Previously, a descriptor whose file name had a backslash or a drive letter could make `buffa-build` write elsewhere.

- **The debug output of views no longer contains the bytes of unknown fields** (#903). They can hold fields that a newer schema marks `debug_redact`. Owned messages already left them out. The debug output of `LazyRepeatedIter` no longer contains its elements' bytes either.

- **Setting a group-encoded extension no longer panics in `try_set_extension`** (#946). `GroupCodec::try_encode` and `try_encode_one`, and so `try_set_extension`, panicked when the value had more than 1,000,000 field records or groups nested more than 100 levels deep. They now return the new `EncodeError::InvalidGroup`, and `set_extension` panics with that reason, at the caller's line. A value of exactly 1,000,000 records or 100 levels is an error too, because a decoder with the default limits could not read the message that holds it.

- **Text format expands nested extensions and `google.protobuf.Any` payloads at most 10 levels deep without the `std` feature too** (#947). Release 0.9.2 expanded up to 100 nested `Any` payloads and any number of nested extensions, which a message decoded from untrusted input could use to overflow the stack. Past the limit, text format writes an `Any` unexpanded and an extension as a bytes literal, as it does with `std`. JSON serialization without `std` has a limit of 100, because all threads share that count.

[0.10.0]: https://github.com/anthropics/buffa/compare/v0.9.2...v0.10.0

## [0.9.2] - 2026-09-03

A patch release, and a large one: 55 pull requests from twelve contributors, most of them closing gaps in how buffa bounds untrusted input. 0.9.0 introduced the element-memory budget for the binary decoder; an audit of everything downstream of that decoder found the same fail-open shape repeated — the view and lazy-view entry points, the reflective decoder's packed scalars and enums, the textproto parser, extension records, descriptor-pool construction, and serialization of nested `google.protobuf.Any` — and each is now bounded. That includes the [CVE-2026-55407](https://github.com/anthropics/buffa/security/advisories/GHSA-f9qc-qg88-7pq5) follow-up reported in #357, where the extension-merge path gave every wire record its own full allowance. The two entries under *Security* are the stack overflow in reflective `Any` serialization and the map-entry parser differential between view and owned decoding. If your service decodes protobuf from the network, this is the release to take.

*Regenerate your code with a version-matched `buffa-codegen`.* Several fixes live on the generated path: `decode_view` now attaches the element budget, the view decoders merge split map values the way the owned decoder does, `to_dynamic` no longer rejects large messages the process built itself, generated enums carry `#[allow(non_camel_case_types)]`, and generated code reaches `core::fmt` and `serde` through absolute paths so a proto package named `core` or `serde` compiles. `buffa-build` users pick these up on the next build; `protoc-gen-buffa` and `buf generate` users must reinstall the plugin and regenerate — code generated by 0.9.1 still builds and runs against this runtime and gets every runtime-side fix, but keeps the old view decoders until it is regenerated.

The API is additive and MSRV is unchanged at 1.75; the migration surface is behavioural. Every hardening entry turns input that was previously unbounded into a limit error, and beyond those, five changes tighten what ordinary use could previously rely on, each called out in its own entry: the textproto parser applies an element budget by default, so a very large checked-in fixture can now fail to parse until the bound is raised; `DynamicMessage` charges packed scalars, so a reflective decode of a columnar payload above roughly half a million elements needs `with_element_memory_limit` raised; `DescriptorPool` rejects descriptor sets that reuse a reserved name or number, place a field in the 19000–19999 band, start an open enum at a non-zero value, or alias enum values without `allow_alias` — `protoc` never emits those, so only hand-built sets are affected; `PartialEq for DynamicMessage` compares unknown fields, so two messages that differ only in unknown content no longer compare equal; and the ProtoJSON `FieldMask` helpers now round-trip a leading underscore and reject malformed path components on both codecs. One addition can break a build rather than a decode: `buffa-types` gains `google::protobuf::Option`, which shadows the prelude `Option` in any module that glob-imports `google::protobuf::*`.

Beyond the hardening: `SharedCorpusContext` and `shared_descriptor_pool` cut codegen time and duplicated descriptor bytes for workspaces that generate one crate per package; `DynamicMessage::try_from_message` is a fallible bridge from a generated message; `buffa-types` now ships the complete well-known set, so googleapis compiles; `exclude_package` drops packages from a `buffa-build` run; the plugin gains `unbox_oneof` and `shared_descriptor_pool` options; and `SizeCache` panic sites are gated on `debug_assertions`, shrinking generated `compute_size`.

### Added

- **`CodeGenConfig::shared_descriptor_pool` emits the reflection descriptor set once at the module-tree root instead of once per package** (#311). When enabled, per-package `__buffa::reflect` modules delegate to a single shared `__buffa_fds` module; every consumer path (`pkg::descriptor_pool()`, `pkg::FILE_DESCRIPTOR_SET_BYTES`) keeps resolving as an alias, and all packages observe one `DescriptorPool`. Adds the `encode_descriptor_set`, `shared_descriptor_root_module`, `FdsEmbedding`, and `CodeGenConfig::reflect_feature_gate` surface that front-ends use to emit the shared module.

- **`shared_descriptor_pool=true` plugin option** on `protoc-gen-buffa` and `protoc-gen-buffa-packaging` (#370) — enables the shared descriptor pool (see `CodeGenConfig::shared_descriptor_pool`) on the plugin path. Set it on both plugins (same name on both, like `exclude_package`). Rejected together with feature overrides, feature-gating, or `file_per_package`, which the plugin path cannot support.

- **`buffa_build::Config::shared_descriptor_pool` enables the shared descriptor pool from `build.rs`** (#369). The descriptor set is written once as a binary sidecar next to the generated tree and `include_bytes!`-d by the shared `__buffa_fds` module, removing both the per-package duplication and the byte-literal source expansion. Requires reflection and `.include_file(...)`. With a checked-in `out_dir`, commit the emitted `*.descriptor_set.binpb` sidecar alongside the generated `.rs`.

- **`DynamicMessage::decode_with_options` and `merge_with_options` decode under caller-supplied limits** (#341), mirroring `DescriptorPool::decode_with_options`.

- **`TextDecoder::with_element_memory_limit` and `buffa::text::decode_from_str_with_element_memory_limit` raise the textproto parser bound above the default** (#344), reported past the limit as the new `ParseErrorKind::ElementMemoryLimitExceeded` variant.

- **A defaulted `SingularCodec::decode_one_ctx` lets repeated extension elements share one decode budget** (#345). Existing implementations need no change; the default forwards to `decode_one`, which is correct for any codec with a fixed per-record cost. A codec whose value can materialize an unbounded subtree must override it.

- **`buffa_descriptor::MAX_SYMBOL_LEN` and the `PoolError::NameTooLong` variant** (#347). `PoolError` is `#[non_exhaustive]`, so the variant is additive.

- **`generate_with_diagnostics` warns when a kept file references a type from an excluded or unmapped package** (#352, closes #292).
  `generate_with_diagnostics` now emits a `CodeGenWarning::ExcludedPackageFieldRef` when a field in a kept file references a type that is neither being generated nor covered by an `extern_path`. The warning precedes the consumer's build, so the dangling `super::…::Type` compile error is accompanied by an actionable diagnostic that names the file, message, and field where the reference appears, the missing package, and the exact `extern_path` or `.files()` fix. Detection is type-granular: references to a specific type from a partially-generated package are correctly flagged even when other types in the same package are being generated.

- **`buffa-build`: `Config::exclude_package` knob** (#383, closes #293). `Config::exclude_package("buf.validate")` (or `.exclude_package(".buf.validate")`) drops all `.proto` files in that package — and any sub-packages — from code generation. Multiple calls accumulate. The same knob is exposed as `exclude_package=<pkg>` in the `protoc-gen-buffa` plugin option string and as `CodeGenConfig::exclude_packages` for direct codegen users. An entry that matches no package in the input now raises `CodeGenWarning::ExcludePackageMatchedNothing` (a `cargo:warning` from `buffa-build`).

- **`protoc-gen-buffa` gains `unbox_oneof=true` and repeatable `unbox_oneof_in=<path>` options** (#392), the plugin equivalents of `buffa_build::Config::unbox_oneof()` / `unbox_oneof_in(&[..])`, opting non-recursive message/group oneof variants into inline storage. Paths are normalized like the other path-scoped options (leading dot optional, whitespace and trailing dots stripped); an empty path is rejected rather than treated as the blanket rule.

- **`buffa-types` ships `google.protobuf.Api`, `Type`, `Enum`, and `SourceContext`** (#394, closes #382). Codegen auto-maps the whole `.google.protobuf` package to `buffa-types`, so compiling googleapis (or any schema importing `api.proto` / `type.proto` / `source_context.proto`) failed with `cannot find type Api` / `TypeView` / `EnumView`. The three files are the rest of the official well-known set; they are vendored at protobuf v33.5 and generated next to `Timestamp`/`Any`, with binary, view, and text codecs and textproto `Any` expansion. They have no `Serialize`/`Deserialize` impls, so a `json = true` message that embeds one of them does not compile; map the type to a locally generated copy with `extern_path` if JSON is needed. One of the new types is `google::protobuf::Option`, which is not re-exported at the crate root: a module that glob-imports `buffa_types::google::protobuf::*` now has it shadowing the prelude `Option`, and `Option<T>` there fails with E0107 — import the types you use by name.

- **`SharedCorpusContext` lets a workspace that generates one crate per proto package pay the corpus-wide codegen analysis once** (#401, closes #400). `generate()` re-derives which oneof variants are unboxed, which message fields are stored inline, and the per-symbol comment map from the whole `FileDescriptorSet` on every call, although none of that depends on the per-package `extern_paths`; a ~2900-package workspace paid that walk 2900 times. Build a `SharedCorpusContext::new(&files, &config)` once and set `CodeGenConfig::shared_corpus_context` on each per-package config; the output is byte-identical, and a context built from a different corpus or different oneof/pointer-repr rules is refused with `CodeGenError::SharedCorpusContextMismatch` rather than silently resolving against the wrong one. The corpus comparison is structural, not by file name, so a regenerated `FileDescriptorSet` with edited content is refused too; it costs `O(corpus)` per call, measured at roughly a quarter of the name-only comparison's saving on that workspace and still well ahead of not sharing. Off by default.

- **`CodeGenConfig::shared_descriptor_pool_root`** (#399): override the computed `super::`-relative path to the shared `__buffa_fds` root in shared-pool mode (`shared_descriptor_pool`) with a caller-supplied path, for workspaces where one crate does not host the whole package tree as nested modules (e.g. one independent Cargo crate per proto package). `None` (the default) keeps the existing `super::`-relative behaviour — purely additive, no change to any existing consumer. Reachable only by direct `buffa-codegen` callers this release; `buffa-build` and the `protoc-gen-buffa*` plugins do not expose it yet.

- **`DynamicMessage::try_from_message`: a fallible, name-resolving bridge from a generated message** (#414, refs #413). Resolves the descriptor from the type's `MessageName` and returns a new `BridgeError` (`MessageNotFound` / `MessageTooLarge` / `Decode`, re-exported from `buffa_descriptor::reflect` and the crate root) instead of panicking when the pool lacks the type or the encoded bytes fail to decode against its descriptor. `DynamicMessage::try_from_message_with_index` is the fallible form for callers that already hold a `MessageIndex`; `from_message` now shares its decode step. The bridge uses the same encoded-length-scaled memory budgets as generated `ReflectMessage::to_dynamic`, so large generated messages avoid false `ElementMemoryLimitExceeded` failures without making the second representation unbounded.

### Changed

- **Two decode-limit documentation claims corrected** (#349). The unknown-field count limit was described as capping overhead at roughly `limit x 40` bytes; that holds for flat input only, and input made of nested groups can take about four times as much. And the `Map` hasher docs described the foldhash process-wide seed as mixing ASLR addresses with process start time; that holds on `std`, but `no_std` builds drop the clock and allocator entropy, and on a bare-metal target with no ASLR the seed is a link-time constant, so a colliding key set can be precomputed from the firmware image. These two corrections are documentation-only.

- **`SizeCache` panic locations are now gated on `debug_assertions`, shrinking generated code** (#366).
  Generated `compute_size` calls `SizeCache::set` once per length-delimited sub-message field, and generated `write_to` calls `consume_next` once as well, so a large schema produces hundreds to thousands of call sites for each. Both carried `#[track_caller]`, which materializes a `Location` record at every one of them, and `set` inlined a formatted `assert!` panic block on top of that. The attribute is now gated on `debug_assertions` and `set`'s panic joins `consume_next`'s out of line.
  Measured on a ~1000-message schema linked into a 13.2 MiB binary (fat LTO, `codegen-units = 1`, `panic = "abort"`, stripped): 1068 `Location` records removed, and 106 KiB (0.79%) off the linked binary.
  Both bound checks still run, with the same conditions and messages as before. What changes is that a violation reports a location inside buffa rather than in your `compute_size` / `write_to`. The gate follows the profile buffa itself was compiled with; to get caller locations back in a release build, set `[profile.release.package.buffa] debug-assertions = true` (which also enables buffa's other debug assertions, so treat it as a diagnostic setting).

- **Extension registry lookups by `(extendee, number)` no longer allocate, in either the JSON or the text registry** (#393). Internal representation only; no API, wire, or behaviour change.

- **Same-module AIP-192 rustdoc links are emitted bare** (#394). A `[Mixin][]` reference to a type in the same generated module now renders as `[Mixin]` rather than `[Mixin](crate::…::Mixin)`, which `rustdoc::redundant_explicit_links` rejects under `-D warnings`; cross-module references, fully-qualified display names, and keyword-named types keep the explicit target.

### Fixed

- **A nonempty JSON object for `google.protobuf.Any` without the required `@type` discriminator is now rejected** (#334) instead of silently decoding as an empty message.

- **Generated `decode_view` now applies `DEFAULT_ELEMENT_MEMORY_LIMIT`, matching `Message::decode`** (#338). The view field arms already charged the budget, but the default entry point never attached one, and `register_element_memory` is a no-op without it — so `FooView::decode_view` and `OwnedView::decode` accepted repeated-field payloads that the owned decoder rejects. `DecodeOptions::decode_view` was unaffected. Callers that legitimately decode views of very large repeated fields can raise the ceiling with `DecodeOptions::with_element_memory_limit(n).decode_view(..)`.

- **`google.protobuf.Any` expansion depth is capped at `type_registry::MAX_ANY_EXPANSION_DEPTH`** (100, matching `RECURSION_LIMIT`) in the hand-written `Any` impls in `buffa-types`, for both JSON and textproto (#339). Expanding an `Any` decodes its payload and serializes the result, so an `Any` holding an `Any` recursed once per level with no bound; the decode-time recursion limit cannot see that nesting, because `Any` is a flat two-field message whose chain lives inside its opaque `value` bytes. Past the cap, JSON serialization returns an error and textproto emits the unexpanded `type_url`/`value` form. The reflective `DynamicMessage` JSON codec gained the equivalent bound in #364.

- **`ReflectMessage::to_dynamic` no longer panics on views that decoded successfully** (#341). Two causes: `DynamicMessage` charged two recursion levels for a message-valued map entry where the owned and view decoders each charge one, so a band of nesting depths decoded cleanly as a view and then panicked on conversion (437 bytes of `google.protobuf.Struct` was enough); and the view re-decode applied the fixed untrusted-input limits to bytes the library had just encoded. The map accounting now matches the other two decoders, and the view re-decode scales the element-memory and unknown-field bounds to the encoded length, floored at the defaults.

- **The reflective decoder now charges element memory for packed repeated scalars, packed and unpacked closed-enum elements, and closed-enum-valued map entries** (#342). Generated code exempts packed scalars because a 1-byte varint becomes a 4-byte `i32`; `DynamicMessage` stores each element as a 64-byte `Value` instead, so the same wire bytes bought roughly 64x the memory with the 32 MiB bound attached but never consulted — 4 MB of wire produced 262 MB resident. Consequence for callers: a reflective decode of a large columnar payload (above ~524k packed elements under the default) now returns `ElementMemoryLimitExceeded` where it previously succeeded, and needs `DecodeOptions::with_element_memory_limit` raised.

- **The lazy view family now applies the element-memory budget** (#343). Four gaps composed: generated `decode_lazy` built its context without one, neither the repeated nor the singular message arm charged, and each deferred access rebuilt a context that dropped it — so `DecodeOptions::with_element_memory_limit` had no effect on this family at all. Recording a deferred element or fragment is now charged for the byte-range slot it retains, and the budget remaining at the record site is replayed when the subtree is accessed. Like the recursion and unknown-field limits on this path, the element budget is a per-subtree bound rather than the eager decoder global cap; the rustdoc and guide say so, and the three affected `# Errors` lists now name `ElementMemoryLimitExceeded`.

- **The textproto parser now applies an element-memory budget** (#344). `DecodeContext` never reaches this parser, so repeated and map fields were unbounded there while the identical binary payload was rejected — and the amplification is very nearly as large, an empty repeated element costing three input bytes (`{},`) against two encoded for the same footprint. **This may reject input that parsed in earlier releases**: textproto is a format people hand-write and check in, so a large fixture can now fail with `element memory limit exceeded`. Raise the bound to accept it.

- **An extension field decoded through `MessageCodec` or `GroupCodec` now shares one decode budget across all of its wire records, in either the singular or repeated form** (#345, closes #357). `Message::merge_from_slice` mints fresh budget cells per call, so merging records one at a time gave every record its own full unknown-field and element-memory allowance — turning documented per-decode absolutes into per-record ones, multiplied by however many records the sender chose to send. The carrier sees only opaque records and charges one slot each, so nothing upstream noticed. Reachable from `ExtensionSet::extension` and, with no explicit call, from `serde_json::to_string` on a message carrying a registered extension. New failure mode: an extension whose records together exhaust the budget now reads as absent (or yields a short list), which the getter rustdoc now says. The budget is always the crate default — `ExtensionSet::extension` takes no context, so a `DecodeOptions` used for the carrier does not reach it.

- **The reflective base64 decoder's 32-bit size overflow and the `any_encode_text` debug assertion no longer panic on untrusted input** (#346); on both paths the non-panicking behaviour was already correct. The base64 decoder sized its buffer with `len * 3 / 4`, which overflows `usize` on 32-bit targets (supported, with their own CI job) above ~1.33 GiB of attacker-supplied JSON; it now divides first, which cannot overflow at any length. And `any_encode_text` carried a `debug_assert!` that the stored `Any.value` bytes decode, so a single malformed byte panicked wherever debug assertions are on; that field is a raw `bytes` field that decode never validates, making undecodable content ordinary untrusted input rather than a broken invariant.

- **Reflective map decode is no longer quadratic in the number of wire entries** (#348). `MapValue` is a sorted `Vec` and the binary decode path called its `O(n)` sorted `insert` once per entry — its own doc already said decode paths should batch instead, which the JSON path did and the binary path did not. Entries arriving in descending key order landed at index 0 every time, so a few megabytes of wire turned into minutes of `memmove`. Entries are now appended during the decode and sorted once at the end, including on the error path so a partially-decoded message never escapes with a broken sort invariant.

- **A fully-qualified symbol name is now capped at `MAX_SYMBOL_LEN` (512 bytes, matching protoc)** (#347), which bounds two things in `DescriptorPool` construction — work that happens after decode and that none of the decode budgets cover. Names are built by concatenating the parent name, and every descendant stores its own copy four times over, so a deep prefix is paid once on the wire and once per descendant; a message name is a singular field, so the element budget never charged for it. The cap also bounds nesting: construction walks nested messages recursively in four places with no depth counter, each level adds at least one byte to the name, and the cap is reached in pass 1 before the other three walks run. That closes the unbounded recursion reachable through the public `DescriptorPool::new`, which takes an already-decoded set and so is not covered by the decoder recursion limit. The cap applies to registered symbol names — messages, enums, enum values, services, methods, extensions — not to leaf field or oneof names, whose amplification is linear rather than quadratic.

- **ProtoJSON parsing for `bytes` extensions now accepts standard and URL-safe base64 with or without padding** (#350), matching ordinary `bytes` fields and the protobuf JSON specification.

- **Replacing a JSON or text extension registry entry now removes the superseded name and number mappings** (#351), keeping serialization and parsing lookups consistent.

- **Reflective `DynamicMessage` JSON integer decoding now matches generated messages** (#353). Quoted decimal and exponent forms parse exactly across the full `i64`/`u64` range (a quoted `"9007199254740993.0"` was previously rejected after a lossy `f64` round trip), and unquoted integer-valued floats above 2^52 - 1 are now rejected, as the generated decoders have done since 0.9.0, because `serde_json` can round such tokens to an adjacent integer before the decoder sees them. Reflective decodes that relied on an unquoted value in that range must quote it. The reflective path now routes through the same `json_helpers` with-modules as generated code, so the two cannot drift apart again.

- **JSON `null` on a registered extension key unsets the extension** (#355), for both singular and repeated extensions. Singular `google.protobuf.Value` and `google.protobuf.NullValue` extensions are the exception: `null` is a present value there. A `NullValue` extension now also serializes as `null` rather than the enum name `"NULL_VALUE"` (`[null, …]` when repeated), matching the reflective codec and ProtoJSON; the parse side accepts `null`, `"NULL_VALUE"`, and `0`. Generated extension registrations reach that behaviour through four new `extension_registry::helpers` functions (`null_value_to_json`, `null_value_from_json`, and their `repeated_` forms), so code generated by this version needs a matching `buffa`.

- **Integer extensions now use the same ProtoJSON decoders as generated fields** (#356). They accept exact quoted decimal and exponent forms across every integer wire type while rejecting unsafe high-magnitude unquoted floats.

- **Strict reflective `Any` JSON decoding now rejects unknown members alongside the `value` of a wrapped well-known type** (#354); `from_json_ignoring_unknown` continues to discard those members.

- **Generated `descriptor_pool()` no longer rejects small schemas built from short type names** (#360, closes #336). The scaled element-memory bound (`len * 64`) could come out tighter than the untrusted-input default it replaced: descriptor sets whose bulk is one-character type names amplify past 64x (the issue's shape measures ~71.5x on 64-bit), so a few-kilobyte schema was rejected even though the flat 32 MiB default before 0.9.1 accepted it. The bound is now floored at `DEFAULT_ELEMENT_MEMORY_LIMIT`, so it can only ever be looser than that default, never tighter.

- **Reflective-package codegen (`ReflectMode::Bridge`/`ReflectMode::VTable`) no longer scales one token per descriptor byte** (#361). The embedded `FILE_DESCRIPTOR_SET_BYTES` constant is now written as a single byte-string literal instead of one token per byte, so its codegen cost no longer scales one token per descriptor byte (which can reach tens of megabytes for a large codegen run). Measured at roughly 20x less build time and 15x less peak memory generating one package against a ~22 MB encoded descriptor set. No change to the constant's type, name, or contents.

- **Reflective ProtoJSON parsing now honours `ignore_unknown_fields` for `google.protobuf.Empty`** (#367), including `Empty` values packed in `google.protobuf.Any`.

- **Generated JSON serialization for message-valued oneof variants now dereferences the configured `ProtoBox` before passing the value to serde** (#372). Custom `ProtoBox` types no longer need to implement `serde::Serialize` just because they are used in a oneof, and the custom-types example now exercises the `ProtoBox` contract without that workaround.

- **Generated `Deserialize` impls reach `core::fmt` through an absolute `::core::` path** (#375). It was the one unqualified path the codegen emitted (on messages with a oneof, or with extension ranges under `preserve_unknown_fields`), so a proto package named `core` produced a module that shadowed the `core` crate and the generated code failed to compile with `E0433: cannot find fmt in core`.

- **`OwnedView::into_bytes` could drop the wrapped view twice if its destructor panicked** (#379, closes #377). The method ran the view's destructor while `self` was still a live `OwnedView`, so a panic inside `V::drop` unwound into `OwnedView`'s own `Drop` impl and dropped the view a second time. Generated view types have no `Drop` impl, so only a hand-written `MessageView` whose destructor can panic was exposed. `OwnedView` now has no `Drop` impl at all: it stores the view before the buffer, in a private `MaybeDangling` wrapper modelled on the `yoke` crate, and relies on declaration-order drop glue, so `into_bytes` is a plain field move and a panicking view destructor cannot be re-entered. The wrapper also hides the view's forged `'static` borrows from the aliasing model, so dropping an `OwnedView` received by value — which Miri reported as undefined behaviour under field retagging — is now well-defined. Reported by HackerOne researcher waynezinn.

- **`merge_bytes` / `merge_string` no longer publish a length before the bytes behind it are written** (#380, closes #378).
  The non-contiguous copy path of `merge_bytes`, `merge_string`, `decode_bytes`, and `decode_string` called `set_len(len)` on the destination and then let `Buf::copy_to_slice` fill it. `chunk()` and `advance()` are safe, user-implementable methods, so a `Buf` that panicked mid-copy (or whose `chunk()` ran dry before `remaining()` said it would) left the caller-owned `Vec<u8>` / `String` with a length covering bytes that were never written — stale or uninitialised heap, and for `String` possibly non-UTF-8 — readable by safe code that caught the unwind. All four sites now copy into the spare capacity chunk by chunk and extend the length only once every byte is in place, so an unwind leaves the merged value empty and a `Buf` that runs dry panics with a message instead of spinning. Not reachable with the stock `bytes` implementations. Reported by HackerOne researcher bezumiya.

- **Generated JSON code uses absolute `::serde` paths** (#384). A proto package or message named `serde` put a `mod serde` in scope that shadowed the crate inside the generated custom message and oneof `Serialize`/`Deserialize` impls, so the generated code failed to compile.

- **`DynamicMessage` equality compares unknown fields by value, in arrival order, rather than by count alone** (#388).

- **`DescriptorPool` rejects field and extension numbers in the implementation-reserved band 19000–19999, as `protoc` does** (#389); only hand-built or synthesized descriptor sets can reach this. The band is named by the new `buffa::encoding::FIRST_RESERVED_FIELD_NUMBER` / `LAST_RESERVED_FIELD_NUMBER` constants and the rejection surfaces as the new `PoolError::ReservedFieldNumber` variant. Extension ranges that span the band load unchanged, matching `protoc` and protobuf-go.

- **ProtoJSON `FieldMask` conversion preserves leading underscores** (#390). A path component such as `_foo` maps to `Foo` and back, matching the C++ and Go implementations; on the parse side a leading uppercase letter, previously rejected as non-canonical, now yields a leading underscore.

- **ProtoJSON `FieldMask` paths are validated the same way on the typed and reflective codecs** (#391). Both now reject a component that is empty or contains a character outside `[a-z0-9_]` (whitespace, `-`, `/`), on parse and on serialize, as C++ and protobuf-go do; previously the reflective parser trimmed whitespace and the typed one kept it. Surrounding whitespace in a path is therefore an error where the reflective codec used to accept `"foo, barBaz"`. `buffa::json_helpers::wkt::field_mask_path_round_trips` carries the new check for anyone calling it directly. The exact path `*` stays accepted as the full-mask wildcard.

- **ProtoJSON `Any` rejects a `@type` whose type name is empty** (#402). `"type.googleapis.com/"` passed the "contains a `/`" check and went on to a registry lookup of the empty name; it is now rejected with the other malformed type URLs.

- **`DescriptorPool` rejects enum values that reuse a reserved name or number** (#405), as `protoc` does. Only hand-built or synthesized descriptor sets can reach this; the rejection is the new `PoolError::ReservedEnumValueName` / `ReservedEnumValueNumber` variants, naming the enum and the value.

- **Textproto accepts a comment between `-` and a special float literal** (#404). The tokenizer already allowed whitespace and comments between the sign and `inf`/`infinity`/`nan`, as the spec and C++ do, but the decoder only trimmed whitespace from the raw span, so `f: - # note\n inf` failed to parse.

- **Generated enums carry `#[allow(non_camel_case_types)]`** (#409, closes #408). The module-tree wrapper emitted by `buffa-build` and `protoc-gen-buffa-packaging` already suppresses the lint, but a per-proto content file consumed on its own (`mod`/`include!` without the packaging plugin) warned on every `SCREAMING_CASE` variant. The attribute is now on each enum, as the scoped `non_snake_case` allow already is on messages.

- **`DescriptorPool` rejects two enum values with the same number unless `allow_alias` is set** (#410), as `protoc` does; with `allow_alias`, lookup by number keeps returning the first declaration. Only hand-built or synthesized descriptor sets can reach this; the rejection is the new `PoolError::DuplicateEnumValueNumber` variant.

- **`DescriptorPool` rejects an open enum whose first declared value is not zero** (#411), as `protoc` does for proto3 and editions `enum_type = OPEN`; closed enums (proto2, or editions `CLOSED`) may still start anywhere. Only hand-built or synthesized descriptor sets can reach this; the rejection is the new `PoolError::OpenEnumFirstValueNotZero` variant.

- **`DescriptorPool` rejects message fields that reuse a reserved name or number, and extension ranges that overlap a reserved range** (#412), as `protoc` does. Only hand-built or synthesized descriptor sets can reach this; the new `PoolError::ReservedMessageFieldName`, `ReservedMessageFieldNumber`, and `ReservedExtensionRange` variants name the message and the offending field or range.

- **`DynamicMessage::from_message`, `to_message`, generated owned-mode `to_dynamic`, and bridge-mode `reflect()` no longer reject large messages the process built itself** (#414, refs #413). Their internal re-decode applied the fixed untrusted-input element-memory and unknown-field budgets to bytes the library had just encoded, so a valid message a few megabytes on the wire panicked with `ElementMemoryLimitExceeded`; the budgets now scale with the encoded length, floored at the defaults, as the generated view conversion already did (#341). The recursion limit and the 2 GiB protobuf size limit still apply.

### Security

- **Reflective JSON serialization (`DynamicMessage::to_json` / `serde_json::to_string(&dyn_msg)`) now bounds nesting across `google.protobuf.Any` payloads** (#364). `DynamicMessage`'s `Serialize` impl decodes `Any.value` at serialize time and previously gave each layer a fresh recursion budget, so a sub-megabyte input of deeply nested `Any` messages — which the binary decoder accepts, since `Any.value` is opaque bytes to it — overflowed the stack (an uncatchable process abort). It now threads one `RECURSION_LIMIT` (100) count through nested messages and `Any` payloads alike, and the inner `Any` decode continues that count rather than restarting it, so over-deep input is a `serde` error (text contains `exceeds buffa::RECURSION_LIMIT`). A `DynamicMessage` whose nesting counted through `Any` exceeds 100 levels now fails to serialize; the cap is not configurable in this release. The generated-code `buffa_types::Any` serializer is covered by #339.

- **View and reflective decoders now merge a repeated message value within one map entry, matching the owned decoder** (#365). For a `map<K, SomeMessage>` field, protobuf merge semantics say that if a single map entry carries its value field more than once, the occurrences merge into one message. The owned decoder did that, but generated `*View` types (including lazy views and `buffa_types::StructView`) and `DynamicMessage` kept only the last occurrence — a parser differential that let a crafted message show different map contents to a view-based check than to owned decoding or JSON transcoding of the same bytes. All decoders now merge. No conforming encoder emits a split value (message concatenation produces separate entries, which are unaffected), so only hand-crafted input decodes differently, and it now decodes the same way everywhere.

[0.9.2]: https://github.com/anthropics/buffa/compare/v0.9.1...v0.9.2

## [0.9.1] - 2026-07-23

A patch release, driven by a regression in 0.9.0. The element-memory bound that release introduced is sized for untrusted wire input, and buffa's own tooling applied it to the descriptor sets it reads — so codegen began rejecting schemas of a few hundred `.proto` files with `element memory limit exceeded`. Descriptor types are wide structs, giving a measured element footprint of roughly 6.3x the encoded size, so the 32 MiB default worked out to about 5 MB of descriptors. Tooling paths now decode under a 1 GiB bound. `DEFAULT_ELEMENT_MEMORY_LIMIT` is unchanged, so the protection for untrusted input is exactly as it was.

*Regenerate your code with a version-matched `buffa-codegen`.* The generated `descriptor_pool()` accessor now scales its decode bound to the descriptor bytes embedded in it; code generated by 0.9.0 keeps the old bound and the failure that comes with it. The `buffa-build` and `protoc` plugin fixes take effect on rebuild without regenerating.

API changes are additive only — `DescriptorPool::decode_with_options` and the new `buffa-codegen` decode helpers — so this is a drop-in upgrade from 0.9.0. MSRV is unchanged at 1.75.

### Changed

- **`UnknownFieldsView` holds its records behind a pointer, so a view carrying none costs a null** (#329).
  Every generated view embeds this type by value. Holding the records inline made each view an owning aggregate, which the compiler moves with out-of-line `memcpy` calls rather than inline vector stores, and that cost view-decode throughput even on payloads that never carry an unknown field. The state now lives behind a `Box`, allocated when the first unknown record arrives.
  Measured on `google_message1_proto3/decode_view` on quiesced bare metal, as the mean of four code-alignment layouts and reproduced on two CPU generations: a payload with no unknown fields decodes ~10% faster, and one carrying them at every nesting level ~2% slower, since each such view pays an allocation. A payload whose unknown fields all sit in one view falls between the two. Public API, wire behaviour and `Debug` output are unchanged.

### Fixed

- Field-scoped open-enum overrides now flow through `FieldDescriptor` into reflective binary and JSON decoding, so `DynamicMessage` preserves unknown enum values in singular, repeated, oneof, and map fields exactly like generated decoders. (#316)

- Descriptor decoding in buffa's own tooling no longer applies the untrusted-input element-memory bound, which rejected schemas of a few hundred `.proto` files with `element memory limit exceeded`. `buffa-build` and the `protoc` plugins now decode under a 1 GiB bound, overridable with the `element_memory_limit` plugin option or the `BUFFA_ELEMENT_MEMORY_LIMIT` environment variable; generated `descriptor_pool()` scales its bound to the descriptor bytes compiled into it. New `DescriptorPool::decode_with_options` lets any caller supply decode limits; `DescriptorPool::decode` stays bounded, since it may be handed an untrusted descriptor set. (#331)

- **Documentation: `DecodeOptions` bounds the binary codec only, and now says so** (#330).
  The 0.9.0 notes for `with_element_memory_limit` said "the owned, view and reflective (`DynamicMessage`) decoders are all bounded", which is true and was easy to read as codec-independent. It is not: JSON decoding runs `serde_json` straight into the generated `Deserialize` impls, which never receive a `DecodeOptions`, so a message parsed from JSON is bounded by none of the limits that bound the same message parsed from protobuf — and the element amplification is nearly as large there, `{}` being three JSON bytes for the footprint that costs two on the wire. The rustdoc on `DecodeOptions` and `with_element_memory_limit`, and the guide's decode-options section, now state the scope; the guide's table also lists `with_element_memory_limit`, which it had omitted. Bounding the JSON path is tracked in #330; no behaviour changes in this release.

[0.9.1]: https://github.com/anthropics/buffa/compare/v0.9.0...v0.9.1

## [0.9.0] - 2026-07-17

This release adds explicit limits on what encoding and decoding may produce and allocate, makes decoding substantially faster, and fixes a range of reflection, JSON, and codegen bugs. There are breaking changes in both the API surface and in code generation — when upgrading, *regenerate all code with a version-matched `buffa-codegen`*.

### Encode and decode controls

Encoding now enforces the protobuf specification's own 2 GiB ceiling on every entry point, where it previously wrapped silently past 4 GiB and produced a corrupt message. On top of that default, `try_encode_bounded` takes a budget of your choosing and answers "will this message fit my frame" before writing a byte, in a single size pass rather than two. Together these are the encode twin of `DecodeOptions::with_max_message_size`, which has always bounded the size of a message coming off the wire.

For decoding, a further memory-amplification attack was reported — [#301](https://github.com/anthropics/buffa/issues/301), a variant of the [CVE-2026-55407](https://github.com/anthropics/buffa/security/advisories/GHSA-f9qc-qg88-7pq5) advisory but on *expected* fields rather than unknown ones. It is now mitigated through `DecodeOptions::with_element_memory_limit`, defaulting to 32 MiB. *This will break your existing workloads* if you expect and accept large numbers of absent messages within repeated fields. If a child message's struct is ~200 bytes, an absent instance of it inside a repeated field costs 2 bytes on the wire and expands to that ~200-byte allocation on decode — a 100x amplification. Millions of those 2-byte entries fit inside a perfectly reasonable 4 MiB encoded message: 4 MiB of them is 2,097,152 elements and roughly 400 MiB of allocation. `with_element_memory_limit` bounds the memory such fields may consume, charging each element's own footprint so that a 20-byte struct and a 200-byte struct are each handled on their merits. It *complements* `with_unknown_field_limit` rather than subsuming it — the two limits are applied separately, and map entries and view decoding are charged the same way. Adjust either default if it does not meet your needs.

### Performance improvements

Multiple changes in this release improve decode performance:

- Singular message fields are now stored inline in message structs by default (previously, they were boxed).
- Packed fixed-width payloads decode in one bulk call.
- Plain-varint payloads hoist the per-element buffer dispatch out of the loop.
- Cross-crate inlining of generated view field decoding is restored (an unintentional regression).

Together the packed-decode changes cut decode latency by **36%** on a 1024-element columnar batch and **16%** on shorter packed arrays, primarily through fewer allocation calls and better inlining; restoring view inlining is worth **up to 32%** on view decoding. Results depend heavily on code layout. Our benchmarks build with `lto = true`, `codegen-units = 1`, and `-Cllvm-args=-align-all-nofallthru-blocks=6 -Cllvm-args=-align-loops=64` in an attempt to get consistent results, and even then there is a reproducibility floor of roughly ±5%. We have watched a hot loop move ~20% with *byte-identical machine code*, purely from where it landed relative to a cache line — so keep that in mind for your own benchmarking and production builds.

### Breaking changes at a glance

Each of these has fuller migration notes in the section below.

- **`WirePayload` is now opaque** — a struct with private fields and `WirePayload::borrowed(..)` / `::owned(..)` constructors, in place of the 0.8.0 `Borrowed(&[u8])` / `Owned(Bytes)` enum. The reason is that a variant holding exactly the field's bytes cannot see the wire buffer around them, which is what the slack-aware UTF-8 validator needs to take its fast path; the opaque payload carries that tail, so `to_str` now reaches the validator on the custom-`ProtoString` decode path — the one `string` site the 0.8.0 UTF-8 work missed. Code that only calls the accessors is unaffected. Constructing a payload lowercases to `::borrowed(..)` / `::owned(..)`, and matching on the variants moves to the accessors, with `is_owned()` covering the take-the-`Bytes`-only-when-free pattern.
- **Singular message fields are inline** — codegen emits `MessageField<T, ::buffa::Inline<T>>`, laid out as `Option<T>`, so a singular submessage no longer costs a heap allocation per field. Recursive fields are detected and stay boxed automatically. Reading and writing fields through the `MessageField` API is unchanged, so most code that touches the structs needs no edit at all; what breaks is an explicit `MessageField<Foo>` type annotation, which still names the boxed form and will now mismatch the field's declared type. Drop the annotation and let the representation infer. Note the tradeoff this makes: an unset inline field costs `size_of::<T>()` where a boxed one cost a pointer, so for a large submessage that is usually absent, `box_type_in(PointerRepr::Box, &[".pkg.Msg.field"])` restores the old behaviour per field.
- **`OwnedView::to_owned_message` is now infallible.** It became fallible in 0.8.0 as a deliberate part of the CVE-2026-55407 fix, which put view-to-owned conversion under the decode-time limit; 0.8.1's accounting fix then made that error unreachable for any wire-decoded view, so the `Result` is now dead weight. Delete the `?` / `.unwrap()` at call sites whose receiver is an `OwnedView` or a generated `FooOwnedView`. Plain view types (`FooView::to_owned_message`) stay fallible, because hand-written impls and `push_raw`-built views can still legitimately fail.
- **Encoders take `&mut impl EncodeSink`** instead of `&mut impl BufMut`, so that a sink can flush segments without copying them. Callers passing `Vec<u8>`, `BytesMut`, or any other `BufMut` are source-compatible through the blanket impl and need no change; a hand-written `Message` / `ViewEncode` impl updates its signature, and one that reached for `BufMut` methods beyond the encoders' own subset (`put_u8`, `put_slice`, the little-endian fixed-width writers) must assemble into a concrete buffer first.
- **The size helpers take `u64`** — `types::put_len_delimited_header`, and `map_codec::field_len` / `message_field_len`. This is what makes the 2 GiB ceiling enforceable: sizes have to accumulate in a type that cannot wrap before anything can check them against a limit. Bare integer literals still infer, and a `u32` variable widens with `u64::from(..)`, so hand-written call sites are usually a small edit or none. **Checked-in generated code will not compile until it is regenerated** — code from earlier `buffa-codegen` passes a `u32` into `put_len_delimited_header` and accumulates `field_len` into a `u32`. An external `ExtensionCodec` impl also swaps its required method to the fallible `try_encode` / `try_encode_one`.

MSRV remains 1.75.

### Breaking changes

- **`WirePayload` is now an opaque struct.** The 0.8.0 public-variant enum (`Borrowed(&[u8])` / `Owned(Bytes)`) is replaced by a struct with private fields, the same accessors (`as_slice`, `to_str`, `into_bytes`, plus new `len` / `is_empty` / `is_owned`), and `WirePayload::borrowed(&[u8])` / `WirePayload::owned(Bytes)` constructors. `ProtoString` / `ProtoBytes` `from_wire` implementations that use the accessors are unaffected; code that *constructed* `WirePayload::Borrowed(..)` / `::Owned(..)` migrates by lowercasing to `::borrowed(..)` / `::owned(..)`; code that *matched* on the variants moves to the accessors — `is_owned()` covers the take-the-`Bytes`-only-when-free pattern. The reshape lets a borrowed payload carry the surrounding wire-buffer tail, so `to_str` now reaches the slack-aware UTF-8 validator on the custom-`ProtoString` decode path (it was the one `string` decode site #241 didn't cover).

- Singular message fields are now stored inline by default: codegen emits `MessageField<T, ::buffa::Inline<T>>` (laid out as `Option<T>`, no per-field heap allocation) for every non-recursive field. Recursive fields are detected and stay on `Box` automatically. (#248)

To restore the old behaviour for specific fields (e.g. large or rarely-set submessages), use `box_type_in(PointerRepr::Box, &[".pkg.Msg.field"])`; for the old global default, `box_type(PointerRepr::Box)`. Explicit `MessageField<Foo>` type annotations now mean the boxed form and will mismatch the new default — drop the annotation and let `P` infer from the field's declared type (or, for a standalone value with no pinning context, write `MessageField::<Foo, buffa::Inline<Foo>>::some(x)`).

`box_type_in` / `box_type_custom_in` now normalize a missing leading dot on each path; previously a dotless path silently matched nothing.

- `OwnedView::to_owned_message` and the generated `FooOwnedView::to_owned_message` are now **infallible**, returning the owned message directly instead of `Result<_, DecodeError>`. Every `OwnedView` constructor wire-decodes its view (or, for `unsafe from_parts`, requires wire-decode provenance as part of its strengthened safety contract), and since 0.8.1 a view produced by wire decoding always converts — so the `Result` only ever encoded an unreachable error path. Migration: on call sites whose receiver is an `OwnedView` or a generated `FooOwnedView` handle, delete the `?` / `.unwrap()` / `.expect(...)` — or otherwise unwrap the previously-returned `Result` (a `match` or `.map_err(...)` needs the same treatment). Call sites on plain view types (`FooView::to_owned_message` via the `MessageView` trait) are unchanged and stay fallible, since hand-written impls and `push_raw`-built views can still legitimately fail. **`unsafe from_parts` callers**: the safety contract now requires that the view was produced by wire-decoding the buffer, not merely that its borrows point into it — a hand-assembled view that was legal under the old wording still compiles but now panics at `to_owned_message`, so audit `from_parts` call sites for provenance. A contract violation by a buggy hand-written `MessageView` impl wrapped in `OwnedView` likewise panics with a descriptive message instead of surfacing an error that correct code could never observe. (#268)

- The u64 size-arithmetic discipline changes three public signatures: `buffa::types::put_len_delimited_header` takes `len: u64` (was `u32`), and `buffa::map_codec::field_len` / `message_field_len` take and return `u64` (`MapCodec::encoded_len` and `FIXED_LEN` likewise — that trait is sealed, so only the signatures are visible). Bare integer literals still infer; a `u32` variable widens with `u64::from(...)`. **Checked-in generated code must be regenerated**: code emitted by earlier `buffa-codegen` versions passes `__cache.consume_next()` (a `u32`) to `put_len_delimited_header` and adds `field_len` results into a `u32` accumulator, so it fails to compile against this runtime. Regenerate with your build pipeline (or `buffa-build`) after updating. `ExtensionCodec` and `extension::codecs::SingularCodec` swap their required encode method: `try_encode` / `try_encode_one` (fallible) are now required, and the panicking `encode` / `encode_one` are provided wrappers — so a codec whose encode can fail cannot accidentally leave the fallible `try_set_extension` path panicking. All in-tree codecs are updated; an external codec impl (if any exist) renames its method and wraps the result in `Ok`. Runtime behavior also changes: the existing encode entry points now **panic** on messages whose encoded size exceeds the 2 GiB protobuf limit — see the Fixed entry for the full list and the `try_encode*` escape hatch.

- `Message::write_to`/`encode` (and `ViewEncode`, the `types::put_*`/`encode_*` helpers, and generated code) now take `&mut impl EncodeSink` instead of `&mut impl BufMut`. Callers passing `Vec<u8>`, `BytesMut`, or any other `BufMut` are source-compatible via the blanket impl; manual `Message`/`ViewEncode` implementations must update their method signatures, and generated code must be regenerated with the matching codegen version. Note that `EncodeSink` deliberately exposes only the `BufMut` subset the encoders use (`put_u8`, `put_slice`, and the little-endian fixed-width writers) — a manual `write_to` that used other `BufMut` methods must assemble into a concrete buffer first. Generated `write_to` bodies now emit `put_shared_bytes_field` for `bytes` fields — copy-equivalent for `Vec<u8>`, segment-aware for `bytes::Bytes`.

### Added

- `DescriptorPool` now implements `Clone`. (#253)

- `ReflectMessageMut::try_set` / `try_clear`: checked mutation variants that return `ReflectError::FieldNotMember` instead of mutating when handed a `FieldDescriptor` from a different message or pool. (#254)

- `idiomatic_field_names` codegen option (`buffa_build::Config`, `CodeGenConfig`, protoc plugin): opt-in conversion of camelCase proto field and oneof names to snake_case Rust identifiers, prost-compatible on underscore-free names; wire, JSON, and text-format names are unchanged, and collisions resolve deterministically with an `_f<number>` suffix and a build warning. Generated structs with non-snake member names now carry a detection-scoped `#[allow(non_snake_case)]` regardless of the option. (#260)

- **`jiff` feature for `buffa-types`** (#264). Adds conversions between the well-known types and [jiff](https://docs.rs/jiff): `Timestamp` ↔ `jiff::Timestamp` and `Duration` ↔ `jiff::SignedDuration`. Gated behind the new `jiff` Cargo feature and `no_std`-compatible (`jiff` is pulled with `default-features = false` + `alloc`). Note for `chrono` users switching over: the `Duration` → `jiff::SignedDuration` conversion has no `Overflow` error mode (`SignedDuration` stores full `i64` seconds, so a well-formed proto `Duration` can never overflow it) — code that relied on `DurationChronoError::Overflow` to reject huge durations must check the proto JSON spec bound (±315,576,000,000 s) itself, or let JSON serialization enforce it.

- `exclude_package` protoc plugin option (`protoc-gen-buffa` and `protoc-gen-buffa-packaging`): drop a proto package and its subpackages from generation and from the emitted `mod.rs`. Repeatable; the leading dot is optional. Intended for option-only imports that `include_imports` pulls into `file_to_generate` but that are never referenced as message fields (e.g. `buf.validate`, `gnostic`). Both plugins route exclusion through the new `buffa_codegen::package_is_excluded` predicate, so their output sets stay in sync. (#279)

- `MessageField<T, P>` now has a consuming `map` combinator, equivalent to `into_option().map(f)`, for Option-style transformation of optional message fields. (#280, #282)

- Vectored ("rope") encode: the new `EncodeSink` trait abstracts the encode output, and the `Rope` sink captures large `bytes::Bytes` fields (and, via `Rope::with_backing`, large borrowed view fields) as reference-counted segments instead of copying them — encoding a message dominated by one large payload costs O(header) instead of O(payload). Contiguous callers are unaffected: every `BufMut` is an `EncodeSink` through a blanket impl. `ProtoBytes` gains a provided `as_shared` method so custom `Bytes`-backed representations can opt in, and `RopeBuf` adapts a finished rope to `bytes::Buf` with vectored-I/O support.

- **Package-root `FILE_DESCRIPTOR_SET_BYTES` re-export** (#278). The embedded descriptor-set bytes were only reachable through the reserved `__buffa` sentinel module; generated packages now re-export the constant at the package root alongside `descriptor_pool()`, making `pkg::FILE_DESCRIPTOR_SET_BYTES` the supported access path.

- **`buffa-remote-derive`: derive macros for newtypes over remote types** (#212, #251). New proc-macro crate with `ProtoString`, `ProtoBytes`, `ProtoList`, `ProtoBox`, and `MapStorage` derives that generate the buffa owned-type trait impls (plus `Deref`/`AsRef`/`From` conversions) for a single-field newtype wrapping a foreign type, mirroring serde's `remote` attribute pattern. Covers the binary codec only; serde/`Arbitrary`/reflection forwarders remain hand-written. Contributed by @rsd-darshan.

- **Path-scoped editions feature overrides** via `override_feature_in(path, FeatureOverride)` — descriptor feature injection for integrators working with protos they cannot modify, applied as if the proto had been migrated to editions with that feature set at the matched paths. The supported override set is the `FeatureOverride` allowlist enum; the first entry is `enum_type:OPEN`, with `open_enums_in(&[...])` as shorthand: selected closed enums (or individual closed enum fields) generate as `EnumValue<E>`, making unknown wire values directly visible as `EnumValue::Unknown(n)` for prost-parity migrations or memory-optimized builds with `preserve_unknown_fields(false)`. Enum-type rules flow into the embedded reflection descriptor pool, so runtime reflection and dynamic JSON agree with the generated types. Rules that match nothing produce a generation-time warning. Default-off; existing output and semantics are unchanged. (#269)

- **`buffa-remote-derive`: optional `as_shared` override on `derive(ProtoBytes)`** (#294). `#[buffa(remote = ..., as_shared = path)]` generates the encode-side `ProtoBytes::as_shared` hook, letting a remote bytes newtype that stores a `bytes::Bytes` splice into segmented (`Rope`) sinks by reference count instead of being copied. Without the key the trait default (`None`, copy) still applies.

- **`DecodeOptions::with_element_memory_limit` bounds the memory a decode materializes in the elements of length-delimited containers** — repeated message, string and bytes fields, and map entries — defaulting to 32 MiB (`DEFAULT_ELEMENT_MEMORY_LIMIT`) where it was previously unbounded (#301). These elements cost far more decoded than encoded, which no existing option bounded: an empty repeated message element is 2 bytes on the wire and `size_of::<T>()` in the `Vec` it lands in — measured at 256 bytes for a message of a few `Vec`/`String` fields, a 128x ratio, so 4 MiB of them forced ~512 MiB. `with_max_message_size` cannot help, because it bounds the bytes going in rather than what they expand into. Empty `bytes` and `string` elements amplify 16x and 12x by the same route, and a `map<string, Message>` entry amplifies like a repeated message: an omitted value still materializes, and a few bytes of key buy a distinct slot. The budget is charged by element footprint and shared across the whole decode tree, so a limit means the same amount of memory whatever the element size, and nesting cannot multiply the ceiling. The owned, view and reflective (`DynamicMessage`) decoders are all bounded. Packed scalar fields are never charged: their worst case is a 1-byte varint becoming a 4-byte `i32`, and bounding them would reject columnar payloads that carry millions of elements by design. Lazy views are not charged either — they borrow byte slices at decode and materialize on access. **This can reject input that previously decoded.** A decode materializing more than 32 MiB of such elements now fails with `DecodeError::ElementMemoryLimitExceeded`; raise the budget with `with_element_memory_limit` for trusted input that legitimately decodes into more. Note `Vec` grows by doubling, so peak resident memory can reach roughly twice the budget — the budget bounds what is materialized, not what the allocator reserves.

- **Budget-checked encode entry points** (`try_encode_bounded`, `try_encode_view_bounded`).

`Message::try_encode_bounded(max_bytes, buf)` and `ViewEncode::try_encode_bounded` perform a single size pass (populating the `SizeCache`) and reject the encode before `write_to` runs if the encoded size exceeds the caller-supplied budget, so nothing reaches `buf` on `Err` — including bytes a caller had already framed into it. `SizeCachePool::try_encode_bounded` and `try_encode_view_bounded` are the pooled equivalents, and both traits also carry a `*_with_cache` form for callers that manage their own `SizeCache`. All of them return the encoded body length on `Ok`, saving a second `try_encoded_len` call when the length is needed for metrics or framing.

A new `EncodeError::ExceedsBudget { len, max_bytes }` variant carries the exact encoded size and the budget that was exceeded. `EncodeError::MessageTooLarge` takes precedence when the message also exceeds the 2 GiB protobuf limit.

### Changed

- **`smoothutf8` bumped to 0.2.3.** The decode hot path picks up the 0.2.1–0.2.3 performance work: `verify_with_slack` ASCII improves 38–64% at 1–32 bytes (inline-partition fix) and 28–39% at 32–512 bytes on aarch64 (NEON `ascii_skip`), and the safe `verify` tail rewrite improves 1–4-byte inputs up to 5.9×. `wasm32` targets now run the portable shift-DFA validator instead of delegating to `core::str::from_utf8`. buffa's call site moves from the deprecated `to_str` alias to its new name `from_utf8`; behavior is unchanged.

- Documented the struct evolution policy for generated types: exhaustive struct literals and destructuring of generated message/view structs are not covered by semver. See the `Message` trait docs. (#202, #244)

- `Tag::new` is now `#[inline]`, allowing the per-field-write call in generated `write_to` code to inline in optimized builds without LTO (cargo's default release profile). Measured up to ~13% fewer encode instructions on encode-heavy workloads. No API change. (#257)

- Packed varint-family repeated fields (`int32`/`int64`/`uint32`/`uint64`/`sint32`/`sint64`/`bool`, and open enums) now decode each element through new force-inlined `buffa::types::decode_*_packed` helpers, removing the per-element out-of-line call from the generated packed loops. Measured on a quieted bare-metal A/B at the layout-normalized profile: −16–30% on packed-varint-dense decode/merge and −5–19% on `decode_view` across every benchmark shape (via the resulting `decode_varint` code-placement shift), at the cost of ~+2–4% on one dense-small-message synthetic (`google_message1` owned decode/merge). Pair regenerated code with a buffa runtime that has the `decode_*_packed` helpers — code generated by this `buffa-codegen` does not compile against older runtimes, so a stale lockfile resolving an older caret version fails with `cannot find function decode_*_packed`; `cargo update -p buffa` fixes it. The plain `decode_*` helpers are unchanged.

- **`source_code_info` is stripped from the embedded `FileDescriptorSet`** (#278). Codegen consumes source info for doc comments, but the runtime `DescriptorPool` never reads it, so embedding it only cost binary size — the well-known-types package shrank from 34,939 to 2,428 embedded bytes (-93%). Classified as non-breaking because the bytes were previously only reachable through the reserved `__buffa` sentinel module — but note the content change is silent: code that reached in anyway and forwarded the bytes to something that reads proto comments will see them disappear without a compile error. Consumers that need proto comments at runtime should build a descriptor set directly with `protoc --include_source_info` or `buf build`.

- Docs: document the idiomatic `.into()` conversions for `MessageField` and `EnumValue`, and explain why message types are generated from `.proto` rather than derived. (#249)

- Packed fixed-width payloads (fixed32/sfixed32/float, fixed64/sfixed64/double) now decode in one bulk call (`buffa::types::extend_packed_*`): the payload length is validated against the element width up front, the exact element count is reserved, and elements convert via `chunks_exact` + `from_le_bytes`, which optimizes to a bulk copy on little-endian targets. Applies to view decode and to owned decode into the default `Vec` when the payload is contiguous in the current chunk; fragmented buffers and custom list representations keep the per-element loop. Behavior note: on those bulk paths a misaligned (truncated) packed payload now fails without partially extending the field — previously the leading complete elements were pushed before the error; the error itself is unchanged (`DecodeError::UnexpectedEof`), and the per-element fallback paths keep the old partial-extension behavior.

- Packed plain-varint payloads (int32/int64/uint32/uint64/sint32/sint64/bool) now decode through slice-specialized bulk extenders (`buffa::types::extend_packed_*`): one pre-allocation reserve up front (each decode path keeps the policy it had with the per-element loop: views reserve the exact count from `count_varints`, owned decode reserves the payload byte length as an upper bound), then an element loop with the per-element buffer dispatch hoisted out — 1-2-byte varints (the common case for ids, tokens, and small values) decode inline with no per-element chunk or remaining checks, longer elements fall through to the unrolled slice decoder. Applies to view decode and to owned decode into the default `Vec` when the payload is contiguous; fragmented buffers, custom list representations, and enums keep the per-element loop. A payload whose final byte has its continuation bit set (malformed trailing element) falls back to the per-element decoder, so accept/reject behavior and partial-extension semantics on malformed payloads are unchanged.

- `DescriptorPool` now rejects descriptor sets with ambiguous field identities instead of building a pool whose lookups are undefined: two fields in a message sharing a number or a proto name, and a `oneof_index` that names no oneof in the containing message. The last of these also fixes a real bug — an out-of-`u16` index was silently dropped, leaving the field with oneof presence but no oneof membership. Fields resolving to the same JSON name are rejected only where protobuf treats JSON as fully supported (`json_format = ALLOW`, i.e. proto3 and editions) and the message has not set `deprecated_legacy_json_field_conflicts`, so every descriptor set protoc emits still loads. protoc rejects the rest at compile time. (#300)

- `DescriptorPool` now registers messages, enums, services, methods, extensions, and enum values in one symbol table, so a descriptor set that declares the same fully-qualified name twice is rejected at construction rather than building a pool where one declaration shadows the other. This catches collisions the pool previously accepted — a service and a message sharing a name, a duplicate RPC method, a duplicate enum value name — all of which protoc rejects at compile time. Numeric enum aliases under `allow_alias` are unaffected. (#302)

- View decoding is laid out for payloads that match the schema: the routes that preserve an unrecognized field or enum value are marked `#[cold]`. Behaviour is unchanged. (#276)

### Fixed

- `DescriptorPool::add_file_descriptor_set` is now transactional: a failed add (e.g. an unresolvable type name) leaves the pool unchanged instead of retaining placeholder descriptors and name entries that made a corrected retry fail with `DuplicateName`. (#253)

- `DynamicMessage::set` / `clear` now validate field-descriptor membership in release builds and panic on a foreign descriptor, instead of silently writing to whatever field shares its number. Previously the check was a `debug_assert!` only. (#254)

- JSON: quoted integer strings in decimal/exponent notation (e.g. `"9007199254740993.0"`, `"9.007199254740993e15"`) now parse exactly instead of routing through `f64`, which silently rounded magnitudes above 2^53. Non-integral and overflowing strings are still rejected. (#255)

- **Encode now enforces the protobuf 2 GiB message-size limit.** Previously encoding was infallible: a message whose encoded size crossed 2^31-1 bytes serialized silently into a blob that no conforming decoder — including buffa's own (`DecodeError::MessageTooLarge`) — would read back, and sizes past 4 GiB wrapped `u32` arithmetic into corrupt output. Generated `compute_size` now accumulates in `u64` and saturates at each node's return (`buffa::saturate_size`), and every provided encode entry point on `Message`, `ViewEncode`, generated lazy views, and `DynamicMessage` checks the total against the new `buffa::MAX_MESSAGE_BYTES` constant. **Behavior change:** the existing entry points (`encode`, `encode_to_vec`, `encode_to_bytes`, `encode_length_delimited`, `encoded_len`, `encode_with_cache`) now panic on over-limit messages (previously they returned decoder-rejected or corrupt bytes); new `try_encode`, `try_encode_with_cache`, `try_encoded_len`, `try_encode_length_delimited`, `try_encode_to_vec`, and `try_encode_to_bytes` twins return `Err(EncodeError::MessageTooLarge)` instead — `EncodeError` gains its first variant. Fallible variants also cover the eager re-encode paths: `ExtensionSet::try_set_extension` and `Any::try_pack` (message-typed extension values and `Any::pack` encode their payload on the spot, so the panicking originals document the new panic and these twins return the error instead). In debug builds `SizeCache::consume_next` additionally rejects over-limit slots as a backstop for callers driving `compute_size`/`write_to` directly.

- `DynamicMessage::try_set` now rejects `Value`s whose runtime shape does not match the target field descriptor — repeated elements, map keys and values, and nested messages of the wrong type included — and `set` consequently panics on shapes it previously accepted and encoded as corrupt tag-only wire output. Invalid values planted through direct mutable field access are omitted during encode (whole field, with `encoded_len` in agreement) instead of corrupting the wire. (#272)

- 64-bit integer JSON helpers now reject unquoted decimal/exponent numbers at or above 2^52 in magnitude. serde_json's default float parsing is not correctly rounded, and from 2^52 a one-ulp parse error is a whole integer — an unquoted integer token there could silently decode to the adjacent `i64`/`u64`. Below 2^52 the same error breaks integrality and is rejected loudly by the existing exactness check. Quote large integer values to parse them exactly. (#274)

- `buffa-build` Protoc mode now emits `cargo:rerun-if-changed` for imported `.proto` files from the generated descriptor set when they resolve under configured include roots, so editing transitive imports reruns codegen without requiring a clean build. (#275)

- Editions `LEGACY_REQUIRED` fields with an explicit `default = ...` now honor the declared default consistently in `Default::default()`, `clear()`, and reflection presence checks. Previously `clear()` reset such fields to the type default instead of the declared default.

- **Reflective `set` adopts message values from another descriptor pool** (#297). A generated type reflects against its defining crate's `DescriptorPool`, so a nested well-known-type (or any cross-package) message reached through the `ReflectMessage` vtable could never be pointer-identical to the referencing pool. `DynamicMessage::try_set` rejected such values with a self-contradictory error (`expects message google.protobuf.Duration, got message google.protobuf.Duration`), which made the rebuild walk `for_each_set` + `set(fd, vr.to_owned())` panic for any message with a WKT field. Same-typed values from a foreign pool are now re-homed into the target pool by a wire round-trip; a genuinely wrong type is still rejected. Callers that relied on the previous cross-pool rejection as a provenance check must compare `ReflectMessage::pool` themselves. Adds `MapValue::into_entries`.

- Code fences and indented code blocks in proto comments are no longer compiled as doctests in the consuming crate, so a comment carrying a non-Rust snippet no longer breaks `cargo test` downstream. An unannotated fence becomes `text` and any other keeps its language and gains `ignore`, so a `rust` fence is still syntax-highlighted. Tilde fences are handled like backtick fences, and a fence the author left open is closed at the end of the comment instead of swallowing the doc text after it. (#307)

- **Restore cross-crate inlining for generated view field decoding** (#298). Generated `merge_view_field` methods now carry an inline hint, allowing the optimizer to avoid a per-field call on zero-copy view workloads.

- Owned decoding now counts preserved unknown closed-enum values against the configured unknown-field limit, matching view decoding and preventing packed values from bypassing the allocation guard.

- The reflective decoder (`DynamicMessage`) no longer drops an existing singular message field when a later wire occurrence of that field fails to decode. A truncated length varint or an over-long declared length left the field cleared, silently discarding data decoded from earlier occurrences; the partially-merged value is now retained, matching the owned decoder's merge semantics. (#299)

- The reflective decoder (`DynamicMessage`) no longer clears a oneof's active member when the replacement on the wire fails to decode. A malformed varint, a truncated nested message, a mismatched group terminator, or invalid UTF-8 left the oneof empty, discarding the member that had decoded successfully; siblings are now cleared only once the replacement decodes. (#303)

- The reflective decoder (`DynamicMessage`) now routes unknown values of a closed enum to unknown fields instead of materializing them as `Value::EnumNumber`, matching the generated decoder and the proto2/editions spec. Singular, oneof, extension, unpacked repeated, packed repeated, and map-value contexts are all covered, and each preserved value is charged against the decoder's unknown-field allowance on the same terms as the generated path — once per value, or once per entry for maps. Open enums are unaffected. (#304)

[0.9.0]: https://github.com/anthropics/buffa/compare/v0.8.1...v0.9.0

## [0.8.1] - 2026-07-01

A single-fix patch release: unknown-field limit accounting for zero-copy
views now matches owned conversion exactly, establishing the guarantee that
a view which decodes successfully always converts to an owned message. No
API changes, and regenerating code is not required — the fix lives in the
runtime.

### Fixed

- **Zero-copy view decoding now charges the unknown-field limit per
  re-materializable field** — one per unknown record plus, for unknown group
  records, one per nested field — instead of one per coalesced span, and
  conversion replays under exactly the field budget and group-nesting depth
  recorded at decode time (previously a fixed recursion limit, which could
  reject deep unknown groups decoded under a raised `with_recursion_limit`).
  Decode-time accounting now matches what `to_owned_message` re-materializes,
  which gives views a guarantee: **a view produced by `decode_view` always
  converts via `to_owned_message` without error** (the `Result` remains for
  hand-written impls and `push_raw`-built views). **Behavioral tightening:**
  payloads whose unknown-field count exceeds the limit but previously slipped
  through view decode via span coalescing — e.g. a ~2 MiB run of >1M
  contiguous 2-byte unknown records under the default limit, or an unknown
  group with more nested fields than the limit — now fail at view decode with
  `UnknownFieldLimitExceeded`. Consumers that converted such views already
  got this error at conversion; view-only consumers that re-encoded such
  payloads without converting (e.g. a zero-copy passthrough proxy) now see it
  at decode — raise the bound with `DecodeOptions::with_unknown_field_limit`
  if such payloads are trusted and expected. The accounting lives in the
  runtime (`UnknownFieldsView::push_record`), so previously generated code is
  fixed without regeneration. (#266)

[0.8.1]: https://github.com/anthropics/buffa/compare/v0.8.0...v0.8.1

## [0.8.0] - 2026-06-25

The headline of this release is that the owned representation of every field
kind is now pluggable end to end: `string`, `bytes`, `repeated`, singular
message, and `map` fields each accept a crate-local type via a small
`from_wire`-style trait (`ProtoString`, `ProtoBytes`, `ProtoList`, `ProtoBox`,
`MapStorage`), so an inline-string or small-vector representation can avoid
the per-field heap allocation without giving up the generated codec. Alongside
that, UTF-8 validation on the decode path now defaults to
[`smoothutf8`](https://docs.rs/smoothutf8) with the slack-buffer fast path —
view decode is +15–22% on the string-heavy benchmark messages — and an opt-in
`FooLazyView` family lets a caller decode a few fields of a large message
without recursing into untouched sub-trees. There are eight breaking changes,
all on the trait surface or generated-code shape; **regenerate code with the
matching `buffa-codegen`**, then the convenience entry points (`decode`,
`decode_from_slice`, `merge_from_slice`, `DecodeOptions`) are unchanged.

### Added

- **`WirePayload::to_str`** (#241) — borrow the payload as a `&str` if valid
  UTF-8, using buffa's UTF-8 validator (so it picks up `fast-utf8`).
  Convenience for `ProtoString::from_wire` implementations; `buffa-smolstr`
  now uses it.
- **`HasMessageView::decode_view` / `decode_view_with_options`** (#240) —
  defaulted methods so generic code bounded on `M: HasMessageView` can write
  `M::decode_view(buf)` instead of the associated-type path
  `<M as HasMessageView>::View::decode_view(buf)`. Additive; the existing
  `MessageView::decode_view` is unchanged.
- **`MessageField::unwrap` / `expect` and `From<MessageField<T, P>> for
  Option<T>`** (#240) — consume a `MessageField` directly (`field.unwrap()`,
  `field.expect("…")`, `field.into()`) without the `.into_option().unwrap()`
  round-trip. Both are `#[track_caller]` and panic on an unset field; prefer
  `ok_or` / `ok_or_else` for fallible contexts. Additive.
- **`buffa::SizeCachePool` — opt-in reuse of the encode size-cache spill
  allocation** (#225). Every `encode` / `encoded_len` builds a fresh
  `SizeCache`; its inline storage is free, but a message with more than the
  inline capacity of nested length-delimited sub-messages (deeply nested,
  repeated-sub-message shapes) spills to a heap `Vec` on every encode.
  `SizeCachePool` is a caller-owned free-list of those spill buffers — keep one
  in a `thread_local!` or a request/connection context and call `pool.encode`,
  `pool.encode_view`, or `pool.encoded_len` to reuse one allocation across many
  encodes. buffa holds no global state; only the spill `Vec` is pooled (each
  cache's inline array stays on the stack), so routing small messages through a
  pool costs only a `Vec` pop/push of an empty buffer — no allocation, no
  thread-local, no synchronization — and the pool is `alloc`-only (`no_std`-OK).
  Bounded by `max_buffers` (free-list length) and `max_capacity` (per-buffer
  capacity, shrunk on return). Also adds `SizeCache::with_spill_buffer` /
  `into_spill_buffer` to source/sink the spill buffer for manual reuse. Additive
  and non-breaking; the default `encode` path is unchanged.

- **Custom owned `string` types for `map` keys and values** (#222). A `string_type`
  rule (`string_type_custom` / `string_type_custom_in`) now also applies to a
  `map<string, V>` key and a `map<K, string>` value — one rule on the map field
  path covers both slots of a `map<string, string>` — mirroring how `bytes_type`
  already reaches `map<K, bytes>` values. The element decodes/encodes through the
  new sealed `buffa::map_codec::ProtoStringMap<S>` codec; no new build knob. The
  wire format is unchanged and view types still borrow `&str`. Requirements on
  the custom type when used in a map: `Hash + Eq` (or `Ord` for
  `map_type(BTreeMap)`) for a key; `serde::Serialize` / `Deserialize` for JSON;
  and — because the map paths have no per-key generic shim — a crate-local
  newtype (vtable reflection emits `ReflectMapKey` / `ReflectElement` for it) and
  its own `Arbitrary` impl under `generate_arbitrary`. Custom-string-keyed maps
  whose value needs proto3-JSON encoding (int64/float/bytes) serialize through a
  new `proto_str_key_map` `with`-module (the existing `proto_map` requires
  `Display + FromStr`, which a `ProtoString` need not implement).

- **Pluggable owned map container for `map<K, V>` fields** (#210). A new
  `buffa::MapStorage` trait (with associated `Key` / `Value` types) selects the
  owned map collection, via `buffa_build`'s `map_type` / `map_type_custom` knobs.
  The default stays `HashMap`; `BTreeMap` is a zero-dependency built-in giving
  deterministic (reproducible) encoded bytes, and a crate-local newtype can wrap
  any other map (e.g. `IndexMap`). JSON and `arbitrary` work for every proto map
  key/value type regardless of the container — the proto-JSON `with`-modules and
  the `arbitrary` shim are generic over `MapStorage`. The wire format is
  unchanged; only the in-memory collection changes, and view types are
  unaffected.

- **Pluggable owned `string` / `bytes` types via `from_wire`** (#206). A new
  `buffa::ProtoString` / `buffa::ProtoBytes` trait selects the owned
  representation of `string` / `bytes` fields, via `buffa_build`'s
  `string_type_custom` / `bytes_type_custom` knobs. Each trait has one method,
  `from_wire(WirePayload<'_>) -> Result<Self, DecodeError>`, so a representation
  decides validation and borrow-vs-own itself — an inline-capable type avoids
  the transient `String` / `Vec<u8>` allocation a `From<String>` decode path
  would force. The built-in `String` and `Vec<u8>` are the default
  implementations; `buffa-smolstr` is the worked newtype example for a foreign
  type. **Breaking removal:** the curated `string_type` presets (the
  named-crate enum that previously selected `compact_str` / `ecow` /
  `smol_str`) are dropped — use `string_type_custom` with a crate-local
  newtype instead. The wire format is unchanged.

- **Pluggable owned collection for `repeated` fields** (#208). A new
  `buffa::ProtoList<T>` trait (`Deref<Target = [T]> + FromIterator<T> +
  From<Vec<T>> + Default { push, reserve }`) selects the owned collection
  for `repeated` fields, via `buffa_build`'s `repeated_type` /
  `repeated_type_custom` knobs. The default stays `Vec<T>` and generated
  output is byte-identical; the custom path takes a `*`-templated type
  (e.g. `"::my_crate::SmallVecRepeated<*>"`). The collection must be
  growable — the decoder appends one element per wire element with no
  capacity check, so a fixed-capacity collection would panic on oversized
  input rather than return a decode error. View types are unaffected.

- **Pluggable owned pointer for message fields** (#209). A new
  `buffa::ProtoBox<T>` trait (`Deref<Target=T> + DerefMut { new, into_inner }`)
  selects the smart pointer that a singular message field's `MessageField` wraps
  — and the pointer of a **boxed oneof message/group variant** — via
  `buffa_build`'s `box_type` / `box_type_custom` knobs (the custom path takes a
  `*`-templated type, e.g. `"::my_crate::SmallBox<*>"`). A oneof variant opted
  into inline storage via `unbox_oneof` takes precedence and gets no pointer;
  recursive variants stay pointered and so accept a custom pointer. The
  default stays `Box<T>` and generated output is byte-identical. Only
  exclusively-owned pointers qualify (`Rc`/`Arc` are excluded — the decoder
  merges in place via `DerefMut`); inline pointers like `SmallBox` avoid the
  per-field heap allocation. **Source-breaking note:** `MessageField<T>` gained
  a defaulted pointer type parameter (`MessageField<T, P = Box<T>>`), so a
  *standalone* `MessageField::some(x)` / `none()` with no pinning context now
  needs a type annotation (`MessageField::<T>::some(x)`); struct-literal and
  typed-assignment construction are unaffected. Added `MessageField::from_pointer`
  (the generic counterpart to the `Box`-only `from_box`).

- **`idiomatic_imports` option** (#189). `buffa_build::Config::idiomatic_imports(true)`
  (also `CodeGenConfig` and `protoc-gen-buffa`'s `idiomatic_imports=true`)
  emits a `use`-backed short-name re-export at the package root under
  `file_per_package` layout, so a generated type is reachable as
  `pkg::Foo` instead of `pkg::foo_module::Foo`. Off by default; the file
  layout and the wire format are unchanged.

- **`#[diagnostic::on_unimplemented]` hints on the custom-type traits** (#229).
  `ProtoString`, `ProtoBytes`, `ProtoList`, `ProtoBox`, and `MapStorage` now
  carry diagnostic hints so a `*_type_custom` knob pointed at a foreign type
  produces a "wrap it in a crate-local newtype" message instead of the raw
  orphan-rule / unimplemented-trait error. Gated behind
  `rustversion::attr(since(1.78), …)` for the MSRV.

- **`examples/custom-types` — end-to-end pluggable owned types** (#234). A
  runnable example crate that compiles a `.proto` with every owned-type knob
  (`string_type_custom`, `bytes_type_custom`, `repeated_type_custom`,
  `map_type_custom`, `box_type_custom`) pointed at crate-local newtypes
  wrapping `flexstr`, `smallvec`, `indexmap`, and `smallbox`, then round-trips
  a record through binary and JSON. The newtypes are the copy-paste template
  for bridging a foreign storage type past the orphan rule.

- **Docker-free conformance runs** (#192). `task conformance-tools-local`
  builds `conformance_test_runner` from the pinned protobuf tag into
  `.local/bin/` and `task conformance-local` executes the same seven runs
  as the Docker path with the same failure lists — for dev environments
  without a Docker daemon or GHCR access.

- **Opt-in lazy views: the additive `FooLazyView` family** (#188). With
  `Config::lazy_views(true)` (plugin: `lazy_views=true`), each message
  additionally generates a `FooLazyView<'a>` implementing the new
  `buffa::LazyMessageView` trait — the eager `FooView` family is unchanged
  and output is byte-identical with or without the flag. `decode_lazy`
  performs one non-recursive scan, recording singular/repeated message
  fields as undecoded byte ranges (`LazyMessageFieldView` /
  `LazyRepeatedView`) that decode on access via fallible by-value accessors
  (`.get()`, `.get_or_default()`, iteration), so reading a few fields of
  many large sub-messages no longer allocates or recurses into untouched
  sub-trees (~12× less allocation churn on the issue's workload; ~200×
  faster when only 1% of items are read). Proto merge semantics are
  preserved via per-occurrence fragments merged on access; the recursion
  depth and unknown-field allowance recorded at each deferred field are
  replayed per access (per-subtree capture of the shared pool), so
  `DecodeOptions` limits flow through `decode_lazy_view`. Conversions are
  fallible (`to_owned_message() -> Result`), the lazy `Serialize` impl
  surfaces deferred errors as serde errors, and re-encoding replays
  recorded fragments verbatim without validating them. Groups, oneof
  message variants, map message values, and extern-typed fields (WKTs,
  `extern_path`) stay eager inside the lazy view; the lazy family has no
  reflection/`OwnedView`/text surface. A dedicated `BUFFA_VIA_LAZY`
  conformance runner mode covers the lazy decoder against the full corpus.

- **Customizable feature-gate names** (#183). `CodeGenConfig::feature_gate_names`
  (exposed as `buffa_build::Config::{json,views,text,reflect}_feature_name` and
  `protoc-gen-buffa`'s `{json,views,text,reflect}_feature=` options) renames the
  crate features that `gate_impls_on_crate_features` conditions the generated
  impls on — e.g. gating the serde JSON impls behind a feature named `serde`
  instead of `json`. Defaults are unchanged; the knob is inert unless gating is
  enabled. A name that is not a valid Cargo feature name fails generation with
  an error when its gate is active — the alternative is a permanently-false
  `#[cfg]` that silently compiles the gated impls away.

- **`buffa-build` / `buffa-codegen`: `oneof_attribute`** (#167) — attach Rust
  attributes to generated oneof enums only (not message structs, not regular
  enums), matched against the oneof's fully-qualified path
  (`.pkg.Message.oneof_name`) with the same prefix rules as `type_attribute`.
  Completes the `type` / `message` / `enum` / `field` attribute family for
  the case where a oneof needs a different attribute set than the
  surrounding types.

- **Unknown-field decode limit bounds decoder memory amplification** (#184).
  Unknown wire data can occupy ~20× more memory decoded than encoded:
  every 2-byte unknown varint field materializes a ~40-byte
  `UnknownField`, so a 64 MiB payload of minimal unknown fields (flat or
  nested in a group) could force over 1 GiB of heap — not bounded by
  `with_max_message_size`, which only caps input length. Decoding now
  counts every materialized unknown field against a limit shared across
  the whole decode call and fails with the new
  `DecodeError::UnknownFieldLimitExceeded` when it is exceeded. The
  default is 1,000,000 fields per decode (`DEFAULT_UNKNOWN_FIELD_LIMIT`),
  capping slot overhead at ~40 MB, and applies to all decode entry points
  including the trait-level convenience methods; tune it with
  `DecodeOptions::with_unknown_field_limit`. Unknown length-delimited
  payload bytes are not counted against the limit — the decoder only
  allocates them once the sender has actually delivered the bytes, so
  they are bounded by the input size and governed by
  `with_max_message_size`. The limit covers owned-message and
  `DynamicMessage` decoding; zero-copy views store unknown fields as
  borrowed spans and are not affected by the amplification.

- **`chrono` interop for `buffa-types`** (#163). A new off-by-default,
  `no_std`-compatible `chrono` feature adds conversions between the
  well-known `Timestamp` / `Duration` types and `chrono::DateTime` /
  `chrono::TimeDelta`: `From<chrono::DateTime<Tz>> for Timestamp` (any time
  zone; the instant is preserved), `TryFrom<Timestamp> for DateTime<Utc>`,
  `From<TimeDelta> for Duration`, and `TryFrom<Duration> for TimeDelta`. The
  last returns a new `DurationChronoError` because `TimeDelta`'s range
  (±`i64::MAX` milliseconds) is narrower than proto `Duration`'s.
  Contributed by @yordis.

- **New `buffa-yaml` crate: YAML serialization with protobuf-JSON semantics**
  (Phase 1 of protoyaml support, #155). A thin carrier layer that routes
  buffa's generated protobuf-JSON serde impls through `serde_norway`, so YAML
  I/O gets the full protobuf JSON mapping: `camelCase`/`snake_case` field
  names, quoted `int64`/`uint64`, base64 bytes, enum string names, and
  canonical well-known-type encodings. Public API: `to_string`, `to_writer`,
  `from_str`, `from_slice`, `from_reader`, plus `to_string_view` /
  `to_writer_view` for zero-copy views, and an `Error` type exposing a
  carrier-agnostic `Location { line, column }`. Requires message types
  generated with `json = true`. Contributed by @rsd-darshan.

- **Proto2 required-field presence on views** (#200). Generated view types
  (`FooView` and `FooLazyView`) for messages with proto2/editions
  `LEGACY_REQUIRED` singular fields now expose `has_<field>()` accessors
  that distinguish a field absent on the wire from one explicitly encoded
  with its default value. Scalar required fields are tracked via hidden
  `__buffa_required_seen_*` bit words; message/group required fields
  delegate to `MessageFieldView::is_set()` / `LazyMessageFieldView::is_set()`.
  The view `ReflectMessage::has()` implementation consults the same
  tracking, so reflection agrees with the inherent accessors. Owned
  messages are unchanged: they store required fields bare and their
  reflection still reports `has() == false` for a required field at its
  default value. Messages without required fields are byte-identical to
  before. `MessageFieldView::is_set` / `is_unset` are now `const fn`.

- **`type_name_prefix` option** (#199). `buffa_build::Config::type_name_prefix("Rpc")`
  (also `CodeGenConfig::type_name_prefix` and `protoc-gen-buffa`'s
  `type_name_prefix=` option) prepends a prefix to every generated message
  struct and enum type name — `message User {}` generates `struct RpcUser`,
  with views (`RpcUserView`), cross-references, and re-exports following.
  Module names, oneof enums, `extern_path`-mapped types (including
  well-known types), and the wire/JSON format are unaffected. The prefix
  must be PascalCase (an ASCII uppercase letter followed by ASCII letters
  and digits); anything else is rejected at generation time.

### Changed

- **UTF-8 validation on the decode path now uses
  [`smoothutf8`](https://docs.rs/smoothutf8)** (default-on `fast-utf8`
  feature). The view-decode hot path (`borrow_str`) and the contiguous-input
  branch of the owned-decode helpers (`decode_string`, `merge_string`) take
  `verify_with_slack` against the source buffer whenever at least 8 readable
  bytes follow the field — so the slack-buffer fast path is reached for every
  string field except one ending in the last 8 bytes of the wire buffer. The
  non-contiguous fallback and `WirePayload::to_str` take the safe
  `smoothutf8::to_str`, with `simdutf8` delegation for inputs of 128 bytes or
  more when `std` is also on. Measured on bare metal at the default x86-64
  target: view decode +15–22% and owned merge +7–15% on the string-heavy
  benchmark messages, neutral on bytes-dominated shapes. Consumers building
  with `-C target-cpu=x86-64-v3` (Haswell+, 2013–) additionally get
  smoothutf8's BMI2 shift-DFA and AVX2 ASCII prefix scan, which the smoothutf8
  README measures at ~1.6–2.2× stdlib on mixed-content input. Default builds
  gain `smoothutf8` (and `simdutf8` under
  `std`) as new dependencies; consumers already on `default-features = false`
  should add `fast-utf8` to their feature list to keep the faster validator,
  or omit it to stay on `core::str::from_utf8`. A `no_std` build with
  `fast-utf8` adds only `smoothutf8` (zero-dependency, formally verified).
  (#241)
- (**breaking**) **`protoc-gen-buffa` now rejects malformed plugin parameters**
  instead of stderr-warning or silently defaulting (#235). An unknown option
  key, a missing `=`, a non-`true`/`false` boolean value, an invalid
  `reflect_mode`, or a malformed `extern_path` now fails generation via
  `CodeGeneratorResponse.error`. Previously the default-on options
  (`unknown_fields`, `register_types`, `with_setters`) treated any value other
  than `false` as on, and unknown keys were silently ignored — typos produced
  generated code that did not match the requested config. Migration: re-run
  generation; if it newly fails, the named option was already being ignored.
  The accepted spellings have always been the only documented ones.

- **MSRV lowered from 1.87 to 1.75**, and the
  [README MSRV policy](README.md#minimum-supported-rust-version) revised:
  `rust-version` now declares the lowest toolchain the released code actually
  compiles on (verified in CI), with bumps capped at roughly twelve months
  behind stable. The 1.75 floor is set by return-position `impl Trait` in
  traits, used by `MapStorage::storage_iter`. Reaching it required only
  mechanical respellings of newer stdlib conveniences — `Option::is_none_or`,
  `i32::cast_unsigned`, `f64::abs` in `const fn` — and
  gating the six `#[diagnostic::on_unimplemented]` hints behind
  `rustversion::attr(since(1.78), …)` so they remain active on modern
  toolchains. Adds `rustversion` as a dependency of `buffa` and
  `buffa-descriptor`. (#228)

- `DecodeOptions::with_max_message_size` now clamps values above the protobuf
  2 GiB - 1 message-size limit (with a debug assertion to catch accidental
  sentinel use). `DecodeOptions::without_reader_size_limit` is the explicit
  `std`-only opt-out for EOF-bounded `decode_reader` input; slice, `Buf`,
  view, and length-delimited decode paths keep their configured cap, and
  length-delimited declared lengths never exceed 2 GiB - 1. Callers that
  used `with_max_message_size(usize::MAX)` for unbounded reader input should
  switch to `without_reader_size_limit`; in release builds, the old spelling
  now caps at 2 GiB - 1. (#236)

- `MapValueDecode::merge` now returns `Result<MapValueDecodeStatus, _>`
  instead of `Result<(), _>`, and a new `merge_entry_with_unknowns` carries
  the closed-enum-map preservation path. The trait is sealed, so downstream
  implementations are unaffected; direct callers of `merge` (rare) must
  handle the new return value. (#218)

- `SizeCache` no longer zeroes its inline slot array on construction. A fresh
  cache is built for every `encode`/`compute_size`, and because it is passed by
  `&mut` to an out-of-line `compute_size` the compiler cannot elide the unused
  tail, so the previous `[0u32; N]` initializer emitted `N/4` SSE stores on
  every encode (confirmed by disassembly). The inline storage is now
  `[MaybeUninit<u32>; N]`, written only for the slots actually used; a slot is
  always written by `reserve` before `len` advances past it and read only at
  indices `< len`, so the single `assume_init` in `consume_next` is sound. This
  invariant is private to the `size_cache` module (no external code can break
  it — worst case is a panic, never UB) and is checked mechanically in CI by a
  Miri job over the `size_cache` tests. No API or wire-format change. (#223)

- **Default `map<K,V>` hasher is now `foldhash::fast::RandomState`** on `std`
  builds (previously `std::hash::RandomState` / SipHash-1-3). The container
  remains `std::collections::HashMap`; only the `S` type parameter changes.
  This brings the `std` build in line with `no_std` (which already used
  `foldhash` via `hashbrown`'s default) and matches the hasher class used by
  Google's `protobuf-v4` (upb / Wyhash). On the LogRecord benchmark — a
  string-and-map-heavy shape — this is roughly a 12% owned-decode speedup.
  `foldhash::fast` is per-instance seeded (from ASLR addresses and process
  start time, not a CSPRNG) and does not advertise HashDoS resistance; treat
  the default as not hardened against adversarial hash flooding. Consumers
  decoding `map` fields with attacker-controlled keys who need a hardened
  bound can select `MapRepr::BTreeMap` (no hashing) or supply a SipHash-backed
  map via `MapRepr::Custom`. The `MapStorage` and
  `ReflectMap` impls are now generic over the hasher `S`, so a custom-hasher
  `std::collections::HashMap` works without a newtype. **Migration:** the
  concrete map field type changes, so code that names
  `std::collections::HashMap<K,V>` (default `S`) for a generated field no
  longer type-checks — use the `buffa::Map<K,V>` alias instead. Construct
  empty maps with `buffa::Map::default()` (`HashMap::new()` /
  `HashMap::with_capacity()` are unavailable on `std` builds because they are
  pinned to std's default hasher; use `default()` on both `std` and `no_std`
  for portability). Array-literal construction via `Map::from([...])` /
  `.into()` is likewise unavailable; use `[...].into_iter().collect()`.
  `buffa::Map` and `buffa::foldhash` are now re-exported at the crate root.
  (#224)

- Generated decode arms (owned merge, view decode, lazy record arms,
  map-entry loops) emit a single `::buffa::encoding::check_wire_type` call
  instead of a seven-line inline wire-type guard (~1,100 sites across a
  generated corpus). Error payloads are byte-identical; the `#[cold]`
  out-of-line error constructor moves construction off the hot decode
  path. Regenerate checked-in code to pick up the shrink. (#193)

- Owned map fields encode/decode through the new `buffa::map_codec` module
  (zero-sized per-proto-type codecs plus generic field helpers) instead of
  ~40-50 inline generated lines per map field. Wire output, decode-limit
  semantics, and the fixed-width sizing fast path are unchanged; everything
  monomorphizes to the previous code. (#194)

- Generated `write_to` bodies use new fused `put_*_field` runtime writers
  (one call per field arm) instead of separate tag-encode + payload-encode
  pairs (~870 sites); owned and view impls share them. Wire output is
  byte-identical. The fused writers are `#[inline(always)]` so the field
  number reaching `Tag::new` const-folds and the inlined `encode_varint`
  collapses to a single byte store for tags below 128 — restoring the encode
  fast path that the call boundary had blocked. (#195, #207)

- `DefaultInstance` / `DefaultViewInstance` / `ViewReborrow` impls are
  emitted via new public runtime macros (`impl_default_instance!`,
  `impl_default_view_instance!`, `impl_view_reborrow!`) instead of being
  expanded per generated type (~290 sites); hand-written message and view
  types can reuse them. No behavioural change. (#196)

- Generated JSON `Serialize` impls use new internal (`#[doc(hidden)]`)
  `buffa::json_helpers` adapter newtypes (`ProtoJson`, `BytesJson`,
  `MapKeyJson`, sequence variants, ...) instead of ~65 per-site local `_W*`
  wrapper structs. JSON output is unchanged. (#197)

- **Breaking:** `MessageView` gains a required `merge_view_field` method,
  and the per-view decode tag loop is now a provided trait method
  (`merge_into_view`), mirroring the owned side's `Message::merge` /
  `merge_field` split. Generated views supply only the field match —
  regenerate code from earlier releases. Hand-written `MessageView` impls
  must add `merge_view_field`; the trait docs include the canonical shape,
  the unknown-field-preserving arm, and the `decode_view` →
  `decode_view_ctx` wiring. Sub-message arms call the new provided
  `decode_view_ctx` / `merge_into_view` instead of the removed inherent
  `_decode_ctx` / `_merge_into_view` helpers. (#198)

- **Breaking:** the decode-path `Message` trait methods (`merge`,
  `merge_field`, `merge_to_limit`, `merge_group`, `merge_length_delimited`),
  `encoding::decode_unknown_field`, and `message_set::merge_item` now take a
  `DecodeContext<'_>` — carrying the remaining recursion depth and the
  shared unknown-field allowance — in place of the bare `depth: u32`. Code
  generated with earlier releases must be regenerated. Callers of the
  convenience methods (`decode`, `decode_from_slice`, `merge_from_slice`,
  `DecodeOptions`) are unaffected. (#184)

- (**breaking**) **Zero-copy views enforce the unknown-field limit and
  coalesce adjacent unknown records** (#184). View decoding previously stored
  one borrowed span (16 bytes) per unknown wire record with no bound beyond
  the input size. Spans for adjacent unknown records now coalesce into a
  single span — a contiguous run of unknown fields costs one `Vec` slot
  regardless of field count, and re-encodes byte-identically — and each *new*
  span (one per unknown run) is counted against the same unknown-field limit
  that bounds owned-message decoding, configured via
  `DecodeOptions::with_unknown_field_limit` and honored by
  `DecodeOptions::decode_view`. As part of this, the view decode path now
  threads `DecodeContext<'_>`: `MessageView::decode_view_with_limit(buf,
  depth)` is replaced by `decode_view_with_ctx(buf, ctx)`, and generated
  views' hidden `_decode_depth` helpers become `_decode_ctx` — code
  generated by earlier releases must be regenerated, consistent with the
  owned-path change above.

- (**breaking**) **View-to-owned conversion is now fallible and honors the
  decode-time limit** (#184). `MessageView::to_owned_message` and
  `to_owned_from_source` (and the `OwnedView` wrapper) now return
  `Result<Owned, DecodeError>`: generated conversions previously swallowed
  unknown-field re-materialization errors via `unwrap_or_default()`, silently
  dropping every unknown field. `UnknownFieldsView::to_owned` also now
  re-materializes under the unknown-field allowance that remained when the
  view recorded its first unknown field — so a tight `with_unknown_field_limit`
  configured at `decode_view` time carries through conversion, where each
  owned `UnknownField` counts individually (unlike the coalesced spans the
  view stores). Views built manually via `push_raw` fall back to the default
  limit.

### Fixed

- **Extension JSON serialization no longer scans previously seen unknown-field
  numbers linearly for every record.** The serialize-side extension registry
  still emits each registered extension at most once in first-seen unknown-field
  order, but duplicate detection now uses a set instead of a `Vec`, avoiding
  quadratic work for messages with many distinct unknown field numbers.
  (#237)
- **`extern_path` references to nested types now use the owning crate's
  deconflicted module name** (#233). When the owning crate renames a
  message's nested-types module to avoid colliding with a sibling sub-package
  (the [#135] deconfliction, e.g. `Money`'s nested types land in `money_`
  because sub-package `pb.lyft.money` also exists), a consumer referencing
  `.pb.lyft.Money.Currency` via `extern_path` previously emitted the
  un-deconflicted `…::money::Currency` and failed to compile. The consumer
  now computes the same deconflicted name. **Caveat:** the consumer's
  descriptor set must include the colliding sub-package file (importing any
  type from it suffices); otherwise the consumer cannot see the collision and
  emits the un-deconflicted path.

- **`box_type_custom` and `repeated_type_custom` now compile under
  `generate_json(true)`.** Two `json_helpers` functions were still hard-wired
  to the default representations: `skip_if::is_unset_message_field` only
  accepted `&MessageField<T>` (default `Box<T>` pointer), and
  `proto_seq::deserialize` only returned `Vec<T>`. So any JSON-enabled message
  with a custom-boxed optional sub-message, or a custom repeated collection of
  a 64-bit / float / bytes element, failed to compile. The former is now
  generic over `P: ProtoBox<T>` and the latter over `C: From<Vec<T>>`; both
  are inferred from the field type, so default-representation code is
  unchanged. (#234)

- **`DecodeOptions::decode_reader` no longer overflows when the read size is
  unbounded.** The internal `read_limited` helper computed
  `max_message_size as u64 + 1` to read one sentinel byte past the limit; on
  64-bit targets this overflowed — a debug panic, or in release a wrap to zero
  that silently decoded an empty default message. The addition now saturates in
  the bounded path, and unbounded reads are spelled explicitly via
  `DecodeOptions::without_reader_size_limit`. 32-bit targets and finite
  limits are unaffected. (#219)

- **Closed-enum map values now preserve unknown entries correctly.** For
  proto2 `map<K, ClosedEnum>` fields, an unknown enum value now prevents the
  map entry from being inserted and routes the whole original map-entry record
  to unknown fields. This fixes the previous default-valued entry synthesis
  (`key -> E::default()`) and applies to owned and view decode paths.
  Regenerate code with the matching `buffa-codegen` to get preservation;
  with an older codegen, runtime-only upgrades change unknown closed-enum
  map entries from default-insert to drop. (#218)

- **Packed varint views reserve by element count, not byte length** (#216).
  Decoding a packed varint repeated field into a view previously reserved
  `payload.len()` slots — the upper bound for one-byte varints, but a 10×
  over-reservation for negative `int32` / `int64` (every element is a
  10-byte varint). The reservation is now the exact element count, computed
  by a single pass that counts terminator bytes (most-significant-bit clear)
  before decoding. View memory for packed-signed-heavy messages drops
  proportionally; the wire format and owned decode are unchanged.

- **`DecodeOptions::decode_length_delimited_reader` no longer allocates the
  wire-declared length up front.** The method previously allocated a zeroed
  buffer of the declared length before reading, so a source that declared a
  large length (up to `max_message_size`, 2 GiB by default) but delivered
  few or no bytes still forced the full allocation. The buffer now grows
  incrementally as bytes are actually delivered (initial capacity capped at
  64 KiB), so peak allocation tracks delivered data. Truncated streams
  report `UnexpectedEof` exactly as before; behavior for well-formed
  streams is unchanged. (#185)

[0.8.0]: https://github.com/anthropics/buffa/compare/v0.7.1...v0.8.0

## [0.7.1] - 2026-06-10

This release is a patch bump under the
[Rust 0.x convention](https://doc.rust-lang.org/cargo/reference/semver.html):
everything below is additive or a fix, with no breaking changes and no MSRV
change. The new codegen capabilities are opt-in (`unbox_oneof`) or gated on a
proto option (`debug_redact`); the packed view pre-allocation applies to all
regenerated code but is behaviorally invisible — a pure performance hint. Code
regenerated with 0.7.1 calls the new (hidden) `RepeatedView::reserve` hook, so
pair regenerated code with a buffa 0.7.1 runtime — any caret `0.7` requirement
resolves there automatically.

### Added

- **`unbox_oneof` opt-out for `Box`ed message oneof variants** (#126).
  `Config::unbox_oneof_in(&[paths])` stores the matching message-typed oneof
  variants inline in the owned enum instead of behind `Box<T>`, removing an
  allocation per construction; `Config::unbox_oneof()` is the blanket form.
  Recursive variants cannot be inlined: a rule naming one *exactly* is
  rejected at codegen time, while broader prefix rules (including the
  blanket) silently keep recursive variants boxed and inline the rest. View
  oneof variants are unaffected and stay boxed. Enums with an inline message
  variant carry `#[allow(clippy::large_enum_variant)]`. Contributed by
  @sam-shridhar1950f.

- **`[debug_redact = true]` is honored in generated `Debug` impls.** Fields
  carrying the standard `debug_redact` field option print `[REDACTED]` instead
  of their value in the owned message's `Debug` impl, and oneof enums, view
  structs, and view-oneof enums containing such fields swap their
  `#[derive(Debug)]` for a generated impl that redacts those fields/variants.
  Output for messages without the annotation is unchanged. Note this covers
  `Debug` formatting only — text-format and JSON serialization are
  intentionally unaffected. A view struct containing a redacted field now
  lists proto fields only in its `Debug` output (matching owned messages), so
  `__buffa_unknown_fields` / phantom internals no longer appear there.
  The reflective `DynamicMessage` `Debug` impl honors the option as well,
  printing `[REDACTED]` in place of the value of any field whose descriptor
  carries it.

- **Packed repeated view decoders pre-allocate `RepeatedView` capacity.**
  Generated view decode arms for packed repeated scalar / enum fields now
  call `RepeatedView::reserve(_)` before the decode loop, matching the
  existing pre-allocation hint on the owned decode path. Fixed-width kinds
  (`fixed32`, `sfixed32`, `float`, `fixed64`, `sfixed64`, `double`) reserve
  the exact element count; varint kinds (`int32`/`64`, `uint32`/`64`,
  `sint32`/`64`, `bool`, `enum`) reserve `payload.len()` as a safe upper
  bound (every wire varint is ≥ 1 byte). The hidden `RepeatedView::reserve`
  hook is also new but `#[doc(hidden)]`. This trims allocator pressure on
  workloads that decode many small packed repeated fields (MVT-style
  payloads), reported in #171.

### Changed

- **`TimestampError::Overflow`'s `Display` message generalized.** It now
  reads "timestamp is out of range for the target type" instead of naming
  `SystemTime`, since the same error is returned by the new
  `Timestamp` → `chrono::DateTime<Utc>` conversion. Code matching on the
  enum variant is unaffected.

- **`HasMessageView` carries a `#[diagnostic::on_unimplemented]` hint.** When a
  type is used where the generated view family is required but its crate was
  generated without one (buffa older than 0.7.0, or views disabled) or has it
  behind a disabled feature, the compile error now explains the cause and how
  to fix it — regenerate the defining crate with buffa ≥ 0.7.0 and views
  enabled (`generate_views(true)` / `views=true`), or enable the crate's views
  feature — instead of only naming the missing trait bound. Downstream
  consumers such as connect-rust rely on this trait for their request
  wrappers, so the notes land directly in the consumer's build output.

### Fixed

- **Mixed-mode reflection degrades at the boundary as designed** (#179). A
  vtable-mode message embedding owned message types generated in bridge mode
  (another crate or compilation) now reflects them as owned `DynamicMessage`
  snapshots at the boundary instead of failing to compile: vtable accessors
  for message-typed fields route through the field type's own
  `Reflectable::reflect()`, and bridge mode now also emits `ReflectElement`
  so `repeated` / `map` fields degrade too. View reflection still requires
  vtable-grade types throughout — that limitation is now documented. (Code
  matching exhaustively on `ReflectCow` may now observe `Owned` for
  bridge-grade message fields; all-vtable builds are unchanged.)
- **Missing-reflection compile errors point at the fix** (#179).
  `ReflectMessage`, `Reflectable`, and `ReflectElement` carry
  `#[diagnostic::on_unimplemented]` hints, so building vtable codegen against
  an extern-path crate without its reflection feature (e.g. `buffa-types`
  without `reflect`) names the missing cargo feature instead of emitting a
  bare unsatisfied-trait error. The `reflect_mode` docs state the
  requirement.
- The owned message `Debug` impl now labels keyword-named fields without the
  raw-identifier prefix (`type` instead of `r#type`), matching what
  `#[derive(Debug)]` prints and what the view `Debug` impl emits.
- Octal escapes above `\377` (255) in a proto2 bytes field's `default_value`
  are now rejected with a codegen error instead of silently wrapping to a
  wrong byte (`\400` previously decoded to `0x00`), matching protobuf C++'s
  `UnescapeCEscapeString` behavior (#164). Such escapes never appear in
  protoc-emitted descriptors, so this only affects hand-built or corrupted
  `FileDescriptorSet` input.
- Hex escapes in a proto2 bytes field's `default_value` now consume the full
  run of hex digits and reject accumulated values above `\xff` (255) with a
  codegen error, matching protobuf C++'s `UnescapeCEscapeString` behavior
  (#173). Previously exactly two digits were read, so `\xfff` decoded to the
  byte `0xFF` followed by a literal `f` instead of erroring, and a
  single-digit escape such as `\x1` at end of input was wrongly rejected. As
  with the octal fix, such escapes never appear in protoc-emitted
  descriptors, so this only affects hand-built or corrupted
  `FileDescriptorSet` input.

[0.7.1]: https://github.com/anthropics/buffa/compare/v0.7.0...v0.7.1

## [0.7.0] - 2026-05-28

This release is a minor bump under the
[Rust 0.x convention](https://doc.rust-lang.org/cargo/reference/semver.html).
The breaking changes are the removal of `OwnedView<V>`'s `Deref` impl and the
extension of `use_bytes_type()` to `map<K, bytes>` values (both under
*Changed* below), plus an MSRV raise from 1.85 to 1.87. Consumers with
checked-in generated code should regenerate with the 0.7.0 toolchain to pick
up the new `FooOwnedView` wrappers, `HasMessageView` impls, and
`UpperCamelCase` enum aliases — all additive.

### Added

- **Runtime reflection: `DescriptorPool` and `DynamicMessage`.**
  `buffa-descriptor` gains a `reflect` feature with a descriptor-driven
  reflection runtime. `DescriptorPool::decode` builds linked,
  feature-resolved descriptors (`MessageDescriptor`, `FieldDescriptor`,
  `EnumDescriptor`, `ServiceDescriptor`, …) from a `FileDescriptorSet`,
  treating the input as untrusted (malformed sets return `PoolError` rather
  than panicking) and retaining the raw `FileDescriptorProto`s plus a symbol
  index (`file_by_name`, `file_containing_symbol`) for gRPC server
  reflection. `DynamicMessage` decodes and encodes any message by descriptor
  — no generated types required — with unknown-field preservation, in-place
  mutation (`field_mut` / `field_by_number_mut`), `Any` pack/unpack,
  extension fields, and custom-option access (`options()` on every linked
  descriptor, `DynamicMessage::from_options`). With the `json` feature it
  also speaks proto3 canonical JSON (`Serialize`, `DynamicMessage::from_json`,
  lenient `from_json_ignoring_unknown`, duplicate-key rejection). The
  dyn-safe `ReflectMessage` / `ReflectMessageMut` traits and the
  `ReflectCow` / `Value` / `ValueRef` types are the surface generated types
  plug into (see vtable mode below). Generated code opts in with
  `buffa_build::Config::generate_reflection(true)` (plugin:
  `reflection=true`), which embeds the package's `FileDescriptorSet` and
  exposes a lazily-built pool as `pkg::descriptor_pool()`. The reflection
  codec passes the protobuf conformance suite through a dedicated
  `DynamicMessage`-only runner mode.
- **Vtable reflection mode.** Generated types now implement
  `buffa_descriptor::reflect::ReflectMessage` directly — on both the owned
  structs and the zero-copy view types — so `foo.reflect()` borrows `foo` in
  place (`ReflectCow::Borrowed`) with no encode/decode round-trip and no
  per-field allocation. This is the path a CEL evaluator, transcoding gateway, or
  generic interceptor takes to read fields by descriptor; reflecting a decoded
  view runs several times faster than the previous bridge round-trip. Select the
  mode with the new `buffa_build::ReflectMode` enum:

  ```rust
  buffa_build::Config::new()
      .reflect_mode(buffa_build::ReflectMode::VTable) // or ::Bridge / ::Off
      .compile()?;
  ```

  The `protoc-gen-buffa` equivalent is `reflect_mode=off|bridge|vtable`. Vtable
  mode does not require view generation: with views off, only the owned
  `ReflectMessage` is emitted. `generate_reflection(true)` selects vtable mode;
  `reflect_mode(ReflectMode::Bridge)` opts into the smaller round-trip
  implementation (one `DynamicMessage` encode/decode per `reflect()` call)
  instead of one `impl ReflectMessage` per generated type.
- **`buffa-types` `reflect` feature.** Well-known types (`Timestamp`,
  `Duration`, `Struct`/`Value`, `Any`, wrappers, …) now implement
  `ReflectMessage`, so messages that embed WKTs reflect end to end.
- **Pluggable owned types for `string` and `bytes` fields (#127, #156, #206).**
  Generated `string` / `bytes` fields can use a custom in-memory type chosen at
  code-generation time, with no change to the wire format. `buffa_build::Config`
  gains `string_type(StringRepr)` / `string_type_in` and the convenience
  `string_type_custom("::path::To::Type")` / `string_type_custom_in`, where
  `buffa_build::StringRepr` is `{ String (default), Custom(path) }`. The new
  `bytes` counterpart is `bytes_type(BytesRepr)` / `bytes_type_in` /
  `bytes_type_custom` / `bytes_type_custom_in`, where `BytesRepr` is
  `{ Vec (default), Bytes, Custom(path) }`; `use_bytes_type` / `use_bytes_type_in`
  remain as aliases for `BytesRepr::Bytes`. Rules accumulate and the last match
  wins. Only the owned struct field type changes — view types still borrow
  `&str` / `&[u8]`, and `map` keys/values keep their default type.

  The chosen type must implement the marker traits `buffa::ProtoString` /
  `buffa::ProtoBytes`. Each requires a `from_wire(WirePayload<'_>) -> Result<Self,
  DecodeError>` constructor (alongside the supertraits
  `Clone + PartialEq + Default + Debug + Send + Sync`, `Deref` to `str` / `[u8]`,
  `AsRef`, and `From<String>` / `From<Vec<u8>>`). `from_wire` lets each
  representation own validation and borrow-vs-own:
  [`WirePayload`](https://docs.rs/buffa) is `Borrowed(&[u8])` (zero-copy) or
  `Owned(Bytes)`, with `as_slice()` and `into_bytes()`. A representation that
  enforces extra invariants can reject a value from `from_wire` with the new
  `DecodeError::Custom(&'static str)` variant. buffa ships the built-in
  impls for `String`, `Vec<u8>`, and `bytes::Bytes`; a foreign type (e.g.
  `smol_str::SmolStr`) is wrapped in a local newtype that implements the trait —
  the new **`buffa-smolstr`** crate is the template (an inline, allocation-free
  `from_wire`). A custom type needs no native `Arbitrary` impl (a generic builder
  handles it). A custom type used as the element of a **`repeated`** field — or a
  custom `bytes` type as a **`map<K, bytes>`** value — must be **crate-local**:
  codegen emits `ReflectElement` (vtable) and, for bytes, base64 `ProtoElemJson`
  (JSON) impls for it, which the orphan rule forbids for a foreign type. A custom
  `bytes` map value is honored just like the built-in `Bytes` (only the
  `map<bytes, bytes>` carve-out keeps `Vec<u8>`). Singular / optional / oneof uses
  work with the newtype without the crate-local restriction.

  Why `from_wire` rather than a blanket `From`-based impl: the decode path was
  first built as a blanket impl over `From<String>` / `From<Vec<u8>>` to learn the
  tradeoff, but that path *always* pays `decode_string`'s allocate-and-copy and a
  transient heap allocation even for a short string that an inline type
  (`smol_str`) could store without touching the heap. `from_wire` hands the
  representation the raw payload so it can inline, validate lazily, or take
  ownership zero-copy — so it never disadvantages a custom type.

  **BREAKING (unreleased only):** the earlier unreleased `string_type` shapes are
  removed — both the `StringRepr::{SmolStr, EcoString, CompactString}` presets
  (with the `buffa` / `buffa-descriptor` `smol_str` / `ecow` / `compact_str`
  features and `::buffa::{smol_str, …}` re-exports) and the later blanket
  `From`-based `ProtoString` / `ProtoBytes`. Pointing `string_type_custom` at a
  foreign type directly no longer compiles; use `buffa-smolstr` (or a local
  newtype implementing `from_wire`). Default output (`String` / `Vec<u8>`) is
  byte-for-byte unchanged. `buffa-build` / `buffa-codegen` only — there is no
  `protoc-gen-buffa` plugin option yet.
- **Generated `FooOwnedView` wrapper types.** When views are generated, each
  message now also gets a `FooOwnedView` — re-exported at the package root
  next to `Foo` and `FooView` (canonical path `__buffa::view::FooOwnedView`):
  a self-contained `'static` handle wrapping `OwnedView<FooView<'static>>`
  with one accessor method per field (`owned.name()`, `owned.id()`, …). Every
  accessor borrows from `&self`, so field data can never outlive the
  underlying buffer, and the handle stays `Send + Sync` for async handlers and
  spawned tasks. The wrapper forwards `decode` / `decode_with_options` /
  `from_owned` / `to_owned_message` / `bytes` / `into_bytes`, exposes the full
  view via `view()`, converts to and from the raw `OwnedView`, and serializes
  to protobuf JSON when `generate_json` is enabled. A field or oneof whose
  name collides with one of the wrapper's reserved method names keeps working
  through `view()`; its accessor is skipped with a build warning
  (`CodeGenWarning::OwnedViewAccessorSuppressed`).
- **`HasMessageView` view-family trait.** Generated code now implements
  `buffa::HasMessageView` for every message (when views are generated),
  linking the owned type to its view types: `Foo::View<'a>` = `FooView<'a>`
  and `Foo::ViewHandle` = `FooOwnedView`, with a provided
  `decode_view_handle()` helper. The generated wrapper additionally
  implements `From<OwnedView<FooView<'static>>>` and
  `AsRef<OwnedView<FooView<'static>>>`, so code that is generic over an owned
  message can decode, reborrow, and convert without naming the concrete
  types — the hook an RPC framework needs to accept `M` and work with
  `M::View<'_>` and `M::ViewHandle` generically.
- **Idiomatic `UpperCamelCase` enum value aliases (#13).** Generated enums
  now also carry associated `const` aliases with the enum-name prefix
  stripped and the value converted to `UpperCamelCase` —
  `RuleLevel::RULE_LEVEL_HIGH` is reachable as `RuleLevel::High` — usable in
  expressions and in pattern position with exhaustiveness preserved. The
  `SHOUTY_SNAKE_CASE` variants remain the definitive variants and `Debug`
  output is unchanged, so the aliases are purely additive; consumers with
  checked-in generated code will see new consts on regeneration. If two
  values of an enum would collide after conversion, aliases are suppressed
  for that enum as a whole and reported through the new `CodeGenWarning`
  diagnostics (`buffa_codegen::generate_with_diagnostics`). Default on; opt
  out per compilation unit with
  `buffa_build::Config::idiomatic_enum_aliases(false)` /
  `CodeGenConfig::idiomatic_enum_aliases = false`.

### Changed

- **`OwnedView<V>` no longer implements `Deref<Target = V>`.** **Breaking.**
  The `Deref` impl exposed the inner view as `FooView<'static>`, so borrowed
  fields appeared `'static` to the compiler and could be held past the point
  where the `OwnedView` (and the buffer they point into) was dropped — safe
  code could end up reading freed memory. In practice this required the
  calling application to deliberately store a field reference beyond the
  handle's lifetime, so the practical exposure is limited, but the API should
  not allow it at all. Field access now goes through `reborrow()` (one extra
  call per scope: `let person = owned.reborrow(); person.name`) or, more
  conveniently, the new generated `FooOwnedView` accessor methods, both of
  which tie every borrow to the handle. Serializing the handle directly
  (`serde_json::to_string(&owned_view)`) is unaffected.
- **`use_bytes_type()` / `use_bytes_type_in(...)` now applies to `map<K, bytes>`
  values (#76).** Previously map values were always `Vec<u8>` regardless of
  config — the only `bytes`-context not covered. They now match the type used
  for singular / optional / repeated / oneof bytes fields under the same rule
  (`bytes::Bytes` when configured), so `view → owned` conversion of map values
  participates in the `to_owned_from_source` zero-copy `slice_ref` path just
  like the other shapes. **Breaking** for code that already enabled
  `use_bytes_type()` on a proto containing `map<K, bytes>`: at construction
  sites, rewrite map-value construction from `Vec<u8>` to `bytes::Bytes`
  (`b"v".to_vec()` → `bytes::Bytes::from_static(b"v")` for literals,
  `bytes::Bytes::from(v)` for an owned `Vec<u8>`, or
  `bytes::Bytes::copy_from_slice(s)` for a non-`'static` borrow). At read sites,
  `bytes::Bytes` has no inherent `as_slice`, so any `as_slice()` on the value
  needs replacing — e.g. `map.get(k).map(Vec::as_slice)` becomes
  `map.get(k).map(|b| &b[..])`. One carve-out: an effective `map<bytes, bytes>`
  keeps `Vec<u8>` values; this requires `strict_utf8_mapping(true)` *and* a
  `map<string, bytes>` whose key carries `[features.utf8_validation = NONE]`
  (`strict_utf8_mapping` alone keeps a plain `map<string, bytes>` value as
  `Bytes`). See the `use_bytes_type_in` docs. Under `generate_arbitrary`,
  affected map fields use the new `__private::arbitrary_bytes_map<K>` shim
  (`K: Arbitrary + Eq + Hash` — every proto map-key type satisfies this).
- **MSRV raised from 1.85 to 1.87**, following the
  [README's MSRV policy](README.md#minimum-supported-rust-version) of
  tracking roughly twelve months behind the latest stable release,
  re-evaluated each time a release is cut. While buffa is pre-1.0, an MSRV
  bump rides a minor (0.x) release.

### Fixed

- **Module redefinition error when a message and a sub-package share a name
  (#135).** A message with nested types emits a `snake_case(MessageName)`
  submodule, which collided with a sibling sub-package of the same name
  (protobuf is case-sensitive — `message Oof` and `package foo.oof` legally
  coexist — but both mapped to `mod oof`, producing an E0428). Codegen now
  deconflicts the **nested-types module** by appending `_` (e.g. `oof_`; more
  underscores if several modules collide in the same scope — see DESIGN.md),
  leaving the message struct (`foo::Oof`) and the sub-package module
  (`foo::oof`) at their natural names. This only triggers on a collision that
  previously failed to compile, so existing output is unchanged. Two caveats:
  (1) if you *add* a sub-package whose name collides with an existing message's
  nested-types module, paths to those nested types move from `foo::oof::…` to
  `foo::oof_::…`; (2) both packages must be generated in the same
  `buffa_build::Config::compile()` call — deconfliction cannot span separate
  compilations, since each only sees its own descriptor set.

- **Per-type `extern_path` mappings were silently ignored (#111).** An
  `extern_path` entry naming a single type FQN (e.g.
  `.extern_path(".google.protobuf.Timestamp", "::my_types::Timestamp")`, the
  prost/tonic idiom) parsed but never matched, because resolution only
  considered package prefixes. Type references now resolve per-type: an exact
  type-FQN entry wins over the internal `descriptor.proto` routing, which wins
  over the longest matching package prefix, which wins over local generation.
  Nested types inherit an enclosing message's override, resolving to the
  override's parent module plus the usual `snake_case(MessageName)`
  nested-types module. Note that entries which previously had no effect now
  take effect: a type-FQN entry (including a typo'd one) that was a silent
  no-op before will now change the generated reference, and a wrong target
  surfaces as a compile error in the generated code.

[0.7.0]: https://github.com/anthropics/buffa/compare/v0.6.0...v0.7.0

## [0.6.0] - 2026-05-15

### Added

- **Generated message structs now include `with_<field>(value) -> Self`
  builder-style setter methods for every explicit-presence field** (proto3
  `optional`, proto2 `optional`, and editions fields with
  `field_presence = EXPLICIT`). This allows chained construction without
  `Some(...)` wrapping:

  ```rust
  let req = GetSecretRequest::default()
      .with_name("alice")
      .with_timeout_ms(30_000)
      .with_enabled(true);
  ```

  String fields accept `impl Into<String>` (`&str` works directly); bytes
  fields accept `impl Into<Vec<u8>>` or `impl Into<bytes::Bytes>` (byte
  array literals like `b"data"` work directly); enum fields accept
  `impl Into<EnumValue<E>>` (bare variant works directly, no
  `EnumValue::Known(...)` wrapper needed); plain scalars take the bare
  type to keep integer-literal inference unambiguous. Message fields
  (`MessageField<T>`), repeated fields, map fields, oneof variants,
  proto2 `required` fields, and implicit-presence fields are unaffected.
  To clear a field, assign `None` directly. Setters are pure inherent
  methods with no runtime dependency, so they're emitted unconditionally
  regardless of `gate_impls_on_crate_features`. Disable per compilation
  unit with `CodeGenConfig::generate_with_setters = false`,
  `buffa_build::Config::generate_with_setters(false)`, or the
  `with_setters=false` plugin opt. **Consumers with checked-in generated
  code** will see new methods on regen.
  ([#30](https://github.com/anthropics/buffa/issues/30),
  [#93](https://github.com/anthropics/buffa/pull/93), by @tejas-dharani)

- **`buffa::MessageName` trait exposes a generated message's protobuf
  identifiers as compile-time `&'static str` constants.** Codegen emits
  `impl MessageName for #Msg` (and `for #MsgView<'a>`) with four consts:
  `PACKAGE` (`"my.pkg"`, empty for the unnamed root package), `NAME`
  (`"Outer.Inner"` — unqualified, with `.` between nesting levels),
  `FULL_NAME` (`"my.pkg.Outer.Inner"`), and `TYPE_URL`
  (`"type.googleapis.com/my.pkg.Outer.Inner"` — the
  `google.protobuf.Any.type_url` form). All four are computed at codegen
  time as string literals, so there's no runtime allocation or
  concatenation — unlike `prost::Name`, whose `full_name()` and
  `type_url()` are runtime `format!` calls. `PACKAGE` and `NAME` are
  separate consts because the dotted `FULL_NAME` cannot be split
  unambiguously (`foo.Bar.Baz` could be package `foo.Bar` + message `Baz`
  or package `foo` + nested `Bar.Baz`).

  The trait has no supertrait — it doesn't reach into the wire codec —
  so view types implement it too: a generic event-sourcing registry can
  bound on `T: MessageName` and dispatch zero-copy views and owned
  messages identically. Useful for type-erased registries, logging, and
  any code that needs the protobuf name without the descriptor machinery.
  The inherent `Foo::TYPE_URL` const generated since 0.4.0 is unchanged
  and equal to `<Foo as MessageName>::TYPE_URL`; for messages that also
  implement `ExtensionSet`, `FULL_NAME` is equal to
  `ExtensionSet::PROTO_FQN` (all derive from the same codegen source).
  `MessageName` is **not** object-safe (associated `const` only) — use it
  as a bound, not `dyn MessageName`. Migrating from `prost::Name`: rename
  the bound and replace runtime `M::full_name()` / `M::type_url()` calls
  with the consts. ([#108](https://github.com/anthropics/buffa/pull/108),
  by @yordis)

- **`buf.build/anthropics/buffa` is published to the public Buf Schema
  Registry.** `buf generate` can now reference `protoc-gen-buffa` as a
  `remote:` plugin with no local install: `remote: buf.build/anthropics/buffa`
  with `opt: [file_per_package=true]` and a small hand-written `pub mod`
  tree, or paired with a locally-installed `protoc-gen-buffa-packaging`
  for a generated `mod.rs`. The README quick-start, `docs/guide.md`
  ["Using buf"](docs/guide.md#using-buf) section, and a new
  [`examples/bsr-quickstart/`](examples/bsr-quickstart/) project document
  the workflow. The stale in-repo `protoc-gen-buffa/buf.plugin.yaml`
  metadata file is removed — the canonical plugin definition lives in
  [bufbuild/plugins](https://github.com/bufbuild/plugins).

- **`buffa-codegen`: `CodeGenConfig::gate_impls_on_crate_features`.**
  When `true`, generated impls controlled by `generate_json`,
  `generate_views`, and `generate_text` are wrapped in
  `#[cfg(feature = "json" | "views" | "text")]` (or `#[cfg_attr(...)]` for
  derives and field attributes) instead of being emitted unconditionally.
  The consuming crate defines matching Cargo features and enables the
  corresponding runtime support (`buffa/json`, `buffa/text`, `serde`, …)
  behind them. The `generate_*` flags still control *whether* an impl kind
  is emitted; the new flag only controls *how*. Default `false` — no
  change to existing output. This is the codegen mechanism that will let
  `buffa-descriptor` and `buffa-types` ship every impl while keeping the
  codegen toolchain (`buffa-codegen` / `buffa-build` / `protoc-gen-buffa`)
  lean — it depends on them with `default-features = false`. Tracked in
  [#113](https://github.com/anthropics/buffa/issues/113). Exposed as
  `buffa_build::Config::gate_impls_on_crate_features(bool)` and the
  `gate_impls=true` plugin opt, both default-off.

- **`buffa-descriptor`: regenerated with views, JSON, text, and arbitrary
  impls behind crate features.** `descriptor.proto` and
  `compiler/plugin.proto` types now ship the full impl surface — gated on
  `views`, `json`, `text`, and `arbitrary` Cargo features so the codegen
  toolchain (`buffa-codegen` / `buffa-build` / `protoc-gen-buffa`) can
  depend on `buffa-descriptor` with `default-features = false` and stay
  free of `serde` / `serde_json` / `base64` / `arbitrary`. **Consumers
  whose protos reference a `descriptor.proto` type as a field (most
  commonly anything depending on `buf/validate/validate.proto`, or
  `buf.registry.module.v1` / `buf.alpha.image.v1` which embed
  `FileDescriptorSet` / `FileDescriptorProto`) must enable the
  `buffa-descriptor` features matching their codegen modes** —
  `views = ["buffa-descriptor/views"]`, `json = ["buffa-descriptor/json"]`,
  etc., or just `buffa-descriptor = { ..., features = ["views", "json"] }`.
  This closes [#113](https://github.com/anthropics/buffa/issues/113): the
  full `bufbuild/registry` and `bufbuild/buf` modules now generate and
  compile cleanly with `views=true` + `json=true`.

  **Migration:** if your `Cargo.toml` already declares `buffa-descriptor`
  as a dependency, add the features matching your codegen config:

  ```toml
  # build.rs uses .generate_views(true).generate_json(true)
  buffa-descriptor = { version = "0.6", features = ["views", "json"] }
  ```

  If you don't declare `buffa-descriptor` directly, the failure mode is a
  missing-impl error at the embedding type's serde / view call site (e.g.
  `the trait bound FileDescriptorSet: serde::Deserialize is not
  satisfied`); add `buffa-descriptor` with the right features.

  The `buffa_descriptor::generated` module tree now nests
  `google.protobuf.compiler` inside `google.protobuf` to mirror the proto
  package hierarchy (so cross-package `super::*` references in the view
  code resolve); the previous sibling-style
  `buffa_descriptor::generated::compiler` and
  `buffa_descriptor::generated::{FileDescriptorProto, GeneratedCodeInfo}`
  paths are preserved with `pub use` re-exports.

- `serde::Serialize` is now implemented for generated view types when `generate_json` is
  enabled, allowing zero-copy JSON serialization without `.to_owned_message()`.
  `OwnedView<V>` also gains a blanket `Serialize` impl so `serde_json::to_string(&owned_view)`
  works directly. Well-known type views (`TimestampView`, `DurationView`, `AnyView`, etc.)
  also implement `Serialize` (delegating to the owned form) when the `buffa-types/json`
  feature is enabled, so messages that nest WKT fields work out of the box. `MapView` gains
  `iter_unique()` and `len_unique()` helpers (last-write-wins deduplication) so map fields
  with duplicate wire keys serialize to a valid JSON object. The protobuf conformance suite
  gains a `BUFFA_VIEW_JSON=1` run that exercises view-side JSON output against the
  conformance reference assertions.
  **Known limitations:** (1) Extension fields are not included in view JSON output —
  serialize the owned form (`view.to_owned_message()`) to include extensions. (2) The view
  impl uses `serialize_map(None)`, which is fine for `serde_json` but will be rejected at
  runtime by length-prefixed formats like `bincode` or `postcard`; use the owned form for
  those serializers. ([#83](https://github.com/anthropics/buffa/issues/83))

### Fixed

- **`buffa` / `buffa-codegen`: `serde_json` re-exported from `buffa` for
  generated extension JSON deserialize.** Messages with `extensions N to M;`
  ranges and `json=true` codegen get a hand-written `Deserialize` impl that
  buffers `"[pkg.ext]"` JSON keys into a `serde_json::Value` before
  dispatching to `extension_registry::deserialize_extension_key`. The emitted
  path was a bare `::serde_json::Value`, which silently required every
  consumer of `json=true` codegen to declare `serde_json` directly in its own
  `Cargo.toml` — a footgun reported by Buf for `bufbuild_registry_*` SDKs
  generated against `buf/validate/validate.proto` (which has 21 extension
  ranges). `buffa` now re-exports `serde_json` (gated on the `json` feature,
  `#[doc(hidden)]`, matching the existing `bytes` re-export) and codegen
  emits `::buffa::serde_json::Value`, so consumers only need `buffa`,
  `buffa-types`, and `serde` (the latter for the `#[derive]` macro). No
  generated output exists for this path in the checked-in WKTs (none declare
  extension ranges), so no regen.

- **`buffa-codegen`: `descriptor.proto` types now resolve to
  `buffa-descriptor`, not `buffa-types`.** The auto-injected WKT
  extern_path `.google.protobuf` → `::buffa_types::google::protobuf`
  covers everything in the `google.protobuf` package, including
  `descriptor.proto` types — but `buffa-types` only ships the
  JSON-mappable WKTs. Any proto referencing a `descriptor.proto` type as
  a field — e.g. `buf/validate/validate.proto`, which has three `optional
  google.protobuf.FieldDescriptorProto.Type` fields — produced a
  generated path that doesn't exist:
  `::buffa_types::google::protobuf::field_descriptor_proto::Type`. An
  internal **file-level** extern resolution now routes
  `google/protobuf/descriptor.proto` to
  `::buffa_descriptor::generated::descriptor` and
  `google/protobuf/compiler/plugin.proto` to
  `::buffa_descriptor::generated::compiler`, taking priority over the
  package-level WKT mapping. Suppression mirrors the WKT mapping: a user
  `.google.protobuf` extern_path overrides it (preserving the long-standing
  behaviour that the override covers descriptor types too), and a file in
  `files_to_generate` resolves locally. **Consumers whose protos
  `import "google/protobuf/descriptor.proto"` and reference its types as
  fields must add `buffa-descriptor` to their `[dependencies]`** — the
  same way protos that reference WKTs require `buffa-types`. The
  user-facing `extern_path` API is unchanged (still package-prefix keyed).

- **`buffa`: closed-enum JSON helpers no longer require the enum to
  `impl Deserialize`.** `opt_closed_enum`, `repeated_closed_enum`, and
  `map_closed_enum` deserialized via `serde_json::from_value::<E>()`,
  which bound `E: DeserializeOwned`. That meant a closed-enum field whose
  enum type lives in an externally-generated crate built *without*
  `generate_json` — e.g. `google.protobuf.FieldDescriptorProto.Type` from
  `buffa-descriptor`, referenced by `buf/validate/validate.proto` — could
  not satisfy the bound and refused to compile under `json=true` codegen.
  The helpers now decode the buffered `serde_json::Value` directly via the
  `Enumeration` trait (`from_proto_name`, `from_i32`, default for `null`),
  which is the same dispatch the codegen-emitted `Deserialize` impl
  performs anyway. The `DeserializeOwned` bound is removed (a relaxation —
  non-breaking). Lenient mode (`ignore_unknown_enum_values`) is unchanged:
  any element that fails to decode — unknown variant, out-of-range
  integer, or wrong JSON type — is dropped from the container / leaves the
  optional unset, exactly as before. Additionally, that lenient filtering
  for closed-enum containers now works under `no_std`: the previous
  implementation needed the `std`-only scoped strict-mode override to
  surface a distinguishable error from the inner deserialize, but the new
  `Enumeration`-direct dispatch has no inner deserialize to override.

### Changed

- The workspace `[profile.release]` now sets `lto = true` and
  `codegen-units = 1`. This shrinks the prebuilt `protoc-gen-buffa` /
  `protoc-gen-buffa-packaging` release binaries by roughly 20% at the cost of
  ~2× clean release-build time. Cargo only honors profile sections from the
  top-level workspace, so library consumers of `buffa` / `buffa-build` do not
  inherit this — set `[profile.release]` in your own workspace (or
  `CARGO_PROFILE_RELEASE_LTO=true` for `cargo install`) to get the same
  benefit. ([#60](https://github.com/anthropics/buffa/issues/60))

- **`buffa-codegen`: empty ancillary content files and modules are no
  longer emitted.** A `.proto` with no oneofs / no extension declarations
  / `views=false` previously produced placeholder
  `<stem>.__oneof.rs` / `<stem>.__ext.rs` / `<stem>.__view.rs` /
  `<stem>.__view_oneof.rs` files containing only the `@generated` header,
  and the package stitcher unconditionally authored a
  `pub mod __buffa { pub mod oneof { ... } pub mod ext { ... } ... }`
  tree that `include!`d them. Codegen now omits an ancillary content file
  when it would be empty, the stitcher only `include!`s files that exist,
  and the `__buffa` wrapper (and each `view` / `oneof` / `ext` submodule
  inside it) is itself omitted when it would be empty — so a package with
  only owned messages emits no `__buffa` block at all. Eliminates pure
  noise in generated trees, editor file lists, search, and review diffs.
  **Consumers with checked-in generated code** will see file deletions
  and stitcher diffs on regeneration; remove orphaned empty files. The
  `__buffa::*` paths are an internal sentinel namespace (consumers reach
  for the natural-path re-exports added in 0.5.0), so no supported public
  surface changes — but a hand-written
  `use crate::pkg::__buffa::oneof::*;` for a package that has no oneofs
  would now fail to resolve (it was previously a no-op import of an
  empty module). ([#107](https://github.com/anthropics/buffa/pull/107))

[0.6.0]: https://github.com/anthropics/buffa/compare/v0.5.2...v0.6.0

## [0.5.2] - 2026-05-07

### Fixed

- **`buffa-codegen`: oneof `Serialize` match arms now use `Self::#variant`.**
  `generate_oneof_serialize` emits the manual JSON serde impl as
  `impl Serialize for #enum_ident { fn serialize(&self, …) { match self { … } } }`,
  where `Self` resolves to the oneof enum. The match arms used the
  fully-qualified `#enum_ident::#variant` form, which trips
  `clippy::use_self` in workspaces that opt it on — particularly visible
  under `connectrpc-build`, which doesn't carry an inner `#![allow(...)]`
  the way `protoc-gen-buffa-packaging` does, so the oneof companion file
  inherits the surrounding mod's lint set. The deserialize arms in
  `oneof_variant_deser_arm` remain qualified because they construct the
  oneof from inside the *message*'s `Deserialize` impl, where `Self` would
  be wrong. No behavioural change.
- **`buffa-codegen`: enum JSON deserialize errors use inlined format args.**
  The enum visitor's range-check and unknown-value error messages used
  positional `format!("enum value {} out of i32 range", v)` etc., which
  trip `clippy::uninlined_format_args` for the same reason as above (the
  enum impls live in the per-proto Owned content, outside the `__buffa`
  `#[allow(...)]` block). Now `format!("enum value {v} out of i32
  range")` etc. — semantically identical, lint-clean regardless of which
  module wrapper covers it.

[0.5.2]: https://github.com/anthropics/buffa/compare/v0.5.1...v0.5.2

## [0.5.1] - 2026-05-07

### Fixed

- **`buffa-codegen`: `ALLOW_LINTS` now includes `unused_qualifications`.**
  Cross-proto references within the same package are emitted through the
  canonical `super::super::__buffa::view::…` (and `…::oneof::…`) path even
  though the target lives in the same generated module. The bare name would
  resolve, but the canonical path is stable when a sibling proto defines a
  same-named natural-path re-export. Workspaces that opt
  `unused_qualifications = "warn"` and build with `-D warnings` were getting
  false positives from generated code; the lint is now in the package
  stitcher's `#[allow(...)]` block alongside `dead_code`, `unused_imports`,
  etc.

[0.5.1]: https://github.com/anthropics/buffa/compare/v0.5.0...v0.5.1

## [0.5.0] - 2026-05-05

This release is a minor bump under the
[Rust 0.x convention](https://doc.rust-lang.org/cargo/reference/semver.html):
the only API break is `#[non_exhaustive]` on `buffa_codegen::GeneratedFileKind`
(see *Changed* below), which affects downstream code generators only — it does
not change the runtime API. Everything else is additive.

**Consumers with checked-in generated code must regenerate** with the 0.5.0
toolchain before depending on the 0.5.0 runtime crates: generated code from
0.5.0's `buffa-codegen` references `ViewReborrow`, `decode_bytes_to_bytes`,
and `__private::arbitrary_bytes`, none of which exist in `buffa` 0.4.0.

### Breaking changes

- **`buffa_codegen::GeneratedFileKind` is now `#[non_exhaustive]`.** Match it
  with a wildcard arm — future kinds can then be added without a major
  version bump. Build integrations that compare with `==` (the common case,
  including connect-rust) are unaffected.

### Added

- `buffa_codegen::GeneratedFileKind::Companion` and `apply_companions` let
  downstream code generators (e.g. connect-rust) supply extra per-proto
  files that buffa wires into the per-package stitcher, instead of having
  to mislabel them as `GeneratedFileKind::Owned` and rely on filename
  matching. Companion files are `include!`d at package root alongside
  owned message types. ([#81](https://github.com/anthropics/buffa/issues/81))

- `OwnedView<V>` gains a `reborrow<'b>(&'b self) -> &'b V::Reborrowed<'b>` method
  that makes the internal `'static` lifetime visible as `'b` (the lifetime of the
  borrow), so view fields can be passed into functions or return types bounded by
  the `OwnedView`'s lifetime. Requires `V: ViewReborrow`, a safe trait whose
  `reborrow` method body is a covariance-checked subtype coercion; codegen emits
  the `impl` automatically for every generated view type. Hand-written view types
  opt in with `impl ViewReborrow for MyView<'static> { type Reborrowed<'b> =
  MyView<'b>; fn reborrow<'b>(this: &'b Self) -> &'b Self::Reborrowed<'b> { this } }`
  — the body fails to compile for invariant view types, so no `unsafe` is needed.
  ([#82](https://github.com/anthropics/buffa/issues/82))

- Codegen now emits "natural-path" `pub use` re-exports for ancillary types
  (views, oneof enums, view-of-oneof enums, file-level extension consts,
  `register_types`) at the module path you'd write first — `pkg::FooView`,
  `pkg::foo::Kind`, `pkg::foo::KindView`, etc. The canonical `__buffa::`
  paths are unchanged and remain what generated code and downstream codegen
  always reference; the re-exports are purely an ergonomic convenience and
  are silently skipped when the natural name is already taken by a real
  proto item or by another candidate re-export. Because of that skip rule,
  adding a proto type whose name shadows a re-export (e.g. `message FooView`
  next to `message Foo`) can silently rebind a natural path between releases
  — the canonical `__buffa::` path is always stable; use it directly when a
  natural import stops resolving (see `examples/conflicts` for one alias
  convention). ([#80](https://github.com/anthropics/buffa/issues/80))

- Doc comments in generated Rust code now resolve AIP-192 proto type cross-references
  (`[Book][google.example.v1.Book]`, `[Book][]`) to rustdoc intra-doc links.
  Only type-level refs are resolved; member refs such as `[Genre.GENRE_SCI_FI][]`
  fall back to escaped literals. Unknown or cross-crate references also fall back
  silently. ([#26](https://github.com/anthropics/buffa/issues/26))

- `protoc-gen-buffa` and `protoc-gen-buffa-packaging` now respond to
  `--version` / `-V` and `--help` / `-h` instead of blocking on stdin.
  Any other command-line argument prints a "this is a protoc plugin" hint
  to stderr and exits non-zero.

- `buffa::types::decode_bytes_to_bytes` reads a length-delimited `bytes` field
  into a `bytes::Bytes` via `Buf::copy_to_bytes`. When decoding from a
  `Bytes`-backed buffer this is a zero-copy refcount bump. Generated
  `merge_field` arms for `bytes_fields`-tagged fields (singular, optional,
  repeated, and oneof) now use it instead of `Bytes::from(decode_bytes(..)?)`,
  eliminating one allocation + memcpy per field on the owned decode path. Note
  that in the zero-copy case the resulting field aliases the source
  allocation, so the source buffer is freed only once every aliased field is
  dropped. Consumers with checked-in generated code must regenerate to pick
  this up. ([#53](https://github.com/anthropics/buffa/issues/53))

### Fixed

- `buffa-types --features arbitrary` now compiles. `Any.value` is
  `bytes::Bytes` (since 0.4.0 / #51), which has no `Arbitrary` impl.
  Codegen now emits `#[arbitrary(with = ::buffa::__private::arbitrary_bytes*)]`
  on every `bytes_fields`-typed field — singular, optional, and repeated
  struct fields plus oneof variant inner fields — when
  `generate_arbitrary = true`, so the struct-level `derive(Arbitrary)`
  succeeds. Map values are unaffected (they are always `Vec<u8>` regardless
  of `bytes_fields`). The same fix covers any user crate that uses
  `bytes_fields` + `generate_arbitrary`. `cargo doc --workspace
  --all-features` and `cargo clippy --workspace --all-features` are also
  unblocked, and CI now runs `cargo check --workspace --all-features` to
  prevent recurrence.
  ([#88](https://github.com/anthropics/buffa/issues/88))

- `write_to` now emits fields in ascending field-number order regardless of
  cardinality (singular / repeated / map / oneof), matching prost,
  protoc-C++, and the spec's serialize-in-field-order recommendation.
  Previously fields were emitted grouped by kind, which broke
  byte-equivalence with other implementations for messages mixing a
  high-numbered singular field with a lower-numbered repeated/map/oneof.
  Decoders accept any order, so this is not a wire-compat break, but
  consumers content-addressing serialized bytes (e.g. `hash(encode(msg))`)
  will see different hashes for affected message shapes.
  ([#75](https://github.com/anthropics/buffa/issues/75))

[0.5.0]: https://github.com/anthropics/buffa/compare/v0.4.0...v0.5.0

## [0.4.0] - 2026-04-27

### Breaking changes

- **Ancillary generated types moved under `pkg::__buffa::`.** View structs,
  oneof enums, view-of-oneof enums, extension consts, and `register_types`
  no longer share the package-level Rust namespace with owned message
  structs. The new layout:

  | Item | Before | After |
  |---|---|---|
  | View struct | `pkg::FooView` | `pkg::__buffa::view::FooView` |
  | Nested view | `pkg::foo::BarView` | `pkg::__buffa::view::foo::BarView` |
  | Oneof enum | `pkg::foo::KindOneof` | `pkg::__buffa::oneof::foo::Kind` |
  | View-of-oneof | `pkg::foo::KindOneofView` | `pkg::__buffa::view::oneof::foo::Kind` |
  | Extension const | `pkg::FOO` | `pkg::__buffa::ext::FOO` |
  | Registration fn | `pkg::register_types` (per file) | `pkg::__buffa::register_types` (per package) |

  Owned message structs and nested-type modules are unchanged. Migration is
  a mechanical path rewrite per the table above. The `Oneof` / `OneofView`
  suffixes are dropped — the parallel module tree disambiguates.

  This makes name collisions between user proto types and codegen-derived
  ancillary names structurally impossible. `__buffa` is the **only** name
  codegen reserves in user namespace; it aligns with the existing `__buffa_`
  reserved field-name prefix. A proto message, file-level enum, or package
  segment that snake-cases to `__buffa` is rejected with
  `CodeGenError::ReservedModuleName`.

- **Consumer include pattern: use `buffa::include_proto!("dotted.pkg")`.**
  Codegen now emits a per-package `<dotted.pkg>.mod.rs` stitcher alongside
  the per-proto content files. Hand-authored
  `include!(concat!(env!("OUT_DIR"), "/my_file.rs"))` blocks no longer
  produce a complete module; replace with:

  ```rust
  pub mod my_pkg {
      buffa::include_proto!("my.pkg");
  }
  ```

  `buffa-build`'s `generate_include_file()` already emits the correct
  structure; consumers using that helper need no change.

- **`__buffa_cached_size` is removed from all generated structs (owned and
  view); `Message::compute_size` / `write_to` and `ViewEncode::compute_size` /
  `write_to` now take a `&mut SizeCache` parameter.** Sizes are recorded in an
  external pre-order `Vec<u32>` cache that the provided `encode*` methods
  construct internally, so generated types contain only their proto fields
  plus `__buffa_unknown_fields` — no interior mutability, structurally
  `Send + Sync`, and concurrent `encode()` of the same `&msg` from multiple
  threads is sound. `Message::cached_size()` and `ViewEncode::cached_size()`
  are removed; use the new provided `encoded_len()` to get the size alone.
  `__private::CachedSize` is removed. Hand-written `Message` / `ViewEncode`
  impls must add the `cache: &mut SizeCache` parameter, drop `cached_size()`,
  and (for nested message fields) wrap recursion in `cache.reserve()` /
  `cache.set()`; see the [custom-types section of the user
  guide](docs/guide.md#custom-type-implementations) for the pattern.
  ([#14](https://github.com/anthropics/buffa/issues/14),
  [#22](https://github.com/anthropics/buffa/pull/22))
- **`DefaultInstance` and `DefaultViewInstance` are no longer `unsafe` traits,
  and `HasDefaultViewInstance` is removed.** The liveness and immutability
  invariants are fully encoded by the return type and cannot be violated by
  a safe implementation. `DefaultViewInstance` is now implemented for
  `FooView<'v>` at every lifetime (not just `'static`), with
  `fn default_view_instance<'a>() -> &'a Self where Self: 'a`; the
  covariant lifetime coercion happens in the impl body where the compiler
  checks it via ordinary subtyping, eliminating the raw pointer cast in
  `Deref for MessageFieldView`. Hand-written impls must drop the `unsafe`
  keyword and adopt the new method signature; the separate
  `HasDefaultViewInstance` impl is no longer needed.
  ([#68](https://github.com/anthropics/buffa/issues/68),
  [#69](https://github.com/anthropics/buffa/issues/69))
- **`CodeGenError::OneofNameConflict` and `::ViewNameConflict` removed.**
  These collisions are now structurally impossible (the inputs that
  previously triggered them produce valid output).
- **`google.protobuf.Any.value` is now `::bytes::Bytes` instead of `Vec<u8>`.**
  Makes `Any::clone()` a cheap refcount bump (up to ~170x faster for large
  payloads) instead of a full memcpy. Call sites constructing an `Any` by hand
  need `.into()` on the payload (e.g. `value: my_vec.into()`, or pass `Bytes`
  directly). Reading `any.value` is unchanged — `Bytes` derefs to `&[u8]`.
  `buffa-types` now depends on `bytes` unconditionally.

### Deprecated

- **`buffa_build::proto_path_to_rust_module`** — consumers should use
  the per-package `<pkg>.mod.rs` stitcher path via `buffa::include_proto!`
  instead.

### Added

- **`ViewEncode<'a>` — serialization from borrowed view types.** Generated
  `*View<'a>` types implement `ViewEncode` (whenever views are generated,
  i.e. `generate_views(true)`, the default) with the same two-pass
  `compute_size`/`write_to` model as `Message`. Views can be constructed
  from borrowed `&'a str` / `&'a [u8]` and encoded without intermediate
  `String`/`Vec` allocation. Benchmarks: parity on serialize-only; ~6× on
  build+encode for a 15-label string-map message.
- **`buffa::include_proto!("dotted.pkg")` macro** — wraps the per-package
  `.mod.rs` stitcher; the canonical consumer integration point.
- **`MapView::new(Vec)` / `From<Vec>` / `FromIterator`** for constructing
  map views directly (for `ViewEncode`).
- **`SizeCache`** — external pre-order size table for the two-pass encode
  protocol (`[u32; 16]` inline + `Vec<u32>` spill, allocation-free for ≤16
  nested LEN sub-messages). The provided `encode*()` methods construct one
  internally; for hot loops, the new `encode_with_cache(&mut SizeCache, buf)`
  reuses a single cache across calls.
- **`Message::encoded_len()` / `ViewEncode::encoded_len()`** — provided
  method returning the serialized size without writing (replaces
  `compute_size()`-then-discard).
- **`Enumeration::values()`** — `&'static [Self]` slice of all variants for
  iteration.
- **`buffa-build` / `buffa-codegen`: `type_attribute`, `field_attribute`,
  `message_attribute`, `enum_attribute`** — attach Rust attributes (e.g.
  `#[derive(...)]`, `#[serde(...)]`) to specific generated types or fields
  by proto path.
- **`protoc-gen-buffa`: `text=true` and `allow_message_set=true` plugin
  parameters** — match the existing `buffa-build` config flags.
- **`#[must_use]` on `Message`/`ViewEncode` `compute_size`, `encoded_len`,
  `encode_to_vec`, `encode_to_bytes`.**

### Fixed

- A proto message named `Option` — anywhere in the proto package, including
  nested in a sibling message or in another file — no longer shadows
  `core::option::Option` in generated optional/oneof field types and the
  JSON deserialize path. Generated code now always emits the
  fully-qualified `::core::option::Option`.
  ([#36](https://github.com/anthropics/buffa/issues/36),
  [#64](https://github.com/anthropics/buffa/issues/64))
- Oneof variant names that PascalCase to a reserved Rust identifier (in
  practice, proto field `self` → variant `Self`) are now escaped.
  ([#47](https://github.com/anthropics/buffa/issues/47))
- Nested type and oneof sharing the same name (the gh#31 `RegionCodes`
  case) and `Foo` next to `FooView` (gh#32) — both now structurally
  resolved by the `__buffa::` namespacing above.

[0.4.0]: https://github.com/anthropics/buffa/compare/v0.3.0...v0.4.0

## [0.3.0] - 2026-04-01

### Breaking changes

- **`Extension::new(number)` → `Extension::new(number, extendee)`.** Same for
  `Extension::with_default`. Codegen consumers are unaffected — the `pub const`
  items are regenerated. Hand-written `Extension` consts (unusual) need the
  extendee string added.
- **`ExtensionSet` trait gained a required `const PROTO_FQN: &'static str`.**
  Codegen consumers are unaffected. Hand-written impls need the const added.
- **`extension()`, `set_extension()`, `clear_extension()` now panic on extendee
  mismatch** (previously: silently returned `None` / no-op). `has_extension()`
  returns `false` gracefully. Catches `field_options.extension(&MESSAGE_OPTION)`
  bugs at the first call site; matches protobuf-go (panics) and protobuf-es
  (throws).

### Deprecated

- **`set_any_registry`, `set_extension_registry`** — use
  `buffa::type_registry::set_type_registry` instead, which installs all maps
  in one call. The deprecated functions still work.
- **`AnyTypeEntry` → `JsonAnyEntry`, `ExtensionRegistryEntry` → `JsonExtEntry`.**
  Type aliases for one release cycle. The text-format fields have moved to
  separate `TextAnyEntry` / `TextExtEntry` structs in `type_registry`.

### Added

- **Full extension support.** `Extension<C>` typed descriptors,
  `ExtensionSet` trait with `extension`/`set_extension`/`has_extension`/
  `clear_extension`/`extension_or_default`, codec types for every proto field
  type (including `GroupCodec` for editions `DELIMITED` / proto2 groups),
  proto2 `[default = ...]` on extension declarations, and MessageSet wire
  format behind `CodeGenConfig::allow_message_set`. See the
  [Extensions section of the user guide](docs/guide.md#extensions-custom-options).
- **`TypeRegistry`** — unified registry covering `Any` type entries and
  extension entries for both JSON and text formats. Codegen emits
  `register_types(&mut TypeRegistry)` per file; call once per generated file,
  then `set_type_registry(reg)`. JSON entries (`JsonAnyEntry`, `JsonExtEntry`)
  and text entries (`TextAnyEntry`, `TextExtEntry`) live in feature-split
  maps so `json` and `text` are independently enableable.
- **`JsonParseOptions::strict_extension_keys`** — error on unregistered `"[...]"`
  JSON keys (default: silently drop, matching pre-0.3 behavior for all unknown
  keys).
- **Editions `features.message_encoding = DELIMITED`** — fully supported in
  codegen, previously parsed but ignored. Message fields with this feature use
  the group wire format (StartGroup/EndGroup) instead of length-prefixed.
- **Text format (`textproto`)** — the `buffa::text` module provides
  `TextFormat` trait, `TextEncoder`, `TextDecoder`, and `encode_to_string` /
  `decode_from_str` conveniences. Enable with `features = ["text"]`
  (zero-dependency, `no_std`-compatible) and `Config::generate_text(true)`.
  Covers `Any` expansion (`[type.googleapis.com/...] { ... }`), extension
  brackets (`[pkg.ext] { ... }`), and group/DELIMITED naming. `Any` expansion
  and extension brackets consult the text maps in `TypeRegistry` — the `json`
  and `text` features are independently enableable. Passes the full
  text-format conformance suite (883/883).
- **Conformance:** `TestAllTypesEdition2023` enabled; binary+JSON 5539 → 5549
  passing (std). Text format suite 0 → 883 passing (was entirely skipped).
- **`buffa-descriptor` crate** — `FileDescriptorProto` and friends are now in a
  standalone crate that depends only on `buffa`, so descriptor types are usable
  without pulling in `quote`/`syn`/`prettyplease`. `buffa-codegen` re-exports
  the module so existing `buffa_codegen::generated::*` paths still resolve.
  ([#8](https://github.com/anthropics/buffa/pull/8))
- **Proto source comments → rustdoc.** Comments from `.proto` files are now
  emitted as `///` doc comments on generated structs, fields, enums, variants,
  and view types. Requires `--include_source_info` (set automatically by
  `buffa-build` and the protoc plugins).
  ([#7](https://github.com/anthropics/buffa/pull/7))
- **`buffa::encoding::MAX_FIELD_NUMBER`** constant (`(1 << 29) - 1`), replacing
  the magic number at all call sites.
  ([#21](https://github.com/anthropics/buffa/pull/21))

### Changed

- **`buffa-build` skips writing unchanged outputs**, avoiding mtime bumps that
  trigger needless downstream recompilation.
  ([#17](https://github.com/anthropics/buffa/pull/17))
- **Generated code emits `Self`** in `impl` blocks instead of repeating the
  type name, so consumer crates that enable `clippy::use_self` get clean
  output. ([#15](https://github.com/anthropics/buffa/pull/15))

### Fixed

- **Codegen no longer reports a false name collision** between a nested type
  and a proto3 `optional` field whose synthetic oneof PascalCases to the same
  name. ([#20](https://github.com/anthropics/buffa/pull/20),
  fixes [#12](https://github.com/anthropics/buffa/issues/12))
- **Generated rustdoc no longer breaks on proto comments** containing
  `[foo][]` reference-style links or bare URLs — these are now escaped so
  rustdoc treats them as literal text.
  ([#25](https://github.com/anthropics/buffa/pull/25))

[0.3.0]: https://github.com/anthropics/buffa/compare/v0.2.0...v0.3.0

## [0.2.0] - 2026-03-16

### Breaking changes

- **`protoc-gen-buffa`: the `mod_file=<name>` option is removed.** Module tree
  assembly (`mod.rs` generation) is now a separate plugin,
  `protoc-gen-buffa-packaging`. The codegen plugin emits per-file `.rs` only
  and no longer requires `strategy: all`.

  Migration - replace this:

  ```yaml
  plugins:
    - local: protoc-gen-buffa
      out: src/gen
      strategy: all
      opt: [mod_file=mod.rs]
  ```

  with this:

  ```yaml
  plugins:
    - local: protoc-gen-buffa
      out: src/gen
    - local: protoc-gen-buffa-packaging
      out: src/gen
      strategy: all
  ```

  Passing `mod_file=` to the 0.2 plugin is a hard error with a migration hint
  (not a silent no-op).

### Added

- **`protoc-gen-buffa-packaging`** - new protoc plugin that emits a `mod.rs`
  module tree for per-file output. Works with any codegen plugin that follows
  buffa's per-file naming convention (`foo/v1/bar.proto` -> `foo.v1.bar.rs`).
  Invoke once per output tree; compose via multiple buf.gen.yaml entries.
  Optional `filter=services` restricts the tree to proto files that declare
  at least one `service`, for packaging service-stub-only output from plugins
  layered on buffa. Released as standalone binaries for the same five targets
  as `protoc-gen-buffa`, with SLSA provenance and cosign signatures.

- **`buffa-codegen`: `"."` accepted as a catch-all `extern_path` prefix.**
  `extern_path = (".", "crate::proto")` maps every proto package to an
  absolute Rust path rooted at `crate::proto`. More-specific mappings (including
  the auto-injected WKT mapping) still win via longest-prefix-match.

### Library compatibility

`buffa`, `buffa-types`, `buffa-codegen`, and `buffa-build` have no breaking
API changes in this release. The version bump reflects the
`protoc-gen-buffa` CLI change; library consumers upgrading from 0.1 should
see no code changes required.

[0.2.0]: https://github.com/anthropics/buffa/compare/v0.1.0...v0.2.0

## [0.1.0] - 2026-03-07

Initial release.

### Protobuf feature coverage

| Feature | Status |
|---|---|
| Binary wire format (proto2, proto3, editions 2023/2024) | ✅ |
| Proto3 JSON canonical mapping | ✅ |
| Well-known types (Timestamp, Duration, Any, Struct, Value, FieldMask, wrappers) | ✅ |
| Unknown field preservation | ✅ (default on) |
| Zero-copy view types | ✅ |
| Open enums (`EnumValue<E>`) with unknown-value preservation | ✅ |
| Closed enums (proto2) with unknown-value routing to unknown fields | ✅¹ |
| proto2 groups (singular, repeated, oneof) | ✅ |
| proto2 custom defaults (`[default = X]`) | ✅ on `required`; `optional` stays `None` |
| Editions feature resolution (`field_presence`, `enum_type`, `repeated_field_encoding`, `utf8_validation`) | ✅ |
| Editions `message_encoding = DELIMITED` | ⚠️ Parsed but ignored — see Known Limitations in README |
| `no_std` + `alloc` (core runtime, views, JSON) | ✅ |
| Text format (`textproto`) | ❌ Not planned |
| proto2 extensions | ❌ Not planned (use `Any`) |
| Runtime reflection | ❌ Not planned for 0.1 |

¹ See Known Limitations for two closed-enum edge cases (packed-repeated in views, map values).

### Conformance

Passes the [protobuf conformance suite](https://github.com/protocolbuffers/protobuf/tree/main/conformance) (v33.5):

- **5,539 passing** binary + JSON tests (std)
- **5,519 passing** binary + JSON tests (no_std — the 20-test gap is `IgnoreUnknownEnumStringValue*` in repeated/map contexts, which requires scoped strict-mode override; `no_std` has `set_global_json_parse_options` for singular-enum accept-with-default but not container filtering)
- **2,797 passing** via-view mode (binary → `decode_view` → `to_owned_message` → encode; direct JSON decode is not supported for views)
- **0 expected failures** across all three runs
- Text-format tests (883) are skipped (not supported)

### Test coverage

- **94.3% line coverage** (workspace, including build-script codegen paths)
- **1,018 unit tests** across runtime, codegen, types, and integration
- **6 fuzz targets**: binary decode (proto2, proto3, WKT), binary encode, JSON round-trip, WKT string parsers
- **googleapis stress test**: codegen compiles all ~3,000 `.proto` files in the Google Cloud API set
- **protoc compatibility**: plugin tested against protoc v21–v33

### Benchmarks (Intel Xeon Platinum 8488C)

Comparison against `prost` 0.13 (lower = buffa faster):

| Operation | buffa vs prost |
|---|---|
| Binary encode | **0.56–0.74×** (26–44% faster) |
| Binary decode | 0.91–1.29× (mixed; deep-nested messages slower) |
| JSON encode | 0.97–1.08× (parity) |
| JSON decode | **0.40–0.88×** (12–60% faster) |

See the [README Performance section](README.md#performance) for charts and raw data.

### Crates

This release publishes:

- `buffa` — core runtime
- `buffa-types` — well-known types (Timestamp, Duration, Any, etc.)
- `buffa-codegen` — descriptor → Rust source (for downstream code generators)
- `buffa-build` — `build.rs` integration
- `protoc-gen-buffa` — protoc plugin binary (also released as standalone binaries for linux-x86_64, linux-aarch64, darwin-x86_64, darwin-aarch64, windows-x86_64)

MSRV: Rust 1.85.

[0.1.0]: https://github.com/anthropics/buffa/releases/tag/v0.1.0
