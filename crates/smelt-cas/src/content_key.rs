//! `content-key`: the compile identity key under which an ingot is stored.
//!
//! §2.4.2 "MIR normalization & content-hashing" of `docs/ARCHITECTURE.md`:
//!
//! > "compile_key = BLAKE3("smelt code 1", compile_id, tier, target,
//! > panic_strategy, producer_id)"
//!
//! [`compile_key`] is that formula. Each plan-named field becomes a
//! length-prefixed part of a domain-separated BLAKE3 (via [`Key::domain`]), so
//! boundaries cannot alias: a dev and a release build, or an arm64 and an
//! x86-64 build, of the same compile identity reopen under distinct keys, and
//! the `"smelt code 1"` label keeps a code key from ever colliding with a blob
//! or read-list key hashed from the same bytes.
//!
//! The [`CompileId`] input is the normalized-MIR compile identity the plan
//! describes ("normalized MIR body + callee interfaces + consts-by-value +
//! codegen settings"). Producing it from live MIR is the codegen backend's job
//! and needs the nightly `rustc_middle` seam; this module is the keying
//! primitive that backend feeds, fully implementable and testable on stable
//! Rust, the same way M1 shipped the `FastCDC` `cut` primitive before the
//! chunk-store wiring.

use crate::format::Key;

/// The domain label every compile key is hashed under, verbatim from §2.4.2.
pub const COMPILE_KEY_LABEL: &str = "smelt code 1";

/// Codegen optimization tier. §2.4.3: `-O0` (dev) and `-O2` (release).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Tier {
    /// Dev / `-O0`: MIR → Forge SSA, direct encoding, no full pass pipeline.
    Dev = 0,
    /// Release / `-O2`: full Forge pass pipeline (inline, mem2reg, CSE/GVN,
    /// LICM, BCE).
    Release = 1,
}

impl Tier {
    /// Numeric discriminant written into the key.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Dev),
            1 => Some(Self::Release),
            _ => None,
        }
    }

    /// The `-O` level the plan names for this tier.
    #[must_use]
    pub const fn opt_level(self) -> &'static str {
        match self {
            Self::Dev => "-O0",
            Self::Release => "-O2",
        }
    }
}

/// Panic strategy folded into the compile key. §2.4.2 names `panic_strategy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Panic {
    /// `panic=unwind`.
    Unwind = 0,
    /// `panic=abort`.
    Abort = 1,
}

impl Panic {
    /// Numeric discriminant written into the key.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Unwind),
            1 => Some(Self::Abort),
            _ => None,
        }
    }

    /// The `panic=` strategy the plan names.
    #[must_use]
    pub const fn strategy(self) -> &'static str {
        match self {
            Self::Unwind => "unwind",
            Self::Abort => "abort",
        }
    }
}

/// Compilation target. §1.1: "Apple Silicon (arm64) + Linux arm64/x86-64".
///
/// The triple is part of the key so a cross-compiled artifact never aliases its
/// sibling target — a foundation of cross-host byte-identity. The order is
/// the discriminant order, so a keyed table can sort `(target, path)` pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Target {
    /// `aarch64-apple-darwin`.
    AppleSilicon = 0,
    /// `aarch64-unknown-linux-gnu`.
    LinuxArm64 = 1,
    /// `x86_64-unknown-linux-gnu`.
    LinuxX86_64 = 2,
}

impl Target {
    /// Numeric discriminant written into the key.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::AppleSilicon),
            1 => Some(Self::LinuxArm64),
            2 => Some(Self::LinuxX86_64),
            _ => None,
        }
    }

    /// The Rust target triple, written into the key.
    #[must_use]
    pub const fn triple(self) -> &'static str {
        match self {
            Self::AppleSilicon => "aarch64-apple-darwin",
            Self::LinuxArm64 => "aarch64-unknown-linux-gnu",
            Self::LinuxX86_64 => "x86_64-unknown-linux-gnu",
        }
    }
}

/// The codegen producer identity folded into the key. §2.4.2 names
/// `producer_id`: it pins which backend emitted the ingot, so an ingot from one
/// producer is never served as another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Producer {
    id: u64,
}

impl Producer {
    /// Wrap `id`.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self { id }
    }

    /// The producer identifier.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.id
    }
}

/// The normalized-MIR compile identity: the bytes the codegen backend hashes a
/// code record under. §2.4.2: "normalized MIR body + callee interfaces +
/// consts-by-value + codegen settings."
///
/// This is an opaque 32-byte identity here; deriving it from live MIR is the
/// nightly `rustc_middle` work of the codegen backend. [`compile_key`] consumes
/// it as a length-prefixed part, so the keying primitive is complete and
/// testable now, before that backend exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompileId([u8; 32]);

impl CompileId {
    /// Wrap 32 raw identity bytes.
    #[must_use]
    pub const fn from_bytes(raw: [u8; 32]) -> Self {
        Self(raw)
    }

    /// The raw identity bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The plan's compile key: `BLAKE3("smelt code 1", compile_id, tier, target,
/// panic_strategy, producer_id)`.
///
/// Each field is a length-prefixed part of a domain-separated BLAKE3, so dev and
/// release, arm64 and x86-64, unwind and abort, and distinct producers of the
/// same compile identity never alias, and the label keeps the result out of the
/// blob and read-list key spaces.
#[must_use]
pub fn compile_key(
    compile_id: &CompileId,
    tier: Tier,
    target: Target,
    panic: Panic,
    producer: Producer,
) -> Key {
    let tier_byte = [tier.code()];
    let panic_byte = [panic.code()];
    let producer_bytes = producer.id().to_le_bytes();
    Key::domain(
        COMPILE_KEY_LABEL,
        &[
            compile_id.as_bytes(),
            &tier_byte,
            target.triple().as_bytes(),
            &panic_byte,
            &producer_bytes,
        ],
    )
}

/// The ingot record's store key (§5 W55): the compile key folded with the
/// ENTRY SYMBOL the emitted artifact carries.
///
/// The §2.4.2 compile identity is content-only ("no path, no name
/// spelling"), and two crates whose bodies normalize identically — the
/// generated corpus's repeated shapes, any duplicated constant body —
/// derive ONE compile key while their emitted ingots differ: each crate
/// mints its own entry symbol (§2.5.6's binding table keys the image by
/// it) and carries its own panic-edge Location rodata. One CAS record key
/// cannot hold two byte sets, so whichever crate's session committed last
/// served the OTHER crate's body to this crate's index — the retained
/// emit never re-derived its own bodies and the crate's ride lost its
/// cross-crate bindings (the corpus covered leg's warm-cycle clause, the
/// W52/W53 recorded red). Folding the symbol into the RECORD key gives
/// every crate's set its own address; the compile identity itself stays
/// content-only everywhere else (ICF, the identity record, the W52
/// image-layer re-bind still compare the compile key).
#[must_use]
pub fn ingot_record_key(compile_key: Key, symbol: u64) -> Key {
    Key::domain(
        "smelt ingot record 1",
        &[compile_key.as_bytes(), &symbol.to_le_bytes()],
    )
}

#[cfg(test)]
mod tests {
    use super::{CompileId, Panic, Producer, Target, Tier, compile_key};

    fn id(seed: u8) -> CompileId {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        CompileId::from_bytes(raw)
    }

    #[test]
    fn tier_and_target_round_trip_through_their_codes() {
        for tier in [Tier::Dev, Tier::Release] {
            assert_eq!(Tier::from_code(tier.code()), Some(tier));
        }
        for target in [
            Target::AppleSilicon,
            Target::LinuxArm64,
            Target::LinuxX86_64,
        ] {
            assert_eq!(Target::from_code(target.code()), Some(target));
        }
        assert!(Tier::from_code(9).is_none());
        assert!(Target::from_code(9).is_none());
        assert!(Panic::from_code(9).is_none());
    }

    #[test]
    fn identical_inputs_are_stable_across_calls() {
        let key_a = compile_key(
            &id(1),
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1),
        );
        let key_b = compile_key(
            &id(1),
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1),
        );
        assert_eq!(key_a, key_b);
    }
}
