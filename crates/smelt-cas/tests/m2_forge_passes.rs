//! Forge `-O2` pass-pipeline acceptance tests.
//!
//! These pin the plan's §2.4.3 `-O2` bullet, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "-O2 (release): same SSA, full pass pipeline (inline, mem2reg, CSE/GVN,
//! >  LICM, BCE). The copy-and-patch tier was deleted: the `-O0` delta vs
//! >  stencils (~40 µs) is 2% of the budget; the front-end dominates."
//!
//! The pipeline runs over the same SSA body the `-O0` emitter consumes
//! ([`Body`](smelt_cas::Body) — §2.4.3: "same SSA"), in the plan's pass
//! order, and every pass is a real transform with an observable contract:
//! `inline` splices a callee at its call site, `mem2reg` forwards a stored
//! value to the loads that read it back, `CSE/GVN` merges duplicate pure
//! instructions (and never impure ones), `LICM` hoists loop-invariant pure
//! instructions out of a back-edge loop, and `BCE` removes a bounds check
//! that provably cannot fail. The §3.7 planted-bug discipline holds the
//! oracle's teeth: a reordered pipeline, a skipped pass, a CSE that merges
//! impure instructions, and an LICM that hoists a store must all be caught.
//! SSA survives every pass — `verify` runs after each — and the pipeline is
//! deterministic (§3.6 invariant 3), so the same inputs apply the same
//! passes to the same effect.

use smelt_cas::{
    Body, CALLED_SYMBOL, Inst, Op, Pass, PassViolation, bce, cse, drive_pipeline, fold_consts,
    inline, licm, mem2reg, pipeline_schedule, planted_impure_hoist, planted_impure_merge,
    planted_skipped_pass, planted_wrong_order, verify,
};

/// The fixture's block-0 duplicate add pair, captured before CSE runs.
fn duplicate_pair(body: &Body) -> (u32, u32) {
    let mut adds: Vec<u32> = body
        .insts()
        .iter()
        .filter(|inst| inst.block == 0 && inst.op_enum() == Some(Op::Add))
        .filter(|inst| inst.a == inst.b)
        .map(|inst| inst.dst)
        .collect();
    let second = adds.pop().expect("the fixture has a duplicate add");
    let first = adds.pop().expect("the fixture has a duplicate add");
    (first, second)
}

#[test]
fn the_pass_pipeline_runs_in_the_plan_order() {
    // §2.4.3: "same SSA, full pass pipeline (inline, mem2reg, CSE/GVN,
    // LICM, BCE)". The order is the plan's; the honest drive applies every
    // pass exactly in that order and is clean.
    assert_eq!(
        Pass::ORDER,
        [
            Pass::Inline,
            Pass::Mem2Reg,
            Pass::FoldConsts,
            Pass::Cse,
            Pass::Licm,
            Pass::Bce
        ]
    );
    for (pass, name) in [
        (Pass::Inline, "inline"),
        (Pass::Mem2Reg, "mem2reg"),
        (Pass::FoldConsts, "fold-consts"),
        (Pass::Cse, "CSE/GVN"),
        (Pass::Licm, "LICM"),
        (Pass::Bce, "BCE"),
    ] {
        assert_eq!(pass.name(), name);
    }

    let (body, callees) = pipeline_schedule();
    let report = drive_pipeline(&body, &callees);
    assert_eq!(
        report.violations,
        Vec::new(),
        "the honest pipeline is clean"
    );
    assert_eq!(
        report
            .applied
            .iter()
            .map(|(pass, _)| *pass)
            .collect::<Vec<_>>(),
        Pass::ORDER.to_vec()
    );
    assert_eq!(
        report.applied,
        vec![
            (Pass::Inline, 2),
            (Pass::Mem2Reg, 1),
            // The fixture's arithmetic is Add/Mul, outside the fold
            // families the pass rewrites: it runs honestly with zero sites.
            (Pass::FoldConsts, 0),
            // Two duplicates: the fixture's add pair, and the identical
            // multiplies the two splices left behind — inline enables CSE.
            (Pass::Cse, 2),
            // Two hoists: the forwarded multiply, and the add that reads it
            // — both are pure and compute the same value every iteration.
            (Pass::Licm, 2),
            (Pass::Bce, 1),
        ],
        "every pass fires on the fixture, in plan order"
    );
}

#[test]
fn inline_splices_the_callee_at_the_call_site() {
    // §2.4.3 names inline first: a call whose callee is on file is replaced
    // by the callee's body — args threaded into the callee's parameters,
    // the callee's return value becoming the call's destination — and the
    // call instruction itself disappears.
    let (body, callees) = pipeline_schedule();
    let mut body = body;
    let inlined = inline(&mut body, &callees);
    assert_eq!(inlined, 2, "both fixture calls have the callee on file");
    assert_eq!(verify(&body), Vec::new(), "the splice keeps SSA");

    let callee = &callees[&CALLED_SYMBOL];
    let callee_mul = callee
        .insts()
        .iter()
        .find(|inst| inst.op_enum() == Some(Op::Mul))
        .expect("the callee multiplies");
    let spliced: Vec<&Inst> = body
        .insts()
        .iter()
        .filter(|inst| inst.block == 0 && inst.op_enum() == Some(Op::Mul))
        .collect();
    assert_eq!(
        spliced.len(),
        2,
        "one splice per call, in the pre-loop block"
    );
    for splice in &spliced {
        // The callee's parameters (handles 0 and 1) became the call's
        // arguments: arg1 and the c10 constant.
        assert_eq!(splice.b, 2, "the callee's second parameter is c10");
        let _ = callee_mul;
    }
    assert!(
        body.insts()
            .iter()
            .all(|inst| inst.op_enum() != Some(Op::Call)),
        "no call remains for a callee on file"
    );
}

#[test]
fn mem2reg_forwards_the_stored_value() {
    // §2.4.3 names mem2reg second: a load whose address has exactly one
    // reaching store reads the stored value — the load becomes a Nop and
    // every use of the loaded value reads the stored handle instead.
    let (body, callees) = pipeline_schedule();
    let mut body = body;
    let mut callees = callees;
    assert_eq!(inline(&mut body, &callees), 2);
    let promoted = mem2reg(&mut body);
    assert_eq!(promoted, 1, "one load sits behind a single reaching store");
    assert_eq!(verify(&body), Vec::new());

    // The loop load is gone, and the multiply that read it now reads the
    // stored constant directly.
    let c10 = body
        .insts()
        .iter()
        .find(|inst| inst.op_enum() == Some(Op::Const) && inst.imm == 10)
        .expect("the fixture stores the constant")
        .dst;
    let loads: Vec<&Inst> = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Load))
        .collect();
    assert_eq!(loads.len(), 2, "only the impure arg1 loads survive");
    let mul = body
        .insts()
        .iter()
        .find(|inst| inst.block == 1 && inst.op_enum() == Some(Op::Mul))
        .expect("the loop multiply survives");
    assert_eq!(mul.a, c10, "the multiply reads the forwarded value");
    let _ = &mut callees;
}

#[test]
fn cse_merges_duplicate_pure_insts_only() {
    // §2.4.3 names CSE/GVN third: a duplicate pure instruction is a Nop and
    // its uses read the first definition. Impure instructions — the two
    // arg1 loads — are never merged, however identical they look.
    let (body, callees) = pipeline_schedule();
    let mut body = body;
    let mut callees = callees;
    let (first, second) = duplicate_pair(&body);
    let merged = cse(&mut body);
    assert_eq!(merged, 1, "the fixture has one duplicate pure add");
    assert_eq!(verify(&body), Vec::new());
    let nops: Vec<&Inst> = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Nop))
        .collect();
    assert_eq!(nops.len(), 1, "the duplicate became the pipeline's one Nop");
    assert!(
        body.insts()
            .iter()
            .all(|inst| inst.a != second && inst.b != second),
        "the duplicate's uses read the canonical value instead"
    );
    let _ = first;
    let loads: Vec<&Inst> = body
        .insts()
        .iter()
        .filter(|inst| inst.op_enum() == Some(Op::Load))
        .collect();
    assert_eq!(loads.len(), 3, "the impure loads are untouched");
    let _ = &mut callees;
}

#[test]
fn licm_hoists_loop_invariant_pure_insts() {
    // §2.4.3 names LICM fourth: a pure instruction inside the back-edge
    // loop whose operands are all defined outside it moves to the top of
    // the loop header. The store stays — hoisting it would change how many
    // times it runs.
    let (body, callees) = pipeline_schedule();
    let mut body = body;
    let mut callees = callees;
    assert_eq!(inline(&mut body, &callees), 2);
    assert_eq!(mem2reg(&mut body), 1);
    let hoisted = licm(&mut body);
    assert_eq!(
        hoisted, 2,
        "the forwarded multiply and the add reading it are both invariant"
    );
    assert_eq!(verify(&body), Vec::new());

    // The hoisted multiply now sits at the top of the loop header block,
    // ahead of everything else that runs per iteration.
    let loop_start = body
        .insts()
        .iter()
        .position(|inst| inst.block == 1)
        .expect("the fixture has a loop body");
    let invariants: Vec<usize> = body
        .insts()
        .iter()
        .enumerate()
        .filter(|(_, inst)| matches!(inst.op_enum(), Some(Op::Add | Op::Mul)) && inst.block == 1)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        invariants,
        vec![loop_start, loop_start + 1],
        "the invariants lead the header"
    );
    let stores: Vec<usize> = body
        .insts()
        .iter()
        .enumerate()
        .filter(|(_, inst)| inst.block == 1 && inst.op_enum() == Some(Op::Store))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(stores.len(), 1, "the loop's one store still exists");
    assert!(
        stores.iter().all(|at| *at > loop_start),
        "the store still runs per iteration"
    );
    let _ = &mut callees;
}

#[test]
fn bce_removes_provably_in_bounds_checks() {
    // §2.4.3 names BCE last: a Check whose value and limit are constants
    // with value < limit cannot trap, so the check is a Nop.
    let (body, _callees) = pipeline_schedule();
    let mut body = body;
    let removed = bce(&mut body);
    assert_eq!(removed, 1, "Check(10, 100) cannot trap");
    assert_eq!(verify(&body), Vec::new());
    assert!(
        body.insts()
            .iter()
            .all(|inst| inst.op_enum() != Some(Op::Check)),
        "the provable check is gone"
    );
}

#[test]
fn the_pipeline_preserves_ssa_and_is_deterministic() {
    // §3.6 invariant 3: "Determinism: build twice → same bytes". The -O2
    // pipeline is a pure function of the body and the callee set: driven
    // twice it applies the same passes to the same effect, and SSA holds
    // after every step.
    let (body, callees) = pipeline_schedule();
    let first = drive_pipeline(&body, &callees);
    let second = drive_pipeline(&body, &callees);
    assert_eq!(first.applied, second.applied);
    assert_eq!(first.violations, Vec::new());

    // Every pass keeps the body verifiable as it runs.
    let mut stepped = body.clone();
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(inline(&mut stepped, &callees), 2);
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(mem2reg(&mut stepped), 1);
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(
        fold_consts(&mut stepped),
        0,
        "the fixture's Add/Mul are outside the fold families"
    );
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(cse(&mut stepped), 2, "the add pair and the spliced pair");
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(licm(&mut stepped), 2, "multiply, then the add reading it");
    assert_eq!(verify(&stepped), Vec::new());
    assert_eq!(bce(&mut stepped), 1);
    assert_eq!(verify(&stepped), Vec::new());
}

#[test]
fn the_wrong_order_and_skipped_pass_are_caught() {
    // §3.7 planted-bug controls: a pipeline that runs CSE before mem2reg —
    // not the plan's order — and one that drops BCE must both be caught.
    let planted = planted_wrong_order();
    assert_eq!(
        planted.violations,
        vec![PassViolation::WrongOrder],
        "the plan order is the contract"
    );

    let planted = planted_skipped_pass();
    assert_eq!(
        planted.violations,
        vec![PassViolation::UnappliedPass],
        "every plan-named pass must run"
    );

    let (body, callees) = pipeline_schedule();
    let honest = drive_pipeline(&body, &callees);
    assert_eq!(honest.violations, Vec::new());
}

#[test]
fn an_impure_merge_or_hoist_is_caught() {
    // §3.7 planted-bug controls: a CSE that merges two identical loads and
    // an LICM that hoists a store both change how many times an effect
    // runs; the oracle must catch both.
    let planted = planted_impure_merge();
    assert_eq!(
        planted.violations,
        vec![PassViolation::ImpureMerge],
        "loads are never merged"
    );

    let planted = planted_impure_hoist();
    assert_eq!(
        planted.violations,
        vec![PassViolation::ImpureHoist],
        "stores are never hoisted"
    );
}
