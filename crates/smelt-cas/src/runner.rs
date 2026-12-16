//! `smelt test` execution: the fork-server executor and result records.
//!
//! §1.4 `smelt test`, steps 3–4 of `docs/ARCHITECTURE.md`:
//!
//! > "3. selected tests: build test image (same peregrine path as run),
//! >        execute via a fork-server (one process per test), parallel, with
//! >        timeouts + retries.
//! >  4. write test-result records keyed by (test base key, entered `CodeId`s,
//! >        outside-reads). Deterministic: same inputs → same stored verdict."
//!
//! Step 2's selection ([`select`](crate::select)) is already shipped; this
//! module is the executor core those selected keys feed. [`drive_exec`] is
//! the §3.7 deterministic simulator: every attempt the fork-server observes
//! is one [`Attempt`] in one process, a process serves exactly one attempt
//! (the fork-server's isolation contract), a hanging test retries in fresh
//! processes until its budget is spent, and every decided test leaves a
//! [`Record`] keyed by [`result_key`] — the (test base key, entered `CodeId`s,
//! outside-reads) tuple, stored under
//! [`Tag::TestResult`](crate::Tag::TestResult). The oracle flags a process
//! that served two attempts ([`ExecViolation::ProcessReuse`]), a verdict
//! that drifted for a key the store already answered
//! ([`ExecViolation::VerdictDrift`] — the "same inputs → same stored
//! verdict" clause), and a spec'd test left with no verdict at all
//! ([`ExecViolation::Unrecorded`]).
//!
//! Two planted controls prove the checks have teeth:
//! [`planted_process_reuse`] re-runs the schedule with a fork-server serving
//! two tests from one process; [`planted_verdict_drift`] re-runs it with a
//! prior generation's verdict contradicted by the same inputs.
//!
//! Design decisions where the plan names a mechanism but not a rule:
//!
//! * **A process serves exactly one attempt.** A hung process is dead, so a
//!   retry forks a fresh one; any process id seen twice is a reuse — the
//!   attempt is untrusted and never recorded, because the isolation the
//!   fork-server exists to provide cannot be asserted for it.
//! * **Retries apply to hangs.** A `Pass` decides the test, a `Fail` decides
//!   it immediately (a fail is deterministic for the same inputs — retrying
//!   cannot change it), and each `Hung` consumes one unit of the retry
//!   budget before the verdict becomes [`Verdict::Timeout`].
//! * **The record key folds the context, not the verdict.** `result_key`
//!   hashes (test, entered `CodeId`s, outside-reads); the verdict lives in the
//!   record body, so a flaky verdict under one key is a visible
//!   [`ExecViolation::VerdictDrift`], not a silent key change.

use std::collections::BTreeMap;

use crate::error::Error;
use crate::format::{Key, Tag};
use crate::testsel::CodeId;

/// On-media magic for a result record.
const MAGIC: &[u8; 4] = b"SMTR";

/// The domain label every result key is hashed under, so a result key can
/// never alias a blob, postings, or unit key hashed from the same fields.
pub const RESULT_KEY_LABEL: &str = "smelt test result 1";

/// The outcome one attempt observed, as the fork-server reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The test completed and passed.
    Pass,
    /// The test completed and failed.
    Fail,
    /// The test exceeded its timeout and was killed.
    Hung,
}

/// One execution attempt: a test, the fork-server process that served it,
/// and the outcome that process observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    /// The test's base key.
    pub test: Key,
    /// The fork-server process that served this attempt. Serves exactly one.
    pub process: u64,
    /// What that process observed.
    pub outcome: Outcome,
}

impl Attempt {
    /// An attempt with the given outcome.
    #[must_use]
    pub const fn of(test: Key, process: u64, outcome: Outcome) -> Self {
        Self {
            test,
            process,
            outcome,
        }
    }

    /// A hung attempt — the timeout fired and the process was killed.
    #[must_use]
    pub const fn hung(test: Key, process: u64) -> Self {
        Self::of(test, process, Outcome::Hung)
    }
}

/// The execution context one selected test carries: its base key, the code
/// identities its body entered, and the outside reads it performed — the
/// step-4 key tuple.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSpec {
    /// The test's base key (from [`select`](crate::select)).
    pub test: Key,
    /// The [`CodeId`]s the test body entered.
    pub entered: Vec<CodeId>,
    /// The outside reads the test performed.
    pub outside: Vec<Key>,
}

/// The final stored verdict for a test. §1.4 step 4: "same inputs → same
/// stored verdict."
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Verdict {
    /// The test passed.
    Pass = 0,
    /// The test failed.
    Fail = 1,
    /// Every attempt hung and the retry budget is spent.
    Timeout = 2,
}

impl Verdict {
    /// Numeric discriminant written into the record.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Pass),
            1 => Some(Self::Fail),
            2 => Some(Self::Timeout),
            _ => None,
        }
    }
}

/// The step-4 record: the result key, the test it answers, the verdict, and
/// how many attempts decided it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// The [`result_key`] this record answers.
    pub key: Key,
    /// The test's base key.
    pub test: Key,
    /// The stored verdict.
    pub verdict: Verdict,
    /// Trusted attempts that led to the verdict.
    pub attempts: u32,
}

/// The key a step-4 record is stored under: a domain-separated hash of the
/// (test base key, entered `CodeId`s, outside-reads) tuple. Both sets are
/// hashed sorted, so the same inputs always produce the same key regardless
/// of observation order.
#[must_use]
pub fn result_key(test: Key, entered: &[CodeId], outside: &[Key]) -> Key {
    let mut entered_sorted: Vec<&[u8; 32]> = entered.iter().map(CodeId::as_bytes).collect();
    entered_sorted.sort_unstable();
    let entered_bytes: Vec<u8> = entered_sorted
        .iter()
        .flat_map(|identity| identity.as_slice())
        .copied()
        .collect();
    let mut outside_sorted: Vec<&[u8; 32]> = outside.iter().map(Key::as_bytes).collect();
    outside_sorted.sort_unstable();
    let outside_bytes: Vec<u8> = outside_sorted
        .iter()
        .flat_map(|key| key.as_slice())
        .copied()
        .collect();
    Key::domain(
        RESULT_KEY_LABEL,
        &[
            test.as_bytes().as_slice(),
            entered_bytes.as_slice(),
            outside_bytes.as_slice(),
        ],
    )
}

/// An invariant the executor oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecViolation {
    /// One fork-server process served more than one attempt: the isolation
    /// the fork-server exists to provide cannot be asserted for either
    /// attempt after the first.
    ProcessReuse,
    /// A result key already answered by a prior generation was re-answered
    /// with a different verdict — the "same inputs → same stored verdict"
    /// clause of §1.4 step 4.
    VerdictDrift,
    /// A spec'd test ended with no trusted attempt, so no verdict exists to
    /// record.
    Unrecorded,
}

/// The oracle's findings for one driven execution, with every record it
/// wrote, in spec order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecReport {
    /// Every violation, in detection order.
    pub violations: Vec<ExecViolation>,
    /// The step-4 records: one per spec'd test that reached a verdict.
    pub records: Vec<Record>,
}

/// Drive the §1.4 test-execution core over `specs` and the attempts the
/// fork-server observed, with `budget` retries per test. `prior` carries the
/// records earlier generations stored for the same keys, so a drifted
/// verdict is caught at drive time.
///
/// A `Pass` or `Fail` decides its test immediately; each `Hung` consumes one
/// budget unit before the verdict becomes [`Verdict::Timeout`]. An attempt
/// whose process already served another attempt is untrusted and never
/// recorded ([`ExecViolation::ProcessReuse`]); a spec'd test left with no
/// trusted attempt is [`ExecViolation::Unrecorded`]; a record contradicting
/// a prior record under the same key is [`ExecViolation::VerdictDrift`].
/// Attempts for un-spec'd tests and attempts after a test's verdict is
/// decided are ignored.
#[must_use]
pub fn drive_exec(
    specs: &[TestSpec],
    attempts: &[Attempt],
    budget: u32,
    prior: &[Record],
) -> ExecReport {
    let mut violations: Vec<ExecViolation> = Vec::new();
    let mut records: Vec<Record> = Vec::new();

    // A process serves exactly one attempt: the first binds it, any later
    // attempt in it is untrusted — the fork-server's isolation cannot be
    // asserted for a process that already ran.
    let mut bound: BTreeMap<u64, Key> = BTreeMap::new();
    let mut trusted: BTreeMap<Key, Vec<Outcome>> = BTreeMap::new();
    for attempt in attempts {
        if bound.contains_key(&attempt.process) {
            violations.push(ExecViolation::ProcessReuse);
            continue;
        }
        bound.insert(attempt.process, attempt.test);
        trusted
            .entry(attempt.test)
            .or_default()
            .push(attempt.outcome);
    }

    for spec in specs {
        let outcomes = trusted.get(&spec.test);
        let Some(outcomes) = outcomes else {
            violations.push(ExecViolation::Unrecorded);
            continue;
        };
        let mut hung: u32 = 0;
        let mut decided: Option<(Verdict, u32)> = None;
        for outcome in outcomes {
            match outcome {
                Outcome::Pass => {
                    decided = Some((Verdict::Pass, hung + 1));
                    break;
                }
                Outcome::Fail => {
                    decided = Some((Verdict::Fail, hung + 1));
                    break;
                }
                Outcome::Hung => {
                    hung += 1;
                    if hung >= budget {
                        decided = Some((Verdict::Timeout, hung));
                        break;
                    }
                }
            }
        }
        let Some((verdict, used)) = decided else {
            violations.push(ExecViolation::Unrecorded);
            continue;
        };
        let record = Record {
            key: result_key(spec.test, &spec.entered, &spec.outside),
            test: spec.test,
            verdict,
            attempts: used,
        };
        if prior
            .iter()
            .any(|old| old.key == record.key && old.verdict != record.verdict)
        {
            violations.push(ExecViolation::VerdictDrift);
        }
        records.push(record);
    }
    ExecReport {
        violations,
        records,
    }
}

/// The honest §1.4 step-3 schedule: three selected tests, each attempt in its
/// own fork-server process. `alpha` passes first try; `beta` hangs twice and
/// passes within its budget of three; `gamma` hangs three times against its
/// budget of three and records a timeout. Zero violations, three records.
#[must_use]
pub fn exec_schedule() -> ExecReport {
    let specs = vec![
        TestSpec {
            test: Key::domain("smelt test fixture", &[b"alpha".as_slice()]),
            entered: vec![CodeId::from_bytes([1; 32])],
            outside: vec![Key::domain("smelt test fixture", &[b"input-a".as_slice()])],
        },
        TestSpec {
            test: Key::domain("smelt test fixture", &[b"beta".as_slice()]),
            entered: vec![CodeId::from_bytes([1; 32]), CodeId::from_bytes([2; 32])],
            outside: Vec::new(),
        },
        TestSpec {
            test: Key::domain("smelt test fixture", &[b"gamma".as_slice()]),
            entered: vec![CodeId::from_bytes([3; 32])],
            outside: vec![Key::domain("smelt test fixture", &[b"input-b".as_slice()])],
        },
    ];
    let attempts = vec![
        Attempt::of(specs[0].test, 1, Outcome::Pass),
        Attempt::hung(specs[1].test, 2),
        Attempt::hung(specs[1].test, 3),
        Attempt::of(specs[1].test, 4, Outcome::Pass),
        Attempt::hung(specs[2].test, 5),
        Attempt::hung(specs[2].test, 6),
        Attempt::hung(specs[2].test, 7),
    ];
    drive_exec(&specs, &attempts, 3, &[])
}

/// The planted control for the fork-server's isolation contract: the honest
/// schedule with `beta`'s attempt served from `alpha`'s process. A correct
/// oracle catches [`ExecViolation::ProcessReuse`] and leaves `beta`
/// unrecorded ([`ExecViolation::Unrecorded`]).
#[must_use]
pub fn planted_process_reuse() -> ExecReport {
    let specs = vec![
        TestSpec {
            test: Key::domain("smelt test fixture", &[b"alpha".as_slice()]),
            entered: vec![CodeId::from_bytes([1; 32])],
            outside: Vec::new(),
        },
        TestSpec {
            test: Key::domain("smelt test fixture", &[b"beta".as_slice()]),
            entered: vec![CodeId::from_bytes([1; 32])],
            outside: Vec::new(),
        },
    ];
    let attempts = vec![
        Attempt::of(specs[0].test, 1, Outcome::Pass),
        Attempt::of(specs[1].test, 1, Outcome::Pass),
    ];
    drive_exec(&specs, &attempts, 1, &[])
}

/// The planted control for §1.4 step 4's determinism clause: a prior
/// generation stored `Pass` for `beta`'s result key; this generation observes
/// `Fail` from the same inputs. A correct oracle catches
/// [`ExecViolation::VerdictDrift`].
#[must_use]
pub fn planted_verdict_drift() -> ExecReport {
    let spec = TestSpec {
        test: Key::domain("smelt test fixture", &[b"beta".as_slice()]),
        entered: vec![CodeId::from_bytes([1; 32]), CodeId::from_bytes([2; 32])],
        outside: Vec::new(),
    };
    let prior = vec![Record {
        key: result_key(spec.test, &spec.entered, &spec.outside),
        test: spec.test,
        verdict: Verdict::Pass,
        attempts: 1,
    }];
    let attempts = vec![Attempt::of(spec.test, 1, Outcome::Fail)];
    drive_exec(std::slice::from_ref(&spec), &attempts, 1, &prior)
}

impl Record {
    /// Encodes the record for the CAS: magic, version, verdict, attempts,
    /// and the test key. The record key is the storage key, not part of the
    /// body.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 4 + 1 + 4 + 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.push(self.verdict.code());
        out.extend_from_slice(&self.attempts.to_le_bytes());
        out.extend_from_slice(self.test.as_bytes());
        out
    }

    /// Inverse of [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the magic or version is wrong,
    /// [`Error::Truncated`] when the buffer ends mid-record, and
    /// [`Error::Integrity`] when the verdict code is unknown.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let magic = bytes.get(..4).ok_or(Error::Truncated)?;
        if magic != MAGIC {
            return Err(Error::BadMagic);
        }
        let version = bytes
            .get(4..8)
            .and_then(|field| field.first_chunk::<4>())
            .map(|field| u32::from_le_bytes(*field))
            .ok_or(Error::Truncated)?;
        if version != 1 {
            return Err(Error::BadMagic);
        }
        let verdict =
            Verdict::from_code(*bytes.get(8).ok_or(Error::Truncated)?).ok_or(Error::Integrity)?;
        let attempts = bytes
            .get(9..13)
            .and_then(|field| field.first_chunk::<4>())
            .map(|field| u32::from_le_bytes(*field))
            .ok_or(Error::Truncated)?;
        let test = bytes
            .get(13..45)
            .and_then(|field| field.first_chunk::<32>())
            .ok_or(Error::Truncated)?;
        Ok(Self {
            key: Key::from_bytes([0; 32]),
            test: Key::from_bytes(*test),
            verdict,
            attempts,
        })
    }

    /// Stores the record under its result key, tagged
    /// [`Tag::TestResult`](crate::Tag::TestResult). The caller commits.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Store::insert`](crate::Store::insert) returns —
    /// [`Error::Sealed`] on a sealed store, [`Error::Overflow`] when the
    /// mapping cannot grow.
    pub fn write<S: crate::Store + ?Sized>(&self, store: &mut S) -> Result<(), Error> {
        store.insert(self.key, Tag::TestResult.pack(false), &self.encode())
    }
}
