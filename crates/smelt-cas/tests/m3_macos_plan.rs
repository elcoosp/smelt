//! W18 acceptance, host-neutral half (`docs/ARCHITECTURE.md` §5, Phase P3):
//!
//! > "**W18 · macOS `mach_vm_remap` + signing/entitlements · L · deps: W16 ·
//! >  NOT-STARTED.**
//! >  Deliverables: RW alias via `mach_vm_remap`; `sys_icache_invalidate`;
//! >  ad-hoc codesign with `dev.plist` (§2.5.2 steps); AMFI refusal reported
//! >  honestly; macOS CI lane executes the fixture.
//! >  Acceptance: `m3_macos.rs` green on the macos-14 lane; hot-patch while
//! >  another thread executes (no stall).
//! >  Control: skip codesign ⇒ spawn failure must be reported, not silently
//! >  copied."
//!
//! The §2.5.2 mechanism the acceptance depends on is decided here, sans-IO,
//! on every host: the alias plan's same-physical-pages contract ("`mach_vm_
//! remap` a RW alias of the RX view (same physical pages); patcher writes RW
//! while other threads execute RX"), the signing steps ("write image →
//! `codesign -s - --entitlements dev.plist --force <image>` → verify
//! `codesign -dv`"), and the honest-degradation rule ("AMFI refusal is a
//! reported, honest degradation (R3), never a silent fallback to
//! copy-exec"). The real alias edge and the fixture that hot-patches a
//! running image through it live in `crates/smelt-image/tests/m3_macos.rs`,
//! cfg-gated to the macos-14 lane (§6) that executes them; this file pins
//! the decisions the fixture drives, and the planted-bug controls prove the
//! audits have teeth (§3.7).

use std::path::Path;

use smelt_cas::{
    AliasFault, AliasPlan, LaunchFault, SignState, SignVerdict, SigningPlan, SpawnOutcome,
    VM_FLAGS_ANYWHERE, VM_INHERIT_SHARE, VM_PROT_EXECUTE, VM_PROT_READ, VM_PROT_WRITE, audit_alias,
    drive_launch, planted_copy_alias, planted_skipped_codesign, round_page,
};

/// The Apple arm64 page size, the geometry every decision below is sized in
/// (the real edge reads `sysconf(_SC_PAGESIZE)`; 16 KiB is the arm64 form).
const PAGE: usize = 0x4000;

#[test]
fn the_alias_plan_shares_the_rx_view_s_physical_pages() {
    // §2.5.2: "`mach_vm_remap` a RW alias of the RX view (same physical
    // pages); patcher writes RW while other threads execute RX". The shared
    // alias is `copy == false` under `VM_INHERIT_SHARE`, the alias view is
    // RW, and the source view the readers execute is RX.
    let plan = AliasPlan::for_rx(PAGE, PAGE).expect("the honest alias plan builds");
    assert_eq!(plan.size, PAGE, "the remap carries the page-rounded size");
    assert!(!plan.copy, "the alias shares the source's physical pages");
    assert_eq!(
        plan.inheritance, VM_INHERIT_SHARE,
        "the alias inherits shared"
    );
    assert_eq!(plan.flags, VM_FLAGS_ANYWHERE, "the alias lands anywhere");
    assert_eq!(plan.alias_prot, VM_PROT_READ | VM_PROT_WRITE);
    assert_eq!(plan.source_prot, VM_PROT_READ | VM_PROT_EXECUTE);
    assert!(
        audit_alias(&plan, PAGE).is_empty(),
        "the honest plan audits clean against the §2.5.2 contract"
    );
}

#[test]
fn an_unrounded_alias_request_is_refused() {
    // A mapping size the caller believes is not silently rounded: the plan
    // refuses an unrounded request instead of remapping a different length
    // than the caller asked for.
    let error = AliasPlan::for_rx(PAGE + 1, PAGE).expect_err("an unrounded len is refused");
    assert!(
        error.to_string().contains("page"),
        "the refusal names the page geometry: {error}"
    );
}

#[test]
fn an_empty_alias_request_is_refused() {
    let error = AliasPlan::for_rx(0, PAGE).expect_err("an empty alias is refused");
    assert!(
        error.to_string().contains("empty"),
        "the refusal names the empty range: {error}"
    );
}

#[test]
fn the_alias_audit_catches_the_planted_cow_alias() {
    // §3.7's planted control for the alias contract: a copy-on-write alias
    // (`copy == true`) would route the patcher's writes into a private copy,
    // so the executing view would never observe the hot patch — INV-09's
    // publication never reaches its readers. The audit must catch it.
    let caught = planted_copy_alias();
    assert!(
        caught
            .iter()
            .any(|fault| matches!(fault, AliasFault::CowAlias)),
        "the planted COW alias is caught: {caught:?}"
    );
    // And the audit's honest form is empty, so the control's catch is the
    // audit's teeth, not its noise.
    let honest = AliasPlan::for_rx(PAGE, PAGE).expect("the honest alias plan builds");
    assert_eq!(audit_alias(&honest, PAGE), [] as [AliasFault; 0]);
}

#[test]
fn the_signing_plan_carries_the_2_5_2_steps() {
    // §2.5.2: "write image → `codesign -s - --entitlements dev.plist
    // --force <image>` → verify `codesign -dv`", ad-hoc (`-s -`) and not
    // hardened-runtime, with the dev entitlement
    // `com.apple.security.cs.allow-unsigned-executable-memory`.
    let image = Path::new("/tmp/render/smelt-image-dev");
    let plan = SigningPlan::for_image(image);
    assert_eq!(
        plan.sign_argv(),
        [
            "codesign",
            "-s",
            "-",
            "--entitlements",
            "/tmp/render/smelt-image-dev.dev.plist",
            "--force",
            "/tmp/render/smelt-image-dev"
        ],
        "the sign step is the §2.5.2 ad-hoc invocation"
    );
    assert_eq!(
        plan.verify_argv(),
        ["codesign", "-dv", "/tmp/render/smelt-image-dev"],
        "the verify step is the §2.5.2 codesign -dv invocation"
    );
    assert!(
        plan.entitlements()
            .contains("com.apple.security.cs.allow-unsigned-executable-memory"),
        "the dev.plist carries the plan's unsigned-executable-memory entitlement"
    );
    // The entitlements document is deterministic: two builds are byte-equal
    // (INV-03's determinism, at the plist the signer consumes).
    assert_eq!(
        plan.entitlements(),
        SigningPlan::for_image(image).entitlements()
    );
}

#[test]
fn an_amfi_refusal_is_classified_not_silently_copied() {
    // §2.5.2: "AMFI refusal is a reported, honest degradation (R3), never a
    // silent fallback to copy-exec." The classifier names the refusal, the
    // honest success, the unsigned image, and the unknown failure.
    assert_eq!(
        SignVerdict::classify(Some(0), ""),
        SignVerdict::Signed,
        "a clean sign-and-verify is Signed"
    );
    assert_eq!(
        SignVerdict::classify(
            Some(1),
            "/tmp/smelt-image-dev: replacing existing signature\n\
             code signature in /tmp/smelt-image-dev not valid for use in process"
        ),
        SignVerdict::AmfiRefused,
        "a signature-validity refusal is the AMFI degradation, named"
    );
    assert_eq!(
        SignVerdict::classify(Some(1), "code object is not signed at all"),
        SignVerdict::Unsigned,
        "an unsigned image is named, never assumed signed"
    );
    assert!(matches!(
        SignVerdict::classify(Some(1), "unrecognized error shape"),
        SignVerdict::Failed(_)
    ));
}

#[test]
fn a_skipped_codesign_is_reported_never_silently_run() {
    // The plan's own control: "skip codesign ⇒ spawn failure must be
    // reported, not silently copied." A launch whose §2.5.2 signing steps
    // were skipped is reported — even when the spawn itself happened to
    // succeed, the verdict never papers over the skip.
    let planted = planted_skipped_codesign();
    assert_eq!(
        planted,
        LaunchFault::SkippedSigning,
        "the planted skip is caught as the reporting fault"
    );
    assert!(drive_launch(SignState::Skipped, SpawnOutcome::Killed(9)).is_err());
    assert!(drive_launch(SignState::Skipped, SpawnOutcome::Exited(0)).is_err());
}

#[test]
fn a_signed_launch_runs_and_honest_failures_are_reported() {
    // The honest launch: signed image + clean exit runs. Every other
    // outcome is reported with its cause (R3's AMFI kill included).
    assert!(drive_launch(SignState::Signed, SpawnOutcome::Exited(0)).is_ok());
    assert_eq!(
        drive_launch(SignState::Signed, SpawnOutcome::Exited(1)),
        Err(LaunchFault::SpawnFailed(1))
    );
    assert_eq!(
        drive_launch(SignState::Signed, SpawnOutcome::Killed(9)),
        Err(LaunchFault::SpawnKilled(9))
    );
    assert_eq!(
        drive_launch(SignState::AmfiRefused, SpawnOutcome::Killed(9)),
        Err(LaunchFault::AmfiRefusedSpawn),
        "the AMFI-refused image is reported, never silently retried"
    );
}

#[test]
fn the_page_rounding_the_real_edge_consumes_is_upward_only() {
    // The real edge reads `sysconf(_SC_PAGESIZE)` and rounds the §2.5.1
    // reservation's total upward before asking for the plan; the helper it
    // shares rounds up only (a rounded-down alias would silently shrink the
    // mapping the caller believes it remapped), and an aligned total is
    // carried verbatim.
    assert_eq!(round_page(0x1234, PAGE), PAGE);
    assert_eq!(round_page(PAGE + 1, PAGE), PAGE * 2);
    assert_eq!(round_page(PAGE, PAGE), PAGE);
    let plan =
        AliasPlan::for_rx(round_page(0x1234, PAGE), PAGE).expect("the rounded request builds");
    assert_eq!(audit_alias(&plan, PAGE), [] as [AliasFault; 0]);
}
