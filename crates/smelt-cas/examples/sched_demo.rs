//! `smelt-driver` scheduler demo: the two-phase FE/CG cascade, step by step.
//!
//! Mirrors §2.3.6: each crate is an FE node (front-end → metadata, P-cores)
//! and a CG node (codegen → ingots, E-cores); an edge gates `B.FE` on
//! `A.FE`, never on `A.CG`, so `A.CG` overlaps `B.FE`. The demo prints the
//! honest schedule of the 4-crate cascade, then re-runs it with the
//! forbidden edge and shows the oracle catching the lost overlap (§3.7).

use smelt_cas::{Phase, dag_schedule, drive_sched, node, planted_wrong_edge};

fn main() {
    let report = dag_schedule();
    println!("honest schedule of the 4-crate cascade 0 → {{1, 2}} → 3:");
    let mut steps: Vec<Vec<(bool, usize)>> = Vec::new();
    for run in &report.runs {
        let at = run.step;
        while steps.len() <= at {
            steps.push(Vec::new());
        }
        steps[at].push((run.class == smelt_cas::Class::P, run.node));
    }
    for (step, runs) in steps.iter().enumerate() {
        let mut named: Vec<String> = Vec::new();
        for &(is_p, node_id) in runs {
            let unit = node_id / 2;
            let phase = if node_id % 2 == 0 {
                Phase::Fe
            } else {
                Phase::Cg
            };
            named.push(format!(
                "{}{}@{}",
                if phase == Phase::Fe { "FE" } else { "CG" },
                unit,
                if is_p { "P" } else { "E" }
            ));
        }
        println!("  step {step}: {}", named.join(", "));
    }
    println!(
        "  makespan {}, violations {:?} — CG0 overlaps FE1/FE2 at step 1",
        report.makespan, report.violations
    );

    let planted = planted_wrong_edge();
    let fe1 = node(Phase::Fe, 1);
    let fe1_start = planted
        .runs
        .iter()
        .find(|run| run.node == fe1)
        .map_or(0, |run| run.step);
    println!(
        "planted (B.FE gated on A.CG): FE1 starts at step {fe1_start}, \
         makespan {}, caught {:?}",
        planted.makespan, planted.violations
    );

    let crashed = drive_sched(
        &[&[], &[0], &[0], &[1, 2]],
        &[node(Phase::Fe, 0)],
        false,
        false,
    );
    let fe0_runs: Vec<String> = crashed
        .runs
        .iter()
        .filter(|run| run.node == node(Phase::Fe, 0))
        .map(|run| {
            if run.crashed {
                format!("step {} (crashed, discarded)", run.step)
            } else {
                format!("step {} (re-run, committed)", run.step)
            }
        })
        .collect();
    println!(
        "crash recovery (§2.3.2): FE0 runs {}, violations {:?}",
        fe0_runs.join(" then "),
        crashed.violations
    );
}
