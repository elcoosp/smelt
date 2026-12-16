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
//! ed25519 signature over the whole entry set and the D-06 header fields
//! (asymmetric — catches a lying intermediary, and a client holding only the
//! public key can never forge), and the sampled recompute (the payload must
//! hash to its key — catches a lying publisher whose own statement is
//! valid). §3.7's planted-bug controls live in [`drive_remote`]: skipping
//! the recompute must let a lying publisher serve wrong bytes, skipping the
//! statement verification must accept a forged statement at open.
//!
//! The statement format is D-06 (§2.2.5, W28): `Statement =
//! ed25519_sig(server_key, BLAKE3(shard_digest ‖ index_range ‖ expiry_unix ‖
//! server_id)) ‖ payload`, signed with `ed25519-dalek` (the plan's new
//! workspace dependency; the baseline keyed-BLAKE3 MAC it replaces was a
//! same-host integrity check, not a remote signature). The server signs with
//! its private [`SigningKey`]; clients verify with the public
//! [`VerifyKey`]. The signature binds the whole entry set (the baseline
//! decision this seam canonized — any entry byte flips it) and the four
//! D-06 header fields: the shard's BLAKE3 [`Statement::shard_digest`] (the
//! whole-payload digest a client that buffers the shard checks with
//! [`VerifiedStatement::check_shard`]), the [`Statement::index_range`] the
//! entries address — `fetch` refuses any served range outside it — the
//! signed [`Statement::expiry_unix`] validity window (`open_statement_at`
//! refuses a statement past it with [`Error::Expired`], before any byte
//! fetch), and the publisher's [`Statement::server_id`]. Signing
//! deterministically (RFC 8032) keeps INV-03: the same entries and header
//! fields encode to the same wire bytes twice.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use bytemuck::pod_read_unaligned;
use ed25519_dalek::{Signer, Verifier};

use crate::error::Error;
use crate::format::{IndexEntry, Key, Tag, align_up, pack_place, unpack_place};
use crate::segment::entry_crc;

/// Domain label bound into every statement digest before the ed25519
/// signature (D-06: the signed message is a domain-separated BLAKE3).
const LABEL: &str = "smelt remote statement";

/// On-media magic for a statement.
const STATEMENT_MAGIC: &[u8; 4] = b"SMRS";

/// On-media magic for a payload shard.
const SHARD_MAGIC: &[u8; 4] = b"SMRD";

/// Wire version of both buffers. Version 2 is the D-06 statement: the
/// ed25519 signature and the `shard_digest`/`index_range`/`expiry`/
/// `server_id` header fields the baseline's version-1 keyed MAC did not
/// carry.
const WIRE_VERSION: u32 = 2;

/// Fixed wire bytes before the first entry: magic (4), version (4), count
/// (4), `shard_digest` (32), `index_base` (8), `index_len` (8),
/// `expiry_unix` (8), `server_id` (16).
const WIRE_PREFIX: usize = 84;

/// Bytes in one index entry on the wire.
const ENTRY_LEN: usize = 48;

/// Bytes in one signature: the ed25519 form (D-06).
const SIGNATURE_LEN: usize = 64;

/// The shard header length: magic (4) + version (4) + count (4) + reserved
/// (4) = 16 bytes. The server serves it once at connect; the client caches it
/// so each payload lookup is one range read over the wire (§2.2.5 "one ~64 KiB
/// read per lookup").
const HEADER_LEN: usize = 16;

/// Bytes in the publisher identity the statement carries.
const SERVER_ID_LEN: usize = 16;

/// The expiry that never expires: the D-06 `expiry_unix` field when the
/// publisher does not bound the statement's validity.
pub const EXPIRY_NONE: u64 = u64::MAX;

/// The publisher's private ed25519 key: 32 bytes of RFC 8032 seed material.
///
/// The server holds this; every client verifies statements with the
/// [`VerifyKey`] it derives. Signing is deterministic (RFC 8032), so the
/// same statement body signs to the same wire bytes twice (INV-03).
#[derive(Clone, Debug)]
pub struct SigningKey(ed25519_dalek::SigningKey);

impl SigningKey {
    /// Wrap raw 32-byte seed material.
    #[must_use]
    pub fn from_bytes(raw: [u8; 32]) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(&raw))
    }

    /// Borrow the seed material the key wraps.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }

    /// The public key every client verifies this publisher's statements
    /// with — the only key material a client ever needs.
    #[must_use]
    pub fn verifying_key(&self) -> VerifyKey {
        VerifyKey(Some(self.0.verifying_key()))
    }

    /// Sign `digest` (the D-06 signed message: a domain-separated BLAKE3 of
    /// the statement body) with the private key.
    fn sign_digest(&self, digest: &[u8; 32]) -> [u8; 64] {
        self.0.sign(digest).to_bytes()
    }
}

/// The publisher's public ed25519 key: the client-side half of D-06.
///
/// Verification needs nothing else — a client holding only a `VerifyKey`
/// can accept or refuse statements, never mint one. A 32-byte array that is
/// not a valid curve point wraps to a verify key that refuses every
/// statement (no decompression panic, no acceptance).
#[derive(Clone, Debug)]
pub struct VerifyKey(Option<ed25519_dalek::VerifyingKey>);

impl VerifyKey {
    /// Wrap a 32-byte ed25519 public key.
    #[must_use]
    pub fn from_bytes(raw: [u8; 32]) -> Self {
        Self(ed25519_dalek::VerifyingKey::from_bytes(&raw).ok())
    }

    /// Borrow the public key bytes; an unusable key reports zeros.
    #[must_use]
    pub fn as_bytes(&self) -> [u8; 32] {
        self.0
            .as_ref()
            .map_or([0; 32], ed25519_dalek::VerifyingKey::to_bytes)
    }

    /// Verify `signature` over `digest`, the D-06 signed message.
    fn verify_digest(&self, digest: &[u8; 32], signature: &[u8; 64]) -> Result<(), Error> {
        let key = self.0.as_ref().ok_or(Error::Signature)?;
        let sig = ed25519_dalek::Signature::from_bytes(signature);
        key.verify(digest, &sig).map_err(|_| Error::Signature)
    }
}

/// The publisher identity the statement carries: 16 bytes naming the
/// machine or service that signed the shard (D-06's `server_id`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerId([u8; SERVER_ID_LEN]);

impl ServerId {
    /// The identity for a publisher that does not carry one.
    pub const NONE: Self = Self([0; SERVER_ID_LEN]);

    /// Wrap 16 identity bytes.
    #[must_use]
    pub const fn from_bytes(raw: [u8; SERVER_ID_LEN]) -> Self {
        Self(raw)
    }

    /// Borrow the identity bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; SERVER_ID_LEN] {
        &self.0
    }
}

/// The D-06 signed message: a domain-separated BLAKE3 over the whole
/// statement body — entries, `shard_digest`, `index_range`, `expiry_unix`,
/// `server_id`. The plan's `BLAKE3(shard_digest ‖ index_range ‖ expiry_unix
/// ‖ server_id)` form, extended with the entry set this seam canonized so
/// any entry byte flips the signature too.
fn statement_digest(body: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(LABEL.as_bytes());
    hasher.update(&[0]);
    hasher.update(&u64::try_from(body.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(body);
    *hasher.finalize().as_bytes()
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
/// remote claims to serve, the D-06 header fields those entries address, and
/// the ed25519 signature over all of them.
///
/// The statement is the "index served by range" of §2.2.5, handed over once
/// and verified before the client addresses any payload. The signed body
/// binds the entry set and the D-06 fields — `shard_digest ‖ index_range ‖
/// expiry_unix ‖ server_id` — so any entry byte or re-stamped header field
/// flips the signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    entries: Vec<IndexEntry>,
    shard_digest: [u8; 32],
    index_base: u64,
    index_len: u64,
    expiry_unix: u64,
    server_id: ServerId,
    signature: [u8; 64],
}

impl Statement {
    /// Build a statement from `entries`. They are sorted by key; duplicate
    /// keys are a layout error. The D-06 header fields start unset — no
    /// shard digest, an empty index range, no expiry, no server id — and
    /// [`ShardBuilder::finish_for`] stamps them before signing; a
    /// hand-built statement signs exactly the fields it carries.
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
            shard_digest: [0; 32],
            index_base: 0,
            index_len: 0,
            expiry_unix: EXPIRY_NONE,
            server_id: ServerId::NONE,
            signature: [0; 64],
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

    /// The BLAKE3 digest of the shard the entries address (D-06's
    /// `shard_digest`). A client that buffers the whole shard pins it with
    /// [`VerifiedStatement::check_shard`].
    #[must_use]
    pub fn shard_digest(&self) -> [u8; 32] {
        self.shard_digest
    }

    /// The byte span of the shard the entries address (D-06's
    /// `index_range`): `(base, len)`. A served range outside it never
    /// reaches the client.
    #[must_use]
    pub fn index_range(&self) -> (u64, u64) {
        (self.index_base, self.index_len)
    }

    /// The signed validity window (D-06's `expiry_unix`): unix seconds, or
    /// [`EXPIRY_NONE`] when the publisher set no bound.
    #[must_use]
    pub fn expiry_unix(&self) -> u64 {
        self.expiry_unix
    }

    /// The publisher identity (D-06's `server_id`).
    #[must_use]
    pub fn server_id(&self) -> ServerId {
        self.server_id
    }

    /// The wire length of the signature: the ed25519 form (D-06).
    #[must_use]
    pub const fn signature_len(&self) -> usize {
        SIGNATURE_LEN
    }

    /// Stamp the D-06 header fields: the shard digest, the index range the
    /// entries address, the publisher identity, and the expiry. Must run
    /// before [`sign`](Statement::sign) — the signature binds them. A
    /// publisher assembling its statement directly (rather than through
    /// [`ShardBuilder::finish_for`]) stamps the fields it signed.
    pub fn stamp(
        &mut self,
        shard_digest: [u8; 32],
        index_base: u64,
        index_len: u64,
        server_id: ServerId,
        expiry_unix: u64,
    ) {
        self.shard_digest = shard_digest;
        self.index_base = index_base;
        self.index_len = index_len;
        self.server_id = server_id;
        self.expiry_unix = expiry_unix;
    }

    /// The canonical signed body: magic, version, count, the D-06 header
    /// fields, then the entries.
    fn body(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(WIRE_PREFIX + self.entries.len() * ENTRY_LEN);
        out.extend_from_slice(STATEMENT_MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.entries.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&self.shard_digest);
        out.extend_from_slice(&self.index_base.to_le_bytes());
        out.extend_from_slice(&self.index_len.to_le_bytes());
        out.extend_from_slice(&self.expiry_unix.to_le_bytes());
        out.extend_from_slice(self.server_id.as_bytes());
        for entry in &self.entries {
            out.extend_from_slice(bytemuck::bytes_of(entry));
        }
        out
    }

    /// Sign the statement with the server's private key. The signature
    /// binds the whole entry set and every D-06 header field: any byte of
    /// any of them flips it.
    pub fn sign(&mut self, key: &SigningKey) {
        let digest = statement_digest(&self.body());
        self.signature = key.sign_digest(&digest);
    }

    /// Verify the statement against the publisher's public key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Signature`] when the signature does not verify —
    /// the plan's "verified **before** a byte is fetched".
    pub fn verify(&self, key: &VerifyKey) -> Result<(), Error> {
        let digest = statement_digest(&self.body());
        key.verify_digest(&digest, &self.signature)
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
        let mut shard_digest = [0_u8; 32];
        shard_digest.copy_from_slice(&prefix[12..44]);
        let mut index_base = [0_u8; 8];
        index_base.copy_from_slice(&prefix[44..52]);
        let mut index_len = [0_u8; 8];
        index_len.copy_from_slice(&prefix[52..60]);
        let mut expiry_unix = [0_u8; 8];
        expiry_unix.copy_from_slice(&prefix[60..68]);
        let mut server_id = [0_u8; SERVER_ID_LEN];
        server_id.copy_from_slice(&prefix[68..68 + SERVER_ID_LEN]);
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let at = WIRE_PREFIX + i * ENTRY_LEN;
            entries.push(pod_read_unaligned::<IndexEntry>(
                bytes.get(at..at + ENTRY_LEN).ok_or(Error::Truncated)?,
            ));
        }
        let mut signature = [0_u8; 64];
        signature.copy_from_slice(bytes.get(signature_at..).ok_or(Error::Truncated)?);
        Ok(Self {
            entries,
            shard_digest,
            index_base: u64::from_le_bytes(index_base),
            index_len: u64::from_le_bytes(index_len),
            expiry_unix: u64::from_le_bytes(expiry_unix),
            server_id: ServerId(server_id),
            signature,
        })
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

    /// Publish: the payload shard, and the signed statement claiming it,
    /// with the D-06 header fields unset — no server id, no expiry.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when an offset or length does not fit the
    /// wire fields, and the statement build's errors otherwise.
    pub fn finish(self, key: &SigningKey) -> Result<(Statement, Vec<u8>), Error> {
        self.finish_for(key, ServerId::NONE, EXPIRY_NONE)
    }

    /// Publish with the D-06 header fields stamped: the publisher identity
    /// and the expiry (`unix` seconds, or [`EXPIRY_NONE`]). The statement's
    /// signature binds them, so a client at `now > expiry_unix` refuses the
    /// statement at open ([`open_statement_at`]) and any re-stamped field
    /// flips the signature.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when an offset or length does not fit the
    /// wire fields, and the statement build's errors otherwise.
    pub fn finish_for(
        self,
        key: &SigningKey,
        server_id: ServerId,
        expiry_unix: u64,
    ) -> Result<(Statement, Vec<u8>), Error> {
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
        statement.stamp(
            blake3::hash(&shard).into(),
            0,
            u64::try_from(shard.len()).map_err(|_| Error::Overflow)?,
            server_id,
            expiry_unix,
        );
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

/// The shard byte source: an in-memory slice or a network range reader.
///
/// §2.2.5: "index served by range (one ~64 KiB read per lookup in a 1M-key
/// shard)." A fetch asks the source for exactly the payload range it needs —
/// the 16-byte header once, then one range per lookup — never a shard scan.
/// The in-memory impl backs the sans-IO core and [`VerifiedStatement::fetch`];
/// the network impl ([`RemoteShard`]) is the REAL noun the §0 protocol assigns
/// the remote CAS, carrying the range reads over a `TcpStream`.
pub trait RangeRead {
    /// Read `len` bytes starting at `offset` from the shard.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the range lies outside the shard,
    /// [`Error::Overflow`] when the offset or length do not fit the host
    /// pointer width, and the transport's errors otherwise.
    fn read_range(&self, offset: u64, len: u32) -> Result<Vec<u8>, Error>;
}

impl RangeRead for [u8] {
    fn read_range(&self, offset: u64, len: u32) -> Result<Vec<u8>, Error> {
        let offset = usize::try_from(offset).map_err(|_| Error::Overflow)?;
        let len = usize::try_from(len).map_err(|_| Error::Overflow)?;
        self.get(offset..offset + len)
            .map(Vec::from)
            .ok_or(Error::Truncated)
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

/// Parse and verify a statement off the wire against the publisher's public
/// key. This is the only door to [`VerifiedStatement`] that ignores the
/// clock: §2.2.5, "Signed statement verified **before** a byte is fetched".
/// A caller that owns a freshness policy pins the signed expiry with
/// [`open_statement_at`].
///
/// # Errors
///
/// Returns the statement decode's errors, and [`Error::Signature`] when the
/// signature does not verify under `key`.
pub fn open_statement(wire: &[u8], key: &VerifyKey) -> Result<VerifiedStatement, Error> {
    let statement = Statement::decode(wire)?;
    statement.verify(key)?;
    Ok(VerifiedStatement { statement })
}

/// [`open_statement`], plus the D-06 expiry: a statement whose signed
/// `expiry_unix` is before `now_unix` is refused at open — before any byte
/// fetch — with [`Error::Expired`]. `now_unix == expiry_unix` still serves:
/// the window is "valid until".
///
/// # Errors
///
/// Returns [`open_statement`]'s errors, and [`Error::Expired`] when the
/// statement's signed validity window has closed at `now_unix`.
pub fn open_statement_at(
    wire: &[u8],
    key: &VerifyKey,
    now_unix: u64,
) -> Result<VerifiedStatement, Error> {
    let verified = open_statement(wire, key)?;
    if now_unix > verified.statement.expiry_unix() {
        return Err(Error::Expired);
    }
    Ok(verified)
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
    /// Pin the whole shard against the D-06 signed `shard_digest`: a client
    /// that buffers the shard checks the publisher's claim about every byte
    /// it will range-read. Range reads alone stay the plan's hot path; this
    /// is the whole-payload audit a client may run once per shard.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Integrity`] when the shard's BLAKE3 does not match
    /// the signed digest.
    pub fn check_shard(&self, shard: &[u8]) -> Result<(), Error> {
        if blake3::hash(shard).as_bytes() == &self.statement.shard_digest {
            Ok(())
        } else {
            Err(Error::Integrity)
        }
    }

    /// Fetch `key` from any shard byte source — an in-memory slice or a
    /// network range reader — with the plan's trust checks running over the
    /// served bytes. The header is read once (range `0..HEADER_LEN`), the key
    /// looked up in the signed index, the served range checked against the
    /// signed `index_range`, then one range read fetches the payload, the
    /// record checksum is verified, the cold tier is decompressed, and a
    /// sampled share is recomputed against the content key. This is the single
    /// trust-check implementation: [`fetch`](Self::fetch) and the network
    /// [`RemoteShard::fetch`] both run through it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the shard header is wrong,
    /// [`Error::Integrity`] when the shard's record count disagrees with the
    /// statement, the record checksum fails, or the served range escapes the
    /// signed index range, [`Error::Truncated`] when the payload range is
    /// short, [`Error::Cold`] when a cold frame does not decompress, and
    /// [`Error::Recompute`] when a sampled hit's payload does not hash to its
    /// key.
    pub fn fetch_over<R: RangeRead + ?Sized>(
        &self,
        reader: &R,
        key: &Key,
        recompute: &Recompute,
    ) -> Result<Option<Hit>, Error> {
        let header =
            reader.read_range(0, u32::try_from(HEADER_LEN).map_err(|_| Error::Overflow)?)?;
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
        let offset_u64 = offset;
        // The signed index range bounds every served range: the client
        // never reads past the span the publisher signed (D-06).
        let (base, span) = self.statement.index_range();
        let end = u128::from(offset_u64) + u128::from(entry.len);
        if offset_u64 < base || end > u128::from(base) + u128::from(span) {
            return Err(Error::Integrity);
        }
        // The plan's range read: one bounded read, never a shard scan.
        let payload = reader.read_range(offset_u64, entry.len)?;
        let record_key = Key::from_bytes(entry.key);
        if entry_crc(&record_key, tag, &payload) != entry.crc {
            return Err(Error::Integrity);
        }
        // The cold tier's compressed frame is not what the key names: the
        // trust checks run over the decompressed payload (§2.2.5).
        let bytes = if crate::format::place_is_cold(entry.place) {
            crate::cold::cold_decompress(&payload)?
        } else {
            payload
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

    /// Fetch `key` from an in-memory shard slice — a thin delegate over
    /// [`fetch_over`](Self::fetch_over) so the slice path and the network path
    /// share one trust-check implementation.
    ///
    /// # Errors
    ///
    /// See [`fetch_over`](Self::fetch_over).
    pub fn fetch(
        &self,
        shard: &[u8],
        key: &Key,
        recompute: &Recompute,
    ) -> Result<Option<Hit>, Error> {
        self.fetch_over::<[u8]>(shard, key, recompute)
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
    let verifying = signing.verifying_key();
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
                    open_statement(built_wire, &verifying)
                } else {
                    open_statement_unverified(built_wire)
                };
                let Ok(verified) = opened else {
                    continue; // correct refusal at open
                };
                if !verify
                    && let Ok(statement) = Statement::decode(built_wire)
                    && statement.verify(&verifying).is_err()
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

// ──────────────────────────────────────────────────────────────────────
// The REAL remote-CAS noun: a server binding a `TcpListener` and a client
// connecting over a `TcpStream`. The sans-IO trust core above is gate
// evidence; this is the external interface §0 requires the remote CAS to
// exercise — the signed statement served once and verified over the wire
// before any payload byte is addressed, then each lookup one range read over
// the socket (§2.2.5 "index served by range (one ~64 KiB read per lookup)").
// ──────────────────────────────────────────────────────────────────────

/// A range-read request on the wire: `[u64 LE offset][u32 LE len]` = 12 bytes.
const RANGE_REQUEST_LEN: usize = 12;

/// Range-read reply status: the served range was in bounds and its bytes
/// follow.
const RANGE_STATUS_OK: u8 = 0;

/// Range-read reply status: the requested range lay outside the shard; no
/// bytes follow.
const RANGE_STATUS_BAD: u8 = 1;

/// The client's read/write timeout: a stuck server must not hang a fetch.
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A bound remote-CAS server: a `TcpListener` serving one signed statement
/// (sent once, at connect) and the payload shard by range read.
///
/// The publisher hands the server the outputs of [`ShardBuilder::finish`]: the
/// signed [`Statement`] wire bytes and the payload `shard`. Each connection
/// receives the statement, verifies it against the publisher's public key
/// before it may address a payload, then drives its own range reads.
#[derive(Debug)]
pub struct RemoteServer {
    listener: TcpListener,
    statement: Vec<u8>,
    shard: Vec<u8>,
}

impl RemoteServer {
    /// Bind a server at `addr` that serves the signed `statement` and `shard`.
    /// Bind to port `0` to let the OS assign an ephemeral port; read it back
    /// with [`local_addr`](Self::local_addr).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the bind fails.
    pub fn bind(addr: &SocketAddr, statement: Vec<u8>, shard: Vec<u8>) -> Result<Self, Error> {
        Ok(Self {
            listener: TcpListener::bind(addr)?,
            statement,
            shard,
        })
    }

    /// The address the server bound.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the address cannot be read.
    pub fn local_addr(&self) -> Result<SocketAddr, Error> {
        Ok(self.listener.local_addr()?)
    }

    /// Accept one connection, send the signed statement and the 16-byte shard
    /// header (both verified by the client before it addresses a payload),
    /// then serve range-read requests until the client closes the connection.
    /// Returns when the client disconnects.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when accept or a framed write fails, and the
    /// range-serve errors otherwise.
    pub fn serve_one(&self) -> Result<(), Error> {
        let (mut stream, _) = self.listener.accept()?;
        // The statement, served once: [u32 LE len][bytes].
        write_frame(&mut stream, &self.statement)?;
        // The shard header, served once: the 16 bytes `fetch_over` re-reads
        // per lookup over an in-memory slice, here cached by the client.
        let header = self.shard.get(..HEADER_LEN).ok_or(Error::Truncated)?;
        write_frame(&mut stream, header)?;
        // Range-read loop: [u64 LE offset][u32 LE len] -> [u8 status][u32 LE n][bytes].
        let mut request = [0_u8; RANGE_REQUEST_LEN];
        loop {
            match stream.read_exact(&mut request) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            let mut off = [0_u8; 8];
            off.copy_from_slice(&request[..8]);
            let mut len = [0_u8; 4];
            len.copy_from_slice(&request[8..]);
            let offset = u64::from_le_bytes(off);
            let len = u32::from_le_bytes(len);
            serve_range(&mut stream, &self.shard, offset, len)?;
        }
    }
}

/// Write a length-framed chunk: `[u32 LE len][bytes]`.
fn write_frame(stream: &mut impl Write, bytes: &[u8]) -> Result<(), Error> {
    stream.write_all(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes())?;
    stream.write_all(bytes)?;
    Ok(())
}

/// Serve one range-read reply: `[u8 status][u32 LE n][n bytes]`, or a bad-range
/// status with no bytes when the range lies outside `shard`.
fn serve_range(stream: &mut impl Write, shard: &[u8], offset: u64, len: u32) -> Result<(), Error> {
    let start = usize::try_from(offset).map_err(|_| Error::Overflow)?;
    let end = start
        .checked_add(usize::try_from(len).map_err(|_| Error::Overflow)?)
        .ok_or(Error::Overflow)?;
    let Some(payload) = shard.get(start..end) else {
        stream.write_all(&[RANGE_STATUS_BAD])?;
        stream.write_all(&0_u32.to_le_bytes())?;
        return Ok(());
    };
    stream.write_all(&[RANGE_STATUS_OK])?;
    stream.write_all(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    )?;
    stream.write_all(payload)?;
    Ok(())
}

/// A remote-CAS client: a `TcpStream` whose statement was verified over the
/// wire at [`connect`](Self::connect), serving payload ranges one read per
/// lookup.
///
/// The client holds the [`VerifiedStatement`] it opened (the ed25519 signature
/// and the D-06 `expiry_unix` window checked before any byte was fetched) and
/// the cached 16-byte shard header, so each [`fetch`](Self::fetch) is a single
/// payload range read over the socket — the §2.2.5 "one ~64 KiB read per
/// lookup" property.
#[derive(Debug)]
pub struct RemoteShard {
    stream: TcpStream,
    statement: VerifiedStatement,
    header: Vec<u8>,
}

impl RemoteShard {
    /// Connect to a [`RemoteServer`] at `addr`, read the signed statement off
    /// the wire, and verify it against `key` — with the D-06 `expiry_unix`
    /// window checked at `now_unix` — BEFORE any payload byte is addressed.
    /// The shard header is read and validated next; only then may a fetch run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the connect or a framed read fails,
    /// [`Error::Signature`] when the statement does not verify under `key`,
    /// [`Error::Expired`] when the signed validity window has closed at
    /// `now_unix`, [`Error::BadMagic`] when the shard header is wrong, and
    /// [`Error::Integrity`] when the header's record count disagrees with the
    /// statement.
    pub fn connect(addr: &SocketAddr, key: &VerifyKey, now_unix: u64) -> Result<Self, Error> {
        let mut stream = TcpStream::connect(addr)?;
        // A stuck server must not hang a client: the reads time out.
        stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT))?;
        stream.set_write_timeout(Some(CLIENT_READ_TIMEOUT))?;
        let statement_wire = read_frame(&mut stream)?;
        // §2.2.5: "Signed statement verified before a byte is fetched." The
        // statement is verified here, before the header frame is read and
        // before any range read can run.
        let statement = open_statement_at(&statement_wire, key, now_unix)?;
        let header = read_frame(&mut stream)?;
        if header.len() != HEADER_LEN {
            return Err(Error::Truncated);
        }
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
        if usize::try_from(u32::from_le_bytes(count)).map_err(|_| Error::Overflow)?
            != statement.len()
        {
            return Err(Error::Integrity);
        }
        Ok(Self {
            stream,
            statement,
            header,
        })
    }

    /// The statement the client opened over the wire — verified before any
    /// payload byte was addressed.
    #[must_use]
    pub fn statement(&self) -> &VerifiedStatement {
        &self.statement
    }

    /// Fetch `key` over the wire: one range read for the payload, then the
    /// trust checks run over the served bytes (the signed range, the record
    /// checksum, the cold-tier decompression, the sampled recompute). A thin
    /// delegate over [`VerifiedStatement::fetch_over`].
    ///
    /// # Errors
    ///
    /// See [`VerifiedStatement::fetch_over`]; additionally [`Error::Io`] when
    /// the range-read request or reply fails on the wire, and
    /// [`Error::Truncated`] when the server reports the range out of bounds.
    pub fn fetch(&self, key: &Key, recompute: &Recompute) -> Result<Option<Hit>, Error> {
        self.statement.fetch_over(self, key, recompute)
    }
}

impl RangeRead for RemoteShard {
    fn read_range(&self, offset: u64, len: u32) -> Result<Vec<u8>, Error> {
        // The 16-byte shard header was read and verified at connect; serving
        // it from the cache keeps each payload lookup to one range read over
        // the socket (§2.2.5 "one ~64 KiB read per lookup").
        let len_us = usize::try_from(len).map_err(|_| Error::Overflow)?;
        if offset == 0 && len_us == HEADER_LEN {
            return Ok(self.header.clone());
        }
        let mut request = [0_u8; RANGE_REQUEST_LEN];
        request[..8].copy_from_slice(&offset.to_le_bytes());
        request[8..].copy_from_slice(&len.to_le_bytes());
        // The read and the write both run over shared references to the
        // stream: `TcpStream` implements `Read` and `Write` for `&TcpStream`,
        // so a `&self` reader can drive a request/reply protocol.
        let mut writer = &self.stream;
        writer.write_all(&request)?;
        let mut status = [0_u8; 1];
        let mut n_bytes = [0_u8; 4];
        let mut reader = &self.stream;
        reader.read_exact(&mut status)?;
        reader.read_exact(&mut n_bytes)?;
        let n = usize::try_from(u32::from_le_bytes(n_bytes)).map_err(|_| Error::Overflow)?;
        let mut payload = vec![0_u8; n];
        reader.read_exact(&mut payload)?;
        if status[0] == RANGE_STATUS_OK {
            Ok(payload)
        } else {
            Err(Error::Truncated)
        }
    }
}

/// Read a length-framed chunk: `[u32 LE len][bytes]`.
fn read_frame(stream: &mut impl Read) -> Result<Vec<u8>, Error> {
    let mut len_bytes = [0_u8; 4];
    stream.read_exact(&mut len_bytes)?;
    let len = usize::try_from(u32::from_le_bytes(len_bytes)).map_err(|_| Error::Overflow)?;
    let mut bytes = vec![0_u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        EXPIRY_NONE, MachineScan, Recompute, RemoteViolation, ServerId, ShardBuilder, SigningKey,
        Statement, VerifiedStatement, VerifyKey, drive_remote, open_statement,
        planted_remote_recompute, planted_remote_signature, remote_forge_schedule, remote_schedule,
        shard_header,
    };
    use crate::error::Error;
    use crate::format::{Key, Tag, pack_place};

    fn key() -> SigningKey {
        SigningKey::from_bytes(*b"unit test signing key material 3")
    }

    /// The client half of `key()`: the D-06 verify key the tests open with.
    fn verify() -> VerifyKey {
        key().verifying_key()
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
            open_statement(&flip(&wire, 0), &verify()).unwrap_err(),
            Error::BadMagic
        );
        assert_eq!(
            open_statement(&flip(&wire, 8), &verify()).unwrap_err(),
            Error::Truncated
        );
        for at in [super::WIRE_PREFIX + 4, wire.len() - 1] {
            assert_eq!(
                open_statement(&flip(&wire, at), &verify()).unwrap_err(),
                Error::Signature,
                "byte {at}"
            );
        }
    }

    #[test]
    fn fetch_refuses_a_range_outside_the_signed_index_span() {
        // D-06 signs the index range: a client never serves a payload range
        // the publisher's signed span does not cover, even when the entry
        // checksum is honest. The lever stamps a span that stops short of
        // the entry's range and signs it — the publisher's own mistake, not
        // an interceptor's rewrite (that path is the forge control's).
        let alpha = Key::of(b"alpha");
        let tag = Tag::Blob.pack(false);
        let entry = crate::format::IndexEntry {
            key: *alpha.as_bytes(),
            place: pack_place(16, tag).unwrap(),
            len: 5,
            crc: crate::segment::entry_crc(&alpha, tag, b"alpha"),
        };
        let mut statement = Statement::build(vec![entry]).unwrap();
        // The shard is header (16) + payload; the signed span claims only
        // the first 8 bytes of it.
        let shard_len: u64 = 16 + 5;
        statement.stamp(
            *b"digest-placeholder-does-not-bind",
            0,
            8,
            ServerId::NONE,
            EXPIRY_NONE,
        );
        statement.sign(&key());
        let verified = VerifiedStatement { statement };
        let mut shard = shard_header(1).unwrap();
        shard.extend_from_slice(b"alpha");

        assert_eq!(
            verified
                .fetch(&shard, &alpha, &Recompute::Never)
                .unwrap_err(),
            Error::Integrity
        );
        // The same span covering the range serves (the digest is not the
        // fetch-time check; `check_shard` is).
        let mut ok = Statement::build(vec![entry]).unwrap();
        ok.stamp(
            *b"digest-placeholder-does-not-bind",
            0,
            shard_len,
            ServerId::NONE,
            EXPIRY_NONE,
        );
        ok.sign(&key());
        let ok = VerifiedStatement { statement: ok };
        let hit = ok
            .fetch(&shard, &alpha, &Recompute::Never)
            .unwrap()
            .expect("the covered range serves");
        assert_eq!(hit.bytes, b"alpha");
    }

    #[test]
    fn check_shard_pins_the_whole_payload_against_the_signed_digest() {
        // D-06's shard_digest: a client that buffers the shard audits every
        // byte of it against the signed digest, once, without paying it per
        // range read.
        let mut builder = ShardBuilder::new(MachineScan::default());
        builder
            .push(Key::of(b"alpha"), Tag::Blob.pack(false), b"alpha")
            .unwrap();
        let (statement, shard) = builder.finish(&key()).unwrap();
        let verified = open_statement(&statement.encode(), &verify()).unwrap();
        assert_eq!(verified.check_shard(&shard), Ok(()));
        let mut corrupted = shard.clone();
        let at = corrupted.len() - 1;
        corrupted[at] ^= 0xFF;
        assert_eq!(verified.check_shard(&corrupted), Err(Error::Integrity));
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
