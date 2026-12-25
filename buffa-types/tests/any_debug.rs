//! `Debug` shows the type of an `Any` but not its payload.

use buffa::{Message, MessageView};
use buffa_types::google::protobuf::{Any, AnyView, StringValue};

#[test]
fn debug_hides_the_payload() {
    let any = Any::pack(&StringValue::from("secret"), "t/T");
    let wire = any.encode_to_vec();
    let view = AnyView::decode_view(&wire).unwrap();
    assert_eq!(
        format!("{any:?}"),
        r#"Any { type_url: "t/T", value: [REDACTED] }"#
    );
    assert_eq!(
        format!("{view:?}"),
        r#"AnyView { type_url: "t/T", value: [REDACTED] }"#
    );
}
