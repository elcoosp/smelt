//! The §2.5.2 macOS W^X seam (§5 W18): the `mach_vm_remap` RW alias of the
//! RX view, the `sys_icache_invalidate` clean, and the ad-hoc signing steps
//! — each a sans-IO decision every host drives, with the real `mach` and
//! `codesign` edges beside it for the macos-14 lane (§6).
//!
//! §5 W18 assigns this order the macOS half of the dual-map W^X image:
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
//! §2.5.2 states the mechanism: "`mach_vm_remap` a RW alias of the RX view
//! (same physical pages); patcher writes RW while other threads execute RX
//! — no per-thread APRR toggle, no stop-the-world. Dev image ad-hoc signed
//! with `com.apple.security.cs.allow-unsigned-executable-memory`; not
//! hardened-runtime. ... write image → `codesign -s - --entitlements
//! dev.plist --force <image>` → verify `codesign -dv`; AMFI refusal is a
//! reported, honest degradation (R3), never a silent fallback to
//! copy-exec."
//!
//! The decisions live here on every host so the contract is test-driven
//! where it can run (`crates/smelt-cas/tests/m3_macos_plan.rs`), and §3.7's
//! planted controls prove the audits have teeth: [`planted_copy_alias`]
//! catches the copy-on-write alias that would hide a hot patch from its
//! readers, [`planted_skipped_codesign`] catches the skipped signing the
//! plan's own control names. The real edges — the
//! `mach_vm_remap`/`mach_vm_protect` alias, the `sys_icache_invalidate`
//! clean, and the `codesign` invocation — are the `#[cfg(target_os =
//! "macos")]` items, exercised by the W18 fixture
//! (`crates/smelt-image/tests/m3_macos.rs`) on the macos-14 lane; hosts
//! without Mach keep the honest deferrals (§0 environment honesty).

use std::path::{Path, PathBuf};

use crate::error::Error;

/// Mach `VM_FLAGS_ANYWHERE` (uapi `vm_statistics.h`): the alias lands at
/// any available address.
pub const VM_FLAGS_ANYWHERE: i32 = 0x0000_0001;

/// Mach `VM_INHERIT_SHARE` (uapi `vm_inherit.h`): the remapped alias
/// inherits the source's memory object — the same physical pages §2.5.2
/// requires of the RW alias.
pub const VM_INHERIT_SHARE: i32 = 0;

/// Mach `VM_PROT_READ` (uapi `vm_prot.h`).
pub const VM_PROT_READ: i32 = 1;

/// Mach `VM_PROT_WRITE` (uapi `vm_prot.h`).
pub const VM_PROT_WRITE: i32 = 2;

/// Mach `VM_PROT_EXECUTE` (uapi `vm_prot.h`).
pub const VM_PROT_EXECUTE: i32 = 4;

/// The dev entitlements document §2.5.2 assigns the dev image: ad-hoc
/// signed with `com.apple.security.cs.allow-unsigned-executable-memory`,
/// not hardened-runtime. Deterministic bytes (INV-03): every build of a
/// [`SigningPlan`] signs this exact document.
pub const DEV_ENTITLEMENTS_PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n  <dict>\n    \
<key>com.apple.security.cs.allow-unsigned-executable-memory</key>\n    <true/>\n  \
</dict>\n</plist>\n";

/// Round `len` up to the next multiple of `page` — the rounding the real
/// alias edge applies to a region total before asking for the plan. An
/// already-aligned length is carried verbatim; the rounding is upward only
/// (a rounded-down alias would silently shrink the mapping the caller
/// believes it remapped).
///
/// # Panics
///
/// Panics when the rounded length overflows `usize` — a caller bug, since
/// every reservation this crate plans fits a `usize`.
#[must_use]
pub fn round_page(len: usize, page: usize) -> usize {
    len.next_multiple_of(page)
}

/// The §2.5.2 alias geometry one `mach_vm_remap` call carries: the
/// page-rounded size, the placement flags, and the two views' protections.
/// The honest plan shares the source's physical pages (`copy == false`
/// under [`VM_INHERIT_SHARE`]), so a patch written through the RW alias is
/// exactly the bytes the executing RX view fetches — INV-09's publication
/// reaches its readers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AliasPlan {
    /// The page-rounded byte length both views carry.
    pub size: usize,
    /// The placement flags ([`VM_FLAGS_ANYWHERE`]).
    pub flags: i32,
    /// Whether the remap copies. `true` is the planted lever
    /// [`audit_alias`] catches: a copy-on-write alias routes the patcher's
    /// writes into a private copy and the executing view never observes the
    /// hot patch.
    pub copy: bool,
    /// The remap's inherit mode ([`VM_INHERIT_SHARE`] for the honest plan).
    pub inheritance: i32,
    /// The alias (patcher) view's protections: read + write.
    pub alias_prot: i32,
    /// The source (executing) view's protections: read + execute.
    pub source_prot: i32,
}

impl AliasPlan {
    /// The §2.5.2 alias plan for an RX view of `rx_len` bytes on a host
    /// with `page`-byte pages: shared (`copy == false`), inherited shared,
    /// placed anywhere, alias view RW, source view RX. `rx_len` must be
    /// page-aligned — [`round_page`] is the honest rounding the real edge
    /// applies first — because a plan for a length the caller believes is
    /// un-rounded would remap a different mapping than the caller asked
    /// for.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when `rx_len` is empty or not page-aligned, or `page`
    /// is not a real page size.
    pub fn for_rx(rx_len: usize, page: usize) -> Result<Self, Error> {
        if page == 0 || !page.is_power_of_two() {
            return Err(Error::Io(format!(
                "the §2.5.2 alias needs a real page size, not {page}"
            )));
        }
        if rx_len == 0 {
            return Err(Error::Io(
                "the §2.5.2 alias refuses an empty range".to_string(),
            ));
        }
        if !rx_len.is_multiple_of(page) {
            return Err(Error::Io(format!(
                "the §2.5.2 alias refuses an un-rounded length {rx_len} on \
                 {page}-byte pages; round with `round_page` first"
            )));
        }
        Ok(Self {
            size: rx_len,
            flags: VM_FLAGS_ANYWHERE,
            copy: false,
            inheritance: VM_INHERIT_SHARE,
            alias_prot: VM_PROT_READ | VM_PROT_WRITE,
            source_prot: VM_PROT_READ | VM_PROT_EXECUTE,
        })
    }
}

/// What [`audit_alias`] reports about a plan that breaks the §2.5.2
/// contract. An empty audit is the honest plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasFault {
    /// The plan's size is zero — nothing to remap.
    EmptySize,
    /// The plan's size is not page-aligned — the kernel would round it
    /// silently, remapping a different length than the caller asked for.
    UnalignedSize,
    /// The plan copies (`copy == true`): the patcher's writes would land in
    /// a private copy-on-write alias and the executing view would never
    /// observe the hot patch — INV-09's publication never reaches readers.
    CowAlias,
    /// The inherit mode is not [`VM_INHERIT_SHARE`]: the alias's memory
    /// object is not shared, so the same-physical-pages contract does not
    /// hold.
    WrongInheritance,
    /// The alias or the source view's protections are not RW / RX.
    WrongProtections,
    /// The placement is not [`VM_FLAGS_ANYWHERE`] — a fixed placement is a
    /// caller decision the honest plan does not carry.
    WrongFlags,
}

/// Audit `plan` against the §2.5.2 same-physical-pages contract on a host
/// with `page`-byte pages; an empty result is clean. Every fault names the
/// broken clause, and the planted controls prove the audit has teeth (§3.7).
#[must_use]
pub fn audit_alias(plan: &AliasPlan, page: usize) -> Vec<AliasFault> {
    let mut faults = Vec::new();
    if plan.size == 0 {
        faults.push(AliasFault::EmptySize);
    }
    if page == 0 || !plan.size.is_multiple_of(page) {
        faults.push(AliasFault::UnalignedSize);
    }
    if plan.copy {
        faults.push(AliasFault::CowAlias);
    }
    if plan.inheritance != VM_INHERIT_SHARE {
        faults.push(AliasFault::WrongInheritance);
    }
    if plan.alias_prot != VM_PROT_READ | VM_PROT_WRITE
        || plan.source_prot != VM_PROT_READ | VM_PROT_EXECUTE
    {
        faults.push(AliasFault::WrongProtections);
    }
    if plan.flags != VM_FLAGS_ANYWHERE {
        faults.push(AliasFault::WrongFlags);
    }
    faults
}

/// §3.7's planted control for the alias contract: the copy-on-write alias a
/// careless remap would build (`copy == true`), audited. The returned
/// faults are non-empty — [`AliasFault::CowAlias`] above all — or the audit
/// lacks teeth and the seam must not ship.
///
/// # Panics
///
/// Panics when [`AliasPlan::for_rx`] refuses the control's base plan — a
/// construction invariant the plan tests pin; the panic is the control's
/// teeth, never a reachable path.
#[must_use]
pub fn planted_copy_alias() -> Vec<AliasFault> {
    let page = 0x1000;
    let mut plan = AliasPlan::for_rx(page, page).expect("the control's base plan builds");
    plan.copy = true;
    audit_alias(&plan, page)
}

/// The §2.5.2 signing steps for one image artifact: the dev entitlements
/// document, the ad-hoc `codesign` invocation, and the `codesign -dv`
/// verification — the argv pair the real edge runs on the macos-14 lane
/// (§6). The steps are decisions before they are processes: the sans-IO
/// half is pinned by `m3_macos_plan.rs`, the real half by the W18 fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningPlan {
    image: PathBuf,
    plist_path: PathBuf,
    sign_argv: Vec<String>,
    verify_argv: Vec<String>,
}

impl SigningPlan {
    /// The signing steps for `image`: `codesign -s - --entitlements
    /// <image>.dev.plist --force <image>` then `codesign -dv <image>`
    /// (§2.5.2's steps, verbatim shapes). The entitlements document lives
    /// beside the image, so the invocation is reproducible from the
    /// artifact alone.
    #[must_use]
    pub fn for_image(image: &Path) -> Self {
        let mut plist_path = image.to_path_buf();
        plist_path.set_extension("dev.plist");
        let image_name = image.to_string_lossy().into_owned();
        let plist_name = plist_path.to_string_lossy().into_owned();
        Self {
            image: image.to_path_buf(),
            plist_path,
            sign_argv: vec![
                "codesign".into(),
                "-s".into(),
                "-".into(),
                "--entitlements".into(),
                plist_name,
                "--force".into(),
                image_name.clone(),
            ],
            verify_argv: vec!["codesign".into(), "-dv".into(), image_name],
        }
    }

    /// The image artifact the steps sign.
    #[must_use]
    pub fn image(&self) -> &Path {
        &self.image
    }

    /// The path the entitlements document is written to before the sign
    /// step runs.
    #[must_use]
    pub fn plist_path(&self) -> &Path {
        &self.plist_path
    }

    /// The entitlements document the sign step consumes
    /// ([`DEV_ENTITLEMENTS_PLIST`]).
    #[must_use]
    pub fn entitlements(&self) -> &'static str {
        DEV_ENTITLEMENTS_PLIST
    }

    /// The ad-hoc sign invocation (§2.5.2's step 2).
    #[must_use]
    pub fn sign_argv(&self) -> &[String] {
        &self.sign_argv
    }

    /// The verification invocation (§2.5.2's step 3).
    #[must_use]
    pub fn verify_argv(&self) -> &[String] {
        &self.verify_argv
    }
}

/// The verdict the signing steps report. [`SignVerdict::Signed`] is the
/// only state a launch may run from; every other variant is the honest
/// report §2.5.2 and R3 require, never a silent fallback to copy-exec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignVerdict {
    /// The sign and the verify step both exited clean.
    Signed,
    /// A signature-validity refusal — the AMFI degradation R3 names,
    /// reported and never silently worked around.
    AmfiRefused,
    /// The image is not signed at all.
    Unsigned,
    /// A failure the classifier cannot name; the string carries the tool's
    /// stderr context.
    Failed(String),
}

impl SignVerdict {
    /// Classify one `codesign` run from its exit status and stderr. Exit 0
    /// is [`SignVerdict::Signed`] (`codesign -dv` prints its report on
    /// stderr and exits clean, so stderr alone is not a failure signal);
    /// "not signed at all" is [`SignVerdict::Unsigned`]; a signature
    /// validity or AMFI marker is [`SignVerdict::AmfiRefused`]; anything
    /// else is [`SignVerdict::Failed`] carrying the stderr context.
    #[must_use]
    pub fn classify(exit: Option<i32>, stderr: &str) -> Self {
        if exit == Some(0) {
            return Self::Signed;
        }
        let lowered = stderr.to_ascii_lowercase();
        if lowered.contains("not signed at all") {
            return Self::Unsigned;
        }
        if lowered.contains("code signature")
            || lowered.contains("amfi")
            || lowered.contains("not valid for use")
        {
            return Self::AmfiRefused;
        }
        Self::Failed(stderr.to_string())
    }
}

/// The signing state a launch inherits. Only [`SignState::Signed`] may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignState {
    /// The §2.5.2 steps ran and verified ([`SignVerdict::Signed`]).
    Signed,
    /// The steps were skipped — the plan's planted lever; the launch must
    /// report the skip, never silently run.
    Skipped,
    /// The signing reported the AMFI refusal (R3's honest degradation).
    AmfiRefused,
}

/// The spawn outcome of one image launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnOutcome {
    /// The child exited with `code`.
    Exited(i32),
    /// The child died to `signal`.
    Killed(i32),
}

/// Why a launch did not run. Every variant is a report the caller owes its
/// user: a skipped signing is never silently copied or run (the plan's W18
/// control), and an AMFI kill is R3's honest degradation, named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchFault {
    /// The §2.5.2 signing steps were skipped; the launch is reported, not
    /// silently run — "skip codesign ⇒ spawn failure must be reported, not
    /// silently copied".
    SkippedSigning,
    /// The image carries the AMFI refusal; the launch is refused and
    /// reported (R3), never silently retried or copied to copy-exec.
    AmfiRefusedSpawn,
    /// The spawned image exited nonzero (`code`).
    SpawnFailed(i32),
    /// The spawned image died to `signal`.
    SpawnKilled(i32),
}

/// Drive one launch decision: may `outcome` stand given `state`? Only a
/// signed image that exits clean runs; every other path is the honest
/// [`LaunchFault`] report.
///
/// # Errors
///
/// Every refusal is the returned [`LaunchFault`] — the report the caller
/// owes its user — and `Ok(())` is the one clean outcome: a signed image
/// that exited 0.
pub fn drive_launch(state: SignState, outcome: SpawnOutcome) -> Result<(), LaunchFault> {
    match state {
        SignState::Skipped => Err(LaunchFault::SkippedSigning),
        SignState::AmfiRefused => Err(LaunchFault::AmfiRefusedSpawn),
        SignState::Signed => match outcome {
            SpawnOutcome::Exited(0) => Ok(()),
            SpawnOutcome::Exited(code) => Err(LaunchFault::SpawnFailed(code)),
            SpawnOutcome::Killed(signal) => Err(LaunchFault::SpawnKilled(signal)),
        },
    }
}

/// §3.7's planted control for the W18 acceptance: the skipped signing the
/// plan's own control names ("skip codesign ⇒ spawn failure must be
/// reported, not silently copied"), driven through [`drive_launch`]. The
/// returned fault is [`LaunchFault::SkippedSigning`] — the report the
/// launch owes — or the oracle lacks teeth.
///
/// # Panics
///
/// Panics when the launch oracle accepts a skipped signing; the
/// construction of [`drive_launch`] forbids it, so the panic is the
/// audit's teeth, never a reachable path.
#[must_use]
pub fn planted_skipped_codesign() -> LaunchFault {
    drive_launch(SignState::Skipped, SpawnOutcome::Killed(libc::SIGKILL))
        .expect_err("a skipped signing is always reported")
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::c_void;

    /// Mach `KERN_SUCCESS` (`mach/kern_return.h`).
    pub(super) const KERN_SUCCESS: libc::c_int = 0;

    // Edition 2024's extern blocks carry the unsoundness of the
    // declarations themselves; every function below is safe to *call*
    // (each returns a `kern_return_t` or performs cache maintenance), so
    // the block's safety obligation is discharged by the signatures being
    // the Apple headers' own.
    unsafe extern "C" {
        /// The calling task's Mach self-port (`mach_init.h`'s
        /// `mach_task_self_`; the `mach_task_self()` macro reads exactly
        /// this).
        pub(super) static mach_task_self_: libc::c_uint;

        pub(super) fn mach_vm_allocate(
            target: libc::c_uint,
            address: *mut u64,
            size: u64,
            flags: libc::c_int,
        ) -> libc::c_int;
        pub(super) fn mach_vm_deallocate(
            target: libc::c_uint,
            address: u64,
            size: u64,
        ) -> libc::c_int;
        pub(super) fn mach_vm_protect(
            target_task: libc::c_uint,
            address: u64,
            size: u64,
            set_maximum: libc::c_uint,
            new_protection: libc::c_int,
        ) -> libc::c_int;
        pub(super) fn mach_vm_remap(
            target_task: libc::c_uint,
            address: *mut u64,
            size: u64,
            mask: u64,
            flags: libc::c_int,
            src_task: libc::c_uint,
            src_address: u64,
            copy: libc::c_uint,
            cur_protection: *mut libc::c_int,
            max_protection: *mut libc::c_int,
            inheritance: libc::c_int,
        ) -> libc::c_int;
        /// `libkern/OSCacheControl.h`: the §2.5.4 icache clean on macOS.
        pub(super) fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }
}

#[cfg(target_os = "macos")]
use ffi::{
    KERN_SUCCESS, mach_task_self_, mach_vm_allocate, mach_vm_deallocate, mach_vm_protect,
    mach_vm_remap, sys_icache_invalidate,
};

/// The §2.5.2 macOS dual map: one `mach_vm_allocate` region protected to
/// RX (the view the readers execute) plus one `mach_vm_remap` alias of the
/// same physical pages protected to RW (the view the patcher writes). The
/// alias shares the source's memory object (`copy == false`,
/// `VM_INHERIT_SHARE` — the audited [`AliasPlan`] contract), so a patch
/// written through the alias is the bytes the executing view fetches, with
/// no per-thread APRR toggle and no stop-the-world.
///
/// # Errors
///
/// Returns [`Error::Io`] when any Mach call returns a non-success code —
/// the call and its `kern_return_t` are named — and [`Error::Overflow`]
/// when a size does not fit the Mach `u64` widths.
#[cfg(target_os = "macos")]
pub(crate) fn dual_alias(total: usize) -> Result<(*mut u8, *mut u8), Error> {
    let page = host_page()?;
    let plan = AliasPlan::for_rx(round_page(total, page), page)?;
    let size = u64::try_from(plan.size).map_err(|_| Error::Overflow)?;

    let mut rx: u64 = 0;
    kern("mach_vm_allocate", unsafe {
        mach_vm_allocate(mach_task_self_, &raw mut rx, size, plan.flags)
    })?;

    // Remap the alias while both views are still RW: the shared memory
    // object is established once, then each view takes its §2.5.2
    // protections (source RX, alias RW).
    let mut alias: u64 = 0;
    let mut cur: libc::c_int = 0;
    let mut max: libc::c_int = 0;
    kern("mach_vm_remap", unsafe {
        mach_vm_remap(
            mach_task_self_,
            &raw mut alias,
            size,
            0,
            plan.flags,
            mach_task_self_,
            rx,
            u32::from(plan.copy),
            &raw mut cur,
            &raw mut max,
            plan.inheritance,
        )
    })?;
    kern("mach_vm_protect(rx)", unsafe {
        mach_vm_protect(mach_task_self_, rx, size, 0, plan.source_prot)
    })?;
    kern("mach_vm_protect(alias)", unsafe {
        mach_vm_protect(mach_task_self_, alias, size, 0, plan.alias_prot)
    })?;

    Ok((addr_ptr(rx)?, addr_ptr(alias)?))
}

/// Tear down the §2.5.2 macOS dual map: both regions the alias edge created
/// return to the task ([`crate::Image`]'s `Drop`).
///
/// # Panics
///
/// Panics under `debug_assertions` when a deallocation fails — a `Drop`
/// bug, since every pointer this module hands out is a region
/// [`dual_alias`] created.
#[cfg(target_os = "macos")]
pub(crate) fn deallocate_alias(rx: *mut u8, rw: *mut u8, len: usize) {
    // `usize` widens losslessly into `u64` on every Mach host; `u64::From`
    // does not carry it, so the widening cast is explicit here.
    let size = len as u64;
    for (label, ptr) in [("rx", rx), ("alias", rw)] {
        let addr = ptr.expose_provenance() as u64;
        // SAFETY: the address is one of the two regions `dual_alias` created
        // over `size` bytes, and this runs once at Drop, after every reader
        // and patcher thread has joined.
        let code = unsafe { mach_vm_deallocate(mach_task_self_, addr, size) };
        debug_assert_eq!(code, KERN_SUCCESS, "{label} deallocation");
    }
}

/// The §2.5.4 icache clean on macOS: `sys_icache_invalidate` over the
/// range (the plan's macOS sentence; the Linux side is the
/// `dc cvau`/`ic ivau` asm, and the coherent x86-64 clean is the no-op in
/// `image::clear_cache`). The range is inside the image's mapping.
#[cfg(target_os = "macos")]
pub(crate) fn invalidate_icache(ptr: *mut u8, len: usize) {
    // SAFETY: the range is inside the image's mapping; the call performs
    // cache maintenance over exactly that range.
    unsafe { sys_icache_invalidate(ptr.cast(), len) }
}

/// Run the §2.5.2 signing steps for `plan` on the macos-14 lane: write the
/// entitlements document beside the image, run the ad-hoc sign invocation,
/// and — when it reports [`SignVerdict::Signed`] — verify with
/// `codesign -dv`, folding both verdicts into one. A refusal or an unsigned
/// image is the honest verdict (R3), never a silent fallback to copy-exec.
///
/// # Errors
///
/// Returns [`Error::Io`] when the entitlements document cannot be written
/// or `codesign` cannot be spawned; a spawned-but-failing run classifies
/// into the returned verdict, it is not an error.
#[cfg(target_os = "macos")]
pub fn run_signing(plan: &SigningPlan) -> Result<SignVerdict, Error> {
    std::fs::write(plan.plist_path(), plan.entitlements())?;
    let sign = run_codesign(plan.sign_argv())?;
    if sign != SignVerdict::Signed {
        return Ok(sign);
    }
    run_codesign(plan.verify_argv())
}

/// Run one `codesign` invocation and classify it.
#[cfg(target_os = "macos")]
fn run_codesign(argv: &[String]) -> Result<SignVerdict, Error> {
    let (program, flags) = argv
        .split_first()
        .ok_or_else(|| Error::Io("the codesign argv is empty".to_string()))?;
    let output = std::process::Command::new(program)
        .args(flags)
        .output()
        .map_err(|error| Error::Io(format!("codesign spawn failed: {error}")))?;
    Ok(SignVerdict::classify(
        output.status.code(),
        &String::from_utf8_lossy(&output.stderr),
    ))
}

/// Map a Mach `kern_return_t` onto [`Error::Io`], naming the call and code.
#[cfg(target_os = "macos")]
fn kern(call: &str, code: libc::c_int) -> Result<(), Error> {
    if code == KERN_SUCCESS {
        Ok(())
    } else {
        Err(Error::Io(format!("{call} failed: kern_return_t {code}")))
    }
}

/// The host's page size (`sysconf(_SC_PAGESIZE)`): 16 KiB on Apple arm64,
/// 4 KiB on Apple x86-64 — the geometry the alias plan is sized in.
///
/// # Errors
///
/// Returns [`Error::Io`] when `sysconf` fails or reports a value that does
/// not fit a `usize`.
#[cfg(target_os = "macos")]
fn host_page() -> Result<usize, Error> {
    // SAFETY: `sysconf` reads a constant kernel table; it cannot violate
    // memory safety.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(page).map_err(|error| Error::Io(format!("sysconf page size: {error}")))
}

/// Widen a Mach-returned address into a pointer. The kernel established the
/// address's provenance by mapping the region into the calling task; the
/// exposed-provenance round trip keeps that fact explicit, exactly as the
/// Linux dual map's GOT math does.
///
/// # Errors
///
/// Returns [`Error::Overflow`] when the address does not fit a `usize`.
#[cfg(target_os = "macos")]
fn addr_ptr(addr: u64) -> Result<*mut u8, Error> {
    let addr = usize::try_from(addr).map_err(|_| Error::Overflow)?;
    Ok(std::ptr::with_exposed_provenance_mut::<u8>(addr))
}
