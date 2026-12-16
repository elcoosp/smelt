//! Index probe: at most three interpolation steps on the key prefix, then bisection.
//!
//! The prefix is the first eight key bytes as a big-endian integer, so the
//! estimate moves in the same direction as lexicographic order.

use crate::format::{IndexEntry, Key};

/// Locates `key` in a sorted index.
///
/// Returns `None` when the key is absent. The search never allocates and never
/// touches the filesystem.
#[must_use]
pub fn lookup(entries: &[IndexEntry], key: &Key) -> Option<usize> {
    let len = entries.len();
    if len == 0 {
        return None;
    }
    let first = Key::from_bytes(entries[0].key);
    let last = Key::from_bytes(entries[len - 1].key);
    if key < &first || key > &last {
        return None;
    }
    let target = key.prefix();
    let mut lo = 0_usize;
    let mut hi = len;
    let mut steps = 0_u32;
    while steps < 3 && hi.saturating_sub(lo) > 8 {
        let lo_key = Key::from_bytes(entries[lo].key).prefix();
        let hi_key = Key::from_bytes(entries[hi - 1].key).prefix();
        if hi_key <= lo_key {
            break;
        }
        let span = hi - lo - 1;
        let Some(distance) = target.checked_sub(lo_key) else {
            break;
        };
        let den = hi_key - lo_key;
        let offset = (u128::from(distance) * u128::from(u64::try_from(span).unwrap_or(u64::MAX)))
            / u128::from(den);
        let offset = usize::try_from(offset).unwrap_or(span);
        let mid = lo + offset.min(span);
        let mid_key = Key::from_bytes(entries[mid].key);
        match key.cmp(&mid_key) {
            std::cmp::Ordering::Equal => return Some(mid),
            std::cmp::Ordering::Less => hi = mid,
            std::cmp::Ordering::Greater => lo = mid + 1,
        }
        steps += 1;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_key = Key::from_bytes(entries[mid].key);
        match key.cmp(&mid_key) {
            std::cmp::Ordering::Equal => return Some(mid),
            std::cmp::Ordering::Less => hi = mid,
            std::cmp::Ordering::Greater => lo = mid + 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::lookup;
    use crate::format::{IndexEntry, Key};

    fn entry(byte: u8) -> IndexEntry {
        let mut key = [0_u8; 32];
        key[0] = byte;
        IndexEntry {
            key,
            place: 0,
            len: 0,
            crc: 0,
        }
    }

    #[test]
    fn finds_every_present_key_and_rejects_gaps() {
        let entries: Vec<IndexEntry> = (0_u8..50).map(entry).collect();
        for byte in 0_u8..50 {
            let mut raw = [0_u8; 32];
            raw[0] = byte;
            let key = Key::from_bytes(raw);
            assert_eq!(lookup(&entries, &key), Some(usize::from(byte)));
        }
        let mut missing = [0_u8; 32];
        missing[1] = 1;
        assert!(lookup(&entries, &Key::from_bytes(missing)).is_none());
    }

    #[test]
    fn empty_index_misses() {
        assert!(lookup(&[], &Key::of(b"x")).is_none());
    }
}
