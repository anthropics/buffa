# Buffa User Guide

A comprehensive guide to using buffa for Protocol Buffers in Rust.

## Installation

Add buffa to your project:

```sh
cargo add buffa
cargo add buffa-types           # well-known types (Timestamp, Duration, Any, etc.)
cargo add --build buffa-build
```

The Cargo dependency is all you need when generating code via `buffa-build` or the `buf.build/anthropics/buffa` remote plugin. A [Homebrew](https://brew.sh) formula is also available:

```sh
brew install buffa
```

This is **optional** — it does not install the library. It puts the `protoc-gen-buffa` and `protoc-gen-buffa-packaging` plugin binaries on your `PATH` (and pulls in `protobuf` for `protoc`), which is only useful if you are driving codegen through a `local:` buf plugin reference or invoking `protoc --buffa_out` directly. See [Installing the protoc plugins](#installing-the-protoc-plugins) for details and for pinning the plugin version to match your Cargo dependency.

### Feature flags

`buffa` and `buffa-types` share the same names for the core feature flags, and each adds a few crate-specific ones:

| Feature | Default | Enables |
|---------|---------|---------|
| `std` | Yes | `std::io::Read` decoders, `HashMap` for map fields, `JsonParseOptions` thread-local (`buffa`); `std::time::SystemTime` conversions (`buffa-types`) |
| `json` | No | Proto-canonical JSON via serde (works with `no_std` + `alloc`) |
| `arbitrary` | No | `arbitrary::Arbitrary` derive on generated types, for fuzzing |
| `text` (`buffa` only) | No | Text format (`textproto`) encode/decode — see [Text format](#text-format-textproto) |
| `reflect` (`buffa-types` only) | No | `ReflectMessage` impls for the well-known types, so messages that embed WKTs reflect end to end — see [Runtime reflection](#runtime-reflection) |

```sh
# Enable JSON support
cargo add buffa --features json
cargo add buffa-types --features json
```

## Prerequisites

### buf (recommended)

[buf](https://buf.build/docs/cli/) is the easiest way to compile `.proto` files with buffa. It has a built-in protobuf compiler — no separate `protoc` required — and it can run `protoc-gen-buffa` as a [remote plugin](https://buf.build/docs/bsr/remote-plugins/overview/) on the [Buf Schema Registry](https://buf.build/anthropics/buffa): `buf generate` sends your compiled proto descriptors to the BSR, which executes the plugin in a sandbox and returns the generated Rust source. So the only thing you need to install is buf itself.

```sh
# Install buf — see https://buf.build/docs/installation for other methods
brew install bufbuild/buf/buf   # macOS
npm install -g @bufbuild/buf    # any platform with Node.js
```

buf handles proto dependency management, linting, and breaking change detection out of the box. It also supports all protobuf editions without version constraints.

### protoc (alternative)

If you prefer protoc (or are using `buffa-build` without `.use_buf()`), install it via your package manager:

```sh
brew install protobuf          # macOS (v33+)
apt install protobuf-compiler  # Debian/Ubuntu (v21.12)
nix-env -i protobuf            # Nix (v29+)
```

Or set the `PROTOC` environment variable to point to a specific binary.

**Minimum version: v21.12.** The minimum varies by feature:

| Feature | Minimum protoc |
|---|---|
| Proto2 + proto3 | v21.12 |
| Editions 2023 | v27.0 |
| Editions 2024 | v32.0 |

Note that the protoc version shipped by Debian and Ubuntu (`apt install protobuf-compiler`) is v21.12, which does not support editions. If you need editions, install a newer protoc from [GitHub releases](https://github.com/protocolbuffers/protobuf/releases) or use buf instead.

## Build setup

There are two ways to generate Rust code from `.proto` files:

1. **`buf generate`** (recommended) — uses the buf CLI with the published [`buf.build/anthropics/buffa`](https://buf.build/anthropics/buffa) remote plugin (or a locally-installed `protoc-gen-buffa`). No `protoc` required, no `build.rs` needed.
2. **`buffa-build`** — a `build.rs` helper that invokes `protoc` (or `buf`) at compile time, similar to `prost-build` or `tonic-build`.

### Using `buf generate` (recommended)

See the [Using buf](#using-buf) section below for the full set of configurations. Quick start with the published remote plugin — no local plugin install required:

```yaml
# buf.gen.yaml
version: v2
plugins:
  - remote: buf.build/anthropics/buffa
    out: src/gen
    opt:
      - file_per_package=true
      - json=true
```

```sh
buf generate
```

```rust,ignore
// src/gen/mod.rs (hand-written — one nested `pub mod` per proto package)
pub mod example {
    pub mod v1 {
        include!("example.v1.rs");
    }
}

// src/main.rs or src/lib.rs
mod gen;
```

To have the `mod.rs` generated for you, install [`protoc-gen-buffa-packaging`](#installing-the-protoc-plugins) locally and add it as a second plugin (and drop `file_per_package=true` — the packaging plugin reads the per-proto stitcher format):

```yaml
# buf.gen.yaml
version: v2
plugins:
  - remote: buf.build/anthropics/buffa
    out: src/gen
    opt:
      - json=true
  - local: protoc-gen-buffa-packaging
    out: src/gen
    strategy: all
```

```rust,ignore
// src/main.rs or src/lib.rs
mod gen;  // generated mod.rs handles #[allow] and module hierarchy
```

See [`examples/bsr-quickstart/`](../examples/bsr-quickstart/) for a complete, runnable project using the remote plugin.

With `reflection=true` (or `reflect_mode=bridge|vtable`) over many packages, add `shared_descriptor_pool=true` to **both** plugins. The descriptor set is then embedded once in a shared `__buffa_fds` module in the generated `mod.rs`, and every package's `descriptor_pool()` / `FILE_DESCRIPTOR_SET_BYTES` delegates to it — instead of each package embedding its own copy, which dominates crate size for large trees.

```yaml
version: v2
plugins:
  - remote: buf.build/anthropics/buffa
    out: src/gen
    opt:
      - reflection=true
      - shared_descriptor_pool=true
  - local: protoc-gen-buffa-packaging
    out: src/gen
    strategy: all
    opt:
      - shared_descriptor_pool=true
```

> **`shared_descriptor_pool` spans both plugins.** Like `exclude_package`, set the same option on `protoc-gen-buffa` and `protoc-gen-buffa-packaging`, and give both plugins the same inputs: the packaging plugin builds the shared set from the files *it* receives, so a per-plugin `exclude_types:` or a narrower input set leaves the pool missing types the generated code reflects on (a runtime lookup failure). If only the codegen plugin has the option, the generated code fails to compile with an unresolved `__buffa_fds` (the per-package delegations point at a root module the packaging plugin never emitted). If only the packaging plugin has it, `mod.rs` carries an extra copy nothing references when reflection is on, and fails to compile with an unresolved `buffa_descriptor` when it is off. Feature overrides (`open_enums_in` / `override_feature_in`), feature gating (`gate_impls=true`), and `file_per_package` (the packaging-plugin-free workflow, which never emits the root module) are not supported with `shared_descriptor_pool` on the plugin path (`protoc-gen-buffa` rejects the combinations); `buffa-build` supports all three with a shared pool because one process emits the root itself.

### Using `buffa-build` in `build.rs`

This approach compiles protos at build time via `build.rs`, which is familiar if you've used `prost-build` or `tonic-build`. It requires `protoc` on PATH (or `buf` if `.use_buf()` is configured).

```rust,ignore
// build.rs
fn main() {
    buffa_build::Config::new()
        .files(&["proto/my_service.proto"])
        .includes(&["proto/"])
        .include_file("_include.rs")
        .compile()
        .unwrap();
}
```

Include the generated code in your crate:

```rust,ignore
// src/lib.rs
mod proto {
    include!(concat!(env!("OUT_DIR"), "/_include.rs"));
}
```

The `.include_file("_include.rs")` option generates a module tree file that sets up nested `pub mod` blocks matching your protobuf package hierarchy. This is the recommended approach — it handles cross-package type references automatically and avoids manual module wiring.

**Without `include_file`:** You can include each package's generated stitcher file individually via `buffa::include_proto!`, which is what `_include.rs` expands to under the hood:

```rust,ignore
// Manual approach (not recommended for multi-package projects)
pub mod my_package {
    buffa::include_proto!("my.package");  // dotted protobuf package name
}
```

The macro pulls in `OUT_DIR/<dotted.pkg>.mod.rs`, which in turn includes the per-proto content files and sets up the `__buffa::` ancillary module (see [Generated module layout](#generated-module-layout)). Do not `include!` the per-proto `.rs` files directly — they reference sibling `__buffa::oneof::` / `__buffa::view::` modules that only exist once the stitcher wires them up.

### Config options

| Method | Default | Description |
|--------|---------|-------------|
| `.files(&[...])` | — | Proto files to compile (required) |
| `.includes(&[...])` | — | Include directories for imports |
| `.out_dir(path)` | `$OUT_DIR` | Output directory for generated files |
| `.generate_views(bool)` | `true` | Generate zero-copy view types |
| `.generate_json(bool)` | `false` | Generate serde Serialize/Deserialize for proto3 JSON |
| `.generate_text(bool)` | `false` | Generate `impl buffa::text::TextFormat` for textproto encoding/decoding |
| `.text_accept_delimited_type_names(bool)` | `false` | Also parse the type name that buffa 0.9 and earlier wrote for some editions `DELIMITED` fields; the output is unchanged. See [Text format](#text-format-textproto) |
| `.deny_unknown_json_fields(bool)` | `false` | Reject unknown keys when parsing JSON instead of ignoring them; see [Unknown fields in JSON](#unknown-fields-in-json) |
| `.deny_unknown_json_fields_in(&[...])` | — | Reject unknown JSON keys for matching messages and the messages nested in them (proto-path prefixes), on top of the global setting. Rules can only enable |
| `.preserve_unknown_fields(bool)` | `true` | Preserve unknown fields for round-trip fidelity |
| `.preserve_unknown_fields_in(&[...])` | — | Re-enable unknown-field preservation for matching messages and the messages nested in them (proto-path prefixes). Pair with `.preserve_unknown_fields(false)` to keep the memory savings globally while selected types still round-trip; see [Path-scoped re-enable](#path-scoped-re-enable) |
| `.reject_wire_type_mismatch(bool)` | `false` | Return an error for a field with an unexpected wire type, rather than treat it as unknown; see [Unexpected wire types](#unexpected-wire-types) |
| `.override_feature_in(path, feature)` | — | Apply a path-scoped editions feature override to the compiled descriptors — for protos you cannot modify; see [Enums](#enumvaluet--type-safe-open-enums) for the `enum_type` override's semantics |
| `.open_enums_in(&[...])` | — | Shorthand for `override_feature_in(path, FeatureOverride::EnumType(EnumTypeOverride::Open))` per path: treat matching closed enums (or closed enum fields) as open in generated Rust (`EnumValue<E>`) |
| `.generate_with_setters(bool)` | `true` | Emit `with_<name>()` builder-style setters for explicit-presence fields |
| `.deprecated_markers(bool)` | `true` | Mark `[deprecated = true]` fields, oneof variants and enum values with `#[deprecated]`; see [`[deprecated = true]` and `#[deprecated]`](#deprecated--true-and-deprecated) |
| `.map_entries_omit_defaults(bool)` | `false` | Encode map entries as prost does: an entry's key or value at its default is left out, the entry itself is kept. Each crate's types encode as that crate was generated; the well-known types and `DynamicMessage` write both. For multi-entry maps to match prost's bytes, also use `.map_type(MapRepr::BTreeMap)` where prost used `btree_map`. See [Map entries](migration-from-prost.md#map-entries) |
| `.generate_arbitrary(bool)` | `false` | Emit `#[derive(arbitrary::Arbitrary)]` gated behind the `arbitrary` feature (for fuzzing) |
| `.skip_debug(&[...])` | — | Omit the generated `Debug` impl for matching owned messages (proto-path prefixes), with their oneof enums, and for enums named exactly, so your crate can write its own. A matched enum needs a hand-written impl to compile. See [`skip_debug` and hand-written `Debug`](#skip_debug-and-hand-written-debug) |
| `.gate_impls_on_crate_features(bool)` | `false` | Wrap json/views/text impls in `#[cfg(feature = ...)]` for library crates whose generated code is a public dependency surface |
| `.json_feature_name(name)` etc. | `"json"`, `"views"`, `"text"`, `"reflect"` | Rename the crate feature a gated impl kind is conditioned on (one setter per kind: `json_feature_name`, `views_feature_name`, `text_feature_name`, `reflect_feature_name`); inert without `gate_impls_on_crate_features`. The renamed feature must be declared in the consuming crate's `[features]` table — an undeclared name leaves the `#[cfg]` permanently false and the impls silently absent |
| `.strict_utf8_mapping(bool)` | `false` | Map `utf8_validation = NONE` string fields to `Vec<u8>` / `&[u8]` instead of `String` (see [Skipping UTF-8 validation](#skipping-utf-8-validation)) |
| `.extern_path(proto, rust)` | — | Map a proto package or a single type to an external Rust path (see below). `proto` is a dotted protobuf name with an optional leading dot; `compile()` rejects an empty or non-identifier segment |
| `.exclude_package(pkg)` | — | Drop a proto package (and its sub-packages) from code generation. Useful when directory globbing pulls in option-only packages (e.g. `buf.validate`) that you don't want Rust types for. A leading dot is accepted and stripped. Pair with `.extern_path` if kept files reference types from the excluded package; the generator emits a `cargo:warning` for each such cross-package reference. |
| `.type_name_prefix(prefix)` | `""` | Prepend a PascalCase prefix (`[A-Z][A-Za-z0-9]*`; anything else is rejected at generation time) to every generated message/enum type name (`message User` → `struct RpcUser`); modules, oneof enums, extern-mapped types, and the wire format are unaffected. A crate referencing these types via `extern_path` must spell out the prefixed name (`::crate_a::RpcUser`) |
| `.codec_strategy(strategy)` | `Unrolled` | Generate each message's binary `Message` code specialised to its fields (`CodecStrategy::Unrolled`), or from a static table and interpreters shared by every message (`CodecStrategy::Table`), which makes a large schema about 40% smaller and is slower on messages of many small fields; see [Smaller generated code](#smaller-generated-code-codec_strategy) |
| `.codec_strategy_in(strategy, &[...])` | — | Choose the strategy for matching messages and the messages nested in them (proto-path prefixes; the last matching rule wins), on top of the global setting |
| `.use_bytes_type()` | — | Use `bytes::Bytes` for all bytes fields, including `map<K, bytes>` values |
| `.use_bytes_type_in(&[...])` | — | Use `bytes::Bytes` for matching bytes fields (same `map<K, bytes>` rule) |
| `.string_type_custom(path)` | `String` | Use a custom owned string representation that implements `ProtoString`, named by Rust path (e.g. `"::my_crate::SmolStr"`), for all string fields (see [String and bytes field representations](#string-and-bytes-field-representations)) |
| `.string_type_custom_in(path, &[...])` | — | Use a custom string representation for matching string fields |
| `.bytes_type(repr)` / `.bytes_type_in(repr, &[...])` | `Vec<u8>` | Owned `bytes` representation: `BytesRepr::{Vec, Bytes, Custom(path)}` (`use_bytes_type` is the `Bytes` alias) |
| `.bytes_type_custom(path)` / `.bytes_type_custom_in(path, &[...])` | — | Use a custom `bytes` representation by Rust path |
| `.generate_reflection(bool)` | `false` | Emit reflection support (vtable mode) plus an embedded per-package descriptor pool (see [Runtime reflection](#runtime-reflection)) |
| `.reflect_mode(mode)` | `Off` | Finer-grained reflection selector: `ReflectMode::{Off, Bridge, VTable}` |
| `.shared_descriptor_pool(bool)` | `false` | Embed the reflection descriptor set once (as an `include_bytes!` sidecar) instead of per package; every package delegates to it. Requires `.include_file(...)` and reflection. With a checked-in `out_dir`, commit the emitted `*.descriptor_set.binpb` sidecar alongside the generated `.rs`. See [Runtime reflection](#runtime-reflection) |
| `.idiomatic_enum_aliases(bool)` | `true` | Emit `UpperCamelCase` associated-const aliases for enum values (see the aliases note under `EnumValue<T>`) |
| `.file_per_package(bool)` | `false` | Emit one `<dotted.package>.rs` per package instead of per-proto-file content + a stitcher |
| `.idiomatic_imports(bool)` | `false` | **Experimental.** Emit `use`-backed short type names at the package root (struct fields read `MessageField<Timestamp>` instead of fully-qualified paths). Requires `.file_per_package(true)`. Only type declarations are shortened — impl bodies and nested modules stay fully qualified — and the generated file must keep its `#[allow]` wrapper (the short names coexist with qualified impl-body paths, which `unused_qualifications` would otherwise flag) |
| `.type_attribute(path, attr)` / `.message_attribute` / `.enum_attribute` / `.oneof_attribute` | — | Attach a Rust attribute (e.g. an extra `#[derive(...)]`) to generated types matching a proto path prefix (`oneof_attribute` matches the oneof's own path, `.pkg.Msg.oneof_name`) |
| `.field_attribute(path, attr)` / `.oneof_struct_field_attribute` | — | Attach a Rust attribute to generated fields matching a proto path prefix (`field_attribute` reaches oneof variants as `.pkg.Msg.oneof_name.variant`; `oneof_struct_field_attribute` reaches the struct field holding the oneof, `.pkg.Msg.oneof_name`) |
| `.use_buf()` | — | Use `buf build` instead of `protoc` for descriptor generation |
| `.include_file(name)` | — | Generate a module tree file for `include!` (recommended) |
| `.descriptor_set(path)` | — | Use a pre-compiled `FileDescriptorSet` file. If the build script writes it into `OUT_DIR`, the file is not watched, and the script must print `cargo:rerun-if-changed` lines for the files it was built from |
| `.descriptor_set_bytes(bytes)` | — | Use a serialized `FileDescriptorSet` held in memory, for example from an in-process compiler. The build script must print `cargo:rerun-if-changed` lines for the files the bytes were built from |

### Well-known types

Well-known types (`google.protobuf.Timestamp`, `Duration`, `Any`, etc.) are automatically mapped to `buffa-types` — no configuration needed. Any proto that imports `google/protobuf/timestamp.proto` (or other WKTs) will reference `::buffa_types::google::protobuf::Timestamp` in the generated code.

This requires `buffa-types` as a dependency:

```sh
cargo add buffa-types
```

`buffa-types` is a pure source crate — it does **not** run `protoc` or any code generation at build time. If your protos use WKTs but you generate your own Rust code ahead-of-time (via `buf generate` or a `protoc` script), then `buffa` + `buffa-types` is your entire runtime dependency surface.

If you omit this dependency, your proto files don't use any WKTs, or you provide custom implementations via `extern_path` (see below), then `buffa-types` is not required.

**Overriding WKT implementations:** To use your own types instead of `buffa-types`, set an explicit `extern_path` for `.google.protobuf`:

```rust,ignore
buffa_build::Config::new()
    .extern_path(".google.protobuf", "::my_custom_wkts")
    // ...
```

This disables the automatic mapping and routes all `google.protobuf.*` references to your crate. Your types must implement `buffa::Message` with the same wire format as the standard WKT definitions.

### Descriptor types

`google/protobuf/descriptor.proto` and `google/protobuf/compiler/plugin.proto` types (`FieldDescriptorProto`, `FileOptions`, `Edition`, `CodeGeneratorRequest`, etc.) live in `buffa-descriptor`, not `buffa-types` — the latter ships the official well-known types (JSON-mappable WKTs plus `Api`/`Type`/`SourceContext`). Protos that reference a `descriptor.proto` type as a field type — most commonly via [protovalidate](https://buf.build/bufbuild/protovalidate)'s `buf/validate/validate.proto`, which uses `google.protobuf.FieldDescriptorProto.Type` — are automatically routed to `buffa-descriptor`, the same way WKTs are routed to `buffa-types`. Add it as a dependency:

```sh
cargo add buffa-descriptor
```

If your protos import `descriptor.proto` only to declare custom options (`extend google.protobuf.MessageOptions { ... }`) and never reference a descriptor type as a *field type*, no `buffa-descriptor` dependency is required — extension declarations don't generate field-type references.

`buffa-descriptor` ships its view, JSON, text, and arbitrary impls behind crate features (`views`, `json`, `text`, `arbitrary`), all off by default; a separate `reflect` feature provides the runtime reflection API (`DescriptorPool`, `DynamicMessage` — see [Runtime reflection](#runtime-reflection)). The codegen toolchain depends on it with `default-features = false`, so building `buffa-codegen` / `buffa-build` / `protoc-gen-buffa` doesn't pull in `serde` or `serde_json`. **If your protos reference a descriptor message type as a field type and you generate with `views=true`, `json=true`, or `text=true`, enable the matching `buffa-descriptor` features**:

```sh
# Codegen with .generate_views(true).generate_json(true)
cargo add buffa-descriptor --features views,json
```

Descriptor **enum** types referenced as field types (the most common case — e.g. `google.protobuf.FieldDescriptorProto.Type` in protovalidate) work with the default feature set. The features are only needed for descriptor **message** types referenced as fields (e.g. `FileDescriptorSet`, `FileDescriptorProto`). If you hit a missing-impl error like `the trait bound FileDescriptorSet: serde::Deserialize is not satisfied`, add `buffa-descriptor` with the right features.

A user-provided `.google.protobuf` extern_path covers descriptor types too — the auto-routing yields to it, preserving the behaviour from before `buffa-descriptor` routing existed.

### External type paths

When multiple crates compile protos that reference each other, use `extern_path` to tell buffa that types under a proto package already exist in another Rust crate:

```rust,ignore
// build.rs — service crate that imports from a shared common-protos crate
buffa_build::Config::new()
    .extern_path(".my.common", "::common_protos")
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .compile()
    .unwrap();
```

With this configuration, any reference to a type like `my.common.SharedMessage` in `my_service.proto` will generate `::common_protos::SharedMessage` instead of a locally-generated struct.

The proto path must start with `.` (fully qualified), though the leading dot is optional and will be added automatically.

**Per-type mappings:** an entry may also name a single type instead of a package — the prost/tonic idiom for overriding individual types while the rest of the package generates (or routes) as usual:

```rust,ignore
buffa_build::Config::new()
    // Whole-package mapping.
    .extern_path(".my.common", "::common_protos")
    // Per-type mapping: just this type; other my.common types still come from common_protos.
    .extern_path(".my.common.SharedMessage", "::shared_types::SharedMessage")
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .compile()
    .unwrap();
```

When several entries could match a reference, the most specific one wins: an exact type FQN beats a covering package prefix, and a longer package prefix beats a shorter one. Nested types inherit an enclosing message's per-type override — `my.common.SharedMessage.Inner` resolves to `::shared_types::shared_message::Inner`, i.e. the override's parent module plus buffa's nested-types module for a type of the mapped name (`shared_message`, or `item_` for an entry that ends in `::item`). That layout matches another buffa-generated crate, unless that crate renamed the module because of a sub-package or a second type of its name. In that case, or if the target crate lays out nested types differently, add explicit per-type entries for the nested types as well.

**Nested-module deconfliction across crates:** if the owning crate renamed a message's nested-types module to avoid colliding with a sibling sub-package (e.g. `Money`'s nested types live in `money_` because sub-package `pb.lyft.money` also exists), the consumer must compute the same name. That requires the consumer's descriptor set to *contain* the colliding sub-package file — importing any type from it (even unused) is sufficient. If the consumer never imports from the sub-package, the generated reference uses the un-deconflicted module name and fails to compile against the owning crate. The same applies when a type in another file of the package has the module's name (`message Mode` in `a.proto`, `enum mode` in `b.proto`): the consumer's descriptor set must contain `b.proto`.

**View types:** When view generation is enabled (the default), the codegen also expects a `FooView<'a>` type at `<extern_crate>::__buffa::view::FooView` for each extern-mapped message `Foo`. If you're using extern_path to reference types from another buffa-generated crate, the views are already there. If you're mapping to [custom type implementations](#custom-type-implementations), see that section for how to provide the view type. This applies to per-type mappings too: a message referenced by generated views must map to a buffa-generated crate, or view generation must be disabled (`.generate_views(false)`).

### String and bytes field representations

> **Runnable example:** [`examples/custom-types/`](../examples/custom-types/) —
> a standalone crate that wires every owned-type knob (`string_type_custom`,
> `bytes_type_custom`, `repeated_type_custom`, `map_type_custom`,
> `box_type_custom`) to a crate-local newtype and round-trips the result
> through binary and JSON. The newtypes there are the copy-paste template —
> and its `FlexStr` shows the low-boilerplate alternative, deriving the
> buffa-facing impls via the `buffa-remote-derive` crate.

By default every proto `string` field is generated as `String` and every `bytes` field as `Vec<u8>`. For schemas dominated by many short strings — log labels, identifiers, header-like maps — a small-string type can avoid most of those heap allocations. The `string_type` / `bytes_type` options select an alternative owned representation, with the same path-prefix rules as `use_bytes_type_in` (rules accumulate, last match wins):

```rust,ignore
buffa_build::Config::new()
    // Broad default first: every string field becomes your ProtoString newtype…
    .string_type_custom("::my_crate::SmolStr")
    // …then narrower overrides for specific fields.
    .string_type_custom_in("::my_crate::CompactStr", &[".my.pkg.LogRecord.message"])
    // bytes fields: the built-in zero-copy Bytes, or your own ProtoBytes newtype.
    .bytes_type_custom("::my_crate::SmallBytes")
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .compile()
    .unwrap();
```

A representation is **any type that implements `buffa::ProtoString` / `buffa::ProtoBytes`**. Each trait requires a `from_wire(WirePayload<'_>) -> Result<Self, DecodeError>` decode constructor, plus the supertraits `Clone + PartialEq + Default + Debug + Send + Sync`, `Deref` to `str` / `[u8]`, `AsRef`, and `From<String>` / `From<Vec<u8>>`. `from_wire` lets the type decide validation and borrow-vs-own — an inline string type stores a short value with no heap allocation. buffa ships the built-in impls for `String`, `Vec<u8>`, and `bytes::Bytes`; for `bytes`, `bytes_type(BytesRepr::Bytes)` (and the `use_bytes_type` / `use_bytes_type_in` aliases) selects `bytes::Bytes`, which decodes zero-copy from a `Bytes`-backed buffer.

A custom bytes type that wraps `bytes::Bytes` can decode without a copy: set `ProtoBytes::PREFERS_OWNED_PAYLOAD` to `true`, and build the value from `WirePayload::into_bytes()` in `from_wire`. When the input is a `bytes::Bytes`, each value then shares the input's allocation and keeps it allocated; from a `&[u8]` input each value is still a copy. The const's documentation has a complete example. The remote derive leaves the const at `false`, so such a type replaces the derive with hand-written impls.

A custom `ProtoBytes` type backed by a `Vec<u8>` can also reuse storage. When a field spans input chunks, the decoder can hand `from_wire` an owned payload. For a tuple struct wrapping the vector, leave `PREFERS_OWNED_PAYLOAD` at its default and implement the method like this:

```rust
fn from_wire(payload: buffa::WirePayload<'_>) -> Result<Self, buffa::DecodeError> {
    Ok(Self(if payload.is_owned() {
        payload.into_bytes().into()
    } else {
        payload.as_slice().to_vec()
    }))
}
```

Converting owned `Bytes` to a vector can reuse a unique allocation. Shared storage may require a copy. For borrowed input, copying directly into the vector avoids an intermediate buffer. If your type wipes its vector on drop, that wipe covers only the storage it owns. The caller remains responsible for the original input.

**A foreign type cannot implement these traits directly** (orphan rule), so wrap it in a small local newtype. The `buffa-remote-derive` crate generates the newtype's buffa-facing surface (the trait impl plus `Deref`/`AsRef`/`From`) from a single `#[buffa(remote = ...)]` annotation; the hand-written form below is what that derive replaces. The `buffa-smolstr` crate is the ready-made newtype for `smol_str::SmolStr`:

```rust,ignore
use buffa::{DecodeError, ProtoString, WirePayload};

#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct CompactStr(pub compact_str::CompactString);
// … Deref<str>, AsRef<str>, From<String> forwards …
impl ProtoString for CompactStr {
    fn copy_from_str(value: &str) -> Self {
        CompactStr(value.into()) // Inline short strings without a temporary String.
    }

    fn from_wire(p: WirePayload<'_>) -> Result<Self, DecodeError> {
        let s = core::str::from_utf8(p.as_slice()).map_err(|_| DecodeError::InvalidUtf8)?;
        Ok(CompactStr(s.into()))
    }
}
```

`ProtoString::copy_from_str` copies borrowed JSON text in non-optional singular fields and the string view fields of custom representations into owned storage. Its default goes through `String` and `From<String>`; override it as above to avoid a temporary allocation for inline/shared strings. The trait does not require `From<&str>`, so a string library can keep that conversion's borrowing semantics. The remote derive still requires `From<&str>` for every input lifetime and forwards `copy_from_str` through it; types with a borrowing conversion should implement `ProtoString` by hand.

When migrating generic code that relied on `S: ProtoString` to imply `From<&str>`, use `S::copy_from_str(value)` or add an explicit conversion bound. Regenerate custom-string views before using a representation without the old bound. Hand-written users of `json_helpers::proto_string::deserialize` now need `ProtoString`, not just the two `From` conversions; implement the trait or provide a separate deserializer.

If you see a `ProtoString` / `ProtoBytes` bound error pointing at *generated* code, your newtype may be missing the trait implementation or a supertrait — check `from_wire` and the full bound list (`Clone + PartialEq + Default + Debug + Send + Sync`, `Deref`, `AsRef`, and `From<String>` / `From<Vec<u8>>`). If instead you see an *orphan-rule* error (`E0117` / `E0210`) in generated code mentioning `ReflectElement` or `ReflectMapKey`, you used a **foreign** custom type as a `repeated` element or `map` key/value under vtable reflection; one mentioning `ProtoElemJson` means a foreign custom `bytes` type in one of those positions under JSON. Wrap it in a crate-local newtype (see the `map`/`repeated` key points below).

Key points:

- **Point `string_type_custom` at your newtype, not the foreign type.** `string_type_custom("::smol_str::SmolStr")` no longer compiles — use `::buffa_smolstr::SmolStr` or your own newtype path. Add the newtype's crate (e.g. `buffa-smolstr`) to your `Cargo.toml`.
- **A rule is a fully-qualified proto path.** `.my.pkg.Msg.field`, `.my.pkg.Msg`, `.my.pkg`, or `.` for every field; the leading dot is optional. A rule that matches no field of a generated message produces a `cargo:warning`, so a typo or a prost-style bare name (`"field"`) does not pass silently. `map_type_in` and `repeated_type_in` take the same paths and warn the same way.
- **Only the owned struct field type changes.** The wire format is identical regardless of representation, and view types still borrow `&str` / `&[u8]`.
- **The rule also covers `map` `string` slots.** A `string_type` rule on a `map<string, V>` / `map<K, string>` field applies to the key and/or value — one rule on the field path covers both slots of a `map<string, string>`. The `map` container itself stays the configured type (the `map_type` knob); only the `string` element type changes. (`bytes` is value-only here, since proto forbids `bytes` map keys.) Because the rule is keyed on the field path, a `map<string, string>` is all-or-nothing: you cannot give the key a custom type and leave the value `String` (or vice versa) on the same field. Asymmetric cases where only one slot is `string` (`map<string, int64>`, `map<int32, string>`) are unaffected.
- **A custom string needs no `Arbitrary` impl.** Under `generate_arbitrary`, codegen attaches a generic builder to a custom string field (singular, optional, repeated or oneof) and to a `map` field with a custom string key or value. The builder makes a `String` and converts it through `From<String>`.
- **JSON of a custom string with explicit presence (proto3 or proto2 `optional`, and the edition 2023 default), in a `repeated` field, in a oneof, or in a `map`,** serializes through the element's native `serde`, so such a newtype must implement `Serialize` / `Deserialize` (`buffa-smolstr`'s `serde` feature does this, and a `buffa-remote-derive` newtype gets them from `#[buffa(remote = ..., serde)]`). A singular string field with implicit presence, or a proto2 `required` one, uses buffa's `proto_string` with-module and needs no `serde` impl.
- **A custom string used as a `map` key needs `Hash + Eq`** (for the default / `HashMap` container) or `Ord` (for `map_type(BTreeMap)`). The bound is enforced at the generated map field type, so a missing impl is a clear compile error at that field.
- **A custom type used as a `repeated` element, or as a `map` key/value, must be crate-local under vtable reflection, and under JSON when it is a `bytes` type.** Codegen emits per-element `ReflectElement` (vtable reflection), `ReflectMapKey` (vtable, for a custom `string` map key), and base64 `ProtoElemJson` (JSON, bytes only) impls for it, which the orphan rule forbids for a foreign type; a local newtype satisfies this. A build with neither emits none of these impls. Singular / optional / oneof uses have no such restriction.

`string_type` / `bytes_type` are `buffa-build` / `buffa-codegen` options only — there is no `protoc-gen-buffa` plugin equivalent yet.

### Multi-package projects

When your proto files span multiple packages that reference each other, buffa uses `super::`-based relative paths so cross-package types resolve automatically. This works when the module tree matches the protobuf package hierarchy — which `include_file` (for `buffa-build`) and `protoc-gen-buffa-packaging` (for the protoc plugin path) ensure.

**Example:** Two packages that reference each other:

```protobuf
// context/v1/context.proto
package myapp.context.v1;
message RequestContext { string request_id = 1; }

// api/v1/service.proto
package myapp.api.v1;
import "context/v1/context.proto";
message Request {
  myapp.context.v1.RequestContext context = 1;
}
```

With `include_file` or `protoc-gen-buffa-packaging`, the generated module tree is:

```text
pub mod myapp {
    pub mod context {
        pub mod v1 {
            // RequestContext defined here
        }
    }
    pub mod api {
        pub mod v1 {
            // Request defined here, references
            // super::super::context::v1::RequestContext
        }
    }
}
```

The `Request` struct's `context` field references `super::super::context::v1::RequestContext` — navigating up from `api::v1` to the `myapp` module root, then down into `context::v1`. This works regardless of where the module tree is placed in your crate.

**`extern_path` is only needed for types in a different crate** (other than well-known types, which are handled automatically). You do **not** need `extern_path` for sibling packages compiled together or for WKTs.

#### Quirks and gotchas

**Module tree depth matches package depth.** The generated module tree has one `pub mod` level per package segment. A package like `com.example.myapp.api.v1` produces five levels of nesting. Your `use` statements must traverse the full hierarchy:

```rust,ignore
// This works:
use proto::com::example::myapp::api::v1::MyMessage;

// This does NOT work (skipping levels):
use proto::api::v1::MyMessage;  // error: can't find `api` in `proto`
```

**The module tree must be at a consistent position.** All generated code assumes the module tree root is at the same level. If you include the module tree inside `mod proto { ... }`, all types are under `proto::`. If you include it at the crate root, types are at the crate root. Pick one and be consistent.

**Rust keywords in package names** are escaped automatically. A proto package `google.type` becomes `pub mod r#type { ... }` in the module tree. References to types in this package use `r#type` in paths:

```rust,ignore
use proto::google::r#type::LatLng;
```

This is the standard Rust mechanism for using keywords as identifiers. It applies to all Rust keywords (`type`, `match`, `async`, `mod`, etc.).

**Rust keywords in field names** are also escaped. Most keywords use raw identifiers (`r#type`, `r#match`), but `self`, `super`, `Self`, and `crate` cannot be raw identifiers and are suffixed with `_` instead (`self_`, `super_`). This matches prost's convention.

**A keyword member next to a member that has the escaped name** takes a second underscore. Next to a member named `self_`, the member named `self` is generated as `self__`, and as `self___` when that name is taken too. The member whose proto name is `self_` keeps its name. The view field, the `FooOwnedView` accessor and the setter (where the field has one) use the same name: `view.self__`, `with_self__`. Wire, JSON and text-format names do not change.

The two members are a field and a oneof in either order, in any syntax, or two fields. protoc accepts the two fields `self` and `self_` only in proto2, or with `features.json_format = LEGACY_BEST_EFFORT` in an editions file. With `idiomatic_field_names`, a proto3 field `Self` next to `self_` is such a pair too. Two oneofs named `self` and `self_` are rejected instead; see [Naming](#naming) under oneofs.

Each affected message produces a build warning (`CodeGenWarning::KeywordEscapedNamesAdjusted`). A field is matched by its name and number, and a oneof by its name, across the files that the run generates. Another generated message that declares the same member gets the same Rust name and the warning. So two edits to a schema change existing Rust names. Adding a member named `self_` to a message that has `self` gives the name `self_` to the new member. Adding such a pair to one message renames the matching member of the others.

**Message and enum names** keep the spelling of the `.proto` file, unless the name is a Rust keyword or one of ten primitive type names. A strict or reserved keyword of any edition through 2024 (`type`, `match`, `Self`, `gen`, `final`), and the primitive type names that generated code uses (`bool`, `str`, `u8`, `usize`, `i32`, `i64`, `u32`, `u64`, `f32` and `f64`), get a trailing underscore: `message type` generates `pub struct type_`, and `message bool` generates `pub struct bool_`. Unlike a field name, a type name never becomes a raw identifier (`r#type`): a derive macro that builds an identifier from the type name, as `#[derive(Arbitrary)]` does, panics on one. With `type_name_prefix` set, the prefix is added first and the rule applies to the prefixed name, so prefix `Rpc` and `message bool` generate `pub struct Rpcbool`. View types append to the escaped name: `bool_View`, `type_View`. The module that holds a message's nested types is named from the proto name, not from the escaped type name, by the rule below: a message nested in `bool` is `bool::Inner`, and one nested in `type` is `r#type::Inner`. The proto name is unchanged in JSON, the text format, type URLs and reflection.

Two sibling types that end up with one Rust name, such as `bool` and `bool_`, are rejected with `CodeGenError::TypeNameConflict`.

**The module that holds a message's nested types** is named after the message in snake_case: the types nested in `SearchRequest` are in `search_request`. The module gets a trailing underscore when that name is not available in its scope:

- A generated type has the name. `message item` generates `pub struct item`, so its nested types are in `item_`. An enum counts: beside `enum mode`, the types nested in `message Mode` are in `mode_`.
- A sub-package has the name. Beside `package foo.oof`, the types nested in `foo.Oof` are in `oof_`.
- The name is `self`, `super` or `crate`. The types nested in `message Crate` are in `crate_`.
- The name is `arbitrary`. The types nested in `message Arbitrary` are in `arbitrary_`, whether or not `generate_arbitrary` is on. The code that `#[derive(Arbitrary)]` expands to starts its paths with `arbitrary::`, and beside a module named `arbitrary` those paths resolve to the module and not to the crate.
- The name is `oneof` and the message is declared at package level. The types nested in `message Oneof` are in `oneof_`, because `__buffa::view::oneof` holds the oneof enums of views.

If the name with one underscore is also taken, another is added: `message crate` generates `pub struct crate_`, so its nested types are in `crate__`. The trees under `__buffa` use the same module name, so the view of `item.Inner` is `__buffa::view::item_::InnerView`. With `type_name_prefix` set, the first case compares against the prefixed type names, so prefix `Pb` and `message item` generate `pub struct Pbitem` beside `pub mod item`.

Adding a type to a scope can therefore move a module: adding `enum mode` beside `message Mode` moves `mode::Detail` to `mode_::Detail`. Two sibling messages in one file whose names give the same module name, such as `Item` and `item`, are rejected with `CodeGenError::ModuleNameConflict`.

**Generated files are named by proto file path, not package.** The file `proto/api/v1/service.proto` produces `api.v1.service.rs` regardless of the `package` declaration. The module tree generator uses the package from the file descriptor (not the file name) to build the `pub mod` nesting. This means the file name and module path may not correspond — the file `api.v1.service.rs` might be included inside `pub mod myapp { pub mod api { pub mod v1 { ... } } }` if the package is `myapp.api.v1`.

**Recursive message types** work automatically: singular message fields use `MessageField<T>` (which is `Option<Box<T>>` internally), and message-typed oneof variants are boxed by default. Both direct recursion (`message T { oneof k { T self = 1; } }`) and mutual recursion (`A ↔ B`) compile without workarounds.

### Installing the protoc plugins

There are two binaries: `protoc-gen-buffa` (the codegen plugin) and `protoc-gen-buffa-packaging` (the module-tree assembler). Both are released together.

You only need a local install if you use `local:` plugin references. The codegen plugin is published to the Buf Schema Registry as [`buf.build/anthropics/buffa`](https://buf.build/anthropics/buffa) and can be referenced with `remote:` instead — see [Using buf](#using-buf). The packaging plugin is local-only; if you don't want to install it, use the [`file_per_package=true`](#remote-plugin-only-no-local-install) opt and write the `pub mod` tree yourself.

**With Homebrew:**

```sh
brew install buffa
```

The [formula](https://formulae.brew.sh/formula/buffa) builds both plugins from the latest crates.io release and declares `protobuf` as a dependency, so `protoc` comes along with it. Homebrew always tracks the latest release; if you need the plugin version to match an older `buffa = "x.y"` in your `Cargo.toml`, use `cargo install` with an explicit `--version` instead:

```sh
cargo install --locked --version <version> protoc-gen-buffa protoc-gen-buffa-packaging
```

**From source (requires Rust toolchain):**

From crates.io (recommended):

```sh
cargo install --locked protoc-gen-buffa protoc-gen-buffa-packaging
```

`cargo install` builds with its own default release profile, so the workspace's `lto = true` / `codegen-units = 1` settings (used for the prebuilt release binaries below) are not applied. For the smallest binary, set them via the environment:

```sh
CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
    cargo install --locked protoc-gen-buffa protoc-gen-buffa-packaging
```

Or from a git ref, for unreleased changes:

```sh
cargo install --locked --git https://github.com/anthropics/buffa protoc-gen-buffa protoc-gen-buffa-packaging
```

**From GitHub releases:**

Download the binaries for your platform from the [releases page](https://github.com/anthropics/buffa/releases) using the `gh` CLI:

```sh
# Download binaries + cosign signatures + certificates (both plugins match)
gh release download v0.7.0 --repo anthropics/buffa \
    --pattern 'protoc-gen-buffa*-linux-x86_64*'

# The workflow and tag that must have built the binaries.
# If the release was rebuilt by hand, this ends in @refs/heads/main.
identity=https://github.com/anthropics/buffa/.github/workflows/release.yml@refs/tags/v0.7.0

# Verify with GitHub attestations (requires gh CLI ≥ 2.49)
gh attestation verify protoc-gen-buffa-v0.7.0-linux-x86_64 \
    --repo anthropics/buffa --cert-identity "${identity:?}"
gh attestation verify protoc-gen-buffa-packaging-v0.7.0-linux-x86_64 \
    --repo anthropics/buffa --cert-identity "${identity:?}"

# Or with cosign (standalone, no gh required) — shown for one binary.
# If the release was rebuilt by hand, the identity ends in @refs/heads/main.
cosign verify-blob \
    --signature protoc-gen-buffa-v0.7.0-linux-x86_64.sig \
    --certificate protoc-gen-buffa-v0.7.0-linux-x86_64.pem \
    --certificate-identity "${identity:?}" \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    protoc-gen-buffa-v0.7.0-linux-x86_64

# Install both
chmod +x protoc-gen-buffa-v0.7.0-linux-x86_64 protoc-gen-buffa-packaging-v0.7.0-linux-x86_64
mv protoc-gen-buffa-v0.7.0-linux-x86_64 ~/.local/bin/protoc-gen-buffa
mv protoc-gen-buffa-packaging-v0.7.0-linux-x86_64 ~/.local/bin/protoc-gen-buffa-packaging
```

Available platforms: `linux-x86_64`, `linux-aarch64`, `darwin-x86_64`, `darwin-aarch64`, `windows-x86_64` (`.exe`). All releases include SHA-256 checksums, Sigstore cosign signatures, and signed SLSA build provenance for supply chain verification.

### Using buf

[buf](https://buf.build/docs/cli/) is the recommended way to invoke the plugins. It has a built-in protobuf compiler and handles dependency management, so no separate `protoc` install is needed.

There are two parts to a buffa code generation pass:

1. **`protoc-gen-buffa`** emits the message types — one `.rs` per proto file (default), or one `<dotted.package>.rs` per package with `file_per_package=true`. It is published to the Buf Schema Registry as [`buf.build/anthropics/buffa`](https://buf.build/anthropics/buffa), so it can run as a `remote:` plugin with no local install: `buf generate` sends your compiled proto descriptors to the BSR, which executes the plugin remotely and returns the generated source.
2. **`protoc-gen-buffa-packaging`** is a small, optional second plugin that reads the full proto file set and emits a `mod.rs` with nested `pub mod` blocks that `include!` each generated file at the right package nesting. It is local-only ([install instructions](#installing-the-protoc-plugins)) — if you'd rather not install anything, use `file_per_package=true` and write the `pub mod` tree yourself.

#### Remote plugin only (no local install)

```yaml
# buf.gen.yaml
version: v2
plugins:
  - remote: buf.build/anthropics/buffa
    out: src/gen
    opt:
      - file_per_package=true
      - json=true
```

`buf generate` produces one `<dotted.package>.rs` per proto package — e.g. `src/gen/example.v1.rs`. Wire them in with a small hand-written `mod.rs` whose nesting mirrors the proto package path:

```rust,ignore
// src/gen/mod.rs
pub mod example {
    pub mod v1 {
        include!("example.v1.rs");
    }
}

// src/main.rs or src/lib.rs
mod gen;
```

Pin the plugin version for reproducible builds: `remote: buf.build/anthropics/buffa:vX.Y.Z`, matching the `buffa` runtime crate version in your `Cargo.toml` — generated code from a newer plugin may reference items that don't exist in an older runtime.

The complete, runnable [`examples/bsr-quickstart/`](../examples/bsr-quickstart/) project uses this layout.

#### Remote plugin + local packaging plugin

If you'd rather have the `mod.rs` generated for you, install [`protoc-gen-buffa-packaging`](#installing-the-protoc-plugins) and add it as a second plugin. Drop `file_per_package=true` — the packaging plugin reads the per-proto stitcher format (`<stem>.rs` + `<dotted.pkg>.mod.rs`):

```yaml
# buf.gen.yaml
version: v2
plugins:
  - remote: buf.build/anthropics/buffa
    out: src/gen
    opt:
      - json=true
  - local: protoc-gen-buffa-packaging
    out: src/gen
    strategy: all
```

```rust,ignore
// src/main.rs or src/lib.rs
mod gen;  // no #[allow] needed — the generated mod.rs handles it
```

No hand-written bridge file is needed. The generated `mod.rs` includes `#![allow(...)]` for generated-code lints and sets up the full module hierarchy. Cross-package type references use `super::` relative paths within this tree, so sibling packages resolve automatically without `extern_path`.

#### Local plugins (development)

When iterating on `.proto` files alongside an in-tree `protoc-gen-buffa` build (e.g. contributing to buffa itself, or testing a pre-release), use `local:` for both plugins:

```yaml
# buf.gen.yaml
version: v2
plugins:
  - local: protoc-gen-buffa
    out: src/gen
  - local: protoc-gen-buffa-packaging
    out: src/gen
    strategy: all
```

`protoc-gen-buffa` does not emit `mod.rs` and does not require `strategy: all` — buf can invoke it per-directory. `protoc-gen-buffa-packaging` requires `strategy: all` to see the full proto file set. Run it once per output directory; if you have multiple codegen plugins emitting to different directories, invoke it once per directory with the appropriate `out:`.

#### Plugin options

Passed via `opt:` (works for `remote:` and `local:`):

| Option | Description |
|--------|-------------|
| `views=true` | Generate zero-copy view types (default: true) |
| `json=true` | Generate serde Serialize/Deserialize for proto3 JSON |
| `text=true` | Generate `impl buffa::text::TextFormat` for textproto encoding/decoding |
| `text_accept_delimited_type_names=true` | Also parse the type name that buffa 0.9 and earlier wrote for some editions `DELIMITED` fields (default: false); without `text=true` it changes nothing and the plugin prints a warning. See [Text format](#text-format-textproto) |
| `unknown_fields=false` | Disable unknown field preservation |
| `unknown_fields_in=<path>` | Re-enable unknown-field preservation for matching messages and the messages nested in them. Repeatable; same proto-path prefix matching as `open_enums_in`; see [Path-scoped re-enable](#path-scoped-re-enable) |
| `reject_wire_type_mismatch=true` | Return an error for a field with an unexpected wire type, rather than treat it as unknown (default: false); see [Unexpected wire types](#unexpected-wire-types) |
| `deny_unknown_json_fields=true` | Reject unknown keys when parsing JSON instead of ignoring them; without `json=true` it changes nothing and the plugin prints a warning. See [Unknown fields in JSON](#unknown-fields-in-json) |
| `deny_unknown_json_fields_in=<path>` | Reject unknown JSON keys for matching messages and the messages nested in them; rules can only enable, and need `json=true` like the global option. Repeatable; same proto-path prefix matching as `unknown_fields_in`. See [Unknown fields in JSON](#unknown-fields-in-json) |
| `skip_debug=<path>` | Omit the generated `Debug` impl for matching owned messages (with their oneof enums) and for enums named exactly, so the crate can write its own. A matched enum needs a hand-written impl to compile. Repeatable; message paths use the same proto-path prefix matching as `unknown_fields_in`. See [`skip_debug` and hand-written `Debug`](#skip_debug-and-hand-written-debug) |
| `arbitrary=true` | Emit `#[derive(arbitrary::Arbitrary)]` for fuzzing |
| `gate_impls=true` | Wrap json/views/text impls in `#[cfg(feature = ...)]` for library crates whose generated code is a public dependency surface (default: emitted unconditionally) |
| `json_feature=<name>` | Rename the crate feature a gated impl kind is conditioned on (also `views_feature=`, `text_feature=`, `reflect_feature=`); inert without `gate_impls=true` |
| `with_setters=false` | Disable `with_<name>()` builder-style setters for explicit-presence fields (default: emitted) |
| `deprecated_markers=false` | Leave `#[deprecated]` off `[deprecated = true]` fields, oneof variants and enum values (default: marked) |
| `map_entries_omit_defaults=true` | Encode map entries as prost does: an entry's key or value at its default is left out, the entry itself is kept, in the messages generated with it (default: both written). Maps with several entries keep `HashMap` order, so they match prost's `btree_map` bytes only through `buffa-build`'s `map_type` — see [Map entries](migration-from-prost.md#map-entries) |
| `lazy_views=true` | Generate the lazy view family alongside the strict views (default: false) — see [Lazy views](#lazy-views--lazy_viewstrue) |
| `register_types=false` | Disable the per-package `register_types()` helper that populates a `MessageRegistry` (default: emitted) |
| `allow_message_set=true` | Permit `option message_set_wire_format = true;` instead of rejecting it (default: false) |
| `strict_utf8=true` | Map `string` fields to `Vec<u8>`/`&[u8]` (no UTF-8 validation) instead of `String`/`&str`. Alias: `strict_utf8_mapping`. |
| `type_name_prefix=<prefix>` | Prepend a PascalCase prefix (`[A-Z][A-Za-z0-9]*`; anything else is rejected at generation time) to every generated message/enum type name (`message User` → `struct RpcUser`) |
| `idiomatic_field_names=true` | Convert camelCase proto field and oneof names to snake_case Rust identifiers (`webMessageInfo` → `web_message_info`) (default: false). JSON, text-format and reflection names are unchanged. A converted field that collides with another member (proto2 only) gets an `_f<number>` suffix, with a build warning |
| `idiomatic_enum_aliases=false` | Omit the `UpperCamelCase` associated-const aliases for enum values (`Status::Active`); the `SHOUTY_SNAKE_CASE` variants are unaffected (default: emitted). See [Enums](#enumvaluet--type-safe-open-enums) |
| `override_feature_in=<path>=<feature>:<value>` | Apply a path-scoped editions feature override (currently `enum_type:OPEN`) to the compiled descriptors. Repeatable |
| `open_enums_in=<path>` | Shorthand for `override_feature_in=<path>=enum_type:OPEN`. Repeatable |
| `codec_strategy=table` | Generate each message's binary `Message` code from a static table and shared interpreters instead of code specialised to its fields, for the messages the table can handle (default `unrolled`). The plugin cannot check the compiler version: on Rust before 1.77 the generated code fails to compile. See [Smaller generated code](#smaller-generated-code-codec_strategy) |
| `codec_strategy_in=<path>=<strategy>` | Choose `table` or `unrolled` for matching messages and the messages nested in them. Repeatable; leading dot optional; the last matching rule wins |
| `unbox_oneof=true` | Store every non-recursive message/group oneof variant inline instead of `Box<T>`. Recursive variants stay boxed. |
| `unbox_oneof_in=<path>` | Store matching non-recursive message/group oneof variants inline instead of `Box<T>`. Repeatable; leading dot optional. Use `.` to match all variants. Recursive variants stay boxed for broad matches; exact recursive matches are rejected. |
| `reflection=true` | Emit reflection support (vtable mode) plus an embedded per-package descriptor pool — see [Runtime reflection](#runtime-reflection) |
| `reflect_mode=off\|bridge\|vtable` | Finer-grained reflection selector; `reflection=true` is shorthand for `vtable` |
| `shared_descriptor_pool=true` | Deduplicate the embedded descriptor set: per-package reflect modules delegate to one shared `__buffa_fds` root module. Pass a matching `shared_descriptor_pool=true` to `protoc-gen-buffa-packaging` so the root module is emitted. See [Runtime reflection](#runtime-reflection) |
| `extern_path=.pkg=::rust` | Map a proto package — or a single type, e.g. `extern_path=.pkg.Type=::rust::Type` — to an external Rust path. The proto side is a dotted protobuf name with an optional leading dot; an empty or non-identifier segment is an error |
| `exclude_package=.pkg` | Drop a proto package and its subpackages from generation (repeatable; leading dot optional). For option-only imports that `include_imports` pulls in but that are never used as field types, e.g. `buf.validate`, `gnostic`. **Pass the same `exclude_package` to `protoc-gen-buffa-packaging`** (see the note below the table) so the generated `mod.rs` omits the same packages. |
| `file_per_package=true` | Emit one `<dotted.package>.rs` per package instead of per-proto-file content + a `<dotted.pkg>.mod.rs` stitcher. Use this with the remote plugin when you don't want to install `protoc-gen-buffa-packaging` — see [Remote plugin only](#remote-plugin-only-no-local-install). Under `strategy: directory`, requires the input module to be `PACKAGE_DIRECTORY_MATCH`-clean. |
| `idiomatic_imports=true` | **Experimental.** Emit `use`-backed short type names at the package root. Requires `file_per_package=true`. Only type declarations are shortened; the generated file must keep its `#[allow]` wrapper. |

> **`exclude_package` spans both plugins.** It is accepted by both `protoc-gen-buffa` (which skips generating the package's files) and `protoc-gen-buffa-packaging` (which omits the package from the emitted `mod.rs`). Pass the identical `exclude_package` opt to both — the two share one exclusion predicate, so a mismatch leaves the `mod.rs` `include!`-ing a stitcher that was never generated (or dropping one that was). Example, excluding the option-only `buf.validate` and `gnostic` imports that `include_imports` pulls in:
>
> ```yaml
> plugins:
>   - local: protoc-gen-buffa
>     out: src/gen
>     opt:
>       - exclude_package=.buf.validate
>       - exclude_package=.gnostic
>     include_imports: true
>   - local: protoc-gen-buffa-packaging
>     out: src/gen
>     strategy: all
>     opt:
>       - exclude_package=.buf.validate
>       - exclude_package=.gnostic
> ```
>
> Excluded descriptors stay available for option resolution, but a kept message with a *field* of an excluded type generates a reference to a Rust module that was never emitted. The generator warns about each such field (on plugin stderr, or as a `cargo:warning` from `buffa-build`), naming the file, message, field, and referenced type, so the resulting compile error in generated code is traceable to its cause. If the types are genuinely needed, map them with `extern_path` instead of excluding them. On the buf path, per-plugin `exclude_types:` (a buf.gen.yaml field, not a plugin opt) is an alternative that prunes the descriptors themselves before the plugin runs — note its subpackage semantics differ: use a `pkg.**` glob to cover subpackages, where `exclude_package` covers them automatically. `exclude_package` is also available on the `buffa-build`/`build.rs` path as `Config::exclude_package("buf.validate")` — the generate set there is exactly `files()`, so this matters when a glob expands `files()` to include option-only packages.

#### Very large schemas

The plugins bound how much memory a `CodeGeneratorRequest` may decode into, at 1 GiB. That is roughly twice what the largest public schemas need — descriptor types are wide structs, so a request's element footprint runs several times its encoded size — and it exists so a truncated or corrupt request fails with an error rather than exhausting memory. Raise it with the `element_memory_limit` option, which takes a byte count or `unlimited`:

```yaml
plugins:
  - local: protoc-gen-buffa
    out: src/gen
    opt:
      - element_memory_limit=unlimited
```

The `BUFFA_ELEMENT_MEMORY_LIMIT` environment variable sets the same bound and is the way to reach the `buffa-build`/`build.rs` path, which has no parameter string. The option wins where both are set.

An option that governs how the request is decoded would normally be unreachable, since the parameter string travels inside that request. The plugins read it by scanning the wire for that one field and skipping everything else — microseconds against the tens of milliseconds a full decode costs — so options needed before the descriptors are processed are available without paying for a second decode.

Generated `descriptor_pool()` needs no configuration at any schema size: it scales its bound to the length of the descriptor bytes compiled into it.

#### BSR-generated SDKs

If your protos are published as a [BSR module](https://buf.build/docs/bsr/module/), you can skip code generation entirely and depend on the BSR's pre-built [Generated SDK](https://buf.build/docs/bsr/generated-sdks/cargo) for that module. Add the BSR Cargo registry to `.cargo/config.toml` and depend on the generated crate:

```toml
# .cargo/config.toml
[registries.buf]
index = "sparse+https://buf.build/gen/cargo/"
credential-provider = "cargo:token"
```

```toml
# Cargo.toml
[dependencies]
bufbuild_registry_<owner>_<module> = { version = "<buffa_version>-<commit>", registry = "buf" }
```

The SDK already declares `buffa`, `buffa-types`, and `serde` as dependencies. This is the lowest-friction path when you consume protos owned by another team or organisation — no local toolchain at all.

### Using protoc directly

If you prefer to use `protoc` without buf:

```sh
protoc --buffa_out=. --plugin=protoc-gen-buffa my_service.proto

# With extern_path (package-level or per-type):
protoc --buffa_out=. \
    --buffa_opt=extern_path=.my.common=::common_protos \
    --plugin=protoc-gen-buffa my_service.proto
```

See the [protoc (alternative)](#protoc-alternative) section in the Prerequisites for minimum version requirements.

### Requirements summary

**`buf generate` with the remote plugin** requires only `buf` on your PATH. No `protoc`, no local plugin install — buf sends your compiled proto descriptors to the BSR, which runs the plugin remotely and returns the generated source. Needs network access to `buf.build` at generation time. Add `protoc-gen-buffa-packaging` locally if you want a generated `mod.rs`.

**`buf generate` with local plugins** requires `buf` and `protoc-gen-buffa` (and optionally `protoc-gen-buffa-packaging`) on your PATH. No `protoc` needed.

**`buffa-build`** requires `protoc` on your PATH (or set via `PROTOC`), unless `.use_buf()` is configured (which uses `buf` instead).

**BSR-generated SDKs** require nothing locally beyond Cargo; the BSR Cargo registry must be configured in `.cargo/config.toml` (see [BSR-generated SDKs](#bsr-generated-sdks)).

## Generated code shape

For a proto message:

```protobuf
message Person {
  string name = 1;
  int32 id = 2;
  repeated string tags = 3;
  Address address = 4;
  optional string nickname = 5;
}
```

Buffa generates:

```rust,ignore
pub struct Person {
    pub name: String,
    pub id: i32,
    pub tags: Vec<String>,
    pub address: buffa::MessageField<Address>,
    pub nickname: Option<String>,
    #[doc(hidden)]
    pub __buffa_unknown_fields: buffa::UnknownFields,
}
```

Key design choices:

- **`MessageField<T>`** for sub-message fields (not `Option<Box<T>>`)
- **`EnumValue<E>`** for open enum fields (not raw `i32`)
- **`__buffa_unknown_fields`** preserves fields from newer schema versions
- **Struct evolution policy**: generated message and view structs may gain
  fields as schemas evolve or buffa adds internal bookkeeping. Construct values
  by decoding, with `Foo { x, ..Default::default() }`, or by starting from
  `Foo::default()` and assigning fields; exhaustive struct literals and
  destructuring are not covered by buffa's semver guarantees. See the
  [`Message` trait documentation](https://docs.rs/buffa/latest/buffa/trait.Message.html#struct-evolution-policy)
  for the full policy.
- **Module nesting** for nested message types (`outer::Inner`, not `OuterInner`)
- **No serialization state** — sizes live in an external [`SizeCache`](https://docs.rs/buffa/latest/buffa/struct.SizeCache.html), so the struct holds only its proto fields plus the unknown-fields plumbing, with no interior mutability

### Generated module layout

Owned message structs and their nested-type modules sit at the package level, exactly as the proto package hierarchy implies. Everything else codegen emits — view structs, owned-view wrappers, oneof enums, view-of-oneof enums, extension consts, `register_types`, and the reflection descriptor pool — lives under a single reserved sentinel module `__buffa::` so it cannot collide with proto-derived names:

| Item | Path |
|---|---|
| Owned message | `pkg::Foo` |
| Nested owned | `pkg::foo::Bar` |
| View struct | `pkg::__buffa::view::FooView<'a>` |
| Nested view | `pkg::__buffa::view::foo::BarView<'a>` |
| Owned-view wrapper | `pkg::__buffa::view::FooOwnedView` |
| Oneof enum | `pkg::__buffa::oneof::foo::Kind` |
| View-of-oneof | `pkg::__buffa::view::oneof::foo::Kind<'a>` |
| Extension const | `pkg::__buffa::ext::MY_EXT` |
| Registration fn | `pkg::__buffa::register_types` |
| Descriptor pool (with reflection enabled) | `pkg::__buffa::reflect::descriptor_pool()` (re-exported as `pkg::descriptor_pool()`) |
| Descriptor set bytes (with reflection enabled) | `pkg::__buffa::reflect::FILE_DESCRIPTOR_SET_BYTES` (re-exported as `pkg::FILE_DESCRIPTOR_SET_BYTES`) |

`__buffa` is the **only** name codegen reserves at user scope. It aligns with the `__buffa_` reserved field-name prefix (`__buffa_unknown_fields`, `__buffa_phantom`), so the rule is uniformly "anything starting `__buffa` is buffa-internal." A proto message, file-level enum, or package segment that snake-cases to `__buffa` is rejected at codegen time.

A common pattern is to alias the ancillary trees once at the top of a module that uses them heavily:

```rust,ignore
use my_crate::pkg;
use my_crate::pkg::__buffa::{oneof, view};
// then: pkg::Foo, view::FooView, oneof::foo::Kind, view::oneof::foo::Kind
```

### `MessageField<T, P>` — ergonomic optional messages

`MessageField<T, P>` stores the message inline by default (`P = Inline<T>`, laid out as `Option<T>` — no per-field heap allocation; recursive fields and explicit opt-outs use `P = Box<T>`). It implements `Deref` to a static default instance when unset, eliminating unwrap ceremony:

```rust,ignore
// Reading — no unwrap needed, derefs to default when unset
println!("{}", msg.address.street);  // "" if address is unset

// Checking presence
if msg.address.is_set() { /* address was explicitly set */ }

// Setting
msg.address = Address {
    street: "123 Main St".into(),
    ..Default::default()
}.into();

// Or initialize-and-mutate
msg.address.get_or_insert_default().street = "123 Main St".into();

// Modify multiple fields at once (initializes if unset)
msg.address.modify(|a| {
    a.street = "123 Main St".into();
    a.city = "Springfield".into();
});

// Clearing
msg.address = MessageField::none();

// Interop with Option
let opt: Option<&Address> = msg.address.as_option();
let taken: Option<Address> = msg.address.take();

// From an Option
let maybe_address = Some(Address::default());
msg.address = maybe_address.into();
```

`==` includes presence, as on `Option`: an unset `address` differs from one set to `Address::default()`, since only the set one is encoded. Write `*a.address == *b.address` to compare the values alone; message fields nested inside `Address` still compare presence. `Hash` follows `==`: it covers presence and the value, as `Option<&Address>` does.

See the [`MessageField` rustdoc](https://docs.rs/buffa/latest/buffa/struct.MessageField.html#construction-and-conversion) for the complete construction and consuming-conversion examples.

### `EnumValue<T>` — type-safe open enums

Proto3 enums are open (unknown values must be preserved). Buffa represents them as `EnumValue<E>`, which distinguishes known variants from unknown integer values:

```rust,ignore
// Generated enum
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(i32)]
pub enum Status {
    UNSPECIFIED = 0,
    ACTIVE = 1,
    INACTIVE = 2,
}

// Field type in generated struct
pub status: EnumValue<Status>,
```

```rust,ignore
// Setting
msg.status = Status::ACTIVE.into();
msg.status = 42.into();  // Unknown(42) if not a known variant

// Direct comparison (EnumValue<E> implements PartialEq<E>)
if msg.status == Status::ACTIVE { /* ... */ }

// Pattern matching
match msg.status {
    EnumValue::Known(s) => println!("known: {:?}", s),
    EnumValue::Unknown(v) => println!("unknown value: {}", v),
}

// Conversion
let i: i32 = msg.status.to_i32();
let known: Option<Status> = msg.status.as_known();
```

**Proto2 closed enums** use the bare enum type directly (`Status`, not `EnumValue<Status>`). Unknown values on the wire are routed to `unknown_fields` instead. For migration or interop cases that need direct access to unknown closed-enum values, `open_enums_in` can opt selected closed enums into the open `EnumValue<E>` representation. It is shorthand for the general `override_feature_in` mechanism — path-scoped editions feature overrides for integrators working with protos they cannot modify, applied as if the proto had been migrated to editions with that feature set at the matched paths. The supported override set is the `FeatureOverride` enum; `enum_type:OPEN` is currently the only supported override.

`open_enums_in` paths can name an enum type (`.pkg.Status`), an individual field (`.pkg.Msg.status`), a package/message prefix, or `.` for every enum. For `map<string, Status> labels`, use the outer map field path (`.pkg.Msg.labels`). For a oneof enum variant, use the direct field path (`.pkg.Msg.status`), not the oneof group path. Prefix rules match every enum in the compiled descriptor set under that path, including enums declared in imported protos you don't generate code for. A rule that matches nothing produces a generation-time warning (surfaced as `cargo:warning` by `buffa-build`), since an inert rule silently leaves the affected fields closed.

The option works by injecting `features.enum_type = OPEN` into the descriptors before generation — the same construct protoc's proto2 → editions migration emits. An enum-type rule opens the enum itself, so every field referencing it (in any package) uses `EnumValue<E>`; a field rule opens just that field via a field-level feature override. The injected features also flow into the embedded descriptor pool, and buffa resolves openness per field, so both kinds of rule are honored by runtime reflection and descriptor-driven dynamic JSON. A field rule opens that field for the dynamic codecs while leaving the enum's declared type unchanged. The wire format is unchanged, and unknown values decoded into a matching field are not additionally retained in `unknown_fields`.

Which rule type to reach for depends on whether the descriptor set leaves the process. A field-level rule is a buffa-specific override that other runtimes reading the exported set will ignore, so prefer enum-type rules when the set is consumed elsewhere (gRPC server reflection, exported `FILE_DESCRIPTOR_SET_BYTES`) — those are spec-valid editions descriptors, while field rules are faithful only to buffa consumers. One case escapes that preference: an enum that is not itself in the compiled set, reached through `extern_path`, has no descriptor to mutate, so even an enum-type rule is carried as a field-level override on each referencing field.

**Iterating over variants.** Every generated enum implements [`Enumeration::values`], a static slice of all primary variants in proto declaration order:

```rust,ignore
for variant in Status::values() {
    println!("{:?} = {}", variant, variant.to_i32());
}

assert!(Status::values().contains(&Status::ACTIVE));
assert_eq!(Status::values().len(), 3);
```

Aliases (additional names sharing an existing value, allowed by `option allow_alias = true`) are not enum variants in Rust — they're emitted as `pub const` aliases — so they don't appear in `values()`.

**Idiomatic `UpperCamelCase` aliases.** Generated enums also carry one associated `const` per value with the enum-name prefix (if present) stripped and the rest converted to `UpperCamelCase` — for the `Status` example above, `Status::ACTIVE` is also reachable as `Status::Active`, and a prefixed value like `STATUS_ACTIVE` would produce the same alias. The aliases work in expressions and in `match` patterns, and like the `allow_alias` consts they don't appear in `values()` or in `Debug` output. If two values of an enum would collide after conversion, the aliases are suppressed for that enum as a whole, with a build warning. Disable per compilation unit with `.idiomatic_enum_aliases(false)` on the `buffa_build::Config` builder, or `idiomatic_enum_aliases=false` as a `protoc-gen-buffa` plugin option. With the aliases disabled, the consts are not generated, so code that references `Status::Active` no longer compiles; `Status::ACTIVE` is unaffected.

### Oneofs

Oneofs are represented as Rust enums in the parallel `__buffa::oneof::` tree. The enum is named `{PascalCase(oneof_name)}` and lives at `__buffa::oneof::<owner_snake_path>::`, mirroring the owned message's nested-module path.

```protobuf
message Contact {
  oneof info {
    string email = 1;
    string phone = 2;
    Address address = 3;
  }
}
```

```rust,ignore
pub struct Contact {
    pub info: Option<__buffa::oneof::contact::Info>,
    // ...
}

// Under pkg::__buffa::oneof::contact
pub enum Info {
    Email(String),
    Phone(String),
    Address(Box<Address>),  // message variants are boxed
}
```

```rust,ignore
use my_crate::pkg::__buffa::oneof;

// Setting
msg.info = Some(oneof::contact::Info::Email("test@example.com".into()));

// Matching
match &msg.info {
    Some(oneof::contact::Info::Email(e)) => println!("email: {}", e),
    Some(oneof::contact::Info::Phone(p)) => println!("phone: {}", p),
    None => println!("not set"),
    _ => {}
}
```

**Message and group variants are boxed by default** (`Box<T>`) so that recursive types compile. The build API's [`unbox_oneof_in`](#unboxing-message-variants) and plugin's `unbox_oneof_in=<path>` can opt matching non-recursive variants into inline storage. `From<T>` impls are generated for each message/group variant — one targeting the oneof enum, one targeting `Option<_>` — so that both `Box::new` and `Some` disappear at the call site:

```rust,ignore
msg.info = addr.into();                                       // From<Address> for Option<Info>
msg.info = Some(oneof::contact::Info::from(addr));            // From<Address> for Info
msg.info = Some(oneof::contact::Info::Address(Box::new(addr)));  // fully explicit
```

With the default boxed layout, all three are equivalent. For an inline
variant selected by `unbox_oneof_in`, use the first two forms; the explicit
`Box::new` form is only valid when that variant remains boxed. The `From`
impls are only generated when the message type appears in **exactly one**
variant of the oneof — if two variants share a type (e.g., two `Empty`-typed
variants), `From` would be ambiguous and is skipped.

Deref coercion means pattern-matched bindings (`Some(Info::Address(a)) => a.street`) work the same as for unboxed types.

#### Unboxing message variants

The build API opts selected variants into inline storage with `Config::new().unbox_oneof_in(&[".my.pkg.Contact.info.address"])`; `Config::new().unbox_oneof()` matches every non-recursive message/group variant. The plugin has equivalent options: `unbox_oneof=true` for the blanket form, or repeat `unbox_oneof_in=<path>` in `opt:` for scoped rules. Paths may omit their leading dot and may use `.` as the blanket path; surrounding whitespace and trailing dots are normalized. Either way this affects the owned message enum only — view oneof variants remain boxed.

Recursive variants remain boxed when matched by a broad rule. Naming a recursive variant exactly is rejected because inline storage would make the oneof enum unsized. For example:

```yaml
plugins:
  - local: protoc-gen-buffa
    out: src/gen
    opt:
      - unbox_oneof_in=.my.pkg.Contact.info.address
```

See [`unbox_oneof_in=<path>` in the plugin options](#plugin-options) for the
full path-matching details.

#### Naming

The oneof enum is `{PascalCase(oneof_name)}` — no suffix. The view counterpart (when view generation is enabled) is at `__buffa::view::oneof::<owner>::{PascalCase(oneof_name)}`, also with no suffix. Because oneof enums live in a separate `__buffa::oneof::` tree from nested messages and owned structs, they cannot collide with sibling types regardless of how they're named:

```protobuf
message Contact {
  // Nested message sharing the PascalCase name with the oneof below is fine.
  message Info { ... }
  oneof info {
    string email = 1;
  }
}
```

```rust,ignore
pub mod contact {
    pub struct Info { ... }          // nested message — owned tree
}
// pkg::__buffa::oneof::contact::Info — oneof enum, separate tree
```

Adding or removing sibling types never changes the Rust name of an existing oneof enum.

Two oneofs of one message can still collide with each other: `oneof foo_bar` and `oneof foo__bar` both map to `FooBar`, and `oneof self` and `oneof self_` both map to `Self_`. Code generation rejects such a message with `CodeGenError::OneofEnumNameConflict`, which names both oneofs. Rename one of them; a oneof's name is in neither the wire format nor JSON, so the rename changes generated code only.

The members of one oneof collide the same way: `foo` and `foo_` both map to the variant `Foo`, and `self` and `self_` to `Self_`. Code generation rejects the message with `CodeGenError::OneofVariantNameConflict`, which names the oneof and both members. Rename one of the members; a member's name is its default JSON name and its text-format name, so set a `json_name` if the JSON name must stay.

### Nested types and module structure

Nested proto messages are scoped in Rust modules named after the parent:

```protobuf
message Outer {
  message Inner {
    int32 value = 1;
  }
  Inner child = 1;
}
```

```rust,ignore
pub struct Outer {
    pub child: buffa::MessageField<outer::Inner>,
    // ...
}

pub mod outer {
    pub struct Inner {
        pub value: i32,
        // ...
    }
}
```

### `debug_redact` and `Debug` output

Fields annotated with the standard `[debug_redact = true]` field option are
redacted in generated `Debug` output: the owned message, the view struct, and
oneof / view-oneof enums print the literal marker `[REDACTED]` (unquoted) in
place of the field's value. A type containing such a field implements `Debug`
via a generated impl rather than `#[derive(Debug)]`, and its Debug output
lists proto fields only. The reflective `DynamicMessage` `Debug` impl honors
the option too, so descriptor-driven decode paths redact the same fields.
This affects `Debug` formatting only — binary, JSON, and text-format
serialization are unchanged.

The `value` of a `google.protobuf.Any` is always redacted, because the packed
message may have such fields. For a schema that does not mark its secrets,
`LinkOptions::with_redacted_strings(true)` makes a pool's `DynamicMessage`s
redact all fields with `string` or `bytes` values. It applies only to a pool
that you build, not to a generated `descriptor_pool()`.

### `[deprecated = true]` and `#[deprecated]`

Fields, oneof members and enum values annotated with the standard
`[deprecated = true]` option get `#[deprecated]` on their generated declaration,
the way `prost-build` emits it: reading `method.syntax` from your code warns,
which is how a deprecated proto field stays visible after migration. Encoding,
decoding, JSON and text output are unaffected — the value still round-trips, and
a deprecated enum value stays in `Enumeration::values()`, `from_i32` and
`from_proto_name`, because the wire and JSON formats still have to accept it.

The generated items that must visit every field carry `#[allow(deprecated)]`
themselves, so one deprecated field does not flood the build with warnings from
generated code. These include the `Message` codec and `TextFormat` impls,
`Debug`, `Default` (owned and view), the `with_*` setters, the hand-written JSON
`Deserialize` impl, the reflection vtable and a table message's static. On the
views they include the decode, encode, `to_owned`, `Debug`, JSON and reflection
impls. On the enum side they include `Enumeration`, `Default`, the `allow_alias`
consts and the idiomatic consts. For a oneof enum with a deprecated variant, the
generated module that holds the enum carries the guard, which covers the impls
and derives in it. A message whose field declares `[default = DEPRECATED_VALUE]`
needs the same guard even though no field of its own is deprecated, and so does
an extension's default getter.

`derive(Arbitrary)` takes no such guard on an enum, so under `generate_arbitrary`
an enum with a deprecated variant gets a generated `Arbitrary` impl in place of
the derive. The impl maps input to variants as the derive does, so marking a
value deprecated does not change what a fuzz input builds. A oneof enum keeps the
derive, inside its guarded module.

Writes are covered too: the `with_legacy_name(…)` setter for a deprecated field
is itself `#[deprecated]`, so the builder API is not a quieter way to set it.

Views are also covered. The field on `FooView` and on `FooLazyView` carries
`#[deprecated]`, and so do its accessor on `FooOwnedView` and a `required`
field's `has_*` method. So reading a deprecated field after `decode_view` warns,
as reading the owned field does. A deprecated oneof member marks its variant on
the owned oneof enum, on the view's and, where the lazy view has an enum of its
own (`KindLazyView`), on that one.

One way to write a deprecated oneof variant stays quiet. Where a message or group
member has generated `From` impls, on the oneof enum or on its `Option`, they
build the variant without your code naming it, so `kind: msg.into()` does not
warn.

The setter and the view markers are there whether the field's deprecation comes
from the option or from your own `field_attribute`.

Aliases inherit the marker. An `allow_alias` value names the same variant as its
primary, so `demo::Size::TINY` is deprecated whenever `demo::Size::SMALL` is. Its
idiomatic `CamelCase` const (`Size::Tiny`) is deprecated with it when
`idiomatic_enum_aliases` is on. An alias is not a quiet way to reach a deprecated
value. The direction is per value: an alias marked `[deprecated = true]` whose
primary is live marks only the alias and the alias's own idiomatic const.

A build that denies warnings fails each time a `.proto` file deprecates a field,
oneof member or enum value that is still in use. Pass `.deprecated_markers(false)`
(`deprecated_markers=false` for the plugin) to leave the option's markers off.

Two things are not marked:

- **The struct field holding a oneof is not marked** when a member is
  deprecated. A `#[deprecated]` that you attach to it with
  `oneof_struct_field_attribute` goes on the owned struct's field only (the
  view's field stays unmarked), and the generated impls that visit the field are
  guarded.
- **Whole-message and whole-enum deprecation is not emitted**, matching prost.

A derive that you attach with `enum_attribute` or `type_attribute` can name a
deprecated variant or field in code that the lint reports against your crate, as
`derive(Arbitrary)` does for enum variants. If one warns, put
`#[allow(deprecated)]` on the `mod` that includes the generated file. A derive on
a oneof enum needs nothing: the enum's module is guarded.

**Upgrading.** Code generated from your own `.proto` files, and from vendored
ones, warns wherever your crate uses a deprecated field, oneof variant or enum
value. Buffa's published types carry the marker too:
`google.protobuf.Method::{syntax,edition}` and the deprecated option fields of
`descriptor.proto` (`FieldOptions::weak`, `FileOptions::java_generate_equals_and_hash`,
`{Message,Enum}Options::deprecated_legacy_json_field_conflicts`), on the owned
types, on their views (`MethodView::syntax`) and on the `OwnedView` accessors
(`MethodOwnedView::syntax()`). If your crate
builds under `-D warnings` or `#![deny(warnings)]`, an upgrade fails until you
put `#[allow(deprecated)]` on the uses that it keeps. `.deprecated_markers(false)`
leaves the markers off the code that you generate, but the published types keep
theirs.

To attach your own note (prost's marker is bare too), use `field_attribute`. On
the owned struct's field, or on the owned oneof enum's variant
(`.pkg.Msg.my_oneof.member`), it wins over the option-derived marker, since rustc
permits only one `deprecated` attribute per item:

```rust,ignore
buffa_build::Config::new()
    .field_attribute(".pkg.Msg.legacy_name", "#[deprecated(note = \"use label\")]")
    .files(&["proto/demo.proto"])
    .includes(&["proto/"])
    .compile()
    .unwrap();
```

A message field deprecated only through this hook still gets the generated-code
guard. It also gets the same markers as a field deprecated by the option: on the
setter, the view fields, the `FooOwnedView` accessor and `has_*`. Those markers
are bare. Your attribute, with its note, is on the owned struct's field only. The
same holds for a oneof variant: the generated code is guarded, and the variant on
the view enums gets a bare marker.

### `skip_debug` and hand-written `Debug`

`skip_debug` omits the generated `Debug` impl so that your crate can write its own, for example to print a UUID message as one hex string. A rule is a fully-qualified proto path:

- A message path (`.demo.Uuid4`) covers that message, its oneof enums and the messages nested in it. A package path (`.demo`) covers every message in the package and its sub-packages, and `.` covers every message.
- An enum loses its `Debug` only when a rule is its exact name (`.demo.Level`). A message or package rule leaves the enums under it as they are.
- Views of a matched message (eager, lazy, and owned), including its view oneofs, keep `Debug` but show only the type name and `[REDACTED]`. This hides preserved unknown fields too. The rule affects generated formatting only. For selective redaction in generated and reflective formatting, use `[debug_redact = true]`. Your hand-written impl decides what a matched owned message or oneof prints.

Your crate then implements `Debug` where something needs it:

- for every matched enum, because `buffa::Enumeration` requires `Debug`. Writing `buffa::Enumeration::proto_name(self)` prints what the derive printed.
- for a matched message that an unmatched message or oneof holds, that is generated with reflection, or that a custom `repeated_type` collection holds.
- for a matched message's oneof enum, if your impl for the message prints it. For a oneof `kind` in `demo.Uuid4` the enum is `demo::uuid4::Kind`.

A rule that matches no generated message and names no generated enum produces a build warning. The usual causes are a typo and a path without its package: `Uuid4` is read as `.Uuid4`.

## Encoding and decoding

### The `Message` trait

All generated structs implement `buffa::Message`:

```rust,ignore
use buffa::Message;

// Encode to Vec<u8> or bytes::Bytes
let bytes: Vec<u8> = msg.encode_to_vec();
let bytes: buffa::bytes::Bytes = msg.encode_to_bytes();  // zero-copy, for async/networking

// Encode to any sink (every `BufMut` qualifies via a blanket impl)
msg.encode(&mut buf);

// Segmented ("rope") encode: large `bytes::Bytes` fields become
// reference-counted segments instead of being copied — hand the segments
// to a vectored writer (hyper/h2 body frames, `write_vectored`).
let mut rope = buffa::Rope::new();
msg.encode(&mut rope);
for segment in rope.into_segments() { /* send each Bytes frame */ }

// Decode from a byte slice
let msg = Person::decode_from_slice(&bytes)?;

// Decode from a Buf
let msg = Person::decode(&mut buf)?;

// Merge into an existing message (last-write-wins for scalars,
// append for repeated, recursive merge for sub-messages)
msg.merge_from_slice(&more_bytes)?;

// Clear all fields to defaults
msg.clear();
```

### Two-pass serialization

Buffa uses a two-pass model to avoid the exponential-time size computation that affects prost with deeply nested messages:

1. **`compute_size(&self, cache)`** — walks the message tree, recording each length-delimited sub-message's encoded size in a [`SizeCache`](https://docs.rs/buffa/latest/buffa/struct.SizeCache.html).
2. **`write_to(&self, cache, buf)`** — walks the tree again, consuming cached sizes for length-delimited sub-message headers.

`encode()`, `encode_to_vec()`, and `encode_to_bytes()` perform both passes with a fresh `SizeCache` automatically — most callers never name the cache. Use `encoded_len()` if you only need the size.

### Smaller generated code: `codec_strategy`

By default every generated message contains its own size, write, and merge code, specialised to its fields. `CodecStrategy::Table` replaces it with one static table per message and interpreters in `buffa` that every message shares. On the WhatsApp schema (`whatsapp.proto` from `waproto`: 334 top-level messages, 752 with the nested ones, 3,477 fields), built with `Box` message fields, no unknown-field preservation, fat LTO, and `panic = "abort"`, the text section of the binary at `opt-level = "z"` went from 1,669 KB to 968 KB (−42%). All 752 of its messages use the table. [#463](https://github.com/anthropics/buffa/issues/463) describes the method. The cost is speed on messages made of many small fields, where encoding takes up to about 3.5 times as long as with the default `CodecStrategy::Unrolled` and decoding up to 1.6 times. Messages dominated by bulk data, such as large strings, bytes, and packed arrays, show no difference.

```rust,ignore
// build.rs
buffa_build::Config::new()
    .files(&["proto/wa.proto"])
    .includes(&["proto/"])
    .codec_strategy(buffa_build::CodecStrategy::Table)
    // Keep the hot messages specialised.
    .codec_strategy_in(buffa_build::CodecStrategy::Unrolled, &[".wa.Message", ".wa.Receipt"])
    .compile()?;
```

Apart from the holders listed below, a table message may hold any message, including as a member of a `oneof` and as a `map` value. It reaches a child that has a table through it, and any other child (a message you set to `Unrolled`, one generated by another crate, or a well-known type such as `Timestamp`) through its `Message` impl, which costs a function call per child. A `codec_strategy_in` rule selects the message it names and the messages nested in it, and does not extend to the messages it holds. In the example, `.wa.Message` and `.wa.Receipt` stay specialised and the messages that hold them use the table. Setting a message to `Unrolled` therefore does not keep the messages that hold it unrolled: to keep a whole path specialised, set its holders to `Unrolled` too.

The option changes only the binary `Message` implementation. The wire format and the JSON, text, view, and reflection code are the same under both strategies, and a table message encodes to the same bytes and decodes the same accepted input as its unrolled twin. It differs in these ways:

- A field that declares a length past the end of its enclosing message fails at once with `DecodeError::UnexpectedEof`, where unrolled code reads on into the enclosing message and can report a different error for the same rejected input. A child reached through its `Message` impl is read from the slice of the nearest enclosing table message, so it is bounded there.
- The table decodes from one contiguous slice, so a `Buf` that is not contiguous is gathered into one buffer first. `Message::merge_field` on a table message cannot gather, and returns `UnexpectedEof` for such a buffer; only code that calls it directly is affected, such as the default `merge_group`. A message that another crate or another codegen run uses as the type of a group or `DELIMITED` field must therefore stay `Unrolled`. Within one run, codegen keeps the type of a group field unrolled itself.
- `clear()` resets a table message to `Default`, so it releases the capacity of its strings, vectors, and maps, where unrolled code keeps it.
- Encoding into any sink other than the cursor that `Message::encode` and its siblings write a `BufMut` through stages each child reached through its `Message` impl in a scratch buffer first. Those sinks are a `Rope`, a sink defined outside `buffa`, and a `BufMut` passed straight to `Message::write_to`. A `Rope` copies the child again and cannot share the `bytes` fields inside it by reference count.
- Codegen cannot see the fields of a message from another crate, so a table message that holds one with a `bytes` field of a non-default type copies it on decode. The well-known type `google.protobuf.Any` is one, because its `value` is `bytes::Bytes`. To keep the payload shared with a `Bytes` input, set the holder to `Unrolled` with `codec_strategy_in`.

These stay unrolled, whatever the setting:

- a message with a group field;
- the message type of a group field;
- a message that uses the `MessageSet` wire format;
- every message, when `reject_wire_type_mismatch` is set;
- a message with extension ranges, when JSON code is generated and unknown fields are preserved;
- a message with a `map` field, when `map_entries_omit_defaults` is set: the table writes both fields of every entry;
- a message with a field of a non-default string, bytes, or collection type, which `use_bytes_type`, `string_type`, `bytes_type`, `repeated_type`, and a custom map type (`map_type_custom`) select. `HashMap` and `BTreeMap` maps are supported; a `map` whose keys or values are of a non-default string or bytes type is not;
- a message that holds, in a singular, repeated, `oneof`, or map value field, a message of the same run that has a `bytes` field of a non-default type, or that holds one. The table decodes from one contiguous slice, so it would copy the `bytes::Bytes` fields that unrolled code decoding from a `Bytes` shares with the input.

Codegen prints one warning per run that counts the messages that fell back, groups them by reason, and names a few of each. Setting the messages that cause a fallback to `Unrolled` with `codec_strategy_in` silences it. A `codec_strategy_in` rule that selects the table for a message by its exact path, when the message cannot use it, is an error, because the rule asked for something impossible.

The table code needs Rust 1.77 or later; `buffa-build` returns an error on an older compiler, and the plugin's output does not compile on one. It contains `unsafe` code, in macros inside `buffa`, so the generated code compiles in a crate with `#![forbid(unsafe_code)]`. The `buffa::table` module the code calls may change in any release, so regenerate the code whenever you update `buffa`; a mismatch is a compile error.

`compute_size`, decoding from a contiguous buffer, and encoding into a `BufMut` are compiled in `buffa`, at the `opt-level` `buffa` is built with. A build that sets `opt-level = "z"` for everything can spend a little size to recover speed with `[profile.release.package.buffa] opt-level = 3`. Encoding into any other sink, such as a `Rope`, and the generic wrappers around decoding are compiled in your crate. A map field has no size, write, or decode logic per key or value type; only iterating the map and inserting into it are instantiated per collection type, in the crate that owns the message, at its `opt-level`. Raising `buffa`'s `opt-level` therefore speeds the interpreters but not the hash map's insertion and iteration.

### Error handling

Encoding has exactly one failure condition: the protobuf specification caps
any message at **2 GiB** (`buffa::MAX_MESSAGE_BYTES`), and buffa refuses to
produce over-limit output that no conforming decoder — including its own —
would read back. `encode()`, `encode_to_vec()`, `encode_to_bytes()`,
`encode_length_delimited()`, `encode_with_cache()`, and `encoded_len()`
**panic** on an over-limit message (before anything is written); each has a
`try_`-prefixed twin
(`try_encode()`, `try_encode_with_cache()`, `try_encode_to_vec()`,
`try_encode_to_bytes()`, `try_encode_length_delimited()`,
`try_encoded_len()`) that returns `Err(EncodeError::MessageTooLarge)`
instead. Writers that can grow without
bound (logs, snapshots, accumulators) should use the `try_*` variants and
split or shrink on error. This is the only encode error today (the enum is
`#[non_exhaustive]`, so match with a wildcard arm) — contiguous sinks grow
as needed via `BufMut`; a
[`Rope`](https://docs.rs/buffa/latest/buffa/struct.Rope.html) appends
segments.

Decoding returns `Result<T, DecodeError>`. See [`buffa::DecodeError`](https://docs.rs/buffa/latest/buffa/enum.DecodeError.html)
for the full list of variants (the enum is `#[non_exhaustive]`). Common cases:

- `UnexpectedEof` — truncated input
- `VarintTooLong` — malformed varint (≥ 10 bytes)
- `WireTypeMismatch` — a map entry's key or value has a different wire type
  than the schema expects; any other such field is an unknown field, unless
  [`reject_wire_type_mismatch`](#unexpected-wire-types) is set
- `RecursionLimitExceeded` — too-deeply-nested message (attack or bug)
- `MessageTooLarge` — exceeds configured size limit
- `UnknownFieldLimitExceeded` — the message contains more unknown fields
  than the configured limit (default 1,000,000); raise with
  `.with_unknown_field_limit(n)` if your messages legitimately carry more

### Decode options

For security-sensitive deployments, use `DecodeOptions` to restrict recursion depth and maximum message size:

```rust,ignore
use buffa::DecodeOptions;

// Restrict recursion depth to 50 and message size to 1 MiB:
let msg = DecodeOptions::new()
    .with_recursion_limit(50)
    .with_max_message_size(1024 * 1024)
    .decode::<MyMessage>(&mut buf)?;

// Also works for byte slices, length-delimited, merge, and views:
let msg = DecodeOptions::new()
    .with_max_message_size(64 * 1024)
    .decode_from_slice::<MyMessage>(&bytes)?;

let view = DecodeOptions::new()
    .with_recursion_limit(20)
    .decode_view::<MyMessageView>(&bytes)?;
```

| Option | Default | Description |
|--------|---------|-------------|
| `.with_recursion_limit(n)` | 100 | Max nesting depth for sub-messages |
| `.with_max_message_size(n)` | 2 GiB - 1 | Max total input size in bytes, clamped to 2 GiB - 1 |
| `.without_reader_size_limit()` | off | Remove only the EOF-bounded `decode_reader` size cap (`std`); slice, `Buf`, view, and length-delimited decode paths stay capped |
| `.with_unknown_field_limit(n)` | 1,000,000 | Max unknown fields materialized per decode |
| `.with_element_memory_limit(n)` | 32 MiB | Max memory materialized in the elements of repeated message/string/bytes fields and map entries, shared across the decode tree |

The unknown-field limit exists because unknown fields can occupy far more
memory decoded than encoded — each one costs a ~40-byte in-memory slot, so a
run of minimal 2-byte varint fields amplifies ~20× and an input-size cap
alone does not bound decoder memory. The limit caps that overhead at roughly
`n × 40` bytes per decode call, or a few times that if the fields are spread
over many groups or small messages. It is enforced by default — a flood of
unknown fields fails with `UnknownFieldLimitExceeded` instead of exhausting
the heap. (Unknown length-delimited *payload* bytes are not counted: they
are bounded by the input size, which `.with_max_message_size(n)` governs.)
Raise the limit if you decode trusted messages that legitimately carry more
unknown fields (e.g. a proxy forwarding messages with a huge unpacked
repeated field from a much newer schema).

Zero-copy view decoding (`decode_view`) honors the same limit with per-field accounting (one slot per unknown field, including fields nested inside unknown groups), even though views store unknown fields as borrowed byte ranges (coalesced into one span per contiguous run, ~16 bytes each) instead of materializing them. The limit bounds what converting the view to an owned message would materialize, and the conversion replays under exactly the budget decoding charged — so a view that decodes successfully always converts via `to_owned_message` without error.

The element-memory limit bounds what a decode *materializes* rather than what it reads, which an input-size cap cannot do: an empty repeated message element is 2 bytes on the wire and `size_of::<T>()` in the `Vec` it lands in, so a payload well inside any input bound can still expand by two orders of magnitude. The owned and view decoders also charge for each new singular message that the owned type stores behind a pointer. By default these are oneof members and recursive fields. Repeated numeric and enum elements are not charged by the owned or view decoders, whether encoded packed or unpacked. For packed fields, charging a 1-byte varint as a 4-byte `i32` would reject columnar payloads that carry millions of elements by design. The reflective `DynamicMessage` codec does charge these elements, because it stores each as a `Value` rather than a native scalar — roughly a 64x ratio instead of 4x — so a large columnar payload decoded reflectively may need `.with_element_memory_limit(n)` raised. It does not charge singular fields, nested messages included: a message made mostly of those can take about 45 times its encoded size in memory, whatever the limit. To bound that, cap the input with `with_max_message_size`.

Eager view decoding charges repeated message, group, string, and bytes elements and map entries. Each is charged at its size in the view or in the owned message, whichever is larger. So the limit also covers the owned elements that converting the view creates. A view that is only read is charged the same.

The default `Message::decode` / `decode_from_slice` methods apply the default limits (100 depth, 1M unknown fields, 32 MiB of element memory), and so do the default view entry points such as `FooView::decode_view` and `OwnedView::decode`. These default entry points, owned and view alike, do not check the size of the input: only the `DecodeOptions` methods compare it with `max_message_size`. Use `DecodeOptions` when you need an input-size cap or different limits: `decode` or `decode_from_slice` for an owned message, `decode_view` or `OwnedView::decode_with_options` for a view.

### What these limits do and do not bound

Every option above applies to the protobuf binary decoders — owned, view, and the reflective `DynamicMessage` codec. The carve-outs are `ReflectMessage::to_dynamic` and the generated-message bridge (`DynamicMessage::from_message` / `try_from_message*`), whose internal round-trip re-decodes bytes buffa just encoded with memory bounds scaled to the encoded length: 128 bytes of element memory per encoded byte and one unknown-field slot per encoded byte, each floored at its default. They read messages you already hold, not wire input, so this avoids false rejection by the fixed defaults without making the second representation unbounded. `DynamicMessage::to_message` uses the same bounds in the other direction. The singular messages that the generated type stores behind a pointer have a separate limit there, which is the same 128 bytes per encoded byte, but at least 256 MiB. To choose the limits, for example for a snapshot of untrusted input, use `to_message_with_options`, which applies your `DecodeOptions`. It has one element-memory limit for both and does not scale it, so `DecodeOptions::new()` can reject a snapshot that `to_message` converts.

Some bytes are decoded later, where you cannot pass options: the value of an `Any` when it is written as JSON or text, and the records of a message extension. There the element-memory limit is 32 bytes for each encoded byte, but at least 32 MiB and at most 256 MiB. Inside another such value it is 32 MiB, because the messages of all levels are in memory together. JSON serialization without the `std` feature always uses 32 MiB, because it cannot tell its own nesting from that of other threads. JSON serialization of a value over that limit fails. Textproto writes an `Any` over that limit in its `type_url`/`value` form, and an extension as a bytes literal that holds its records in wire format and does not parse as a message.

**None of the options above applies to JSON.** Decoding from JSON runs `serde_json` (or another `Deserializer`) directly into the generated `Deserialize` impls, which never receive a `DecodeOptions`, so a message parsed from JSON is bounded by none of the limits that bound the same message parsed from protobuf. The element amplification is very nearly as large there — `{}` is three JSON bytes for the same element footprint that costs two on the wire.

The reflective JSON parser applies an element-memory limit of its own. `DynamicMessage::from_json` owns its `Deserializer`, so it carries the budget the way textproto does: 32 MiB by default, charged per repeated element, map entry, `Struct` member, `ListValue` element and `FieldMask` path, with the charges the reflective binary decoder applies, and shared across the whole parse rather than reset per nested message. To parse with another limit, call `DynamicMessage::from_json_with_element_memory_limit(pool, index, json, n)`. To combine a limit with lenient unknown-field handling, build a seed: `DynamicMessageSeed::new(pool, index).ignore_unknown_fields(true).with_element_memory_limit(n).parse_json(json)`. `parse_json` consumes the seed, so a server that sets the options once builds the seed once and calls `seed.clone().parse_json(json)` for each request. A parse that exceeds the limit fails with a `serde_json::Error`, and `DynamicMessageSeed::is_element_memory_limit_error(&err)` tells that error from a malformed-input one, for a server that answers the two differently. The recursion and message-size limits still do not reach this parser, and generated-message JSON is unbounded as described above.

A `google.protobuf.Any` payload costs more than the same message as a field of its own type. `@type` can follow the fields it types, so the parser buffers the payload object and decodes the message from the buffer. Until the payload is decoded, the buffer draws on the same budget: at every depth, each object member in it costs what a map entry costs and each array element what a repeated element costs (88 and 64 bytes on a 64-bit target with a current compiler). So a payload needs room for its buffer and its message together, on top of what the parse has kept when it reaches the `Any`, and an `Any` that follows a large repeated field has less room than one that precedes it. The documentation of `DynamicMessageSeed::with_element_memory_limit` gives the full rule and the capacities at the default.

Textproto also bounds itself: `decode_from_str` applies the element-memory limit on its own. The amplification there is very nearly as large as on the wire — `{},` is three input bytes for the same element footprint that costs two encoded — so the parser needs the same bound, and carries its own because `DecodeContext` never reaches it. Raise it with `buffa::text::decode_from_str_with_element_memory_limit`. The recursion limit already applied there, enforced by the tokenizer.

Reflective JSON *serialization* is bounded too, by nesting rather than by footprint: `DynamicMessage`'s `Serialize` impl caps message nesting at `RECURSION_LIMIT` (100), counting `google.protobuf.Any` payloads — which it decodes at serialize time — toward the same budget, and fails with a serde error beyond it. That cap is fixed rather than read from `DecodeOptions`, and decode success alone does not imply the message will serialize — an over-deep `Any` chain decodes fine as opaque bytes — so serialize at ingest if you need that guarantee.

If you accept untrusted JSON into a *generated* message, impose your own bound before parsing; capping the input length is the simplest form. [#330](https://github.com/anthropics/buffa/issues/330) tracks a built-in limit for that path.

### `Any` and extension expansion is separately capped

Serializing a generated message as JSON or textproto expands the `google.protobuf.Any` payloads and registered message extensions in it: each is decoded and then serialized in turn. The decode limits cannot see that nesting, because both are stored as encoded bytes and a chain of any length costs the decoder a single recursion level. (The reflective `DynamicMessage` JSON codec bounds the same nesting with the serialization budget described above.)

Expansion depth is capped at `buffa::type_registry::MAX_ANY_EXPANSION_DEPTH` (10), with `Any` payloads and extensions counted together. The cap is a constant and `DecodeOptions::with_recursion_limit` does not move it, because that bounds the binary decoder. Without the `std` feature, the constant is 100 and applies only to JSON serialization, because all threads share one count for that; text format and JSON parsing keep a cap of 10. Past the cap:

- **JSON** serialization returns an error. Parsing JSON into a generated message has a cap of 10 and also returns an error, and so does any other serde format, such as YAML through `buffa-yaml`. Without `std`, a parse counts from the JSON alone, so it also counts what looks like a registered `Any` or extension inside a `google.protobuf.Struct`, in the keys of a map field or under a key that it ignores.
- **Textproto** writes an `Any` in the unexpanded `type_url: "..." value: "..."` form, and an extension as a bytes literal that holds its records in wire format, `[pkg.ext]: "..."`. There is no error channel in that path beyond a writer failure. The literal keeps the extension's data, but a parser refuses it. Parsing text has a cap of 10 too, so buffa's parser returns `ParseErrorKind::RecursionLimitExceeded` for anything nested deeper, that literal included.

Some output of buffa nests deeper than a parse into a generated message accepts: JSON from a `DynamicMessage` (whose own limit is 100 levels of messages, `Any` payloads and extensions together), JSON from a build without `std`, and JSON and text from release 0.9.2. Read such JSON with `DynamicMessage::from_json` and convert the result with `to_message`. The descriptor pool must have the type of every nested `Any`, and unknown fields are an error unless you use `from_json_ignoring_unknown`. Text format has no such way.

If your own data nests deeper, flatten it. Ordinary message fields don't count towards the cap, but they take stack too: the only limit on their nesting is the parser's, 128 levels for JSON and 100 for text. JSON parsing reads most of them in place, which takes little stack. It reads a message by value if you add serde attributes to it, and in an unboxed oneof variant, a custom list type, and some custom or `bytes`-keyed map types. With large structs, that many levels can then overflow a 2 MiB stack, and so can text format. So for untrusted input, moving the nesting from `Any` values or extensions to ordinary fields is not a fix. Limit its depth before you parse it, or parse it on a thread with a larger stack.

## Zero-copy views

For every message, buffa also generates a **view type** under `pkg::__buffa::view::` that borrows directly from the input buffer:

```rust,ignore
// pkg::__buffa::view::PersonView
pub struct PersonView<'a> {
    pub name: &'a str,           // borrowed, no allocation
    pub id: i32,                 // scalars decoded by value
    pub tags: buffa::RepeatedView<'a, &'a str>,
    pub address: buffa::MessageFieldView<AddressView<'a>>,
    pub nickname: Option<&'a str>,
    // internal: __buffa_unknown_fields: buffa::UnknownFieldsView<'a>,
}
```

```rust,ignore
use buffa::MessageView;

// Zero-copy decode
let view = PersonView::decode_view(&bytes)?;
println!("name: {}", view.name);  // &str, no allocation

// Convert to owned when needed (e.g., for storage or mutation).
// Won't error for views from decode_view, but the signature stays
// Result because hand-written view impls can fail; the OwnedView
// handle below drops the Result entirely.
let owned: Person = view.to_owned_message()?;
```

Views are ideal for read-only request handlers where the message doesn't outlive the input buffer. They're typically 1.5-4x faster than owned decoding.

Repeated fields use `RepeatedView<T>` (a `Vec`-backed sequence); map fields use
`MapView<K, V>`, which stores entries as a Vec and does **O(n) linear lookup** —
appropriate for typical small protobuf maps but not for large in-memory indices.
For larger maps, collect into a `HashMap`: `let m: HashMap<_,_> = view.labels.into_iter().collect();`

### Lazy views — `lazy_views(true)`

Eager views decode every nested message during `decode_view`. When you read
only a few fields out of many large sub-messages, opt into the additive lazy
family:

```rust,ignore
buffa_build::Config::new()
    .files(&["protos/person.proto"])
    .lazy_views(true)
    .compile()?;
```

Each message additionally gets a `PersonLazyView<'a>` (the eager `PersonView`
is unchanged) implementing `buffa::LazyMessageView`: `decode_lazy` records
singular/repeated message fields and oneof message variants as undecoded byte
ranges and decodes them on access — by value, fallibly:

```rust,ignore
use buffa::LazyMessageView;

let view = PersonLazyView::decode_lazy(&bytes)?;    // one non-recursive scan
if let Some(addr) = view.address.get()? {           // decoded here
    println!("city: {}", addr.city);
}
for item in view.friends.iter() {                   // decoded per element
    let friend = item?;
    println!("{}", friend.name);
}
let owned: Person = view.to_owned_message()?;       // deferred errors surface here
```

For the common "read one nested field" path, `get_or_default()` mirrors the
eager deref-to-default behavior: `view.address.get_or_default()?.city`.
Note the `get` shapes differ between the two lazy field types — singular
`get()` returns `Result<Option<V>, _>` ("present, then valid"), repeated
`get(i)` returns `Option<Result<V, _>>` ("in range, then valid");
`try_get(i)` offers the singular-shaped spelling on repeated fields.

A oneof with such variants has an enum of its own on the lazy view, named
`KindLazyView` for a oneof `kind`. If the message also has a nested message
`Kind`, the enum is only at `__buffa::lazy_view::person::Kind`. Matching on it
decodes nothing:

```rust,ignore
use person::KindLazyView;

match &view.kind {
    Some(KindLazyView::Employee(e)) => println!("{}", e.get_or_default()?.title),
    Some(KindLazyView::Nickname(name)) => println!("{name}"),
    None => {}
}
```

Trade-offs to know about: sub-message bytes are validated on *access*, not at
`decode_lazy` (so `to_owned_message` is fallible and the lazy `Serialize`
impl reports deferred errors as serde errors); repeated access re-decodes (no
caching — bind the result when reading several fields); lazy repeated fields
are not slice-backed (`.get(i)`/`.iter()`/`.len()` instead of indexing);
groups, map message values, and extern-typed fields (WKTs, `extern_path`)
stay eagerly decoded inside the lazy view; re-encoding
replays the recorded bytes verbatim without validating them; and the lazy
family has no reflection, `OwnedView`, or text-format surface — use the
eager `PersonView` for those. The recursion and unknown-field budgets
recorded at decode time are charged on access (per deferred subtree), so
deep navigation fails with `RecursionLimitExceeded` at the same boundary as
the eager decoder; raise limits via `DecodeOptions::decode_lazy_view`. Note
that the unknown-field and element-memory limits are per-subtree bounds on
the lazy path, not the global decode-time caps `decode_view` enforces — a
full lazy traversal can materialize records proportional to input size, so
prefer the eager view for untrusted input if that global bound matters.

Element memory is charged twice on this path, at the two points where it is
actually spent: once when a repeated element is recorded, since the `Vec` of
byte ranges is real memory whatever the elements later cost, and again when
a deferred subtree is accessed and its own elements are recorded. The budget
remaining at the record site is what an access replays, so a subtree cannot
spend more than was left when its bytes were set aside.

### `OwnedView<V>` — views with `'static` lifetime

The `'a` lifetime on `PersonView<'a>` ties the view to the input buffer, preventing it from being used across async boundaries, in tower services, or anywhere a `'static` bound is required. `OwnedView<V>` solves this by storing the `bytes::Bytes` buffer alongside the decoded view, producing a `'static + Send + Sync` type:

For each message, codegen also emits a `PersonOwnedView` wrapper — an `OwnedView<PersonView<'static>>` with one accessor method per field, so the common handler path needs no lifetime plumbing at all:

```rust,ignore
use bytes::Bytes;

// Decode from a Bytes buffer (e.g., from hyper's request body)
let bytes: Bytes = receive_body().await;
let view = PersonOwnedView::decode(bytes)?;

// Field accessors — each borrow is tied to `&view`
println!("name: {}", view.name());
println!("id: {}", view.id());

// The full PersonView is available when you need struct patterns or iteration
let person = view.view();
for tag in person.tags.iter() { /* ... */ }

// Convert to owned if needed for storage or mutation — infallible, since
// the handle always holds a wire-decoded view
let owned: Person = view.to_owned_message();
```

If a sibling message named `PersonOwned` also generates a view, its borrowed view is `PersonOwnedView` and the owned wrapper for `Person` is `PersonOwnedView_`. The wrapper is always accessible as `<Person as buffa::HasMessageView>::ViewHandle`.

When working with the generic `OwnedView<V>` directly (for example, a request type handed to you by an RPC framework), reach the inner view with `reborrow()`, which ties the borrow to the `OwnedView` itself: `let person = view.reborrow();` then `person.name`. Field access directly on the handle is deliberately not provided — the stored view's lifetime is a synthetic `'static`, and exposing it would let field borrows outlive the buffer they point into.

`OwnedView` implements `Clone` (cheap — `Bytes` clone is an O(1) refcount bump) when the view does, `Debug` for every view (the `ViewReborrow::Reborrowed` type is required to be `Debug`, which every generated view is), and `PartialEq`, `Eq` and `Serialize` when the view implements them at every lifetime (`for<'b> V::Reborrowed<'b>: Trait`; generated views derive `Debug` but not `PartialEq`, so the comparison impls apply to hand-written views that do) — all of these except `Clone` call the view's impl on a `reborrow()`ed value, never on the `'static`-typed one. The generated `PersonOwnedView` wrapper forwards `Clone` and `Debug`.

**When to use which:**

| Type | Lifetime | Use case |
|------|----------|----------|
| `PersonView<'a>` | Scoped (`'a`) | Synchronous processing, tests, CLI tools — when the buffer outlives all access |
| `PersonOwnedView` / `OwnedView<PersonView>` | `'static` | RPC handlers, `tokio::spawn`, tower services, channels — when `'static + Send` is required |
| `Person` | Owned | Building messages, long-lived storage, mutation |

**Decode options** work with `OwnedView` via `decode_with_options`:

```rust,ignore
use buffa::DecodeOptions;

let view = OwnedView::<PersonView>::decode_with_options(
    bytes,
    &DecodeOptions::new()
        .with_recursion_limit(50)
        .with_max_message_size(1024 * 1024),
)?;
```

**Recovering the buffer:** If you need the underlying `Bytes` back after processing the view (e.g., for forwarding), use `into_bytes`:

```rust,ignore
let bytes = view.into_bytes(); // view is dropped, buffer returned
```

### `OwnedView` in async trait implementations

`OwnedView` works directly with `async fn` in trait implementations whose
return type carries `+ Send`. View borrows may be held across `.await` points
with no ceremony:

```rust,ignore
impl MyService for MyServer {
    async fn my_method(
        &self,
        ctx: Context,
        req: OwnedView<MyRequestView<'static>>,
    ) -> Result<(MyResponse, Context), ConnectError> {
        let view = req.reborrow();   // &MyRequestView<'_>, tied to `req`
        let name = view.name;        // &str, zero-copy borrow into the buffer
        db.lookup(name).await;       // borrow held across .await — fine
        let count = view.items.len();
        Ok((MyResponse { count: count as i32, ..Default::default() }, ctx))
    }
}
```

`OwnedView<V>` is auto-`Send`/`Sync` when `V` is. Generated view types are
auto-`Send + Sync` via their `&'static str` / `&'static [u8]` fields, so
`OwnedView<FooView<'static>>` satisfies the `Send` bound on the returned future
naturally.

#### When `to_owned_message()` is needed

Most handlers can work with view fields directly. Call `to_owned_message()`
only when you need to:

- **Pass the full message to `tokio::spawn`** — the spawned task needs
  `'static` ownership, and `OwnedView` borrows can't be moved out of the
  parent async block. Extract individual fields instead when possible.
- **Store the message** in a collection or struct that outlives the handler.
- **Mutate fields** — views are read-only.

When only one or two fields need to cross the boundary, clone just those —
view fields are standard borrowed types, so standard conversions apply
(`&str` → `.to_owned()`, `&[u8]` → `.to_vec()`, scalars are `Copy`).
`to_owned_message()` allocates every string and bytes field in the message;
reserve it for when you actually need the whole thing owned.

If background work needs many fields, move the `OwnedView` itself — it is
`Send + 'static` and moving it is a pointer-sized copy, not a data copy.

```rust,ignore
async fn handle(
    &self,
    ctx: Context,
    req: OwnedView<LogRequestView<'static>>,
) -> Result<(Response, Context), ConnectError> {
    // One field needed → clone just that field.
    let service_name = req.reborrow().records[0].service_name.to_owned();
    tokio::spawn(async move { log_metrics(service_name).await });

    // Many fields needed → move the whole OwnedView (zero-copy).
    // `req` is consumed here; anything needed afterwards must be
    // extracted beforehand.
    tokio::spawn(async move { process_in_background(req).await });

    Ok((Response::default(), ctx))
}
```

#### Why field access goes through `reborrow()`

`OwnedView<V>` stores `V = FooView<'static>` internally — the borrows really
point into the retained `Bytes` buffer, and the `'static` is synthetic. The
handle deliberately does not expose `&FooView<'static>` (there is no `Deref`
impl): if it did, field borrows would *appear* `'static` to the compiler and
could be kept past the point where the `OwnedView` (and its buffer) is
dropped.

[`OwnedView::reborrow()`](https://docs.rs/buffa/latest/buffa/view/struct.OwnedView.html#method.reborrow)
is the access path: it returns the view with the `'static` narrowed down to
the OwnedView's real lifetime, so the borrow checker enforces exactly how
long each field borrow may live. Returning a borrow tied to the request's
lifetime works naturally:

```rust,ignore
async fn lookup<'a>(
    &'a self,
    ctx: Context,
    req: OwnedView<RecordRequestView<'static>>,
) -> Result<(&'a str, Context), ConnectError> {
    let view = req.reborrow();    // &'a RecordRequestView<'a>
    Ok((&view.name, ctx))         // &'a str — bound to req's lifetime
}
```

The reborrow is a plain lifetime coercion, not a copy — `req` is unchanged,
drops normally, and you can call `reborrow()` repeatedly (it compiles to
nothing). The generated `FooOwnedView` wrapper does the same thing under the
hood: each accessor method is `self.0.reborrow().field`, so `owned.name()`
and `owned.reborrow().name` cost exactly the same.

### Generic code over a message and its views (`HasMessageView`)

Library code that wants to be generic over *any* generated message — an RPC
framework decoding request bodies, an event-sourcing layer storing typed
payloads — needs a way to go from the owned message type to its view family
without naming the concrete types. `buffa::HasMessageView` provides that
link. Generated code implements it for every message (when views are
generated, the default), with two associated types and a provided decode
helper:

- `Foo::View<'a>` — the borrowed view type, `FooView<'a>`.
- `Foo::ViewHandle` — the `'static` handle, the generated `FooOwnedView`
  wrapper.
- `Foo::decode_view_handle(bytes)` (and `decode_view_handle_with_options`) —
  decode a `Bytes` buffer straight into the handle.

```rust,ignore
use buffa::HasMessageView;

// Accept any generated message type and hand back its 'static view handle.
// `decode_view_handle` requires the view to be `ViewLifetimeParametric` — the
// `unsafe` marker every generated view carries (see `OwnedView`) — and the
// trait cannot state that bound for you, so it goes at the call site.
fn decode_request<M>(body: bytes::Bytes) -> Result<M::ViewHandle, buffa::DecodeError>
where
    M: HasMessageView,
    M::View<'static>: buffa::ViewLifetimeParametric,
{
    M::decode_view_handle(body)
}

let person = decode_request::<Person>(body)?;   // person: PersonOwnedView
println!("{}", person.name());
```

The handle additionally implements `From<OwnedView<Foo::View<'static>>>` and
`AsRef<OwnedView<Foo::View<'static>>>`, so generic code can construct it from
a raw `OwnedView` and reach `reborrow()` and the rest of the `OwnedView` API
when it needs them.

### Encoding from views (`ViewEncode`)

View types also implement `ViewEncode<'a>`, which provides the same
two-pass `compute_size`/`write_to` model as `Message`. This lets you
build a message from borrowed `&str` / `&[u8]` data and serialize it
**without** allocating intermediate `String` / `Vec<u8>` fields:

```rust,ignore
use buffa::ViewEncode;
use my_pkg::__buffa::view::LogRecordView;

let labels: &[(&str, &str)] = &[("env", "prod"), ("region", "us-west-2")];

let view = LogRecordView {
    message: "request handled",
    severity: 3,
    labels: labels.iter().copied().collect(),  // MapView from borrowed pairs
    ..Default::default()
};
let wire: Vec<u8> = view.encode_to_vec();
```

This is the natural fit for high-throughput emit paths (logging, metrics,
tracing) where the source data is already borrowed. Benchmarks show ~6×
speedup over the equivalent owned `Message` build+encode for a 15-label
string-map message — the win is the eliminated per-field allocation, not
the wire write itself.

`ViewEncode` is also useful as a **proxy fast path**: decode a request
view, inspect a few fields, re-encode the same view onward — no
`to_owned_message()` round-trip:

```rust,ignore
let view = RequestView::decode_view(&inbound)?;
if view.tenant_id != expected { return Err(..); }
let outbound = view.encode_to_vec();   // wire-identical to inbound for set fields
```

`MapView` gains `From<Vec<(K, V)>>` and `FromIterator<(K, V)>` constructors
to make hand-building map views ergonomic.

## JSON serialization

Enable the `json` feature and `generate_json(true)` in your build config:

```sh
cargo add buffa --features json
cargo add serde --features derive
cargo add serde_json
```

The direct `serde` dependency is required: the generated `#[derive(::serde::Serialize)]` expands to `extern crate serde as _serde;`, so the consuming crate must depend on `serde` itself. `serde_json` is *not* required by generated code (buffa re-exports it where it needs `Value`); add it only if you call `serde_json::to_string` / `from_str` directly, as below.

```rust,ignore
// build.rs
buffa_build::Config::new()
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .generate_json(true)
    .compile()
    .unwrap();
```

The generated serde impls follow the [proto3 JSON mapping](https://protobuf.dev/programming-guides/proto3/#json):

- Field names use camelCase (`my_field` → `"myField"`)
- `int64`/`uint64` serialize as quoted strings (JavaScript precision)
- `bytes` serialize as base64
- Enums serialize as string names (`"ACTIVE"`, not `1`)
- Default-valued fields are omitted from output; for `float` and `double` the default is `+0.0` only, so `-0.0` is written
- Well-known types use their canonical JSON representations

Arithmetic can produce `-0.0` (`-1.0 * 0.0`); store `x + 0.0` to normalize a value whose sign carries no meaning.

```rust,ignore
// Encode to JSON
let json = serde_json::to_string(&msg)?;

// Decode from JSON
let msg: Person = serde_json::from_str(&json)?;
```

When `generate_views(true)` is also enabled, generated **view** types implement
`serde::Serialize` directly, so you can serialize a decoded view to JSON without
first calling `to_owned_message()`. `OwnedView<V>` has a blanket `Serialize` impl
too, so `serde_json::to_string(&owned_view)` works the same way. Two limitations
relative to the owned form: extension fields are not included in view JSON output
(serialize the owned form to include them), and the view impl uses
`serialize_map(None)`, which `serde_json` accepts but length-prefixed formats like
`bincode` reject.

The serde impls are for JSON and formats like it, such as YAML. A format that
stores a struct as a plain sequence of values, such as `bincode`, can't read a
generated message back. Use the protobuf binary format there.

Because JSON parsing goes straight from `serde_json` into the generated
`Deserialize` impls, buffa is never handed a `DecodeOptions` on this path, so
[the decode limits](#what-these-limits-do-and-do-not-bound) that bound the
binary codec do not bound JSON. Cap the input yourself before parsing untrusted
JSON. Tracked in [#330](https://github.com/anthropics/buffa/issues/330). The
reflective parser (`DynamicMessage::from_json`) applies an element-memory
limit of its own; see
[the limits section](#what-these-limits-do-and-do-not-bound).

buffa decodes numbers the same way whether or not a crate in the build enables
`serde_json`'s `arbitrary_precision` feature, with two exceptions. In a build
with the feature, an unquoted `-0` decodes to `0.0`, because `serde_json` hands
it over as an integer. An object with the one key
`$serde_json::private::Number` and a number in a string as its value is read as
that number, as `serde_json::Value` reads it.

An unquoted `float` value with a fraction or exponent is parsed as an `f64`
and then narrowed to `f32`, so it is rounded twice. A quoted one is parsed
straight to `f32`. The two can differ by one `f32` ulp for a decimal very
close to the midpoint between two `f32` values: `1.0000000596046448` decodes
to `1.0` unquoted and `1.0000001` quoted. protobuf C++ narrows the same way;
protobuf-go rounds once. A producer that needs single rounding can quote the
value. Generated messages, `FloatValue` and `DynamicMessage::from_json` all
behave this way. Tracked in
[#647](https://github.com/anthropics/buffa/issues/647).

If one of your own types keeps untrusted JSON as a `serde_json::Value` before
decoding it, do not deserialize that value with `Value`'s own `Deserialize`
impl. When any crate in the build enables `serde_json`'s `raw_value` feature,
that impl parses the string under a first key `$serde_json::private::RawValue`
as JSON. The value you decode then differs from the text that a filter or a
signature check saw, and nested strings pass the recursion limit. Generated
code reads that key as data, and your types can do the same with
`buffa::json_helpers::buffered`:

```rust,ignore
#[derive(serde::Deserialize)]
struct Event {
    #[serde(default, deserialize_with = "buffa::json_helpers::buffered::opt_value")]
    payload: Option<serde_json::Value>,
}

// In a hand-written visitor:
let buffa::json_helpers::buffered::BufferedValue(payload) = map.next_value()?;
```

### Unknown fields in JSON

Generated JSON deserializers **ignore** unknown keys by default, so a
misspelled or wrong-schema key parses into a default message rather than an
error — and `.validate()` then runs against a well-formed default, so the
mistake is silent in both directions. buffa's other two decoders are
strict: generated textproto parsers reject unknown field names (see
[Text format](#text-format-textproto)), and so does the reflective JSON
decoder (`DynamicMessage::from_json`; `from_json_ignoring_unknown` opts out), which is
also what proto3's JSON mapping specifies.

Opt into the strict behaviour at codegen time:

```rust,ignore
// build.rs
buffa_build::Config::new()
    .files(&["proto/device.proto"])
    .includes(&["proto/"])
    .generate_json(true)
    .deny_unknown_json_fields(true)
    // or, per message / package:
    // .deny_unknown_json_fields_in(&[".device.Config"])
    .compile()
    .unwrap();
```

For `message Config { int32 max_items = 1; string name = 2; bool enabled = 3; }`,
the misspelled key `maxItemsTypo` produces this error:

```text
unknown field `maxItemsTypo`, expected one of `maxItems`, `max_items`, `name`, `enabled`
```

Both spellings of every field stay accepted — the option rejects keys that
match *no* field, not the proto-name spelling. Messages that derive
`Deserialize` (those to which you add serde attributes) report through the same
serde constructor as the others, so the diagnostic does not depend on how the
impl is generated.

The option is a codegen-time switch rather than a
[`JsonParseOptions`](#json-parse-options) flag, so it costs nothing when off and
needs no ambient state on `no_std`.

A codegen-time switch fixes strictness in the generated type. A library crate
that publishes those types decides for its consumers, who have no override
short of regenerating, and one process cannot hold both behaviours for the
same type. A caller that must be lenient for some inputs and strict for others
needs a runtime override, which buffa does not have yet;
[#444](https://github.com/anthropics/buffa/issues/444) tracks it.

Weigh these consequences before you enable the option for every message:

- Keys your schema no longer declares are rejected, so a client still sending
  a removed field starts failing instead of being ignored. That is the point of
  the option, but it is a wire-compatibility decision.
- For a message with `extensions N to M;` and preservation **off** there is no
  extension arm, so `[pkg.ext]` keys are unknown keys like any other and are
  rejected too. With preservation on they keep going through the extension
  registry, where `JsonParseOptions::strict_extension_keys` governs
  unregistered ones.
- Only messages generated in this run become strict. A field whose type comes
  from another crate through `extern_path` still ignores unknown keys inside
  it, unless that crate was generated with the option too.
- The option emits `#[serde(deny_unknown_fields)]` on messages that derive
  `Deserialize`. If you already add that attribute yourself through
  `type_attribute`, remove it first; serde rejects the duplicate at compile
  time.

### JSON parse options

For lenient parsing (e.g., ignoring unknown enum string values):

```rust,ignore
use buffa::json::{JsonParseOptions, with_json_parse_options};

let opts = JsonParseOptions::new().ignore_unknown_enum_values(true);
let msg = with_json_parse_options(&opts, || {
    serde_json::from_str::<Person>(json)
})?;
```

The option covers enum values that the enum does not declare. A value that cannot be an enum value, such as `true` or `1.5`, is a parse error with the option on or off; the `buffa::json` module docs give the result for each kind of field.

## Text format (textproto)

The protobuf text format is a human-readable debug representation — useful
for config files, golden-file tests, and logging. It is **not** a stable
interchange format: the spec permits implementations to vary whitespace and
float formatting. Use binary or JSON for data on the wire.

Enable the `text` feature and `generate_text(true)`:

```sh
cargo add buffa --features text
```

```rust,ignore
// build.rs
buffa_build::Config::new()
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .generate_text(true)
    .compile()
    .unwrap();
```

The generated `TextFormat` impl covers nested messages, repeated fields
(both line-per-element and `[1, 2, 3]` forms on parse), maps, oneofs, and
groups/DELIMITED:

```rust,ignore
use buffa::text::{encode_to_string, encode_to_string_pretty, decode_from_str};

// Single-line: `name: "Alice" id: 42`
let compact = encode_to_string(&msg);

// Multi-line with 2-space indent
let pretty = encode_to_string_pretty(&msg);

// Parse
let msg: Person = decode_from_str(&compact)?;
```

Generated textproto parsers reject unknown field names by default, so spelling
mistakes return `ParseErrorKind::UnknownField` instead of being silently
discarded. Names the message declares as `reserved` are still accepted and
their values discarded, matching upstream parsers. A hand-written `TextFormat`
implementation can opt into lenient parsing by calling
`TextDecoder::skip_value()` for names it does not recognize.

An editions `DELIMITED` field is written under its type name (`Payload { ... }`)
only when the field name is the lowercased type name and the type is nested in
the field's own message, and otherwise under the field name (`payload { ... }`).
buffa 0.9 and earlier ignored where the type was declared, and by default the
parser rejects the names they wrote for types declared elsewhere. To read that
text, generate with `.text_accept_delimited_type_names(true)`: the parser then
accepts both names, and the encoder still writes the field name. A type name
that is also the name of another field keeps selecting that field, and one that
the message declares as `reserved` is read as the `DELIMITED` field.

For streaming to a `Write` sink or tuning options (e.g. printing unknown
fields), use `TextEncoder` / `TextDecoder` directly:

```rust,ignore
use buffa::text::{TextEncoder, TextFormat};

let mut out = String::new();
let mut enc = TextEncoder::new_pretty(&mut out)
    .emit_unknown(true);  // print unknown fields by number (debug-only)
msg.encode_text(&mut enc)?;
```

`Any` expansion (`[type.googleapis.com/pkg.Type] { ... }`) and the
`[pkg.ext] { ... }` extension bracket syntax both consult the `TypeRegistry`
— see [Extensions](#extensions-custom-options). If you already call
`register_types`, text format picks up those types alongside JSON. A repeated
message or group extension prints one `[pkg.ext] { ... }` entry per element and
also parses `[pkg.ext]: [{ ... }, { ... }]`. The `json` and `text` features are
independently enableable.

The `text` feature is zero-dependency and fully `no_std` + `alloc`.

## Well-known types reference

The `buffa-types` crate provides pre-generated types for Google's well-known proto files:

| Type | Proto | Rust |
|------|-------|------|
| Timestamp | `google.protobuf.Timestamp` | `buffa_types::google::protobuf::Timestamp` |
| Duration | `google.protobuf.Duration` | `buffa_types::google::protobuf::Duration` |
| Any | `google.protobuf.Any` | `buffa_types::google::protobuf::Any` |
| Struct | `google.protobuf.Struct` | `buffa_types::google::protobuf::Struct` |
| Value | `google.protobuf.Value` | `buffa_types::google::protobuf::Value` |
| ListValue | `google.protobuf.ListValue` | `buffa_types::google::protobuf::ListValue` |
| FieldMask | `google.protobuf.FieldMask` | `buffa_types::google::protobuf::FieldMask` |
| Empty | `google.protobuf.Empty` | `buffa_types::google::protobuf::Empty` |
| Wrappers | `google.protobuf.*Value` | `buffa_types::google::protobuf::Int32Value`, etc. |
| Api | `google.protobuf.Api` | `buffa_types::google::protobuf::Api` |
| Type | `google.protobuf.Type` | `buffa_types::google::protobuf::Type` |
| Enum | `google.protobuf.Enum` | `buffa_types::google::protobuf::Enum` |
| SourceContext | `google.protobuf.SourceContext` | `buffa_types::google::protobuf::SourceContext` |

`Api`, `Type`, `Enum`, `SourceContext` and the messages they contain (`Method`, `Mixin`, `Field`, `EnumValue`, `Option`) implement the binary, view, and text codecs but not `Serialize`/`Deserialize`. A message that embeds one of them under `json = true` fails to compile with `the trait bound Api: Serialize is not satisfied`; map the type to your own generated copy with `extern_path` if you need JSON for it.

Import well-known types by name (`use buffa_types::google::protobuf::Timestamp;`) rather than with a glob. `type.proto` defines a message named `Option`, so `use buffa_types::google::protobuf::*;` brings a struct `Option` into scope that shadows the prelude's `core::option::Option` and turns every `Option<T>` in that module into `error[E0107]: struct takes 0 generic arguments`. The name is kept as protoc, prost-types and protobuf-go keep it, because the proto-path-to-Rust-path mapping that `extern_path` relies on has no room for a rename; generated code is unaffected since it always spells `::core::option::Option`.

### Timestamp and Duration

With the `std` feature, `Timestamp` converts to/from `std::time::SystemTime`:

```rust,ignore
use buffa_types::google::protobuf::Timestamp;

// From SystemTime
let ts = Timestamp::now();
let ts = Timestamp::from(std::time::SystemTime::now());

// To SystemTime
let time: std::time::SystemTime = ts.try_into()?;

// From components
let ts = Timestamp::from_unix(1_700_000_000, 500_000_000);
let ts = Timestamp::from_unix_secs(1_700_000_000);
```

`Duration` converts to/from `core::time::Duration`, including without the `std` feature. `std::time::Duration` is the same type, so the conversions also accept it:

```rust,ignore
use buffa_types::google::protobuf::Duration;
use core::time::Duration as CoreDuration;

let duration = Duration::from(CoreDuration::new(3, 500_000_000));
let time: CoreDuration = duration.try_into()?;
```

The conversions out of `Timestamp` and `Duration` also accept a reference, so a message you still need is not consumed. This includes the conversions `buffa-types` provides behind its `chrono` and `jiff` features. The numeric and `bool` wrappers (`Int32Value`, `Int64Value`, `UInt32Value`, `UInt64Value`, `FloatValue`, `DoubleValue`, `BoolValue`) convert to their primitive from a reference in the same way, as in `i32::from(&wrapper)`. `StringValue` and `BytesValue` convert by value only, since a conversion from a reference would clone. A message-typed field is a `MessageField`; `as_option()` borrows its value:

```rust,ignore
let created: Option<std::time::SystemTime> = event
    .created_at
    .as_option()
    .map(std::time::SystemTime::try_from)
    .transpose()?;
```

### Any

Pack and unpack messages into `Any`:

```rust,ignore
use buffa_types::google::protobuf::Any;

// Pack with the generated type URL
let any = Any::pack_message(&my_message);

// Check type
if any.is_message::<MyMessage>() { /* ... */ }

// Unpack: `None` when the `Any` holds another type
let msg: Option<MyMessage> = any.unpack_message::<MyMessage>()?;

// A custom URL prefix: the typed helpers compare only the message name
let custom_any = Any::pack(&my_message, "custom.example/v1/my.package.MyMessage");
let msg: Option<MyMessage> = custom_any.unpack_message::<MyMessage>()?;
```

`Any::pack` and `Any::pack_message` panic on a message over the 2 GiB protobuf
limit; `Any::try_pack` and `Any::try_pack_message` return
`Err(EncodeError::MessageTooLarge)` instead.

`is_message` and `unpack_message` compare the fully-qualified message name
after the last `/` of the URL with `MessageName::FULL_NAME`, so they accept any
prefix. `type_name()` returns that name; for a name known only at run time,
write `any.type_name() == Some(name)`. `is_type` and `unpack_if` take a URL and
compare the whole of it, prefix included.

`any.proto` says that a type URL contains at least one `/`, and `pack_message`
and `try_pack_message` write one; `pack` and `try_pack` store the string you
pass. A `type_url` that is only a full name, such as
`my.package.MyMessage`, is read as that name: `type_name()` returns it, and
`is_message` and `unpack_message` match it. protobuf-go and Python read such
an `Any` the same way; C++ and Java do not match it to a message.

JSON and text format write an `Any` with the fields of the packed message
expanded: `{"@type": "type.googleapis.com/my.package.MyMessage", "name": "x"}`
in JSON, and `[type.googleapis.com/my.package.MyMessage] { name: "x" }` in
text. Expanding needs the message type, so both formats look the URL up in the
`TypeRegistry`. Register each generated package with its
`__buffa::register_types` function and the well-known types with
`buffa_types::register_wkt_types`. Then install the registry with
`set_type_registry`. The setup code is under
[Extensions](#extensions-custom-options).

The lookup checks the exact URL first. If that URL is not registered, the
lookup uses the message name after the last `/`. So a type registered under
one prefix is found under any other. The lookup does not rewrite `type_url`:
the `Any` keeps the URL it was given.

JSON also resolves a bare full name: `{"@type": "my.package.MyMessage", "name":
"x"}` parses when `my.package.MyMessage` has a JSON entry in the registry, and
an `Any` with that `type_url` is written in the same form. A bare name with no
JSON entry is a parse error, even in the base64 form described below, which is
read only for an `@type` that contains a `/`. To reject every `@type` without a
`/` when parsing, as C++ and Java do, set `strict_any_type_urls`:

```rust,ignore
use buffa::json::{JsonParseOptions, with_json_parse_options};

let opts = JsonParseOptions::new().strict_any_type_urls(true);
let msg = with_json_parse_options(&opts, || serde_json::from_str::<MyMsg>(json))?;
```

`DynamicMessageSeed::strict_any_type_urls` is the same setting for a
`DynamicMessage`; `JsonParseOptions` does not cover one. Text format does not
resolve a bare name to a registered message, because
`[my.package.MyMessage] { ... }` is the syntax of an extension field: such an
`Any` is written with its `type_url` and `value` fields.

For a type with no JSON entry in the registry, buffa writes
`{"@type": "...", "value": "<base64>"}`: the encoded message as base64 under
`value`. That form is specific to buffa; other protobuf implementations report
an error for a type they cannot resolve. A well-known type with its own JSON
mapping also has a `value` key in its expanded form, holding the mapped JSON.

Parsing a type with no JSON entry accepts the base64 form only. A missing or
`null` `value` is an empty payload, and a string `value` that is valid base64
is always taken as the encoded message. A `value` of another JSON type, a
string that is not base64, and any key other than `@type` and `value` are
errors that name the type URL and say `has no JSON entry in the type registry`
or `no type registry is installed`. This holds whether or not the surrounding
message ignores unknown JSON keys, and no parse option turns it off, so one
`Any` of an unregistered type in expanded form fails the whole parse: an entry
of a type you did not register in `google.rpc.Status.details`, for example.
Register every message type the input can carry in an `Any`.

### Value and Struct

Ergonomic builders for dynamic JSON-like values:

```rust,ignore
use buffa_types::{Value, Struct, ListValue};

let val = Value::from("hello");
let val = Value::from(42.0);
let val = Value::from(true);
let val = Value::null();

let list = ListValue::from_values(vec![
    Value::from(1.0),
    Value::from("two"),
]);

let obj = Struct::from_fields([
    ("name", Value::from("Alice")),
    ("age", Value::from(30.0)),
]);
```

`Value::default()` has no kind set, which `struct.proto` defines as an error. It encodes to zero bytes, and JSON serialization of it fails, also when it is an element of a `ListValue` or a field of a `Struct`. Use `Value::null()` for a JSON `null`. A `Value` decoded from binary can have no kind too: an empty payload, or one written with a kind that this version of `struct.proto` lacks. Serializing a decoded message to JSON returns an error for such a value.

## `no_std` usage

Buffa works without `std` (requires `alloc`):

```sh
cargo add buffa --no-default-features
cargo add buffa-types --no-default-features
```

In `no_std` mode:

- Map fields use `hashbrown::HashMap` instead of `std::collections::HashMap`
- `Timestamp` conversions to/from `std::time::SystemTime` are unavailable; `Duration` conversions to/from `core::time::Duration` remain available
- Scoped [`with_json_parse_options`] is unavailable (requires thread-local); use [`set_global_json_parse_options`] to set options process-wide once at startup. The options cannot vary between individual parse calls. The `buffa::json` module docs list how `ignore_unknown_enum_values` treats each field shape.
- JSON serialization via serde works fully (both `serde` and `serde_json` support `no_std` + `alloc`)

[`with_json_parse_options`]: https://docs.rs/buffa/latest/buffa/json/fn.with_json_parse_options.html
[`set_global_json_parse_options`]: https://docs.rs/buffa/latest/buffa/json/fn.set_global_json_parse_options.html

## Proto2 support

Buffa supports proto2 with these semantics:

- **`optional` scalars** → `Option<T>` (explicit presence)
- **`required` scalars** → bare `T` (always encoded, no default suppression)
- **`repeated`** → `Vec<T>` (unpacked by default, unlike proto3)
- **Closed enums** → bare `E` type (not `EnumValue<E>`); unknown wire values are routed to `unknown_fields`
- **Custom defaults** → custom `Default` impl using `[default = ...]` values
- **Extensions** → fully supported — see [Extensions (custom options)](#extensions-custom-options) below
- **Groups** → fully supported (both generated types and StartGroup/EndGroup wire format). Group types are emitted as nested message structs with `MessageField<GroupName>` fields, exactly like regular message fields.

## Extensions (custom options)

> **Runnable example:** [`examples/envelope/`](../examples/envelope/) —
> a standalone crate demonstrating binary get/set/has/clear, `[default = ...]`,
> `"[pkg.ext]"` JSON keys via `TypeRegistry`, and the extendee identity check.
> Run with `cargo run --manifest-path examples/envelope/Cargo.toml`.

Extensions are how protobuf attaches custom metadata to descriptor options —
`(buf.validate.field)`, `(google.api.http)`, `(grpc.gateway.protoc_gen_openapiv2.options.openapiv2_schema)`,
and so on. They're declared with `extend <OptionsType> { ... }` and attached
in proto source as `[(my.option) = {...}]`.

A common misconception: editions did not remove extensions. Proto3 removed
*general-purpose* message extensions (extending arbitrary user messages) in
favor of `google.protobuf.Any`, but `descriptor.proto` still declares
`extensions 1000 to max;` on every `*Options` message. Custom options remain
the sanctioned use of `extend` across proto2, proto3, and editions.

### Generated code

For each `extend` declaration, codegen emits a `pub const` extension descriptor under `pkg::__buffa::ext::`:

```proto
// buf/validate/validate.proto
extend google.protobuf.FieldOptions {
  optional FieldRules field = 1159;
}
```

```rust,ignore
// Generated at buf_validate::__buffa::ext::FIELD — users never write this by hand
pub const FIELD: buffa::Extension<buffa::extension::codecs::MessageCodec<FieldRules>>
    = buffa::Extension::new(1159, "google.protobuf.FieldOptions");
```

The codec type (`MessageCodec<FieldRules>`) is a zero-sized marker carrying
only type-level information. You never name it — type inference flows from the
`const` to the call site.

### Reading and writing

The extendee message implements `ExtensionSet`:

```rust,ignore
use buffa::ExtensionSet;
use buf_validate::__buffa::ext::FIELD;

// A FieldDescriptorProto from some parsed schema
let field: &FieldDescriptorProto = /* ... */;

// Read: Option<T> for singular extensions, Vec<T> for repeated
let rules: Option<FieldRules> = field.options.extension(&FIELD);

// Presence test (fast — checks for the tag, doesn't decode)
if field.options.has_extension(&FIELD) { /* ... */ }

// Write (replaces any prior value)
field_opts.set_extension(&FIELD, my_rules);

// Clear
field_opts.clear_extension(&FIELD);
```

`extension()` ignores the `DecodeOptions` that decoded the extendee, and it has
no error channel. The element-memory limit of a message or group extension is 32
bytes for each encoded byte, but at least `DEFAULT_ELEMENT_MEMORY_LIMIT` (32
MiB) and at most 256 MiB. A singular extension over the limit reads as `None`. A repeated one is
charged each element's `size_of` and stops at the first element that does not
fit, so the `Vec<T>` can be shorter than the list on the wire. To get an error
for a value over the element-memory, recursion or unknown-field limit, or to
change these limits, use `extension_with_options()`:

```rust,ignore
// This schema is trusted, so its options need no memory limit.
let options = DecodeOptions::new().with_element_memory_limit(usize::MAX);
let rules = field.options.extension_with_options(&FIELD, &options)?;
```

It applies the limits as given and does not raise them for large records, so
`DecodeOptions::new()` can reject a value that `extension()` returns whole.

Message-typed extension values are encoded on `set`, which can fail.
`try_set_extension()` then returns one of these errors and leaves the extendee
unchanged, and `set_extension()` panics:

- `EncodeError::MessageTooLarge`: the value's encoded size exceeds the 2 GiB
  protobuf limit.
- `EncodeError::InvalidGroup`: a group-encoded value has 1,000,000 field
  records or more, or groups nested 100 levels deep or more. A decoder with the
  default limits could not read it back.

Scalar-typed extensions cannot fail.

### Extendee identity check

The accessors that read, write or clear an extension (`extension()`,
`extension_with_options()`, `extension_or_default()`, `set_extension()`,
`try_set_extension()` and `clear_extension()`; the `buffa::extension` module
docs keep the list under "Panics") **panic** if you pass an extension declared for a different message
— for example, passing a message-level option to a field-level options struct:

```rust,ignore
// (buf.validate.message) extends MessageOptions, not FieldOptions — this
// is a bug in the caller. Panics with a clear message.
let _ = field.options.extension(&buf_validate::__buffa::ext::MESSAGE);
```

This matches protobuf-go (which panics) and protobuf-es (which throws).
`has_extension()` returns `false` gracefully instead of panicking, since
"is this extension set here" has a legitimate answer (`false`) even when
the extension can't extend here.

If you declare an extension by hand, `Extension::new` and
`Extension::with_default` panic when the field number is 0 or greater than
`i32::MAX`. Both are `const fn`, so in a `const` item the panic is a compile
error. Generated extension constants always have a valid number.

### Proto2 `[default = ...]`

Proto2 extension declarations can carry a default value:

```proto
extend MyOptions {
  optional int32 retry_count = 50001 [default = 3];
}
```

`extension_or_default()` returns the declared default when the extension is
absent. `extension()` still returns `None` — presence is distinguishable:

```rust,ignore
use my_pkg::__buffa::ext::RETRY_COUNT;

let retries: i32 = opts.extension_or_default(&RETRY_COUNT);  // 3 if unset
let explicit: Option<i32> = opts.extension(&RETRY_COUNT);    // None if unset
```

### JSON: `"[pkg.ext]"` keys

Proto3 JSON represents extensions with bracketed fully-qualified keys:
`{"[buf.validate.field]": {...}}`. Serializing and deserializing these
requires a populated `TypeRegistry` so serde knows which `"[...]"` keys
belong to which extendee and how to encode them.

Setup (once, at startup):

```rust,ignore
use buffa::type_registry::{TypeRegistry, set_type_registry};

let mut reg = TypeRegistry::new();
// Codegen emits one register_types per package under __buffa; covers Any
// types AND extensions, for both JSON and text:
my_pkg::__buffa::register_types(&mut reg);
buf_validate::__buffa::register_types(&mut reg);
set_type_registry(reg);
```

After setup, `serde_json::to_string(&msg)` and `serde_json::from_str(...)`
handle `"[...]"` keys transparently.

Unregistered `"[...]"` keys are silently dropped on parse by default — this
matches buffa's pre-0.3 behavior for all unknown JSON keys, so upgrading
doesn't break callers whose upstream sends extensions they don't use. To
error instead:

```rust,ignore
use buffa::json::{JsonParseOptions, with_json_parse_options};

let opts = JsonParseOptions::new().strict_extension_keys(true);
let msg = with_json_parse_options(&opts, || serde_json::from_str::<MyMsg>(json))?;
```

`strict_extension_keys` covers `"[...]"` keys only. Ordinary unknown field
names are governed by the codegen-time
[`deny_unknown_json_fields`](#unknown-fields-in-json) instead; that section
also says what happens to `"[...]"` keys on a message generated with
unknown-field preservation off.

### MessageSet

`option message_set_wire_format = true` is a legacy Google-internal wire
format (it predates `extensions` ranges). Codegen errors on it by default.
If you genuinely need it — typically because an upstream dependency uses
it — enable support explicitly:

```rust,ignore
// build.rs
buffa_build::Config::new()
    .allow_message_set(true)
    // ...
```

Neither protobuf-go nor protobuf-es supports MessageSet by default (go hides
it behind `-tags protolegacy`; es has no runtime code for it). Most users
will never encounter this.

### Caching

`extension()` decodes from unknown-field storage on every call — there is no
internal cache. If you read the same extension repeatedly (e.g. in a loop
over many descriptors), hoist the call:

```rust,ignore
let rules = field.options.extension(&FIELD);  // decode once
for constraint in &rules.as_ref().map(|r| &r.constraints).unwrap_or_default() {
    // ...
}
```

## Runtime reflection

Reflection lets code work with messages it has no generated types for — a CEL
evaluator, a transcoding gateway, a schema-registry tool, or a generic
interceptor reading fields by descriptor. buffa's reflection support lives in
`buffa-descriptor` behind the `reflect` feature and has two halves: a runtime
half (`DescriptorPool` + `DynamicMessage`) that needs no generated code at
all, and a generated-code half (`generate_reflection` / `reflect_mode`) that
lets generated types hand out the same reflective interface.

```sh
cargo add buffa-descriptor --features reflect   # use --features reflect,json for JSON
```

### Loading descriptors: `DescriptorPool`

A `DescriptorPool` is built from a compiled `FileDescriptorSet` — the output
of `protoc --descriptor_set_out`, `buf build -o set.binpb`, a schema
registry, or a gRPC server-reflection peer:

```rust,ignore
use std::sync::Arc;
use buffa_descriptor::DescriptorPool;

let pool = Arc::new(DescriptorPool::decode(&descriptor_set_bytes)?);

let person = pool.message_by_name("my.pkg.Person").expect("registered");
for field in person.fields() {
    println!("{} = field {}", field.name(), field.number());
}
```

The input is treated as untrusted: a malformed or inconsistent descriptor set
returns a `PoolError` rather than panicking. The pool links and
feature-resolves every descriptor up front (`MessageDescriptor`,
`FieldDescriptor`, `EnumDescriptor`, `ServiceDescriptor`, …), exposes
extensions (`extension_by_name`, `extensions_of`), and retains the raw
`FileDescriptorProto`s with a symbol index (`file_by_name`,
`file_containing_symbol`) — the two lookups gRPC server reflection needs.

Linking follows protoc's import rules: a file may reference types from
itself, the files in its `dependency` list, and anything those re-export
through `import public`; a reference to a type in any other file is
`PoolError::TypeNotImported`, even when that file is in the same set. Sets
produced with `protoc --include_imports` or `buf build` always satisfy this.
A hand-built `FileDescriptorProto` that names types from another file must
list that file in `dependency`. A `dependency` entry that is absent from the
pool is tolerated as long as nothing it defines is referenced, so sets that
strip option-only imports (`google/api/annotations.proto`) still load. Both
rules are adjustable through `LinkOptions`:

```rust,ignore
use buffa_descriptor::{DescriptorPool, LinkOptions};

// Pre-0.10 behaviour: resolve every type name across the whole pool.
let pool = DescriptorPool::decode_with_link_options(
    &descriptor_set_bytes,
    &buffa::DecodeOptions::new(),
    LinkOptions::new().with_import_visibility(false),
)?;
// Or reject an absent import outright: `.with_required_dependencies(true)`.
```

### Dynamic messages

`DynamicMessage` encodes and decodes any message by descriptor, with the same
unknown-field preservation as generated types:

```rust,ignore
use buffa_descriptor::DynamicMessage;

let idx = pool.message_index("my.pkg.Person").expect("registered");

// Binary, by descriptor
let msg = DynamicMessage::decode(pool.clone(), idx, &wire_bytes)?;
let name = msg.field_by_number(1);          // Option<&Value>
let bytes = msg.encode_to_vec();

// proto3 canonical JSON (requires the `json` feature)
let from_json = DynamicMessage::from_json(pool.clone(), idx, r#"{"name":"alice"}"#)?;
let json = msg.to_json()?;

// From a generated message, resolving the descriptor by the type's full name
let person_msg = my_pkg::Person {
    name: "alice".into(),
    ..Default::default()
};
let bridged = DynamicMessage::try_from_message(&person_msg, pool.clone())?;
```

Beyond plain encode/decode, `DynamicMessage` covers the rest of the
reflection surface:

- **In-place mutation** — `field_mut(&FieldDescriptor)` /
  `field_by_number_mut(u32)` return `Option<&mut Value>`, so an interceptor
  can redact or rewrite a field at any nesting depth without a
  read-clone-set-back dance. They don't reach
  [undecoded fields](#undecoded-fields).
- **Lenient JSON** — `from_json_ignoring_unknown` discards unknown JSON keys
  (recursively, including inside `Any`); the strict form rejects them, and
  both reject duplicate keys per the proto3 JSON spec.
- **Bounded JSON parsing** — `from_json` limits the repeated elements and map
  entries it builds (32 MiB by default), and
  `from_json_with_element_memory_limit` parses with another limit; see
  [what the limits bound](#what-these-limits-do-and-do-not-bound).
- **`Any`** — `pack_any()` / `unpack_any()` resolve `type_url`s against the
  pool.
- **Extensions** — extension fields are decoded, encoded, and carried in JSON
  as `"[pkg.ext]"` keys.
- **Custom options** — `options()` on every linked descriptor returns the raw
  options message; `DynamicMessage::from_options(pool, opts)` re-reads it
  reflectively so extension-defined custom options are reachable by
  descriptor.
- **Bridging** — `try_from_message` / `to_message` convert between a
  `DynamicMessage` and any generated type with the same descriptor;
  `try_from_message` resolves the descriptor from the type's `MessageName`
  and returns a `BridgeError` when the pool lacks the type or the encoded
  bytes fail to decode against its descriptor
  (`try_from_message_with_index` is the same with an index). `from_message`
  doesn't return an error: it keeps a field that doesn't decode against the
  descriptor as an unknown field (see
  [undecoded fields](#undecoded-fields)).

#### Undecoded fields

`to_dynamic()`, `from_message` and, in bridge mode, `reflect()` on a generated message keep a field that the reflective decoder can't read as an unknown field. A peer can send one: a `string` that isn't UTF-8 under `strict_utf8_mapping`, a malformed extension, or messages nested more than 100 levels deep. The generated type can still give your code its value, so a check or a redaction that works by reflection would miss it. Reject such a message before the check:

```rust,ignore
let snapshot = msg.reflect().to_dynamic();
if snapshot.has_undecoded_fields() {
    return Err(/* reject the message */);
}
```

`has_undecoded_fields()` looks at every message in the snapshot. It is also `true` if a later value replaced one that didn't decode. `try_from_message` also returns an error for these messages. Setting or clearing a field drops what was kept of it, so the old value is not sent on. Changing a value in place through `field_mut` doesn't.

### Reflecting generated types

Generated types can hand out the same reflective interface. Enable it in
`build.rs` with `generate_reflection(true)` (or the `reflection=true` plugin
option), and pick the implementation strategy with `reflect_mode` if you need
to:

```rust,ignore
buffa_build::Config::new()
    .generate_reflection(true)   // ReflectMode::VTable
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .compile()?;
```

- **`ReflectMode::VTable`** (what `generate_reflection(true)` selects) —
  codegen emits `impl ReflectMessage` for each owned struct and view type, so
  `foo.reflect()` borrows `foo` in place: no encode/decode round-trip, no
  per-field allocation. Reflecting a decoded view this way is several times
  faster than the bridge — see the [README's reflection
  benchmarks](../README.md#reflection). With views disabled, only the owned
  impls are emitted.
- **`ReflectMode::Bridge`** — `foo.reflect()` re-encodes the message and
  decodes the bytes into a `DynamicMessage`. Smaller generated code, one
  round-trip plus an allocation per call.
- **`ReflectMode::Off`** — no reflection (the default).

The call site is identical in either mode — `Reflectable::reflect()` returns
a handle that dereferences to `&dyn ReflectMessage`:

```rust,ignore
use buffa_descriptor::{Reflectable, ReflectMessage};

let person = Person { name: "alice".into(), id: 42, ..Default::default() };

let handle = person.reflect();                 // borrows `person` in vtable mode
let descriptor = handle.message_descriptor();
handle.for_each_set(&mut |field, value| {
    println!("{} = {value:?}", field.name());
});
let id = handle.get(descriptor.field_by_name("id").unwrap());
```

Either mode embeds a `FileDescriptorSet` in the generated code and exposes a
lazily-built pool as `your_pkg::descriptor_pool()`, so the descriptors used
by `reflect()` are always the ones the code was generated from. The raw bytes
are also re-exported as `your_pkg::FILE_DESCRIPTOR_SET_BYTES` — useful for
shipping the schema over the wire to a peer that decodes with
`DynamicMessage`. Two caveats about the embedded set: it covers the **whole
codegen run** (every package plus transitive imports, not just
`your_pkg`), and it has `source_code_info` stripped — the runtime pool never
reads source info, and keeping it can multiply the embedded bytes an order of
magnitude (14x for the comment-heavy well-known-types package). If you need
proto comments at runtime, or a set scoped to specific files, build a
descriptor set directly with `protoc --include_source_info` or `buf build`.

Because the embedded set covers the whole codegen run, a multi-package run
duplicates the same bytes once per package — for large proto trees that
duplication dominates crate size. **`shared_descriptor_pool`** embeds the set
once instead: a single `__buffa_fds` module at the module-tree root holds the
one `FILE_DESCRIPTOR_SET_BYTES` copy and the one lazily-built pool, and every
package's `descriptor_pool()` / `FILE_DESCRIPTOR_SET_BYTES` delegates to it —
the per-package API is unchanged, but all packages observe the same pool
instance, which also lets `DynamicMessage` values from different packages be
compared and composed (those operations require one pool). From `build.rs`,
enable it with `.shared_descriptor_pool(true)` (requires `.include_file(...)`
and reflection; the descriptor set is written as a `*.descriptor_set.binpb`
sidecar and `include_bytes!`-d, so commit the sidecar alongside a checked-in
`out_dir`, and mark it `binary` in `.gitattributes`). Consume the tree through
the include file: each package delegates to the shared root by a fixed number
of `super::` hops, so `include_proto!` per package does not compile in this
mode, and two shared-pool `compile()` calls need separate enclosing modules.
On the plugin path, pass `shared_descriptor_pool=true` to both
`protoc-gen-buffa` and `protoc-gen-buffa-packaging` (see
[Remote plugin](#remote-plugin-only-no-local-install) for the `buf.gen.yaml`
shape and the combinations that path cannot support); the packaging plugin
embeds the set inline in `mod.rs`, since the plugin protocol carries only
text. Packages generated with the option *off* silently keep building their
own separate pools — set it uniformly across a tree.

Two Cargo notes:

- The consuming crate must depend on `buffa-descriptor` with the `reflect`
  feature, and generated reflection requires `std` (the embedded pool sits
  behind a `std::sync::OnceLock`).
- Messages that embed well-known types reflect end to end when `buffa-types`
  is built with its `reflect` feature. Under vtable reflection (what
  `generate_reflection(true)` selects), a custom
  [string/bytes representation](#string-and-bytes-field-representations) used as
  a `repeated` element or as a `map` key or value gets its `ReflectElement` (or,
  for a `string` map key, `ReflectMapKey`) impl emitted by codegen and so must
  be a crate-local type (the orphan rule forbids it for a foreign type); bridge
  reflection and singular/optional/oneof uses need nothing extra.

For the cost of reflection relative to the generated codec — and when to
prefer views instead — see the [README's reflection
section](../README.md#reflection).

## Editions support

Buffa treats proto2 and proto3 as feature presets over the editions model. The code generator reads resolved edition features directly from the `FileDescriptorProto` produced by `protoc`, so there is one code path parameterized by features rather than separate proto2/proto3 branches.

Editions 2023 and 2024 are supported. The relevant features are:

| Feature | Values |
|---------|--------|
| `field_presence` | `EXPLICIT`, `IMPLICIT`, `LEGACY_REQUIRED` |
| `enum_type` | `OPEN`, `CLOSED` |
| `repeated_field_encoding` | `PACKED`, `EXPANDED` |
| `utf8_validation` | `VERIFY`, `NONE` |
| `message_encoding` | `LENGTH_PREFIXED`, `DELIMITED` |
| `json_format` | `ALLOW`, `LEGACY_BEST_EFFORT` |

### Skipping UTF-8 validation

By default, buffa emits `String` / `&str` for all string fields and validates
UTF-8 on decode — regardless of the proto `utf8_validation` feature. This is
stricter than proto2 requires (proto2's default is `NONE`) but matches
ecosystem expectations and keeps the API ergonomic.

For performance-sensitive code where UTF-8 validation is a measurable cost
(it can be 10%+ of decode CPU for string-heavy messages), enable
`.strict_utf8_mapping(true)`. String fields with `utf8_validation = NONE` then
become `Vec<u8>` / `&[u8]` — the only sound Rust type when bytes may not be
valid UTF-8. The caller explicitly decides at each use site:

```rust,ignore
// proto (editions):
//   string raw_name = 1 [features.utf8_validation = NONE];
//   string validated_name = 2;  // default: VERIFY

let msg = MyMessageView::decode_view(&bytes)?;

// validated_name is &str — already checked:
let s: &str = msg.validated_name;

// raw_name is &[u8] — caller chooses:
let s = std::str::from_utf8(msg.raw_name)?;  // checked (same cost as VERIFY)
// SAFETY: sender is our own trusted service, always valid UTF-8.
let s = unsafe { std::str::from_utf8_unchecked(msg.raw_name) };  // fast path
```

**Proto2 warning:** proto2's default `utf8_validation` is `NONE`, so enabling
strict mapping turns ALL proto2 string fields into `Vec<u8>`. Only enable for
new code or editions projects where you control which fields opt into `NONE`.

**JSON encoding:** when strict mapping normalizes a field to bytes, JSON
serialization uses base64 (the proto3 JSON encoding for `bytes`), not a JSON
string. If you need JSON interop with other protobuf implementations that
expect string fields to be JSON strings, keep `strict_utf8_mapping` disabled
for those fields (or use `VERIFY`).

## Unknown field preservation

By default, buffa preserves fields that aren't recognized by the current schema. This is important for:

- **Proxy/middleware** use cases where messages pass through services with different schema versions
- **Round-trip fidelity** — decode and re-encode without data loss

Unknown fields are stored in the `__buffa_unknown_fields` field on every generated struct.

This is about the binary wire format. Unknown *keys* in JSON are a separate question — they are ignored rather than preserved, and rejecting them is opt-in; see [Unknown fields in JSON](#unknown-fields-in-json).

### Disabling preservation

To disable (omits the `UnknownFields` field from generated structs entirely):

```rust,ignore
buffa_build::Config::new()
    .preserve_unknown_fields(false)
    // ...
```

**This is mostly a memory optimization**: **24 bytes/message** for the omitted
`Vec` header, plus one pointer per view. When no unknown fields appear on the
wire — the common case for schema-aligned services — no per-field work happens
either way, because the unknown-field branch never fires. Carrying the handle
still shapes how the compiler moves the view, though, which costs view-decode
throughput on message-dense shapes. Disabling is what removes the field
outright, and it is the lever for a hot view-decode path.

A view struct whose fields do not borrow the decode buffer itself carries a `#[doc(hidden)] __buffa_phantom: PhantomData<&'a ()>` marker so that its lifetime parameter is used non-recursively. That is an all-scalar message and, in eager views, a message whose fields reach `'a` solely through another view (a self-reference, a `oneof` of messages, or two messages that reference each other); a lazy view's message field borrows the buffer itself and needs no marker. The marker is zero-sized and absent from serialized output, but it is a public field, so construct or destructure such a view with `..Default::default()` rather than exhaustively.

Leave preservation enabled unless you are memory-constrained (embedded / `no_std`
targets) or maintain large in-memory collections of small messages where struct
size dominates cache footprint. "I don't need round-trip fidelity" alone is not a
strong reason to disable it.

### Path-scoped re-enable

When the global flag is off, `.preserve_unknown_fields_in` (plugin:
`unknown_fields_in=<path>`, repeatable) turns preservation back on for the
matching messages, at the cost of that message's `__buffa_unknown_fields`
field. Paths use the same proto-segment prefix rules as `unbox_oneof_in`, and
`"."` matches everything.

```rust,ignore
buffa_build::Config::new()
    .preserve_unknown_fields(false)
    .preserve_unknown_fields_in(&[".wa.CallLogRecord", ".wa.SyncdMutation"])
    // ...
```

- A rule covers the message it names **and every message nested inside it**:
  `.wa.CallLogRecord` also covers `.wa.CallLogRecord.Participant`. A rule
  naming a nested message does not cover its enclosing message.
- Rules are enable-only and independent of the order of the
  `.preserve_unknown_fields(...)` call. The builder cannot exclude a nested
  message from a rule that names its parent; `CodeGenConfig` accepts disabling
  entries, and the last matching entry wins.
- Preservation is per message *type*, not per value graph. A preserved
  message's sub-messages keep their own unknown fields only if their types are
  covered too, so list every type on the re-encode path.
- A message that does not preserve unknown fields has no
  `__buffa_unknown_fields` and also loses what is built on it: the
  `ExtensionSet` impl (`extension()` / `set_extension()` / `has_extension()`),
  `ReflectMessage::unknown_fields`, extension round-tripping through textproto,
  and `[ext]` keys in JSON.
- A rule that matches no generated message (a typo, a field path, a package
  mapped through `extern_path`) produces a build warning.

### Unexpected wire types

A known field that arrives with an unexpected wire type is an unknown field, and
the real field keeps its default or an earlier value. Without preservation,
nothing shows that another value was sent. To get an error instead:

```rust,ignore
buffa_build::Config::new()
    .preserve_unknown_fields(false)
    .reject_wire_type_mismatch(true)
    // ...
```

The option also works with preservation on. It applies to the messages, views and
lazy views that you generate with it, and keeps them on the unrolled codec.
Extensions aren't checked, and neither are the well-known types and
`DynamicMessage`.

## Custom type implementations

Sometimes you want a custom Rust representation for a type that's defined in a `.proto` file — for example, mapping a proto `Duration` to `std::time::Duration` instead of the generated struct, or adding validation logic to a message's decode path.

The approach:

1. **Implement `buffa::Message` by hand** for your custom type, matching the wire format defined in the `.proto` file.
2. **Use `extern_path`** in consuming crates to tell the codegen to reference your custom type instead of generating one.

This is how `buffa-types` implements well-known types like `Timestamp` and `Duration` with ergonomic Rust APIs.

### Example: mapping a proto Range to `std::ops::Range`

A common pattern is defining range types in proto for pagination, time windows, or numeric bounds:

```protobuf
// common/range.proto
package my.common;

message Int64Range {
  int64 start = 1;
  int64 end = 2;
}
```

The generated code would produce a struct with `start: i64` and `end: i64` fields. But in Rust, it's more natural to work with `std::ops::Range<i64>`. You can implement `Message` on a thin newtype that wraps the standard range type — no `UnknownFields` field needed for a simple leaf message like this:

```rust,ignore
// my-common-protos/src/lib.rs
use std::ops::{Deref, DerefMut};
use buffa::{Message, SizeCache};
use buffa::error::DecodeError;

/// A protobuf `Int64Range` backed by `std::ops::Range<i64>`.
///
/// Derefs to `Range<i64>` for direct use with iterators, contains,
/// and other range operations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Int64Range {
    inner: std::ops::Range<i64>,
}

impl Int64Range {
    pub fn new(range: std::ops::Range<i64>) -> Self {
        Self { inner: range }
    }
}

impl Deref for Int64Range {
    type Target = std::ops::Range<i64>;
    fn deref(&self) -> &Self::Target { &self.inner }
}

impl DerefMut for Int64Range {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.inner }
}

impl From<std::ops::Range<i64>> for Int64Range {
    fn from(r: std::ops::Range<i64>) -> Self { Self::new(r) }
}

impl From<Int64Range> for std::ops::Range<i64> {
    fn from(r: Int64Range) -> Self { r.inner }
}

impl Message for Int64Range {
    fn compute_size(&self, _cache: &mut SizeCache) -> u32 {
        // Leaf message (no nested message fields), so the cache is unused.
        // For a type with a nested message field `m`, the pattern is:
        //   let slot = cache.reserve();
        //   let inner = self.m.compute_size(cache);
        //   cache.set(slot, inner);
        //
        // Accumulate in u64 and saturate at return — the same pattern
        // generated code uses — so an over-limit message surfaces at the
        // encode entry points' 2 GiB check instead of wrapping silently.
        let mut size = 0u64;
        if self.inner.start != 0 {
            size += 1 + buffa::types::int64_encoded_len(self.inner.start) as u64;
        }
        if self.inner.end != 0 {
            size += 1 + buffa::types::int64_encoded_len(self.inner.end) as u64;
        }
        buffa::saturate_size(size)
    }

    fn write_to(&self, _cache: &mut SizeCache, buf: &mut impl buffa::EncodeSink) {
        if self.inner.start != 0 {
            buffa::encoding::Tag::new(1, buffa::encoding::WireType::Varint)
                .encode(buf);
            buffa::types::encode_int64(self.inner.start, buf);
        }
        if self.inner.end != 0 {
            buffa::encoding::Tag::new(2, buffa::encoding::WireType::Varint)
                .encode(buf);
            buffa::types::encode_int64(self.inner.end, buf);
        }
    }

    fn merge_field(
        &mut self,
        tag: buffa::encoding::Tag,
        buf: &mut impl bytes::Buf,
        _ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        use buffa::encoding::WireType::Varint;
        match (tag.field_number(), tag.wire_type()) {
            (1, Varint) => self.inner.start = buffa::types::decode_int64(buf)?,
            (2, Varint) => self.inner.end = buffa::types::decode_int64(buf)?,
            _ => buffa::encoding::skip_field(tag, buf)?,
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.inner = 0..0;
    }
}

// Expands to a `DefaultInstance` impl backed by a lazily-initialized
// `'static` singleton — the same shape generated code uses.
buffa::impl_default_instance!(Int64Range);
```

Note what's *not* needed:

- **`UnknownFields`** — omitted since this is a simple leaf type where round-trip preservation of unknown fields isn't important. Unknown tags are silently skipped via `skip_field`.
- **Any size-caching field** — sizes live in the external `SizeCache` threaded through `compute_size` / `write_to`. A leaf type like this doesn't touch the cache; types with nested message fields reserve a slot before recursing (see the `compute_size` comment above).
- **`MessageName`** — opt-in. Implement it on your extern-mapped type if you have generic code that dispatches on `T::FULL_NAME`, `T::TYPE_URL`, etc. (event stores, type-erased registries, `Any` packing); otherwise leave it off. The trait has no `Message` supertrait, so it's also implementable on types that don't (or can't) participate in the wire codec:

  ```rust,ignore
  impl buffa::MessageName for Int64Range {
      const PACKAGE: &'static str = "my.common";
      const NAME: &'static str = "Int64Range";
      const FULL_NAME: &'static str = "my.common.Int64Range";
      const TYPE_URL: &'static str = "type.googleapis.com/my.common.Int64Range";
  }
  ```

### View types for custom implementations

When view generation is enabled (the default), the codegen expects a corresponding `FooView<'a>` type for every message type `Foo`. For extern-mapped types, you must provide this.

For scalar-only types like `Int64Range` (no strings, bytes, or sub-messages to borrow), the view type gains nothing — just alias it to the owned type:

```rust,ignore
/// View type alias — Int64Range contains only scalars, so there's
/// nothing to borrow from the input buffer.
pub type Int64RangeView<'a> = Int64Range;
```

For types with string or bytes fields where zero-copy borrowing is valuable, you would implement `MessageView` by hand, following the same pattern as the generated view types. The decode tag loop is a provided method on the trait, so a hand-written view supplies only `decode_view` and the per-field `merge_view_field`; see the `MessageView` trait docs for the canonical shape.

As a field of a generated view, a hand-written view is only ever driven by the generated view's own lifetime-parametric impls, so nothing more is needed. To use it through `OwnedView` *directly* (`OwnedView<Int64RangeView<'static>>`), it must also implement `Debug`, `ViewReborrow` (via `buffa::impl_view_reborrow!(Int64RangeView)`, whose `Reborrowed` type must be `Debug`), and the `unsafe` marker `ViewLifetimeParametric`, whose `# Safety` section states the contract: no impl on the view may keep a borrow of the buffer past the view itself. A scalar-only alias like `Int64RangeView` holds no borrows at all and may be marked on that basis; a borrowing view must keep every impl parametric in `'a`:

```rust,ignore
buffa::impl_view_reborrow!(Int64RangeView);
// SAFETY: `Int64RangeView<'a>` is an alias for an owned struct and holds no
// borrows from the decode buffer, so no impl on it can retain one.
buffa::unsafe_impl_view_lifetime_parametric!(Int64RangeView);
```

The macro takes a type path (`MyView`, `views::MyView`, `::my_crate::MyView`) and expands to `unsafe impl buffa::ViewLifetimeParametric for Int64RangeView<'static> {}`; writing that impl literally is equivalent, except that the macro form is accepted in a crate under `#![forbid(unsafe_code)]`.

Alternatively, pass `.generate_views(false)` in your build config if you don't use views at all.

Then in consuming crates, use `extern_path` to map the proto type:

```rust,ignore
// my-service/build.rs
buffa_build::Config::new()
    .extern_path("my.common", "::my_common_protos")
    .files(&["proto/my_service.proto"])
    .includes(&["proto/"])
    .compile()
    .unwrap();
```

Any field typed as `my.common.Int64Range` in your service proto will now use your custom type. Code that receives the message gets idiomatic Rust ranges:

```rust,ignore
let request = MyRequest::decode_from_slice(&bytes)?;

// Deref gives you Range<i64> directly
for i in request.page_range.clone() {
    // iterate the range
}

if request.page_range.contains(&42) {
    // range operations work directly
}
```

This approach keeps the `.proto` schema as the source of truth for the wire format while giving you full control over the Rust type. Buffa intentionally does not provide `#[derive(Message)]` macros, as defining protobuf types without a `.proto` schema breaks the cross-language contract that makes protobuf valuable.
