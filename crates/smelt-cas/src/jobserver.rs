//! `smelt`'s global jobserver: one token budget for every front-end.
//!
//! §2.1 "Global memfd jobserver" of `docs/ARCHITECTURE.md`:
//!
//! > "A shared `memfd` counting semaphore caps total rustc threads across all
//! >  workers to `P_core_count`, so N workers × `-Zthreads` never
//! >  oversubscribes. Workers acquire a token before entering the front-end."
//!
//! [`Jobserver`] is that counting semaphore on stable Rust: a fixed budget of
//! `P_core_count` tokens, a blocking [`Jobserver::acquire`] a worker calls
//! before entering the front-end, and an RAII [`Grant`] that returns the
//! tokens on drop. The shared-`memfd` cross-process mapping is the nightly
//! coordinator's wiring; the accounting contract — never more than the cap
//! held at any instant, every queued acquire granted as soon as a release
//! frees room — is the seam this module owns.
//!
//! [`drive_jobs`] is the §3.7 deterministic oracle for that contract. It runs
//! a schedule of acquires and releases against the budget and flags
//! oversubscription, phantom releases, double holds, and starved grants.
//! With `enforce = false` (the planted lever) every acquire is granted
//! immediately, which is exactly the oversubscription §2.1 forbids;
//! [`planted_uncapped`] is the control: the honest run must show zero
//! violations while the planted one must be caught.

use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// The label the fixture schedule names as `P_core_count` (§2.1).
const SCHEDULE_CAP: u32 = 6;

/// A counting semaphore that caps simultaneous tokens at `P_core_count`.
///
/// Workers acquire before entering the front-end (§2.1) and release when the
/// front-end ends — [`Grant`] does the release on drop.
#[derive(Debug, Clone)]
pub struct Jobserver {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    cap: u32,
    held: Mutex<u32>,
    idle: Condvar,
}

impl Jobserver {
    /// A budget of `cap` simultaneous tokens.
    #[must_use]
    pub fn new(cap: u32) -> Self {
        Self {
            shared: Arc::new(Shared {
                cap,
                held: Mutex::new(0),
                idle: Condvar::new(),
            }),
        }
    }

    /// The budget this jobserver caps holders at.
    #[must_use]
    pub fn cap(&self) -> u32 {
        self.shared.cap
    }

    /// Tokens currently held.
    #[must_use]
    pub fn held(&self) -> u32 {
        *self
            .shared
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Block until `threads` tokens fit under the cap, then hold them until
    /// the returned [`Grant`] drops. §2.1: "Workers acquire a token before
    /// entering the front-end."
    ///
    /// Returns `None` without blocking when `threads` exceeds the cap — such
    /// a request can never fit.
    pub fn acquire(&self, threads: u32) -> Option<Grant> {
        if threads > self.shared.cap {
            return None;
        }
        let mut held = self
            .shared
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *held + threads > self.shared.cap {
            held = self
                .shared
                .idle
                .wait(held)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *held += threads;
        Some(Grant {
            shared: Arc::clone(&self.shared),
            threads,
        })
    }

    /// Like [`Jobserver::acquire`], but returns `None` instead of waiting
    /// when `threads` does not currently fit.
    #[must_use]
    pub fn try_acquire(&self, threads: u32) -> Option<Grant> {
        if threads > self.shared.cap {
            return None;
        }
        let mut held = self
            .shared
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *held + threads > self.shared.cap {
            return None;
        }
        *held += threads;
        Some(Grant {
            shared: Arc::clone(&self.shared),
            threads,
        })
    }
}

/// A held grant of `threads` jobserver tokens. Dropping it releases the
/// tokens and wakes one queued acquirer per freed slot.
#[derive(Debug)]
pub struct Grant {
    shared: Arc<Shared>,
    threads: u32,
}

impl Grant {
    /// The token count this grant holds.
    #[must_use]
    pub const fn threads(&self) -> u32 {
        self.threads
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        let mut held = self
            .shared
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held -= self.threads;
        drop(held);
        self.shared.idle.notify_all();
    }
}

/// One step of a jobserver schedule (§3.7 DST over the token budget).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOp {
    /// A worker asks to enter the front-end holding `threads` tokens.
    Acquire {
        /// The worker asking.
        worker: usize,
        /// The `-Zthreads` count it would hold for the front-end's length.
        threads: u32,
    },
    /// A worker leaves the front-end, releasing everything it holds.
    Release {
        /// The worker leaving.
        worker: usize,
    },
}

/// An invariant the jobserver oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobViolation {
    /// Total held tokens exceeded the cap at some instant — the
    /// oversubscription §2.1 forbids.
    Oversubscribed,
    /// A worker released tokens it does not hold.
    PhantomRelease,
    /// A worker acquired a second grant while still holding its first.
    DoubleHold,
    /// A queued acquire can never be granted: it asks for more than the cap.
    GrantStarved,
}

/// The oracle's findings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobReport {
    /// Every violation, in schedule order.
    pub violations: Vec<JobViolation>,
    /// The highest simultaneous token hold the schedule reached.
    pub peak_held: u32,
    /// Acquires that were granted (immediately or off the queue).
    pub served: usize,
}

/// Run `ops` against a token budget of `cap`.
///
/// With `enforce = true` an acquire that does not fit queues and is granted
/// by the earliest release that frees room for it — the honest semaphore of
/// §2.1. With `enforce = false` (the planted lever) every acquire is granted
/// immediately, so a schedule whose demand exceeds the cap reports
/// [`JobViolation::Oversubscribed`].
#[must_use]
pub fn drive_jobs(ops: &[JobOp], cap: u32, enforce: bool) -> JobReport {
    let mut held: Vec<u32> = Vec::new();
    let mut total = 0_u32;
    let mut peak = 0_u32;
    let mut served = 0_usize;
    let mut queue: Vec<(usize, u32)> = Vec::new();
    let mut violations = Vec::new();

    for op in ops {
        match *op {
            JobOp::Acquire { worker, threads } => {
                let prior = held.get(worker).copied().unwrap_or(0);
                if prior > 0 {
                    violations.push(JobViolation::DoubleHold);
                    continue;
                }
                let fits = total.saturating_add(threads) <= cap;
                if fits || !enforce {
                    while held.len() <= worker {
                        held.push(0);
                    }
                    held[worker] = threads;
                    total += threads;
                    served += 1;
                    if total > cap {
                        violations.push(JobViolation::Oversubscribed);
                    }
                    peak = peak.max(total);
                } else {
                    queue.push((worker, threads));
                }
            }
            JobOp::Release { worker } => {
                let prior = held.get(worker).copied().unwrap_or(0);
                if prior == 0 {
                    violations.push(JobViolation::PhantomRelease);
                    continue;
                }
                held[worker] = 0;
                total -= prior;
                // Drain the queue FIFO: grant the earliest acquire that fits.
                let mut granted_from_queue = true;
                while granted_from_queue && !queue.is_empty() {
                    granted_from_queue = false;
                    for at in 0..queue.len() {
                        let (worker, threads) = queue[at];
                        if total.saturating_add(threads) <= cap {
                            queue.remove(at);
                            while held.len() <= worker {
                                held.push(0);
                            }
                            held[worker] = threads;
                            total += threads;
                            served += 1;
                            peak = peak.max(total);
                            granted_from_queue = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    for &(_, threads) in &queue {
        if threads > cap || total.saturating_add(threads) <= cap {
            violations.push(JobViolation::GrantStarved);
        }
    }

    JobReport {
        violations,
        peak_held: peak,
        served,
    }
}

/// The §2.1 fixture schedule: `P_core_count = 6`, four workers each asking
/// `-Zthreads = 2`. Demand is 8 threads over a 6-token budget, so the honest
/// run saturates at exactly 6 and queues worker 3 until a release frees room.
#[must_use]
pub fn jobserver_schedule() -> Vec<JobOp> {
    let acquire = |worker: usize| JobOp::Acquire { worker, threads: 2 };
    vec![
        acquire(0),
        acquire(1),
        acquire(2),
        acquire(3),
        JobOp::Release { worker: 0 },
        JobOp::Release { worker: 1 },
        JobOp::Release { worker: 2 },
        JobOp::Release { worker: 3 },
    ]
}

/// The planted-bug control: the fixture schedule with the cap ignored. A
/// correct oracle catches at least one [`JobViolation::Oversubscribed`] and
/// peaks at 8 held tokens over the 6-token budget.
#[must_use]
pub fn planted_uncapped() -> JobReport {
    drive_jobs(&jobserver_schedule(), SCHEDULE_CAP, false)
}
