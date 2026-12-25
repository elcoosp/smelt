//! Read-only integrity walk over a [`FileStore`](crate::FileStore) arena.
//!
//! [`verify_store`] reads the arena bytes and reports every problem it
//! finds instead of stopping at the first: both head slots (decode and
//! CRC), every walkable segment (structure, digest, and the head's claim),
//! every record's own CRC, and the content-address re-hash of each
//! content-addressed payload. Bytes past the last walkable segment are a
//! torn tail — a finding, never a panic. The file is never modified.

use std::mem::size_of;
use std::path::Path;

use crate::crc::crc32c;
use crate::engine::Engine;
use crate::error::Error;
use crate::format::{
    ARENA_OFF, IndexEntry, Key, SLOT_LEN, SLOT0_OFF, SLOT1_OFF, SegHeader, Slot, Tag, unpack_place,
};
use crate::segment;

/// The class of problem an integrity walk found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyKind {
    /// A head slot did not decode (magic or format).
    HeadDecode,
    /// A head slot's CRC32C did not hold over its first 60 bytes.
    HeadCrc,
    /// A decoded head slot's claim names no walked segment with that length,
    /// CRC, and digest prefix.
    HeadClaim,
    /// A walked segment's structure (header, footer, index) was invalid.
    SegmentStructure,
    /// A walked segment's footer digest did not match its bytes.
    SegmentDigest,
    /// A record's own CRC did not match its key, tag, and payload.
    RecordCrc,
    /// A content-addressed record's key did not equal the BLAKE3 of its payload.
    ContentAddress,
    /// Bytes past the last walkable segment — a partial append.
    TornTail,
}

/// One problem the integrity walk found, located by byte offset in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifyFinding {
    /// What kind of problem this is.
    pub kind: VerifyKind,
    /// Byte offset in the file where the problem was observed.
    pub offset: u64,
}

/// The result of a read-only integrity walk over a store file.
#[derive(Clone, Debug)]
pub struct VerifyReport {
    /// The newest head slot whose claimed segment verified, if any.
    pub head: Option<Slot>,
    /// The committed generation named by [`VerifyReport::head`], zero when
    /// no head slot verifies.
    pub generation: u64,
    /// Segments whose structure parsed during the walk.
    pub segments_walked: usize,
    /// Records whose CRC and content address were checked.
    pub records_checked: usize,
    /// Every problem the walk found, in file order.
    pub findings: Vec<VerifyFinding>,
}

impl VerifyReport {
    /// True when the walk found no problems.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

/// What [`repair_store`] did, and what damage remains.
#[derive(Clone, Debug)]
pub struct RepairReport {
    /// Bytes removed from a torn tail, zero when no tail was trimmed.
    pub trimmed_bytes: usize,
    /// Whether a head slot that failed its CRC or decoder was reset.
    pub head_reset: bool,
    /// Problems the verify walk still finds after the repair.
    pub findings: Vec<VerifyFinding>,
}

impl RepairReport {
    /// True when no damage remains after the repair.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Repair the torn tail and corrupt head slots of a damaged store file.
///
/// A torn tail is trimmed back to the last walkable segment boundary using
/// the engine's own walk and rollback. A head slot whose CRC or decoder
/// fails is reset to the other slot when that slot decodes, else to an
/// empty head. A record whose CRC or content address fails is left in the
/// file and reported in [`RepairReport::findings`] so the caller decides.
///
/// # Errors
///
/// Returns [`Error::Clean`] without writing when the store verifies clean,
/// and [`Error::Io`] when the file cannot be read or written.
pub fn repair_store(path: &Path) -> Result<RepairReport, Error> {
    let initial = verify_store(path)?;
    if initial.is_clean() {
        return Err(Error::Clean);
    }
    let original = std::fs::read(path)?;
    let mut bytes = original;
    let mut head_reset = false;
    for slot_off in [SLOT0_OFF, SLOT1_OFF] {
        let Some(raw) = bytes.get(slot_off..slot_off + SLOT_LEN) else {
            continue;
        };
        if raw.iter().all(|byte| *byte == 0) {
            continue;
        }
        if Slot::decode(raw, false).is_ok() {
            continue;
        }
        let other_off = if slot_off == SLOT0_OFF {
            SLOT1_OFF
        } else {
            SLOT0_OFF
        };
        let replacement = bytes
            .get(other_off..other_off + SLOT_LEN)
            .filter(|other| Slot::decode(other, false).is_ok())
            .map_or_else(|| vec![0_u8; SLOT_LEN], <[u8]>::to_vec);
        if let Some(slot) = bytes.get_mut(slot_off..slot_off + SLOT_LEN) {
            slot.copy_from_slice(&replacement);
        }
        head_reset = true;
    }
    let mut trimmed_bytes = 0_usize;
    if bytes.len() >= ARENA_OFF {
        let mut scratch = bytes.clone();
        if let Some(head) = scratch.get_mut(..ARENA_OFF) {
            head.fill(0);
        }
        let mut engine = Engine::from_bytes(scratch, true)?;
        if engine.trim_torn_tail()? {
            let mut trimmed = engine.into_arena();
            trimmed_bytes = bytes.len().saturating_sub(trimmed.len());
            if let (Some(dst), Some(src)) = (trimmed.get_mut(..ARENA_OFF), bytes.get(..ARENA_OFF)) {
                dst.copy_from_slice(src);
            }
            bytes = trimmed;
        }
    }
    if head_reset || trimmed_bytes > 0 {
        std::fs::write(path, &bytes)?;
    }
    let report = verify_store(path)?;
    Ok(RepairReport {
        trimmed_bytes,
        head_reset,
        findings: report.findings,
    })
}

/// One structurally parsed segment: where it lives, its claimed CRC, and
/// the digest prefix the head slot links to.
struct Walked {
    len: usize,
    crc: u32,
    digest_id: u64,
}

/// Walk `path` read-only and report every integrity problem it finds.
///
/// # Errors
///
/// Returns [`Error::Io`] when the file cannot be read.
pub fn verify_store(path: &Path) -> Result<VerifyReport, Error> {
    let bytes = std::fs::read(path)?;
    let mut findings = Vec::new();
    let mut records_checked = 0_usize;

    if bytes.len() < ARENA_OFF {
        findings.push(VerifyFinding {
            kind: VerifyKind::TornTail,
            offset: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        });
    }

    let decoded = decode_slots(&bytes, &mut findings);
    let (segments_walked, walked) = walk_segments(&bytes, &mut findings, &mut records_checked);

    let mut claim_matched = Vec::with_capacity(decoded.len());
    for (slot_off, slot) in &decoded {
        let matched = walked.iter().any(|segment| {
            u64::try_from(segment.len).is_ok_and(|len| len == slot.seg_len)
                && segment.crc == slot.seg_crc
                && segment.digest_id == slot.seg_id
        });
        if !matched {
            findings.push(VerifyFinding {
                kind: VerifyKind::HeadClaim,
                offset: u64::try_from(*slot_off).unwrap_or(u64::MAX),
            });
        }
        claim_matched.push((*slot, matched));
    }

    let head = claim_matched
        .iter()
        .filter(|(_, matched)| *matched)
        .map(|(slot, _)| *slot)
        .max_by_key(|slot| slot.generation);
    let generation = head.map_or(0, |slot| slot.generation);
    Ok(VerifyReport {
        head,
        generation,
        segments_walked,
        records_checked,
        findings,
    })
}

/// Decode both head slots, reporting any slot that is present but fails its
/// decoder or CRC check.
fn decode_slots(bytes: &[u8], findings: &mut Vec<VerifyFinding>) -> Vec<(usize, Slot)> {
    let mut decoded = Vec::new();
    for slot_off in [SLOT0_OFF, SLOT1_OFF] {
        let Some(raw) = bytes.get(slot_off..slot_off + SLOT_LEN) else {
            continue;
        };
        if raw.iter().all(|byte| *byte == 0) {
            continue;
        }
        match Slot::decode(raw, false) {
            Ok(slot) => decoded.push((slot_off, slot)),
            Err(Error::BadCrc) => findings.push(VerifyFinding {
                kind: VerifyKind::HeadCrc,
                offset: u64::try_from(slot_off).unwrap_or(u64::MAX),
            }),
            Err(_) => findings.push(VerifyFinding {
                kind: VerifyKind::HeadDecode,
                offset: u64::try_from(slot_off).unwrap_or(u64::MAX),
            }),
        }
    }
    decoded
}

/// Walk every structurally parseable segment from the arena start, checking
/// each one's digest and records. The first unparseable remainder is a torn
/// tail (truncated bytes) or a segment-structure finding (bad content).
fn walk_segments(
    bytes: &[u8],
    findings: &mut Vec<VerifyFinding>,
    records_checked: &mut usize,
) -> (usize, Vec<Walked>) {
    let mut walked = Vec::new();
    let mut segments_walked = 0_usize;
    let mut off = ARENA_OFF;
    while off < bytes.len() {
        let offset = u64::try_from(off).unwrap_or(u64::MAX);
        if bytes.len() - off < size_of::<SegHeader>() {
            findings.push(VerifyFinding {
                kind: VerifyKind::TornTail,
                offset,
            });
            break;
        }
        let parsed = match segment::parse_structure(bytes, off) {
            Ok(parsed) => parsed,
            Err(Error::Truncated) => {
                findings.push(VerifyFinding {
                    kind: VerifyKind::TornTail,
                    offset,
                });
                break;
            }
            Err(_) => {
                findings.push(VerifyFinding {
                    kind: VerifyKind::SegmentStructure,
                    offset,
                });
                break;
            }
        };
        segments_walked += 1;
        let Some(segment_bytes) = bytes.get(off..off + parsed.len) else {
            findings.push(VerifyFinding {
                kind: VerifyKind::TornTail,
                offset,
            });
            break;
        };
        let digest_id = check_segment(off, segment_bytes, parsed.index, findings, records_checked);
        let crc = crc32c(segment_bytes);
        walked.push(Walked {
            len: parsed.len,
            crc,
            digest_id,
        });
        off += parsed.len;
    }
    (segments_walked, walked)
}

/// Check one parsed segment's digest and every record it carries, pushing
/// findings and returning the digest prefix the head slot's `seg_id` names.
fn check_segment(
    off: usize,
    segment_bytes: &[u8],
    index: &[IndexEntry],
    findings: &mut Vec<VerifyFinding>,
    records_checked: &mut usize,
) -> u64 {
    let offset = u64::try_from(off).unwrap_or(u64::MAX);
    let header_bytes = segment_bytes.get(..size_of::<SegHeader>());
    let header: Option<SegHeader> =
        header_bytes.and_then(|raw| bytemuck::try_pod_read_unaligned::<SegHeader>(raw).ok());
    let Some(header) = header else {
        findings.push(VerifyFinding {
            kind: VerifyKind::SegmentStructure,
            offset,
        });
        return 0;
    };
    let count = usize::try_from(header.count).unwrap_or(usize::MAX);
    let digest_at = usize::try_from(header.index_off)
        .ok()
        .and_then(|index_off| {
            count
                .checked_mul(size_of::<IndexEntry>())
                .map(|bytes| (index_off, bytes))
        })
        .and_then(|(index_off, index_bytes)| index_off.checked_add(index_bytes))
        .and_then(|footer_off| footer_off.checked_add(16));
    let digest_id = match digest_at {
        Some(digest_at) if digest_at + 32 <= segment_bytes.len() => {
            let computed = blake3::hash(&segment_bytes[..digest_at]);
            let stored = segment_bytes.get(digest_at..digest_at + 32);
            let prefix = digest_id_from(&computed);
            if stored != Some(&computed.as_bytes()[..]) {
                findings.push(VerifyFinding {
                    kind: VerifyKind::SegmentDigest,
                    offset,
                });
            }
            prefix
        }
        _ => {
            findings.push(VerifyFinding {
                kind: VerifyKind::SegmentStructure,
                offset,
            });
            0
        }
    };

    for entry in index {
        *records_checked += 1;
        let (relative, tag) = unpack_place(entry.place);
        let start = usize::try_from(relative).ok();
        let len = usize::try_from(entry.len).ok();
        let payload = start.zip(len).and_then(|(start, len)| {
            start
                .checked_add(len)
                .and_then(|end| segment_bytes.get(start..end).map(|bytes| (start, bytes)))
        });
        let Some((start, payload)) = payload else {
            findings.push(VerifyFinding {
                kind: VerifyKind::SegmentStructure,
                offset,
            });
            continue;
        };
        let payload_offset = u64::try_from(off.saturating_add(start)).unwrap_or(u64::MAX);
        let key = Key::from_bytes(entry.key);
        if entry.crc != segment::entry_crc(&key, tag, payload) {
            findings.push(VerifyFinding {
                kind: VerifyKind::RecordCrc,
                offset: payload_offset,
            });
        }
        match Tag::unpack(tag) {
            Some((kind, _)) if kind.content_addressed() => {
                if Key::of(payload) != key {
                    findings.push(VerifyFinding {
                        kind: VerifyKind::ContentAddress,
                        offset: payload_offset,
                    });
                }
            }
            Some(_) => {}
            None => findings.push(VerifyFinding {
                kind: VerifyKind::SegmentStructure,
                offset,
            }),
        }
    }
    digest_id
}

/// First eight bytes of a digest packed the way the head slot stores `seg_id`.
fn digest_id_from(digest: &blake3::Hash) -> u64 {
    let mut prefix = [0_u8; 8];
    prefix.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_be_bytes(prefix)
}
