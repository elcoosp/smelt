//! Store errors. A value is returned only when its slot, segment, and record
//! checks agree. Anything torn or rotten is an error, never a silent byte.

use std::fmt;

/// Failure from the content-addressed store or a filesystem helper it owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The buffer ended before a header, index, or payload.
    Truncated,
    /// A magic or format field was not a version this crate writes.
    BadMagic,
    /// A checksum did not match the bytes it covers.
    BadCrc,
    /// An offset was not aligned to the format's granule.
    Align,
    /// A length or offset did not fit in the field that stores it.
    Overflow,
    /// A segment or record failed an internal consistency check.
    Integrity,
    /// Served bytes did not match the key or the reference model.
    WrongBytes,
    /// Every checksum-valid slot failed segment verification.
    Torn,
    /// A commit was attempted after [`crate::Store::seal`].
    Sealed,
    /// The mapping could not grow to hold the next segment.
    Full,
    /// A remote publish contained a machine-local path.
    Machine,
    /// A signed statement failed verification before its body was fetched.
    Signature,
    /// A remote statement's signed validity window (`expiry_unix`, D-06)
    /// had closed when the client opened it — refused before any byte was
    /// fetched.
    Expired,
    /// The statement body did not match the signed digest.
    Recompute,
    /// A cold-tier record failed to decompress, or its frame did not match
    /// the raw length it claims (§2.2.5 "Cold tier zstd").
    Cold,
    /// A filesystem call failed. The string is the source message.
    Io(String),
    /// A record claimed a layout this decoder does not accept.
    Layout,
    /// The caller asked for a key that is not committed.
    NotFound,
    /// Two restores or publishes disagreed on an immutable record.
    Conflict,
    /// A `Cargo.lock` or workspace manifest failed to parse, or the parsed
    /// pieces did not resolve into a unit graph (§2.1). The string names the
    /// package or field that could not be resolved.
    Ingest(String),
    /// The store verified clean, so repair refused without writing.
    Clean,
    /// A Forge SSA body failed verification (§2.4.3): a handle was assigned
    /// twice, an operand dangles or reads before its definition, or a block
    /// lost its terminator.
    Ssa,
    /// A Forge body's live values exceeded the allocatable registers
    /// (§2.4.3 regalloc; spilling is the nightly backend's allocator).
    Pressure,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => formatter.write_str("truncated CAS record"),
            Self::BadMagic => formatter.write_str("unrecognized CAS magic"),
            Self::BadCrc => formatter.write_str("CAS checksum mismatch"),
            Self::Align => formatter.write_str("CAS offset is not aligned"),
            Self::Overflow => formatter.write_str("CAS length overflowed its field"),
            Self::Integrity => formatter.write_str("CAS segment failed verification"),
            Self::WrongBytes => formatter.write_str("CAS served bytes that disagree with the key"),
            Self::Torn => formatter.write_str("torn CAS head; no committed generation verified"),
            Self::Sealed => formatter.write_str("CAS generation is sealed"),
            Self::Full => formatter.write_str("CAS mapping is full"),
            Self::Machine => formatter.write_str("remote publish contains a machine path"),
            Self::Signature => formatter.write_str("signed CAS statement failed verification"),
            Self::Expired => formatter.write_str("CAS statement is past its signed expiry"),
            Self::Recompute => {
                formatter.write_str("sampled recompute disagreed with the statement")
            }
            Self::Cold => formatter.write_str("cold-tier record failed to decompress"),
            Self::Io(message) => formatter.write_str(message),
            Self::Layout => formatter.write_str("CAS record layout is not valid"),
            Self::NotFound => formatter.write_str("CAS key is not committed"),
            Self::Conflict => formatter.write_str("CAS record conflict"),
            Self::Ingest(message) => write!(formatter, "cargo graph: {message}"),
            Self::Clean => formatter.write_str("store verified clean; repair refused"),
            Self::Ssa => formatter.write_str("forge body fails SSA verification"),
            Self::Pressure => formatter.write_str("forge body exceeds the allocatable registers"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value.to_string())
    }
}

impl Error {
    /// Whether the failure is store corruption: bytes that are torn,
    /// inconsistent, or disagree with their key — the §2.1 CLI contract's
    /// exit-3 class ("`3` store corruption detected (never serve wrong
    /// bytes, INV-05)"). The corruption variant set is the one
    /// `crates/smelt/src/gc.rs` classifies today; it lives here so every
    /// consumer classifies identically instead of re-listing variants.
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        matches!(
            self,
            Self::Truncated
                | Self::BadMagic
                | Self::BadCrc
                | Self::Integrity
                | Self::WrongBytes
                | Self::Torn
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    // §2.1's exit-3 class: torn or inconsistent bytes are corruption,
    // reported never served (INV-05).
    #[test]
    fn the_corruption_class_is_exactly_the_torn_and_inconsistent_set() {
        for error in [
            Error::Truncated,
            Error::BadMagic,
            Error::BadCrc,
            Error::Integrity,
            Error::WrongBytes,
            Error::Torn,
        ] {
            assert!(error.is_corruption(), "{error} must classify as corruption");
        }
    }

    #[test]
    fn refusals_that_served_no_corrupt_bytes_are_not_corruption() {
        for error in [
            Error::Align,
            Error::Overflow,
            Error::Sealed,
            Error::Full,
            Error::Machine,
            Error::Signature,
            Error::Expired,
            Error::Recompute,
            Error::Cold,
            Error::Layout,
            Error::NotFound,
            Error::Conflict,
            Error::Ssa,
            Error::Pressure,
            Error::Io("disk full".to_owned()),
            Error::Ingest("no [package]".to_owned()),
            Error::Clean,
        ] {
            assert!(!error.is_corruption(), "{error} must not be corruption");
        }
    }
}
