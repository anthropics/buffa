# Migrating from prost to buffa

A step-by-step guide for migrating an existing prost-based project to buffa.

## Where is `#[derive(Message)]`?

Buffa generates message types from `.proto` files instead of treating Rust attributes as the schema. Keeping `.proto` as the source of truth preserves protobuf's cross-language contract and its surrounding tooling, including schema registries and breaking-change checks. To attach buffa implementations to an existing Rust type while retaining that schema, use [`extern_path` and the custom-type options](guide.md#custom-type-implementations).

A limited derive for self-contained tests and examples is under discussion in [#226](https://github.com/anthropics/buffa/issues/226).

## 1. Swap dependencies

```diff
 # Cargo.toml
 [dependencies]
-prost = "0.13"
-prost-types = "0.13"
+buffa = "0.10"
+buffa-types = "0.10"

 [build-dependencies]
-prost-build = "0.13"
+buffa-build = "0.10"
```

If you use JSON serialization via `pbjson`:

```diff
 [dependencies]
-pbjson = "0.7"
-pbjson-types = "0.7"
+buffa = { version = "0.10", features = ["json"] }
+buffa-types = { version = "0.10", features = ["json"] }
 serde_json = "1"
-
-[build-dependencies]
-pbjson-build = "0.7"
```

## 2. Rewrite `build.rs`

```diff
 // build.rs
 fn main() {
-    prost_build::compile_protos(
-        &["proto/my_service.proto"],
-        &["proto/"],
-    ).unwrap();
+    buffa_build::Config::new()
+        .files(&["proto/my_service.proto"])
+        .includes(&["proto/"])
+        .compile()
+        .unwrap();
 }
```

With configuration:

```diff
-prost_build::Config::new()
-    .btree_map(&["."])
-    .bytes(&["my_pkg.MyMessage.data"])
-    .type_attribute(".", "#[derive(serde::Serialize)]")
-    .out_dir("src/generated/")
-    .compile_protos(&["src/items.proto"], &["src/"])?;
+buffa_build::Config::new()
+    .files(&["src/items.proto"])
+    .includes(&["src/"])
+    .out_dir("src/generated/")
+    .map_type(buffa_build::MapRepr::BTreeMap)
+    .use_bytes_type_in(&[".my_pkg.MyMessage.data"])
+    .generate_json(true)       // built-in, proto-conformant JSON
+    .compile()?;
```

In `src/lib.rs`, replace prost's per-file `include!` with buffa's per-package macro:

```diff
 pub mod proto {
-    include!(concat!(env!("OUT_DIR"), "/my.package.rs"));
+    buffa::include_proto!("my.package");
 }
```

Or use `.include_file("_include.rs")` in the build config and `include!` that single file — recommended when your protos span multiple packages.

## 3. Optional message fields

For a singular proto3 message field, prost normally generates `Option<M>`. It generates `Option<Box<M>>` when it needs to break a recursive type cycle or when the field is configured with `prost_build::Config::boxed`. Buffa's `MessageField` dereferences to the default message when unset.

```diff
 // Reading a sub-message field
-if let Some(ref addr) = msg.address {
-    println!("{}", addr.street);
-}
+println!("{}", msg.address.street);  // "" if unset
+if msg.address.is_set() {
+    // handle set case
+}

 // Setting
-msg.address = Some(Address {
-    street: "123 Main".into(),
-    ..Default::default()
-});
+msg.address = Address {
+    street: "123 Main".into(),
+    ..Default::default()
+}.into();

 // Or use get_or_insert_default for piecewise construction
+msg.address.get_or_insert_default().street = "123 Main".into();

 // Clearing
-msg.address = None;
+msg.address = buffa::MessageField::none();

 // Converting to Option for interop
-let opt: Option<&Address> = msg.address.as_ref();
+let opt: Option<&Address> = msg.address.as_option();

 // Converting an Option<&Address> back to a field (clones the Address)
+msg.address = opt.cloned().into();

 // Enforcing presence (e.g. in an RPC handler)
-let addr = msg.address.ok_or_else(|| Error::missing("address"))?;
+let addr = msg.address.ok_or_else(|| Error::missing("address"))?;  // same
```

For a boxed prost field, use `as_deref()` in place of `as_ref()` to get an `Option<&Address>`. The buffa examples are the same whether prost boxes the field or not.

As with prost's `Option`, equality on a `MessageField` includes presence. An unset field differs from one set to the default message. Dereferencing both sides ignores presence only at that level. For example, if `a.person` is unset and `b.person` contains only an explicitly set, empty `address`, then `*a.person != *b.person` because the addresses differ in presence. Comparing `*a.person.address == *b.person.address` gives `true`.

## 4. Enum fields

Prost represents all enum fields as `i32`. Buffa uses `EnumValue<E>` for open enums (proto3 default) and bare `E` for closed enums (proto2).

```diff
 // Setting an enum field
-msg.status = Status::Active as i32;
+msg.status = Status::ACTIVE.into();

 // Reading
-match Status::try_from(msg.status) {
-    Ok(Status::Active) => { /* ... */ }
-    Ok(s) => { /* other known variant */ }
-    Err(_) => { /* unknown value */ }
-}
+match msg.status {
+    buffa::EnumValue::Known(Status::ACTIVE) => { /* ... */ }
+    buffa::EnumValue::Known(s) => { /* other known variant */ }
+    buffa::EnumValue::Unknown(v) => { /* unknown value */ }
+}
+// or use direct comparison:
+if msg.status == Status::ACTIVE { /* ... */ }

 // Getting the raw integer
-let raw: i32 = msg.status;
+let raw: i32 = msg.status.to_i32();
```

Buffa keeps the proto `SHOUTY_SNAKE_CASE` value names as the definitive Rust variants, but it also emits idiomatic `UpperCamelCase` associated-const aliases (prefix-stripped, the same names prost generates), so `Status::Active`-style spellings carried over from prost code resolve as-is — in expressions and in `match` patterns alike.

For proto2 closed enums, Buffa follows closed-enum semantics by default and routes unknown wire values through unknown fields. If you need prost-style direct access to unknown values while migrating, configure `open_enums_in` for the affected enum type, field, or package prefix.

## 5. Encoding API

```diff
 use buffa::Message;  // was: use prost::Message;

 // Encode to Vec — unchanged
 let bytes = msg.encode_to_vec();

 // Encode to buffer — no Result; panics only past the 2 GiB
 // protobuf limit (try_encode is the error-returning twin)
-msg.encode(&mut buf)?;
+msg.encode(&mut buf);

 // encoded_len — same name, returns u32 (try_encoded_len for no-panic)
-let len = msg.encoded_len();
+let len = msg.encoded_len() as usize;
```

### Map entries

prost leaves a map entry's key or value out when it holds the default; buffa writes both, as the C++ and Java runtimes do. Both decode the same, but the bytes differ. If stored or hashed map encodings must not change, turn on `.map_entries_omit_defaults(true)` to leave a default key or value out as prost does, and keep the entry order with `.map_type(buffa_build::MapRepr::BTreeMap)` where prost used `btree_map`. The option removes this difference, except for the float and message values described in the next paragraph. Other differences remain, for example: buffa writes back the [unknown fields](#unknown-field-preservation) it read.

The option leaves out what a missing field decodes to: zero, `false`, empty, an open enum's 0, a closed enum's first value, and a message value that encodes to nothing. A `-0.0` float or double value is written, where prost, which compares with `==`, leaves it out: a missing value decodes to `0.0`, so leaving it out would lose the sign. It is the same rule a singular `float` or `double` without `optional` follows, in buffa and in the proto3 spec — only `+0.0` is the default — and prost leaves `-0.0` out there as well. prost also leaves out a message value equal to its default, so a value that equals its default but still encodes a field, such as a `required` field at its default or a float field holding `-0.0`, is written by buffa and not by prost.

It applies to the owned, view and lazy view encoders of the messages generated with it. A lazy view keeps its singular and repeated message fields undecoded and writes them as they were read, so map entries inside them keep the encoding they arrived with, and every encoder writes entries kept as unknown fields as they were read. A value of an enum made open with `open_enums_in` is left out at 0, which a missing open enum decodes to, where prost leaves out its first value; the two differ only for an enum whose first value is not 0, which protoc rejects as a map value, so the case can occur only with a descriptor set that another tool built. Each crate's types encode as that crate was generated; `google.protobuf.Struct`, the well-known type with a map field, comes from `buffa-types` and writes both fields, and so does `DynamicMessage`. `protoc-gen-buffa` has no `map_type` option, so through the plugin a map with several entries keeps `HashMap` order. With `CodecStrategy::Table`, messages with a map field keep the unrolled codec, and a `codec_strategy_in` rule that selects the table for such a message by its exact path is an error.

## 6. Decoding API

```diff
 // Decode from bytes::Buf — now takes &mut
-let msg = Person::decode(buf)?;
+let msg = Person::decode(&mut buf)?;

 // Decode from slice — use the convenience method
-let msg = Person::decode(&*bytes)?;
+let msg = Person::decode_from_slice(&bytes)?;

 // Merge
-msg.merge(buf)?;
+msg.merge_from_slice(&bytes)?;
```

### Error types

Prost's `DecodeError` is an opaque struct with a description string. Buffa's `DecodeError` is a structured enum you can match on:

```rust,ignore
match Person::decode_from_slice(&bytes) {
    Ok(msg) => { /* ... */ }
    Err(buffa::DecodeError::InvalidUtf8) => { /* bad string */ }
    Err(buffa::DecodeError::RecursionLimitExceeded) => { /* too deep */ }
    Err(e) => { /* other decode error */ }
}
```

## 7. Well-known type imports

```diff
-use prost_types::Timestamp;
-use prost_types::Duration;
-use prost_types::Any;
-use prost_types::Struct;
-use prost_types::Value;
+use buffa_types::google::protobuf::Timestamp;
+use buffa_types::google::protobuf::Duration;
+use buffa_types::google::protobuf::Any;
+use buffa_types::google::protobuf::Struct;
+use buffa_types::google::protobuf::Value;
```

**Important:** Prost maps some wrapper types to Rust primitives (`google.protobuf.Int32Value` → `i32`, `google.protobuf.Empty` → `()`). Buffa does not — all well-known types are proper structs:

```diff
 // Wrapper types
-let val: Option<i32> = msg.optional_int;       // prost maps to primitive
+let val: buffa::MessageField<buffa_types::google::protobuf::Int32Value> = msg.optional_int;
+let inner: i32 = msg.optional_int.value;        // access the wrapped value
```

## 8. JSON serialization

If you were using `pbjson` / `pbjson-build` for proto-canonical JSON:

```diff
 // build.rs
-prost_build::Config::new()
-    .compile_protos(&["my.proto"], &["proto/"])?;
-pbjson_build::Builder::new()
-    .register_descriptors(&descriptor_bytes)?
-    .build(&[".my_package"])?;
+buffa_build::Config::new()
+    .files(&["my.proto"])
+    .includes(&["proto/"])
+    .generate_json(true)     // built-in, no separate crate needed
+    .compile()?;
```

Usage is the same — `serde_json::to_string` / `serde_json::from_str`.

## 9. New capabilities

These are buffa features with no prost equivalent:

### Zero-copy views

```rust,ignore
use buffa::MessageView;
use my_crate::pkg::__buffa::view::PersonView;

let view = PersonView::decode_view(&bytes)?;
println!("name: {}", view.name);  // &str, no allocation

let owned: Person = view.to_owned_message()?;
```

### `OwnedView` for async/RPC use

`OwnedView<V>` wraps a view with its backing `Bytes` buffer, producing a `'static + Send + Sync` type that works with tower, `tokio::spawn`, and RPC frameworks. Codegen emits a per-message `PersonOwnedView` wrapper with field accessor methods:

```rust,ignore
let view = PersonOwnedView::decode(bytes)?;
println!("name: {}", view.name());  // accessor, zero-copy, 'static
```

### Unknown field preservation

Buffa preserves unknown fields by default. Messages decoded from a newer schema version retain the unknown fields through re-encoding.

### Linear-time serialization

Buffa's two-pass `compute_size()` / `write_to()` model avoids the quadratic size computation that affects prost with deeply nested messages.

## 10. Feature comparison

The buffa equivalent of each prost-build feature, or a note that there is none:

| prost feature | buffa status |
|---------------|-------------|
| `btree_map(&[...])` | Supported. `.map_type(buffa_build::MapRepr::BTreeMap)` for all, or `.map_type_in(buffa_build::MapRepr::BTreeMap, &[...])` for specific fields. Paths are fully qualified (`".my_pkg.MyMessage.items"`), and the leading dot is optional. prost's suffix paths (`"items"`, `"MyMessage.items"`) are not supported: `"items"` is read as `".items"`, matches no field, and produces a build warning. |
| map entry encoding (default key or value left out) | Opt-in: `.map_entries_omit_defaults(true)`. See [Map entries](#map-entries). |
| `bytes(&[...])` | Supported. `.use_bytes_type()` for all, or `.use_bytes_type_in(&[...])` for specific fields. Paths are matched as for `map_type_in`. |
| `extern_path(proto, rust)` | Supported. Same API, both package-level (`.extern_path(".pkg", "::crate")`) and per-type (`.extern_path(".google.protobuf.Timestamp", "::pbjson_types::Timestamp")`) mappings. A per-type mapping to a non-buffa crate requires `.generate_views(false)`, or map to a buffa-generated crate instead — see [External type paths](guide.md#external-type-paths). |
| `type_attribute(path, attr)` | Supported. Same API, plus `message_attribute` / `enum_attribute` / `oneof_attribute` for narrower targeting. (For serde, prefer `generate_json(true)`, which emits the proto3-canonical JSON impls.) |
| `field_attribute(path, attr)` | Supported. Same API, with one difference: on a oneof's path (`".pkg.Msg.my_oneof"`), prost-build puts the attribute on the struct field holding the oneof and on every variant, buffa on the variants only. Use `oneof_struct_field_attribute` for the struct field. |
| `skip_debug(&[...])` | Supported. `buffa_build::Config::skip_debug(&[...])` omits the generated `Debug` for matching messages and their oneof enums, so you can write your own. Four differences from prost-build. Paths must be fully qualified (`".my_pkg.Uuid4"`): a prost suffix path (`"Uuid4"`) matches nothing and produces a build warning. Repeated calls accumulate, where prost-build's replace the list. An enum loses its `Debug` only when a path is its exact name, and then needs a hand-written impl, because `buffa::Enumeration` requires `Debug`. Matched views and view oneofs retain `Debug` with fully redacted output. |
| `service_generator(...)` | Not supported. Services codegen is planned. |
| `#[derive(prost::Message)]` | No derive; generate from `.proto` or use `extern_path` for an existing Rust type. See [Where is `#[derive(Message)]`?](#where-is-derivemessage). |
| `prost::Name` trait | `buffa::MessageName` — same shape (`PACKAGE`, `NAME`, plus `FULL_NAME` and `TYPE_URL`), but all four are `&'static str` consts computed at codegen time rather than runtime `format!` calls. Replace `M::full_name()` with `M::FULL_NAME` and `M::type_url()` with `M::TYPE_URL`. Implemented for both owned messages and view types. |

Features that buffa has but prost does not:

| buffa feature | prost equivalent |
|---------------|-----------------|
| `MessageField` (deref to default) | `Option<T>`, or `Option<Box<T>>` for boxed fields |
| `EnumValue<E>` (typed open enums) | `i32` (raw integer) |
| Zero-copy `MessageView` types | None |
| Unknown field preservation | None |
| Built-in proto-canonical JSON | Requires `pbjson` / `pbjson-build` |
| Two-pass cached-size encoding | None (recomputes at each level) |
| Proto2 closed enum support | Partial (no closed-enum routing to unknown fields) |
| Protobuf editions support | None |
| Runtime reflection — `DescriptorPool` / `DynamicMessage` in `buffa-descriptor`, plus `ReflectMessage` on generated types via `reflect_mode` (see [Runtime reflection](guide.md#runtime-reflection)) | Requires the separate `prost-reflect` crate; no reflection on prost-generated types themselves |
