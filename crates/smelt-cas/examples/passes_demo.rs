//! `-O2` pass-pipeline demo: the same Forge SSA body the `-O0` emitter
//! consumes runs through the plan's full pass pipeline — inline splices the
//! on-file callee at both call sites, mem2reg forwards the stored value to
//! the loop's load, CSE/GVN merges the duplicate pure adds (and never the
//! impure loads), LICM hoists the loop-invariant computations to the header
//! top, and BCE removes the bounds check that provably cannot trap (§2.4.3).
//! SSA survives every step and the oracle holds each step to its contract;
//! the planted controls show what a reordered, truncated, or impure pipeline
//! gets caught doing (§3.7).

use smelt_cas::{
    Pass, bce, cse, drive_pipeline, inline, licm, mem2reg, pipeline_schedule, planted_impure_hoist,
    planted_impure_merge, planted_skipped_pass, planted_wrong_order, verify,
};

fn main() {
    let (body, callees) = pipeline_schedule();
    println!("insts: {} · values: {}", body.insts().len(), body.values());

    // Every pass fires, in the plan's order: inline (2 splices), mem2reg
    // (1 forwarded load), CSE/GVN (2 duplicates), LICM (2 invariants),
    // BCE (1 provable check).
    let mut working = body.clone();
    let steps = [
        ("inline", Pass::Inline, inline(&mut working, &callees)),
        ("mem2reg", Pass::Mem2Reg, mem2reg(&mut working)),
        ("CSE/GVN", Pass::Cse, cse(&mut working)),
        ("LICM", Pass::Licm, licm(&mut working)),
        ("BCE", Pass::Bce, bce(&mut working)),
    ];
    for (name, pass, sites) in steps {
        println!(
            "{name:>8} ({pass:?}): {sites} sites · SSA clean = {}",
            verify(&working).is_empty()
        );
    }

    // The driven pipeline reports the same facts and holds each step to
    // its contract.
    let report = drive_pipeline(&body, &callees);
    println!("applied: {:?}", report.applied);
    println!("violations: {:?}", report.violations);

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted wrong order: {:?} · skipped pass: {:?}",
        planted_wrong_order().violations,
        planted_skipped_pass().violations
    );
    println!(
        "planted impure merge: {:?} · impure hoist: {:?}",
        planted_impure_merge().violations,
        planted_impure_hoist().violations
    );
}
