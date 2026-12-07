//! Remote CAS: signed statements verified before a byte is fetched, trust by
//! sampled recompute, and the machine-path scan before publish.
//!
//! §2.2.5 "Remote CAS & sampled-recompute verification" of
//! `docs/ARCHITECTURE.md`:
//!
//! > "Signed statement verified **before** a byte is fetched; index served by
//! >  range (one ~64 KiB read per lookup in a 1M-key shard). **Trust by
//! >  sampled recompute:** a sampled share of remote hits is recomputed
//! >  locally and compared. Machine-path scan before publish
//! >  (`PutError::Machine`)."
//!
//! The seam is sans-IO, like the rest of this crate: a publisher hands over
//! two byte buffers — the signed [`Statement`] (the shard's index, served
//! once) and the [`ShardBuilder`]'s payload shard (served by range, one range
//! read per lookup) — and a client opens the statement before it may address
//! a single payload byte. The type system carries the plan's ordering:
//! [`VerifiedStatement`] is produced only by [`open_statement`], and every
//! fetch runs through it.
//!
//! Three checks guard a hit, in order: the record checksum
//! (`CRC32C(key|tag|payload)`, unkeyed — catches transport corruption), the
//! signature over the whole entry set (keyed — catches a lying intermediary),
//! and the sampled recompute (the payload must hash to its key — catches a
//! lying publisher whose own statement is valid). §3.7's planted-bug controls
//! live in [`drive_remote`]: skipping the recompute must let a lying
//! publisher serve wrong bytes, skipping the statement verification must
//! accept a forged statement at open.
//!
//! One honest boundary: the plan's statement is "signed"; this seam signs
//! with keyed BLAKE3, a symmetric MAC, because the crate carries no
//! public-key dependency. The ordering, the entry-set binding, and the
//! recompute trust model are the architecture; swapping the MAC for a
//! public-key signature changes the wire, not the seam.

use std::path::Path;

use bytemuck::pod_read_unaligned;

use crate::error::Error;
use crate::format::{IndexEntry, Key, Tag, align_up, pack_place, unpack_place};
use crate::segment::entry_crc;

/// Domain label prefixed to every statement signature.
const LABEL: &str = "smelt remote statement";

/// On-media magic for a statement.
const STATEMENT_MAGIC: &[u8; 4] = b"SMRS";

/// On-media magic for a payload shard.
const SHARD_MAGIC: &[u8; 4] = b"SMRD";

/// Wire version of both buffers.
const WIRE_VERSION: u32 = 1;

/// Fixed wire bytes before the first entry: magic, version, count.
const WIRE_PREFIX: usize = 12;

/// Bytes in one index entry on the wire.
const ENTRY_LEN: usize = 48;

/// Bytes in one signature.
const SIGNATURE_LEN: usize = 32;

/// A symmetric signing key: 32 bytes of keyed-BLAKE3 key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningKey([u8; 32]);

impl SigningKey {
    /// Wrap raw key material.
    #[must_use]
    pub const fn from_bytes(raw: [u8; 32]) -> Self {
        Self(raw)
    }

    /// Borrow the raw key material.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The keyed digest of a statement body: label, length, bytes.
fn keyed_digest(key: &SigningKey, body: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(key.as_bytes());
    hasher.update(LABEL.as_bytes());
    hasher.update(&[0]);
    hasher.update(&u64::try_from(body.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(body);
    *hasher.finalize().as_bytes()
}

/// Signature comparison in a single fold, so no byte exits early.
fn signatures_agree(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right.iter())
        .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

/// The paths a publish must not leak: the machine-local roots.
///
/// §2.2.5: "Machine-path scan before publish (`PutError::Machine`)." A record
/// whose bytes contain a denied root — a home directory, a build-machine
/// path — is refused at [`ShardBuilder::push`], before it can reach a peer.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MachineScan {
    denied: Vec<Vec<u8>>,
}

impl MachineScan {
    /// Deny one machine-local root, given as a path.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            denied: vec![root.as_os_str().as_encoded_bytes().to_vec()],
        }
    }

    /// Deny an explicit set of machine-local roots, given as raw bytes.
    #[must_use]
    pub fn with_denied(denied: Vec<Vec<u8>>) -> Self {
        Self { denied }
    }

    /// Refuse `bytes` when they contain any denied root.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Machine`] when a machine-local path leaks.
    pub fn scan(&self, bytes: &[u8]) -> Result<(), Error> {
        for root in &self.denied {
            if root.is_empty() || root.len() > bytes.len() {
                continue;
            }
            for window in bytes.windows(root.len()) {
                if window == root.as_slice() {
                    return Err(Error::Machine);
                }
            }
        }
        Ok(())
    }
}

/// A publisher's signed claim about one shard: the sorted index entries the
/// remote claims to serve, and the signature over all of them.
///
/// The statement is the "index served by range" of §2.2.5, handed over once
/// and verified before the client addresses any payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    entries: Vec<IndexEntry>,
    signature: [u8; 32],
}

impl Statement {
    /// Build a statement from `entries`. They are sorted by key; duplicate
    /// keys are a layout error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Layout`] when two entries share a key.
    pub fn build(mut entries: Vec<IndexEntry>) -> Result<Self, Error> {
        entries.sort_by_key(|entry| entry.key);
        for pair in entries.windows(2) {
            if pair[0].key == pair[1].key {
                return Err(Error::Layout);
            }
        }
        Ok(Self {
            entries,
            signature: [0_u8; 32],
        })
    }

    /// The claimed entries, in key order.
    #[must_use]
    pub fn entries(&self) -> &[IndexEntry] {
        &self.entries
    }

    /// Number of entries the statement claims.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the statement claims nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether `key` is claimed. The probe never touches a payload.
    #[must_use]
    pub fn contains(&self, key: &Key) -> bool {
        crate::index::lookup(&self.entries, key).is_some()
    }

    /// The canonical signed body: magic, version, count, entries.
    fn body(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(WIRE_PREFIX + self.entries.len() * ENTRY_LEN);
        out.extend_from_slice(STATEMENT_MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.entries.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for entry in &self.entries {
            out.extend_from_slice(bytemuck::bytes_of(entry));
        }
        out
    }

    /// Sign the statement. The signature binds the whole entry set: any byte
    /// of any entry flips it.
    pub fn sign(&mut self, key: &SigningKey) {
        self.signature = keyed_digest(key, &self.body());
    }

    /// Verify the statement against `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Signature`] when the signature does not match the
    /// body — the plan's "verified **before** a byte is fetched".
    pub fn verify(&self, key: &SigningKey) -> Result<(), Error> {
        let expected = keyed_digest(key, &self.body());
        if signatures_agree(&expected, &self.signature) {
            Ok(())
        } else {
            Err(Error::Signature)
        }
    }

    /// The wire form: body, then signature.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.body();
        out.extend_from_slice(&self.signature);
        out
    }

    /// Parse a statement off the wire. The frame is validated; the signature
    /// is not — [`open_statement`] verifies it before any fetch may run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the magic or version is wrong,
    /// [`Error::Overflow`] when the entry count does not fit the buffer, and
    /// [`Error::Truncated`] when the buffer does not frame the record.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let prefix = bytes.get(..WIRE_PREFIX).ok_or(Error::Truncated)?;
        if &prefix[..4] != STATEMENT_MAGIC {
            return Err(Error::BadMagic);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&prefix[4..8]);
        if u32::from_le_bytes(version) != WIRE_VERSION {
            return Err(Error::BadMagic);
        }
        let mut count = [0_u8; 4];
        count.copy_from_slice(&prefix[8..12]);
        let count = usize::try_from(u32::from_le_bytes(count)).map_err(|_| Error::Overflow)?;
        let entries_at = WIRE_PREFIX + count * ENTRY_LEN;
        let signature_at = bytes
            .len()
            .checked_sub(SIGNATURE_LEN)
            .ok_or(Error::Truncated)?;
        if signature_at != entries_at {
            return Err(Error::Truncated);
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let at = WIRE_PREFIX + i * ENTRY_LEN;
            entries.push(pod_read_unaligned::<IndexEntry>(
                bytes.get(at..at + ENTRY_LEN).ok_or(Error::Truncated)?,
            ));
        }
        let mut signature = [0_u8; 32];
        signature.copy_from_slice(bytes.get(signature_at..).ok_or(Error::Truncated)?);
        Ok(Self { entries, signature })
    }
}

/// Publish-side builder: stages records, scans every payload for
/// machine-local paths, and finishes into a signed statement plus its shard.
///
/// The shard is the payload area only — header, then 16-aligned payloads. The
/// index lives in the statement, so the remote serves one index (signed) and
/// one payload range per lookup.
#[derive(Debug)]
pub struct ShardBuilder {
    records: Vec<Staged>,
    scan: MachineScan,
}

/// One staged record: the wire bytes it stores, and whether those bytes are
/// the cold tier's compressed frame of the raw payload (§2.2.5 "Cold tier
/// zstd; edit-loop records raw").
#[derive(Debug)]
struct Staged {
    key: Key,
    tag: u16,
    wire: Vec<u8>,
    cold: bool,
}

impl ShardBuilder {
    /// A builder whose publishes are guarded by `scan`.
    #[must_use]
    pub fn new(scan: MachineScan) -> Self {
        Self {
            records: Vec::new(),
            scan,
        }
    }

    /// Stage `bytes` under `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongBytes`] when a content-addressed tag is given a
    /// key that is not the BLAKE3 of `bytes`, [`Error::Machine`] when the
    /// payload leaks a machine-local path, [`Error::Conflict`] when `key` is
    /// already staged, [`Error::Integrity`] when the tag is unknown, and
    /// [`Error::Overflow`] when the payload does not fit the wire fields.
    pub fn push(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        let Some((kind, _)) = Tag::unpack(tag) else {
            return Err(Error::Integrity);
        };
        if kind.content_addressed() && Key::of(bytes) != key {
            return Err(Error::WrongBytes);
        }
        self.scan.scan(bytes)?;
        if self.records.iter().any(|staged| staged.key == key) {
            return Err(Error::Conflict);
        }
        if u32::try_from(bytes.len()).is_err() {
            return Err(Error::Overflow);
        }
        self.records.push(Staged {
            key,
            tag,
            wire: bytes.to_vec(),
            cold: false,
        });
        Ok(())
    }

    /// Stage `bytes` under `key` in the cold tier: the raw payload is
    /// zstd-compressed, and the compressed frame — not the raw bytes — is
    /// what the shard stores and what the record checksum covers (§2.2.5
    /// "Cold tier zstd; edit-loop records raw"). The machine-path scan and
    /// the content check still see the raw bytes, and fetch decompresses
    /// before the sampled recompute, so compression never weakens the trust
    /// model.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongBytes`] when a content-addressed tag is given a
    /// key that is not the BLAKE3 of `bytes`, [`Error::Machine`] when the
    /// raw payload leaks a machine-local path, [`Error::Conflict`] when
    /// `key` is already staged, [`Error::Integrity`] when the tag is
    /// unknown, [`Error::Overflow`] when the compressed frame does not fit
    /// the wire fields, and the compression failure as [`Error::Io`].
    pub fn push_cold(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        let Some((kind, _)) = Tag::unpack(tag) else {
            return Err(Error::Integrity);
        };
        if kind.content_addressed() && Key::of(bytes) != key {
            return Err(Error::WrongBytes);
        }
        self.scan.scan(bytes)?;
        if self.records.iter().any(|staged| staged.key == key) {
            return Err(Error::Conflict);
        }
        let wire = crate::cold::cold_compress(bytes)?;
        if u32::try_from(wire.len()).is_err() {
            return Err(Error::Overflow);
        }
        self.records.push(Staged {
            key,
            tag,
            wire,
            cold: true,
        });
        Ok(())
    }

    /// Stage bytes without the content check — the planted-bug lever a lying
    /// publisher pulls: its statement is self-consistent, its payload is not
    /// the content its key names. A record already staged under the key is
    /// replaced. The durability oracle drives this to prove the sampled
    /// recompute is load-bearing.
    pub(crate) fn push_unverified(&mut self, key: Key, tag: u16, bytes: &[u8]) {
        self.records.retain(|staged| staged.key != key);
        self.records.push(Staged {
            key,
            tag,
            wire: bytes.to_vec(),
            cold: false,
        });
    }

    /// Publish: the payload shard, and the signed statement claiming it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when an offset or length does not fit the
    /// wire fields, and the statement build's errors otherwise.
    pub fn finish(self, key: &SigningKey) -> Result<(Statement, Vec<u8>), Error> {
        let mut records = self.records;
        records.sort_by_key(|staged| staged.key);
        let mut entries = Vec::with_capacity(records.len());
        let mut shard = shard_header(records.len())?;
        for staged in &records {
            let offset = u64::try_from(shard.len()).map_err(|_| Error::Overflow)?;
            let aligned = align_up(usize::try_from(offset).map_err(|_| Error::Overflow)?, 16)?;
            shard.resize(aligned, 0);
            shard.extend_from_slice(&staged.wire);
            let mut place = pack_place(
                u64::try_from(aligned).map_err(|_| Error::Overflow)?,
                staged.tag,
            )?;
            if staged.cold {
                place = crate::format::place_mark_cold(place);
            }
            entries.push(IndexEntry {
                key: *staged.key.as_bytes(),
                place,
                len: u32::try_from(staged.wire.len()).map_err(|_| Error::Overflow)?,
                crc: entry_crc(&staged.key, staged.tag, &staged.wire),
            });
        }
        let mut statement = Statement::build(entries)?;
        statement.sign(key);
        Ok((statement, shard))
    }
}

/// The shard's 16-byte header: magic, version, record count, reserved.
fn shard_header(count: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(SHARD_MAGIC);
    out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(count)
            .map_err(|_| Error::Overflow)?
            .to_le_bytes(),
    );
    out.extend_from_slice(&0_u32.to_le_bytes());
    Ok(out)
}

/// A hit served by the remote: the payload bytes, and whether this fetch
/// recomputed them against their key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The payload bytes from the one range read.
    pub bytes: Vec<u8>,
    /// Whether the sampled recompute ran for this hit.
    pub recomputed: bool,
}

/// Which share of remote hits is recomputed locally against its key.
///
/// §2.2.5: "Trust by sampled recompute: a sampled share of remote hits is
/// recomputed locally and compared." The sample is a pure function of the
/// key, so the same key always reaches the same decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recompute {
    /// Recompute every hit. The reference behaviour; what the plan's gate
    /// "remote hit verified by recompute" pins.
    Always,
    /// Recompute every `one_in`-th hit by key prefix: `key.prefix() %
    /// one_in == 0`. A `one_in` of zero or one samples every hit.
    Sampled {
        /// The sampling denominator.
        one_in: u32,
    },
    /// Recompute nothing — the planted-bug lever of §3.7: the client that
    /// skips the recompute lets a lying publisher serve wrong bytes.
    Never,
}

impl Recompute {
    /// Whether `key` is sampled under this policy.
    #[must_use]
    pub fn samples(self, key: &Key) -> bool {
        match self {
            Self::Always => true,
            Self::Sampled { one_in } => {
                one_in <= 1 || key.prefix().is_multiple_of(u64::from(one_in))
            }
            Self::Never => false,
        }
    }
}

/// A statement whose signature verified. The plan's ordering is structural:
/// there is no fetch that does not run through a verified statement.
#[derive(Clone, Debug)]
pub struct VerifiedStatement {
    statement: Statement,
}

impl std::ops::Deref for VerifiedStatement {
    type Target = Statement;

    fn deref(&self) -> &Self::Target {
        &self.statement
    }
}

/// Parse and verify a statement off the wire. This is the only door to
/// [`VerifiedStatement`]: §2.2.5, "Signed statement verified **before** a
/// byte is fetched".
///
/// # Errors
///
/// Returns the statement decode's errors, and [`Error::Signature`] when the
/// signature does not verify under `key`.
pub fn open_statement(wire: &[u8], key: &SigningKey) -> Result<VerifiedStatement, Error> {
    let statement = Statement::decode(wire)?;
    statement.verify(key)?;
    Ok(VerifiedStatement { statement })
}

/// The planted-bug lever: decode a statement without verifying it. The
/// durability oracle passes this to prove the verification-before-fetch
/// ordering is load-bearing.
pub(crate) fn open_statement_unverified(wire: &[u8]) -> Result<VerifiedStatement, Error> {
    Ok(VerifiedStatement {
        statement: Statement::decode(wire)?,
    })
}

impl VerifiedStatement {
    /// Fetch `key` from `shard`: one range read for the payload, checks in
    /// the plan's order — record checksum over the wire bytes, then (for a
    /// cold-tier record, marked by [`crate::COLD_BIT`] in the entry's place)
    /// the decompression, then the sampled recompute over the decompressed
    /// payload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the shard header is wrong,
    /// [`Error::Integrity`] when the shard's record count disagrees with the
    /// statement or the record checksum fails, [`Error::Truncated`] when the
    /// payload range is short, [`Error::Cold`] when a cold frame does not
    /// decompress, and [`Error::Recompute`] when a sampled hit's payload
    /// does not hash to its key.
    pub fn fetch(
        &self,
        shard: &[u8],
        key: &Key,
        recompute: &Recompute,
    ) -> Result<Option<Hit>, Error> {
        let header = shard.get(..16).ok_or(Error::Truncated)?;
        if &header[..4] != SHARD_MAGIC {
            return Err(Error::BadMagic);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&header[4..8]);
        if u32::from_le_bytes(version) != WIRE_VERSION {
            return Err(Error::BadMagic);
        }
        let mut count = [0_u8; 4];
        count.copy_from_slice(&header[8..12]);
        if usize::try_from(u32::from_le_bytes(count)).map_err(|_| Error::Overflow)? != self.len() {
            return Err(Error::Integrity);
        }
        let Some(index) = crate::index::lookup(&self.statement.entries, key) else {
            return Ok(None);
        };
        let entry = &self.statement.entries[index];
        let (offset, tag) = unpack_place(entry.place);
        let offset = usize::try_from(offset).map_err(|_| Error::Overflow)?;
        let len = usize::try_from(entry.len).map_err(|_| Error::Overflow)?;
        // The plan's range read: one bounded slice, never a shard scan.
        let payload = shard.get(offset..offset + len).ok_or(Error::Truncated)?;
        let record_key = Key::from_bytes(entry.key);
        if entry_crc(&record_key, tag, payload) != entry.crc {
            return Err(Error::Integrity);
        }
        // The cold tier's compressed frame is not what the key names: the
        // trust checks run over the decompressed payload (§2.2.5).
        let bytes = if crate::format::place_is_cold(entry.place) {
            crate::cold::cold_decompress(payload)?
        } else {
            payload.to_vec()
        };
        let content_addressed = Tag::unpack(tag).is_some_and(|(kind, _)| kind.content_addressed());
        let sampled = recompute.samples(key);
        if sampled && content_addressed && Key::of(&bytes) != record_key {
            return Err(Error::Recompute);
        }
        Ok(Some(Hit {
            bytes,
            recomputed: sampled && content_addressed,
        }))
    }
}

/// One step of the remote durability schedule.
#[derive(Debug, Clone)]
pub enum RemoteOp {
    /// Publish `bytes` under `key` through the guarded builder.
    Publish {
        /// Record key.
        key: Key,
        /// Payload bytes.
        bytes: Vec<u8>,
    },
    /// A lying publisher stages `bytes` that do not hash to `key`. Its
    /// statement is valid; only the recompute can catch it.
    PlantLyingRecord {
        /// Record key.
        key: Key,
        /// Payload bytes that do not hash to `key`.
        bytes: Vec<u8>,
    },
    /// Publish bytes that leak a machine-local path. The scan must refuse
    /// them; a successful publish is a violation.
    PublishMachinePath {
        /// Record key.
        key: Key,
        /// Payload bytes containing a machine-local path.
        bytes: Vec<u8>,
    },
    /// An interceptor rewrites entry `at` on the wire to serve another
    /// record's payload under its key, recomputing the unkeyed checksum. The
    /// signature must refuse the statement at open.
    ForgeEntry {
        /// Entry index to forge.
        at: usize,
    },
    /// Fetch `key` and compare what the client accepted against the honest
    /// reference.
    Fetch {
        /// Record key to fetch.
        key: Key,
    },
}

/// An invariant the remote oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteViolation {
    /// The client served bytes that disagree with the honest reference.
    WrongBytes,
    /// The client served a key the honest reference does not hold.
    ExtraKey,
    /// The client opened a statement whose signature does not verify.
    UnsignedFetch,
    /// A publish carrying a machine-local path went through.
    MachinePathPublished,
}

/// The oracle's findings.
#[derive(Debug, Clone, Default)]
pub struct RemoteReport {
    /// Every violation, in schedule order.
    pub violations: Vec<RemoteViolation>,
}

/// The machine root the oracle's publishes must not leak.
const ORACLE_MACHINE_ROOT: &[u8] = b"/machine/alice";

/// The tag every scheduled record carries.
const ORACLE_TAG: u16 = Tag::Blob.pack(false);

/// The oracle's signing key.
const ORACLE_SIGNING: &[u8; 32] = b"smelt remote oracle signing key1";

/// Run `ops` against a guarded builder, a lying-publisher lever, a forge
/// lever, and a client built with `verify` and `recompute`, returning every
/// violation.
///
/// The reference model holds exactly the honest publishes. A refused record
/// (machine scan, recompute, signature) is a correct refusal, never a
/// violation; only accepted wrong bytes — or an accepted unverified
/// statement — are.
#[must_use]
pub fn drive_remote(ops: &[RemoteOp], verify: bool, recompute: bool) -> RemoteReport {
    let policy = if recompute {
        Recompute::Always
    } else {
        Recompute::Never
    };
    let signing = SigningKey::from_bytes(*ORACLE_SIGNING);
    let mut builder = Some(ShardBuilder::new(MachineScan::with_denied(vec![
        ORACLE_MACHINE_ROOT.to_vec(),
    ])));
    let mut reference: std::collections::BTreeMap<Key, Vec<u8>> = std::collections::BTreeMap::new();
    let mut wire: Option<Vec<u8>> = None;
    let mut shard: Option<Vec<u8>> = None;
    let mut violations = Vec::new();

    for op in ops {
        match op {
            RemoteOp::Publish { key, bytes } => {
                if let Some(publishing) = builder.as_mut()
                    && publishing.push(*key, ORACLE_TAG, bytes).is_ok()
                {
                    reference.insert(*key, bytes.clone());
                }
            }
            RemoteOp::PublishMachinePath { key, bytes } => {
                if let Some(publishing) = builder.as_mut()
                    && publishing.push(*key, ORACLE_TAG, bytes).is_ok()
                {
                    violations.push(RemoteViolation::MachinePathPublished);
                    reference.insert(*key, bytes.clone());
                }
            }
            RemoteOp::PlantLyingRecord { key, bytes } => {
                if let Some(publishing) = builder.as_mut() {
                    publishing.push_unverified(*key, ORACLE_TAG, bytes);
                }
            }
            RemoteOp::ForgeEntry { at } => {
                if wire.is_none()
                    && let Some(publishing) = builder.take()
                    && let Ok((statement, built)) = publishing.finish(&signing)
                {
                    wire = Some(statement.encode());
                    shard = Some(built);
                }
                if let (Some(built_wire), Some(built_shard)) = (&wire, &shard) {
                    let mut forged = built_wire.clone();
                    forge_entry_on_wire(&mut forged, *at, built_shard);
                    wire = Some(forged);
                }
            }
            RemoteOp::Fetch { key } => {
                if wire.is_none()
                    && let Some(publishing) = builder.take()
                    && let Ok((statement, built)) = publishing.finish(&signing)
                {
                    wire = Some(statement.encode());
                    shard = Some(built);
                }
                let (Some(built_wire), Some(built_shard)) = (&wire, &shard) else {
                    continue;
                };
                let opened = if verify {
                    open_statement(built_wire, &signing)
                } else {
                    open_statement_unverified(built_wire)
                };
                let Ok(verified) = opened else {
                    continue; // correct refusal at open
                };
                if !verify
                    && let Ok(statement) = Statement::decode(built_wire)
                    && statement.verify(&signing).is_err()
                {
                    // The lever skipped the check; a statement that would not
                    // have verified counts as accepted unverified.
                    violations.push(RemoteViolation::UnsignedFetch);
                }
                match verified.fetch(built_shard, key, &policy) {
                    Ok(Some(hit)) => match reference.get(key) {
                        Some(honest) if &hit.bytes == honest => {}
                        Some(_) => violations.push(RemoteViolation::WrongBytes),
                        None => violations.push(RemoteViolation::ExtraKey),
                    },
                    Ok(None) if !reference.contains_key(key) => {}
                    Ok(None) => violations.push(RemoteViolation::WrongBytes),
                    Err(_) => {}
                }
            }
        }
    }

    RemoteReport { violations }
}

/// The honest schedule: two publishes, one machine-path publish the scan must
/// refuse, a lying record, and fetches of every outcome.
#[must_use]
pub fn remote_schedule() -> Vec<RemoteOp> {
    vec![
        RemoteOp::Publish {
            key: Key::of(b"alpha"),
            bytes: b"alpha".to_vec(),
        },
        RemoteOp::Publish {
            key: Key::of(b"beta"),
            bytes: b"beta".to_vec(),
        },
        RemoteOp::PublishMachinePath {
            key: Key::of(b"/machine/alice/build/out.o"),
            bytes: b"/machine/alice/build/out.o".to_vec(),
        },
        RemoteOp::PlantLyingRecord {
            key: Key::of(b"alpha"),
            bytes: b"alpha-LYING".to_vec(),
        },
        RemoteOp::Fetch {
            key: Key::of(b"alpha"),
        },
        RemoteOp::Fetch {
            key: Key::of(b"beta"),
        },
        RemoteOp::Fetch {
            key: Key::of(b"/machine/alice/build/out.o"),
        },
    ]
}

/// The forge schedule: the honest schedule plus an interceptor forging an
/// entry on the wire and one more fetch under the forged key.
#[must_use]
pub fn remote_forge_schedule() -> Vec<RemoteOp> {
    let mut ops = remote_schedule();
    ops.push(RemoteOp::ForgeEntry { at: 1 });
    ops.push(RemoteOp::Fetch {
        key: Key::of(b"beta"),
    });
    ops
}

/// The planted-bug control for the sampled recompute: with the recompute off,
/// the lying publisher's wrong bytes are served. A correct oracle catches at
/// least one [`RemoteViolation::WrongBytes`].
#[must_use]
pub fn planted_remote_recompute() -> RemoteReport {
    drive_remote(&remote_schedule(), true, false)
}

/// The planted-bug control for the verification-before-fetch ordering: with
/// the signature check skipped, the forged statement is accepted at open. A
/// correct oracle catches at least one [`RemoteViolation::UnsignedFetch`].
#[must_use]
pub fn planted_remote_signature() -> RemoteReport {
    drive_remote(&remote_forge_schedule(), false, true)
}

/// Rewrite entry `at` on the wire to serve the shard's first payload under
/// its own key, recomputing the unkeyed checksum — everything an interceptor
/// can do without the signing key.
fn forge_entry_on_wire(wire: &mut [u8], at: usize, shard: &[u8]) {
    let entry_at = WIRE_PREFIX + at * ENTRY_LEN;
    if wire.len() < entry_at + ENTRY_LEN {
        return;
    }
    // The first entry's tag and length name the payload the interceptor
    // re-points at: offset 16 in the shard, the first aligned payload.
    let first_at = WIRE_PREFIX;
    let first_place = wire
        .get(first_at + 32..first_at + 40)
        .map_or(0_u64, |bytes| {
            u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8]))
        });
    let (_, first_tag) = unpack_place(first_place);
    let first_len = wire
        .get(first_at + 40..first_at + 44)
        .map_or(0_u32, |bytes| {
            u32::from_le_bytes(bytes.try_into().unwrap_or([0; 4]))
        });
    let payload = shard
        .get(16..16 + usize::try_from(first_len).unwrap_or(0))
        .unwrap_or(&[]);
    let mut forged = [0_u8; ENTRY_LEN];
    forged.copy_from_slice(&wire[entry_at..entry_at + ENTRY_LEN]);
    let record_key = Key::from_bytes(forged[..32].try_into().unwrap_or([0_u8; 32]));
    let crc = entry_crc(&record_key, first_tag, payload);
    forged[32..40].copy_from_slice(
        &pack_place(16, first_tag)
            .unwrap_or(first_place)
            .to_le_bytes(),
    );
    forged[40..44].copy_from_slice(&first_len.to_le_bytes());
    forged[44..48].copy_from_slice(&crc.to_le_bytes());
    wire[entry_at..entry_at + ENTRY_LEN].copy_from_slice(&forged);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        MachineScan, Recompute, RemoteViolation, ShardBuilder, SigningKey, drive_remote,
        open_statement, planted_remote_recompute, planted_remote_signature, remote_forge_schedule,
        remote_schedule,
    };
    use crate::error::Error;
    use crate::format::{Key, Tag};

    fn key() -> SigningKey {
        SigningKey::from_bytes(*b"unit test signing key material 3")
    }

    #[test]
    fn the_scan_refuses_a_root_at_any_position() {
        let scan = MachineScan::new(Path::new("/home/alice"));
        for leak in [
            "/home/alice/secret".as_bytes(),
            b"debug: /home/alice/secret",
            b"prefix/home/alice",
        ] {
            assert_eq!(scan.scan(leak), Err(Error::Machine));
        }
        assert_eq!(scan.scan(b"/home/bob/ok"), Ok(()));
        assert_eq!(scan.scan(b""), Ok(()));
    }

    #[test]
    fn a_duplicate_key_is_a_conflict() {
        // Content-addressed tags refuse a mismatched payload before the
        // conflict check, so the duplicate is staged under a logical tag.
        let mut builder = ShardBuilder::new(MachineScan::default());
        let record_key = Key::domain("smelt remote dup", &[b"readlist"]);
        builder
            .push(record_key, Tag::Metadata.pack(false), b"once")
            .unwrap();
        assert_eq!(
            builder.push(record_key, Tag::Metadata.pack(false), b"twice"),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn a_content_addressed_push_checks_its_key() {
        let mut builder = ShardBuilder::new(MachineScan::default());
        assert_eq!(
            builder.push(Key::of(b"other"), Tag::Blob.pack(false), b"bytes"),
            Err(Error::WrongBytes)
        );
    }

    #[test]
    fn a_signed_statement_refuses_every_tampered_byte() {
        let mut builder = ShardBuilder::new(MachineScan::default());
        builder
            .push(Key::of(b"alpha"), Tag::Blob.pack(false), b"alpha")
            .unwrap();
        let (statement, _shard) = builder.finish(&key()).unwrap();
        let wire = statement.encode();
        // Byte 0 is the magic and byte 8 the entry count: the frame is
        // refused before the signature is even considered. Bytes inside the
        // signed body or the signature flip the signature itself.
        assert_eq!(
            open_statement(&flip(&wire, 0), &key()).unwrap_err(),
            Error::BadMagic
        );
        assert_eq!(
            open_statement(&flip(&wire, 8), &key()).unwrap_err(),
            Error::Truncated
        );
        for at in [super::WIRE_PREFIX + 4, wire.len() - 1] {
            assert_eq!(
                open_statement(&flip(&wire, at), &key()).unwrap_err(),
                Error::Signature,
                "byte {at}"
            );
        }
    }

    fn flip(wire: &[u8], at: usize) -> Vec<u8> {
        let mut flipped = wire.to_vec();
        flipped[at] ^= 0xFF;
        flipped
    }

    #[test]
    fn sampled_recompute_never_panics_on_zero() {
        let record_key = Key::of(b"any");
        assert!(Recompute::Sampled { one_in: 0 }.samples(&record_key));
        assert!(Recompute::Sampled { one_in: 1 }.samples(&record_key));
        assert!(!Recompute::Never.samples(&record_key));
    }

    #[test]
    fn the_oracle_catches_only_the_planted_bugs() {
        let honest = drive_remote(&remote_schedule(), true, true);
        assert_eq!(honest.violations, Vec::new());
        let forged_honest = drive_remote(&remote_forge_schedule(), true, true);
        assert_eq!(forged_honest.violations, Vec::new());
        assert!(
            planted_remote_recompute()
                .violations
                .contains(&RemoteViolation::WrongBytes)
        );
        assert!(
            planted_remote_signature()
                .violations
                .contains(&RemoteViolation::UnsignedFetch)
        );
    }
}
