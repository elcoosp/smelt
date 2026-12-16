//! The two-phase FE/CG DAG scheduler: `smelt-driver`'s sans-IO core.
//!
//! §2.3.6 "Two-phase FE/CG DAG scheduler" of `docs/ARCHITECTURE.md`:
//!
//! > "Each crate = two nodes: `FE` (front-end→metadata) and `CG`
//! >  (codegen→ingots). **Edge A→B gates `B.FE` on `A.FE` (metadata), NOT on
//! >  `A.CG`** — so `A.CG` overlaps `B.FE`."
//! > "**P-cores ← `FE`** (typeck is latency-critical); **E-cores ←
//! >  `CG`/link/IO**."
//!
//! §2.3.2 "Crash recovery":
//!
//! > "On abnormal exit: reschedule the affected unit on another worker;
//! >  discard any uncommitted session output (CAS commit is atomic, so
//! >  partial work is never visible)."
//!
//! [`drive_sched`] is the §3.7 deterministic simulator for that component —
//! the last of §3.7's four sans-IO cores (two-slot commit, GC, hot-patch
//! publish, the DAG scheduler). Each node runs for one virtual step on the
//! core class its phase is pinned to; a node starts only when its gates
//! finished, a crashed unit's partial run is discarded and re-run, and every
//! start is checked against a reference that knows the correct edge rule.
//! The oracle flags a node that ran before its gates finished
//! ([`SchedViolation::Race`]), a CG that overtook its own FE
//! ([`SchedViolation::CgBeforeFe`]), a crashed unit served as committed
//! ([`SchedViolation::PartialVisible`]), and an FE that idled a P-core while
//! every metadata gate was already done ([`SchedViolation::LostOverlap`] —
//! the overlap the edge rule exists to create).
//!
//! Two planted controls prove the checks have teeth: [`planted_wrong_edge`]
//! re-runs the fixture with the forbidden edge (`B.FE` gated on `A.CG`) and
//! must be caught as lost overlap; [`planted_partial_visible`] re-runs it
//! with a crashed unit treated as committed and must be caught. The
//! `Chase-Lev` deques, `QoS` calls, and the real worker processes are the
//! nightly engine's wiring; the scheduling contract is the seam this module owns.

use std::collections::BTreeSet;

/// Front-end phase: typeck → metadata. §2.3.6 pins it to the P-cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The front-end half of a crate.
    Fe,
    /// The codegen half of a crate.
    Cg,
}

/// Core class a node runs on. §2.3.6: "P-cores ← FE (typeck is
/// latency-critical); E-cores ← CG/link/IO".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The latency-critical pool that runs front-ends.
    P,
    /// The throughput pool that runs codegen, link, and IO.
    E,
}

/// Node id of `unit`'s `phase` half: `unit * 2`, with FE before CG.
#[must_use]
pub const fn node(phase: Phase, unit: usize) -> usize {
    let phase_index = match phase {
        Phase::Fe => 0,
        Phase::Cg => 1,
    };
    unit * 2 + phase_index
}

/// The core-class pools the fixture schedules on. Two of each: enough that
/// the cascade fixture is edge-bound, not resource-bound, so the oracle's
/// overlap check measures edges rather than core scarcity.
const P_CORES: usize = 2;
const E_CORES: usize = 2;

/// Step bound beyond which a schedule with nodes still pending reports
/// [`SchedViolation::Stalled`] instead of looping forever — a gate cycle or
/// an exhausted pool, never an honest DAG.
const STALLED_AT_STEPS: usize = 1_024;

/// One recorded run of a node. A run occupies exactly one virtual step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// The node id ([`node`]).
    pub node: usize,
    /// The step the run started (and finished, unless it crashed).
    pub step: usize,
    /// The core class the run was pinned to.
    pub class: Class,
    /// Whether this run faulted mid-step and its output was discarded
    /// (§2.3.2). A crashed run never finishes its node.
    pub crashed: bool,
}

/// An invariant the scheduler oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedViolation {
    /// A node began before a gate had finished — or before a gate ever
    /// finished at all (§2.3.2: partial work is never visible).
    Race,
    /// A crate's CG began before its own FE finished. §2.3.6: FE then CG.
    CgBeforeFe,
    /// A crashed unit was treated as committed: §2.3.2 forbids serving
    /// uncommitted session output.
    PartialVisible,
    /// An FE idled a P-core while every metadata gate it gates on was done —
    /// the lost `A.CG overlaps B.FE` overlap §2.3.6 demands.
    LostOverlap,
    /// The schedule exceeded its step bound with nodes still pending: a gate
    /// cycle or an exhausted pool, never an honest DAG.
    Stalled,
}

/// The oracle's findings for one driven schedule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchedReport {
    /// Every violation, in detection order.
    pub violations: Vec<SchedViolation>,
    /// Virtual steps the schedule ran (makespan).
    pub makespan: usize,
    /// Every run, in start order.
    pub runs: Vec<Run>,
}

/// The gate sets of the two-phase DAG: for each node, the nodes that must
/// finish before it may start. §2.3.6: FE(u) gates on FE(d) for every
/// dependency d — never a CG — and CG(u) gates on FE(u). With `wrong_edge`
/// the planted scheduler additionally gates FE(u) on CG(d): the
/// over-synchronization §2.3.6 forbids.
fn gates(units: &[&[usize]], wrong_edge: bool) -> Vec<Vec<usize>> {
    let mut gate_sets = vec![Vec::new(); units.len() * 2];
    for (unit, deps) in units.iter().enumerate() {
        let fe = node(Phase::Fe, unit);
        for &dep in *deps {
            gate_sets[fe].push(node(Phase::Fe, dep));
            if wrong_edge {
                gate_sets[fe].push(node(Phase::Cg, dep));
            }
        }
        gate_sets[node(Phase::Cg, unit)].push(fe);
    }
    gate_sets
}

/// The recorded state of one simulation, for the oracle to check.
struct Trace {
    runs: Vec<Run>,
    committed: Vec<bool>,
    finish: Vec<Option<usize>>,
    makespan: usize,
    stalled: bool,
}

/// Run the deterministic step loop: nodes are considered in id order every
/// step; a gate-ready FE takes a free P-core and a gate-ready CG a free
/// E-core, and a started node finishes at the end of its step. A crashed
/// unit's first run faults mid-step: its output is discarded and it re-runs
/// on a later step — unless `partial_visible` marks it committed anyway.
fn simulate(
    gate_sets: &[Vec<usize>],
    crash_set: &BTreeSet<usize>,
    node_count: usize,
    partial_visible: bool,
) -> Trace {
    let mut attempts = vec![0_usize; node_count];
    let mut committed = vec![false; node_count];
    let mut finish: Vec<Option<usize>> = vec![None; node_count];
    let mut runs: Vec<Run> = Vec::new();
    let mut pending = node_count;
    let mut step = 0_usize;
    let mut stalled = false;

    while pending > 0 {
        if step >= STALLED_AT_STEPS {
            stalled = true;
            break;
        }
        let mut p_free = P_CORES;
        let mut e_free = E_CORES;
        let mut started: Vec<usize> = Vec::new();
        for v in 0..node_count {
            if committed[v] || started.contains(&v) {
                continue;
            }
            if !gate_sets[v].iter().all(|&gate| committed[gate]) {
                continue;
            }
            let class = if v % 2 == 0 { Class::P } else { Class::E };
            let free = match class {
                Class::P => &mut p_free,
                Class::E => &mut e_free,
            };
            if *free == 0 {
                continue;
            }
            *free -= 1;
            attempts[v] += 1;
            runs.push(Run {
                node: v,
                step,
                class,
                crashed: false,
            });
            started.push(v);
        }
        for &v in &started {
            if attempts[v] == 1 && crash_set.contains(&v) {
                if let Some(run) = runs
                    .iter_mut()
                    .find(|run| run.node == v && run.step == step)
                {
                    run.crashed = true;
                }
                if partial_visible {
                    committed[v] = true;
                    pending -= 1;
                }
            } else {
                committed[v] = true;
                finish[v] = Some(step);
                pending -= 1;
            }
        }
        step += 1;
    }

    Trace {
        runs,
        committed,
        finish,
        makespan: step,
        stalled,
    }
}

/// Check a trace against the §2.3.6 edge rule, the §2.3.6 `QoS` classes, and
/// §2.3.2 crash recovery, in detection order.
fn oracle(
    trace: &Trace,
    gate_sets: &[Vec<usize>],
    correct_gates: &[Vec<usize>],
    unit_count: usize,
) -> Vec<SchedViolation> {
    let mut violations: Vec<SchedViolation> = Vec::new();
    for run in &trace.runs {
        if gate_sets[run.node]
            .iter()
            .any(|&gate| trace.finish[gate].is_none_or(|done| done >= run.step))
        {
            violations.push(SchedViolation::Race);
        }
    }
    for unit in 0..unit_count {
        let fe = node(Phase::Fe, unit);
        for run in trace
            .runs
            .iter()
            .filter(|run| run.node == node(Phase::Cg, unit))
        {
            if trace.finish[fe].is_none_or(|done| done >= run.step) {
                violations.push(SchedViolation::CgBeforeFe);
            }
        }
    }
    for v in 0..trace.committed.len() {
        if trace.committed[v] && trace.finish[v].is_none() {
            violations.push(SchedViolation::PartialVisible);
        }
    }
    for unit in 0..unit_count {
        let v = node(Phase::Fe, unit);
        let Some(first_start) = trace
            .runs
            .iter()
            .find(|run| run.node == v)
            .map(|run| run.step)
        else {
            continue;
        };
        for t in 0..first_start {
            let gates_done = correct_gates[v]
                .iter()
                .all(|&gate| trace.finish[gate].is_some_and(|done| done < t));
            let p_idle = trace
                .runs
                .iter()
                .filter(|run| run.class == Class::P && run.step == t)
                .count()
                < P_CORES;
            if gates_done && p_idle {
                violations.push(SchedViolation::LostOverlap);
                break;
            }
        }
    }
    if trace.stalled {
        violations.push(SchedViolation::Stalled);
    }
    violations
}

/// Deterministically drive the two-phase scheduler over `units` (dependency
/// adjacency: each entry lists the crates the unit's FE gates on).
///
/// Nodes are considered in id order every step; a gate-ready FE takes a
/// free P-core and a gate-ready CG a free E-core, and a started node
/// finishes at the end of its step. `crashes` lists node ids whose first
/// run faults mid-step: §2.3.2 — the partial output is discarded and the
/// node re-runs on a later step. With `wrong_edge = true` the scheduler
/// uses the forbidden edge (see [`planted_wrong_edge`]); with
/// `partial_visible = true` a crashed unit is marked committed despite its
/// discarded output (see [`planted_partial_visible`]).
#[must_use]
pub fn drive_sched(
    units: &[&[usize]],
    crashes: &[usize],
    wrong_edge: bool,
    partial_visible: bool,
) -> SchedReport {
    let node_count = units.len() * 2;
    let gate_sets = gates(units, wrong_edge);
    let correct_gates = gates(units, false);
    let crash_set: BTreeSet<usize> = crashes.iter().copied().collect();
    let trace = simulate(&gate_sets, &crash_set, node_count, partial_visible);
    let violations = oracle(&trace, &gate_sets, &correct_gates, units.len());
    SchedReport {
        violations,
        makespan: trace.makespan,
        runs: trace.runs,
    }
}

/// The §2.3.6 fixture: a 4-crate cascade — 0 → {1, 2} → 3 — the shape §4.1
/// prices as the "50-crate cascade". Honest run: FE0 at step 0; FE1, FE2,
/// and CG0 all at step 1 (the overlap the edge rule creates); FE3 at step 2;
/// makespan 4; zero violations.
#[must_use]
pub fn dag_schedule() -> SchedReport {
    const UNITS: [&[usize]; 4] = [&[], &[0], &[0], &[1, 2]];
    drive_sched(&UNITS, &[], false, false)
}

/// The planted-bug control for the §2.3.6 edge rule: the fixture re-run with
/// `B.FE` gated on `A.CG`. FE1 now waits for CG0 (step 1) instead of FE0
/// (step 0), and the wrong edge cascades — FE3 also waits for CG1/CG2 — so
/// the cascade loses two steps (makespan 6). A correct oracle catches
/// [`SchedViolation::LostOverlap`].
#[must_use]
pub fn planted_wrong_edge() -> SchedReport {
    const UNITS: [&[usize]; 4] = [&[], &[0], &[0], &[1, 2]];
    drive_sched(&UNITS, &[], true, false)
}

/// The planted-bug control for §2.3.2 recovery: the fixture with FE0's first
/// run crashing and the crash treated as committed. Dependents start on the
/// partial output a step early (makespan 4 instead of the honest 5), and a
/// correct oracle catches [`SchedViolation::PartialVisible`] and
/// [`SchedViolation::Race`].
#[must_use]
pub fn planted_partial_visible() -> SchedReport {
    const UNITS: [&[usize]; 4] = [&[], &[0], &[0], &[1, 2]];
    drive_sched(&UNITS, &[node(Phase::Fe, 0)], false, true)
}
