//! Exercise the feature settings protoc puts on fields and synthetic map entries.
use buffa_build::Config;

#[test]
fn reflection_reports_the_field_mapped_to_bytes() {
    for (schema, field) in [
        (
            r#"edition = "2023"; message M { string raw = 1 [features.utf8_validation = NONE]; }"#,
            "M.raw",
        ),
        (
            r#"edition = "2023"; option features.utf8_validation = NONE;
            message M { message N { oneof choice { string raw = 1; } } }"#,
            "M.N.raw",
        ),
        (
            r#"syntax = "proto2"; message M { repeated string raw = 1; }"#,
            "M.raw",
        ),
        (
            // A singular reference to another KeysEntry must not be blamed for the map.
            r#"edition = "2023";
            message Other { message M { message KeysEntry {} } }
            message M {
                Other.M.KeysEntry extra = 1;
                map<string, bytes> keys = 2 [features.utf8_validation = NONE];
            }"#,
            "M.keys",
        ),
        (
            r#"syntax = "proto2"; message M { map<int32, string> vals = 1; }"#,
            "M.vals",
        ),
        (
            r#"syntax = "proto2"; package test; message M { extensions 100 to max; }
            extend M { optional string raw = 100; }"#,
            "test.raw",
        ),
        (
            r#"syntax = "proto2"; message M { extensions 100 to max; }
            message N { extend M { optional string raw = 100; } }"#,
            "N.raw",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("test.proto");
        std::fs::write(&input, schema).unwrap();
        let config = || {
            Config::new()
                .files(&[&input])
                .includes(&[dir.path()])
                .out_dir(dir.path())
                .strict_utf8_mapping(true)
        };

        config().compile().unwrap();
        let err = config()
            .generate_reflection(true)
            .compile()
            .expect_err(schema);
        let message = err.to_string();
        assert!(
            message.contains(&format!("'{field}'"))
                && message.contains("strict_utf8_mapping")
                && message.contains("reflection"),
            "{schema}: {message}"
        );
    }
}

#[test]
fn reflection_accepts_bytes_and_validated_strings() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("test.proto");
    std::fs::write(
        &input,
        r#"edition = "2023";
        option features.utf8_validation = NONE;
        message M {
            bytes raw = 1;
            string text = 2 [features.utf8_validation = VERIFY];
            map<int32, bytes> data = 3;
        }"#,
    )
    .unwrap();
    Config::new()
        .files(&[input])
        .includes(&[dir.path()])
        .out_dir(dir.path())
        .strict_utf8_mapping(true)
        .generate_reflection(true)
        .compile()
        .unwrap();
}
