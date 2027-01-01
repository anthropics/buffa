use std::io::{self, Read, Write};

use buffa_types::{google::protobuf::TimestampView, Timestamp};

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ZeroWriter;

impl Write for ZeroWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Ok(0)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn from_reader_keeps_io_error_kind() {
    let error = buffa_yaml::from_reader::<_, Timestamp>(FailingReader).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::NotFound));
}

#[test]
fn to_writer_keeps_io_error_kind() {
    let error = buffa_yaml::to_writer(FailingWriter, &Timestamp::default()).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::PermissionDenied));
}

#[test]
fn to_writer_keeps_write_zero_error_kind() {
    let error = buffa_yaml::to_writer(ZeroWriter, &Timestamp::default()).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::WriteZero));
}

#[test]
fn to_writer_reports_a_short_write_through_a_line_writer() {
    let mut buf = [0; 4];
    let writer = io::LineWriter::new(&mut buf[..]);
    let error = buffa_yaml::to_writer(writer, &Timestamp::default()).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::WriteZero));
}

#[test]
fn to_writer_view_keeps_write_zero_error_kind() {
    use buffa::{Message as _, MessageView as _};

    let bytes = Timestamp::default().encode_to_vec();
    let view = TimestampView::decode_view(&bytes).unwrap();
    let error = buffa_yaml::to_writer_view(ZeroWriter, &view).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::WriteZero));
}

#[test]
fn parse_error_has_no_io_error_kind() {
    let error = buffa_yaml::from_str::<Timestamp>("[").unwrap_err();
    assert_eq!(error.io_error_kind(), None);
    assert!(std::error::Error::source(&error).is_none());
}

// A writer may implement write_all itself. An error returned from that
// operation reaches the caller rather than being retried by Write::write_all.
struct InterruptedWriteAll;

impl Write for InterruptedWriteAll {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        unreachable!("the serializer uses write_all")
    }

    fn write_all(&mut self, _buf: &[u8]) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Interrupted))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn to_writer_keeps_terminal_interrupted_error_kind() {
    let error = buffa_yaml::to_writer(InterruptedWriteAll, &Timestamp::default()).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::Interrupted));
}

#[test]
fn to_writer_view_keeps_terminal_interrupted_error_kind() {
    use buffa::{Message as _, MessageView as _};

    let bytes = Timestamp::default().encode_to_vec();
    let view = TimestampView::decode_view(&bytes).unwrap();
    let error = buffa_yaml::to_writer_view(InterruptedWriteAll, &view).unwrap_err();
    assert_eq!(error.io_error_kind(), Some(io::ErrorKind::Interrupted));
}

struct InterruptedOnce<W> {
    inner: W,
    interrupted: bool,
}

impl<W: Write> Write for InterruptedOnce<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[test]
fn to_writer_still_retries_transient_interruption() {
    let message = Timestamp::default();
    let mut writer = InterruptedOnce {
        inner: Vec::new(),
        interrupted: false,
    };
    buffa_yaml::to_writer(&mut writer, &message).unwrap();
    assert!(writer.interrupted);
    assert_eq!(
        writer.inner,
        buffa_yaml::to_string(&message).unwrap().into_bytes()
    );
}

struct InterruptedReader<R> {
    inner: R,
    interrupted: bool,
}

impl<R: Read> Read for InterruptedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.inner.read(buf)
    }
}

#[test]
fn recovered_read_interruption_does_not_label_parse_error() {
    let reader = InterruptedReader {
        inner: &b"["[..],
        interrupted: false,
    };
    let error = buffa_yaml::from_reader::<_, Timestamp>(reader).unwrap_err();
    assert_eq!(error.io_error_kind(), None);
}
