//! `smelt du` command demo: the CLI surface reporting §1.4 accounting.
//!
//! The walk itself is `smelt-cas`'s `du_demo`; this example exercises the
//! command layer around it — argv parsing (`smelt::cli::parse`) and the
//! exact report text the binary prints (`smelt::DuReport::to_text`) — over
//! a scratch tree with a hardlinked clone, so the "counts shared clones
//! ONCE" half of the plan sentence is visible in one run. Pass a directory
//! to account a real tree instead:
//!
//! ```sh
//! cargo run -p smelt --example du_command_demo [dir]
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Mirror the binary's argv (`smelt du [dir]`): the example inserts the
    // command name ahead of whatever the user passed, then parses. Absent
    // dir means `.` — the demo tree here, the working tree for the binary.
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    argv.push(std::env::args_os().next().unwrap_or_default());
    argv.push(std::ffi::OsString::from("du"));
    argv.extend(std::env::args_os().skip(1));
    let dir = match cli::parse(&argv) {
        Ok(Command::Du { dir, .. }) => dir,
        Ok(_) | Err(cli::ParseError::NoCommand) => std::env::current_dir()?,
        Err(error) => {
            eprintln!("error: {error}");
            return Ok(());
        }
    };
    let demo = dir.as_os_str() == "." || !dir.exists();
    if demo {
        println!("# no dir given: building a demo tree with a shared clone\n");
    }

    let report = if demo {
        let dir = std::env::temp_dir().join(format!("smelt-demo-du-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        // One blob and a hardlinked clone: two paths, one storage claim.
        let body = vec![0x5A_u8; 64 * 1024];
        fs::write(dir.join("artifact"), &body)?;
        fs::hard_link(dir.join("artifact"), dir.join("clone"))?;
        let report = DuReport::new(&dir)?;
        println!("{}", report.to_text());
        let _ = fs::remove_dir_all(&dir);
        report
    } else {
        let report = DuReport::new(&dir)?;
        print!("{}", report.to_text());
        report
    };
    println!(
        "# decomposition check: sparse {} + shared extents {} == shared {}",
        report.usage.sparse, report.usage.shared_extents, report.usage.shared
    );
    Ok(())
}
