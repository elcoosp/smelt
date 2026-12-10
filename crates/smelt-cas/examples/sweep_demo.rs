//! `smelt watch` demo: the §2.1 history-lost full stat sweep (W29's
//! "history-lost full-sweep rule").
//!
//! Mirrors §2.1: "A watcher 'history lost' flag (event overflow/race) forces
//! a one-time full stat sweep (git racy-clean rule), then resumes." The demo
//! degrades a watcher over a hot file set (the state any host without a
//! kernel backend starts in), saves two files the events can never deliver,
//! and drives the sweep decision core over the stat pass — the remembered
//! state cannot explain the saves, so the sweep surfaces them, the
//! generation catches up, and a real backend that lost history resumes
//! delivering events again.

use std::fs;
use std::time::Duration;

use smelt_cas::{Key, SweepFile, Watcher, drive_sweep};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-cas-sweep-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let hot = dir.join("lib.rs");
    fs::write(&hot, b"fn a() {}\n")?;
    let fresh_file = dir.join("extra.rs");

    // The watcher: no kernel backend is available here (the demo forces the
    // honest degraded state), so the history is lost from the start and the
    // §2.1 sweep owns the delta.
    let mut watcher = Watcher::new()?;
    watcher.mark_history_lost();
    println!(
        "watcher: history lost = {} (the degraded backend serves no events)",
        watcher.history_lost()
    );

    // The remembered state: one stat (+ content key) per hot-set file, as
    // the last build's answer left it.
    let remembered = vec![(0, sweep_fact(&hot))];
    println!(
        "remembered: {} files, hot key {}",
        remembered.len(),
        Key::of(&fs::read(&hot)?)
    );

    // The saves: an edit under the same stat (the git racy-clean case —
    // same length, different bytes) and a brand-new file. No event can
    // deliver either.
    fs::write(&hot, b"fn a() { /* edit */ }\n")?;
    fs::write(&fresh_file, b"fn extra() {}\n")?;

    // The full stat sweep: the union of the remembered paths and the fresh
    // walk, decided by the cas core. Both saves surface; a real backend
    // that lost history would resume after the sweep.
    let walked = [sweep_fact(&hot), sweep_fact(&fresh_file)];
    let fresh: Vec<(usize, Option<SweepFile>)> = walked
        .iter()
        .enumerate()
        .map(|(id, fact)| (id, Some(*fact)))
        .collect();
    let report = drive_sweep(&remembered, &fresh, false);
    println!(
        "sweep: saves {:?} vanished {:?} clean {} stat_only {}",
        report.saves, report.vanished, report.clean, report.stat_only
    );
    assert_eq!(report.saves, [0, 1], "the sweep owns the delta");
    assert_eq!(report.vanished, Vec::<usize>::new(), "nothing vanished");
    watcher.resume_after_sweep();
    println!(
        "resumed: history lost = {} (§2.1: the sweep runs, then resumes)",
        watcher.history_lost()
    );
    watcher.poll(Duration::from_millis(50))?;

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

/// One file's sweep fact: its stat length and its content key.
fn sweep_fact(path: &std::path::Path) -> SweepFile {
    SweepFile {
        len: fs::metadata(path).map_or(0, |meta| meta.len()),
        key: fs::read(path).ok().map(|bytes| Key::of(&bytes)),
    }
}
