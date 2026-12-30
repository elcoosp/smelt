//! W46 NOUN B acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the FE
//! warm session's red-green reuse, quoted from the plan order:
//!
//! > "the FE warm session red-green reuses the incremental dep-graph so
//! >  only the edited body re-typecks"
//!
//! and from §2.3.5's own store contract (D-07):
//!
//! > "the session uses a RAM-backed directory … and the incremental
//! >  dep-graph a warm cycle's session loads is the one its predecessor
//! >  saved"
//!
//! The missing wiring this order lands: the §2.4.5 attempt ABORTS in
//! `codegen_crate`, and rustc saves the dep-graph only at the
//! end-of-session call (`TyCtxt::finish`) that a completed codegen makes —
//! so the attempt's graph died with every session, the plugin store
//! carried no `dep-graph.bin`, and a warm FE attempt re-typecked the
//! whole crate. The backend now saves at the codegen boundary (after the
//! queries, before any diagnostic — the save refuses a session that
//! carries errors). The evidence is rustc's own: the saved dep-graph and
//! query cache in the plugin store, and the warm edited cycle's FE
//! session wall — the red-green reuse only re-typecks the edited body
//! against the loaded graph, while a lost graph (the planted regression)
//! returns the wall to the full-re-typeck scale. The §8 decode floor
//! (R4's ~700 µs `CStore` decode) stays the honest residual: it is inside
//! stock rustc's metadata load and unremovable without the deleted fork.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_driver::{BuildReport, BuildRequest, BuildSession};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there (the `m2_sched_real` convention).
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The plugin dylib this workspace built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the other targets. Always
/// (re)built: cargo is a no-op when fresh.
fn plugin_dylib() -> PathBuf {
    let target = target_dir();
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-codegen"])
        .current_dir(root)
        .status()
        .expect("the plugin builds");
    assert!(built.success(), "the plugin dylib builds");
    plugin
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-driver-w46-redgreen-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The plan's covered-arm flags (§2.4.3's `-O0` tier): the FE attempts
/// emit, the covered gate closes the units, and the warm cycle's sessions
/// are FE sessions alone.
fn covered_flags() -> Vec<String> {
    vec!["-Cdebug-assertions=no".to_owned()]
}

/// How many leaf bodies `liba` carries: enough that a full re-typeck is
/// measurably more session wall than the red-green reuse of one edited
/// body against a loaded graph (the §4.1 breakdown's re-typeck term). The
/// W46 recording measured this arm pair at −50 % over walls ~144 µs·k —
/// on today's host the same fixture's walls sit ~4× lower, so the reuse
/// delta shrank INTO the ±15-20 ms noise band a shared 2-core sandbox
/// carries; the body count scales the re-typeck term (the reuse saves
/// every unchanged body's queries) while the noise stays absolute, so the
/// arm pair keeps a measurable margin the detector can read.
///
/// The 2026-12-15 gate debt: the flake-retirement session's proof (the
/// dedicated `session_wall_us` row) held at 768 bodies until the host's
/// noise floor shifted ~2× mid-session (72→150 ms walls) — the warm arm's
/// incremental load is memory-bandwidth-bound and inflates MORE than the
/// lost arm's pure typeck, so the ~16 ms structural margin (the 768-body
/// measurement: warm min 65.9 ms vs lost min 81.9 ms) flipped under the
/// gate shape's 3× contention and the isolated proof failed 2/3. The
/// estimator (the minimum, `min_of`) reads one-sided additive noise off
/// the signal, but a margin smaller than the noise band is not a signal
/// at all. The margin campaign measured the levers before choosing this
/// count (the stock-rustc scaling probes and the through-smelt runs ride
/// `gate0-logs/incr-scaling-probe.json`, `incr-probe2-per-file.json`,
/// `detector-measure-*.log`):
///
/// - growing the body count scales the `warm < lost` margin linearly
///   (~20-25 µs/body through smelt: 16.0 ms @768 → 151.3 ms @6144 →
///   257.2 ms @12288) — structural;
/// - the `warm < cold` margin does NOT scale: the warm session's
///   incremental load+save overhead grows ~28 µs/body (the stock probe's
///   no-change session), FASTER than the cold arm's parse+typeck adds —
///   beyond ~9k bodies the reuse session exceeds a fresh compile (the
///   12288-body run's own flip: warm min 1 571.3 ms vs cold min
///   1 535.0 ms) — the 3×-over-150 ms bar on THIS pair is structurally
///   unreachable at any count;
/// - the fixture shape is not the lever either: one module file per body
///   restores rustc's per-owner red-green in stock rustc (the warm edit
///   drops from ~29 µs/body above no-change to ~6), but through smelt the
///   VFS materializes the tree into EVERY session, so the lost arm's
///   re-parse advantage vanishes and the warm arm's load rides on top
///   (the 6144 per-file run: warm − cold min −18.9 ms) — rejected.
///
/// 6144 is the measured joint optimum: both margins positive and
/// structural (warm−cold min +42.4 ms, warm−lost min +151.3 ms — 2.7× and
/// 9.4× the 768-body configuration), the detector pair's margin reaching
/// the prior session's shifted 150 ms noise-floor scale while the
/// min-of-5 estimator holds. The chosen count, the measured margins, and
/// the noise-floor observation are recorded in this PR's body; the
/// detector's 5/5 isolated + 5/5 gate-shape proofs ride this count.
///
/// The reuse pair's 3×-concurrent fragility carries a NAMED NEXT BOUNDARY,
/// not a tuning prescription: either an engine-side warm-load reduction
/// (the memory-bandwidth-bound incremental load is the arm that inflates
/// under contention — the §2.3.5 D-07 session contract's own cost) or a
/// maintainer re-scope of the acceptance pair (the plan's `warm < cold`
/// pair is structurally contention-fragile at every feasible body count —
/// the campaign proves body-count growth CANNOT satisfy it: the
/// incremental load+save term outgrows the typeck it saves at ~9k bodies,
/// and under contention the ~40 ms isolated margin sits inside the
/// shifted noise band at every count measured). Neither lever is pulled
/// here; the assertions stay binding and the estimator untouched.
const LEAF_BODIES: usize = 6144;

/// The number of paired fresh lineages per timing arm (W113). Nine
/// lineages give the paired median room to absorb a heavily loaded host's
/// contention spikes: the old four-of-five wins gate failed on macOS CI
/// at three of five after two warm samples caught a spike, while the
/// structural signal (warm ~20 % below lost) survived in the median. The
/// minimum stays the printed one-sided-noise estimator; the detector
/// reads the paired median saving.
const LINEAGES: usize = 9;

/// The paired median saving must reach at least this share of the
/// baseline's median window. The measured reuse delta is ~20 % of the
/// lost arm, so a 10 % floor keeps the regression's teeth: a planted
/// lost-graph regression (reuse back at full-re-typeck scale) has a
/// median saving near zero and fails reliably, while contention noise on
/// a minority of pairs cannot move the median.
const REUSE_MARGIN_PERCENT: i128 = 10;

/// The fixture: two members, `libb` depending on `liba`. `liba` carries
/// `LEAF_BODIES` small leaf bodies plus the `anchor`/`doubled` pair the
/// covered-arm precedent uses; the edit that reddens one body changes
/// `anchor`'s constant only.
fn write_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("liba/src")).expect("liba creates");
    fs::create_dir_all(dir.join("libb/src")).expect("libb creates");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"liba\", \"libb\"]\nresolver = \"2\"\n",
    )
    .expect("the workspace manifest writes");
    fs::write(
        dir.join("Cargo.lock"),
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual \
         editing.\nversion = 4\n\n[[package]]\nname = \"liba\"\nversion = \"0.1.0\"\n\n\
         [[package]]\nname = \"libb\"\nversion = \"0.1.0\"\ndependencies = [\n \"liba\",\n]\n",
    )
    .expect("the lock writes");
    fs::write(
        dir.join("liba/Cargo.toml"),
        "[package]\nname = \"liba\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("the liba manifest writes");
    fs::write(
        dir.join("libb/Cargo.toml"),
        "[package]\nname = \"libb\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nliba = { path = \"../liba\" }\n",
    )
    .expect("the libb manifest writes");
    let mut liba = String::new();
    for index in 0..LEAF_BODIES {
        liba.push_str("pub fn leaf_");
        liba.push_str(index.to_string().as_str());
        liba.push_str("() -> u32 {\n    ");
        liba.push_str(index.to_string().as_str());
        liba.push_str("\n}\n\n");
    }
    liba.push_str("pub fn anchor() -> i32 {\n    17\n}\n");
    fs::write(dir.join("liba/src/lib.rs"), liba).expect("the liba source writes");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n",
    )
    .expect("the libb source writes");
}

/// The one-body edit: `anchor`'s constant moves (same items, same
/// signatures — the red-green decision's own shape). Each call moves the
/// constant one step further, so every arm's edit is a fresh one.
fn edit_anchor(dir: &Path) {
    let path = dir.join("liba/src/lib.rs");
    let source = fs::read_to_string(&path).expect("the liba source reads");
    let marker = "pub fn anchor() -> i32 {\n    ";
    let start = source.find(marker).expect("the anchor body's shape holds") + marker.len();
    let digits = source[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    let current: u32 = digits.parse().expect("the anchor constant parses");
    let replacement = format!("{marker}{next}\n}}", next = current + 1);
    let from = format!("{marker}{digits}\n}}");
    fs::write(&path, source.replacen(&from, &replacement, 1)).expect("the edit writes");
}

/// The regression arm's fresh edit (a second body move).
fn edit_anchor_again(dir: &Path) {
    edit_anchor(dir);
}

/// The MINIMUM of one arm's samples over the fresh lineages. The wall
/// signals carry one-sided ADDITIVE contention noise — the full run's
/// parallel leg inflates a session (the warm arm's incremental load is
/// memory-bandwidth-bound) and never shrinks it — so the minimum is the
/// honest estimator for the printed rows. W72: the detector reads the
/// dispatch→commit window row (the signal the CI samples showed
/// separating: warm ~179 ms vs cold ~225 ms while the session-wall row
/// read ~452 vs ~449 ms under the same load). The session wall stays
/// printed beside the window as dev-class context.
fn min_of(samples: &[u64]) -> u64 {
    samples.iter().copied().min().expect("lineages ride")
}

/// The upper median of one arm's samples (odd lineage counts).
fn median_of(samples: &[u64]) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// The number of paired fresh lineages where the reuse arm's window sits
/// below its baseline arm's. Both arms share a lineage, so the host's
/// one-sided contention noise cancels within each pair; printed beside
/// the median so a regression report shows both shapes.
fn paired_wins(arm: &[u64], baseline: &[u64]) -> usize {
    arm.iter()
        .zip(baseline.iter())
        .filter(|(arm, baseline)| arm < baseline)
        .count()
}

/// The median paired saving of the reuse arm over its baseline (negative
/// when reuse is slower). Pairing lets the host's contention noise cancel
/// within a lineage and the median makes a minority of spiked pairs
/// irrelevant.
fn median_paired_saving(reuse: &[u64], baseline: &[u64]) -> i128 {
    let mut savings: Vec<i128> = reuse
        .iter()
        .zip(baseline.iter())
        .map(|(reuse, baseline)| i128::from(*baseline) - i128::from(*reuse))
        .collect();
    savings.sort_unstable();
    savings[savings.len() / 2]
}

/// The reuse detector's verdict: the paired median saving reaches the
/// stated margin (10 % of the baseline's median window). W113 replaced
/// the four-of-five wins gate after macOS CI reported three of five: two
/// spiked warm samples can flip a wins count but cannot move a nine-pair
/// median whose other seven carry the structural ~20 % delta. A real
/// regression (reuse back to full-re-typeck scale) has a median saving
/// near zero and still fails; a degraded reuse saving less than the
/// margin also fails. The control test
/// `the_timing_detector_tolerates_noise_and_keeps_its_teeth` pins both
/// sides.
fn reuse_detector_fires(reuse: &[u64], baseline: &[u64]) -> bool {
    assert_eq!(
        reuse.len(),
        baseline.len(),
        "paired lineages have one baseline each"
    );
    let margin = i128::from(median_of(baseline)) * REUSE_MARGIN_PERCENT / 100;
    median_paired_saving(reuse, baseline) >= margin
}

fn request(dir: &Path, plugin: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: Some(plugin.to_path_buf()),
        flags: covered_flags(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// The plugin store's dep-graph work products for one unit: the
/// dep-graph and the query cache rustc saves at the end of a session,
/// PUBLISHED in the `-final` session directory — the files a red-green
/// successor's `find_source_directory` loads. An unpublished `-working`
/// save is invisible to the successor and counts for nothing.
fn dep_graph_artifacts(root: &Path, unit: &str) -> Vec<PathBuf> {
    let plugin_store = smelt_driver::incremental_root(root).join("plugin");
    let mut found = Vec::new();
    let Ok(crate_dirs) = fs::read_dir(&plugin_store) else {
        return found;
    };
    for crate_dir in crate_dirs.flatten() {
        if !crate_dir.file_name().to_string_lossy().starts_with(unit) {
            continue;
        }
        for session_dir in crate_dir.path().read_dir().into_iter().flatten().flatten() {
            if !session_dir
                .file_name()
                .to_string_lossy()
                .ends_with("-final")
            {
                continue;
            }
            for artifact in ["dep-graph.bin", "query-cache.bin"] {
                let path = session_dir.path().join(artifact);
                if path.is_file() {
                    found.push(path);
                }
            }
        }
    }
    found
}

/// The unit's FE window in one cycle: dispatch → committed metadata, the
/// window the coordinator observes of the attempt's process (§2.3.6).
/// W72: this is the detector's row — the CI samples showed it carrying
/// the red-green signal (warm ~179 ms vs cold ~225 ms) while the
/// session-wall row read essentially equal under the same load. Both
/// stay printed; the comparison reads this window.
fn fe_window_us(report: &BuildReport, unit_name: &str) -> u64 {
    let run = report
        .trace
        .runs
        .iter()
        .find(|run| run.phase == smelt_cas::Phase::Fe && run.dispatched && run.name == unit_name)
        .expect("the cycle dispatched the unit's FE attempt");
    run.commit_us.saturating_sub(run.start_us)
}

/// The unit's OWN session wall in one cycle: the `compiler_entrypoint`
/// call the node's worker reported (`SchedRun::session_wall_us`). It
/// splits the pool pickup / pipe / respawn terms out of the window, but
/// on the 2-core runners its warm/cold pair alternated (W72), so it
/// stays printed as dev-class context beside the detector's window row.
fn fe_session_wall_us(report: &BuildReport, unit_name: &str) -> u64 {
    let run = report
        .trace
        .runs
        .iter()
        .find(|run| run.phase == smelt_cas::Phase::Fe && run.dispatched && run.name == unit_name)
        .expect("the cycle dispatched the unit's FE attempt");
    run.session_wall_us
        .expect("the dispatched FE node reports its own session wall")
}

/// The INV-12 tuple context every measured claim in this file rides (dev
/// class gates nothing). Both rows print: the dispatch→commit window the
/// detector reads and the worker's own session wall beside it.
fn print_inv12(context: &str, session_wall_us: u64, window_us: u64) {
    println!(
        "W46 FE red-green record ({context}): session wall {session_wall_us} µs (the \
         dedicated row) | dispatch→commit window {window_us} µs | commit {} | runner \
         class dev (2-core linux-x86_64 sandbox) | fixture two-crate, {LEAF_BODIES}+1 bodies \
         | command cargo test -p smelt-driver --test m9_fe_red_green_reuse | plan target: \
         the §4.1 ~1.75 ms order, the §8 decode floor the honest residual — dev-class \
         numbers gate nothing (INV-12)",
        option_env!("SMELT_GIT_COMMIT").unwrap_or("local (uncommitted)")
    );
}

/// The save leg: the covered FE attempt's incremental dep-graph outlives
/// the session — the plugin store carries `dep-graph.bin` and the query
/// cache for both units, the files the next session's red-green decision
/// loads.
#[test]
fn the_covered_fe_attempt_saves_the_incremental_dep_graph() {
    let plugin = plugin_dylib();
    let dir = scratch("save");
    write_fixture(&dir);

    let report = run_build_once(&dir, &plugin);
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "the cold build compiles every unit"
    );
    for name in ["liba", "libb"] {
        let artifacts = dep_graph_artifacts(&dir, name);
        assert_eq!(
            artifacts.len(),
            2,
            "the plugin store carries the dep-graph and the query cache for {name}: \
             {artifacts:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The reuse leg: the warm edited cycle's FE session re-opens the graph
/// its predecessor saved and re-typecks only the edited body — the FE
/// dispatch→commit window (the coordinator's measured row) drops against
/// the cold arm's full re-typeck (W72 moved the gate from the session-wall
/// row — whose warm/cold pair alternated on the 2-core runners — to the
/// window row, the signal that separated there: warm ~179 ms vs cold
/// ~225 ms while the same run's session walls read ~452 vs ~449 ms; W113
/// gates on the paired median saving clearing the stated margin over
/// nine lineages), and exactly one unit
/// rebuilds (INV-04). The session wall stays printed as dev-class context
/// beside the window. Each sample rides its OWN graph lineage (a fresh
/// root: cold cycle → edit → warm cycle) — the W46 acceptance's shape.
/// Successive edits on ONE session accumulate the incremental state (each
/// cycle re-saves a grown query cache the next loads), so a
/// lineage-per-sample arm is the honest measurement; a growing-arm
/// statistic would measure the accumulation, not the reuse.
#[test]
fn the_warm_edited_fe_session_re_typecks_only_the_edited_body() {
    let plugin = plugin_dylib();
    let mut cold_samples = [0_u64; LINEAGES];
    let mut warm_samples = [0_u64; LINEAGES];
    for (index, (cold, warm)) in cold_samples
        .iter_mut()
        .zip(warm_samples.iter_mut())
        .enumerate()
    {
        let root = scratch(&format!("arm-{index}"));
        write_fixture(&root);
        let mut session =
            BuildSession::begin(&request(&root, &plugin)).expect("the resident session opens");
        let cold_cycle = session
            .build(&request(&root, &plugin))
            .expect("the cold cycle");
        *cold = fe_window_us(&cold_cycle, "liba");
        let cold_session_wall = fe_session_wall_us(&cold_cycle, "liba");
        print_inv12(
            &format!("the cold full-re-typeck arm (sample {index})"),
            cold_session_wall,
            *cold,
        );
        edit_anchor(&root);
        let warm_cycle = session
            .build(&request(&root, &plugin))
            .expect("the warm cycle");
        *warm = fe_window_us(&warm_cycle, "liba");
        let warm_session_wall = fe_session_wall_us(&warm_cycle, "liba");
        print_inv12(
            &format!("the warm red-green arm (sample {index})"),
            warm_session_wall,
            *warm,
        );
        let rebuilt: Vec<&str> = warm_cycle
            .units
            .iter()
            .filter(|unit| unit.rebuilt)
            .map(|unit| unit.name.as_str())
            .collect();
        assert_eq!(
            rebuilt,
            vec!["liba", "libb"],
            "the edited unit rebuilds and its consumer follows the moved metadata (the          recorded reads name the dep's committed .rmeta key, which a body edit moves):          {rebuilt:?}"
        );
        let saved = dep_graph_artifacts(&root, "liba");
        assert!(
            saved.len() >= 4,
            "the cold and warm attempts each re-save and re-publish their dep-graphs          (the sessions accumulate one published directory each): {saved:?}"
        );
        session.shutdown().expect("the session shuts down");
        let _ = fs::remove_dir_all(&root);
    }
    let (cold_window, warm_window) = (min_of(&cold_samples), min_of(&warm_samples));
    let wins = paired_wins(&warm_samples, &cold_samples);
    let saving = median_paired_saving(&warm_samples, &cold_samples);
    let margin = i128::from(median_of(&cold_samples)) * REUSE_MARGIN_PERCENT / 100;
    assert!(
        reuse_detector_fires(&warm_samples, &cold_samples),
        "the red-green reuse's paired median saving clears the {REUSE_MARGIN_PERCENT} % \
         margin over the cold full-re-typeck arm (the real signal row the coordinator \
         observes; the session-wall row stays printed as dev-class context): median \
         saving {saving} µs vs required margin {margin} µs (wins {wins}/{LINEAGES}, min \
         warm {warm_window} µs vs min cold {cold_window} µs; samples cold \
         {cold_samples:?} warm {warm_samples:?})"
    );
}

/// The planted regression control: a lost dep-graph (the store deleted
/// under the warm cycle — the pre-W46 shape) returns the FE
/// dispatch→commit window to the full-re-typeck scale, measurably above
/// the red-green arm. The detector this file pins: the reuse arm's paired
/// median saving over the lost arm must clear the stated 10 % margin over
/// nine lineages, so a regression to whole-crate re-typecks fires it. The
/// arms read the same window row the reuse leg gates on (W72 — the
/// session-wall pair alternated on the 2-core runners, the window
/// separated warm ~179 ms vs cold ~225 ms) and compare the paired fresh
/// lineages (see `reuse_detector_fires`). Each sample rides its OWN
/// lineage (fresh root: cold →
/// edit → warm [the reuse sample] → store deleted → edit → lost [the
/// regression sample]), the same shape the single-pair acceptance
/// measured.
#[test]
fn the_lost_dep_graph_regression_is_detected() {
    let plugin = plugin_dylib();
    let mut warm_samples = [0_u64; LINEAGES];
    let mut lost_samples = [0_u64; LINEAGES];
    let mut cold_samples = [0_u64; LINEAGES];
    for (index, ((warm, lost), cold)) in warm_samples
        .iter_mut()
        .zip(lost_samples.iter_mut())
        .zip(cold_samples.iter_mut())
        .enumerate()
    {
        let root = scratch(&format!("regression-{index}"));
        write_fixture(&root);
        let mut session =
            BuildSession::begin(&request(&root, &plugin)).expect("the resident session opens");
        let cold_cycle = session
            .build(&request(&root, &plugin))
            .expect("the cold cycle");
        *cold = fe_window_us(&cold_cycle, "liba");
        edit_anchor(&root);
        let warm_cycle = session
            .build(&request(&root, &plugin))
            .expect("the warm cycle");
        *warm = fe_window_us(&warm_cycle, "liba");
        print_inv12(
            &format!("the warm red-green arm (sample {index})"),
            fe_session_wall_us(&warm_cycle, "liba"),
            *warm,
        );
        // The planted regression: the graph is gone and a further edit
        // re-dispatches the attempt — the next session re-typecks the whole
        // crate, the pre-W46 shape.
        let plugin_store = smelt_driver::incremental_root(&root).join("plugin");
        fs::remove_dir_all(&plugin_store).expect("the plugin store deletes");
        edit_anchor_again(&root);
        let lost_cycle = session
            .build(&request(&root, &plugin))
            .expect("the lost cycle");
        *lost = fe_window_us(&lost_cycle, "liba");
        print_inv12(
            &format!("the lost-graph regression arm (sample {index})"),
            fe_session_wall_us(&lost_cycle, "liba"),
            *lost,
        );
        session.shutdown().expect("the session shuts down");
        let _ = fs::remove_dir_all(&root);
    }
    let (warm_window, lost_window) = (min_of(&warm_samples), min_of(&lost_samples));
    let cold_window = min_of(&cold_samples);
    let wins = paired_wins(&warm_samples, &lost_samples);
    let saving = median_paired_saving(&warm_samples, &lost_samples);
    let margin = i128::from(median_of(&lost_samples)) * REUSE_MARGIN_PERCENT / 100;
    assert!(
        reuse_detector_fires(&warm_samples, &lost_samples),
        "the detector fires: the red-green arm's paired median saving over the \
         lost-graph arm clears the {REUSE_MARGIN_PERCENT} % margin (median saving {saving} \
         µs vs required margin {margin} µs; wins {wins}/{LINEAGES}; min warm \
         {warm_window} µs vs min lost {lost_window} µs; samples warm {warm_samples:?} \
         lost {lost_samples:?})"
    );
    assert!(
        median_of(&lost_samples) * 4 >= median_of(&cold_samples) * 3,
        "the lost arm returns to the full-re-typeck scale (median lost {} µs vs median \
         cold {} µs; min lost {lost_window} µs vs min cold {cold_window} µs)",
        median_of(&lost_samples),
        median_of(&cold_samples)
    );
}

/// The deterministic control for the detector: a simulated noisy host
/// (four of nine warm samples spiked) still fires on the structural
/// saving, while a planted regression (reuse back at full-re-typeck
/// scale), a degraded reuse below the stated margin, and ties all fail.
/// This pins the teeth without depending on host timing.
#[test]
fn the_timing_detector_tolerates_noise_and_keeps_its_teeth() {
    let baseline = [225, 228, 224, 230, 222, 227, 226, 229, 223];
    let noisy_reuse = [178, 420, 181, 380, 179, 450, 182, 176, 300];
    assert!(
        reuse_detector_fires(&noisy_reuse, &baseline),
        "four spiked warm samples still leave a median saving above the margin"
    );
    assert_eq!(
        paired_wins(&noisy_reuse, &baseline),
        5,
        "the simulated sample set reproduces a minority-wins noisy host"
    );
    let regression = [224, 231, 226, 229, 223, 228, 227, 225, 226];
    assert!(
        !reuse_detector_fires(&regression, &baseline),
        "a lost-graph regression at full-re-typeck scale must fail"
    );
    let weak_reuse = [218, 221, 217, 223, 216, 220, 219, 222, 218];
    assert!(
        !reuse_detector_fires(&weak_reuse, &baseline),
        "a reuse saving below the stated margin must fail"
    );
    assert!(
        !reuse_detector_fires(&baseline, &baseline),
        "ties are not wins"
    );
}

/// One one-shot build through the real driver (the same seam
/// `run_build` rides).
fn run_build_once(dir: &Path, plugin: &Path) -> BuildReport {
    smelt_driver::run_build(&request(dir, plugin)).expect("the build succeeds")
}
