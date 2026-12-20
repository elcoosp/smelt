//! W49 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the CORPUS-RG
//! end-to-end BUILD + warm-edit measurement, quoted from the plan row:
//!
//! > "with W40/W41/W42/W47/W48 landed, the rg closure should BUILD
//! >  end-to-end. Run `xtask corpus rg` + `bounds --rg-dir` and record the
//! >  ruling as resolved (or name the next precise boundary). Then run the
//! >  W46 per-cycle warm-edit probe on CORPUS-RG (the launch-gate corpus)
//! >  and record the INV-12 row. Acceptance: CORPUS-RG builds cold; the
//! >  warm-edit per-cycle row recorded on CORPUS-RG; the §8 decode floor
//! >  honestly named."
//!
//! The legs drive the REAL binary edges (`cargo run -p xtask -- corpus rg`
//! then `xtask bounds --rg-dir`), never a simulation of them: the
//! materialization fetches ripgrep through the real git edge, the ruling
//! resolves the closure against the local cargo registry cache, and the
//! probe rides the W46 per-cycle protocol over the corpus the driver
//! builds cold. The network legs sit behind the `rg-net` feature so an
//! offline runner records an honest skip instead of a red; the full gate
//! runs `--all-features`.
//!
//! The offline legs pin the corpus-tier seams the rg shape exercises: the
//! members parser must read ripgrep's multiline `members` array, and the
//! probe's leaf on a receipt-carrying corpus is the root package's bin —
//! the only unit in CORPUS-RG's closure nothing depends on (every lib
//! member is consumed by the `grep` facade or the `rg` bin itself).

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use xtask::corpus::{RECEIPT_NAME, RG_PIN};

/// The §4.3 launch corpus's upstream, spelled by the plan: ripgrep at the
/// pinned revision (`crates/xtask/src/corpus.rs`'s `rg_source`).
#[cfg(feature = "rg-net")]
mod net {
    use super::*;
    // The net legs walk the materialized tree; the offline legs never
    // touch a path, so the import rides the feature-gated module.
    use std::path::{Path, PathBuf};

    /// The shared materialization: the first leg that needs it runs the
    /// real `xtask corpus rg` edge; the rest reuse the receipt-carrying
    /// dir (the materialization refuses a non-empty target).
    fn corpus_dir() -> &'static PathBuf {
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let dir =
                std::env::temp_dir().join(format!("smelt-w49-corpus-rg-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            run_xtask(&["corpus", "rg", "--out", &dir.display().to_string()])
                .expect("the corpus rg edge materializes");
            dir
        })
    }

    /// One real `xtask` invocation through the cargo edge: the binary the
    /// plan names, argv and all — never the library surface standing in.
    fn run_xtask(args: &[&str]) -> Result<String, String> {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("xtask lives two levels under the workspace root")
            .to_path_buf();
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let output = std::process::Command::new(&cargo)
            .arg("run")
            .args(["-q", "-p", "xtask", "--"])
            .args(args)
            .current_dir(&manifest)
            .output()
            .map_err(|error| format!("cargo run -p xtask -- {args:?}: {error}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "cargo run -p xtask -- {args:?} exited {}: {stderr} | {stdout}",
                output.status
            ));
        }
        Ok(stdout)
    }

    /// NOUN A, leg 1: `xtask corpus rg` materializes the pinned ripgrep
    /// revision through the real git edge and the real cargo fetch edge —
    /// the receipt carries the verified pin, the tree key, and the fetch
    /// outcome the ruling reads back.
    #[test]
    fn corpus_rg_materializes_the_pinned_revision_through_the_real_binary() {
        let dir = corpus_dir();
        let receipt = fs::read_to_string(dir.join(RECEIPT_NAME)).expect("the receipt lands");
        assert!(
            receipt.contains(&format!("\"pin\": \"{RG_PIN}\"")),
            "the receipt pins the exact revision: {receipt}"
        );
        assert!(
            receipt.contains(&format!("\"commit\": \"{RG_PIN}\"")),
            "the checkout verified against the pin: {receipt}"
        );
        assert!(
            receipt.contains("\"registry_fetch\": \"fetched\""),
            "the closure fetched through the real cargo edge: {receipt}"
        );
    }

    /// NOUN A, leg 2: `bounds --rg-dir` rules the closure through the real
    /// binary — the ruling names CORPUS-RG, the verified commit, and
    /// resolves the registry closure against the local cargo registry
    /// cache (or names the precise refusing package; it never fakes).
    #[test]
    fn bounds_rules_the_rg_closure_through_the_real_binary() {
        let dir = corpus_dir();
        let stdout = run_xtask(&[
            "bounds",
            "--rg-dir",
            &dir.display().to_string(),
            "--bench",
            "content_key",
        ])
        .expect("the bounds edge rules");
        let ruling = stdout
            .lines()
            .find(|line| line.starts_with("corpus CORPUS-RG: commit "))
            .expect("the CORPUS-RG status row prints")
            .to_owned();
        assert!(
            ruling.contains(&format!("commit {RG_PIN}")),
            "the ruling carries the verified commit: {ruling}"
        );
        assert!(
            ruling.contains("warm-edit resolved"),
            "the closure ruling resolves against the local cache: {ruling}"
        );
    }

    /// NOUN B: the W46 per-cycle warm-edit probe rides CORPUS-RG through
    /// the real binary — the corpus builds cold through real workers (the
    /// probe refuses anything less), every warm cycle rebuilds exactly the
    /// edited leaf unit, and the INV-12 row records the corpus label. The
    /// test shrinks the §4.3 protocol to 1 warmup + 2 reps; the recorded
    /// gate row runs the full 3 + 20.
    #[test]
    fn the_w46_warm_edit_probe_records_the_inv12_row_on_corpus_rg() {
        let dir = corpus_dir();
        let stdout = run_xtask(&[
            "bounds",
            "--rg-dir",
            &dir.display().to_string(),
            "--warm-edit",
            "--warm-corpus-dir",
            &dir.display().to_string(),
            "--warm-warmups",
            "1",
            "--warm-reps",
            "2",
            "--bench",
            "content_key",
        ])
        .expect("the warm-edit probe rides CORPUS-RG");
        let probe = stdout
            .lines()
            .find(|line| line.starts_with("probe: warm edit p50 "))
            .expect("the warm-edit reading prints")
            .to_owned();
        assert!(
            probe.contains("--corpus CORPUS-RG"),
            "the INV-12 row names the launch-gate corpus: {probe}"
        );
        assert!(
            probe.contains("1 units rebuilt"),
            "the warm cycles rebuild exactly the edited leaf unit: {probe}"
        );
    }
}

/// The offline seams the rg shape exercises, pinned without the network:
/// the members parser reads ripgrep's multiline array, and the probe's
/// leaf on a receipt-carrying corpus is the root package's bin target.
mod offline {
    use super::*;
    use xtask::bounds::{self, RG_CORPUS_NAME};
    use xtask::corpus::workspace_members;

    /// ripgrep's own workspace table, multiline exactly as the pinned
    /// checkout spells it — the shape the generated corpora never produce.
    const RG_WORKSPACE_MANIFEST: &str = "\
[package]\nname = \"ripgrep\"\nversion = \"14.1.1\"\n\n\
[[bin]]\nname = \"rg\"\npath = \"crates/core/main.rs\"\n\n\
[workspace]\n\
members = [\n\
  \"crates/globset\",\n\
  \"crates/grep\",\n\
  \"crates/cli\",\n\
  \"crates/matcher\",\n\
  \"crates/pcre2\",\n\
  \"crates/printer\",\n\
  \"crates/regex\",\n\
  \"crates/searcher\",\n\
  \"crates/ignore\",\n\
]\n";

    /// The members parser reads the multiline array cargo spells: the
    /// corpus-tier probe's corpus-dir branch locates the leaf from these
    /// members, and an empty parse silently mis-leaves the probe.
    #[test]
    fn the_members_parser_reads_a_multiline_workspace_array() {
        let members = workspace_members(RG_WORKSPACE_MANIFEST);
        assert_eq!(
            members,
            vec![
                "crates/globset",
                "crates/grep",
                "crates/cli",
                "crates/matcher",
                "crates/pcre2",
                "crates/printer",
                "crates/regex",
                "crates/searcher",
                "crates/ignore",
            ],
            "the multiline members array parses in written order"
        );
    }

    /// The receipt-carrying corpus's probe leaf: the root package's bin —
    /// its unit name and its declared source path. On CORPUS-RG every lib
    /// member has a dependent (the `grep` facade, the `rg` bin), so the
    /// bin is the only unit whose warm edit can hold INV-04's
    /// exactly-one-unit granularity.
    #[test]
    fn the_rg_probe_leaf_is_the_root_package_bin() {
        let dir = std::env::temp_dir().join(format!("smelt-w49-leaf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the synthetic corpus root lays out");
        fs::write(dir.join("Cargo.toml"), RG_WORKSPACE_MANIFEST).expect("the manifest writes");
        fs::write(
            dir.join(RECEIPT_NAME),
            format!(
                "{{\"registry_fetch\": \"fetched\", \"pin\": \"{RG_PIN}\", \
                 \"commit\": \"{RG_PIN}\", \"tree_key\": \"ab\", \"files\": 1}}\n"
            ),
        )
        .expect("the receipt writes");
        let leaf = bounds::rg_probe_leaf(&dir).expect("the leaf reads");
        let leaf = leaf.expect("the receipt names the leaf");
        assert_eq!(leaf.unit_name, "rg", "the leaf unit is the rg bin");
        assert_eq!(
            leaf.source_path.to_string_lossy(),
            "crates/core/main.rs",
            "the leaf edit lands on the bin's declared source"
        );
        // The corpus label the probe records rides the receipt, not a
        // member count: the launch-gate corpus is CORPUS-RG.
        assert_eq!(RG_CORPUS_NAME, "CORPUS-RG");
    }

    /// A corpus dir without the materialization receipt keeps the
    /// generated-corpus leaf path: no receipt, no rg-specific leaf.
    #[test]
    fn a_corpus_without_a_receipt_keeps_the_generated_leaf_path() {
        let dir = std::env::temp_dir().join(format!("smelt-w49-no-receipt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the plain corpus root lays out");
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"c000\", \"c001\"]\nresolver = \"2\"\n",
        )
        .expect("the manifest writes");
        let leaf = bounds::rg_probe_leaf(&dir).expect("the leaf reads");
        assert!(leaf.is_none(), "no receipt, no rg-specific leaf: {leaf:?}");
    }
}
