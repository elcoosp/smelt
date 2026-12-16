//! The §4.2 launch-gate bounds harness: every plan budget, mechanically
//! checked.
//!
//! §4.2 "Implementation roadmap" of `docs/ARCHITECTURE.md` gates M6 on:
//!
//! > "every bound measured within 10% (blaze rule); no-op ≤0.5 ms; warm edit
//! >  ≤2 ms on the target corpus"
//!
//! and §4.1 "Consolidated performance table" prices the µs-bound rows:
//!
//! > "| No-op rebuild | ... | **~0.2 ms** _(derived)_ |"
//! > "| Warm 1-line edit | ... | **~1.75 ms typical** _(derived)_ |"
//! > "| Image hot-patch | ... | **~1 µs** _(derived)_ |"
//! > "| 10,000-fn link | ... | **~1.2 ms serial** _(derived)_ |"
//! > "| 50-crate cascade | ... | **~5–8 ms** _(derived)_ |"
//! > "| Warm-edit critical path | ... | **~50 µs** _(derived)_ |"
//!
//! [`Metric`] carries each row's §4.1 bound ([`Metric::budget_us`]) and the
//! §4.2 hard gate where one is named ([`Metric::hard_gate_us`]).
//! [`drive_bounds`] is the harness the gate runs through: a bound with no
//! measurement is [`BoundsViolation::Unmeasured`] ("every bound measured"),
//! a measurement more than [`BLAZE_TOLERANCE_PCT`] percent over its bound is
//! [`BoundsViolation::OverBudget`] (the blaze rule — being faster never
//! fails), and a measurement past a §4.2 gate is
//! [`BoundsViolation::HardGate`] no matter what the tolerance says.
//!
//! The harness measures wall-clock rows only. The §4.1 disk row (20.2 MB
//! across 6 worktrees) and the 300-crate-cold row (a `≥2× forge` ratio) are
//! different units and stay out of the µs table. [`planted_over_budget`] is
//! the planted-bug control: the warm-edit row measured 25% over its bound
//! must trip both [`BoundsViolation::OverBudget`] and the 2 ms
//! [`BoundsViolation::HardGate`], proving the gate is load-bearing at
//! launch.
//!
//! The G6 claim is class-gated (§4.3, W31): [`RunnerClass`] carries the
//! hardware class every recorded number names (INV-12), [`drive_launch_gate`]
//! rules the claim — green only on `REF-MAC` with a clean report, breached
//! on a reference-class breach, and *pending* on a development-class runner,
//! whose numbers are recorded but never launch-claiming — and
//! [`planted_dev_green`] is the control proving a runner-class-blind
//! checker's green cannot survive the class rule.

use crate::format::Key;

/// The blaze rule's tolerance. §4.2: "every bound measured within 10%".
pub const BLAZE_TOLERANCE_PCT: u64 = 10;

/// One §4.1 µs-bound performance row the §4.2 gate checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// §4.1: no-op rebuild, "watcher-gen compare + 1 CAS probe; no sweep".
    NoOpRebuild,
    /// §4.1: warm 1-line edit, "front-end floor #1 dominates; codegen+publish
    /// ~50 µs".
    WarmEdit,
    /// §4.1: image hot-patch, "§2.5.4" publish ordering.
    HotPatch,
    /// §4.1: 10,000-function link, "~120 ns/fn zero-copy".
    Link10kFns,
    /// §4.1: 50-crate cascade, "50×1.5 ms FE / 14 cores, CG overlapped".
    Cascade50,
    /// §4.1: warm-edit critical path, "plugin key + Forge `-O0` emit +
    /// publish".
    WarmEditPath,
}

impl Metric {
    /// Every µs-bound §4.1 row, in table order.
    pub const ALL: [Metric; 6] = [
        Metric::NoOpRebuild,
        Metric::WarmEdit,
        Metric::HotPatch,
        Metric::Link10kFns,
        Metric::Cascade50,
        Metric::WarmEditPath,
    ];

    /// The row's §4.1 bound, in microseconds.
    #[must_use]
    pub const fn budget_us(self) -> u64 {
        match self {
            Self::NoOpRebuild => 200,
            Self::WarmEdit => 1750,
            Self::HotPatch => 1,
            Self::Link10kFns => 1200,
            Self::Cascade50 => 8000,
            Self::WarmEditPath => 50,
        }
    }

    /// The row's §4.2 hard gate, when the launch gate names one: "no-op
    /// ≤0.5 ms; warm edit ≤2 ms". A gate binds regardless of the blaze
    /// tolerance.
    #[must_use]
    pub const fn hard_gate_us(self) -> Option<u64> {
        match self {
            Self::NoOpRebuild => Some(500),
            Self::WarmEdit => Some(2000),
            _ => None,
        }
    }

    /// The §4.1 row label, for reports and benches.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoOpRebuild => "no-op rebuild",
            Self::WarmEdit => "warm 1-line edit",
            Self::HotPatch => "image hot-patch",
            Self::Link10kFns => "10,000-fn link",
            Self::Cascade50 => "50-crate cascade",
            Self::WarmEditPath => "warm-edit critical path",
        }
    }

    /// The blaze-rule limit for the row: its §4.1 bound plus
    /// [`BLAZE_TOLERANCE_PCT`] percent, in microseconds.
    #[must_use]
    pub const fn limit_us(self) -> u64 {
        self.budget_us() + self.budget_us() * BLAZE_TOLERANCE_PCT / 100
    }
}

/// One wall-clock measurement of a [`Metric`], in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measurement {
    /// The measured row.
    pub metric: Metric,
    /// The measured wall time, in microseconds.
    pub measured_us: u64,
}

/// An invariant the harness found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundsViolation {
    /// A measurement sits more than [`BLAZE_TOLERANCE_PCT`] percent above its
    /// §4.1 bound. `limit_us` is the bound plus the tolerance.
    OverBudget {
        /// The regressed row.
        metric: Metric,
        /// The measured wall time, in microseconds.
        measured_us: u64,
        /// The largest wall time still within the tolerance.
        limit_us: u64,
    },
    /// A measurement crossed a §4.2 launch gate.
    HardGate {
        /// The regressed row.
        metric: Metric,
        /// The measured wall time, in microseconds.
        measured_us: u64,
        /// The §4.2 gate, in microseconds.
        gate_us: u64,
    },
    /// A §4.1 row carries no measurement — the gate says "every bound
    /// measured", so a missing row fails, never passes silently.
    Unmeasured(Metric),
}

/// The harness's findings for one measurement set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoundsReport {
    /// Every violation, in [`Metric::ALL`] order.
    pub violations: Vec<BoundsViolation>,
    /// The rows that measured within their §4.1 bound plus tolerance.
    pub within_budget: Vec<Metric>,
}

/// The maximum of a row's readings. Duplicate measurements resolve to the
/// last one: the harness checks the latest sample, never the fastest.
fn latest(measurements: &[Measurement], metric: Metric) -> Option<u64> {
    measurements
        .iter()
        .rev()
        .find(|m| m.metric == metric)
        .map(|m| m.measured_us)
}

/// Run the §4.2 launch gate over `measurements`.
///
/// Every [`Metric::ALL`] row must carry a reading; a reading more than
/// [`BLAZE_TOLERANCE_PCT`] percent over its [`Metric::budget_us`] is
/// [`BoundsViolation::OverBudget`]; a reading past
/// [`Metric::hard_gate_us`] is [`BoundsViolation::HardGate`]. Faster
/// readings always pass. Duplicate readings resolve to the last one.
#[must_use]
pub fn drive_bounds(measurements: &[Measurement]) -> BoundsReport {
    let mut report = BoundsReport::default();
    for metric in Metric::ALL {
        let Some(measured_us) = latest(measurements, metric) else {
            report.violations.push(BoundsViolation::Unmeasured(metric));
            continue;
        };
        let limit = metric.limit_us();
        if measured_us > limit {
            report.violations.push(BoundsViolation::OverBudget {
                metric,
                measured_us,
                limit_us: limit,
            });
        } else {
            report.within_budget.push(metric);
        }
        if let Some(gate_us) = metric.hard_gate_us()
            && measured_us > gate_us
        {
            report.violations.push(BoundsViolation::HardGate {
                metric,
                measured_us,
                gate_us,
            });
        }
    }
    report
}

/// The honest §4.2 fixture: every row measured exactly at its §4.1 bound.
/// Zero violations — the launch gate's target state.
#[must_use]
pub fn bounds_fixture() -> BoundsReport {
    let measurements: Vec<Measurement> = Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect();
    drive_bounds(&measurements)
}

/// The planted-bug control: the warm-edit row measured 25% over its §4.1
/// bound (2187 µs) — past the blaze-rule limit (1925 µs) *and* past the §4.2
/// 2 ms gate. Every other row sits at its bound. A correct harness catches
/// both violations on the warm-edit row and nothing else.
#[must_use]
pub fn planted_over_budget() -> BoundsReport {
    let mut measurements: Vec<Measurement> = Metric::ALL
        .iter()
        .map(|&metric| Measurement {
            metric,
            measured_us: metric.budget_us(),
        })
        .collect();
    for measurement in &mut measurements {
        if measurement.metric == Metric::WarmEdit {
            measurement.measured_us =
                measurement.metric.budget_us() + measurement.metric.budget_us() / 4;
        }
    }
    drive_bounds(&measurements)
}

/// The CAS record key a bounds report is published under, so a launch run's
/// gate verdict is itself content-addressed: `Key::domain("smelt bounds",
/// &[report-encoding])`. Two identical verdicts reopen under one key.
#[must_use]
pub fn bounds_key(measurements: &[Measurement]) -> Key {
    let mut parts = Vec::with_capacity(measurements.len() * 16);
    for measurement in measurements {
        parts.extend_from_slice(&(measurement.metric as u64).to_le_bytes());
        parts.extend_from_slice(&measurement.measured_us.to_le_bytes());
    }
    Key::domain("smelt bounds", &[&parts])
}

/// The §4.3 hardware class the harness's numbers were recorded on.
///
/// §4.3: "`REF-MAC`: Apple Silicon, ≥10 cores (P+E), macOS 26.x, APFS. …
/// Sandbox-class runners may produce *development* numbers, but every
/// launch gate (G6) requires REF-MAC." The class is part of the INV-12
/// tuple — every recorded number carries its runner class — and the G6
/// claim keys on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerClass {
    /// The plan's reference macOS class: the only one a launch gate (G6)
    /// may be claimed on.
    RefMac,
    /// A development-class runner (the sandbox, a laptop): measurements are
    /// recorded honestly, never launch-claiming.
    DevSandbox,
}

impl RunnerClass {
    /// The plan's hardware-class name, as the report records it (INV-12).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RefMac => "REF-MAC",
            Self::DevSandbox => "DEV-SANDBOX",
        }
    }

    /// Whether a G6 launch claim may be made on this class. §4.3: "every
    /// launch gate (G6) requires REF-MAC."
    #[must_use]
    pub const fn gates_launch(self) -> bool {
        match self {
            Self::RefMac => true,
            Self::DevSandbox => false,
        }
    }
}

/// The G6 launch claim state for one measured run. `label` is the stable
/// report token the bounds JSON records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchGateVerdict {
    /// The reference class measured every §4.1 row within the blaze rule —
    /// the launch gate is green (§4.2 G6: "every bound measured within 10%
    /// on REF-MAC").
    Green,
    /// A development-class run: the rows are recorded, but the claim waits
    /// for the reference class — §4.3 reserves G6 for `REF-MAC`.
    PendingRefMac,
    /// The reference class measured, and a row breached — the launch gate
    /// is dead until the regression is fixed.
    Breached,
}

impl LaunchGateVerdict {
    /// The stable report token.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::PendingRefMac => "pending-ref-mac",
            Self::Breached => "breached",
        }
    }
}

/// The launch gate's findings for one run: the claim state plus the row
/// facts, so a withheld claim still records every violation it saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchGateReport {
    /// The G6 claim state.
    pub verdict: LaunchGateVerdict,
    /// The row oracle's violations, carried unchanged from
    /// [`drive_bounds`].
    pub violations: Vec<BoundsViolation>,
    /// The rows that measured within their blaze-rule limit, carried
    /// unchanged.
    pub within_budget: Vec<Metric>,
}

/// Rule on the G6 launch claim: the §4.3 runner class decides whether a
/// clean [`BoundsReport`] may be claimed green, and a breach is a breach
/// on every class.
///
/// - `RefMac` + clean → [`LaunchGateVerdict::Green`] — the one state §4.2's
///   G6 gate ("every bound measured within 10% on REF-MAC") accepts.
/// - `RefMac` + violations → [`LaunchGateVerdict::Breached`] — measured on
///   the reference class, the gate binds.
/// - `DevSandbox` → [`LaunchGateVerdict::PendingRefMac`] always — the
///   development numbers are recorded (the row facts ride along), but a
///   sandbox runner never claims the launch.
#[must_use]
pub fn drive_launch_gate(class: RunnerClass, report: &BoundsReport) -> LaunchGateReport {
    let verdict = if !class.gates_launch() {
        LaunchGateVerdict::PendingRefMac
    } else if report.violations.is_empty() {
        LaunchGateVerdict::Green
    } else {
        LaunchGateVerdict::Breached
    };
    LaunchGateReport {
        verdict,
        violations: report.violations.clone(),
        within_budget: report.within_budget.clone(),
    }
}

/// The planted-bug control for the class gate: the verdict a
/// runner-class-blind checker emits — it calls any clean run green,
/// exactly what §4.3's "every launch gate (G6) requires REF-MAC" rule
/// forbids on a sandbox runner. [`drive_launch_gate`] must refuse it
/// there ([`LaunchGateVerdict::PendingRefMac`], never
/// [`LaunchGateVerdict::Green`]).
#[must_use]
pub fn planted_dev_green() -> LaunchGateVerdict {
    LaunchGateVerdict::Green
}

#[cfg(test)]
mod tests {
    use super::{
        BLAZE_TOLERANCE_PCT, BoundsViolation, Measurement, Metric, bounds_fixture, drive_bounds,
        planted_over_budget,
    };

    #[test]
    fn at_budget_is_clean() {
        let honest = bounds_fixture();
        assert!(honest.violations.is_empty(), "{:?}", honest.violations);
        assert_eq!(honest.within_budget.len(), Metric::ALL.len());
    }

    #[test]
    fn the_planted_control_is_caught() {
        let planted = planted_over_budget();
        assert!(planted.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::OverBudget {
                metric: Metric::WarmEdit,
                ..
            }
        )));
        assert!(planted.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::HardGate {
                metric: Metric::WarmEdit,
                ..
            }
        )));
        // No other row is implicated.
        assert_eq!(planted.violations.len(), 2);
    }

    #[test]
    fn tolerance_math_is_exact() {
        assert_eq!(BLAZE_TOLERANCE_PCT, 10);
        // 200 µs + 10% = 220 µs; 1750 µs + 10% = 1925 µs.
        assert_eq!(Metric::NoOpRebuild.limit_us(), 220);
        assert_eq!(Metric::WarmEdit.limit_us(), 1925);
    }

    #[test]
    fn unmeasured_rows_fail_the_gate() {
        let measurements = [Measurement {
            metric: Metric::HotPatch,
            measured_us: 1,
        }];
        let report = drive_bounds(&measurements);
        assert_eq!(report.violations.len(), Metric::ALL.len() - 1);
        assert!(report.within_budget.contains(&Metric::HotPatch));
    }

    #[test]
    fn bounds_key_is_stable_and_discriminating() {
        let a = [Measurement {
            metric: Metric::NoOpRebuild,
            measured_us: 200,
        }];
        let b = [Measurement {
            metric: Metric::NoOpRebuild,
            measured_us: 201,
        }];
        assert_eq!(super::bounds_key(&a), super::bounds_key(&a));
        assert_ne!(super::bounds_key(&a), super::bounds_key(&b));
    }

    #[test]
    fn the_last_duplicate_reading_is_checked() {
        let measurements = [
            Measurement {
                metric: Metric::WarmEditPath,
                measured_us: 30,
            },
            Measurement {
                metric: Metric::WarmEditPath,
                measured_us: 500,
            },
        ];
        let report = drive_bounds(&measurements);
        assert!(report.violations.iter().any(|v| matches!(
            v,
            BoundsViolation::OverBudget {
                metric: Metric::WarmEditPath,
                ..
            }
        )));
    }

    #[test]
    fn drive_bounds_agrees_with_the_fixture_on_empty_input() {
        let report = drive_bounds(&[]);
        assert_eq!(
            report.violations.len(),
            Metric::ALL.len(),
            "an empty measurement set flags every row unmeasured"
        );
    }

    #[test]
    fn the_class_gate_refuses_the_forged_dev_green() {
        use super::{RunnerClass, drive_launch_gate, planted_dev_green};
        // The control's shape: a runner-class-blind checker calls a clean
        // DEV run green; the class rule refuses it.
        let forged = planted_dev_green();
        let dev = drive_launch_gate(RunnerClass::DevSandbox, &bounds_fixture());
        assert_eq!(dev.verdict, super::LaunchGateVerdict::PendingRefMac);
        assert_ne!(dev.verdict, forged);
        // On the reference class the same clean report claims green.
        let mac = drive_launch_gate(RunnerClass::RefMac, &bounds_fixture());
        assert_eq!(
            mac.verdict, forged,
            "the claim is exactly the REF-MAC green"
        );
        // A breach binds on the reference class.
        let breached = drive_launch_gate(RunnerClass::RefMac, &planted_over_budget());
        assert_eq!(breached.verdict, super::LaunchGateVerdict::Breached);
        assert_eq!(breached.violations, planted_over_budget().violations);
    }
}
