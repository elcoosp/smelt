//! The `smelt json` bench: the §2.1 CLI contract's `--json` surface at
//! scale.
//!
//! Run with `cargo bench` or `cargo test --benches`. Three measurements,
//! one per surface piece this seam adds:
//!
//! * the **writer** — render the three emitters' objects
//!   ([`smelt::json::du_object`], [`smelt::json::why_object`],
//!   [`smelt::json::build_object`]) into their byte-deterministic text at
//!   report scale: a `du` object over a 100,000-file tree, a `why` object
//!   over 500 units each diffing 10 digests in one changed group, and a
//!   `build` object over 500 unit rows;
//! * the **parser** — read each rendered object back (the round trip the
//!   drift check runs on);
//! * the **validator** — [`smelt::json::Schema::validate`] each parsed
//!   object against the embedded `schema/cli.v1.json`.
//!
//! §4.1 assigns no numeric budget to the CLI contract's JSON surface (the
//! table's rows are build-path microseconds; the command answer renders
//! once per invocation), so nothing is compared against a target — the
//! numbers are recorded, INV-12-style, with the scale they were measured
//! at. The honest drive must stay clean: every rendered object parses
//! back and validates, so `cargo test --benches` is green only when the
//! schema still has teeth.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this bench
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use smelt::du::DuReport;
use smelt::json::{JsonValue, SCHEMA_TEXT, Schema, build_object, du_object, why_object};
use smelt_cas::{Group, Key, ReadList, Usage, explain};
use smelt_driver::{BuildReport, SchedTrace, UnitOutcome, UnitWhy, WhySummary};

/// The `du` object's scale: a 100,000-file tree's accounting.
const DU_FILES: u64 = 100_000;
/// The `why` object's scale: 500 units in the latest generation.
const WHY_UNITS: usize = 500;
/// Each `why` unit's changed group carries 10 digests.
const WHY_DIGESTS: usize = 10;
/// The `build` object's scale: 500 unit rows.
const BUILD_UNITS: usize = 500;

fn main() {
    let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");

    du_bench(&schema);
    why_bench(&schema);
    build_bench(&schema);

    println!(
        "scales: du {DU_FILES} files; why {WHY_UNITS} units × {WHY_DIGESTS} digests; build {BUILD_UNITS} units (INV-12: no §4.1 budget — recorded, not judged)"
    );
}

/// One rendered, parsed-back, validated `du` object at tree scale.
fn du_bench(schema: &Schema) {
    let report = DuReport {
        dir: PathBuf::from("target"),
        usage: Usage {
            logical: DU_FILES * 8192,
            on_disk: DU_FILES * 4096,
            shared: DU_FILES * 4096,
            file_count: DU_FILES,
            shared_extents: DU_FILES * 4096,
            sparse: 0,
        },
    };
    let start = Instant::now();
    let rendered = du_object(black_box(&report)).to_string();
    let render = start.elapsed();

    let start = Instant::now();
    let parsed = JsonValue::parse(black_box(&rendered)).expect("du object parses");
    let parse = start.elapsed();
    schema.validate(&parsed, "du").expect("du object validates");
    println!(
        "du: render {} µs / parse {} µs / validate {} µs — {} bytes ({DU_FILES}-file tree)",
        render.as_micros(),
        parse.as_micros(),
        validate_us(schema, &parsed, "du"),
        rendered.len(),
    );
}

/// One rendered, parsed-back, validated `why` object at unit scale: the
/// changed groups' digest lists come from the real `explain` core.
fn why_bench(schema: &Schema) {
    let mut units = Vec::with_capacity(WHY_UNITS);
    for index in 0..WHY_UNITS {
        let mut prior = ReadList::new();
        let mut current = ReadList::new();
        for digest in 0..WHY_DIGESTS {
            let key = Key::of(format!("unit {index} source {digest}").as_bytes());
            prior.push(Group::Source, key);
            current.push(
                Group::Source,
                Key::of(format!("unit {index} v2 {digest}").as_bytes()),
            );
        }
        units.push(UnitWhy {
            package: format!("crate-{index}"),
            name: format!("lib-{index}"),
            unit_key: Key::of(format!("unit {index}").as_bytes()),
            rebuilt: true,
            report: explain(&prior, &current),
        });
    }
    let summary = WhySummary { units };

    let start = Instant::now();
    let rendered =
        why_object(black_box(&PathBuf::from(".")), black_box(&summary), None).to_string();
    let render = start.elapsed();

    let start = Instant::now();
    let parsed = JsonValue::parse(black_box(&rendered)).expect("why object parses");
    let parse = start.elapsed();
    schema
        .validate(&parsed, "why")
        .expect("why object validates");
    println!(
        "why: render {} µs / parse {} µs / validate {} µs — {} bytes ({WHY_UNITS} units × {WHY_DIGESTS} digests)",
        render.as_micros(),
        parse.as_micros(),
        validate_us(schema, &parsed, "why"),
        rendered.len(),
    );
}

/// One rendered, parsed-back, validated `build` object at unit-row scale.
fn build_bench(schema: &Schema) {
    let units = (0..BUILD_UNITS)
        .map(|index| UnitOutcome {
            package: format!("crate-{index}"),
            name: format!("lib-{index}"),
            profile: smelt_cas::Profile::Dev,
            kind: smelt_cas::TargetKind::Lib,
            rlib: PathBuf::from(format!("target/smelt/out/lib-{index}.rlib")),
            output_key: Key::of(format!("out {index}").as_bytes()),
            rebuilt: index % 2 == 0,
        })
        .collect();
    let report = BuildReport {
        generation: 7,
        trace: SchedTrace::default(),
        already_built: false,
        units,
        build_scripts: Vec::new(),
        proc_macros: Vec::new(),
        phases: Vec::new(),
    };

    let start = Instant::now();
    let rendered = build_object(black_box(&PathBuf::from(".")), black_box(&report)).to_string();
    let render = start.elapsed();

    let start = Instant::now();
    let parsed = JsonValue::parse(black_box(&rendered)).expect("build object parses");
    let parse = start.elapsed();
    schema
        .validate(&parsed, "build")
        .expect("build object validates");
    println!(
        "build: render {} µs / parse {} µs / validate {} µs — {} bytes ({BUILD_UNITS} units)",
        render.as_micros(),
        parse.as_micros(),
        validate_us(schema, &parsed, "build"),
        rendered.len(),
    );
}

/// The validation cost, measured separately from the parse it guards.
fn validate_us(schema: &Schema, parsed: &smelt::json::JsonValue, command: &str) -> u128 {
    let start = Instant::now();
    for _ in 0..1000 {
        schema
            .validate(black_box(parsed), command)
            .expect("validation stays clean");
    }
    start.elapsed().as_micros() / 1000
}
