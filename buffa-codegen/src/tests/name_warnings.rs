//! `allow_adjusted_names`: acknowledge the warnings about field and oneof
//! names that codegen adjusted, per proto path.

use super::*;

/// `package.Msg` with a member pair that collides after keyword escaping
/// (`self`, `self_`) and one that collides under `idiomatic_field_names`
/// (`user_name`, `userName`), so the message gets both warnings. The numbers
/// start at `first`: a member with the same name and number in two messages
/// shares its Rust name, and tests need independent ones.
fn colliding_file(package: &str, first: i32) -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some(format!("{package}.proto")),
        package: Some(package.to_string()),
        syntax: Some("proto2".to_string()),
        message_type: vec![colliding_message("Msg", first)],
        ..Default::default()
    }
}

fn colliding_message(name: &str, first: i32) -> DescriptorProto {
    DescriptorProto {
        name: Some(name.to_string()),
        field: ["self", "self_", "user_name", "userName"]
            .iter()
            .zip(first..)
            .map(|(name, number)| make_field(name, number, Label::LABEL_OPTIONAL, Type::TYPE_INT32))
            .collect(),
        ..Default::default()
    }
}

/// Generate the files in `generate_files` with `rules`.
fn generate_allowing(
    files: &[FileDescriptorProto],
    generate_files: &[&str],
    rules: &[&str],
) -> (Vec<GeneratedFile>, Vec<CodeGenWarning>) {
    let config = CodeGenConfig {
        idiomatic_field_names: true,
        allow_adjusted_names: rules.iter().map(|r| (*r).to_string()).collect(),
        ..Default::default()
    };
    let generate_files: Vec<String> = generate_files.iter().map(|f| (*f).to_string()).collect();
    generate_with_diagnostics(files, &generate_files, &config).expect("generation succeeds")
}

/// The messages with a keyword warning and those with an idiomatic one.
fn adjusted_messages(warnings: &[CodeGenWarning]) -> (Vec<&str>, Vec<&str>) {
    let mut keyword = Vec::new();
    let mut idiomatic = Vec::new();
    for warning in warnings {
        match warning {
            CodeGenWarning::KeywordEscapedNamesAdjusted { message_name, .. } => {
                keyword.push(message_name.as_str());
            }
            CodeGenWarning::IdiomaticFieldNamesAdjusted { message_name, .. } => {
                idiomatic.push(message_name.as_str());
            }
            _ => {}
        }
    }
    keyword.sort_unstable();
    idiomatic.sort_unstable();
    (keyword, idiomatic)
}

fn unused_rules(warnings: &[CodeGenWarning]) -> Vec<&str> {
    warnings
        .iter()
        .filter_map(|warning| match warning {
            CodeGenWarning::AllowAdjustedNamesRuleMatchedNothing { rule } => Some(rule.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_covered_message_keeps_its_adjusted_names_without_a_warning() {
    let files = [colliding_file("vendor", 1)];
    let (before, warnings) = generate_allowing(&files, &["vendor.proto"], &[]);
    assert_eq!(
        adjusted_messages(&warnings),
        (vec!["vendor.Msg"], vec!["vendor.Msg"])
    );
    let content = joined(&before);
    assert!(content.contains("pub self__:"), "{content}");
    assert!(content.contains("pub user_name_f4:"), "{content}");

    for rule in [".", ".vendor", ".vendor.Msg"] {
        let (after, warnings) = generate_allowing(&files, &["vendor.proto"], &[rule]);
        assert!(warnings.is_empty(), "{rule}: {warnings:?}");
        assert_eq!(joined(&after), content, "{rule} changes only the warnings");
    }
}

#[test]
fn a_rule_covers_nested_messages_and_no_neighbour() {
    let mut vendor = colliding_file("vendor", 1);
    vendor.message_type[0]
        .nested_type
        .push(colliding_message("Inner", 11));
    // Same prefix as `.vendor.Msg` and `.vendor`, but not under them.
    vendor.message_type.push(colliding_message("MsgTwo", 21));
    let own = colliding_file("vendored", 31);
    let files = [vendor, own];
    let generated = ["vendor.proto", "vendored.proto"];

    let (_, warnings) = generate_allowing(&files, &generated, &[".vendor.Msg"]);
    let left = vec!["vendor.MsgTwo", "vendored.Msg"];
    assert_eq!(adjusted_messages(&warnings), (left.clone(), left));

    let (_, warnings) = generate_allowing(&files, &generated, &[".vendor"]);
    let left = vec!["vendored.Msg"];
    assert_eq!(adjusted_messages(&warnings), (left.clone(), left));

    let (_, warnings) = generate_allowing(&files, &generated, &[".vendor", ".vendored.Msg"]);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_message_that_inherits_a_name_from_a_covered_one_still_warns() {
    // `own.Msg` has no collision. Its two members have the name and number of
    // the ones that the vendored message renames, so their Rust names change
    // too, one in each plan.
    let own = FileDescriptorProto {
        name: Some("own.proto".to_string()),
        package: Some("own".to_string()),
        syntax: Some("proto2".to_string()),
        message_type: vec![DescriptorProto {
            name: Some("Msg".to_string()),
            field: vec![
                make_field("self", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
                make_field("userName", 4, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let files = [colliding_file("vendor", 1), own];
    let (_, warnings) = generate_allowing(&files, &["vendor.proto", "own.proto"], &[".vendor"]);
    assert_eq!(
        adjusted_messages(&warnings),
        (vec!["own.Msg"], vec!["own.Msg"])
    );
}

#[test]
fn a_rule_covers_a_message_without_a_package() {
    let mut file = colliding_file("vendor", 1);
    file.package = None;
    let (_, warnings) = generate_allowing(&[file], &["vendor.proto"], &[".Msg"]);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_rule_that_matches_no_message_warns() {
    // `quiet.Msg` has no adjusted name, and `imported.Msg` is not generated by
    // this call. A rule for either is no mistake: another call may generate
    // the message, and a later schema may adjust a name in it.
    let used = [".vendor", ".vendor.Msg", ".quiet", ".imported"];
    let unused = [".vendor.Msgs", ".vendor.Msg.self", ".vend", ".missing"];
    let rules: Vec<&str> = used.iter().chain(&unused).copied().collect();
    let plain = |package: &str| FileDescriptorProto {
        name: Some(format!("{package}.proto")),
        package: Some(package.to_string()),
        message_type: vec![DescriptorProto {
            name: Some("Msg".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let files = [
        colliding_file("vendor", 1),
        plain("quiet"),
        plain("imported"),
    ];
    let (_, warnings) = generate_allowing(&files, &["vendor.proto", "quiet.proto"], &rules);
    assert_eq!(unused_rules(&warnings), unused, "{warnings:?}");
    assert_eq!(adjusted_messages(&warnings), (vec![], vec![]));

    // `"."` is never a mistake, not even in a call without messages.
    let empty = FileDescriptorProto {
        name: Some("empty.proto".to_string()),
        ..Default::default()
    };
    let (_, warnings) = generate_allowing(&[empty], &["empty.proto"], &["."]);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_rule_can_cover_a_message_of_an_imported_file() {
    // The idiomatic plan reports the messages of imported files as well.
    let files = [colliding_file("vendor", 1), colliding_file("own", 11)];
    let (_, warnings) = generate_allowing(&files, &["own.proto"], &[]);
    assert_eq!(
        adjusted_messages(&warnings),
        (vec!["own.Msg"], vec!["own.Msg", "vendor.Msg"])
    );

    let (_, warnings) = generate_allowing(&files, &["own.proto"], &[".vendor"]);
    assert_eq!(
        adjusted_messages(&warnings),
        (vec!["own.Msg"], vec!["own.Msg"])
    );
    assert_eq!(unused_rules(&warnings), Vec::<&str>::new());
}

#[test]
fn both_warnings_say_how_to_acknowledge_them() {
    let (_, warnings) = generate_allowing(
        &[colliding_file("vendor", 1)],
        &["vendor.proto"],
        &[".typo"],
    );
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    let texts: Vec<String> = warnings.iter().map(ToString::to_string).collect();
    for text in &texts[..2] {
        assert!(
            text.contains(r#".allow_adjusted_names(&[".vendor.Msg"])"#),
            "{text}"
        );
        assert!(text.contains("allow_adjusted_names=.vendor.Msg"), "{text}");
    }
    assert!(
        texts[2].contains("allow_adjusted_names rule '.typo'"),
        "{}",
        texts[2]
    );
}
