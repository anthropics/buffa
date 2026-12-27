//! The result of a generation does not depend on the number of threads.

use super::*;

type Generated = Result<(Vec<GeneratedFile>, Vec<CodeGenWarning>), CodeGenError>;

/// Makes a corpus fail to generate.
type Break = fn(&mut [FileDescriptorProto]);

/// Three packages of three files. Each file has a view, a oneof, an extension
/// and a field that warns.
fn corpus() -> Vec<FileDescriptorProto> {
    let mut files = Vec::new();
    for package in ["a", "b.c", "b.d"] {
        for number in 1..=3 {
            let mut file = proto3_file(&format!("{package}/f{number}.proto"));
            file.package = Some(package.to_string());
            let mut choice = make_field("x", 2, Label::LABEL_OPTIONAL, Type::TYPE_INT32);
            choice.oneof_index = Some(0);
            file.message_type.push(DescriptorProto {
                name: Some(format!("M{number}")),
                field: vec![
                    // Collides with a method of the owned view, which warns.
                    make_field("view", 1, Label::LABEL_OPTIONAL, Type::TYPE_STRING),
                    choice,
                ],
                oneof_decl: vec![OneofDescriptorProto {
                    name: Some("choice".to_string()),
                    ..Default::default()
                }],
                ..Default::default()
            });
            let mut ext = make_field(
                &format!("ext{number}"),
                50_000 + number,
                Label::LABEL_OPTIONAL,
                Type::TYPE_INT32,
            );
            ext.extendee = Some(".google.protobuf.MessageOptions".to_string());
            file.extension.push(ext);
            files.push(file);
        }
    }
    files
}

fn generate_with(
    files: &[FileDescriptorProto],
    config: &CodeGenConfig,
    workers: usize,
) -> Generated {
    let names: Vec<String> = files.iter().filter_map(|f| f.name.clone()).collect();
    let mut by_package = std::collections::BTreeMap::<String, Vec<_>>::new();
    for file in files {
        let package = file.package.clone().unwrap_or_default();
        by_package.entry(package).or_default().push(file);
    }
    let ctx = context::CodeGenContext::for_generate(files, &names, config);
    let custom = CustomElements {
        elements: [("::ext::Blob".to_string(), CustomElemKind::Bytes)].into(),
        ..Default::default()
    };
    generate_packages(ctx, &by_package, b"fds", &custom, |_, _| workers)
}

fn configs() -> [CodeGenConfig; 2] {
    let mut config = CodeGenConfig {
        generate_views: true,
        generate_json: true,
        generate_text: true,
        generate_reflection: true,
        ..Default::default()
    };
    let multi_file = config.clone();
    config.file_per_package = true;
    config.idiomatic_imports = true;
    [multi_file, config]
}

fn contents(files: &[GeneratedFile]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|f| (f.name.as_str(), f.content.as_str()))
        .collect()
}

#[test]
fn files_and_warnings_are_the_same_on_any_number_of_threads() {
    let files = corpus();
    for config in configs() {
        let (one, one_warnings) = generate_with(&files, &config, 1).expect("generates");
        let (four, four_warnings) = generate_with(&files, &config, 4).expect("generates");
        assert_eq!(contents(&one), contents(&four));
        // The impls for custom element types go into the first package only.
        let with_impls: Vec<_> = one
            .iter()
            .filter(|f| f.content.contains("for ::ext::Blob"))
            .map(|f| f.package.as_str())
            .collect();
        assert_eq!(with_impls, ["a"]);
        assert_eq!(one_warnings.len(), files.len());
        assert_eq!(one_warnings, four_warnings);
    }
}

#[test]
fn the_first_error_wins_on_any_number_of_threads() {
    // A reserved message name in the last file of `a`, two types with one name
    // in `b.c`, and an output path that `b.d` shares with `a`.
    let reserved = |files: &mut [FileDescriptorProto]| {
        files[2].message_type[0].name = Some("__buffa".to_string());
    };
    let twice = |files: &mut [FileDescriptorProto]| {
        files[4].message_type[0].name = Some("M1".to_string());
    };
    let same_path = |files: &mut [FileDescriptorProto]| {
        files[6].name = Some("a.f1.proto".to_string());
    };
    let breaks: [Break; 3] = [reserved, twice, same_path];
    let [multi_file, per_package] = &configs();
    // One file for each package leaves no path to share.
    let cases = [(multi_file, 0), (multi_file, 1), (multi_file, 2)];
    let cases = cases
        .into_iter()
        .chain([(per_package, 0), (per_package, 1)]);
    for (config, first) in cases {
        let mut files = corpus();
        for (at, make) in breaks.iter().enumerate() {
            if at >= first {
                make(&mut files);
            }
        }
        let error = |workers| {
            generate_with(&files, config, workers)
                .expect_err("the corpus is broken")
                .to_string()
        };
        let expected = error(1);
        let part = ["__buffa", "M1", "a.f1"][first];
        assert!(expected.contains(part), "{expected}");
        assert_eq!(error(4), expected);
    }
}
