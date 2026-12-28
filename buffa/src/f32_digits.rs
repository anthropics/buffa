//! A stack buffer for the shortest digits of an `f32`, for text and JSON output.

use core::fmt::Write;

/// The text of one finite `f32`, held on the stack.
pub(crate) struct F32Digits {
    buf: [u8; Self::CAPACITY],
    len: usize,
}

impl F32Digits {
    /// Buffer length in bytes. A finite `f32` prints with `Display` as at most 48 bytes (a
    /// sign and `0.` before 45 decimal places, for example the negative
    /// subnormal nearest zero), so 64 leaves a margin. A longer text fails
    /// the write, and the caller then uses the `f64` value.
    pub(crate) const CAPACITY: usize = 64;

    pub(crate) const fn new() -> Self {
        Self {
            buf: [0; Self::CAPACITY],
            len: 0,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(self.buf.get(..self.len)?).ok()
    }
}

impl Write for F32Digits {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        let dst = self.buf.get_mut(self.len..end).ok_or(core::fmt::Error)?;
        dst.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
