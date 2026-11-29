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
