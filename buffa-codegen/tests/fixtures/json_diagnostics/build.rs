fn main() {
    buffa_build::Config::new()
        .files(&["proto/compat.proto"])
        .includes(&["proto"])
        .generate_views(false)
        .generate_json(true)
        // Postcard reads structs as positional sequences. Since 0.10, the
        // default JSON visitor reads maps, so exercise the binary helpers on
        // the Serde derive path selected by a user-supplied attribute.
        .message_attribute(".compat.PostcardOptional", "#[serde(deny_unknown_fields)]")
        .message_attribute(
            ".compat.PostcardRepeatedBool",
            "#[serde(deny_unknown_fields)]",
        )
        .message_attribute(
            ".compat.PostcardRepeatedString",
            "#[serde(deny_unknown_fields)]",
        )
        .message_attribute(".compat.PostcardBoolMap", "#[serde(deny_unknown_fields)]")
        .message_attribute(".compat.PostcardStringMap", "#[serde(deny_unknown_fields)]")
        .string_type_custom_in(
            "crate::Text",
            &[".compat.CustomOptional", ".compat.CustomOneof"],
        )
        .repeated_type_custom_in(
            "crate::EnvelopeList<*>",
            &[
                ".compat.CustomCollections",
                ".compat.CustomCollectionsWithOneof",
            ],
        )
        .map_type_custom_in(
            "crate::EnvelopeMap",
            &[
                ".compat.CustomCollections",
                ".compat.CustomCollectionsWithOneof",
            ],
        )
        .compile()
        .unwrap();
}
