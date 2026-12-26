/// Compile a schema twice, with its `package <base>` renamed to `<base>u` and
/// generated with the default unrolled codec, and to `<base>t` and generated
/// with `codec_strategy = Table`, except for the messages in `unrolled` (paths
/// below the package, such as `Hot`), which stay unrolled. A test compares the
/// two codecs on the same schema. `file` names the schema in messages.
fn compile_both_codecs(file: &str, source: &str, base: &str, unrolled: &[&str]) {
    compile_both_codecs_with(file, source, base, unrolled, |config| config);
}

/// [`compile_both_codecs`] with `configure` applied to both builds, for the
/// options that change what the two codecs generate the same way.
fn compile_both_codecs_with(
    file: &str,
    source: &str,
    base: &str,
    unrolled: &[&str],
    configure: fn(buffa_build::Config) -> buffa_build::Config,
) {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let package = format!("package {base};");
    assert!(source.contains(&package), "{file} must declare `{package}`");
    for (suffix, strategy) in [
        ("u", buffa_build::CodecStrategy::Unrolled),
        ("t", buffa_build::CodecStrategy::Table),
    ] {
        let renamed = out.join(format!("{base}{suffix}.proto"));
        std::fs::write(
            &renamed,
            source.replace(&package, &format!("package {base}{suffix};")),
        )
        .expect("write renamed proto");
        let rules: Vec<String> = unrolled
            .iter()
            .map(|path| format!(".{base}{suffix}.{path}"))
            .collect();
        // JSON and text first, so that `configure` can turn either off.
        configure(
            buffa_build::Config::new()
                .generate_json(true)
                .generate_text(true),
        )
        .files(&[renamed])
        .includes(&[&out])
        .codec_strategy(strategy)
        .codec_strategy_in(buffa_build::CodecStrategy::Unrolled, &rules)
        .compile()
        .unwrap_or_else(|e| panic!("buffa_build failed for {file} ({suffix}): {e}"));
    }
}

/// A package `xe` of table messages, and packages `xfu` (unrolled) and `xft`
/// (table) with messages that hold them, generated in their own runs with `xe`
/// mapped to the crate's `xe` module. A table message then holds messages from
/// another crate, whose table it cannot name.
fn compile_extern_children() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let leaf = out.join("xe.proto");
    std::fs::write(
        &leaf,
        "syntax = \"proto3\";\npackage xe;\n\
         message Leaf { int32 x = 1; string s = 2; repeated Leaf kids = 3; }\n",
    )
    .expect("write proto");
    buffa_build::Config::new()
        .files(&[&leaf])
        .includes(&[&out])
        .codec_strategy(buffa_build::CodecStrategy::Table)
        .compile()
        .expect("buffa_build failed for xe.proto");
    for (suffix, strategy) in [
        ("u", buffa_build::CodecStrategy::Unrolled),
        ("t", buffa_build::CodecStrategy::Table),
    ] {
        let holder = out.join(format!("xf{suffix}.proto"));
        std::fs::write(
            &holder,
            format!(
                "syntax = \"proto3\";\npackage xf{suffix};\nimport \"xe.proto\";\n\
                 message Holder {{ xe.Leaf leaf = 1; repeated xe.Leaf leaves = 2; int32 tail = 3;\n\
                   oneof pick {{ int32 n = 4; xe.Leaf pl = 5; }}\n\
                   map<string, xe.Leaf> by_name = 6; }}\n"
            ),
        )
        .expect("write proto");
        buffa_build::Config::new()
            .files(&[&holder])
            .includes(&[&out])
            .extern_path(".xe", "crate::xe")
            .codec_strategy(strategy)
            .compile()
            .unwrap_or_else(|e| panic!("buffa_build failed for xf{suffix}.proto: {e}"));
    }
}

/// Two packages, the second holding messages of the first, compiled three
/// ways: unrolled (`xau`, `xbu`), table (`xat`, `xbt`), and table with
/// `file_per_package` and `idiomatic_imports` (`xati`, `xbti`), which shortens
/// the paths of types in other packages and so changes what a table path may
/// be. `Cold`, which `Holder` holds singly, in a list and in a oneof member,
/// stays unrolled in all three, so the table holders reach it through its
/// `Message` impl with the shortened path.
fn compile_cross_package() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let sources = |suffix: &str| {
        let dep = format!(
            "syntax = \"proto3\";\npackage xa{suffix};\n\
             message Leaf {{ int32 x = 1; string s = 2; }}\n\
             message Wrap {{ Leaf leaf = 1; repeated Leaf leaves = 2; }}\n\
             message Cold {{ int64 c = 1; string s = 2; }}\n\
             enum Mode {{ M0 = 0; M1 = 1; }}\n"
        );
        let user = format!(
            "syntax = \"proto3\";\npackage xb{suffix};\nimport \"xa{suffix}.proto\";\n\
             message Holder {{\n\
               xa{suffix}.Leaf leaf = 1;\n\
               repeated xa{suffix}.Leaf leaves = 2;\n\
               xa{suffix}.Wrap wrap = 3;\n\
               Sub sub = 4;\n\
               xa{suffix}.Cold cold = 5;\n\
               repeated xa{suffix}.Cold colds = 6;\n\
               map<string, xa{suffix}.Leaf> by_name = 12;\n\
               map<int32, Sub> subs = 13;\n\
               map<string, xa{suffix}.Mode> modes = 14;\n\
               map<string, xa{suffix}.Cold> cold_map = 15;\n\
               message Sub {{ xa{suffix}.Leaf l = 1; }}\n\
               oneof pick {{ int32 n = 7; xa{suffix}.Leaf pl = 8; xa{suffix}.Wrap pw = 9; Sub ps = 10; xa{suffix}.Cold pc = 11; }}\n\
             }}\n"
        );
        (dep, user)
    };
    for (suffix, strategy, idiomatic) in [
        ("u", buffa_build::CodecStrategy::Unrolled, false),
        ("t", buffa_build::CodecStrategy::Table, false),
        ("ti", buffa_build::CodecStrategy::Table, true),
    ] {
        let (dep, user) = sources(suffix);
        let (dep_path, user_path) = (
            out.join(format!("xa{suffix}.proto")),
            out.join(format!("xb{suffix}.proto")),
        );
        std::fs::write(&dep_path, dep).expect("write proto");
        std::fs::write(&user_path, user).expect("write proto");
        let mut config = buffa_build::Config::new()
            .files(&[dep_path, user_path])
            .includes(&[&out])
            .codec_strategy(strategy)
            .codec_strategy_in(
                buffa_build::CodecStrategy::Unrolled,
                &[format!(".xa{suffix}.Cold")],
            );
        if idiomatic {
            let dir = out.join("cross_package_idiomatic");
            std::fs::create_dir_all(&dir).expect("create dir");
            config = config
                .file_per_package(true)
                .idiomatic_imports(true)
                .include_file("_include.rs")
                .out_dir(dir);
        }
        config.compile().unwrap_or_else(|e| {
            panic!("buffa_build failed for the cross-package schema ({suffix}): {e}")
        });
    }
}

/// The source of `protos/<file>`, which the build depends on.
fn read_proto(file: &str) -> String {
    println!("cargo:rerun-if-changed=protos/{file}");
    std::fs::read_to_string(format!("protos/{file}")).expect("read proto")
}

/// A message with 300 fields, of which 280 are messages, so that a table needs
/// more than 255 entries and more than 255 field descriptors.
fn wide_proto() -> String {
    let mut proto = String::from(
        "syntax = \"proto3\";\npackage wide;\nmessage Leaf { int32 x = 1; }\nmessage Wide {\n",
    );
    for n in 1..=280 {
        proto.push_str(&format!("  Leaf f{n} = {n};\n"));
    }
    for n in 281..=300 {
        proto.push_str(&format!("  int32 f{n} = {n};\n"));
    }
    proto.push_str("}\n");
    // Messages one field either side of 255 entries, the most that a dense
    // array's `u8` slots can count. Each has a dense array for its fields
    // numbered below 64, and the table searches for the rest.
    for count in [254, 255, 256] {
        proto.push_str(&format!("message W{count} {{\n"));
        for n in 1..=count {
            proto.push_str(&format!("  int32 f{n} = {n};\n"));
        }
        proto.push_str("}\n");
    }
    // A oneof whose members are numbered 255 and up, past the dense array, in
    // a message with more than 255 entries.
    proto.push_str("enum WideColor {\n  WIDE_UNSPECIFIED = 0;\n  WIDE_RED = 1;\n}\n");
    proto.push_str("message WideOneof {\n");
    for n in 1..=254 {
        proto.push_str(&format!("  int32 f{n} = {n};\n"));
    }
    proto.push_str(
        "  oneof pick {\n    int32 a = 255;\n    string b = 256;\n    Leaf c = 257;\n    WideColor d = 258;\n  }\n}\n",
    );
    proto
}

/// Compile `protos/<file>` as package `<base>x` with the table codec and the
/// options that change the names and fields the table refers to: a type name
/// prefix (`RpcScalars`), no unknown-field slot, boxed message fields, message
/// members of the oneofs under `unboxed` stored inline, and the lazy view and
/// reflection code that read the same fields.
fn compile_table_with_options(file: &str, base: &str, unboxed: &[&str]) {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let source = read_proto(file);
    let renamed = out.join(format!("{base}x.proto"));
    std::fs::write(
        &renamed,
        source.replace(&format!("package {base};"), &format!("package {base}x;")),
    )
    .expect("write renamed proto");
    buffa_build::Config::new()
        .files(&[renamed])
        .includes(&[&out])
        .codec_strategy(buffa_build::CodecStrategy::Table)
        .type_name_prefix("Rpc")
        .preserve_unknown_fields(false)
        .box_type(buffa_build::PointerRepr::Box)
        .unbox_oneof_in(unboxed)
        .lazy_views(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .unwrap_or_else(|e| panic!("buffa_build failed for {file} (options): {e}"));
}

/// The minor version of the compiler building this crate.
fn rustc_minor() -> u32 {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = std::process::Command::new(rustc)
        .arg("--version")
        .output()
        .expect("run rustc --version");
    // "rustc 1.75.0 (82e1608df 2023-12-21)"
    let version = String::from_utf8_lossy(&output.stdout);
    version
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.split('.').nth(1))
        .and_then(|minor| minor.parse().ok())
        .unwrap_or_else(|| panic!("cannot read the rustc version from {version:?}"))
}

fn main() {
    // Each schema in `tests::table_codec` is compiled once with the unrolled
    // codec and once with the table codec, under renamed packages, so a test can
    // compare them.
    // Generated table code needs `core::mem::offset_of!`, stable in Rust 1.77,
    // and the workspace MSRV is 1.75, where it is a compile error by design.
    println!("cargo:rustc-check-cfg=cfg(has_table_codec)");
    let table_codec = rustc_minor() >= 77;
    if table_codec {
        println!("cargo:rustc-cfg=has_table_codec");
        compile_both_codecs(
            "table_codec.proto",
            &read_proto("table_codec.proto"),
            "tc",
            &[],
        );
        // `BTreeMap` for the maps in the proto2 schemas, so that the `Debug` text
        // of a decoded message does not depend on hash order.
        compile_both_codecs_with(
            "table_codec2.proto",
            &read_proto("table_codec2.proto"),
            "tc2",
            &[],
            |config| config.map_type(buffa_build::MapRepr::BTreeMap),
        );
        compile_both_codecs_with(
            "table_codec3.proto",
            &read_proto("table_codec3.proto"),
            "tc3",
            &[],
            |config| config.map_type(buffa_build::MapRepr::BTreeMap),
        );
        compile_both_codecs("the generated wide schema", &wide_proto(), "wide", &[]);
        compile_both_codecs_with(
            "table_bridge.proto",
            &read_proto("table_bridge.proto"),
            "br",
            &["Hot"],
            |config| config.map_type(buffa_build::MapRepr::BTreeMap),
        );
        compile_both_codecs(
            "table_codec4.proto",
            &read_proto("table_codec4.proto"),
            "tc4",
            &[],
        );
        // A custom pointer for the message members of oneofs, and names that
        // `idiomatic_field_names` changes. Without the text format, whose
        // decoder of a oneof message member wraps it in a `Box` whatever the
        // pointer is, for both codecs.
        compile_both_codecs_with(
            "table_codec5.proto",
            &read_proto("table_codec5.proto"),
            "tc5",
            &[],
            |config| {
                config
                    .box_type_custom("crate::box_type::CustomBox<*>")
                    .idiomatic_field_names(true)
                    .generate_text(false)
            },
        );
        // A closed enum in a oneof, with nowhere to keep a number it lacks.
        compile_both_codecs_with(
            "table_codec6.proto",
            &read_proto("table_codec6.proto"),
            "tc6",
            &[],
            |config| config.preserve_unknown_fields(false),
        );

        compile_cross_package();
        compile_extern_children();
        // `bytes` fields as `bytes::Bytes`, which the messages that hold one
        // must keep unrolled.
        buffa_build::Config::new()
            .files(&["protos/table_bytes.proto"])
            .includes(&["protos/"])
            .codec_strategy(buffa_build::CodecStrategy::Table)
            .use_bytes_type()
            .compile()
            .expect("buffa_build failed for table_bytes.proto");
        compile_table_with_options("table_codec.proto", "tc", &[]);
        // Not `Tree` and `Pair`, which recurse through their oneof.
        compile_table_with_options(
            "table_codec4.proto",
            "tc4",
            &[
                ".tc4x.Kinds",
                ".tc4x.Interleaved",
                ".tc4x.Sparse",
                ".tc4x.Outer",
                ".tc4x.Twins",
            ],
        );
        // The proto2 schema again in a message that drops unknown fields, where
        // an entry with an unknown closed-enum number is dropped.
        let proto2 = read_proto("table_codec2.proto");
        compile_both_codecs_with(
            "table_codec2.proto",
            &proto2.replace("package tc2;", "package tcl;"),
            "tcl",
            &[],
            |config| {
                config
                    .preserve_unknown_fields(false)
                    .map_type(buffa_build::MapRepr::BTreeMap)
            },
        );
        // Maps, as `tcm*` and `tcb*`; see protos/table_codec_maps.proto.
        let maps = read_proto("table_codec_maps.proto");
        compile_both_codecs("table_codec_maps.proto", &maps, "tcm", &[]);
        compile_both_codecs_with(
            "table_codec_maps.proto",
            &maps.replace("package tcm;", "package tcb;"),
            "tcb",
            &[],
            |config| config.map_type(buffa_build::MapRepr::BTreeMap),
        );
        // One message with maps of two collection types. The rule names both
        // packages, because the two builds rename the package.
        compile_both_codecs_with(
            "table_codec_map_reprs.proto",
            &read_proto("table_codec_map_reprs.proto"),
            "tcr",
            &[],
            |config| {
                config.map_type_in(
                    buffa_build::MapRepr::BTreeMap,
                    &[".tcru.MixedMaps.ordered", ".tcrt.MixedMaps.ordered"],
                )
            },
        );
        // Maps of strings without UTF-8 validation, of `bytes`, and of another
        // crate's messages.
        compile_both_codecs_with(
            "table_codec_utf8_maps.proto",
            &read_proto("table_codec_utf8_maps.proto"),
            "tcu8",
            &[],
            // Text output has no form for a `bytes` map key.
            |config| {
                config
                    .generate_text(false)
                    .strict_utf8_mapping(true)
                    .use_bytes_type()
            },
        );
    }

    // Basic proto — the original test file. Also the codegen target for
    // bridge-mode reflection (`generate_reflection(true)` emits
    // `impl Reflectable` per message + a per-package descriptor pool).
    buffa_build::Config::new()
        .files(&["protos/basic.proto"])
        .includes(&["protos/"])
        .generate_text(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for basic.proto");

    // `OwnedStr` is `BorrowingStr<'static>`, whose `From<&'a str>` borrows and
    // so cannot serve view-to-owned or JSON text of arbitrary lifetime. Compile
    // every field shape against it: those paths must go through
    // `ProtoString::copy_from_str`.
    buffa_build::Config::new()
        .files(&["protos/string_copy.proto"])
        .includes(&["protos/"])
        .string_type_custom("crate::string_copy::OwnedStr")
        .generate_json(true)
        .generate_text(true)
        .compile()
        .expect("buffa_build failed for string_copy.proto");

    // `CountedStr` counts its `copy_from_str` calls, and its `From<&str>` and
    // `From<String>` do not: a test can tell whether generated code used
    // `copy_from_str` for each field shape. It needs its own package because the
    // generated module is named after the proto package.
    buffa_build::Config::new()
        .files(&["protos/string_copy_counted.proto"])
        .includes(&["protos/"])
        .string_type_custom("crate::string_copy_counted::CountedStr")
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for string_copy_counted.proto");

    // box_type: a crate-LOCAL `CustomBox<T>` pointer (a `ProtoBox<T>` impl) for
    // singular message fields, via the `*`-templated knob. The crate compiling
    // is most of the test — the field type, decode (`get_or_insert_default`),
    // clear, view→owned (`some`), and JSON paths must all emit
    // `MessageField<T, CustomBox<T>>` and use only the generic `ProtoBox`
    // surface. In particular, JSON oneof serialization must not require the
    // custom pointer itself to implement serde.
    buffa_build::Config::new()
        .files(&["protos/box_type.proto"])
        .includes(&["protos/"])
        .box_type_custom("crate::box_type::CustomBox<*>")
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for box_type.proto");

    // PointerRepr::Inline default: every non-recursive singular message field
    // is the built-in inline pointer (`::buffa::Inline<T>`) with no config
    // knob. The `self_ref` field is recursive and must be silently kept on
    // `Box` — the crate compiling proves the recursion guard works on the
    // default config (an inlined `self_ref` would E0072).
    buffa_build::Config::new()
        .files(&["protos/inline_field.proto"])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for inline_field.proto");

    // views(false) + vtable: owned-message vtable reflection is self-contained,
    // so it must compile without view generation (only owned impls emitted).
    buffa_build::Config::new()
        .files(&["protos/vtable_no_views.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for vtable_no_views.proto");

    // strict_utf8_mapping + vtable: a view can hold a string that reflection
    // can't decode.
    buffa_build::Config::new()
        .files(&["protos/vtable_unvalidated_string.proto"])
        .includes(&["protos/"])
        .strict_utf8_mapping(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for vtable_unvalidated_string.proto");

    // string_type + vtable: a crate-LOCAL newtype string used in a repeated
    // field exercises the codegen-emitted `ReflectElement` (and, with json,
    // `ProtoElemJson`) impl for the element path (`Vec<LocalStr>`). A foreign
    // type here would be an orphan-rule error — only local types are reflectable
    // in a repeated field. Singular string fields reflect via deref. The rule is
    // scoped to the singular, repeated, optional and oneof fields so the
    // `map<string, string> attrs` field stays the `String`-keyed control here
    // (`LocalStr` is not `Hash`, so it could not be a map key); custom string
    // map keys/values get their own dedicated fixture in `string_map.proto`.
    buffa_build::Config::new()
        .files(&["protos/vtable_string_repr.proto"])
        .includes(&["protos/"])
        .string_type_custom_in(
            "crate::vtable_string_repr::LocalStr",
            &[
                ".vtable_string_repr.Labels.name",
                ".vtable_string_repr.Labels.items",
                ".vtable_string_repr.Labels.alias",
                ".vtable_string_repr.Labels.tag",
            ],
        )
        .generate_json(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for vtable_string_repr.proto");

    // bytes_type + vtable: the bytes-side mirror of vtable_string_repr. A
    // crate-LOCAL `LocalBytes` newtype in a repeated field exercises the
    // codegen-emitted `ReflectElement` and the base64 `ProtoElemJson` impl.
    buffa_build::Config::new()
        .files(&["protos/vtable_bytes_repr.proto"])
        .includes(&["protos/"])
        .bytes_type_custom("crate::vtable_bytes_repr::LocalBytes")
        .generate_json(true)
        .generate_text(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for vtable_bytes_repr.proto");

    // map_type: every `map` field uses the buffa-provided `BTreeMap<K, V>`
    // instead of `HashMap`, via `.map_type(MapRepr::BTreeMap)`. The crate
    // compiling is most of the test — the merge (`storage_insert`), size/write
    // (`storage_iter`/`storage_len`), JSON skip (`is_empty_map`), reflect `has`
    // (`MapStorage::storage_len`), and view→owned (`.collect()`) paths must all
    // emit code that works for the non-`HashMap` container. JSON + vtable
    // reflection enabled so those surfaces are compiled.
    buffa_build::Config::new()
        .files(&["protos/map_type.proto"])
        .includes(&["protos/"])
        .map_type(buffa_build::MapRepr::BTreeMap)
        .bytes_type(buffa_build::BytesRepr::Bytes)
        .generate_json(true)
        .generate_arbitrary(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for map_type.proto");

    // map_omit_defaults: entries encoded as prost writes them, by the owned,
    // view and lazy view encoders; BTreeMap so the tests can pin the bytes.
    buffa_build::Config::new()
        .files(&[
            "protos/map_omit_defaults.proto",
            "protos/map_omit_defaults_proto2.proto",
        ])
        .includes(&["protos/"])
        .map_type(buffa_build::MapRepr::BTreeMap)
        .map_entries_omit_defaults(true)
        .lazy_views(true)
        .compile()
        .expect("buffa_build failed for map_omit_defaults.proto");

    // map_type_custom: a crate-LOCAL `CustomMap<K, V>` newtype (a `MapStorage`
    // impl wrapping BTreeMap) used for every `map` field, via the
    // `map_type_custom` knob. Exercises the `MapRepr::Custom` codegen path and
    // the consumer-implemented `MapStorage` / `ReflectMap` (delegating to the
    // inner map) / `FromIterator` surface — the worked example for a downstream
    // user. Vtable reflection on so the consumer `ReflectMap` delegation and the
    // `MapStorage::storage_len` reflect `has`-arm are compiled. JSON is left off
    // (a custom container's JSON support is covered by the BTreeMap built-in
    // fixture; see the `MapStorage` docs for the with-module caveat).
    buffa_build::Config::new()
        .files(&["protos/map_type_custom.proto"])
        .includes(&["protos/"])
        .map_type_custom("crate::map_type_custom::CustomMap")
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for map_type_custom.proto");

    // string_map: a crate-LOCAL `MapStr` newtype (a `ProtoString` impl) used for
    // every `string` map key AND value, via `.string_type_custom`, with
    // `bytes::Bytes` for `bytes` values. The crate compiling is most of the
    // test; `string_map.proto` says what each field exercises. Runtime
    // round-trips live in `tests/string_map.rs`.
    buffa_build::Config::new()
        .files(&["protos/string_map.proto"])
        .includes(&["protos/"])
        .bytes_type(buffa_build::BytesRepr::Bytes)
        .string_type_custom("crate::string_map::MapStr")
        .generate_json(true)
        .generate_text(true)
        .generate_arbitrary(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for string_map.proto with string_type");

    // repeated_type: a crate-LOCAL `CustomList<T>` collection (a `ProtoList<T>`
    // impl) used for every `repeated` field, via the `*`-templated knob. The
    // crate compiling is most of the test — the merge (`push`/`reserve`),
    // encode (`.iter()`), clear, and view→owned (`collect`) paths must all emit
    // the generic `ProtoList` surface for the custom collection, and under
    // `generate_arbitrary` the builders for a custom string or `Bytes` element
    // must return it.
    buffa_build::Config::new()
        .files(&["protos/repeated_type.proto"])
        .includes(&["protos/"])
        .repeated_type_custom("crate::repeated_type::CustomList<*>")
        .string_type_custom_in("crate::reprs::EcoStr", &[".repeated_type.Lists.labels"])
        .bytes_type_in(
            buffa_build::BytesRepr::Bytes,
            &[".repeated_type.Lists.blobs"],
        )
        .generate_arbitrary(true)
        .compile()
        .expect("buffa_build failed for repeated_type.proto");

    // repeated_enum_json: the same `CustomList<T>` for repeated open and
    // closed enum fields with JSON on, so the `repeated_enum` and
    // `repeated_closed_enum` serde modules must return the field's collection.
    buffa_build::Config::new()
        .files(&["protos/repeated_enum_json.proto"])
        .includes(&["protos/"])
        .repeated_type_custom("crate::repeated_type::CustomList<*>")
        .generate_json(true)
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for repeated_enum_json.proto");

    // Comprehensive proto3 semantics: implicit vs explicit presence for all
    // scalar types, open-enum contexts, default packing, synthetic oneofs.
    buffa_build::Config::new()
        .files(&["protos/proto3_semantics.proto"])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for proto3_semantics.proto");

    // Keyword handling — Rust keywords in package/message/field names.
    buffa_build::Config::new()
        .files(&["protos/keywords.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for keywords.proto");

    // Members that share a name after keyword escaping (`self` next to
    // `self_`). JSON, text, lazy views and vtable reflection each resolve
    // the member name separately, so all four are on.
    buffa_build::Config::new()
        .files(&["protos/keyword_collisions.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_text(true)
        .lazy_views(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for keyword_collisions.proto");

    // Packages with a segment that cannot be a raw identifier: their modules
    // are `crate_`, `super_` and `self_`. The include file nests the modules
    // as a consumer's build does. Each option adds code that names a type of
    // another package.
    buffa_build::Config::new()
        .files(&[
            "protos/keyword_package_app.proto",
            "protos/keyword_package_crate.proto",
            "protos/keyword_package_other.proto",
            "protos/keyword_package_self.proto",
            "protos/keyword_package_super.proto",
        ])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_text(true)
        .lazy_views(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .include_file("_keyword_packages.rs")
        .compile()
        .expect("buffa_build failed for keyword_package_*.proto");

    // Deep nesting — 3+ levels, oneof with same-package message variants,
    // direct and mutual recursion through a oneof. Views enabled to test
    // boxed view-enum variants.
    buffa_build::Config::new()
        .files(&["protos/nested_deep.proto"])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for nested_deep.proto");

    // unbox_oneof — a non-recursive message oneof variant stored inline rather
    // than behind a Box. `Envelope.body.small` is opted out; `large` stays
    // boxed. Views + JSON + text + vtable reflection all enabled so every
    // boxing site is compiled for both shapes (enum decl, From impl, binary
    // merge, JSON deser, text encode, owned ReflectMessage oneof arms).
    // Runtime round-trips live in `tests/unbox_oneof.rs`.
    buffa_build::Config::new()
        .files(&["protos/unbox_oneof.proto"])
        .includes(&["protos/"])
        .unbox_oneof_in(&[".unboxoneof.Envelope.body.small"])
        .generate_json(true)
        .generate_text(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for unbox_oneof.proto");

    // WKT usage — well-known types are auto-mapped to buffa-types.
    buffa_build::Config::new()
        .files(&["protos/wkt_usage.proto"])
        .includes(&["protos/"])
        .type_attribute(".test.wkt.TimestampKey", "#[derive(Eq, Hash)]")
        .compile()
        .expect("buffa_build failed for wkt_usage.proto");

    // googleapis WKTs (#382) — Api/Type/Enum/SourceContext auto-map.
    // Views stay on (the default) so EnumView/TypeView/ApiView resolve through buffa-types.
    buffa_build::Config::new()
        .files(&["protos/wkt_api.proto"])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for wkt_api.proto");

    // Name collisions — messages named after Rust types, fields named
    // after generated methods, oneof name matching parent message.
    buffa_build::Config::new()
        .files(&["protos/name_collisions.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for name_collisions.proto");

    // Reflect re-export collision — an extension const that SCREAMING_SNAKEs
    // to FILE_DESCRIPTOR_SET_BYTES must lose the package-root slot to the
    // reflect re-export instead of producing E0252. Compiling is the test.
    buffa_build::Config::new()
        .files(&["protos/reflect_name_collision.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for reflect_name_collision.proto");

    // Prelude shadowing (gh#36, gh#64) — nested + cross-file `message Option`
    // with optional/oneof fields, built with views + JSON so all `Option<...>`
    // emission paths are exercised. The sibling file shares the package, so
    // its `Wrapper.kind: Option<...>` would resolve to the proto-defined
    // `Option` struct unless the codegen path is fully qualified.
    // Setters are on so `with_*(impl Into<..>)` signatures are emitted beside
    // the `Into` struct. Compilation is the assertion.
    buffa_build::Config::new()
        .files(&[
            "protos/prelude_shadow.proto",
            "protos/prelude_shadow_sibling.proto",
        ])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_with_setters(true)
        .compile()
        .expect("buffa_build failed for prelude_shadow.proto");

    // Messages and enums named after primitive types and keywords. JSON,
    // text and setters are on because the serde derives and the generated
    // text and setter code name the primitives. `Arbitrary` is on so that
    // the build fails if a keyword-named type is declared as a raw
    // identifier, which its derive panics on.
    buffa_build::Config::new()
        .files(&["protos/type_name_escapes.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_text(true)
        .generate_with_setters(true)
        .generate_arbitrary(true)
        .compile()
        .expect("buffa_build failed for type_name_escapes.proto");

    // Messages whose nested-types module gets a trailing underscore. Lazy
    // views are on so that every tree under `__buffa` is compiled, and
    // `Arbitrary` so that its derive expands beside the `arbitrary_` modules.
    buffa_build::Config::new()
        .files(&["protos/nested_module_names.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_text(true)
        .generate_arbitrary(true)
        .lazy_views(true)
        .compile()
        .expect("buffa_build failed for nested_module_names.proto");

    // Special float defaults in a package named `f32` must not resolve
    // against generated `f32`/`f64` modules. The nested extension constants
    // deliberately occupy all six shadowable paths; compilation is the
    // regression assertion.
    buffa_build::Config::new()
        .files(&["protos/float_default_shadow.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for float_default_shadow.proto");

    // Nested-package pair (gh#80) — `test.nestpkg` + `test.nestpkg.inner`.
    // `lib.rs` wraps these with the same `pub mod a { use super::*; pub mod
    // a_b { use super::*; … } }` chain that `buffa-build`'s `_include.rs`
    // emits, exercising the natural-path `pub use self::__buffa::…;`
    // re-exports under the only consumer layout where a bare `__buffa`
    // import path is E0659-ambiguous. Compilation is the assertion.
    buffa_build::Config::new()
        .files(&["protos/nestpkg_outer.proto", "protos/nestpkg_inner.proto"])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for nestpkg_*.proto");

    // Issue #135: a message whose snake_case module name collides with a
    // sibling sub-package. `message Oof` (nested types) in `modcollide` vs
    // `package modcollide.oof`. Both files compiled together so codegen sees the
    // sub-package and deconflicts the nested module to `oof_`. JSON is enabled so
    // the Any-registry paths bubbled from the nested message resolve through the
    // deconflicted module (`super::oof_::__INNER_JSON_ANY`, not `super::oof::…`).
    buffa_build::Config::new()
        .files(&["protos/modcollide.proto", "protos/modcollide_oof.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for modcollide.proto (module collision)");

    // Issue #135, multi-message race: `Oof` + `Oof_` in `modrace`, with
    // sub-packages `modrace.oof` + `modrace.oof_`. The two nested-types modules
    // must get distinct deconflicted names (`oof__`, `oof___`). Compiling the
    // nested layout in lib.rs is the end-to-end guard.
    buffa_build::Config::new()
        .files(&[
            "protos/modrace.proto",
            "protos/modrace_oof.proto",
            "protos/modrace_oof_us.proto",
        ])
        .includes(&["protos/"])
        .compile()
        .expect("buffa_build failed for modrace.proto (multi-message race)");

    // Proto2 with custom defaults, required fields, closed enums. Vtable
    // reflection is enabled here specifically to compile the closed-enum and
    // required-field reflect paths (basic.proto is proto3 / open enums only):
    // closed enums are stored as bare enum types, whose `to_i32` is the
    // `Enumeration` trait method.
    buffa_build::Config::new()
        .files(&["protos/proto2_defaults.proto"])
        .includes(&["protos/"])
        .generate_text(true)
        .lazy_views(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for proto2_defaults.proto");

    // Mixed-mode reflection: a bridge-mode dependency embedded by a
    // vtable-mode parent (via extern_path). Every message-typed position in
    // Outer (singular, repeated, map value, oneof variant) holds the
    // bridge-grade Inner, so the vtable accessors must degrade through
    // Inner's own Reflectable::reflect() / ReflectElement impls. Runtime
    // assertions live in `tests/reflect_mixed_mode.rs`.
    buffa_build::Config::new()
        .files(&["protos/mixed_reflect_dep.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .reflect_mode(buffa_build::ReflectMode::Bridge)
        .compile()
        .expect("buffa_build failed for mixed_reflect_dep.proto");
    buffa_build::Config::new()
        .files(&["protos/mixed_reflect.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .extern_path(".mixedref.dep", "crate::mixed_reflect_dep")
        .compile()
        .expect("buffa_build failed for mixed_reflect.proto");

    // JSON code generation — proto3 JSON serialization for all field types.
    buffa_build::Config::new()
        .files(&["protos/json_types.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for json_types.proto");

    // Idiomatic field names (#256): camelCase proto fields/oneofs generate
    // snake_case Rust identifiers (prost parity); the wire format and JSON
    // names keep the originals. Views + JSON on so accessors, has-paths, and
    // the serde rename/alias surface all compile and round-trip.
    buffa_build::Config::new()
        .files(&["protos/idiomatic_fields.proto"])
        .includes(&["protos/"])
        .idiomatic_field_names(true)
        .generate_views(true)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for idiomatic_fields.proto");

    // Verbatim camelCase names WITHOUT idiomatic_field_names: the generated
    // code keeps the non-snake idents and must compile warning-free under
    // the scoped #[allow(non_snake_case)] (detection-based, so conforming
    // protos see no attr at all). Views + JSON on to cover every surface
    // that defines field-derived idents.
    buffa_build::Config::new()
        .files(&["protos/verbatim_camel.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .lazy_views(true)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for verbatim_camel.proto");

    // View + JSON round-trip tests (issue #83): views and JSON both enabled.
    // The proto3 file imports WKTs (Timestamp, Duration, wrappers) so the
    // hand-written WKT view Serialize impls in buffa-types are exercised; the
    // proto2 file covers required fields, proto2 optional, and closed enums.
    buffa_build::Config::new()
        .files(&["protos/view_json.proto", "protos/view_json_proto2.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for view_json protos");

    // google.protobuf.NullValue outside a oneof, in proto3, edition 2023 and
    // proto2 field shapes. Views on so the view Serialize impls are covered;
    // strict_utf8_mapping turns the editions file's NONE key into a bytes key.
    buffa_build::Config::new()
        .files(&[
            "protos/null_value_json.proto",
            "protos/null_value_json_editions.proto",
            "protos/null_value_json_proto2.proto",
        ])
        .includes(&["protos/"])
        .generate_views(true)
        .generate_json(true)
        .strict_utf8_mapping(true)
        .compile()
        .expect("buffa_build failed for null_value_json protos");

    // Proto2 + JSON — closed-enum JSON helpers (map_closed_enum,
    // repeated_closed_enum, closed_enum). Proto2 enums are always closed.
    buffa_build::Config::new()
        .files(&["protos/proto2_json.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for proto2_json.proto");

    // open_enums_in: selected proto2 closed-enum fields opt into open
    // `EnumValue<E>` representation. JSON + text + vtable reflection compile
    // the generated helper and reflection surfaces; runtime tests verify unknown
    // values do not double-retain in unknown fields.
    buffa_build::Config::new()
        .files(&["protos/open_enums.proto"])
        .includes(&["protos/"])
        .open_enums_in(&[
            ".test.openenums.OpenEnumContexts.opt",
            ".test.openenums.OpenEnumContexts.rep",
            ".test.openenums.OpenEnumContexts.rep_packed",
            ".test.openenums.OpenEnumContexts.oneof_priority",
            ".test.openenums.OpenEnumContexts.labels",
            ".test.openenums.RequiredDefault.level",
            ".test.openenums.RequiredImplicitDefault.level",
            ".test.openenums.LazyChild.opt",
            ".test.openenums.LazyChild.level",
            ".test.openenums.AbsentEnums.opened",
            ".test.openenums.AbsentEnums.opened_member",
        ])
        .generate_json(true)
        .generate_text(true)
        .lazy_views(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for open_enums.proto");

    // open_enums_enum_rule: an enum-*type* rule opens the enum's own
    // descriptor (features.enum_type = OPEN), which flows into the embedded
    // reflection pool — so descriptor-driven dynamic JSON agrees with the
    // generated `EnumValue<E>` representation instead of rejecting unknown
    // values as a closed enum would. Uses the generic `override_feature_in`
    // entry point directly (the other open-enum fixtures use the
    // `open_enums_in` sugar).
    buffa_build::Config::new()
        .files(&["protos/open_enums_enum_rule.proto"])
        .includes(&["protos/"])
        .override_feature_in(
            ".test.openenums_enumrule.Level",
            buffa_build::FeatureOverride::EnumType(buffa_build::EnumTypeOverride::Open),
        )
        .generate_json(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for open_enums_enum_rule.proto");

    // open_enums_no_unknowns: same open_enums_in override coverage with
    // unknown-field preservation disabled, so matching enum unknowns surface
    // through `EnumValue<E>` instead of relying on unknown fields.
    buffa_build::Config::new()
        .files(&["protos/open_enums_no_unknowns.proto"])
        .includes(&["protos/"])
        .open_enums_in(&[
            ".test.openenums_nounknowns.OpenEnumNoUnknowns.opt",
            ".test.openenums_nounknowns.OpenEnumNoUnknowns.rep",
            ".test.openenums_nounknowns.OpenEnumNoUnknowns.rep_packed",
            ".test.openenums_nounknowns.OpenEnumNoUnknowns.labels",
        ])
        .preserve_unknown_fields(false)
        .generate_views(true)
        .compile()
        .expect("buffa_build failed for open_enums_no_unknowns.proto");

    // Cross-package references — types from basic + nested_deep.
    // Uses extern_path to map sibling packages to crate-level modules.
    buffa_build::Config::new()
        .files(&["protos/cross_package.proto"])
        .includes(&["protos/"])
        .extern_path(".basic", "crate::basic")
        .extern_path(".test.nested", "crate::nested")
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for cross_package.proto");

    // Per-type extern_path references (issue #111) — maps individual type
    // FQNs (.basic.Person, .basic.Status) to crate::basic, rather than the
    // whole `.basic` package. Exercises exact-FQN resolution end-to-end.
    buffa_build::Config::new()
        .files(&["protos/cross_package_pertype.proto"])
        .includes(&["protos/"])
        .extern_path(".basic.Person", "crate::basic::Person")
        .extern_path(".basic.Status", "crate::basic::Status")
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for cross_package_pertype.proto");

    // Cross-syntax import: proto2 file using a proto3-declared enum.
    // Spec: enum closedness follows the DECLARING file's syntax, so the
    // proto3 enum stays open even when referenced from proto2.
    buffa_build::Config::new()
        .files(&["protos/cross_syntax.proto"])
        .includes(&["protos/"])
        .extern_path(".basic", "crate::basic")
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for cross_syntax.proto");

    // utf8_validation = NONE → string fields become Vec<u8> / &[u8]
    // (opt-in via strict_utf8_mapping; default would keep them as String).
    buffa_build::Config::new()
        .files(&["protos/utf8_validation.proto"])
        .includes(&["protos/"])
        .strict_utf8_mapping(true)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for utf8_validation.proto");

    // Edge cases — reserved, large field numbers, packed override,
    // json_name override, non-string map keys, sub-message merge semantics.
    buffa_build::Config::new()
        .files(&["protos/edge_cases.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_views(true)
        .generate_text(true)
        .compile()
        .expect("buffa_build failed for edge_cases.proto");

    // `[debug_redact = true]` — annotated fields must print a placeholder
    // (never the value) in generated Debug output: owned message, oneof enum,
    // view, and view-oneof. Views enabled so the view Debug paths compile.
    buffa_build::Config::new()
        .files(&["protos/debug_redact.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .compile()
        .expect("buffa_build failed for debug_redact.proto");

    // `[deprecated = true]` — generated declarations carry `#[deprecated]` and
    // the impls that visit every field carry `#[allow(deprecated)]`. Views,
    // text, JSON, lazy views and vtable reflection are on so every guarded
    // surface is compiled. The proof is that this crate compiles clean under
    // `-D warnings`. `generate_arbitrary` adds the `Arbitrary` impls, which
    // only a build with the `arbitrary` feature compiles. One field and one
    // oneof variant take their `#[deprecated]` from `field_attribute`, which
    // marks and guards the same items as the option. `HandMarkedGroup.body` takes one from
    // `oneof_struct_field_attribute`, which guards the impls that visit the
    // oneof's struct field.
    let mut deprecated = buffa_build::Config::new()
        .files(&["protos/deprecated.proto"])
        .includes(&["protos/"])
        .field_attribute(
            ".deprecated.LegacyProfile.hand_marked",
            "#[deprecated(note = \"marked in build.rs\")]",
        )
        .field_attribute(
            ".deprecated.LegacyContact.method.pager",
            "#[deprecated(note = \"marked in build.rs\")]",
        )
        .oneof_struct_field_attribute(
            ".deprecated.HandMarkedGroup.body",
            "#[deprecated(note = \"marked in build.rs\")]",
        )
        .generate_views(true)
        .generate_text(true)
        .generate_json(true)
        .lazy_views(true)
        .generate_reflection(true)
        .generate_arbitrary(true);
    // `Audit` takes the table codec, where the field offsets are taken inside
    // a `static` rather than an impl. `TableContact` takes it for its oneof.
    if table_codec {
        deprecated = deprecated.codec_strategy_in(
            buffa_build::CodecStrategy::Table,
            &[".deprecated.Audit", ".deprecated.TableContact"],
        );
    }
    deprecated
        .compile()
        .expect("buffa_build failed for deprecated.proto");

    // The same file with the option's markers off. One oneof variant is still
    // `#[deprecated]` through `field_attribute`, and needs its guards.
    let unmarked_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("deprecated_unmarked");
    std::fs::create_dir_all(&unmarked_out).expect("create deprecated_unmarked dir");
    buffa_build::Config::new()
        .files(&["protos/deprecated.proto"])
        .includes(&["protos/"])
        .deprecated_markers(false)
        .field_attribute(
            ".deprecated.LegacyContact.method.pager",
            "#[deprecated(note = \"marked in build.rs\")]",
        )
        .lazy_views(true)
        .out_dir(unmarked_out)
        .compile()
        .expect("buffa_build failed for deprecated.proto with deprecated_markers=false");

    // The proto2 half. A `[default = …]` names a deprecated enum variant or
    // an alias of one, so the `Default` impl, `Message::clear` and the
    // extension's default getter spell it out and need the guard. The enums
    // are closed here, so `generate_arbitrary` puts their `Arbitrary` impls
    // behind a bare enum field. `Quota` has deprecated `required` fields, for
    // the views' `has_*` accessors, which the reflection vtable calls.
    buffa_build::Config::new()
        .files(&["protos/deprecated_proto2.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .lazy_views(true)
        .generate_reflection(true)
        .generate_arbitrary(true)
        .compile()
        .expect("buffa_build failed for deprecated_proto2.proto");

    // `oneof_struct_field_attribute` — a `Serialize` that the caller derives,
    // with `generate_json` off. `UnknownFields` does not implement
    // `Serialize`, so the derive needs unknown-field preservation off.
    buffa_build::Config::new()
        .files(&["protos/oneof_struct_field_attr.proto"])
        .includes(&["protos/"])
        .preserve_unknown_fields(false)
        .message_attribute(
            ".oneof_struct_field_attr.Event",
            "#[derive(serde::Serialize)]",
        )
        .oneof_attribute(
            ".oneof_struct_field_attr.Event.payload",
            "#[derive(serde::Serialize)]",
        )
        .oneof_struct_field_attribute(
            ".oneof_struct_field_attr.Event.payload",
            "#[serde(skip_serializing_if = \"Option::is_none\")]",
        )
        .compile()
        .expect("buffa_build failed for oneof_struct_field_attr.proto");

    // `skip_debug` — the hand-written `Debug` impls in `src/lib.rs` compile
    // only if the generated ones are omitted. Views enabled so the view of a
    // matched message compiles too.
    buffa_build::Config::new()
        .files(&["protos/skip_debug.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .lazy_views(true)
        .skip_debug(&[".skip_debug.Token", ".skip_debug.Level"])
        .compile()
        .expect("buffa_build failed for skip_debug.proto");

    // Regression: use_bytes_type() previously produced uncompilable decode
    // code (merge_bytes expects &mut Vec<u8>, struct field was bytes::Bytes).
    // basic.proto has bytes fields (Person.avatar singular; BytesContexts
    // repeated + optional + oneof + map). Views + JSON both enabled here
    // so every bytes_fields codegen path is compiled:
    //   - binary decode: scalar/repeated/oneof merge_arm use_bytes branches
    //   - JSON ser/deser: json_helpers::{bytes, opt_bytes} (generic over
    //     From<Vec<u8>> / AsRef<[u8]>) + ProtoElemJson for bytes::Bytes
    //   - view to_owned: bytes_to_owned for singular/repeated/oneof/optional
    let bytes_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bytes_variant");
    std::fs::create_dir_all(&bytes_out).expect("create bytes_variant dir");
    buffa_build::Config::new()
        .files(&["protos/basic.proto"])
        .includes(&["protos/"])
        .use_bytes_type()
        .generate_json(true)
        .out_dir(bytes_out)
        .compile()
        .expect("buffa_build failed for basic.proto with use_bytes_type");

    // Carve-out (#76): a `map<string, bytes>` whose key carries
    // `[features.utf8_validation = NONE]`, compiled with BOTH
    // strict_utf8_mapping() and use_bytes_type(). strict_utf8_mapping normalizes
    // the NONE-validated string key to an effective `bytes` key, so the entry is
    // an effective `map<bytes, bytes>`, whose JSON helper
    // (`bytes_key_bytes_val_map`) is the concrete `HashMap<Vec<u8>, Vec<u8>>`.
    // The value must therefore stay `Vec<u8>` despite use_bytes_type(), NOT
    // promote to `Bytes`. This module pins that the predicate honors the carve-out.
    let utf8_bytes_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("utf8_bytes_variant");
    std::fs::create_dir_all(&utf8_bytes_out).expect("create utf8_bytes_variant dir");
    buffa_build::Config::new()
        .files(&["protos/utf8_validation.proto"])
        .includes(&["protos/"])
        .strict_utf8_mapping(true)
        .use_bytes_type()
        .generate_json(true)
        .out_dir(utf8_bytes_out)
        .compile()
        .expect("buffa_build failed for utf8_validation.proto with strict_utf8_mapping + use_bytes_type");

    // Configurable string_type with custom ProtoString types: the buffa-smolstr
    // preset crate for the SmolStr fields, plus crate-local newtypes for the
    // ecow/compact_str cases (the foreign types no longer implement ProtoString
    // directly — they must be wrapped). generate_json + arbitrary so every
    // string code path (decode/clear/view/json/arbitrary) is compiled; EcoStr
    // wraps a type with no native Arbitrary, exercising the generic builder.
    // The repeated `many` field stays `String` — a custom repeated element must
    // be crate-local (covered by `LocalStr` in `vtable_string_repr`). The
    // `by_key` map is outside the rules' paths, so its key and value are
    // String.
    let string_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("string_variant");
    std::fs::create_dir_all(&string_out).expect("create string_variant dir");
    buffa_build::Config::new()
        .files(&["protos/string_types.proto"])
        .includes(&["protos/"])
        .string_type_custom_in(
            "::buffa_smolstr::SmolStr",
            &[
                ".stringtypes.StringContexts.singular",
                ".stringtypes.StringContexts.maybe",
                ".stringtypes.StringContexts.named",
            ],
        )
        .string_type_custom_in(
            "crate::reprs::CompactStr",
            &[".stringtypes.StringContexts.compact"],
        )
        .string_type_custom_in("crate::reprs::EcoStr", &[".stringtypes.StringContexts.eco"])
        .generate_json(true)
        .generate_arbitrary(true)
        .generate_text(true)
        .out_dir(string_out)
        .compile()
        .expect("buffa_build failed for string_types.proto with string_type");

    // proto2 `[default = "..."]` + string_type: a required string field is a
    // bare type, so its Default impl and clear() must build the literal via the
    // configured repr's From<String>, not String::from. `generate_arbitrary`
    // type-checks the builders chosen for the repeated and optional strings.
    let string_p2_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("string_proto2_variant");
    std::fs::create_dir_all(&string_p2_out).expect("create string_proto2_variant dir");
    buffa_build::Config::new()
        .files(&["protos/string_proto2.proto"])
        .includes(&["protos/"])
        .string_type_custom("::buffa_smolstr::SmolStr")
        .generate_arbitrary(true)
        .out_dir(string_p2_out)
        .compile()
        .expect("buffa_build failed for string_proto2.proto with string_type");

    for (dir, custom) in [
        ("bytes_proto2_variant", false),
        ("custom_bytes_proto2_variant", true),
    ] {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(dir);
        std::fs::create_dir_all(&out).expect("create proto2 bytes variant dir");
        let config = buffa_build::Config::new();
        let config = if custom {
            config.bytes_type_custom("crate::vtable_bytes_repr::LocalBytes")
        } else {
            config.use_bytes_type()
        };
        config
            .files(&["protos/proto2_defaults.proto"])
            .includes(&["protos/"])
            .generate_json(true)
            .generate_text(true)
            .out_dir(out)
            .compile()
            .expect("buffa_build failed for proto2 defaults with bytes_type");
    }

    // Regression #88: bytes_fields + generate_arbitrary(true).
    // BytesContexts in basic.proto has singular, optional, repeated, and oneof
    // bytes fields — this compilation exercises all four shim paths.
    let arb_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("arbitrary_bytes");
    std::fs::create_dir_all(&arb_out).expect("create arbitrary_bytes dir");
    buffa_build::Config::new()
        .files(&["protos/basic.proto"])
        .includes(&["protos/"])
        .use_bytes_type()
        .generate_arbitrary(true)
        .out_dir(arb_out)
        .compile()
        .expect("buffa_build failed for basic.proto with use_bytes_type + generate_arbitrary");

    // type_name_prefix (#46): every generated type name carries the "Rpc"
    // prefix; views + lazy views + JSON + text on so all cross-reference and
    // re-export emission paths compile against the prefixed names. Module
    // names, oneof enums, and the wire format are unaffected. Runtime checks
    // in tests/type_prefix.rs.
    let prefix_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("prefix_variant");
    std::fs::create_dir_all(&prefix_out).expect("create prefix_variant dir");
    buffa_build::Config::new()
        .files(&["protos/basic.proto"])
        .includes(&["protos/"])
        .type_name_prefix("Rpc")
        .generate_json(true)
        .generate_text(true)
        .lazy_views(true)
        .out_dir(prefix_out)
        .compile()
        .expect("buffa_build failed for basic.proto with type_name_prefix");

    // type_name_prefix + nested messages: nested_deep.proto's three-level
    // nesting compiles the nested view / owned-view / lazy-view re-export
    // paths against prefixed names. Compile-only coverage; no runtime tests.
    let prefix_nested_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("prefix_nested_variant");
    std::fs::create_dir_all(&prefix_nested_out).expect("create prefix_nested_variant dir");
    buffa_build::Config::new()
        .files(&["protos/nested_deep.proto"])
        .includes(&["protos/"])
        .type_name_prefix("Rpc")
        .lazy_views(true)
        .out_dir(prefix_nested_out)
        .compile()
        .expect("buffa_build failed for nested_deep.proto with type_name_prefix");

    // Views + preserve_unknown_fields=false: the else-branches in view
    // codegen that omit the unknown-fields view field and before_tag tracking.
    // The fixture also sets reject_wire_type_mismatch, which tests/view.rs checks.
    let no_uf_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("no_unknown_views");
    std::fs::create_dir_all(&no_uf_out).expect("create no_unknown_views dir");
    buffa_build::Config::new()
        .files(&["protos/basic.proto"])
        .includes(&["protos/"])
        .preserve_unknown_fields(false)
        .reject_wire_type_mismatch(true)
        .lazy_views(true)
        .out_dir(no_uf_out)
        .compile()
        .expect("buffa_build failed for basic.proto with preserve_unknown_fields=false");

    // Per-enum enum_type overrides in JSON contexts (edition 2023, so
    // compilable with protoc v27+ unlike editions_2024.proto). Verifies
    // map_serde_module respects the value enum's closedness, not the map
    // field's (TYPE_MESSAGE) file-level default.
    buffa_build::Config::new()
        .files(&["protos/editions_enum_json.proto"])
        .includes(&["protos/"])
        .generate_json(true)
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for editions_enum_json.proto");

    // Custom options — `extend google.protobuf.FieldOptions` emits extension
    // descriptor consts. The extendee is never named in generated Rust (only
    // the value types and field numbers), so descriptor.proto is only needed
    // for protoc's resolution pass, not as an include path for codegen.
    buffa_build::Config::new()
        .files(&["protos/custom_options.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for custom_options.proto");

    // Strict JSON unknown-field rejection. Path-scoped rather than global so
    // one generated module carries both behaviours: the three `Strict*`
    // messages are named, `StrictPlain.Nested` is covered by its parent's
    // rule, and the `Lenient*` messages are the control for the default.
    buffa_build::Config::new()
        .files(&["protos/strict_json.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .deny_unknown_json_fields_in(&[
            ".buffa.test.strictjson.StrictPlain",
            ".buffa.test.strictjson.StrictOneof",
            ".buffa.test.strictjson.StrictExt",
            ".buffa.test.strictjson.StrictEmpty",
            ".buffa.test.strictjson.StrictDerived",
        ])
        .field_attribute(
            ".buffa.test.strictjson.StrictDerived.value",
            "#[serde(alias = \"val\")]",
        )
        .field_attribute(
            ".buffa.test.strictjson.LenientDerived.value",
            "#[serde(alias = \"val\")]",
        )
        .compile()
        .expect("buffa_build failed for strict_json.proto");

    // Strict JSON unknown-field rejection, proto3 field shapes: synthetic
    // oneof, map, repeated, `google.protobuf.Value` and a plain scalar
    // alongside a real oneof, all in one message on the hand-written-visitor
    // path. Global flag here rather than path-scoped.
    buffa_build::Config::new()
        .files(&["protos/strict_json3.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .deny_unknown_json_fields(true)
        .compile()
        .expect("buffa_build failed for strict_json3.proto");

    // Extension JSON registry — message/enum/repeated extensions with a local
    // extendee. `generate_json(true)` so the `#[serde(flatten)]` wrapper and
    // `register_extensions` are emitted alongside the `Extension<_>` consts.
    // `generate_text(true)` for `tests/repeated_extension_text.rs`.
    buffa_build::Config::new()
        .files(&["protos/ext_json.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .generate_text(true)
        .compile()
        .expect("buffa_build failed for ext_json.proto");

    // Lists of messages with a oneof, for tests of the element-memory limit.
    buffa_build::Config::new()
        .files(&["protos/stored_bytes.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .generate_text(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for stored_bytes.proto");

    // Idiomatic imports (experimental, requires file_per_package) —
    // package-root type references emitted as `use`-backed short names.
    // Compiling the output (cross-package use, extern use, parent-module
    // rung after a local collision, runtime-type claims, qualified nested
    // and oneof scopes) IS the main test; runtime tests verify wire-format
    // equivalence with default codegen. json=true hardens the serde-shadow
    // reservation at the package root.
    let idiomatic_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("idiomatic_variant");
    std::fs::create_dir_all(&idiomatic_out).expect("create idiomatic_variant dir");
    buffa_build::Config::new()
        .files(&[
            "protos/idiomatic_imports.proto",
            "protos/idiomatic_imports_dep.proto",
        ])
        .includes(&["protos/"])
        .file_per_package(true)
        .idiomatic_imports(true)
        .generate_json(true)
        .include_file("_include.rs")
        .out_dir(idiomatic_out)
        .compile()
        .expect("buffa_build failed for idiomatic_imports.proto");

    // Group-encoded extensions — editions `features.message_encoding = DELIMITED`
    // makes message-typed extensions emit `GroupCodec<M>` instead of
    // `MessageCodec<M>` (wire types 3/4 instead of 2).
    buffa_build::Config::new()
        .files(&["protos/group_ext.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_json(true)
        .generate_text(true)
        .compile()
        .expect("buffa_build failed for group_ext.proto");

    // Text-format names of editions DELIMITED fields: only a field whose
    // type is nested in its own message is group-like. Assertions live in
    // `src/tests/textproto.rs`.
    buffa_build::Config::new()
        .files(&[
            "protos/group_like_text.proto",
            "protos/group_like_text_dep.proto",
        ])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_text(true)
        .compile()
        .expect("buffa_build failed for group_like_text.proto");

    // The same protos with a parser that also accepts the type names.
    let type_names_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("text_type_names_variant");
    std::fs::create_dir_all(&type_names_out).expect("create text_type_names_variant dir");
    buffa_build::Config::new()
        .files(&[
            "protos/group_like_text.proto",
            "protos/group_like_text_dep.proto",
        ])
        .includes(&["protos/"])
        .generate_views(false)
        .generate_text(true)
        .text_accept_delimited_type_names(true)
        .out_dir(type_names_out)
        .compile()
        .expect("buffa_build failed for group_like_text.proto with type names accepted");

    // MessageSet wire format — legacy group-wrapped extension encoding.
    // Gated behind `allow_message_set(true)`; default is a codegen error.
    buffa_build::Config::new()
        .files(&["protos/messageset.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .allow_message_set(true)
        .compile()
        .expect("buffa_build failed for messageset.proto");

    // with_* setter methods (issue #30) — explicit-presence scalars/enum/bytes.
    buffa_build::Config::new()
        .files(&["protos/with_setters.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
        .expect("buffa_build failed for with_setters.proto");

    // lazy_views — additive FooLazyView family beside the unchanged eager
    // views. JSON on to exercise the lazy Serialize path.
    buffa_build::Config::new()
        .files(&["protos/lazy_views.proto"])
        .includes(&["protos/"])
        .lazy_views(true)
        .generate_json(true)
        .compile()
        .expect("buffa_build failed for lazy_views.proto");

    // lazy_views + preserve_unknown_fields(false): compiles the lazy decode
    // loop without unknown-field capture, and the PhantomData lifetime anchor
    // for an all-scalar lazy struct — branches lazy_views.proto can't reach.
    buffa_build::Config::new()
        .files(&["protos/lazy_views_lean.proto"])
        .includes(&["protos/"])
        .lazy_views(true)
        .preserve_unknown_fields(false)
        .compile()
        .expect("buffa_build failed for lazy_views_lean.proto");

    // Recursive messages + preserve_unknown_fields=false (#449). Eagerly, a
    // singular message field is `MessageFieldView<V>` with no lifetime of its
    // own, so a schema whose fields only lead back to themselves needs the
    // generated lifetime anchor; the repeated, map, borrowed-scalar and
    // scalar-in-oneof shapes already anchor it and must keep compiling without
    // one. Lazily, a message field is `LazyMessageFieldView<'a, V>` and anchors
    // 'a by itself, so no lazy struct is expected to carry the marker.
    // Compilation is the coverage here; `buffa-codegen/src/tests/
    // lifetime_anchor.rs` pins which structs get the marker in both directions.
    let self_recursive_views_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("self_recursive_views");
    std::fs::create_dir_all(&self_recursive_views_out).expect("create self_recursive_views dir");
    buffa_build::Config::new()
        .files(&["protos/self_recursive_lean.proto"])
        .includes(&["protos/"])
        .generate_views(true)
        .preserve_unknown_fields(false)
        .out_dir(self_recursive_views_out)
        .compile()
        .expect("buffa_build failed for self_recursive_lean.proto with views");

    let self_recursive_lazy_out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("self_recursive_lazy");
    std::fs::create_dir_all(&self_recursive_lazy_out).expect("create self_recursive_lazy dir");
    buffa_build::Config::new()
        .files(&["protos/self_recursive_lean.proto"])
        .includes(&["protos/"])
        .lazy_views(true)
        .preserve_unknown_fields(false)
        .out_dir(self_recursive_lazy_out)
        .compile()
        .expect("buffa_build failed for self_recursive_lean.proto with lazy views");

    // Path-scoped unknown-field preservation: global off, `Keep` re-enabled.
    // Every codec that reads the flag per message (owned, view, lazy view,
    // text, JSON extension wrapper, ExtensionSet, reflection) is compiled for
    // both a preserving and a non-preserving message in one crate; runtime
    // checks are in `src/tests/scoped_unknown_fields.rs`.
    buffa_build::Config::new()
        .files(&["protos/scoped_unknown_fields.proto"])
        .includes(&["protos/"])
        .preserve_unknown_fields(false)
        .preserve_unknown_fields_in(&[".test.scopedunknown.Keep"])
        .lazy_views(true)
        .generate_json(true)
        .generate_text(true)
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for scoped_unknown_fields.proto");

    // Shared descriptor pool, `$OUT_DIR` mode — the real build-script flow:
    // cargo sets OUT_DIR, the descriptor-set sidecar is written there, and the
    // include file references it via `concat!(env!("OUT_DIR"), ...)`. Proves
    // the sidecar lands exactly where the emitted path expects at consumer
    // compile time (the explicit-out_dir flavor is covered by buffa-build's
    // own unit tests).
    buffa_build::Config::new()
        .files(&["protos/shared_pool_a.proto", "protos/shared_pool_b.proto"])
        .includes(&["protos/"])
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .include_file("sharedpool_include.rs")
        .shared_descriptor_pool(true)
        .compile()
        .expect("buffa_build failed for shared_pool protos");

    // `buffa.ext` options. protoc resolves the import from the
    // `buffa-proto-options` crate's `protos/` directory, codegen runs over a
    // schema that sets every option, and vtable reflection embeds the
    // descriptors so that tests/ext_options.rs can read the options back.
    buffa_build::Config::new()
        .files(&["protos/ext_options.proto"])
        .includes(&["protos/", "../buffa-proto-options/protos/"])
        .reflect_mode(buffa_build::ReflectMode::VTable)
        .compile()
        .expect("buffa_build failed for ext_options.proto");

    // Edition 2024 — requires protoc v32+ (the first release that accepts it
    // without --experimental_editions).
    // Older protoc rejects it with "later than the maximum supported edition".
    // Skip gracefully on older protoc so the crate still builds; tests are
    // cfg-gated on has_edition_2024.
    println!("cargo:rustc-check-cfg=cfg(has_edition_2024)");
    match buffa_build::Config::new()
        .files(&["protos/editions_2024.proto"])
        .includes(&["protos/"])
        .generate_views(false)
        .compile()
    {
        Ok(()) => println!("cargo:rustc-cfg=has_edition_2024"),
        Err(e) => {
            println!("cargo:warning=editions_2024.proto skipped (protoc too old?): {e}");
        }
    }
}
