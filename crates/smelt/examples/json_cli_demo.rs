//! The §2.1 CLI contract's `--json` seam demo: one schema'd JSON object
//! per `du` invocation, the `schema/cli.v1.json` drift check, and the
//! planted-bug control that proves the check has teeth.
//!
//! §2.1, the contract sentence this demo exercises:
//!
//! > "`--json` on `du`/`why`/`build` emits one JSON object (schema in
//! >  `schema/cli.v1.json`, drift-checked like the protocol schema)."
//!
//! The walk builds a scratch tree with a hardlinked clone (one blob, two
//! paths — the "counts shared clones ONCE" half of §1.4's du sentence),
//! renders the same answer twice — `DuReport::to_text` and
//! [`smelt::json::du_object`] — validates the JSON object against the
//! embedded schema (`smelt::json::SCHEMA_TEXT`, byte-identical to the
//! repo's `schema/cli.v1.json`), then mutates the object with an extra
//! field and shows the schema refusing it (§3.7's planted control).
//!
//! Pass a directory to account a real tree instead:
//!
//! ```sh
//! cargo run -p smelt --example json_cli_demo [dir]
//! ```

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this example
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;

use smelt::cli::{self, Command};
use smelt::du::DuReport;
use smelt::json::{JsonValue, SCHEMA_TEXT, Schema};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Mirror the binary's argv (`smelt du --json [dir]`): the example
    // inserts the command name ahead of whatever the user passed.
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    argv.push(std::env::args_os().next().unwrap_or_default());
    argv.push(std::ffi::OsString::from("du"));
    argv.push(std::ffi::OsString::from("--json"));
    argv.extend(std::env::args_os().skip(1));
    let (dir, json) = match cli::parse(&argv) {
        Ok(Command::Du { dir, json }) => (dir, json),
        Ok(_) | Err(cli::ParseError::NoCommand) => (std::env::current_dir()?, false),
        Err(error) => {
            // §2.1: a `--json` the contract does not admit is a usage
            // mistake — exit 2 at the edge; the demo explains and stops.
            eprintln!("error: {error}");
            return Ok(());
        }
    };
    if !json {
        println!("# the demo always runs the §2.1 --json surface");
    }

    let report = if dir.as_os_str() == "." || !dir.exists() {
        let dir = std::env::temp_dir().join(format!("smelt-demo-json-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        // One blob and a hardlinked clone: two paths, one storage claim.
        let body = vec![0x5A_u8; 64 * 1024];
        fs::write(dir.join("artifact"), &body)?;
        fs::hard_link(dir.join("artifact"), dir.join("clone"))?;
        DuReport::new(&dir)?
    } else {
        DuReport::new(&dir)?
    };

    // The two answers the contract admits: the text report and the one
    // JSON object — same numbers, two surfaces.
    println!("text answer:");
    print!("{}", report.to_text());
    let object = report.to_json();
    println!("\n--json answer (one object):");
    println!("{object}");

    // The drift check: the object validates against the embedded
    // schema/cli.v1.json — the file the contract names.
    let schema = Schema::parse(SCHEMA_TEXT)?;
    schema
        .validate(&object, "du")
        .expect("the emitted du object validates against cli.v1");
    println!(
        "\nschema: cli.v1 v{} — the du object validates (fields: {})",
        schema.version,
        schema.command("du").map_or(0, |shape| shape.fields.len()),
    );

    // The planted control (§3.7): the same object with one extra field is
    // drift, and the schema must refuse it — the check has teeth.
    let mut drifted = object.clone();
    if let JsonValue::Object(fields) = &mut drifted {
        fields.push(("budget_us".to_owned(), JsonValue::Uint(1)));
    }
    match schema.validate(&drifted, "du") {
        Ok(()) => panic!("the drift control must fail: an extra field validated"),
        Err(error) => println!("drift control: refused — {error}"),
    }
    Ok(())
}
