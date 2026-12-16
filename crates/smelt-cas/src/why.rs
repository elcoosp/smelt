//! `smelt why`: explain a rerun from recorded reads.
//!
//! §1.4 `smelt why [crate]`:
//! > "read the record's read-list + key; diff against the prior build's key
//! > group by group (source, deps, env, link, flags); print the group(s) that
//! > changed and the specific input digests. Answers 'why did this rerun' from
//! > recorded reads, never by guessing."
//!
//! A [`ReadList`] is the recorded set of input digests a build read, partitioned
//! into the five plan-named [`Group`]s. It is a CAS record under
//! [`Tag::ReadList`](crate::Tag::ReadList), keyed by a domain-separated hash of
//! its own encoding so the same reads always reopen under the same key.
//! [`explain`] diffs two read-lists group by group; [`Why::explain`] fetches
//! both from a [`Store`] by key, so the answer is read from the CAS and never
//! guessed.

use core::array::from_fn;
use core::cmp::Ordering;

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};

/// The label prefixed to every read-list key so its domain never aliases a
/// content-addressed blob.
const READLIST_LABEL: &str = "smelt readlist";

/// On-media magic for a read-list record.
const MAGIC: &[u8; 4] = b"SMRL";

/// One of the five plan-named input groups a read-list partitions its digests
/// into.
///
/// The order is the plan's: source, deps, env, link, flags
/// (`docs/ARCHITECTURE.md` §1.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Group {
    /// Source files read by the build.
    Source = 0,
    /// Dependency metadata and inputs.
    Deps = 1,
    /// Environment variables that changed behaviour.
    Env = 2,
    /// Link-time inputs (target, linker, native objects).
    Link = 3,
    /// Codegen and compiler flags.
    Flags = 4,
}

impl Group {
    /// Every group, in plan order.
    pub const ALL: [Self; 5] = [Self::Source, Self::Deps, Self::Env, Self::Link, Self::Flags];

    /// Numeric discriminant written into the encoding.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Source),
            1 => Some(Self::Deps),
            2 => Some(Self::Env),
            3 => Some(Self::Link),
            4 => Some(Self::Flags),
            _ => None,
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Source => 0,
            Self::Deps => 1,
            Self::Env => 2,
            Self::Link => 3,
            Self::Flags => 4,
        }
    }
}

/// The recorded set of input digests a build read, partitioned by [`Group`].
///
/// Each group is a strictly increasing sequence of [`Key`]s, so a diff is a
/// single merge. The encoding is deterministic, so two builds that read the
/// same inputs reopen under the same [`ReadList::key`].
#[derive(Clone, Debug, Default)]
pub struct ReadList {
    groups: [Vec<Key>; 5],
}

impl ReadList {
    /// An empty read-list with no recorded reads.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `key` was read under `group`. Duplicate keys within a group
    /// are folded, so a repeated read does not change the list.
    pub fn push(&mut self, group: Group, key: Key) {
        let bucket = &mut self.groups[group.index()];
        match bucket.binary_search(&key) {
            Ok(_) => {}
            Err(at) => bucket.insert(at, key),
        }
    }

    /// Record every key of `keys` under `group` in one sort — the bulk path
    /// for an index-of-keys record that keeps tens of thousands of digests,
    /// where a sorted [`push`](Self::push) per key would be quadratic.
    /// Duplicates are folded.
    pub fn push_all(&mut self, group: Group, keys: &[Key]) {
        let bucket = &mut self.groups[group.index()];
        bucket.extend_from_slice(keys);
        bucket.sort_unstable();
        bucket.dedup();
    }

    /// The digests recorded under `group`, in increasing key order.
    #[must_use]
    pub fn group(&self, group: Group) -> &[Key] {
        &self.groups[group.index()]
    }

    /// Total number of recorded digests across every group.
    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.iter().map(Vec::len).sum()
    }

    /// Whether no digest is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Deterministic encoding for CAS storage. Magic, version, then per group
    /// the code, the count, and the sorted keys.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let total_keys = self.len();
        let mut out = Vec::with_capacity(8 + 5 * 5 + total_keys * 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&1_u32.to_le_bytes());
        for group in Group::ALL {
            let keys = self.group(group);
            out.push(group.code());
            out.extend_from_slice(&u32::try_from(keys.len()).unwrap_or(u32::MAX).to_le_bytes());
            for key in keys {
                out.extend_from_slice(key.as_bytes());
            }
        }
        out
    }

    /// Inverse of [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the magic or version is wrong,
    /// [`Error::Truncated`] when the buffer ends mid-record, and
    /// [`Error::Integrity`] when a group code is unknown or its keys are not
    /// strictly increasing (a read-list is a sorted set, never a bag).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut at = 0;
        let magic = bytes.get(..4).ok_or(Error::Truncated)?;
        if magic != MAGIC {
            return Err(Error::BadMagic);
        }
        at += 4;
        let mut version = [0_u8; 4];
        version.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        if u32::from_le_bytes(version) != 1 {
            return Err(Error::BadMagic);
        }
        at += 4;

        let mut groups: [Vec<Key>; 5] = from_fn(|_| Vec::new());
        for _ in 0..Group::ALL.len() {
            let code = *bytes.get(at).ok_or(Error::Truncated)?;
            at += 1;
            let group = Group::from_code(code).ok_or(Error::Integrity)?;
            let mut count_buf = [0_u8; 4];
            count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
            let count =
                usize::try_from(u32::from_le_bytes(count_buf)).map_err(|_| Error::Overflow)?;
            at += 4;
            let body = bytes.get(at..at + count * 32).ok_or(Error::Truncated)?;
            at += count * 32;
            let bucket = &mut groups[group.index()];
            bucket.reserve(count);
            for i in 0..count {
                let mut raw = [0_u8; 32];
                raw.copy_from_slice(&body[i * 32..i * 32 + 32]);
                let key = Key::from_bytes(raw);
                if let Some(prior) = bucket.last()
                    && prior >= &key
                {
                    return Err(Error::Integrity);
                }
                bucket.push(key);
            }
        }
        Ok(Self { groups })
    }

    /// The CAS key for this read-list: a domain-separated hash of its encoding.
    /// Two builds that read the same inputs reopen under the same key.
    #[must_use]
    pub fn key(&self) -> Key {
        Key::domain(READLIST_LABEL, &[&self.encode()])
    }
}

/// How one group differs between two read-lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupDiff {
    /// The group's digests are identical.
    Unchanged,
    /// The group changed; `added` are digests only in the current build and
    /// `removed` only in the prior build, each in increasing key order.
    Changed {
        /// Digests read by the current build but not the prior one.
        added: Vec<Key>,
        /// Digests read by the prior build but not the current one.
        removed: Vec<Key>,
    },
}

impl GroupDiff {
    /// Whether the group did not change.
    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }
}

/// The groups that changed between two read-lists, with the specific digests.
#[derive(Clone, Debug)]
pub struct WhyReport {
    groups: [GroupDiff; 5],
}

impl WhyReport {
    /// The diff for `group`.
    #[must_use]
    pub fn group(&self, group: Group) -> &GroupDiff {
        &self.groups[group.index()]
    }

    /// Every group that changed, in plan order.
    #[must_use]
    pub fn changed(&self) -> Vec<Group> {
        Group::ALL
            .into_iter()
            .filter(|&g| !self.group(g).is_unchanged())
            .collect()
    }

    /// Whether no group changed (the rerun read exactly the same inputs).
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.groups.iter().all(GroupDiff::is_unchanged)
    }
}

/// Diff `prior` against `current` group by group, returning the groups that
/// changed and the specific digests added or removed.
///
/// This is the §1.4 "diff against the prior build's key group by group" core:
/// a sans-IO merge of two sorted key sets, with no guessing.
#[must_use]
pub fn explain(prior: &ReadList, current: &ReadList) -> WhyReport {
    let groups: [GroupDiff; 5] = from_fn(|index| {
        let group = Group::ALL[index];
        let (added, removed) = diff_sorted(prior.group(group), current.group(group));
        if added.is_empty() && removed.is_empty() {
            GroupDiff::Unchanged
        } else {
            GroupDiff::Changed { added, removed }
        }
    });
    WhyReport { groups }
}

/// One merge step: digests in `current` not in `prior` (`added`) and digests in
/// `prior` not in `current` (`removed`), each in increasing key order.
fn diff_sorted(prior: &[Key], current: &[Key]) -> (Vec<Key>, Vec<Key>) {
    let (mut i, mut j) = (0, 0);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    while i < prior.len() && j < current.len() {
        match prior[i].cmp(&current[j]) {
            Ordering::Less => {
                removed.push(prior[i]);
                i += 1;
            }
            Ordering::Greater => {
                added.push(current[j]);
                j += 1;
            }
            Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    while i < prior.len() {
        removed.push(prior[i]);
        i += 1;
    }
    while j < current.len() {
        added.push(current[j]);
        j += 1;
    }
    (added, removed)
}

/// Explain a rerun from two committed read-list records.
///
/// [`Why::explain`] fetches each read-list from the store by key and diffs it,
/// so the answer is read from recorded inputs, never guessed.
pub trait Why {
    /// Fetch the `prior` and `current` read-lists and diff them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when either read-list is absent,
    /// [`Error::Integrity`] when a fetched record is not a read-list or its
    /// encoding is malformed, and the store's own errors otherwise.
    fn explain(&self, prior: &Key, current: &Key) -> Result<WhyReport, Error>;
}

impl<S: Store + ?Sized> Why for S {
    fn explain(&self, prior: &Key, current: &Key) -> Result<WhyReport, Error> {
        let prior = read_list(self, prior)?;
        let current = read_list(self, current)?;
        Ok(explain(&prior, &current))
    }
}

/// Fetch and decode the read-list stored under `key`.
fn read_list<S: Store + ?Sized>(store: &S, key: &Key) -> Result<ReadList, Error> {
    let Some((tag, bytes)) = store.get(key)? else {
        return Err(Error::NotFound);
    };
    let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
    if kind != Tag::ReadList {
        return Err(Error::Integrity);
    }
    ReadList::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::{Group, ReadList, explain};

    fn k(byte: u8) -> crate::format::Key {
        let mut raw = [0_u8; 32];
        raw[0] = byte;
        crate::format::Key::from_bytes(raw)
    }

    #[test]
    fn push_keeps_each_group_sorted_and_deduped() {
        let mut list = ReadList::new();
        list.push(Group::Source, k(5));
        list.push(Group::Source, k(2));
        list.push(Group::Source, k(5)); // duplicate folded
        list.push(Group::Env, k(9));
        assert_eq!(list.group(Group::Source), [k(2), k(5)]);
        assert_eq!(list.group(Group::Env), [k(9)]);
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn push_all_builds_the_same_sorted_set_as_push() {
        // The bulk path must produce the identical (deterministic) record.
        let mut bulk = ReadList::new();
        bulk.push_all(Group::Source, &[k(9), k(1), k(9), k(1)]);
        let mut per_key = ReadList::new();
        for key in [k(9), k(1), k(9), k(1)] {
            per_key.push(Group::Source, key);
        }
        assert_eq!(bulk.group(Group::Source), per_key.group(Group::Source));
        assert_eq!(bulk.key(), per_key.key());
    }

    #[test]
    fn encode_round_trips() {
        let mut list = ReadList::new();
        list.push(Group::Source, k(1));
        list.push(Group::Source, k(2));
        list.push(Group::Flags, k(7));
        let bytes = list.encode();
        let reopened = ReadList::decode(&bytes).unwrap();
        assert_eq!(reopened.group(Group::Source), list.group(Group::Source));
        assert_eq!(reopened.group(Group::Flags), list.group(Group::Flags));
        assert_eq!(reopened.key(), list.key());
    }

    #[test]
    fn decode_rejects_unsorted_keys() {
        let mut list = ReadList::new();
        list.push(Group::Source, k(2));
        list.push(Group::Source, k(5));
        // Forge a record whose Source group is out of order by swapping the
        // first byte of each key. The body starts after magic(4)+version(4)+
        // code(1)+count(4) = 13 bytes; key 0 lives at 13, key 1 at 13+32.
        let mut bytes = list.encode();
        bytes.swap(13, 13 + 32);
        assert!(ReadList::decode(&bytes).is_err());
    }

    #[test]
    fn explain_marks_only_the_groups_that_changed() {
        let mut prior = ReadList::new();
        prior.push(Group::Source, k(1));
        prior.push(Group::Deps, k(3));
        let mut current = ReadList::new();
        current.push(Group::Source, k(1));
        current.push(Group::Deps, k(4));
        let report = explain(&prior, &current);
        assert_eq!(report.changed(), vec![Group::Deps]);
        assert!(report.group(Group::Source).is_unchanged());
    }
}
