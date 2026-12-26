//! Code generation context and descriptor-to-Rust mapping state.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::features::{self, ResolvedFeatures};
use crate::generated::descriptor::{DescriptorProto, EnumDescriptorProto, FileDescriptorProto};
use crate::idents::escape_path_keyword;
use crate::oneof::to_snake_case;
use crate::CodeGenConfig;

/// The single reserved module name under which all ancillary generated types
/// (views, oneof enums, extensions, `register_types`) live.
///
/// See `DESIGN.md` → "Generated code layout" for the full layout. The name
/// is checked against proto package segments and message-module names by
/// `validate_file`; a collision is a hard error.
pub const SENTINEL_MOD: &str = "__buffa";

/// A Rust type path split at the target-package boundary.
///
/// Returned by [`CodeGenContext::rust_type_relative_split`]. The full owned
/// path is `to_package + within_package` (concatenated with `::`); ancillary
/// kinds insert their `__buffa::<kind>::` prefix between the two halves.
#[derive(Debug, Clone)]
pub struct SplitPath {
    /// Path from the current emission scope to the **target package root**.
    ///
    /// One of:
    /// - empty (same package, nesting 0)
    /// - `"super::super"` (same package, nesting > 0)
    /// - `"super::…::other_pkg"` (cross-package local)
    /// - `"::extern_crate::pkg"` (extern type — absolute, nesting-independent)
    pub to_package: String,
    /// Path from the target package root to the type itself
    /// (e.g. `"Foo"` or `"outer::Inner"`).
    pub within_package: String,
    /// `true` when `to_package` is an absolute (`::`/`crate::`) extern path.
    /// Extern paths don't depend on the caller's nesting depth.
    pub is_extern: bool,
}

/// Shared context for a code generation run.
///
/// Holds the full set of file descriptors and a mapping from fully-qualified
/// protobuf type names to their Rust type paths. This is needed because a
/// field in one `.proto` file may reference a message defined in another.
pub struct CodeGenContext<'a> {
    /// All file descriptors (both requested and dependencies).
    pub files: &'a [FileDescriptorProto],
    /// Code generation configuration.
    pub config: &'a CodeGenConfig,
    /// Map from fully-qualified protobuf name (e.g., ".my.package.MyMessage")
    /// to Rust type path (e.g., "my::package::MyMessage").
    ///
    /// Nested types use module-qualified paths:
    /// ".pkg.Outer.Inner" → "pkg::outer::Inner" (not "pkg::OuterInner").
    ///
    /// A module named after a keyword that cannot be a raw identifier has its
    /// `_` suffix (`super_`). Other keywords are left as they are (`type`):
    /// [`rust_path_to_tokens`](crate::idents::rust_path_to_tokens) adds the
    /// `r#`.
    pub type_map: HashMap<String, String>,
    /// Map from fully-qualified protobuf name to its proto package.
    ///
    /// Used by `rust_type_relative` to compute `super::`-based relative
    /// paths for cross-package references within the same compilation.
    package_of: HashMap<String, String>,
    /// Map from fully-qualified enum name to its resolved `enum_type` feature.
    ///
    /// The `enum_type` feature determines whether an enum is OPEN or CLOSED.
    /// It's resolved from the ENUM's own file → message → enum feature chain,
    /// NOT from the referencing field's chain. protoc does not propagate
    /// enum-level `enum_type` into field options (verified 2026-03), so
    /// callers must look this up via `is_enum_closed`.
    enum_closedness: HashMap<String, bool>,
    /// Map from fully-qualified enum name to its first declared value's
    /// number — the enum type's implicit default per spec. Non-zero only for
    /// closed (proto2 / editions-closed) enums; used to decide whether a bare
    /// enum field opened by an enum-type override needs an explicit generated
    /// default (`EnumValue::Known(first)` instead of the derived wire-zero).
    enum_first_value: HashMap<String, i32>,
    /// Enum FQN → proto names of its values whose generated item is
    /// `#[deprecated]`; see [`Self::enum_value_is_deprecated`].
    /// Built on first use, and consulted only when a field declares an explicit
    /// enum `default_value`, so the common path never walks the descriptor set.
    deprecated_enum_values: std::cell::OnceCell<HashMap<String, HashSet<String>>>,
    /// Map from fully-qualified protobuf element name to its source comment.
    ///
    /// Keys use dotted FQN form without a leading dot, matching the `proto_fqn`
    /// values already threaded through codegen: `"pkg.Message"`,
    /// `"pkg.Message.field_name"`, `"pkg.Enum.VALUE_NAME"`,
    /// `"pkg.Message.oneof_name"`.
    ///
    /// Built by walking each file's descriptor tree alongside its
    /// `SourceCodeInfo` (which uses index-based paths). This up-front
    /// translation means codegen call sites can look up comments by the
    /// proto FQN they already have, rather than threading index-based paths
    /// through every function signature.
    comment_map: Arc<HashMap<String, String>>,
    /// Nested-types module name of each message whose module is not named
    /// `snake_case(Name)`, keyed by the leading-dot FQN (`".pkg.Msg"`).
    ///
    /// [`deconflict_modules`] chooses the names. The ancillary trees under
    /// `__buffa` use the same name as the owned tree.
    nested_module_names: HashMap<String, String>,
    /// Proto FQNs of owned-view wrappers whose names collide with sibling views.
    renamed_owned_views: HashSet<String>,
    /// Variant paths (leading-dot form) resolved from
    /// `config.unboxed_oneof_fields` whose oneof variants are stored inline.
    /// Built once by [`resolve_unboxed_variants`](crate::oneof::resolve_unboxed_variants);
    /// never contains recursive variants. See [`oneof_unboxed`](Self::oneof_unboxed).
    unboxed_oneof_variants: Arc<HashSet<String>>,
    /// Singular message-field paths (leading-dot form) whose resolved
    /// [`PointerRepr`](crate::PointerRepr) is `Inline`. Built once by
    /// [`resolve_inlined_fields`](crate::oneof::resolve_inlined_fields); never
    /// contains recursive fields. [`pointer_repr`](Self::pointer_repr) demotes
    /// any raw `Inline` not in this set to `Box`.
    inlined_message_fields: Arc<HashSet<String>>,
    /// Non-fatal diagnostics accumulated during generation (e.g. an enum whose
    /// idiomatic CamelCase aliases were suppressed by a naming conflict).
    ///
    /// Interior-mutable so deeply-nested codegen helpers can record a warning
    /// through the shared `&CodeGenContext` without threading a sink through
    /// every signature. Drained by [`generate_with_diagnostics`] after
    /// generation; callers surface them as build warnings. The `RefCell` commits
    /// the context to single-threaded use; switch to a `Mutex` if package
    /// generation is ever parallelized.
    ///
    /// [`generate_with_diagnostics`]: crate::generate_with_diagnostics
    warnings: std::cell::RefCell<Vec<crate::CodeGenWarning>>,
    /// The messages generated with the table codec, planned by
    /// [`plan_table_codec`](Self::plan_table_codec). Unset, which is the same
    /// as empty, unless a table codec was requested.
    table_plan: std::cell::OnceCell<crate::table_plan::TablePlan>,
    /// Field-rename exceptions for `CodeGenConfig::idiomatic_field_names`:
    /// `(proto_name, field_number)` → final Rust source name, present only
    /// for fields whose context-free snake_case conversion was adjusted by a
    /// collision (see [`crate::field_names`]). Empty when the option is off
    /// or no collisions exist — the common case.
    field_renames: HashMap<(String, i32), String>,
    /// Oneof proto names that keep their verbatim spelling under
    /// `idiomatic_field_names` (their snake_case conversion collided).
    oneof_keep_verbatim: HashSet<String>,
    /// `(proto_name, field_number)` → Rust source name, for a field whose
    /// keyword-escaped identifier is also another member's name in at least
    /// one message that declares the field (see [`crate::field_names`]).
    keyword_field_renames: HashMap<(String, i32), String>,
    /// Proto oneof name → Rust source name; the oneof counterpart of
    /// `keyword_field_renames`.
    keyword_oneof_renames: HashMap<String, String>,
    /// Package-root import phase for `CodeGenConfig::idiomatic_imports`
    /// (file_per_package mode only). [`ImportsPhase::Off`] outside the
    /// two-pass window, so every path resolver below is a no-op by default.
    ///
    /// Interior-mutable for the same reason as `warnings`: the leaf path
    /// resolvers ([`rust_type_relative`](Self::rust_type_relative),
    /// [`root_runtime_path`](Self::root_runtime_path)) participate through
    /// the shared `&CodeGenContext` without threading a registry through
    /// every emission signature.
    ///
    /// [`ImportsPhase::Off`]: crate::imports::ImportsPhase::Off
    imports: std::cell::RefCell<crate::imports::ImportsPhase>,
}

/// The immediate child-package segment names directly under `package`.
///
/// For `package` `"foo"` and known packages `{foo, foo.oof, foo.bar.baz}`, this
/// is `{"oof", "bar"}` — the first segment after the `"foo."` prefix of each
/// deeper package. These are exactly the sub-package module names that will be
/// siblings of `foo`'s message-nesting modules.
fn child_package_segments(package: &str, all_packages: &HashSet<String>) -> HashSet<String> {
    let prefix = if package.is_empty() {
        String::new()
    } else {
        format!("{package}.")
    };
    all_packages
        .iter()
        .filter_map(|p| {
            let rest = if package.is_empty() {
                Some(p.as_str())
            } else {
                p.strip_prefix(&prefix)
            };
            rest.filter(|r| !r.is_empty())
                .map(|r| r.split('.').next().unwrap_or(r).to_string())
        })
        .collect()
}

/// Module names that cannot hold a message's nested types in any scope.
///
/// `self`, `super` and `crate` cannot name a module. The output of
/// `derive(Arbitrary)` starts its paths with `arbitrary::`, and beside a
/// module named `arbitrary` those paths resolve to the module. The name is
/// reserved whether or not
/// [`generate_arbitrary`](crate::CodeGenConfig::generate_arbitrary) is on, so
/// that a crate and a crate that refers to its types through `extern_path`
/// choose the same module.
const RESERVED_MODULE_NAMES: [&str; 4] = ["self", "super", "crate", "arbitrary"];

/// A module name that is taken at package level, in addition to
/// [`RESERVED_MODULE_NAMES`]: `__buffa::view::oneof` is the root of the
/// view-oneof tree, beside the view modules of the package's messages.
const PACKAGE_RESERVED_MODULE_NAME: &str = "oneof";

/// The nested-types module of a message that an exact `extern_path` entry
/// maps to `rust_path`: the name a buffa-generated crate gives the module
/// beside a type of that name. `package_level` is true for a message declared
/// in a package and false for a nested one. A sub-package or a second type of
/// the module's name in that crate does not show in the entry, and is not
/// accounted for.
fn extern_override_module(name: &str, rust_path: &str, package_level: bool) -> String {
    let type_name = last_path_segment(rust_path);
    let mut module = to_snake_case(name);
    if RESERVED_MODULE_NAMES.contains(&module.as_str())
        || (package_level && module == PACKAGE_RESERVED_MODULE_NAME)
        || module == type_name
    {
        module.push('_');
        while module == type_name {
            module.push('_');
        }
    }
    module
}

/// The last segment of a Rust path: the name a type declares in its module.
fn last_path_segment(rust_path: &str) -> &str {
    rust_path.rsplit("::").next().unwrap_or(rust_path)
}

/// Choose the nested-types module names for the messages of one scope: a
/// package's top-level messages, or the messages nested in one message.
///
/// `message_names` are the messages' proto names in declaration order.
/// `occupied` are the names a module cannot take in that scope, in addition to
/// [`RESERVED_MODULE_NAMES`]: sub-package segments (issue #135), the Rust
/// names of the scope's types, and at package level
/// [`PACKAGE_RESERVED_MODULE_NAME`]. Returns one module name per input
/// message, in the same order.
///
/// Each name is `snake_case(Name)` unless that is reserved or in `occupied`,
/// in which case `_` is appended until the candidate is unique against:
/// `occupied`, every message's raw module name, the `__buffa` sentinel, **and
/// every already-assigned deconflicted name**. That last set, kept in
/// `taken`, is what keeps two messages that would otherwise race to the same
/// slot distinct (e.g. `Oof` and `Oof_` alongside sub-packages `oof` and
/// `oof_` resolve to `oof__` and `oof___`, never both to `oof__`).
///
/// Colliding messages are assigned in a stable order (sorted by base name,
/// then by proto name), so the per-message result is independent of
/// declaration order: reordering the input files or messages never changes
/// which name a given message receives.
fn deconflict_modules(message_names: &[String], occupied: &HashSet<String>) -> Vec<String> {
    let bases: Vec<String> = message_names.iter().map(|n| to_snake_case(n)).collect();
    let is_occupied =
        |base: &String| RESERVED_MODULE_NAMES.contains(&base.as_str()) || occupied.contains(base);
    if !bases.iter().any(is_occupied) {
        return bases;
    }
    // Seed with everything fixed: the occupied names, the sentinel, and every
    // message's raw module name. Assigned deconflicted names are added as we go.
    let mut taken: HashSet<String> = occupied.clone();
    taken.insert(SENTINEL_MOD.to_string());
    taken.extend(bases.iter().cloned());

    // Result starts as the raw bases (correct for every non-colliding message),
    // and colliding messages overwrite their slot. Assign in a stable order so
    // the per-message suffix is independent of declaration order; two
    // colliding messages can't both grab the same slot.
    let mut out = bases.clone();
    let mut order: Vec<usize> = (0..bases.len()).collect();
    order.sort_by(|&a, &b| (&bases[a], &message_names[a]).cmp(&(&bases[b], &message_names[b])));
    for i in order {
        if !is_occupied(&bases[i]) {
            continue;
        }
        let mut candidate = format!("{}_", bases[i]);
        while taken.contains(&candidate) {
            candidate.push('_');
        }
        taken.insert(candidate.clone());
        out[i] = candidate;
    }
    out
}

/// The rustdoc note for a `kind` ("field" or "oneof") that the keyword-escape
/// plan renamed to `resolved` (`self__`).
fn keyword_rename_note(kind: &str, resolved: &str) -> String {
    let stem = resolved.trim_end_matches('_');
    format!(
        " Note: `{stem}_`, the usual Rust name of this {kind}, is the name of another \
         member of this message or of a message that declares the same {kind}, so this \
         {kind} is `{resolved}`."
    )
}

/// Parses a custom attribute string as one or more outer attributes.
///
/// The whole string must be `#[...]` attributes (`syn::Attribute::parse_outer`);
/// a `///` doc comment is one. A string with any other token is an error: a
/// bare `serde(skip)`, an inner attribute `#![...]`, or an attribute followed
/// by an item or a field. So is a string with no attribute in it.
fn parse_outer_attribute_string(attr_str: &str) -> syn::Result<proc_macro2::TokenStream> {
    use syn::parse::Parser as _;

    let parser = |input: syn::parse::ParseStream<'_>| {
        // `//!` lexes as `#![doc = "..."]`, so this covers it too.
        if input.peek(syn::Token![#]) && input.peek2(syn::Token![!]) {
            return Err(input.error("an inner attribute `#![...]` is not accepted; write `#[...]`"));
        }
        let attrs = input.call(syn::Attribute::parse_outer)?;
        if !input.is_empty() {
            return Err(input.error("expected an outer attribute of the form `#[...]`"));
        }
        if attrs.is_empty() {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "expected at least one `#[...]` attribute",
            ));
        }
        Ok(quote::quote!(#(#attrs)*))
    };
    parser.parse_str(attr_str)
}

/// Parses the custom attribute string of the rule `(path, attr_str)`,
/// reporting a string that is not one or more outer attributes as
/// `CodeGenError::InvalidCustomAttribute`.
fn parse_custom_attribute(
    path: &str,
    attr_str: &str,
) -> Result<proc_macro2::TokenStream, crate::CodeGenError> {
    parse_outer_attribute_string(attr_str).map_err(|err| {
        crate::CodeGenError::InvalidCustomAttribute {
            path: path.to_string(),
            attribute: attr_str.to_string(),
            detail: err.to_string(),
        }
    })
}

/// Checks every custom attribute rule of `config`, in the order of its six
/// attribute lists, whether or not the rule's path matches a generated item.
pub(crate) fn validate_custom_attributes(
    config: &crate::CodeGenConfig,
) -> Result<(), crate::CodeGenError> {
    [
        &config.type_attributes,
        &config.field_attributes,
        &config.message_attributes,
        &config.enum_attributes,
        &config.oneof_attributes,
        &config.oneof_struct_field_attributes,
    ]
    .into_iter()
    .flatten()
    .try_for_each(|(path, attr_str)| parse_custom_attribute(path, attr_str).map(drop))
}

impl<'a> CodeGenContext<'a> {
    /// Build a context from file descriptors, populating the type map.
    ///
    /// `effective_extern_paths` includes both user-provided mappings and any
    /// auto-injected defaults (e.g., the WKT mapping). These are computed by
    /// `crate::effective_extern_paths` before calling this constructor.
    ///
    /// File-level extern resolution (currently only `descriptor.proto` /
    /// `compiler/plugin.proto` → `buffa-descriptor`) is **not** applied by
    /// this constructor — use [`for_generate`](Self::for_generate), which
    /// computes and passes the file-level mappings, when generating code
    /// that may reference descriptor types.
    ///
    /// This constructor plans keyword-escaped member names over every file
    /// in `files`. `for_generate` plans them over the generated files only.
    pub fn new(
        files: &'a [FileDescriptorProto],
        config: &'a CodeGenConfig,
        effective_extern_paths: &[(String, String)],
    ) -> Self {
        Self::with_extern_resolution(files, config, effective_extern_paths, &[], None)
    }

    /// Build a context with both package-level and file-level extern
    /// mappings.
    ///
    /// `file_extern_paths` maps a `.proto` file's full path (as reported in
    /// `FileDescriptorProto.name`, e.g. `"google/protobuf/descriptor.proto"`)
    /// to a Rust module root. It takes priority over a package-level
    /// `effective_extern_paths` match, which lets two files in the same proto
    /// package (`google.protobuf`) resolve to different external crates —
    /// `descriptor.proto` types to `buffa-descriptor`, every other
    /// `google.protobuf` WKT to `buffa-types`. Without this split a single
    /// package-keyed mapping would route everything to one crate or the
    /// other.
    ///
    /// Per-type resolution priority (issue #111), most specific first: an
    /// **exact** `extern_path` entry for a type's FQN, then the **file-level**
    /// mapping above, then a **package/prefix** `extern_path` match, then the
    /// **local** package path. See [`resolve_type_path`].
    ///
    /// File-level mappings are an internal mechanism used for the
    /// auto-injected descriptor-types routing. They are not part of the
    /// public `CodeGenConfig` API; user-facing `extern_path` entries are keyed
    /// by proto package *or* type FQN.
    ///
    /// `generated_files` names the files that this run generates. Only their
    /// messages take part in the keyword-escape plan
    /// ([`crate::field_names::plan_keyword_escapes`]); `None` means every
    /// file.
    pub(crate) fn with_extern_resolution(
        files: &'a [FileDescriptorProto],
        config: &'a CodeGenConfig,
        effective_extern_paths: &[(String, String)],
        file_extern_paths: &[(String, String)],
        generated_files: Option<&HashSet<String>>,
    ) -> Self {
        let mut type_map = HashMap::new();
        let mut package_of = HashMap::new();
        let mut enum_closedness = HashMap::new();
        let mut nested_module_names = HashMap::new();

        // Reuse the corpus-wide state a caller precomputed with
        // `SharedCorpusContext::new`: it is identical for the same `files`
        // and oneof/pointer-repr rules regardless of `effective_extern_paths`
        // (the one thing that legitimately varies per call in a
        // one-crate-per-package workspace), so this is an `Arc` clone
        // instead of a fresh corpus-wide walk. `generate` has already
        // checked that the context matches this call; this entry point is
        // infallible, so it only asserts in debug builds.
        let shared = match &config.shared_corpus_context {
            Some(shared) => {
                debug_assert!(
                    shared.check(files, config).is_ok(),
                    "shared_corpus_context does not match this call's files or rules"
                );
                shared.clone()
            }
            None => crate::SharedCorpusContext::new(files, config),
        };
        let unboxed_oneof_variants = Arc::clone(shared.unboxed_oneof_variants());
        let inlined_message_fields = Arc::clone(shared.inlined_message_fields());
        let comment_map = Arc::clone(shared.comment_map());

        // Pre-pass: collect every package, and the top-level message names and
        // Rust type names of each, in the descriptor set. Extern packages are
        // included: without them a consumer emits `money::Currency` where the
        // owning crate emits `money_::Currency`.
        let mut all_packages: HashSet<String> = HashSet::new();
        let mut pkg_message_names: HashMap<String, Vec<String>> = HashMap::new();
        let mut pkg_type_names: HashMap<String, HashSet<String>> = HashMap::new();
        for file in files {
            let package = file.package.as_deref().unwrap_or("");
            all_packages.insert(package.to_string());
            let file_root = file
                .name
                .as_deref()
                .and_then(|n| resolve_file_extern(n, file_extern_paths));
            let local_module = package_module_path(package);
            let messages = file.message_type.iter().map(|m| (m.name.as_ref(), true));
            let enums = file.enum_type.iter().map(|e| (e.name.as_ref(), false));
            for (name, is_message) in messages.chain(enums) {
                let Some(name) = name else { continue };
                // A per-type `extern_path` override (issue #111) makes the
                // type extern: it emits no local item, so it must not
                // reserve a name in this scope's deconfliction (#135).
                let fqn = if package.is_empty() {
                    format!(".{name}")
                } else {
                    format!(".{package}.{name}")
                };
                if effective_extern_paths
                    .iter()
                    .any(|(proto, _)| proto == &fqn)
                {
                    continue;
                }
                let (rust_path, _) = resolve_type_path(
                    &fqn,
                    name,
                    file_root,
                    &local_module,
                    effective_extern_paths,
                    &config.type_name_prefix,
                );
                pkg_type_names
                    .entry(package.to_string())
                    .or_default()
                    .insert(last_path_segment(&rust_path).to_string());
                if is_message {
                    pkg_message_names
                        .entry(package.to_string())
                        .or_default()
                        .push(name.clone());
                }
            }
        }

        // Resolve the deconflicted nested-types module name for every top-level
        // message, batched per package so racing deconflictions stay distinct.
        // Each package is an independent scope, so the populated map is the same
        // regardless of `pkg_message_names` iteration order.
        for (package, names) in &pkg_message_names {
            let mut occupied = child_package_segments(package, &all_packages);
            // A sub-package named `self`, `super` or `crate` is the module
            // `crate_` (`escape_mod_ident`).
            let escaped: Vec<String> = ["self", "super", "crate"]
                .iter()
                .filter(|name| occupied.contains(**name))
                .map(|name| escape_path_keyword(name).into_owned())
                .collect();
            occupied.extend(escaped);
            occupied.insert(PACKAGE_RESERVED_MODULE_NAME.to_string());
            if let Some(type_names) = pkg_type_names.get(package) {
                occupied.extend(type_names.iter().cloned());
            }
            let modules = deconflict_modules(names, &occupied);
            for (name, module) in names.iter().zip(modules) {
                if module == to_snake_case(name) {
                    continue;
                }
                let fqn = if package.is_empty() {
                    format!(".{name}")
                } else {
                    format!(".{package}.{name}")
                };
                nested_module_names.insert(fqn, module);
            }
        }

        for file in files {
            let package = file.package.as_deref().unwrap_or("");
            let file_features = features::for_file(file);
            let proto_prefix = if package.is_empty() {
                String::from(".")
            } else {
                format!(".{}.", package)
            };

            // The file-level extern root (the internal descriptor.proto →
            // buffa-descriptor split) and the local package module. Per-type
            // resolution (issue #111) layers exact/longest-prefix `extern_path`
            // matching on top, via `resolve_type_path`, which preserves the
            // historic priority: per-type exact → file-level → package prefix →
            // local. The file-level check still outranks a package prefix so two
            // files in the same proto package can route to different crates
            // (descriptor.proto → buffa-descriptor, timestamp.proto →
            // buffa-types).
            let file_root = file
                .name
                .as_deref()
                .and_then(|n| resolve_file_extern(n, file_extern_paths));
            let local_module = package_module_path(package);

            // Register top-level messages
            for msg in &file.message_type {
                if let Some(name) = &msg.name {
                    let fqn = format!("{}{}", proto_prefix, name);
                    let (rust_path, is_extern) = resolve_type_path(
                        &fqn,
                        name,
                        file_root,
                        &local_module,
                        effective_extern_paths,
                        &config.type_name_prefix,
                    );

                    // The module the message's nested types are in: the
                    // resolved path's parent plus the module name. The name
                    // was chosen above, except for a message with an exact
                    // `extern_path` entry, which the pre-pass skips.
                    let is_exact_override = effective_extern_paths
                        .iter()
                        .any(|(proto, _)| proto == &fqn);
                    let module = if is_exact_override {
                        extern_override_module(name, &rust_path, true)
                    } else {
                        nested_module_names
                            .get(&fqn)
                            .cloned()
                            .unwrap_or_else(|| to_snake_case(name))
                    };
                    let parent_mod = if is_extern {
                        match rust_path.rsplit_once("::") {
                            Some((parent, _)) => format!("{parent}::{module}"),
                            None => module,
                        }
                    } else {
                        join_mod(&local_module, &module)
                    };

                    type_map.insert(fqn.clone(), rust_path);
                    package_of.insert(fqn.clone(), package.to_string());
                    register_nested_types(
                        &mut type_map,
                        &mut package_of,
                        &mut nested_module_names,
                        NestedRegistrationCtx {
                            package,
                            extern_paths: effective_extern_paths,
                            type_name_prefix: &config.type_name_prefix,
                        },
                        &fqn,
                        &parent_mod,
                        msg,
                    );
                    register_nested_enum_closedness(
                        &mut enum_closedness,
                        &fqn,
                        &file_features,
                        msg,
                    );
                }
            }

            // Register top-level enums
            for enum_type in &file.enum_type {
                if let Some(name) = &enum_type.name {
                    let fqn = format!("{}{}", proto_prefix, name);
                    let (rust_path, _) = resolve_type_path(
                        &fqn,
                        name,
                        file_root,
                        &local_module,
                        effective_extern_paths,
                        &config.type_name_prefix,
                    );
                    type_map.insert(fqn.clone(), rust_path);
                    package_of.insert(fqn.clone(), package.to_string());
                    register_enum_closedness(&mut enum_closedness, &fqn, &file_features, enum_type);
                }
            }
        }

        // Plan field and oneof names up front so every emission site resolves
        // the same Rust name for a member. Both plans' warnings are seeded
        // into the sink now and drained with the rest after generation.
        let (field_renames, oneof_keep_verbatim, mut plan_warnings) =
            if config.idiomatic_field_names {
                let plan = crate::field_names::plan_field_names(files);
                (plan.field_renames, plan.oneof_keep_verbatim, plan.warnings)
            } else {
                (HashMap::new(), HashSet::new(), Vec::new())
            };
        let keyword_plan = crate::field_names::plan_keyword_escapes(
            files,
            config.idiomatic_field_names,
            &field_renames,
            &oneof_keep_verbatim,
            generated_files,
        );
        plan_warnings.extend(keyword_plan.warnings);

        Self {
            files,
            config,
            type_map,
            package_of,
            enum_closedness,
            // Only consulted by opened-enum default handling (a bare open
            // enum can otherwise never have a non-zero first value), so the
            // walk is skipped entirely for the default configuration.
            enum_first_value: if config.has_enum_type_overrides() {
                collect_enum_first_values(files)
            } else {
                HashMap::new()
            },
            deprecated_enum_values: std::cell::OnceCell::new(),
            comment_map,
            nested_module_names,
            renamed_owned_views: crate::owned_view::plan_renames(files, config, generated_files),
            unboxed_oneof_variants,
            inlined_message_fields,
            table_plan: std::cell::OnceCell::new(),
            field_renames,
            oneof_keep_verbatim,
            keyword_field_renames: keyword_plan.field_renames,
            keyword_oneof_renames: keyword_plan.oneof_renames,
            warnings: std::cell::RefCell::new(plan_warnings),
            imports: std::cell::RefCell::new(crate::imports::ImportsPhase::Off),
        }
    }

    /// The owned-view wrapper name in both its declaration and re-exports.
    pub(crate) fn owned_view_ident(&self, proto_fqn: &str, rust_name: &str) -> proc_macro2::Ident {
        let suffix = if self.renamed_owned_views.contains(proto_fqn) {
            "OwnedView_"
        } else {
            "OwnedView"
        };
        quote::format_ident!("{rust_name}{suffix}")
    }

    /// The Rust source name for a proto field, before
    /// [`make_field_ident`](crate::idents::make_field_ident) escapes it.
    ///
    /// With `idiomatic_field_names` off this is the proto name verbatim.
    /// With it on, the name is snake_case-converted, unless the collision
    /// plan recorded an exception for `(name, number)`. In both modes, a
    /// rename that the keyword-escape plan recorded for `(name, number)`
    /// replaces the result; such a name (`self__`) needs no escaping. See
    /// [`crate::field_names`].
    pub(crate) fn field_rust_name<'n>(&'n self, name: &'n str, number: i32) -> Cow<'n, str> {
        if !self.keyword_field_renames.is_empty() {
            if let Some(renamed) = self.keyword_field_renames.get(&(name.to_string(), number)) {
                return Cow::Borrowed(renamed.as_str());
            }
        }
        crate::field_names::planned_field_name(
            self.config.idiomatic_field_names,
            &self.field_renames,
            name,
            number,
        )
    }

    /// The Rust field identifier for a proto field:
    /// [`field_rust_name`](Self::field_rust_name) plus keyword escaping.
    pub(crate) fn field_ident(&self, name: &str, number: i32) -> proc_macro2::Ident {
        crate::idents::make_field_ident(&self.field_rust_name(name, number))
    }

    /// The Rust source name for a oneof, before
    /// [`make_field_ident`](crate::idents::make_field_ident) escapes it.
    ///
    /// Mirrors [`field_rust_name`](Self::field_rust_name); a oneof whose
    /// conversion collided keeps its verbatim proto name.
    pub(crate) fn oneof_rust_name<'n>(&'n self, name: &'n str) -> Cow<'n, str> {
        if !self.keyword_oneof_renames.is_empty() {
            if let Some(renamed) = self.keyword_oneof_renames.get(name) {
                return Cow::Borrowed(renamed.as_str());
            }
        }
        crate::field_names::planned_oneof_name(
            self.config.idiomatic_field_names,
            &self.oneof_keep_verbatim,
            name,
        )
    }

    /// The Rust field identifier for a oneof:
    /// [`oneof_rust_name`](Self::oneof_rust_name) plus keyword escaping.
    pub(crate) fn oneof_ident(&self, name: &str) -> proc_macro2::Ident {
        crate::idents::make_field_ident(&self.oneof_rust_name(name))
    }

    /// Doc note for a field whose Rust name was adjusted to resolve a
    /// collision. Returns `None` when neither plan adjusted the name; the
    /// ``Field N: `name` `` doc tag then gives the proto name.
    pub(crate) fn field_rename_note(&self, name: &str, number: i32) -> Option<String> {
        if !self.keyword_field_renames.is_empty() {
            if let Some(resolved) = self.keyword_field_renames.get(&(name.to_string(), number)) {
                return Some(keyword_rename_note("field", resolved));
            }
        }
        if !self.config.idiomatic_field_names || self.field_renames.is_empty() {
            return None;
        }
        let resolved = self.field_renames.get(&(name.to_string(), number))?;
        Some(format!(
            " Note: the snake_case conversion of `{name}` collides with another \
             member of this message; the Rust name was adjusted to `{resolved}` \
             (`_f<n>` suffixes carry the field number)."
        ))
    }

    /// Doc note for a oneof that the keyword-escape plan renamed; `None` for
    /// every other oneof.
    pub(crate) fn oneof_rename_note(&self, name: &str) -> Option<String> {
        let resolved = self.keyword_oneof_renames.get(name)?;
        Some(keyword_rename_note("oneof", resolved))
    }

    /// `#[allow(non_snake_case)]` when any of `msg`'s emitted member names —
    /// non-oneof-member fields and real oneofs, after `idiomatic_field_names`
    /// resolution — contains an uppercase character (the rustc lint's
    /// trigger; proto identifiers are ASCII). Empty for conforming messages,
    /// so their generated output is unchanged.
    ///
    /// Applied at the struct and impl level (struct declarations and the
    /// setter / `Deserialize` / `has_*` / owned-view-wrapper impls) rather
    /// than per member, so it covers the pub fields *and* every method and
    /// local whose name derives from them. Detection is independent of
    /// `idiomatic_field_names`: a verbatim camelCase proto compiled with the
    /// option off gets the same scoped allows, keeping consumer crates
    /// warning-free either way.
    pub(crate) fn message_non_snake_attr(&self, msg: &DescriptorProto) -> proc_macro2::TokenStream {
        let non_snake = |s: &str| s.contains(|c: char| c.is_ascii_uppercase());
        let mut real_oneofs: HashSet<i32> = HashSet::new();
        let mut found = false;
        for field in &msg.field {
            let Some(name) = field.name.as_deref() else {
                continue;
            };
            // Mirrors `impl_message::is_real_oneof_member` (not imported to
            // keep context.rs free of emission-module dependencies).
            if field.oneof_index.is_some() && !field.proto3_optional.unwrap_or(false) {
                if let Some(idx) = field.oneof_index {
                    real_oneofs.insert(idx);
                }
                continue;
            }
            if non_snake(&self.field_rust_name(name, field.number.unwrap_or(0))) {
                found = true;
                break;
            }
        }
        if !found {
            for (idx, oneof) in msg.oneof_decl.iter().enumerate() {
                let Some(name) = oneof.name.as_deref() else {
                    continue;
                };
                if !real_oneofs.contains(&i32::try_from(idx).unwrap_or(i32::MAX)) {
                    continue;
                }
                if non_snake(&self.oneof_rust_name(name)) {
                    found = true;
                    break;
                }
            }
        }
        if found {
            quote::quote! { #[allow(non_snake_case)] }
        } else {
            proc_macro2::TokenStream::new()
        }
    }

    /// Record a non-fatal diagnostic to surface as a build warning.
    pub(crate) fn warn(&self, warning: crate::CodeGenWarning) {
        self.warnings.borrow_mut().push(warning);
    }

    /// Drain the diagnostics accumulated during generation.
    ///
    /// `pub(crate)` so it can only be called from [`generate_with_diagnostics`]
    /// after all packages are generated — draining mid-flight would truncate the
    /// diagnostic stream.
    pub(crate) fn take_warnings(&self) -> Vec<crate::CodeGenWarning> {
        self.warnings.take()
    }

    /// Truncate the warning sink back to `len` entries.
    ///
    /// Used by the `idiomatic_imports` collection pass, whose dry-run
    /// generation would otherwise record every diagnostic twice.
    pub(crate) fn truncate_warnings(&self, len: usize) {
        self.warnings.borrow_mut().truncate(len);
    }

    /// The number of warnings recorded so far (a mark for
    /// [`truncate_warnings`](Self::truncate_warnings)).
    pub(crate) fn warnings_len(&self) -> usize {
        self.warnings.borrow().len()
    }

    /// Look up the proto package that owns a fully-qualified type name.
    ///
    /// `proto_fqn` is the leading-dot form (e.g. `.my.pkg.MyMessage`).
    /// Returns `None` when the type is not in the descriptor set.
    pub(crate) fn package_of(&self, proto_fqn: &str) -> Option<&str> {
        self.package_of.get(proto_fqn).map(String::as_str)
    }

    // ── Package-root import registry (idiomatic_imports) ────────────────

    /// Enter the collection phase: subsequent package-root path
    /// resolutions are recorded instead of shortened.
    pub(crate) fn imports_begin_collecting(&self) {
        *self.imports.borrow_mut() =
            crate::imports::ImportsPhase::Collecting(std::collections::BTreeSet::new());
    }

    /// Leave the collection phase, returning the recorded paths.
    pub(crate) fn imports_take_collected(&self) -> std::collections::BTreeSet<String> {
        match self.imports.replace(crate::imports::ImportsPhase::Off) {
            crate::imports::ImportsPhase::Collecting(set) => set,
            _ => std::collections::BTreeSet::new(),
        }
    }

    /// Enter the resolution phase with assigned bindings.
    pub(crate) fn imports_set_resolving(&self, imports: crate::imports::RootImports) {
        *self.imports.borrow_mut() = crate::imports::ImportsPhase::Resolving(imports);
    }

    /// Reset to [`ImportsPhase::Off`] after a package is generated, so
    /// state never leaks into the next package.
    ///
    /// [`ImportsPhase::Off`]: crate::imports::ImportsPhase::Off
    pub(crate) fn imports_reset(&self) {
        *self.imports.borrow_mut() = crate::imports::ImportsPhase::Off;
    }

    /// The `use` block backing the current package's assigned short names
    /// (empty unless in the resolution phase).
    pub(crate) fn imports_use_block(&self) -> proc_macro2::TokenStream {
        match &*self.imports.borrow() {
            crate::imports::ImportsPhase::Resolving(imports) => imports.use_items(),
            _ => proc_macro2::TokenStream::new(),
        }
    }

    /// Route a package-root type path through the import registry.
    ///
    /// `nesting` is the emitting scope's module depth below the package
    /// root; only depth-0 emissions land in the package-root scope where
    /// the `use` block is visible, so anything deeper passes through
    /// unchanged — as does everything when the registry is off.
    fn root_path(&self, path: String, nesting: usize) -> String {
        if nesting != 0 {
            return path;
        }
        match &mut *self.imports.borrow_mut() {
            crate::imports::ImportsPhase::Off => path,
            crate::imports::ImportsPhase::Collecting(set) => {
                if crate::imports::shortenable(&path) {
                    set.insert(path.clone());
                }
                path
            }
            crate::imports::ImportsPhase::Resolving(imports) => match imports.resolve(&path) {
                Some(short) => short.to_string(),
                None => path,
            },
        }
    }

    /// Route a runtime/prelude type's canonical qualified path through the
    /// import registry, returning the tokens to emit.
    ///
    /// Same depth-0 gating as [`root_path`](Self::root_path); `canonical`
    /// must be one of the `RUNTIME_IMPORTS` paths in `imports.rs`.
    pub(crate) fn root_runtime_path(
        &self,
        canonical: &str,
        nesting: usize,
    ) -> proc_macro2::TokenStream {
        crate::idents::rust_path_to_tokens(&self.root_path(canonical.to_string(), nesting))
    }

    /// Returns the name of the module that holds the nested types of a
    /// top-level message.
    ///
    /// `package` is the proto package (empty for none), `name` the message's
    /// proto name. The module is `snake_case(name)`, with `_` appended until
    /// the name is free when it is taken in the package: `oof_` when
    /// `message Oof` is beside `package <pkg>.oof` (issue #135), `item_` for
    /// `message item`, whose struct has the module's name, and `crate_`,
    /// `arbitrary_` and `oneof_` for `message Crate`, `message Arbitrary` and
    /// `message Oneof`. Both emission and reference resolution use this
    /// value, so they agree.
    ///
    /// Returns `snake_case(name)` for a name that is not a top-level message
    /// of `package`, and for a message that has a per-type `extern_path`
    /// entry.
    pub fn nested_module_name(&self, package: &str, name: &str) -> String {
        if package.is_empty() {
            self.message_module_name(name)
        } else {
            self.message_module_name(&format!("{package}.{name}"))
        }
    }

    /// Returns the name of the module that holds the nested types of the
    /// message `proto_fqn`, at any nesting level. The rule is that of
    /// [`nested_module_name`](Self::nested_module_name), applied in the scope
    /// that declares the message: its package, or its enclosing message.
    ///
    /// `proto_fqn` is the dotless form (`"pkg.Outer.Inner"`).
    pub(crate) fn message_module_name(&self, proto_fqn: &str) -> String {
        self.nested_module_names
            .get(&format!(".{proto_fqn}"))
            .cloned()
            .unwrap_or_else(|| to_snake_case(proto_fqn.rsplit('.').next().unwrap_or(proto_fqn)))
    }

    /// Build a context matching what [`generate()`](crate::generate) uses
    /// internally.
    ///
    /// Computes effective extern paths (user-provided + auto-injected WKT
    /// mapping to `buffa-types` + auto-injected `descriptor.proto` /
    /// `compiler/plugin.proto` file-level mapping to `buffa-descriptor`) and
    /// builds the type map from them.
    ///
    /// Convenience for downstream generators (e.g. `connectrpc-codegen`)
    /// that emit code alongside buffa's message types and need identical
    /// type-path resolution. Using this instead of [`new()`](Self::new) +
    /// manual extern-path computation ensures zero drift with buffa's own
    /// generation.
    pub fn for_generate(
        files: &'a [FileDescriptorProto],
        files_to_generate: &[String],
        config: &'a CodeGenConfig,
    ) -> Self {
        // A malformed entry is an error in `generate()`, and matches no type here.
        let normalized =
            crate::normalize_extern_paths(config).unwrap_or(std::borrow::Cow::Borrowed(config));
        let paths = crate::effective_extern_paths(files, files_to_generate, &normalized);
        let file_paths = crate::effective_file_extern_paths(files_to_generate, &normalized);
        let generated_files: HashSet<String> = files_to_generate.iter().cloned().collect();
        Self::with_extern_resolution(files, config, &paths, &file_paths, Some(&generated_files))
    }

    /// Look up the Rust type path for a fully-qualified protobuf type name.
    ///
    /// Keywords in the path are as [`type_map`](Self::type_map) describes, so
    /// turn it into tokens with
    /// [`rust_path_to_tokens`](crate::idents::rust_path_to_tokens).
    pub fn rust_type(&self, proto_fqn: &str) -> Option<&str> {
        self.type_map.get(proto_fqn).map(|s| s.as_str())
    }

    /// Look up the source comment for a protobuf element by FQN.
    ///
    /// `fqn` uses the same dotted form as `proto_fqn` throughout codegen
    /// (no leading dot). For sub-elements, append the element name:
    /// - Message: `"pkg.Message"`
    /// - Field: `"pkg.Message.field_name"`
    /// - Enum value: `"pkg.Enum.VALUE_NAME"`
    /// - Oneof: `"pkg.Message.oneof_name"`
    pub fn comment(&self, fqn: &str) -> Option<&str> {
        self.comment_map.get(fqn).map(|s| s.as_str())
    }

    /// Look up whether an enum (by fully-qualified proto name) is closed.
    ///
    /// Returns `None` if the enum is not in this compilation set (e.g., an
    /// extern_path type), in which case callers should fall back to the
    /// referencing field's feature chain (correct for proto2/proto3 where
    /// `enum_type` is file-level anyway).
    pub fn is_enum_closed(&self, proto_fqn: &str) -> Option<bool> {
        self.enum_closedness.get(proto_fqn).copied()
    }

    /// Look up an enum's first declared value number — its implicit default
    /// per spec. `None` for enums not in this compilation set (extern_path).
    pub(crate) fn enum_first_value(&self, proto_fqn: &str) -> Option<i32> {
        self.enum_first_value.get(proto_fqn).copied()
    }

    /// Whether the generated item for the enum value `value_name` of enum
    /// `proto_fqn` is `#[deprecated]`, by the rule in
    /// [`deprecated_items`](crate::enumeration::deprecated_items).
    /// `proto_fqn` is the dotted form used by
    /// `FieldDescriptorProto::type_name` (`.pkg.Enum`, `.pkg.Msg.Nested`).
    ///
    /// Enums imported from a dependency file are in `files` along with the
    /// compilation set's own, so an `extern_path` remap still resolves here and
    /// this build emits its own guard — the remapped Rust type is a different
    /// item whose deprecation state we cannot see, and a missing guard would
    /// only warn inside the other crate's generated code.
    pub(crate) fn enum_value_is_deprecated(&self, proto_fqn: &str, value_name: &str) -> bool {
        self.deprecated_enum_values
            .get_or_init(|| collect_deprecated_enum_values(self.files))
            .get(proto_fqn)
            .is_some_and(|names| names.contains(value_name))
    }

    /// Look up the Rust type path relative to the current code generation
    /// scope.
    ///
    /// `current_package` is the proto package (e.g., `"google.protobuf"`).
    /// `nesting` is the number of message module levels the generated code
    /// sits inside (0 for struct fields and impls at the package level,
    /// 1 for oneof enums inside a message module, etc.).
    ///
    /// - **Same package**: strips the package prefix and prepends `super::`
    ///   for each nesting level.
    /// - **Cross package (local)**: navigates via `super::` to the common
    ///   ancestor, then descends into the target package. This works
    ///   regardless of where the module tree is placed in the user's crate.
    /// - **Cross package (extern)**: returns the absolute extern path as-is.
    pub fn rust_type_relative(
        &self,
        proto_fqn: &str,
        current_package: &str,
        nesting: usize,
    ) -> Option<String> {
        let full_path = self.type_map.get(proto_fqn)?;

        // Extern types use absolute paths (starting with `::` or `crate::`)
        // and need no relative resolution — they work from any module position.
        if full_path.starts_with("::") || full_path.starts_with("crate::") {
            return Some(self.root_path(full_path.clone(), nesting));
        }

        let target_package = self
            .package_of
            .get(proto_fqn)
            .map(|s| s.as_str())
            .unwrap_or("");

        // Extract the type's path within its package (everything after the
        // package module prefix).
        let target_rust_module = package_module_path(target_package);
        let type_suffix = if target_rust_module.is_empty() {
            full_path.as_str()
        } else {
            full_path
                .strip_prefix(&format!("{}::", target_rust_module))
                .unwrap_or(full_path)
        };

        if current_package == target_package {
            // Same package — just the type suffix, with super:: for nesting.
            if nesting == 0 {
                return Some(type_suffix.to_string());
            }
            let supers = (0..nesting).map(|_| "super").collect::<Vec<_>>().join("::");
            return Some(format!("{}::{}", supers, type_suffix));
        }

        // Cross-package local type: compute a super::-based relative path.
        let current_parts: Vec<&str> = if current_package.is_empty() {
            vec![]
        } else {
            current_package.split('.').collect()
        };
        let target_parts: Vec<&str> = if target_package.is_empty() {
            vec![]
        } else {
            target_package.split('.').collect()
        };

        // Find the length of the common package prefix.
        let common_len = current_parts
            .iter()
            .zip(&target_parts)
            .take_while(|(a, b)| a == b)
            .count();

        // Navigate up: one super:: per remaining current package segment,
        // plus one per nesting level (message module depth).
        let up_count = (current_parts.len() - common_len) + nesting;

        // Navigate down: target package segments beyond the common prefix.
        let down_parts = &target_parts[common_len..];

        let mut segments: Vec<Cow<'_, str>> = vec!["super".into(); up_count];
        segments.extend(down_parts.iter().map(|part| escape_path_keyword(part)));

        // Append the type's within-package path.
        let mut result = segments.join("::");
        if !result.is_empty() {
            result.push_str("::");
        }
        result.push_str(type_suffix);

        Some(self.root_path(result, nesting))
    }

    /// Like [`rust_type_relative`](Self::rust_type_relative) but returns the
    /// path split at the target-package boundary.
    ///
    /// Ancillary kinds (views, oneof enums) live in the `__buffa::<kind>::`
    /// sub-tree of each package; callers compose the final path as
    /// `to_package + "::__buffa::" + <kind> + "::" + within_package`.
    ///
    /// `nesting` is the **total** module depth of the caller's emission
    /// scope below the current package root — i.e. message-nesting plus any
    /// `__buffa::<kind>::` levels the caller is already inside (0 for owned
    /// types, +2 for `__buffa::view::`, +3 for `__buffa::view::oneof::`).
    pub fn rust_type_relative_split(
        &self,
        proto_fqn: &str,
        current_package: &str,
        nesting: usize,
    ) -> Option<SplitPath> {
        let full_path = self.type_map.get(proto_fqn)?;

        let target_package = self
            .package_of
            .get(proto_fqn)
            .map(|s| s.as_str())
            .unwrap_or("");

        // Compute the type's path within its package (everything after the
        // package module prefix). For extern types the prefix is the
        // configured rust_module (e.g. `::buffa_types::google::protobuf`),
        // not the bare dotted package, so derive it the same way `new()`
        // populated the map.
        let target_rust_module = if full_path.starts_with("::") || full_path.starts_with("crate::")
        {
            // Reconstruct the extern module prefix by stripping the
            // within-package suffix length. We know the proto FQN's
            // within-package portion (FQN minus package), so the full_path's
            // last N segments correspond to it.
            //
            // Simpler: re-derive via `resolve_extern_prefix` would need the
            // original extern_paths list. Instead, compute within-package
            // from the proto FQN (which we know) and slice full_path.
            let fqn_no_dot = proto_fqn.strip_prefix('.').unwrap_or(proto_fqn);
            let within_proto = if target_package.is_empty() {
                fqn_no_dot
            } else {
                fqn_no_dot
                    .strip_prefix(target_package)
                    .and_then(|s| s.strip_prefix('.'))
                    .unwrap_or(fqn_no_dot)
            };
            // within_proto is dotted (e.g. "Outer.Inner"); within full_path
            // it's `outer::Inner` (snake_case modules + final PascalCase).
            // Count the segments and strip that many from full_path to recover
            // the module the type lives in.
            //
            // For paths buffa builds itself (`<rust_module>::<within>`) and for
            // per-type `extern_path` overrides whose target mirrors the proto
            // nesting (the sensible case — e.g. mapping to another
            // buffa-generated crate), `full_segs.len() >= within_segs`. A
            // pathological override that maps a deeply-nested type to a shorter
            // Rust path can't have a matching `__buffa::` view/oneof tree
            // anyway, so we clamp with `saturating_sub` rather than panic and
            // let the (unresolvable) reference surface as a normal compile error.
            let within_segs = within_proto.split('.').count();
            let full_segs: Vec<&str> = full_path.split("::").collect();
            let cut = full_segs.len().saturating_sub(within_segs);
            full_segs[..cut].join("::")
        } else {
            package_module_path(target_package)
        };

        let type_suffix = if target_rust_module.is_empty() {
            full_path.as_str()
        } else {
            full_path
                .strip_prefix(&format!("{}::", target_rust_module))
                .unwrap_or(full_path)
        };

        // Extern: absolute path; nesting irrelevant.
        if full_path.starts_with("::") || full_path.starts_with("crate::") {
            return Some(SplitPath {
                to_package: target_rust_module,
                within_package: type_suffix.to_string(),
                is_extern: true,
            });
        }

        if current_package == target_package {
            let to_package = if nesting == 0 {
                String::new()
            } else {
                (0..nesting).map(|_| "super").collect::<Vec<_>>().join("::")
            };
            return Some(SplitPath {
                to_package,
                within_package: type_suffix.to_string(),
                is_extern: false,
            });
        }

        // Cross-package local.
        let current_parts: Vec<&str> = if current_package.is_empty() {
            vec![]
        } else {
            current_package.split('.').collect()
        };
        let target_parts: Vec<&str> = if target_package.is_empty() {
            vec![]
        } else {
            target_package.split('.').collect()
        };
        let common_len = current_parts
            .iter()
            .zip(&target_parts)
            .take_while(|(a, b)| a == b)
            .count();
        let up_count = (current_parts.len() - common_len) + nesting;
        let down_parts = &target_parts[common_len..];

        let mut segments: Vec<Cow<'_, str>> = vec!["super".into(); up_count];
        segments.extend(down_parts.iter().map(|part| escape_path_keyword(part)));

        Some(SplitPath {
            to_package: segments.join("::"),
            within_package: type_suffix.to_string(),
            is_extern: false,
        })
    }

    /// Collect custom attributes matching a fully-qualified proto path.
    ///
    /// Returns a `TokenStream` of all `#[...]` attributes whose path prefix
    /// matches `fqn`. Each attribute string must parse as one or more outer
    /// attributes (`syn::Attribute::parse_outer`) with no tokens left over,
    /// so the caller can interpolate the result directly into `quote!`.
    ///
    /// `fqn` uses dotted form without a leading dot (e.g., `"my.pkg.MyMessage"`).
    ///
    /// # Errors
    ///
    /// Returns `CodeGenError::InvalidCustomAttribute` if any matching attribute
    /// string does not parse as one or more `#[...]` attributes.
    pub(crate) fn matching_attributes(
        attrs: &[(String, String)],
        fqn: &str,
    ) -> Result<proc_macro2::TokenStream, crate::CodeGenError> {
        if attrs.is_empty() {
            return Ok(proc_macro2::TokenStream::new());
        }
        let fqn_dotted = format!(".{fqn}");
        let mut tokens = proc_macro2::TokenStream::new();
        for (prefix, attr_str) in attrs {
            if matches_proto_prefix(prefix, &fqn_dotted) {
                tokens.extend(parse_custom_attribute(prefix, attr_str)?);
            }
        }
        Ok(tokens)
    }

    /// Resolve the [`BytesRepr`](crate::BytesRepr) for a `bytes` field at the
    /// given proto path.
    ///
    /// `field_fqn` is the fully-qualified proto field path, e.g.,
    /// `".my.pkg.MyMessage.data"`. Rules in `config.bytes_fields` are matched
    /// using proto-segment-aware prefix matching (`"."` matches all,
    /// `".my.pkg"` matches `".my.pkg.Msg.data"` but not `".my.pkgs.X.data"`);
    /// the **last** matching rule wins, letting a specific override follow a
    /// broad default. Fields matching no rule use
    /// [`BytesRepr::Vec`](crate::BytesRepr::Vec).
    pub fn bytes_repr(&self, field_fqn: &str) -> crate::BytesRepr {
        self.config
            .bytes_fields
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, field_fqn))
            .map_or(crate::BytesRepr::default(), |(_, repr)| repr.clone())
    }

    /// Whether this message stores unknown fields.
    ///
    /// Starts from [`CodeGenConfig::preserve_unknown_fields`] and applies
    /// [`CodeGenConfig::preserve_unknown_fields_in`]; the **last** matching
    /// rule wins. Rules use proto-segment-aware prefix matching, so a rule
    /// naming a message also covers the messages nested inside it, while a
    /// rule naming a nested message does not cover its enclosing message.
    /// `msg_fqn` is the message's proto path, with or without a leading dot
    /// (`"pkg.Msg"` or `".pkg.Msg"`).
    pub fn preserve_unknown_fields(&self, msg_fqn: &str) -> bool {
        let rules = &self.config.preserve_unknown_fields_in;
        if rules.is_empty() {
            return self.config.preserve_unknown_fields;
        }
        let dotted = if msg_fqn.starts_with('.') {
            Cow::Borrowed(msg_fqn)
        } else {
            Cow::Owned(format!(".{msg_fqn}"))
        };
        rules
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, &dotted))
            .map_or(self.config.preserve_unknown_fields, |(_, enabled)| *enabled)
    }

    /// The last [`CodeGenConfig::codec_strategy_in`] rule that covers this
    /// message, if any: the rule that decided its strategy, as opposed to the
    /// global default. `msg_fqn` is the message's proto path, with or without
    /// a leading dot.
    pub(crate) fn codec_strategy_rule(
        &self,
        msg_fqn: &str,
    ) -> Option<&'a (String, crate::CodecStrategy)> {
        let dotted = if msg_fqn.starts_with('.') {
            Cow::Borrowed(msg_fqn)
        } else {
            Cow::Owned(format!(".{msg_fqn}"))
        };
        self.config
            .codec_strategy_in
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, &dotted))
    }

    /// The codec strategy requested for this message.
    ///
    /// Starts from [`CodeGenConfig::codec_strategy`] and applies
    /// [`CodeGenConfig::codec_strategy_in`]; the **last** matching rule wins.
    /// This is what was asked for, and a message that cannot use
    /// [`CodecStrategy::Table`] still gets it here: whether it does is
    /// [`uses_table_codec`](Self::uses_table_codec).
    pub(crate) fn codec_strategy(&self, msg_fqn: &str) -> crate::CodecStrategy {
        self.codec_strategy_rule(msg_fqn)
            .map_or(self.config.codec_strategy, |(_, strategy)| *strategy)
    }

    /// Whether any message may be asked for the table codec, so that
    /// [`plan_table_codec`](Self::plan_table_codec) has work to do.
    pub(crate) fn table_codec_requested(&self) -> bool {
        self.config.codec_strategy == crate::CodecStrategy::Table
            || self
                .config
                .codec_strategy_in
                .iter()
                .any(|(_, s)| *s == crate::CodecStrategy::Table)
    }

    /// Decide which messages use the table codec. Call once, after
    /// construction, when [`table_codec_requested`](Self::table_codec_requested)
    /// is true; warnings go to the diagnostics sink.
    ///
    /// # Errors
    ///
    /// Returns an error for a `codec_strategy_in` rule that names, by its exact
    /// path, a message that cannot use the table codec.
    pub(crate) fn plan_table_codec(
        &self,
        files: &[crate::generated::descriptor::FileDescriptorProto],
        files_to_generate: &[String],
    ) -> Result<(), crate::CodeGenError> {
        let (plan, warnings) = crate::table_plan::plan(self, files, files_to_generate)?;
        for w in warnings {
            self.warn(w);
        }
        let planned = self.table_plan.set(plan);
        debug_assert!(planned.is_ok(), "the table codec is planned once per run");
        Ok(())
    }

    /// Whether this message is generated with the table codec.
    /// `msg_fqn` is the message's proto path, with or without a leading dot.
    pub(crate) fn uses_table_codec(&self, msg_fqn: &str) -> bool {
        let Some(plan) = self.table_plan.get() else {
            return false;
        };
        if msg_fqn.starts_with('.') {
            plan.contains(msg_fqn)
        } else {
            plan.contains(&format!(".{msg_fqn}"))
        }
    }

    /// Whether this message's generated JSON deserializer rejects unknown
    /// fields.
    ///
    /// Starts from [`CodeGenConfig::deny_unknown_json_fields`] and applies
    /// [`CodeGenConfig::deny_unknown_json_fields_in`]; the **last** matching
    /// rule wins. Matching follows the same proto-segment-aware prefix rules
    /// as [`preserve_unknown_fields`](Self::preserve_unknown_fields), so a
    /// rule naming a message also covers the messages nested inside it, while
    /// a rule naming a nested message does not cover its enclosing message.
    /// `msg_fqn` is the message's proto path, with or without a leading dot.
    pub fn deny_unknown_json_fields(&self, msg_fqn: &str) -> bool {
        let rules = &self.config.deny_unknown_json_fields_in;
        if rules.is_empty() {
            return self.config.deny_unknown_json_fields;
        }
        let dotted = if msg_fqn.starts_with('.') {
            Cow::Borrowed(msg_fqn)
        } else {
            Cow::Owned(format!(".{msg_fqn}"))
        };
        rules
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, &dotted))
            .map_or(self.config.deny_unknown_json_fields, |(_, enabled)| {
                *enabled
            })
    }

    /// Whether a [`skip_debug`](crate::CodeGenConfig::skip_debug) rule covers
    /// the message at `message_fqn`. Matched owned messages and their oneofs
    /// omit the generated `Debug` impl; matched views redact their output.
    ///
    /// Rules use the same proto-segment-aware prefix matching as
    /// [`preserve_unknown_fields`](Self::preserve_unknown_fields): a rule
    /// naming a message also covers the messages nested inside it, and `"."`
    /// matches every message. Enums are matched by
    /// [`skip_debug_enum`](Self::skip_debug_enum).
    pub fn skip_debug(&self, message_fqn: &str) -> bool {
        if self.config.skip_debug.is_empty() {
            return false;
        }
        let dotted = if message_fqn.starts_with('.') {
            Cow::Borrowed(message_fqn)
        } else {
            Cow::Owned(format!(".{message_fqn}"))
        };
        self.config
            .skip_debug
            .iter()
            .any(|prefix| matches_proto_prefix(prefix, &dotted))
    }

    /// Whether a [`skip_debug`](crate::CodeGenConfig::skip_debug) rule names
    /// the enum at `enum_fqn`, so that its derived `Debug` is omitted.
    ///
    /// The match is exact. A rule for an enclosing message or package leaves
    /// the enum's derive in place, because `buffa::Enumeration` requires
    /// `Debug` and an enum without it compiles only once the consuming crate
    /// implements it.
    pub fn skip_debug_enum(&self, enum_fqn: &str) -> bool {
        let name = enum_fqn.strip_prefix('.').unwrap_or(enum_fqn);
        self.config
            .skip_debug
            .iter()
            .any(|rule| rule.strip_prefix('.') == Some(name))
    }

    /// Check whether a message-typed oneof variant at the given proto path is
    /// stored inline (opted out of `Box` wrapping).
    ///
    /// `variant_fqn` is the fully-qualified variant path, e.g.
    /// `".my.pkg.MyMessage.body.small"`. This consults the set resolved at
    /// context construction by the internal `resolve_unboxed_variants` pass,
    /// not the raw config rules: recursive variants matched only by a prefix
    /// rule are excluded there (they stay boxed), so every codegen site that
    /// asks agrees with the emitted enum declaration.
    pub fn oneof_unboxed(&self, variant_fqn: &str) -> bool {
        self.unboxed_oneof_variants.contains(variant_fqn)
    }

    /// Resolve the [`StringRepr`](crate::StringRepr) for a `string` field at the
    /// given proto path.
    ///
    /// `field_fqn` is the fully-qualified proto field path, e.g.
    /// `".my.pkg.MyMessage.name"`. Rules in `config.string_fields` are matched
    /// with the same proto-segment-aware prefix logic as
    /// [`bytes_repr`](Self::bytes_repr); the **last** matching rule wins,
    /// letting a specific override follow a broad default. Fields matching no
    /// rule use [`StringRepr::String`](crate::StringRepr::String).
    pub fn string_repr(&self, field_fqn: &str) -> crate::StringRepr {
        self.config
            .string_fields
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, field_fqn))
            .map_or(crate::StringRepr::default(), |(_, repr)| repr.clone())
    }

    /// Resolve the [`MapRepr`](crate::MapRepr) for a `map` field at the given
    /// proto path.
    ///
    /// `field_fqn` is the fully-qualified proto field path, e.g.
    /// `".my.pkg.MyMessage.entries"`. Rules in `config.map_fields` are matched
    /// with the same proto-segment-aware prefix logic as
    /// [`string_repr`](Self::string_repr); the **last** matching rule wins,
    /// letting a specific override follow a broad default. Fields matching no
    /// rule use [`MapRepr::HashMap`](crate::MapRepr::HashMap).
    pub fn map_repr(&self, field_fqn: &str) -> crate::MapRepr {
        self.config
            .map_fields
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, field_fqn))
            .map_or(crate::MapRepr::default(), |(_, repr)| repr.clone())
    }

    /// Resolve the [`PointerRepr`](crate::PointerRepr) for a singular message
    /// field at the given proto path. Last matching rule wins (proto-segment
    /// prefix match); fields matching no rule use
    /// [`PointerRepr::Box`](crate::PointerRepr::Box).
    ///
    /// `Inline` is recursion-aware: a path whose raw rule resolves to
    /// [`PointerRepr::Inline`](crate::PointerRepr::Inline) but is absent from
    /// the precomputed `inlined_message_fields` set
    /// (a recursive singular field, or a non-singular path such as a oneof
    /// variant) is demoted to `Box` so the generated type stays sized.
    pub fn pointer_repr(&self, field_fqn: &str) -> crate::PointerRepr {
        let raw = self
            .config
            .pointer_fields
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, field_fqn))
            .map_or(crate::PointerRepr::default(), |(_, repr)| repr.clone());
        if raw == crate::PointerRepr::Inline && !self.inlined_message_fields.contains(field_fqn) {
            crate::PointerRepr::Box
        } else {
            raw
        }
    }

    /// Resolve the [`RepeatedRepr`](crate::RepeatedRepr) for a `repeated` field
    /// at the given proto path.
    ///
    /// `field_fqn` is the fully-qualified proto field path, e.g.
    /// `".my.pkg.MyMessage.items"`. Rules in `config.repeated_fields` are matched
    /// with the same proto-segment-aware prefix logic as
    /// [`string_repr`](Self::string_repr); the **last** matching rule wins,
    /// letting a specific override follow a broad default. Fields matching no
    /// rule use [`RepeatedRepr::Vec`](crate::RepeatedRepr::Vec).
    pub fn repeated_repr(&self, field_fqn: &str) -> crate::RepeatedRepr {
        self.config
            .repeated_fields
            .iter()
            .rev()
            .find(|(prefix, _)| matches_proto_prefix(prefix, field_fqn))
            .map_or(crate::RepeatedRepr::default(), |(_, repr)| repr.clone())
    }
}

/// Scope-local context for code generation within a message.
///
/// Bundles the parameters that are constant within a single message's code
/// generation scope and change only when recursing into nested messages.
/// Threading this struct instead of five individual parameters keeps function
/// signatures short and makes adding new scope-level state a one-field change.
#[derive(Clone, Copy)]
pub(crate) struct MessageScope<'a> {
    /// Global codegen context (descriptors, type map, config).
    pub ctx: &'a CodeGenContext<'a>,
    /// Proto package of the file being generated (e.g. `"google.protobuf"`).
    pub current_package: &'a str,
    /// Fully-qualified proto name of the current message
    /// (e.g. `"google.protobuf.Timestamp"`, `"pkg.Outer.Inner"`).
    pub proto_fqn: &'a str,
    /// Resolved edition features for this message scope.
    pub features: &'a ResolvedFeatures,
    /// Module nesting depth — number of `pub mod` levels the generated code
    /// sits inside.  Controls the count of `super::` prefixes in type
    /// references via [`CodeGenContext::rust_type_relative`].
    pub nesting: usize,
}

impl<'a> MessageScope<'a> {
    /// Create a child scope for a nested message (increments nesting by 1).
    pub fn nested(&self, proto_fqn: &'a str, features: &'a ResolvedFeatures) -> MessageScope<'a> {
        MessageScope {
            ctx: self.ctx,
            current_package: self.current_package,
            proto_fqn,
            features,
            nesting: self.nesting + 1,
        }
    }

    /// Whether this message stores unknown fields. See
    /// [`CodeGenContext::preserve_unknown_fields`].
    pub fn preserve_unknown_fields(&self) -> bool {
        self.ctx.preserve_unknown_fields(self.proto_fqn)
    }

    /// Whether this message's generated JSON deserializer rejects unknown
    /// fields. See [`CodeGenContext::deny_unknown_json_fields`].
    ///
    /// Gated on [`CodeGenConfig::generate_json`](crate::CodeGenConfig::generate_json):
    /// with JSON off there is no deserializer to make strict, so every
    /// emission site asking through here agrees without repeating the check.
    pub fn deny_unknown_json_fields(&self) -> bool {
        self.ctx.config.generate_json && self.ctx.deny_unknown_json_fields(self.proto_fqn)
    }
}

/// Kind of ancillary tree under the [`SENTINEL_MOD`] module.
///
/// `path_segments()` returns the module path *inside* `__buffa::` (not
/// including the sentinel itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AncillaryKind {
    /// `__buffa::oneof::<msg_path>::` — owned oneof enums.
    Oneof,
    /// `__buffa::view::<msg_path>::` — message view structs.
    View,
    /// `__buffa::view::oneof::<msg_path>::` — view oneof enums.
    ViewOneof,
    /// `__buffa::lazy_view::<msg_path>::` — lazy view structs and their oneof enums.
    LazyView,
}

impl AncillaryKind {
    fn path_segments(self) -> &'static [&'static str] {
        match self {
            Self::Oneof => &["oneof"],
            Self::View => &["view"],
            Self::ViewOneof => &["view", "oneof"],
            Self::LazyView => &["lazy_view"],
        }
    }
}

/// Build a token-stream path prefix from an emission scope to an ancillary
/// kind's location for the **current** message (`proto_fqn`).
///
/// Always climbs to the package root via `super::` and re-descends through
/// `__buffa::<kind>::<msg_path>::` — uniform regardless of where the caller
/// sits. `<msg_path>` is the nested-types module of each enclosing message,
/// then of the message itself, as [`CodeGenContext::message_module_name`]
/// returns them. `from_nesting` is the caller's total module depth below the
/// package root (message-nesting plus any `__buffa::<kind>::` levels the
/// caller is already inside).
///
/// `proto_fqn` follows the dotless convention used throughout codegen
/// (e.g. `"google.protobuf.Value"`, not `".google.protobuf.Value"`).
///
/// Returned tokens always end with `::` so callers append the type
/// identifier directly: `quote! { #prefix #ident }`.
pub(crate) fn ancillary_prefix(
    ctx: &CodeGenContext<'_>,
    kind: AncillaryKind,
    current_package: &str,
    proto_fqn: &str,
    from_nesting: usize,
) -> proc_macro2::TokenStream {
    use crate::idents::make_field_ident;
    use quote::quote;

    debug_assert!(
        !proto_fqn.starts_with('.'),
        "ancillary_prefix expects dotless FQN, got {proto_fqn:?}"
    );

    let mut supers_tokens = proc_macro2::TokenStream::new();
    for _ in 0..from_nesting {
        supers_tokens.extend(quote! { super:: });
    }

    let sentinel = make_field_ident(SENTINEL_MOD);
    let kind_segs: Vec<_> = kind
        .path_segments()
        .iter()
        .map(|s| make_field_ident(s))
        .collect();

    // Module path of the message within the package (e.g. "outer::inner::"):
    // the nested-types module of each enclosing message, then its own.
    let within_pkg = if current_package.is_empty() {
        proto_fqn
    } else {
        proto_fqn
            .strip_prefix(current_package)
            .and_then(|s| s.strip_prefix('.'))
            .unwrap_or(proto_fqn)
    };
    let mut fqn = current_package.to_string();
    let mut msg_segs = Vec::new();
    for name in within_pkg.split('.').filter(|s| !s.is_empty()) {
        if !fqn.is_empty() {
            fqn.push('.');
        }
        fqn.push_str(name);
        msg_segs.push(make_field_ident(&ctx.message_module_name(&fqn)));
    }

    quote! { #supers_tokens #sentinel :: #(#kind_segs ::)* #(#msg_segs ::)* }
}

/// Proto-segment-aware prefix match: `prefix` matches `fqn_dotted` if
/// `prefix == "."`, the two are equal, or `fqn_dotted` starts with `prefix`
/// followed by a `.` boundary. Proto identifiers are ASCII, and `.` is ASCII,
/// so byte indexing is safe.
pub(crate) fn matches_proto_prefix(prefix: &str, fqn_dotted: &str) -> bool {
    prefix == "."
        || prefix == fqn_dotted
        || (fqn_dotted.starts_with(prefix)
            && fqn_dotted.as_bytes().get(prefix.len()) == Some(&b'.'))
}

/// Look up a file-level extern mapping by exact proto file path.
///
/// Unlike [`resolve_extern_prefix`], this does no prefix or package
/// arithmetic — file-level mappings are auto-injected for a known closed set
/// of bootstrap protos (`descriptor.proto`, `compiler/plugin.proto`) whose
/// types live in a different crate (`buffa-descriptor`) than the rest of the
/// `google.protobuf` package (`buffa-types`). The mapped Rust module is the
/// root of that file's generated module, with no further suffix.
fn resolve_file_extern<'p>(
    file_name: &str,
    file_extern_paths: &'p [(String, String)],
) -> Option<&'p str> {
    file_extern_paths
        .iter()
        .find(|(name, _)| name == file_name)
        .map(|(_, rust)| rust.as_str())
}

/// Check if a proto package matches any extern_path prefix.
///
/// Returns the Rust module path root if matched, including any remaining
/// package segments converted to `snake_case` modules. For example,
/// extern_path `(".my", "::my_crate")` with package `"my.sub.pkg"` returns
/// `"::my_crate::sub::pkg"`.
///
/// `pub(crate)`: also called from `crate::effective_file_extern_paths` to
/// suppress an auto-injected file-level mapping when a user package-level
/// extern_path already covers that file's package.
pub(crate) fn resolve_extern_prefix(
    package: &str,
    extern_paths: &[(String, String)],
) -> Option<String> {
    let dotted = format!(".{}", package);

    // Try longest prefix first so that more specific mappings take priority
    // over broader ones (e.g., ".my.common" before ".my").
    let mut best: Option<(&str, &str, usize)> = None;

    for (proto_prefix, rust_prefix) in extern_paths {
        if dotted == *proto_prefix {
            // Exact match is always the best.
            return Some(rust_prefix.clone());
        }
        if let Some(rest) = dotted.strip_prefix(proto_prefix.as_str()) {
            // `"."` is the catch-all root; stripping it leaves no leading dot.
            if proto_prefix == "." || rest.starts_with('.') {
                let prefix_len = proto_prefix.len();
                // MSRV: `Option::is_none_or` requires 1.82.
                if best.map_or(true, |(_, _, best_len)| prefix_len > best_len) {
                    best = Some((proto_prefix, rust_prefix, prefix_len));
                }
            }
        }
    }

    let (proto_prefix, rust_prefix, _) = best?;
    let rest = dotted.strip_prefix(proto_prefix)?;
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    let suffix = rest
        .split('.')
        .map(extern_module_name)
        .collect::<Vec<_>>()
        .join("::");
    Some(format!("{}::{}", rust_prefix, suffix))
}

/// Resolve a fully-qualified proto **type** name against `extern_paths`,
/// mirroring prost's `resolve_ident` (issue #111).
///
/// Unlike [`resolve_extern_prefix`] — which only matches a file's *package* and
/// returns the package's Rust module — this matches the type's whole FQN:
///
/// 1. An **exact** `extern_path` entry for the FQN wins (a per-type override,
///    e.g. `.google.protobuf.Timestamp = ::pbjson_types::Timestamp`).
/// 2. Otherwise the **longest dotted-prefix** entry (a package or an enclosing
///    type) applies, with the proto segments past that prefix rendered as
///    `snake_case` modules and the final segment as the Rust type name, escaped
///    by [`escape_type_name`](crate::idents::escape_type_name) —
///    exactly the path [`CodeGenContext::new`] would otherwise build from
///    [`resolve_extern_prefix`] plus the type name, so package-prefix mappings
///    resolve identically to before.
///
/// `fqn` is the leading-dot form (e.g. `.google.protobuf.Timestamp`). Returns
/// the full Rust type path, or `None` when nothing matches (the caller falls
/// back to the local package path).
pub(crate) fn resolve_extern_type(fqn: &str, extern_paths: &[(String, String)]) -> Option<String> {
    // 1. Exact per-type entry — the mapping *is* the full Rust path.
    if let Some((_, rust)) = extern_paths.iter().find(|(proto, _)| proto == fqn) {
        return Some(rust.clone());
    }

    // 2. Longest dotted-prefix entry (package or enclosing type).
    let mut best: Option<(&str, &str, usize)> = None;
    for (proto_prefix, rust_prefix) in extern_paths {
        let matches = proto_prefix == "."
            || fqn
                .strip_prefix(proto_prefix.as_str())
                .is_some_and(|rest| rest.starts_with('.'));
        // MSRV: `Option::is_none_or` requires 1.82.
        if matches && best.map_or(true, |(_, _, best_len)| proto_prefix.len() > best_len) {
            best = Some((proto_prefix, rust_prefix, proto_prefix.len()));
        }
    }

    let (proto_prefix, rust_prefix, _) = best?;
    // The catch-all `.` leaves the whole FQN (minus its leading dot); any other
    // prefix leaves the `.`-separated remainder after the matched boundary.
    let rest = if proto_prefix == "." {
        fqn.strip_prefix('.').unwrap_or(fqn)
    } else {
        fqn.strip_prefix(proto_prefix)
            .and_then(|r| r.strip_prefix('.'))
            .unwrap_or("")
    };
    let mut segments = rest.split('.').collect::<Vec<_>>();
    // The final segment is the type name, escaped by the rule the owning
    // crate's codegen applied; the rest are modules.
    let type_name = segments.pop()?;
    let mut path = rust_prefix.to_string();
    for module in segments {
        path.push_str("::");
        path.push_str(&extern_module_name(module));
    }
    path.push_str("::");
    path.push_str(&crate::idents::escape_type_name(type_name));
    Some(path)
}

/// Returns the module of a package segment below an `extern_path` prefix: the
/// `snake_case` name, with the `_` suffix if that is a path keyword.
///
/// This is the module that the owning crate's codegen declares for a segment
/// that is `snake_case` already. Codegen keeps the case of any other segment.
fn extern_module_name(segment: &str) -> String {
    escape_path_keyword(&to_snake_case(segment)).into_owned()
}

/// Returns the path of a package's module below the root of the generated
/// code: `acme.super.v1` is `acme::super_::v1`.
fn package_module_path(package: &str) -> String {
    package
        .split('.')
        .map(escape_path_keyword)
        .collect::<Vec<_>>()
        .join("::")
}

/// Join a Rust module path and a type name, handling the empty (no-package)
/// module by returning the bare type name.
fn join_mod(module: &str, name: &str) -> String {
    if module.is_empty() {
        name.to_string()
    } else {
        format!("{module}::{name}")
    }
}

/// Resolve a registered type's Rust path, applying per-type `extern_path`
/// overrides (issue #111).
///
/// Priority, most specific first: an **exact** per-type FQN entry, then a
/// **file-level** mapping (the internal `descriptor.proto` → `buffa-descriptor`
/// split, which must outrank a package prefix), then the **longest
/// dotted-prefix** entry (package or enclosing type, via [`resolve_extern_type`]),
/// then the **local** package path.
///
/// Returns `(rust_path, is_extern)`; `is_extern` is `false` only for the local
/// fallback, telling the caller whether the type emits a local module.
fn resolve_type_path(
    fqn: &str,
    name: &str,
    file_root: Option<&str>,
    local_module: &str,
    extern_paths: &[(String, String)],
    type_name_prefix: &str,
) -> (String, bool) {
    // The exact check is done here (not left to `resolve_extern_type`) so an
    // exact per-type entry outranks the file-level mapping below; once it has
    // failed, `resolve_extern_type`'s own exact pass can only fall through to
    // its prefix logic.
    //
    // `type_name_prefix` applies only to the local fallback: extern-mapped
    // types are named by the external crate, and the file-level root is the
    // internal descriptor.proto → buffa-descriptor split (also external to
    // this codegen run).
    if let Some((_, rust)) = extern_paths.iter().find(|(proto, _)| proto == fqn) {
        (rust.clone(), true)
    } else if let Some(root) = file_root {
        (join_mod(root, name), true)
    } else if let Some(path) = resolve_extern_type(fqn, extern_paths) {
        (path, true)
    } else {
        (
            join_mod(
                local_module,
                &crate::idents::local_type_name(type_name_prefix, name),
            ),
            false,
        )
    }
}

/// Per-file invariants of [`register_nested_types`], bundled so the
/// recursion only threads the parent FQN / module that actually vary.
#[derive(Clone, Copy)]
struct NestedRegistrationCtx<'a> {
    package: &'a str,
    extern_paths: &'a [(String, String)],
    type_name_prefix: &'a str,
}

/// Recursively register nested messages and enums with module-qualified paths.
///
/// Each nested message `Parent.Child` maps to `parent_mod::Child` in Rust,
/// where `parent_mod` is the module path of the enclosing message's nested
/// types. A nested message whose own module is not named `snake_case(Child)`
/// (see [`deconflict_modules`]) is recorded in `module_names`.
///
/// A per-type `extern_path` override (issue #111) on a nested type's own FQN
/// takes priority over the inherited `parent_mod` path; otherwise the nested
/// type simply lives in `parent_mod` — which already reflects any override of an
/// enclosing type, so a parent override cascades to its descendants.
fn register_nested_types(
    type_map: &mut HashMap<String, String>,
    package_of: &mut HashMap<String, String>,
    module_names: &mut HashMap<String, String>,
    reg: NestedRegistrationCtx<'_>,
    parent_fqn: &str,
    parent_mod: &str,
    msg: &crate::generated::descriptor::DescriptorProto,
) {
    let NestedRegistrationCtx {
        package,
        extern_paths,
        type_name_prefix,
    } = reg;
    let extern_override = |fqn: &str| {
        extern_paths
            .iter()
            .find(|(proto, _)| proto == fqn)
            .map(|(_, rust)| rust.as_str())
    };

    // The module of each nested message that is declared in `parent_mod`,
    // by proto name. A module cannot take the name of a type declared beside
    // it. A map entry declares neither a type nor a module.
    let is_local = |name: &&String| extern_override(&format!("{parent_fqn}.{name}")).is_none();
    let is_map_entry = |nested: &&crate::generated::descriptor::DescriptorProto| {
        nested
            .options
            .as_option()
            .and_then(|o| o.map_entry)
            .unwrap_or(false)
    };
    let local: Vec<String> = msg
        .nested_type
        .iter()
        .filter(|nested| !is_map_entry(nested))
        .filter_map(|nested| nested.name.as_ref())
        .filter(is_local)
        .cloned()
        .collect();
    let local_modules: HashMap<&str, String> = if local.is_empty() {
        HashMap::new()
    } else {
        let enums = msg.enum_type.iter().filter_map(|e| e.name.as_ref());
        let occupied: HashSet<String> = local
            .iter()
            .chain(enums.filter(is_local))
            .map(|name| crate::idents::local_type_name(type_name_prefix, name))
            .collect();
        let modules = deconflict_modules(&local, &occupied);
        local.iter().map(String::as_str).zip(modules).collect()
    };

    for nested in &msg.nested_type {
        if let Some(name) = &nested.name {
            let fqn = format!("{}.{}", parent_fqn, name);
            // An exact per-type override wins; the child module is then
            // beside the override's type. Otherwise the type is in
            // `parent_mod`, named with the configured prefix, and its own
            // nested types are in the module chosen above.
            let (rust_path, child_mod) = match extern_override(&fqn) {
                Some(rust) => {
                    let module = extern_override_module(name, rust, false);
                    let child = match rust.rsplit_once("::") {
                        Some((parent, _)) => format!("{parent}::{module}"),
                        None => module,
                    };
                    (rust.to_string(), child)
                }
                None => {
                    let module = local_modules
                        .get(name.as_str())
                        .cloned()
                        .unwrap_or_else(|| to_snake_case(name));
                    if module != to_snake_case(name) {
                        module_names.insert(fqn.clone(), module.clone());
                    }
                    (
                        format!(
                            "{parent_mod}::{}",
                            crate::idents::local_type_name(type_name_prefix, name)
                        ),
                        format!("{parent_mod}::{module}"),
                    )
                }
            };
            type_map.insert(fqn.clone(), rust_path);
            package_of.insert(fqn.clone(), package.to_string());

            // Recurse: nested-of-nested goes in a deeper module.
            register_nested_types(
                type_map,
                package_of,
                module_names,
                reg,
                &fqn,
                &child_mod,
                nested,
            );
        }
    }

    for enum_type in &msg.enum_type {
        if let Some(name) = &enum_type.name {
            let fqn = format!("{}.{}", parent_fqn, name);
            let rust_path = extern_override(&fqn).map_or_else(
                || {
                    format!(
                        "{parent_mod}::{}",
                        crate::idents::local_type_name(type_name_prefix, name)
                    )
                },
                str::to_string,
            );
            type_map.insert(fqn.clone(), rust_path);
            package_of.insert(fqn, package.to_string());
        }
    }
}

/// Record every enum's first declared value number, keyed by dotted FQN
/// (same key form as `enum_closedness`).
fn collect_enum_first_values(files: &[FileDescriptorProto]) -> HashMap<String, i32> {
    fn record(map: &mut HashMap<String, i32>, prefix: &str, e: &EnumDescriptorProto) {
        if let (Some(name), Some(first)) = (e.name.as_deref(), e.value.first()) {
            map.insert(format!("{prefix}{name}"), first.number.unwrap_or(0));
        }
    }
    fn walk_msg(map: &mut HashMap<String, i32>, prefix: &str, msg: &DescriptorProto) {
        let Some(name) = msg.name.as_deref() else {
            return;
        };
        let child_prefix = format!("{prefix}{name}.");
        for e in &msg.enum_type {
            record(map, &child_prefix, e);
        }
        for nested in &msg.nested_type {
            walk_msg(map, &child_prefix, nested);
        }
    }

    let mut map = HashMap::new();
    for file in files {
        let prefix = match file.package.as_deref() {
            Some(p) if !p.is_empty() => format!(".{p}."),
            _ => ".".to_string(),
        };
        for e in &file.enum_type {
            record(&mut map, &prefix, e);
        }
        for msg in &file.message_type {
            walk_msg(&mut map, &prefix, msg);
        }
    }
    map
}

/// The proto names of each enum's values whose generated item is
/// `#[deprecated]`, keyed by dotted FQN (same key form as
/// [`collect_enum_first_values`]). Consulted only to decide whether a
/// generated item that spells out an enum value — a `[default = V]`
/// expression — needs `#[allow(deprecated)]`.
fn collect_deprecated_enum_values(
    files: &[FileDescriptorProto],
) -> HashMap<String, HashSet<String>> {
    fn record(map: &mut HashMap<String, HashSet<String>>, prefix: &str, e: &EnumDescriptorProto) {
        let Some(name) = e.name.as_deref() else {
            return;
        };
        let fqn = format!("{prefix}{name}");
        let deprecated = crate::enumeration::deprecated_items(e);
        for (v, _) in e.value.iter().zip(deprecated).filter(|(_, d)| *d) {
            if let Some(value_name) = v.name.as_deref() {
                map.entry(fqn.clone())
                    .or_default()
                    .insert(value_name.to_string());
            }
        }
    }
    fn walk_msg(map: &mut HashMap<String, HashSet<String>>, prefix: &str, msg: &DescriptorProto) {
        let Some(name) = msg.name.as_deref() else {
            return;
        };
        let child_prefix = format!("{prefix}{name}.");
        for e in &msg.enum_type {
            record(map, &child_prefix, e);
        }
        for nested in &msg.nested_type {
            walk_msg(map, &child_prefix, nested);
        }
    }

    let mut map = HashMap::new();
    for file in files {
        let prefix = match file.package.as_deref() {
            Some(p) if !p.is_empty() => format!(".{p}."),
            _ => ".".to_string(),
        };
        for e in &file.enum_type {
            record(&mut map, &prefix, e);
        }
        for msg in &file.message_type {
            walk_msg(&mut map, &prefix, msg);
        }
    }
    map
}

/// Resolve and record whether an enum is closed, given its parent's features.
fn register_enum_closedness(
    map: &mut HashMap<String, bool>,
    fqn: &str,
    parent_features: &ResolvedFeatures,
    enum_desc: &EnumDescriptorProto,
) {
    let resolved = features::resolve_child(parent_features, features::enum_features(enum_desc));
    let closed = resolved.enum_type == features::EnumType::Closed;
    map.insert(fqn.to_string(), closed);
}

/// Walk nested messages and register all enum closedness, resolving features
/// through the message hierarchy (file → msg → nested_msg → enum).
fn register_nested_enum_closedness(
    map: &mut HashMap<String, bool>,
    parent_fqn: &str,
    parent_features: &ResolvedFeatures,
    msg: &DescriptorProto,
) {
    let msg_features = features::resolve_child(parent_features, features::message_features(msg));
    for enum_type in &msg.enum_type {
        if let Some(name) = &enum_type.name {
            let fqn = format!("{}.{}", parent_fqn, name);
            register_enum_closedness(map, &fqn, &msg_features, enum_type);
        }
    }
    for nested in &msg.nested_type {
        if let Some(name) = &nested.name {
            let fqn = format!("{}.{}", parent_fqn, name);
            register_nested_enum_closedness(map, &fqn, &msg_features, nested);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::descriptor::{DescriptorProto, EnumDescriptorProto, FileDescriptorProto};

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn names(ns: &[&str]) -> Vec<String> {
        ns.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn deconflict_no_collision_keeps_base() {
        // No sub-package shares a module name → names are unchanged.
        let out = deconflict_modules(&names(&["Oof", "Bar"]), &set(&["other"]));
        assert_eq!(out, vec!["oof".to_string(), "bar".to_string()]);
    }

    #[test]
    fn deconflict_single_collision_appends_underscore() {
        let out = deconflict_modules(&names(&["Oof"]), &set(&["oof"]));
        assert_eq!(out, vec!["oof_".to_string()]);
    }

    #[test]
    fn deconflict_repeated_append_when_underscore_slot_also_taken() {
        // Sub-packages `oof` AND `oof_` both exist → grow past both.
        let out = deconflict_modules(&names(&["Oof"]), &set(&["oof", "oof_"]));
        assert_eq!(out, vec!["oof__".to_string()]);
    }

    #[test]
    fn deconflict_two_messages_racing_to_same_slot_stay_distinct() {
        // `Oof` (oof) and `Oof_` (oof_), sub-packages `oof` and `oof_`. Without
        // the shared `taken` set both would land on `oof__`.
        let out = deconflict_modules(&names(&["Oof", "Oof_"]), &set(&["oof", "oof_"]));
        assert_eq!(out, vec!["oof__".to_string(), "oof___".to_string()]);
        // All distinct and clear of the sub-package modules.
        let set: HashSet<&String> = out.iter().collect();
        assert_eq!(set.len(), out.len());
        assert!(!out.contains(&"oof".to_string()) && !out.contains(&"oof_".to_string()));
    }

    #[test]
    fn deconflict_is_independent_of_declaration_order() {
        // Reordering the input must not change which message gets which name.
        let ch = set(&["oof", "oof_"]);
        let fwd = deconflict_modules(&names(&["Oof", "Oof_"]), &ch);
        let rev = deconflict_modules(&names(&["Oof_", "Oof"]), &ch);
        // fwd: [Oof, Oof_]; rev: [Oof_, Oof] — same per-name mapping either way.
        assert_eq!(fwd, vec!["oof__".to_string(), "oof___".to_string()]);
        assert_eq!(rev, vec!["oof___".to_string(), "oof__".to_string()]);
    }

    #[test]
    fn deconflict_avoids_other_messages_raw_base() {
        // `Oof` collides with sub-package `oof`; its `oof_` candidate must also
        // avoid the raw module of a sibling message `Oof_`.
        let out = deconflict_modules(&names(&["Oof", "Oof_"]), &set(&["oof"]));
        // Oof -> oof_ is taken by Oof_'s raw base, so Oof -> oof__; Oof_ stays.
        assert_eq!(out, vec!["oof__".to_string(), "oof_".to_string()]);
    }

    #[test]
    fn deconflict_avoids_type_names_and_reserved_names() {
        // `message item` declares `struct item`. `crate` cannot name a module,
        // and `arbitrary` is reserved whatever the config.
        let out = deconflict_modules(
            &names(&["item", "Crate", "Arbitrary", "Other"]),
            &set(&["item"]),
        );
        assert_eq!(out, ["item_", "crate_", "arbitrary_", "other"]);
    }

    #[test]
    fn deconflict_suffix_skips_a_type_of_that_name() {
        // `message crate` is the struct `crate_`, so its module is `crate__`.
        let out = deconflict_modules(&names(&["crate"]), &set(&["crate_"]));
        assert_eq!(out, ["crate__"]);
    }

    #[test]
    fn deconflict_order_of_equal_bases_follows_the_proto_name() {
        // `Item` and `item` in two files of one package both have the base
        // `item`, which `struct item` takes.
        let occupied = set(&["Item", "item"]);
        assert_eq!(
            deconflict_modules(&names(&["Item", "item"]), &occupied),
            ["item_", "item__"]
        );
        assert_eq!(
            deconflict_modules(&names(&["item", "Item"]), &occupied),
            ["item__", "item_"]
        );
    }

    #[test]
    fn extern_override_module_follows_the_mapped_type_name() {
        let module = |name, path| extern_override_module(name, path, false);
        assert_eq!(module("Outer", "::ext::Outer"), "outer");
        assert_eq!(module("item", "::ext::item"), "item_");
        // The owning crate used a `type_name_prefix`, so `item` is free there.
        assert_eq!(module("item", "::ext::Pbitem"), "item");
        assert_eq!(module("Crate", "::ext::Crate"), "crate_");
        assert_eq!(module("crate", "::ext::crate_"), "crate__");
        // `oneof` is taken at package level only.
        assert_eq!(module("Oneof", "::ext::outer::Oneof"), "oneof");
        assert_eq!(
            extern_override_module("Oneof", "::ext::Oneof", true),
            "oneof_"
        );
    }

    #[test]
    fn deconflict_never_yields_the_sentinel() {
        let out = deconflict_modules(&names(&["Buffa"]), &set(&["__buffa", "buffa"]));
        // base `buffa` collides; `buffa_` is free, so it is chosen (not __buffa).
        assert_eq!(out, vec!["buffa_".to_string()]);
        assert_ne!(out[0], SENTINEL_MOD);
    }

    #[test]
    fn child_package_segments_extracts_immediate_segment() {
        let pkgs = set(&["foo", "foo.oof", "foo.bar.baz", "foobar"]);
        let mut got: Vec<String> = child_package_segments("foo", &pkgs).into_iter().collect();
        got.sort();
        // `foo.oof` -> oof, `foo.bar.baz` -> bar; `foobar` is not a sub-package.
        assert_eq!(got, vec!["bar".to_string(), "oof".to_string()]);
    }

    fn make_file(
        name: &str,
        package: &str,
        messages: Vec<DescriptorProto>,
        enums: Vec<EnumDescriptorProto>,
    ) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some(name.to_string()),
            package: if package.is_empty() {
                None
            } else {
                Some(package.to_string())
            },
            message_type: messages,
            enum_type: enums,
            ..Default::default()
        }
    }

    fn msg(name: &str) -> DescriptorProto {
        DescriptorProto {
            name: Some(name.to_string()),
            ..Default::default()
        }
    }

    fn msg_with_nested(name: &str, nested: Vec<DescriptorProto>) -> DescriptorProto {
        DescriptorProto {
            name: Some(name.to_string()),
            nested_type: nested,
            ..Default::default()
        }
    }

    fn msg_with_nested_and_enums(
        name: &str,
        nested: Vec<DescriptorProto>,
        enums: Vec<EnumDescriptorProto>,
    ) -> DescriptorProto {
        DescriptorProto {
            name: Some(name.to_string()),
            nested_type: nested,
            enum_type: enums,
            ..Default::default()
        }
    }

    fn enum_desc(name: &str) -> EnumDescriptorProto {
        EnumDescriptorProto {
            name: Some(name.to_string()),
            ..Default::default()
        }
    }

    fn enum_with_closed_feature(name: &str) -> EnumDescriptorProto {
        use crate::generated::descriptor::{feature_set, EnumOptions, FeatureSet};
        EnumDescriptorProto {
            name: Some(name.to_string()),
            options: buffa::MessageField::some(EnumOptions {
                features: buffa::MessageField::some(FeatureSet {
                    enum_type: Some(feature_set::EnumType::CLOSED),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn editions_file(
        name: &str,
        package: &str,
        messages: Vec<DescriptorProto>,
        enums: Vec<EnumDescriptorProto>,
    ) -> FileDescriptorProto {
        use crate::generated::descriptor::Edition;
        FileDescriptorProto {
            name: Some(name.to_string()),
            package: Some(package.to_string()),
            syntax: Some("editions".to_string()),
            edition: Some(Edition::EDITION_2023),
            message_type: messages,
            enum_type: enums,
            ..Default::default()
        }
    }

    // ── Type registration tests ──────────────────────────────────────────

    #[test]
    fn test_message_with_package() {
        let files = [make_file(
            "test.proto",
            "my.package",
            vec![msg("Foo")],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".my.package.Foo"), Some("my::package::Foo"));
    }

    #[test]
    fn test_message_no_package() {
        let files = [make_file("test.proto", "", vec![msg("Bar")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".Bar"), Some("Bar"));
    }

    #[test]
    fn test_nested_message_uses_module_path() {
        let outer = msg_with_nested("Outer", vec![msg("Inner")]);
        let files = [make_file("test.proto", "pkg", vec![outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.Outer"), Some("pkg::Outer"));
        // Nested types use module-qualified paths.
        assert_eq!(ctx.rust_type(".pkg.Outer.Inner"), Some("pkg::outer::Inner"));
    }

    #[test]
    fn test_nested_message_no_package() {
        let outer = msg_with_nested("Outer", vec![msg("Inner")]);
        let files = [make_file("test.proto", "", vec![outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".Outer"), Some("Outer"));
        assert_eq!(ctx.rust_type(".Outer.Inner"), Some("outer::Inner"));
    }

    #[test]
    fn test_deeply_nested_message() {
        let deep = msg_with_nested("A", vec![msg_with_nested("B", vec![msg("C")])]);
        let files = [make_file("test.proto", "pkg", vec![deep], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.A"), Some("pkg::A"));
        assert_eq!(ctx.rust_type(".pkg.A.B"), Some("pkg::a::B"));
        assert_eq!(ctx.rust_type(".pkg.A.B.C"), Some("pkg::a::b::C"));
    }

    #[test]
    fn test_nested_enum_uses_module_path() {
        let outer = msg_with_nested_and_enums("Outer", vec![], vec![enum_desc("Status")]);
        let files = [make_file("test.proto", "pkg", vec![outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".pkg.Outer.Status"),
            Some("pkg::outer::Status")
        );
    }

    #[test]
    fn test_top_level_enum() {
        let files = [make_file(
            "test.proto",
            "pkg",
            vec![],
            vec![enum_desc("Status")],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.Status"), Some("pkg::Status"));
    }

    #[test]
    fn test_same_named_nested_types_in_different_parents_are_distinct() {
        let outer1 = msg_with_nested("Outer1", vec![msg("Inner")]);
        let outer2 = msg_with_nested("Outer2", vec![msg("Inner")]);
        let files = [make_file("a.proto", "pkg", vec![outer1, outer2], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Different parent modules make them distinct.
        assert_eq!(
            ctx.rust_type(".pkg.Outer1.Inner"),
            Some("pkg::outer1::Inner")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Outer2.Inner"),
            Some("pkg::outer2::Inner")
        );
        assert_ne!(
            ctx.rust_type(".pkg.Outer1.Inner"),
            ctx.rust_type(".pkg.Outer2.Inner")
        );
    }

    #[test]
    fn test_multiple_files() {
        let files = [
            make_file("a.proto", "ns.a", vec![msg("MsgA")], vec![]),
            make_file("b.proto", "ns.b", vec![msg("MsgB")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".ns.a.MsgA"), Some("ns::a::MsgA"));
        assert_eq!(ctx.rust_type(".ns.b.MsgB"), Some("ns::b::MsgB"));
    }

    // ── Per-type FQN extern_path resolution (issue #111) ──────────────────
    //
    // `extern_path` historically matched only at the package-prefix level, so
    // a mapping naming a concrete type FQN (e.g.
    // `.google.protobuf.Timestamp=::pbjson_types::Timestamp`, a normal
    // prost/tonic idiom) was silently ignored. These tests pin the prost
    // `resolve_ident` behavior: an exact type FQN entry wins, otherwise the
    // longest dotted-prefix (package or enclosing type) applies.

    #[test]
    fn test_extern_path_exact_per_type_match() {
        let files = [make_file(
            "test.proto",
            "test.pkg",
            vec![msg("Msg")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".test.pkg.Msg".into(), "::ext_crate::Msg".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // An exact per-type FQN mapping must be honored, not silently dropped.
        assert_eq!(ctx.rust_type(".test.pkg.Msg"), Some("::ext_crate::Msg"));
    }

    #[test]
    fn test_extern_path_per_type_overrides_package_prefix() {
        // Package-level mapping covers the whole package; an exact per-type
        // entry overrides it for that one type (exact-match-first), while a
        // sibling still resolves via the package prefix.
        let files = [make_file(
            "test.proto",
            "test.pkg",
            vec![msg("Msg"), msg("Other")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![
                (".test.pkg".into(), "::pkg_crate".into()),
                (".test.pkg.Msg".into(), "::ext_crate::Msg".into()),
            ],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".test.pkg.Msg"), Some("::ext_crate::Msg"));
        assert_eq!(ctx.rust_type(".test.pkg.Other"), Some("::pkg_crate::Other"));
    }

    #[test]
    fn test_extern_path_nested_type_inherits_per_type_override() {
        // A per-type override of a parent message cascades to its nested
        // types via the snake_case module of the overridden path.
        let outer = msg_with_nested("Outer", vec![msg("Inner")]);
        let files = [make_file("test.proto", "test.pkg", vec![outer], vec![])];
        let config = CodeGenConfig {
            extern_paths: vec![(".test.pkg.Outer".into(), "::ext::Outer".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".test.pkg.Outer"), Some("::ext::Outer"));
        assert_eq!(
            ctx.rust_type(".test.pkg.Outer.Inner"),
            Some("::ext::outer::Inner")
        );
    }

    #[test]
    fn test_extern_path_exact_per_type_enum() {
        let files = [make_file(
            "test.proto",
            "test.pkg",
            vec![],
            vec![enum_desc("Status")],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".test.pkg.Status".into(), "::ext_crate::Status".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".test.pkg.Status"),
            Some("::ext_crate::Status")
        );
    }

    #[test]
    fn test_extern_path_package_prefix_still_resolves() {
        // Guard: package-prefix mappings (the only historically-supported
        // form) must keep resolving exactly as before.
        let files = [make_file(
            "test.proto",
            "test.pkg",
            vec![msg("Msg")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".test.pkg".into(), "::pkg_crate".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".test.pkg.Msg"), Some("::pkg_crate::Msg"));
    }

    #[test]
    fn test_extern_path_per_type_does_not_affect_unmapped_type() {
        // Guard: a per-type entry must not leak onto an unrelated type.
        let files = [make_file(
            "test.proto",
            "test.pkg",
            vec![msg("Msg"), msg("Other")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".test.pkg.Msg".into(), "::ext_crate::Msg".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".test.pkg.Msg"), Some("::ext_crate::Msg"));
        // `Other` has no entry — resolves locally.
        assert_eq!(ctx.rust_type(".test.pkg.Other"), Some("test::pkg::Other"));
    }

    #[test]
    fn test_keyword_package_segment_in_type_map() {
        // Proto package `google.type` — the type map stores plain string paths.
        // `r#` is added at the token level, not in the type map.
        let files = [make_file(
            "latlng.proto",
            "google.type",
            vec![msg("LatLng")],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".google.type.LatLng"),
            Some("google::type::LatLng")
        );
    }

    #[test]
    fn test_keyword_package_relative_same_package() {
        let files = [make_file(
            "latlng.proto",
            "google.type",
            vec![msg("LatLng"), msg("Expr")],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Same-package reference: just the type name (no module prefix).
        assert_eq!(
            ctx.rust_type_relative(".google.type.LatLng", "google.type", 0),
            Some("LatLng".into())
        );
    }

    #[test]
    fn test_keyword_package_cross_package() {
        let files = [
            make_file("latlng.proto", "google.type", vec![msg("LatLng")], vec![]),
            make_file("svc.proto", "google.cloud", vec![msg("Service")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Cross-package: relative path via super:: (keyword escaping at token level).
        // From google.cloud, go up one (past "cloud"), then into "type".
        assert_eq!(
            ctx.rust_type_relative(".google.type.LatLng", "google.cloud", 0),
            Some("super::type::LatLng".into())
        );
    }

    #[test]
    fn test_path_keyword_package_is_named_like_its_module() {
        for (keyword, module) in [("crate", "crate_"), ("super", "super_"), ("self", "self_")] {
            assert_eq!(crate::idents::escape_mod_ident(keyword), module);
            let package = format!("acme.{keyword}.v1");
            let files = [
                make_file(
                    "dep.proto",
                    &package,
                    vec![msg_with_nested("Foo", vec![msg("Inner")])],
                    vec![],
                ),
                make_file("app.proto", "acme.app", vec![msg("Bar")], vec![]),
            ];
            let config = CodeGenConfig::default();
            let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
            let foo = format!(".{package}.Foo");
            let inner = format!(".{package}.Foo.Inner");

            // Only the keyword of the package gets the suffix, not the `super`
            // that climbs out of `acme.app` and the message modules.
            assert_eq!(
                ctx.rust_type_relative(&foo, "acme.app", 0),
                Some(format!("super::{module}::v1::Foo"))
            );
            assert_eq!(
                ctx.rust_type_relative(&inner, "acme.app", 1),
                Some(format!("super::super::{module}::v1::foo::Inner"))
            );
            let split = ctx
                .rust_type_relative_split(&inner, "acme.app", 1)
                .expect("type resolves");
            assert_eq!(split.to_package, format!("super::super::{module}::v1"));
            assert_eq!(split.within_package, "foo::Inner");
            assert!(!split.is_extern);

            // A reference out of the package climbs through its module.
            assert_eq!(
                ctx.rust_type_relative(".acme.app.Bar", &package, 0),
                Some("super::super::app::Bar".into())
            );

            // A reference inside the package does not name it.
            assert_eq!(
                ctx.rust_type_relative(&inner, &package, 0),
                Some("foo::Inner".into())
            );
            let split = ctx
                .rust_type_relative_split(&foo, &package, 1)
                .expect("type resolves");
            assert_eq!(split.to_package, "super");
            assert_eq!(split.within_package, "Foo");
        }
    }

    #[test]
    fn test_package_that_starts_with_crate_is_local() {
        // `crate::v1::Foo` would be taken for an `extern_path` type.
        let files = [
            make_file("dep.proto", "crate.v1", vec![msg("Foo")], vec![]),
            make_file("app.proto", "app", vec![msg("Bar")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type_relative(".crate.v1.Foo", "crate.v1", 0),
            Some("Foo".into())
        );
        assert_eq!(
            ctx.rust_type_relative(".crate.v1.Foo", "app", 0),
            Some("super::crate_::v1::Foo".into())
        );
        let split = ctx
            .rust_type_relative_split(".crate.v1.Foo", "app", 0)
            .expect("type resolves");
        assert_eq!(split.to_package, "super::crate_::v1");
        assert!(!split.is_extern);
    }

    #[test]
    fn test_path_keyword_package_below_an_extern_prefix() {
        let files = [make_file(
            "dep.proto",
            "acme.super.v1",
            vec![msg("Foo")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".acme".into(), "::acme_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".acme.super.v1.Foo"),
            Some("::acme_protos::super_::v1::Foo")
        );
        assert_eq!(
            resolve_extern_prefix("acme.super.v1", &config.extern_paths),
            Some("::acme_protos::super_::v1".into())
        );
    }

    #[test]
    fn test_keyword_nested_message_module() {
        // Message named "Type" → module "type" in type map.
        let outer = msg_with_nested("Type", vec![msg("Inner")]);
        let files = [make_file("test.proto", "pkg", vec![outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.Type"), Some("pkg::Type"));
        assert_eq!(ctx.rust_type(".pkg.Type.Inner"), Some("pkg::type::Inner"));
    }

    #[test]
    fn test_unknown_type_returns_none() {
        let files = [make_file("test.proto", "pkg", vec![msg("Foo")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.Unknown"), None);
    }

    // ── Relative type resolution tests ───────────────────────────────────

    #[test]
    fn test_relative_same_package_top_level() {
        let files = [make_file("a.proto", "pkg", vec![msg("Foo")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // From top-level in same package: just the type name.
        assert_eq!(
            ctx.rust_type_relative(".pkg.Foo", "pkg", 0),
            Some("Foo".into())
        );
    }

    #[test]
    fn test_relative_cross_package() {
        let files = [
            make_file("a.proto", "pkg_a", vec![msg("Foo")], vec![]),
            make_file("b.proto", "pkg_b", vec![msg("Bar")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Cross-package: relative via super:: (up one from pkg_b, into pkg_a).
        assert_eq!(
            ctx.rust_type_relative(".pkg_a.Foo", "pkg_b", 0),
            Some("super::pkg_a::Foo".into())
        );
    }

    #[test]
    fn test_relative_no_package() {
        let files = [make_file("a.proto", "", vec![msg("Foo")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type_relative(".Foo", "", 0), Some("Foo".into()));
    }

    #[test]
    fn test_relative_unknown_returns_none() {
        let files = [make_file("a.proto", "pkg", vec![msg("Foo")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type_relative(".pkg.Unknown", "pkg", 0), None);
    }

    #[test]
    fn test_relative_dotted_package() {
        let files = [make_file("a.proto", "my.pkg", vec![msg("Foo")], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type_relative(".my.pkg.Foo", "my.pkg", 0),
            Some("Foo".into())
        );
    }

    #[test]
    fn test_relative_cross_dotted_packages() {
        let files = [
            make_file(
                "timestamp.proto",
                "google.protobuf",
                vec![msg("Timestamp")],
                vec![],
            ),
            make_file(
                "test.proto",
                "protobuf_test_messages.proto3",
                vec![msg("TestAllTypesProto3")],
                vec![],
            ),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        // Cross-package: relative via super:: (no common prefix, up 2 levels).
        assert_eq!(
            ctx.rust_type_relative(
                ".google.protobuf.Timestamp",
                "protobuf_test_messages.proto3",
                0,
            ),
            Some("super::super::google::protobuf::Timestamp".into())
        );
    }

    #[test]
    fn test_relative_nested_type_from_same_package() {
        // Referencing Outer.Inner from the same package.
        let outer = msg_with_nested("Outer", vec![msg("Inner")]);
        let files = [make_file("test.proto", "pkg", vec![outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        // Same package: strips the package prefix, keeps module path.
        assert_eq!(
            ctx.rust_type_relative(".pkg.Outer.Inner", "pkg", 0),
            Some("outer::Inner".into())
        );
    }

    #[test]
    fn test_nested_module_avoids_the_type_names_of_its_scope() {
        // `item` declares `struct item`, so its nested types are in `item_`.
        // In `Outer`, the enum `mode` takes the module name of `Mode`.
        let item = msg_with_nested("item", vec![msg("Inner")]);
        let outer = msg_with_nested_and_enums(
            "Outer",
            vec![
                msg_with_nested("leaf", vec![msg("Deep")]),
                msg_with_nested("Mode", vec![msg("Detail")]),
            ],
            vec![enum_desc("mode")],
        );
        let files = [make_file("test.proto", "pkg", vec![item, outer], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        assert_eq!(ctx.rust_type(".pkg.item"), Some("pkg::item"));
        assert_eq!(ctx.rust_type(".pkg.item.Inner"), Some("pkg::item_::Inner"));
        assert_eq!(
            ctx.rust_type(".pkg.Outer.leaf.Deep"),
            Some("pkg::outer::leaf_::Deep")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Outer.Mode.Detail"),
            Some("pkg::outer::mode_::Detail")
        );
        assert_eq!(ctx.nested_module_name("pkg", "item"), "item_");
        assert_eq!(ctx.message_module_name("pkg.Outer"), "outer");
        assert_eq!(ctx.message_module_name("pkg.Outer.leaf"), "leaf_");
    }

    #[test]
    fn test_nested_module_of_a_prefixed_type_keeps_its_name() {
        // With prefix `Pb` the struct is `Pbitem`, and `item` is free.
        let item = msg_with_nested("item", vec![msg("Inner")]);
        let files = [make_file("test.proto", "pkg", vec![item], vec![])];
        let config = CodeGenConfig {
            type_name_prefix: "Pb".to_string(),
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.rust_type(".pkg.item.Inner"), Some("pkg::item::PbInner"));
    }

    #[test]
    fn test_nested_module_named_after_a_path_keyword_gets_a_suffix() {
        let files = [make_file(
            "test.proto",
            "pkg",
            vec![
                msg_with_nested("Crate", vec![msg("Inner")]),
                msg_with_nested("Self", vec![msg("Inner")]),
            ],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".pkg.Crate.Inner"),
            Some("pkg::crate_::Inner")
        );
        assert_eq!(ctx.rust_type(".pkg.Self"), Some("pkg::Self_"));
        assert_eq!(ctx.rust_type(".pkg.Self.Inner"), Some("pkg::self_::Inner"));
    }

    #[test]
    fn test_reserved_module_names_do_not_depend_on_the_config() {
        let files = [make_file(
            "test.proto",
            "pkg",
            vec![
                msg_with_nested("Arbitrary", vec![msg("Inner")]),
                msg_with_nested("Oneof", vec![msg("Inner")]),
                msg_with_nested("Outer", vec![msg_with_nested("Oneof", vec![msg("Inner")])]),
            ],
            vec![],
        )];
        // `generate_arbitrary` and `generate_views` are at their defaults.
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".pkg.Arbitrary.Inner"),
            Some("pkg::arbitrary_::Inner")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Oneof.Inner"),
            Some("pkg::oneof_::Inner")
        );
        // `oneof` is taken at package level only.
        assert_eq!(
            ctx.rust_type(".pkg.Outer.Oneof.Inner"),
            Some("pkg::outer::oneof::Inner")
        );
    }

    #[test]
    fn test_top_level_module_avoids_an_enum_in_another_file() {
        let mode = || msg_with_nested("Mode", vec![msg("Detail")]);
        let same_file = [make_file(
            "a.proto",
            "pkg",
            vec![mode()],
            vec![enum_desc("mode")],
        )];
        let two_files = [
            make_file("a.proto", "pkg", vec![mode()], vec![]),
            make_file("b.proto", "pkg", vec![], vec![enum_desc("mode")]),
        ];
        let config = CodeGenConfig::default();
        for files in [&same_file[..], &two_files[..]] {
            let ctx = CodeGenContext::new(files, &config, &config.extern_paths);
            assert_eq!(
                ctx.rust_type(".pkg.Mode.Detail"),
                Some("pkg::mode_::Detail")
            );
        }
    }

    #[test]
    fn test_module_avoids_a_sub_package_named_after_a_path_keyword() {
        // The sub-package `pkg.crate` is the module `crate_`.
        let files = [
            make_file(
                "a.proto",
                "pkg",
                vec![msg_with_nested("Crate", vec![msg("Inner")])],
                vec![],
            ),
            make_file("b.proto", "pkg.crate", vec![msg("Thing")], vec![]),
            // A sub-package named `arbitrary` keeps that module name.
            make_file(
                "c.proto",
                "pkg",
                vec![msg_with_nested("Arbitrary", vec![msg("Inner")])],
                vec![],
            ),
            make_file("d.proto", "pkg.arbitrary", vec![msg("Thing")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".pkg.Crate.Inner"),
            Some("pkg::crate__::Inner")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Arbitrary.Inner"),
            Some("pkg::arbitrary_::Inner")
        );
    }

    #[test]
    fn test_extern_package_nested_types_use_the_renamed_modules() {
        let files = [
            make_file(
                "other.proto",
                "other",
                vec![
                    msg_with_nested("item", vec![msg("Inner")]),
                    msg_with_nested("Crate", vec![msg("Inner")]),
                    msg_with_nested("Outer", vec![msg_with_nested("leaf", vec![msg("Deep")])]),
                ],
                vec![],
            ),
            make_file("local.proto", "local", vec![msg("User")], vec![]),
        ];
        let config = CodeGenConfig {
            extern_paths: vec![(".other".into(), "::ext::other".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::for_generate(&files, &["local.proto".to_string()], &config);
        assert_eq!(
            ctx.rust_type(".other.item.Inner"),
            Some("::ext::other::item_::Inner")
        );
        assert_eq!(
            ctx.rust_type(".other.Crate.Inner"),
            Some("::ext::other::crate_::Inner")
        );
        assert_eq!(
            ctx.rust_type(".other.Outer.leaf.Deep"),
            Some("::ext::other::outer::leaf_::Deep")
        );
        // The `__buffa` trees are entered at the package and use the same
        // module path.
        let split = ctx
            .rust_type_relative_split(".other.item.Inner", "local", 0)
            .expect("type resolves");
        assert_eq!(split.to_package, "::ext::other");
        assert_eq!(split.within_package, "item_::Inner");
    }

    #[test]
    fn test_exact_extern_override_nested_types_use_the_renamed_module() {
        let files = [make_file(
            "test.proto",
            "pkg",
            vec![
                msg_with_nested("item", vec![msg("Inner")]),
                msg_with_nested("Crate", vec![msg("Inner")]),
                msg_with_nested("Outer", vec![msg_with_nested("leaf", vec![msg("Deep")])]),
            ],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![
                (".pkg.item".into(), "::ext::item".into()),
                (".pkg.Crate".into(), "::ext::Crate".into()),
                (".pkg.Outer.leaf".into(), "::ext::outer::leaf".into()),
            ],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".pkg.item.Inner"),
            Some("::ext::item_::Inner")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Crate.Inner"),
            Some("::ext::crate_::Inner")
        );
        assert_eq!(
            ctx.rust_type(".pkg.Outer.leaf.Deep"),
            Some("::ext::outer::leaf_::Deep")
        );
    }

    #[test]
    fn test_relative_shared_prefix_not_confused() {
        let files = [
            make_file("ab.proto", "a.b", vec![msg("Msg1")], vec![]),
            make_file("abc.proto", "a.bc", vec![msg("Msg2")], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        // `a.b.Msg1` from `a.bc` context: common prefix "a", up 1, into "b".
        assert_eq!(
            ctx.rust_type_relative(".a.b.Msg1", "a.bc", 0),
            Some("super::b::Msg1".into())
        );
        // `a.bc.Msg2` from `a.b` context: common prefix "a", up 1, into "bc".
        assert_eq!(
            ctx.rust_type_relative(".a.bc.Msg2", "a.b", 0),
            Some("super::bc::Msg2".into())
        );
    }

    // ── Nesting depth tests ────────────────────────────────────────────

    #[test]
    fn test_relative_cross_package_nesting_1() {
        // Simulates a nested message (inside a `pub mod`) referencing a type
        // from a sibling package. E.g., account.business.admin.v1 nested msg
        // referencing account.business.v1.Business.Status.
        let outer = msg_with_nested_and_enums("Business", vec![], vec![enum_desc("Status")]);
        let files = [
            make_file("admin.proto", "a.b.admin.v1", vec![msg("Svc")], vec![]),
            make_file("biz.proto", "a.b.v1", vec![outer], vec![]),
        ];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        // nesting=0 (top-level struct in admin.v1): up 2 (v1→admin), into v1
        assert_eq!(
            ctx.rust_type_relative(".a.b.v1.Business.Status", "a.b.admin.v1", 0),
            Some("super::super::v1::business::Status".into())
        );
        // nesting=1 (inside a nested message module): one extra super::
        assert_eq!(
            ctx.rust_type_relative(".a.b.v1.Business.Status", "a.b.admin.v1", 1),
            Some("super::super::super::v1::business::Status".into())
        );
    }

    #[test]
    fn test_relative_same_package_nesting_1() {
        // Nested message referencing a sibling type in the same package.
        let files = [make_file(
            "test.proto",
            "pkg",
            vec![msg("Foo"), msg("Bar")],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        // nesting=0: same package, just the name
        assert_eq!(
            ctx.rust_type_relative(".pkg.Foo", "pkg", 0),
            Some("Foo".into())
        );
        // nesting=1: inside a message module, needs one super::
        assert_eq!(
            ctx.rust_type_relative(".pkg.Foo", "pkg", 1),
            Some("super::Foo".into())
        );
        // nesting=2: doubly nested
        assert_eq!(
            ctx.rust_type_relative(".pkg.Foo", "pkg", 2),
            Some("super::super::Foo".into())
        );
    }

    // ── Extern path tests ─────────────────────────────────────────────

    #[test]
    fn test_resolve_file_extern_exact_match_only() {
        let mappings = [(
            "google/protobuf/descriptor.proto".to_string(),
            "::buffa_descriptor::generated::descriptor".to_string(),
        )];
        // Exact file path matches.
        assert_eq!(
            resolve_file_extern("google/protobuf/descriptor.proto", &mappings),
            Some("::buffa_descriptor::generated::descriptor"),
        );
        // No prefix matching — a sibling file in the same directory does
        // not match (its types live in a different generated module).
        assert_eq!(
            resolve_file_extern("google/protobuf/timestamp.proto", &mappings),
            None,
        );
        // No suffix matching either.
        assert_eq!(
            resolve_file_extern("vendor/google/protobuf/descriptor.proto", &mappings),
            None,
        );
    }

    #[test]
    fn test_resolve_extern_prefix_exact_match() {
        let result = resolve_extern_prefix(
            "my.common",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, Some("::common_protos".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_sub_package() {
        let result = resolve_extern_prefix(
            "my.common.sub",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, Some("::common_protos::sub".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_no_match() {
        let result = resolve_extern_prefix(
            "other.pkg",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, None);
    }

    #[test]
    fn test_resolve_extern_prefix_partial_name_no_match() {
        // ".my.common" should not match ".my.commonext"
        let result = resolve_extern_prefix(
            "my.commonext",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, None);
    }

    #[test]
    fn test_resolve_extern_prefix_longest_match_wins() {
        // When multiple prefixes match, the longest one should win.
        let result = resolve_extern_prefix(
            "my.common.sub",
            &[
                (".my".into(), "::crate_a".into()),
                (".my.common".into(), "::crate_b".into()),
            ],
        );
        assert_eq!(result, Some("::crate_b::sub".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_catchall() {
        let result = resolve_extern_prefix("greet.v1", &[(".".into(), "crate::proto".into())]);
        assert_eq!(result, Some("crate::proto::greet::v1".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_catchall_empty_pkg() {
        // Empty package with `.` catch-all hits the exact-match branch
        // (dotted == "." == proto_prefix) and returns the root as-is.
        let result = resolve_extern_prefix("", &[(".".into(), "crate::proto".into())]);
        assert_eq!(result, Some("crate::proto".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_catchall_longest_wins() {
        // `.` catch-all is the shortest possible prefix; any more-specific
        // mapping (including the auto-injected WKT mapping) takes priority.
        let result = resolve_extern_prefix(
            "google.protobuf",
            &[
                (".".into(), "crate::proto".into()),
                (
                    ".google.protobuf".into(),
                    "::buffa_types::google::protobuf".into(),
                ),
            ],
        );
        assert_eq!(result, Some("::buffa_types::google::protobuf".into()));
    }

    #[test]
    fn test_resolve_extern_prefix_catchall_keyword_package() {
        // Keyword segments stay unescaped at the string level; escaping to
        // `r#type` happens later in `idents::rust_path_to_tokens`.
        let result = resolve_extern_prefix("google.type", &[(".".into(), "crate::proto".into())]);
        assert_eq!(result, Some("crate::proto::google::type".into()));
    }

    // ── resolve_extern_type — per-type FQN resolution (issue #111) ─────────

    #[test]
    fn test_resolve_extern_type_exact_match() {
        // An exact entry for the type FQN is the full Rust path verbatim.
        let result = resolve_extern_type(
            ".google.protobuf.Timestamp",
            &[(
                ".google.protobuf.Timestamp".into(),
                "::pbjson_types::Timestamp".into(),
            )],
        );
        assert_eq!(result, Some("::pbjson_types::Timestamp".into()));
    }

    #[test]
    fn test_resolve_extern_type_escapes_a_prefix_mapped_type_name() {
        // The crate that owns the package declares `bool` as `bool_`.
        let prefix = [(".other.v1".to_string(), "::other::v1".to_string())];
        assert_eq!(
            resolve_extern_type(".other.v1.bool", &prefix),
            Some("::other::v1::bool_".into())
        );
        assert_eq!(
            resolve_extern_type(".other.v1.type", &prefix),
            Some("::other::v1::type_".into())
        );
        assert_eq!(
            resolve_extern_type(".other.v1.Outer.Self", &prefix),
            Some("::other::v1::outer::Self_".into())
        );
        // An exact entry is the caller's own path, used as written.
        assert_eq!(
            resolve_extern_type(
                ".other.v1.bool",
                &[(".other.v1.bool".into(), "::other::Flag".into())]
            ),
            Some("::other::Flag".into())
        );
    }

    #[test]
    fn test_resolve_extern_type_exact_wins_over_prefix() {
        // Exact-match-first: the per-type entry beats a covering package entry.
        let result = resolve_extern_type(
            ".my.pkg.Msg",
            &[
                (".my.pkg".into(), "::pkg_crate".into()),
                (".my.pkg.Msg".into(), "::ext_crate::Msg".into()),
            ],
        );
        assert_eq!(result, Some("::ext_crate::Msg".into()));
    }

    #[test]
    fn test_resolve_extern_type_package_prefix_appends_type() {
        // A package prefix yields `<rust_prefix>::<sub modules>::<TypeName>`,
        // matching what resolve_extern_prefix + the type name would build.
        let result = resolve_extern_type(
            ".my.common.sub.Msg",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, Some("::common_protos::sub::Msg".into()));
    }

    #[test]
    fn test_resolve_extern_type_catchall() {
        let result = resolve_extern_type(".greet.v1.Hello", &[(".".into(), "crate::proto".into())]);
        assert_eq!(result, Some("crate::proto::greet::v1::Hello".into()));
    }

    #[test]
    fn test_resolve_extern_type_no_match() {
        let result = resolve_extern_type(
            ".other.pkg.Msg",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, None);
    }

    #[test]
    fn test_resolve_extern_type_partial_name_no_match() {
        // ".my.common" must not match ".my.commonext.Msg" (dot-boundary).
        let result = resolve_extern_type(
            ".my.commonext.Msg",
            &[(".my.common".into(), "::common_protos".into())],
        );
        assert_eq!(result, None);
    }

    // ── rust_type_relative_split — extern branch ────────────────────────

    #[test]
    fn test_split_extern_top_level() {
        let outer = msg_with_nested("Value", vec![msg("Inner")]);
        let files = [make_file(
            "struct.proto",
            "google.protobuf",
            vec![outer],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let extern_paths = vec![(
            ".google.protobuf".into(),
            "::buffa_types::google::protobuf".into(),
        )];
        let ctx = CodeGenContext::new(&files, &config, &extern_paths);

        let split = ctx
            .rust_type_relative_split(".google.protobuf.Value", "my.pkg", 3)
            .expect("type resolves");
        assert!(split.is_extern);
        // Extern path is absolute → nesting irrelevant.
        assert_eq!(split.to_package, "::buffa_types::google::protobuf");
        assert_eq!(split.within_package, "Value");
    }

    #[test]
    fn test_split_extern_nested_type() {
        // Nested `.google.protobuf.Value.Inner` →
        // extern path `::buffa_types::google::protobuf::value::Inner`.
        // Segment-count slice: 2 within-package segments → cut after the
        // extern module prefix.
        let outer = msg_with_nested("Value", vec![msg("Inner")]);
        let files = [make_file(
            "struct.proto",
            "google.protobuf",
            vec![outer],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let extern_paths = vec![(
            ".google.protobuf".into(),
            "::buffa_types::google::protobuf".into(),
        )];
        let ctx = CodeGenContext::new(&files, &config, &extern_paths);

        let split = ctx
            .rust_type_relative_split(".google.protobuf.Value.Inner", "my.pkg", 0)
            .expect("nested type resolves");
        assert!(split.is_extern);
        assert_eq!(split.to_package, "::buffa_types::google::protobuf");
        assert_eq!(split.within_package, "value::Inner");
    }

    #[test]
    fn test_split_per_type_extern_override() {
        // Per-type override (issue #111): the `__buffa::` boundary recovery must
        // still split the override path at the package/within-package seam, so
        // callers compose `<to_package>::__buffa::view::<within_package>`
        // correctly. Both the overridden type and its nested children are
        // exercised.
        let outer = msg_with_nested("Outer", vec![msg("Inner")]);
        let files = [make_file("custom.proto", "my.pkg", vec![outer], vec![])];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.pkg.Outer".into(), "::ext::custom::Outer".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);

        let split = ctx
            .rust_type_relative_split(".my.pkg.Outer", "other.pkg", 2)
            .expect("overridden type resolves");
        assert!(split.is_extern);
        assert_eq!(split.to_package, "::ext::custom");
        assert_eq!(split.within_package, "Outer");

        // The nested type inherits the override's module, and the seam is
        // recovered the same way (2 within-package segments stripped).
        let nested = ctx
            .rust_type_relative_split(".my.pkg.Outer.Inner", "other.pkg", 0)
            .expect("nested type resolves");
        assert!(nested.is_extern);
        assert_eq!(nested.to_package, "::ext::custom");
        assert_eq!(nested.within_package, "outer::Inner");
    }

    #[test]
    fn test_extern_path_top_level_message() {
        let files = [make_file(
            "common.proto",
            "my.common",
            vec![msg("SharedMsg")],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".my.common.SharedMsg"),
            Some("::common_protos::SharedMsg")
        );
    }

    #[test]
    fn test_extern_path_nested_message() {
        let files = [make_file(
            "common.proto",
            "my.common",
            vec![msg_with_nested("Outer", vec![msg("Inner")])],
            vec![],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".my.common.Outer"),
            Some("::common_protos::Outer")
        );
        assert_eq!(
            ctx.rust_type(".my.common.Outer.Inner"),
            Some("::common_protos::outer::Inner")
        );
    }

    #[test]
    fn test_extern_path_nested_types_use_deconflicted_module() {
        // Mirrors pb.lyft.Money.{Currency,Breakdown} vs sub-package pb.lyft.money.
        let money =
            msg_with_nested_and_enums("Money", vec![msg("Breakdown")], vec![enum_desc("Currency")]);
        let files = [
            make_file("lyft_money.proto", "pb.lyft", vec![money], vec![]),
            make_file("money.proto", "pb.lyft.money", vec![msg("Money")], vec![]),
            make_file(
                "users.proto",
                "pb.lyft.users",
                vec![msg("DailyTotalFares")],
                vec![],
            ),
        ];
        let config = CodeGenConfig {
            extern_paths: vec![(".pb.lyft".into(), "::idl_pb_lyft::pb::lyft".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::for_generate(&files, &["users.proto".to_string()], &config);
        assert_eq!(
            ctx.rust_type(".pb.lyft.Money.Currency"),
            Some("::idl_pb_lyft::pb::lyft::money_::Currency")
        );
        assert_eq!(
            ctx.rust_type(".pb.lyft.Money.Breakdown"),
            Some("::idl_pb_lyft::pb::lyft::money_::Breakdown")
        );
    }

    #[test]
    fn for_generate_normalizes_extern_paths() {
        let files = [
            make_file("common.proto", "my.common", vec![msg("Shared")], vec![]),
            make_file("app.proto", "my.app", vec![], vec![]),
        ];
        let config = CodeGenConfig {
            extern_paths: vec![("my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::for_generate(&files, &["app.proto".to_string()], &config);
        assert_eq!(
            ctx.rust_type(".my.common.Shared"),
            Some("::common_protos::Shared")
        );
    }

    #[test]
    fn test_extern_path_enum() {
        let files = [make_file(
            "common.proto",
            "my.common",
            vec![],
            vec![enum_desc("Status")],
        )];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(
            ctx.rust_type(".my.common.Status"),
            Some("::common_protos::Status")
        );
    }

    #[test]
    fn test_extern_path_does_not_affect_other_packages() {
        let files = [
            make_file("common.proto", "my.common", vec![msg("SharedMsg")], vec![]),
            make_file(
                "service.proto",
                "my.service",
                vec![msg("MyService")],
                vec![],
            ),
        ];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Extern type uses absolute path.
        assert_eq!(
            ctx.rust_type(".my.common.SharedMsg"),
            Some("::common_protos::SharedMsg")
        );
        // Non-extern type uses normal package-derived path.
        assert_eq!(
            ctx.rust_type(".my.service.MyService"),
            Some("my::service::MyService")
        );
    }

    #[test]
    fn test_extern_path_relative_returns_absolute() {
        // When an extern type is referenced from another package,
        // rust_type_relative should return the full absolute path.
        let files = [
            make_file("common.proto", "my.common", vec![msg("SharedMsg")], vec![]),
            make_file(
                "service.proto",
                "my.service",
                vec![msg("MyService")],
                vec![],
            ),
        ];
        let config = CodeGenConfig {
            extern_paths: vec![(".my.common".into(), "::common_protos".into())],
            ..Default::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Cross-package reference to extern type: absolute path.
        assert_eq!(
            ctx.rust_type_relative(".my.common.SharedMsg", "my.service", 0),
            Some("::common_protos::SharedMsg".into())
        );
    }

    // ── is_enum_closed tests ──────────────────────────────────────────────

    #[test]
    fn test_is_enum_closed_proto3_default_open() {
        let files = [make_file("a.proto", "p", vec![], vec![enum_desc("E")])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // proto3 default (make_file has no syntax = proto2/implicit)
        // actually make_file doesn't set syntax, so it's proto2 default...
        // proto2 default is CLOSED.
        assert_eq!(ctx.is_enum_closed(".p.E"), Some(true));
    }

    #[test]
    fn test_is_enum_closed_editions_default_open() {
        let files = [editions_file("a.proto", "p", vec![], vec![enum_desc("E")])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // Edition 2023 default is OPEN.
        assert_eq!(ctx.is_enum_closed(".p.E"), Some(false));
    }

    #[test]
    fn test_is_enum_closed_per_enum_override() {
        // This is THE bug: enum with `option features.enum_type = CLOSED`
        // in an otherwise-open editions file must be detected as closed.
        let files = [editions_file(
            "a.proto",
            "p",
            vec![],
            vec![enum_desc("Open"), enum_with_closed_feature("Closed")],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.is_enum_closed(".p.Open"), Some(false));
        assert_eq!(ctx.is_enum_closed(".p.Closed"), Some(true));
    }

    #[test]
    fn test_is_enum_closed_nested_per_enum_override() {
        // Feature resolution through file → message → enum.
        let files = [editions_file(
            "a.proto",
            "p",
            vec![msg_with_nested_and_enums(
                "M",
                vec![],
                vec![enum_with_closed_feature("Inner")],
            )],
            vec![],
        )];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert_eq!(ctx.is_enum_closed(".p.M.Inner"), Some(true));
    }

    #[test]
    fn test_is_enum_closed_unknown_enum_returns_none() {
        let files = [editions_file("a.proto", "p", vec![], vec![])];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        // extern_path or missing enum → None (caller falls back).
        assert_eq!(ctx.is_enum_closed(".other.Unknown"), None);
    }

    #[test]
    fn test_for_generate_auto_injects_wkt_mapping() {
        // for_generate() must produce the same type_map as generate() uses
        // internally — including the auto-injected WKT extern_path.
        let ts_msg = DescriptorProto {
            name: Some("Timestamp".into()),
            ..Default::default()
        };
        let files = [FileDescriptorProto {
            name: Some("google/protobuf/timestamp.proto".into()),
            package: Some("google.protobuf".into()),
            syntax: Some("proto3".into()),
            message_type: vec![ts_msg],
            ..Default::default()
        }];
        let config = CodeGenConfig::default();
        // Not generating the WKT file itself → auto-mapping should kick in.
        let ctx = CodeGenContext::for_generate(&files, &["other.proto".into()], &config);
        assert_eq!(
            ctx.rust_type(".google.protobuf.Timestamp"),
            Some("::buffa_types::google::protobuf::Timestamp"),
            "WKT auto-mapping must be applied via for_generate"
        );
    }

    #[test]
    fn test_for_generate_suppresses_wkt_when_generating_wkt() {
        // When files_to_generate includes a google.protobuf file (building
        // buffa-types itself), the WKT auto-mapping must NOT be applied.
        let ts_msg = DescriptorProto {
            name: Some("Timestamp".into()),
            ..Default::default()
        };
        let files = [FileDescriptorProto {
            name: Some("google/protobuf/timestamp.proto".into()),
            package: Some("google.protobuf".into()),
            syntax: Some("proto3".into()),
            message_type: vec![ts_msg],
            ..Default::default()
        }];
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::for_generate(
            &files,
            &["google/protobuf/timestamp.proto".into()],
            &config,
        );
        // No extern mapping → local-package path.
        assert_eq!(
            ctx.rust_type(".google.protobuf.Timestamp"),
            Some("google::protobuf::Timestamp")
        );
    }

    // ── matching_attributes tests ──────────────────────────────────────

    #[test]
    fn test_matching_attributes_catchall() {
        // "." matches every type.
        let attrs = vec![(".".into(), "#[derive(Foo)]".into())];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        assert!(result.to_string().contains("derive"));
    }

    #[test]
    fn test_matching_attributes_exact_match() {
        let attrs = vec![(".my.pkg.MyMessage".into(), "#[derive(Bar)]".into())];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        assert!(result.to_string().contains("derive"));
    }

    #[test]
    fn test_matching_attributes_package_prefix() {
        let attrs = vec![(".my.pkg".into(), "#[derive(Baz)]".into())];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        assert!(result.to_string().contains("derive"));
    }

    #[test]
    fn test_matching_attributes_no_partial_segment_match() {
        // ".my.pk" must not match ".my.pkg" (partial segment).
        let attrs = vec![(".my.pk".into(), "#[derive(Bad)]".into())];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_matching_attributes_no_match() {
        let attrs = vec![(".other.pkg".into(), "#[derive(Nope)]".into())];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_matching_attributes_multiple_accumulate() {
        // All matching entries are emitted, not just the first.
        let attrs = vec![
            (".".into(), "#[derive(A)]".into()),
            (".my.pkg".into(), "#[derive(B)]".into()),
        ];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.MyMessage").unwrap();
        let s = result.to_string();
        assert!(s.contains("A") && s.contains("B"));
    }

    #[test]
    fn test_matching_attributes_invalid_attr_errors() {
        // Unparseable attributes surface as a hard error so the user sees
        // the problem at build time rather than a silently-dropped attribute.
        let attrs = vec![(".".into(), "not valid {{{{".into())];
        let err = CodeGenContext::matching_attributes(&attrs, "my.pkg.Msg").unwrap_err();
        assert!(matches!(
            err,
            crate::CodeGenError::InvalidCustomAttribute { .. }
        ));
    }

    /// The `detail` of the error `matching_attributes` gives for `attribute`.
    fn attribute_error_detail(attribute: &str) -> String {
        let attrs = vec![(".my.pkg".to_string(), attribute.to_string())];
        match CodeGenContext::matching_attributes(&attrs, "my.pkg.Msg") {
            Err(crate::CodeGenError::InvalidCustomAttribute {
                path,
                attribute: reported,
                detail,
            }) => {
                assert_eq!(path, ".my.pkg");
                assert_eq!(reported, attribute);
                detail
            }
            other => panic!("{attribute:?}: expected InvalidCustomAttribute, got {other:?}"),
        }
    }

    #[test]
    fn test_matching_attributes_rejects_tokens_that_are_not_outer_attributes() {
        // Each of these lexes as a token stream, so it used to be spliced
        // into the generated code as written.
        for attribute in [
            "serde(skip)",
            "pub extra: u32,",
            "#[derive(A)] pub extra: u32,",
            "#[derive(A)] serde(skip)",
            "derive(A) #[derive(B)]",
        ] {
            assert_eq!(
                attribute_error_detail(attribute),
                "expected an outer attribute of the form `#[...]`",
                "{attribute:?}"
            );
        }
    }

    #[test]
    fn test_matching_attributes_rejects_an_inner_attribute() {
        for attribute in ["#![allow(dead_code)]", "//! Module docs."] {
            assert_eq!(
                attribute_error_detail(attribute),
                "an inner attribute `#![...]` is not accepted; write `#[...]`",
                "{attribute:?}"
            );
        }
    }

    #[test]
    fn test_matching_attributes_rejects_a_string_without_an_attribute() {
        for attribute in ["", "  \n"] {
            assert_eq!(
                attribute_error_detail(attribute),
                "expected at least one `#[...]` attribute",
                "{attribute:?}"
            );
        }
    }

    #[test]
    fn test_matching_attributes_multiple_in_one_string() {
        // Several `#[...]` attributes in a single string stay valid, and a
        // doc comment is an outer attribute.
        let attrs = vec![(
            ".".into(),
            "/// Doc.\n#[derive(A)] #[serde(rename = \"b\")] \
             #[cfg_attr(feature = \"json\", serde(default))]"
                .into(),
        )];
        let result = CodeGenContext::matching_attributes(&attrs, "my.pkg.Msg").unwrap();
        let parsed: syn::ItemStruct = syn::parse2(quote::quote!(#result struct S;)).unwrap();
        let paths: Vec<String> = parsed
            .attrs
            .iter()
            .map(|attr| attr.path().get_ident().unwrap().to_string())
            .collect();
        assert_eq!(paths, ["doc", "derive", "serde", "cfg_attr"]);
    }

    #[test]
    fn test_matches_proto_prefix_catchall() {
        assert!(matches_proto_prefix(".", ".anything.here"));
        assert!(matches_proto_prefix(".", "."));
    }

    #[test]
    fn test_matches_proto_prefix_segment_boundary() {
        // Segment-aware: ".my.pk" must not match ".my.pkg".
        assert!(!matches_proto_prefix(".my.pk", ".my.pkg.Msg"));
        // But full-segment prefix match does.
        assert!(matches_proto_prefix(".my.pkg", ".my.pkg.Msg"));
    }

    /// Resolve `fqns` under `global` + `rules` for JSON strictness, in order.
    fn resolve_deny_unknown_json(global: bool, rules: &[(&str, bool)], fqns: &[&str]) -> Vec<bool> {
        let files = [make_file("t.proto", "test", vec![msg("Outer")], vec![])];
        let config = CodeGenConfig {
            deny_unknown_json_fields: global,
            deny_unknown_json_fields_in: rules
                .iter()
                .map(|(path, enabled)| ((*path).to_string(), *enabled))
                .collect(),
            ..CodeGenConfig::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        fqns.iter()
            .map(|f| ctx.deny_unknown_json_fields(f))
            .collect()
    }

    #[test]
    fn deny_unknown_json_fields_defaults_to_lenient() {
        assert_eq!(
            resolve_deny_unknown_json(false, &[], &["test.Outer"]),
            [false]
        );
    }

    #[test]
    fn deny_unknown_json_fields_last_matching_rule_wins() {
        // A later, more specific rule carves a message back out of a broader
        // one, and the dotted and undotted spellings resolve alike.
        let config = CodeGenConfig {
            deny_unknown_json_fields: false,
            deny_unknown_json_fields_in: vec![
                (".test".to_string(), true),
                (".test.Lenient".to_string(), false),
            ],
            ..CodeGenConfig::default()
        };
        let files = [make_file(
            "t.proto",
            "test",
            vec![msg("Strict"), msg("Lenient")],
            vec![],
        )];
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert!(ctx.deny_unknown_json_fields("test.Strict"));
        assert!(ctx.deny_unknown_json_fields(".test.Strict"));
        assert!(!ctx.deny_unknown_json_fields("test.Lenient"));
        assert!(!ctx.deny_unknown_json_fields("test.Lenient.Child"));
        assert!(!ctx.deny_unknown_json_fields("other.Msg"));
    }

    #[test]
    fn deny_unknown_json_fields_parent_rule_covers_nested_messages() {
        // Segment-aware prefix: nested messages are covered, a sibling whose
        // name merely starts with the same characters is not.
        let got = resolve_deny_unknown_json(
            false,
            &[(".test.Outer", true)],
            &[
                "test.Outer",
                "test.Outer.Inner",
                "test.Outer.Inner.Deep",
                "test.OuterX",
                "test.Other",
            ],
        );
        assert_eq!(got, [true, true, true, false, false]);
    }

    #[test]
    fn deny_unknown_json_fields_child_rule_does_not_enable_parent() {
        let got = resolve_deny_unknown_json(
            false,
            &[(".test.Outer.Inner", true)],
            &["test.Outer", "test.Outer.Inner", "test.Outer.Inner.Deep"],
        );
        assert_eq!(got, [false, true, true]);
    }

    #[test]
    fn preserve_unknown_fields_path_override_last_match_wins() {
        let files = [make_file(
            "t.proto",
            "test",
            vec![msg("Keep"), msg("Drop"), msg("Nested")],
            vec![],
        )];
        let config = CodeGenConfig {
            preserve_unknown_fields: false,
            preserve_unknown_fields_in: vec![
                (".test".to_string(), true),
                (".test.Drop".to_string(), false),
            ],
            ..CodeGenConfig::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        assert!(ctx.preserve_unknown_fields("test.Keep"));
        assert!(ctx.preserve_unknown_fields(".test.Keep"));
        assert!(!ctx.preserve_unknown_fields("test.Drop"));
        // Package prefix `.test` matches nested FQNs; a more specific
        // `.test.Drop` rule still wins for Drop's children.
        assert!(ctx.preserve_unknown_fields("test.Keep.Nested"));
        assert!(!ctx.preserve_unknown_fields("test.Drop.Child"));
        assert!(!ctx.preserve_unknown_fields("other.Msg"));
    }

    /// Build a context over a single empty file and resolve `fqns` under
    /// `global` + `rules`, in order.
    fn resolve_preserve(global: bool, rules: &[(&str, bool)], fqns: &[&str]) -> Vec<bool> {
        let files = [make_file("t.proto", "test", vec![msg("Outer")], vec![])];
        let config = CodeGenConfig {
            preserve_unknown_fields: global,
            preserve_unknown_fields_in: rules
                .iter()
                .map(|(path, enabled)| ((*path).to_string(), *enabled))
                .collect(),
            ..CodeGenConfig::default()
        };
        let ctx = CodeGenContext::new(&files, &config, &config.extern_paths);
        fqns.iter()
            .map(|f| ctx.preserve_unknown_fields(f))
            .collect()
    }

    #[test]
    fn preserve_unknown_fields_child_rule_does_not_enable_parent() {
        // Enabling the nested type does not enable the enclosing message.
        let got = resolve_preserve(
            false,
            &[(".test.Outer.Inner", true)],
            &["test.Outer", "test.Outer.Inner", "test.Outer.Inner.Deep"],
        );
        assert_eq!(got, [false, true, true]);
    }

    #[test]
    fn preserve_unknown_fields_parent_rule_covers_nested_messages() {
        // A rule naming a message is a proto-segment prefix, so it also
        // covers every message nested inside it, but not a sibling whose
        // name merely starts with the same characters.
        let got = resolve_preserve(
            false,
            &[(".test.Outer", true)],
            &[
                "test.Outer",
                "test.Outer.Inner",
                "test.Outer.Inner.Deep",
                "test.OuterX",
                "test.Other",
            ],
        );
        assert_eq!(got, [true, true, true, false, false]);
    }

    #[test]
    fn preserve_unknown_fields_later_rule_carves_out_nested_message() {
        // Outer on, Inner off: expressible through `CodeGenConfig` because a
        // later, more specific rule wins over the enclosing one.
        let fqns = ["test.Outer", "test.Outer.Inner", "test.Outer.Inner.Deep"];
        let got = resolve_preserve(
            false,
            &[(".test.Outer", true), (".test.Outer.Inner", false)],
            &fqns,
        );
        assert_eq!(got, [true, false, false]);
        // Rule order decides: the same rules reversed re-enable Inner.
        let got = resolve_preserve(
            false,
            &[(".test.Outer.Inner", false), (".test.Outer", true)],
            &fqns,
        );
        assert_eq!(got, [true, true, true]);
    }

    #[test]
    fn preserve_unknown_fields_rules_can_disable_under_global_on() {
        let got = resolve_preserve(
            true,
            &[(".test.Drop", false)],
            &["test.Keep", "test.Drop", "test.Drop.Child"],
        );
        assert_eq!(got, [true, false, false]);
    }
}
