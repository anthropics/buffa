use crate::error::{CapturedIo, IoErrorCapture};
use crate::Error;
use buffa::Message;
use std::io;

/// Deserialize a protobuf message from a YAML string.
///
/// Parsing follows the protobuf JSON mapping: `camelCase` and `snake_case` field
/// names are both accepted (via `#[serde(alias)]` on generated types), quoted
/// and unquoted integers are handled, bytes are base64-decoded, and well-known
/// types use their canonical JSON decodings.
///
/// # Errors
///
/// Returns an [`Error`] if the YAML is malformed or a field value cannot be
/// converted to its target type. Use [`Error::location`] to retrieve the line
/// and column of the failure.
pub fn from_str<M>(s: &str) -> Result<M, Error>
where
    M: Message + serde::de::DeserializeOwned,
{
    buffa::__private::with_default_json_budget_if_unscoped(|| {
        serde_norway::from_str(s).map_err(Error::from_carrier)
    })
}

/// Deserialize a protobuf message from a UTF-8 YAML byte slice.
///
/// # Errors
///
/// Returns an [`Error`] if the bytes are not valid UTF-8 or the YAML cannot be
/// decoded into the target message type.
pub fn from_slice<M>(b: &[u8]) -> Result<M, Error>
where
    M: Message + serde::de::DeserializeOwned,
{
    buffa::__private::with_default_json_budget_if_unscoped(|| {
        serde_norway::from_slice(b).map_err(Error::from_carrier)
    })
}

/// Deserialize a protobuf message from a YAML byte stream.
///
/// # Errors
///
/// Returns an [`Error`] if the stream cannot be read, the YAML is malformed,
/// or a field value cannot be converted to its target type.
/// When the stream cannot be read, [`Error::io_error_kind`] returns the
/// failure's [`std::io::ErrorKind`].
pub fn from_reader<R, M>(r: R) -> Result<M, Error>
where
    R: io::Read,
    M: Message + serde::de::DeserializeOwned,
{
    let capture = IoErrorCapture::default();
    buffa::__private::with_default_json_budget_if_unscoped(|| {
        serde_norway::from_reader(CapturedIo::new(r, capture.clone()))
            .map_err(|inner| Error::from_carrier_with_io_error_kind(inner, capture.error_kind()))
    })
}
