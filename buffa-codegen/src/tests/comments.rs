//! Tests for source code comment propagation into generated Rust code.

use super::*;
use crate::generated::descriptor::{
    descriptor_proto::ExtensionRange, source_code_info::Location, SourceCodeInfo,
};

fn make_location(path: Vec<i32>, leading: &str) -> Location {
    Location {
        path,
        leading_comments: Some(leading.to_string()),
        ..Default::default()
    }
}

#[test]
fn test_message_comment_in_generated_code() {
    let mut file = proto3_file("commented.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Person".to_string()),
        field: vec![make_field(
            "name",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_STRING,
        )],
        ..Default::default()
    });
    // Path [4, 0] = FileDescriptorProto.message_type[0]
    let mut sci = SourceCodeInfo::default();
    sci.location.push(make_location(
        vec![4, 0],
        " Represents a person in the system.\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["commented.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("Represents a person in the system."),
        "message doc comment should appear in generated code, got:\n{content}"
    );
}

#[test]
fn test_field_comment_in_generated_code() {
    let mut file = proto3_file("field_comment.proto");
    file.message_type.push(DescriptorProto {
        name: Some("User".to_string()),
        field: vec![make_field(
            "email",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_STRING,
        )],
        ..Default::default()
    });
    // Path [4, 0, 2, 0] = message_type[0].field[0]
    let mut sci = SourceCodeInfo::default();
    sci.location.push(make_location(
        vec![4, 0, 2, 0],
        " The user's email address.\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["field_comment.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("The user's email address."),
        "field doc comment should appear in generated code, got:\n{content}"
    );
}

#[test]
fn test_enum_comment_in_generated_code() {
    let mut file = proto3_file("enum_comment.proto");
    file.enum_type.push(EnumDescriptorProto {
        name: Some("Color".to_string()),
        value: vec![enum_value("UNSPECIFIED", 0), enum_value("RED", 1)],
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    // Path [5, 0] = enum_type[0]
    sci.location
        .push(make_location(vec![5, 0], " Available colors.\n"));
    // Path [5, 0, 2, 1] = enum_type[0].value[1] (RED)
    sci.location
        .push(make_location(vec![5, 0, 2, 1], " The color red.\n"));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["enum_comment.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("Available colors."),
        "enum doc comment should appear, got:\n{content}"
    );
    assert!(
        content.contains("The color red."),
        "enum value doc comment should appear, got:\n{content}"
    );
}

#[test]
fn test_oneof_comment_in_generated_code() {
    let mut file = proto3_file("oneof_comment.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Event".to_string()),
        field: vec![
            {
                let mut f = make_field("text", 1, Label::LABEL_OPTIONAL, Type::TYPE_STRING);
                f.oneof_index = Some(0);
                f
            },
            {
                let mut f = make_field("number", 2, Label::LABEL_OPTIONAL, Type::TYPE_INT32);
                f.oneof_index = Some(0);
                f
            },
        ],
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("payload".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    // Path [4, 0, 8, 0] = message_type[0].oneof_decl[0]
    sci.location.push(make_location(
        vec![4, 0, 8, 0],
        " The event payload variant.\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["oneof_comment.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("The event payload variant."),
        "oneof doc comment should appear, got:\n{content}"
    );
}

#[test]
fn test_extension_comments_in_generated_code() {
    let mut file = proto3_file("extension_docs.proto");
    file.package = Some("comments".to_string());
    file.syntax = Some("proto2".to_string());
    let extension = |name: &str, number| FieldDescriptorProto {
        name: Some(name.to_string()),
        number: Some(number),
        label: Some(Label::LABEL_OPTIONAL),
        r#type: Some(Type::TYPE_BOOL),
        extendee: Some(".comments.Target".to_string()),
        ..Default::default()
    };
    file.extension.push(extension("file_flag", 1001));
    file.message_type = vec![
        DescriptorProto {
            name: Some("Target".to_string()),
            extension_range: vec![ExtensionRange {
                start: Some(1000),
                end: Some(2000),
                ..Default::default()
            }],
            ..Default::default()
        },
        DescriptorProto {
            name: Some("Outer".to_string()),
            extension: vec![extension("nested_flag", 1002)],
            ..Default::default()
        },
    ];
    let mut sci = SourceCodeInfo::default();
    sci.location.push(make_location(
        vec![7, 0],
        " File-level extension description.\n",
    ));
    sci.location.push(make_location(
        vec![4, 1, 6, 0],
        " Nested extension description.\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["extension_docs.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("File-level extension description."),
        "file-level extension comment should appear, got:\n{content}"
    );
    assert!(
        content.contains("Nested extension description."),
        "nested extension comment should appear, got:\n{content}"
    );
    assert!(
        content.contains("Extension `file_flag` on `.comments.Target` (field 1001)."),
        "the generated extension summary should remain, got:\n{content}"
    );
    assert!(
        content.contains("Extension `nested_flag` on `.comments.Target` (field 1002)."),
        "the generated nested extension summary should remain, got:\n{content}"
    );
}

#[test]
fn test_no_source_code_info_still_generates() {
    // Ensure we don't crash when source_code_info is absent
    let mut file = proto3_file("no_sci.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Empty".to_string()),
        ..Default::default()
    });
    // No source_code_info set

    let result = generate(
        &[file],
        &["no_sci.proto".to_string()],
        &CodeGenConfig::default(),
    );
    assert!(result.is_ok(), "should generate without source_code_info");
}

#[test]
fn test_aip192_fq_ref_resolved_in_generated_doc() {
    let mut file = proto3_file("aip192_xrefs.proto");
    file.package = Some("example.v1".to_string());
    file.message_type.push(DescriptorProto {
        name: Some("Book".to_string()),
        ..Default::default()
    });
    file.message_type.push(DescriptorProto {
        name: Some("Library".to_string()),
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    sci.location.push(make_location(
        vec![4, 1],
        " Contains [Book][example.v1.Book] items.\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["aip192_xrefs.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("[Book]"),
        "FQ ref must be resolved to intra-doc link:\n{content}"
    );
    assert!(
        !content.contains("[Book](crate::example::v1::Book)"),
        "same-module label must omit redundant explicit target:\n{content}"
    );
    assert!(
        !content.contains("\\[Book\\]"),
        "resolved ref must not be escaped:\n{content}"
    );
}

#[test]
fn test_aip192_implied_ref_resolved() {
    let mut file = proto3_file("aip192_implied.proto");
    file.package = Some("example.v1".to_string());
    file.message_type.push(DescriptorProto {
        name: Some("Book".to_string()),
        ..Default::default()
    });
    file.message_type.push(DescriptorProto {
        name: Some("Library".to_string()),
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    sci.location
        .push(make_location(vec![4, 1], " See [Book][].\n"));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["aip192_implied.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        content.contains("[Book]"),
        "implied ref must resolve:\n{content}"
    );
    assert!(
        !content.contains("[Book](crate::example::v1::Book)"),
        "same-module implied ref must omit redundant explicit target:\n{content}"
    );
}

#[test]
fn test_links_are_relative_to_the_module_of_the_docs() {
    let message = |name: &str| DescriptorProto {
        name: Some(name.to_string()),
        ..Default::default()
    };
    let extension = |name: &str, number| FieldDescriptorProto {
        extendee: Some(".a.b.Target".to_string()),
        ..make_field(name, number, Label::LABEL_OPTIONAL, Type::TYPE_BOOL)
    };
    let comments = |comments: &[(&[i32], &str)]| SourceCodeInfo {
        location: comments
            .iter()
            .map(|(path, label)| make_location(path.to_vec(), &format!(" [{label}][a.b.Target]")))
            .collect(),
        ..Default::default()
    };
    let file = FileDescriptorProto {
        package: Some("a.b".to_string()),
        syntax: Some("proto2".to_string()),
        message_type: vec![
            DescriptorProto {
                extension_range: vec![ExtensionRange {
                    start: Some(100),
                    end: Some(200),
                    ..Default::default()
                }],
                ..message("Target")
            },
            DescriptorProto {
                nested_type: vec![message("Inner")],
                extension: vec![extension("nested_flag", 100)],
                field: vec![FieldDescriptorProto {
                    oneof_index: Some(0),
                    ..make_field("text", 1, Label::LABEL_OPTIONAL, Type::TYPE_STRING)
                }],
                oneof_decl: vec![OneofDescriptorProto {
                    name: Some("kind".to_string()),
                    ..Default::default()
                }],
                ..message("Outer")
            },
        ],
        extension: vec![extension("file_flag", 101)],
        source_code_info: comments(&[
            (&[4, 1, 3, 0], "inner"),
            (&[4, 1, 6, 0], "nested extension"),
            (&[4, 1, 8, 0], "oneof"),
            (&[7, 0], "file extension"),
        ])
        .into(),
        ..proto3_file("b.proto")
    };
    let other = FileDescriptorProto {
        package: Some("a.c".to_string()),
        message_type: vec![message("Other")],
        source_code_info: comments(&[(&[4, 0], "package")]).into(),
        ..proto3_file("c.proto")
    };

    let names = ["b.proto".to_string(), "c.proto".to_string()];
    let result = generate(&[file, other], &names, &CodeGenConfig::default())
        .expect("generation should succeed");

    let content = &joined(&result);
    for link in [
        "[inner](super::Target)",
        "[inner](super::super::super::Target)", // view
        "[nested extension](super::Target)",
        "[oneof](super::super::super::Target)",
        "[file extension](super::super::Target)",
        "[package](super::b::Target)",
        "[package](super::super::super::b::Target)", // view
    ] {
        assert!(content.contains(link), "{link} is missing:\n{content}");
    }
}

#[test]
fn test_aip192_unknown_ref_falls_back_to_escape() {
    let mut file = proto3_file("aip192_fallback.proto");
    file.package = Some("my.pkg".to_string());
    file.message_type.push(DescriptorProto {
        name: Some("Msg".to_string()),
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    sci.location.push(make_location(
        vec![4, 0],
        " See [Unknown][some.other.Unknown].\n",
    ));
    file.source_code_info = sci.into();

    let result = generate(
        &[file],
        &["aip192_fallback.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("generation should succeed");

    let content = &joined(&result);
    assert!(
        !content.contains("[Unknown]("),
        "unresolvable ref must not emit link:\n{content}"
    );
}

#[test]
fn test_view_gets_same_comment_as_message() {
    let mut file = proto3_file("view_comment.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Greeter".to_string()),
        field: vec![make_field(
            "name",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_STRING,
        )],
        ..Default::default()
    });
    let mut sci = SourceCodeInfo::default();
    sci.location
        .push(make_location(vec![4, 0], " A greeter message.\n"));
    file.source_code_info = sci.into();

    let config = CodeGenConfig {
        generate_views: true,
        ..Default::default()
    };
    let result = generate(&[file], &["view_comment.proto".to_string()], &config)
        .expect("generation should succeed");

    let content = &joined(&result);
    // The comment should appear on both the owned struct and the view struct
    let count = content.matches("A greeter message.").count();
    assert!(
        count >= 2,
        "comment should appear on both Greeter and GreeterView, found {count} occurrence(s)"
    );
}
