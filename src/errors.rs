//! Error types for the reconciler library.

use std::fmt;

/// Errors produced by ingestion and decoding.
#[derive(Debug)]
pub enum ReconcileError {
    /// The input could not be decoded as a settlement record.
    Decode(String),
    /// An I/O operation failed.
    Io(std::io::Error),
}

impl fmt::Display for ReconcileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(msg) => write!(f, "decode error: {msg}"),
            Self::Io(err) => write!(f, "io error: {err}"),
        }
    }
}

impl std::error::Error for ReconcileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Decode(_) => None,
        }
    }
}

impl From<std::io::Error> for ReconcileError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, ReconcileError>;

/// Write `text` and flush, treating a closed reader as a clean no-op.
///
/// Rust ignores SIGPIPE: writing to a pipe whose reader went away (`2>&1 |
/// head -1`) returns `BrokenPipe`, and `println!` / `eprintln!` turn that into
/// a panic with status `101` instead of the process's real verdict. Flushing
/// matters too — `stdout` is line-buffered and JSON output has no trailing
/// newline, so bytes can sit in the buffer until `flush`, whose failure would
/// otherwise report success with no output on disk. Shared by both streams and
/// by the web shell so there is one definition of a lost output pipe.
pub fn write_stream(writer: &mut impl std::io::Write, text: &str) -> std::io::Result<()> {
    match writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush())
    {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err),
    }
}

/// Write one diagnostic line to stderr, tolerating a closed pipe.
///
/// The terminator is appended here, as `eprintln!` used to: a raw write left
/// `error: ...` running into the shell prompt and glued it to whatever a
/// pipeline writing `2>&1` printed next. When stderr itself has failed there
/// is nowhere left to report the error, so the caller's exit status stands —
/// it must never become Rust's panic `101`. Used by the CLI and the local web
/// UI alike.
pub fn emit_stderr(text: &str) {
    let stderr = std::io::stderr();
    let mut handle = stderr.lock();
    let mut line = String::with_capacity(text.len() + 1);
    line.push_str(text);
    line.push('\n');
    let _ = write_stream(&mut handle, &line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_layer_that_failed() {
        // These strings are what a user sees when a ledger cannot be read, and
        // they are what distinguishes "your file is malformed" from "the OS
        // refused the read". Mutation testing found nothing asserted them.
        let decode = ReconcileError::Decode("expected value at line 1".into());
        assert_eq!(decode.to_string(), "decode error: expected value at line 1");

        let io = ReconcileError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"));
        assert_eq!(io.to_string(), "io error: gone");
    }

    #[test]
    fn only_io_errors_chain_to_a_source() {
        // Hand-rolled `source()` (no `thiserror`): an I/O error must expose its
        // cause so `anyhow` prints the whole chain; a decode error has no cause
        // and must not fake one.
        let io = ReconcileError::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        let source = std::error::Error::source(&io).expect("io errors chain");
        assert_eq!(source.to_string(), "denied");

        let decode = ReconcileError::Decode("bad".into());
        assert!(
            std::error::Error::source(&decode).is_none(),
            "decode errors have no underlying cause"
        );
    }
}
