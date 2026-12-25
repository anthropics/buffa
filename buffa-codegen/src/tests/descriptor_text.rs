//! Tests that text from a descriptor stays text: an invalid name returns an
//! error, and a comment or a string only changes comments and literals.

use super::*;
use crate::generated::descriptor::source_code_info::Location;
use crate::generated::descriptor::{MethodDescriptorProto, ServiceDescriptorProto, SourceCodeInfo};
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;

fn config() -> CodeGenConfig {
    CodeGenConfig {
        generate_json: true,
        generate_text: true,
        generate_reflection: true,
        ..Default::default()
    }
}

/// A file with at least one element of every kind that has a name.
fn sample() -> FileDescriptorProto {
    let some = |name: &str| Some(name.to_string());
    let optional = |name, number, ty| make_field(name, number, Label::LABEL_OPTIONAL, ty);
    let hue = EnumDescriptorProto {
        name: some("Hue"),
        value: vec![enum_value("RED", 0)],
        ..Default::default()
    };
    let mut text = optional("text", 1, Type::TYPE_STRING);
    text.default_value = some("x");
    let mut raw = optional("raw", 2, Type::TYPE_BYTES);
    raw.default_value = some("x");
    let mut color = optional("color", 3, Type::TYPE_ENUM);
    color.type_name = some(".pkg.sub.Hue");
    color.default_value = some("RED");
    let mut member = optional("member", 4, Type::TYPE_INT32);
    member.oneof_index = Some(0);
    let mut extension = optional("extra", 100, Type::TYPE_INT32);
    extension.extendee = some(".pkg.sub.Outer");

    FileDescriptorProto {
        package: some("pkg.sub"),
        syntax: some("proto2"),
        enum_type: vec![hue.clone()],
        message_type: vec![DescriptorProto {
            name: some("Outer"),
            field: vec![text, raw, color, member],
            oneof_decl: vec![OneofDescriptorProto {
                name: some("choice"),
                ..Default::default()
            }],
            nested_type: vec![DescriptorProto {
                name: some("Inner"),
                extension: vec![extension.clone()],
                ..Default::default()
            }],
            enum_type: vec![hue],
            ..Default::default()
        }],
        extension: vec![extension],
        service: vec![ServiceDescriptorProto {
            name: some("Service"),
            method: vec![MethodDescriptorProto {
                name: some("Call"),
                input_type: some(".pkg.sub.Outer"),
                output_type: some(".pkg.sub.Outer"),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..proto3_file("a.proto")
    }
}

#[test]
fn invalid_name_returns_error() {
    type Slot = fn(&mut FileDescriptorProto) -> &mut Option<String>;
    let slots: [(&str, Slot); 18] = [
        ("package", |f| &mut f.package),
        ("enum", |f| &mut f.enum_type[0].name),
        ("enum value", |f| &mut f.enum_type[0].value[0].name),
        ("message", |f| &mut f.message_type[0].name),
        ("oneof", |f| &mut f.message_type[0].oneof_decl[0].name),
        ("field", |f| &mut f.message_type[0].field[0].name),
        ("type reference", |f| {
            &mut f.message_type[0].field[2].type_name
        }),
        ("default value", |f| {
            &mut f.message_type[0].field[2].default_value
        }),
        ("message", |f| &mut f.message_type[0].nested_type[0].name),
        ("field", |f| {
            &mut f.message_type[0].nested_type[0].extension[0].name
        }),
        ("enum", |f| &mut f.message_type[0].enum_type[0].name),
        ("enum value", |f| {
            &mut f.message_type[0].enum_type[0].value[0].name
        }),
        ("field", |f| &mut f.extension[0].name),
        ("type reference", |f| &mut f.extension[0].extendee),
        ("service", |f| &mut f.service[0].name),
        ("method", |f| &mut f.service[0].method[0].name),
        ("type reference", |f| &mut f.service[0].method[0].input_type),
        ("type reference", |f| {
            &mut f.service[0].method[0].output_type
        }),
    ];
    generate(&[sample()], &["a.proto".into()], &config()).expect("the sample itself is valid");

    for (index, (kind, slot)) in slots.iter().enumerate() {
        for bad in ["two words", "1st", "caf\u{e9}", "a-b", "a..b"] {
            let mut file = sample();
            *slot(&mut file) = Some(bad.into());
            // With an empty list, the file is only an import.
            for requested in [vec!["a.proto".to_string()], vec![]] {
                match generate(std::slice::from_ref(&file), &requested, &config()) {
                    Err(CodeGenError::InvalidName {
                        file,
                        element,
                        name,
                    }) => {
                        assert_eq!((&*file, element, &*name), ("a.proto", *kind, bad));
                    }
                    other => panic!("slot {index}, {kind} {bad:?}: {other:?}"),
                }
            }
        }
    }
}

#[test]
fn file_name_with_line_break_returns_error() {
    for name in ["a\nb.proto", "a\rb.proto"] {
        let error = generate(&[proto3_file(name)], &[name.into()], &config()).unwrap_err();
        assert!(matches!(
            error,
            CodeGenError::InvalidName {
                element: "file",
                ..
            }
        ));
        assert!(!error.to_string().contains(['\n', '\r']), "{error}");
    }
}

#[test]
fn windows_paths_are_rejected_and_stems_are_safe() {
    for name in [r"..\a.proto", "C:a.proto"] {
        let file = FileDescriptorProto {
            name: Some(name.into()),
            ..sample()
        };
        assert!(generate(&[file], &[name.into()], &config()).is_err());
        assert!(!crate::proto_path_to_stem(name).contains(['\\', ':']));
    }
}

#[test]
#[should_panic(expected = "two words")]
fn module_tree_with_invalid_package_panics() {
    generate_module_tree(&[("a.mod.rs", "two words")], IncludeMode::OutDir, false);
}

/// The code without its doc comments, and with every literal blank.
fn without_text(tokens: TokenStream) -> String {
    let mut out = String::new();
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct)
                if punct.as_char() == '#'
                    && tokens
                        .peek()
                        .is_some_and(|t| t.to_string().starts_with("[doc =")) =>
            {
                tokens.next();
            }
            TokenTree::Group(group) => {
                out += &format!("{:?}({})", group.delimiter(), without_text(group.stream()));
            }
            TokenTree::Literal(_) => out += "_ ",
            // prettyplease adds a trailing comma where it breaks a line.
            TokenTree::Punct(punct) if punct.as_char() == ',' => {}
            other => out += &format!("{other} "),
        }
    }
    out
}

#[test]
fn comments_and_strings_leave_code_unchanged() {
    let code = |text: &str| {
        let mut file = sample();
        // Keep descriptor paths valid while exercising unfiltered comments
        // and string literals, including NUL and backslash, below.
        let name = format!("{}.proto", text.replace(['\n', '\r', '\0', '\\'], " "));
        file.name = Some(name.clone());
        let paths: [&[i32]; 9] = [
            &[4, 0],
            &[4, 0, 2, 0],
            &[4, 0, 8, 0],
            &[4, 0, 3, 0],
            &[4, 0, 3, 0, 6, 0],
            &[4, 0, 4, 0],
            &[5, 0],
            &[5, 0, 2, 0],
            &[7, 0],
        ];
        file.source_code_info = SourceCodeInfo {
            location: paths
                .iter()
                .map(|path| Location {
                    path: path.to_vec(),
                    leading_detached_comments: vec![text.into()],
                    leading_comments: Some(text.into()),
                    trailing_comments: Some(text.into()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
        .into();
        let fields = &mut file.message_type[0].field;
        fields[0].json_name = Some(text.into());
        fields[0].default_value = Some(text.into());
        // C-escaped, so a backslash would not be one byte of it.
        fields[1].default_value = Some(text.replace('\\', "/"));

        let files = generate(&[file], &[name], &config()).expect("text is no error");
        let entries: Vec<_> = files
            .iter()
            .filter(|f| f.kind == GeneratedFileKind::PackageMod)
            .map(|f| (format!("{text}.rs"), f.package.as_str()))
            .collect();
        let trees = [IncludeMode::OutDir, IncludeMode::Relative("gen/")]
            .map(|mode| generate_module_tree(&entries, mode, false));
        files
            .iter()
            .map(|f| &f.content)
            .chain(&trees)
            .map(|content| without_text(syn::parse_file(content).unwrap().into_token_stream()))
            .collect::<Vec<_>>()
    };

    let text = "\" ' \\ */ /* // \n/// {} \r\n//! \r#![x] \"# \0";
    assert_eq!(code(text), code(&"x".repeat(text.len())));
}

#[test]
fn nul_in_descriptor_file_name_is_rejected() {
    let mut file = sample();
    let name = String::from("unsafe\0.proto");
    file.name = Some(name.clone());
    assert!(generate(&[file], &[name], &config()).is_err());
}
