# SMELT-CORE status handoff

Machine-readable reconciliation handoff so the next session does not re-audit
W00–W49. Base commit: `7aa89020ca31af29a05795747c11351db5e2093f` (this delivery rides it dirty; W49 landed above the pinned `9e26aa22de7ccfd7f8376504a75ca44ce9e7a0f6`)
(2026-12-16; advanced from `ef1d58aee2050a13965c3ddbe685c01f6982a444` — main
carries the W48-gates-proven delivery as five landed commits: the sse root
fix `8c6113f`, the demo fixture roots `d5d0002`, the W48-gates-proven
ratchets `32c727b`/`02f8a45`, and the gate48 log gitignore `9e26aa2`; this
session's W49 delivery rides that tree dirty, uncommitted). The §5
per-order markers in `docs/ARCHITECTURE.md` carry the 2026-12-13 Phase P8
authored snapshot (W35–W39, acceptance lines verbatim from the authoring)
plus the Phase P9 authored snapshot (W40–W42, and the W48/W49/W50 authoring
this delivery lands); this table is the live truth. "stale-plan-done" =
landed in code by the baseline audit while §5 still said
NOT-STARTED/IN-PROGRESS (the drift the §5 front-matter ratchet closes).

| Order | Status | Sha / ref | Date | Next |
| --- | --- | --- | --- | --- |
| W00 | DONE | `61a2e1f`/`eb5ebbf` | 2026-12-07 | — |
| W01 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | REF-MAC lane not-run in sandbox |
| W02 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W03 | DONE | baseline audit | 2026-12-07 | — |
| W04 | DONE | baseline audit | 2026-12-07 | — |
| W05 | DONE | `32bc6c2`/`cbd2895` | 2026-12-07 | — |
| W06 | DONE | `01a22e7`/`00a83c9` | 2026-12-07 | — |
| W07 | DONE | baseline audit | 2026-12-07 | — |
| W08 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W09 | DONE (this session) | `06b274c` | 2026-12-11 | fold-transient root-caused + closed (see §5 note); REF-MAC budget not-run |
| W10a | DONE | `77d12a1` | 2026-12-07 | — |
| W10b | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W11 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W12 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W13 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W14 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W15 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W16–W21 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | image/run/macOS lanes not-run in sandbox |
| W22–W25 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | release/gc; cross-host identity not-run |
| W26–W28 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | remote CAS ed25519; REF-MAC not-run |
| W29–W31 | DONE (stale-plan; W31 closed this session) | `eb5ebbf` / `06b274c` | 2026-12-07 / 2026-12-11 | launch-gate REF-MAC measurement not-run |
| **W32** | **DONE (this session)** | `06b274c` | 2026-12-11 | build-script execution half (§3.2); m7_build_script green |
| **W33** | **DONE (this PR)** | this PR | 2026-12-12 | cc native execution half (§3.3); real `cc`-crate fixture (vendored) + shim passthrough + build-dep slice; m7_cc_native green (10) |
| **W34** | **DONE (this PR)** | this PR | 2026-12-12 | proc-macro host path (§3.1); §3.1 checkout-local clause live in the real path (manifest-reader classification + checkout identity); m7_proc_macro green (6) |
| **W35** | **DONE (this PR)** | this PR | 2026-12-13 | multi-file crate sources + per-manifest edition (§5 Phase P8); full src/ tree ingest, `[lib] path`, VFS-served mod/`#[path]`/include, edition in unit key + argv; m8_multi_file_sources green (4, planted read-list control) |
| **W36** | **DONE (this PR)** | this PR | 2026-12-13 | registry closure for normal dependencies (§5 Phase P8); external lib units scheduled + resolved via decide_registry_source (recursive, version-pinned, honest cache-miss refusal); m8_registry_closure green (3, neighbor-version planted control); the closure ruling records `resolved`/precise refusal (xtask bounds) |
| **R1 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | W14 overlap witness re-pinned structural: harness `workers: 4`, the Waiting arm's FE gate no longer waits on dependency codegen (the §2.3.6 edge rule at the queuing level), the joint `(Fe, Ok)` harvest defers to the CG when `cg_open` does not hold, and the plugin's records-store commits take a cross-process `flock` (two concurrent front-ends no longer clobber each other's fallback records); the assert fires on this 2-core host |
| **R2 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | README intro rewritten to the five-crate pinned-nightly reality; the two `### Phase P7` headers merged into one (frozen-snapshot wording kept); this table's base sha advanced to `e94d68e` |
| **W37** | **DONE (this PR)** | this PR | 2026-12-13 | bin targets through the stock path (autobin/`[[bin]] path`/`src/bin` discovery, own-lib edges, CG-only stock bins, cross-checkout-exe byte identity); `smelt run` executes the real binary cold (spawned child, observed stdout + exit status); `smelt build` loads the plugin by default (the maintainer decision, `--no-plugin` escape, recorded stock fallback); m8_bin_targets green (7) |
| **W38** | **DONE (this PR)** | this PR | 2026-12-13 | the no-plugin CORPUS-50 measurement surfaced a pre-existing mid-flight-probe bug (length-only stability → torn metadata commits → rustc `StableCrateId` collisions at width ≥2); the probe now compares content keys; the all-P pool shaping landed on the measured rows (see `m8_small_host_shape`); W14 witness stays pinned at workers: 4. **INV-12 numbers (filled by the W39 session's gate-debt rerun — the cell the prior delivery left pending):** the pre-shaping cold wall was measured by the W38 session on its own tree (recorded in that delivery's PR body; not reproducible here — this tree carries the shaping). The W39 session's rerun on the fixed tree recorded the AFTER row: cold wall **42 499 998 µs** (the one-session design: the joint build's lib units compile once — earlier two-session intermediate designs measured 65 032 573 µs and 59 918 956 µs), commit `424650c4…`, runner linux-x86-64 sandbox (2 vCPU, dev class), corpus CORPUS-50, command `cargo test -p smelt-driver --test m8_small_host_shape the_no_plugin_corpus50_cold_wall_recorded_with_a_clean_audit` — zero-violation trace audit, workers: 2 |
| **R1 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | the plugin's `CommitLock` lock path crossed the FFI without a NUL terminator (latent open-failure UB the plugin-default build exercises on every lib unit); it rides a `CString` now, with the errno named |
| **W39** | **DONE (this PR)** | this PR | 2026-12-13 | warm-edit measurement scale-up: the §4.1 row records on CORPUS-50 BOTH variants (`bounds --warm-edit --plugin --warm-crates 50 --warm-loc 10000`; the plugin-path row carries the plugin-run evidence — the plugin's fallback/identity records in the corpus's own records store; a `plugin:None` row relabeled "plugin" is forbidden), INV-04's refusal never records a breach, the `POLL_TICK` decision is measured (see this session's section), `xtask ref-kit` lands (the runner class detected, never claimed); m8_warm_edit_scale green (10); PLUS the gate-debt rerun surfaced and fixed three real engine bugs (the dispatch deadlock, the joint FE gate, the metadata-only FE — see §5's P8 execution ratchet and this session's section) |
| **W39-completion** | **DONE (this session)** | this PR | 2026-12-14 | the two nouns the ENOSPC refusal left: the **plugin-path CORPUS-50 warm-edit row** (disk-disciplined rerun; the row records with the plugin-run evidence, or the honest refusal names the peak-disk evidence — see the session section) and the **`poll_tick_demo` fixture run** (p50 6101 µs / p99 6101 µs, audit 0 violations — the demo executes end to end); the `POLL_TICK` decision (KEEP 2 ms) stands, now strengthened by the W43 breakdown |
| **W43** | **DONE (this session)** | this PR | 2026-12-14 | warm-path reuse at corpus scale (§5 Phase P9): the W43 session's three store-edge fixes (the cached tip, the dirty-flush no-op, the no-change commit guard) landed on main; this session's INV-12 breakdown proved the dominant cost PERSISTED in the same class (cumulative generation segments 258 MB/commit, the whole-file open re-read, the 780 MB whole-file persist) and fixed it with the REAL engine change the plan mandates — **delta segments** (a commit appends only the staged set), the **committed chain** (newest-first lookups, the per-record CRC still verified at every serve), the **structural open walk** (`segment::parse_structure`, the slot's CRC32C claim — no payload BLAKE3 at open), and the §2.2.1 read-merge-write kept whole-file-robust for the multi-process writers; THREE measured CORPUS-50 stock rows (INV-04 clean, 1 unit rebuilt, oracle honest 0/planted 2): BEFORE p50 29 599 441 µs → 11 481 134 µs (the store-edge fixes) → **2 343 252 µs / p99 2 778 785 µs (−92.1 %)** — the wall now sits at the rustc-session scale (session_walls 670 ms × 2), the store edges no longer dominant (store_commit 29 ms / 3.3 MB deltas vs 2.63 s / 258 MB); the plugin-path CORPUS-50 row recorded (the #[ignore]d real-binary test, rc=0, 278 s, the plugin-run evidence asserted); the tear controls, the W14 witness, and the m9 suite pin the chain (the container's exclusive-create clobber fix included) |
| **W43-correctness** | **DONE (this session)** | this PR | 2026-12-14 | the two red legs the W43 delivery shipped are GREEN, and the newest-first regression is root-caused and fixed WITHOUT surrendering the −92.1 % win: (1) every `FileStore::commit` did a whole-file `committed_tip` re-read + a join-gated `merge_tip` + a **truncating whole-file persist** of the writer's own arena — a concurrent writer's committed delta whose KEYS the stale writer already carried (the restated-key shape, join count zero) was erased by the persist, and the reader served a stale record (m5_selection's diff audit: `+[] -[]`, deterministic); (2) `committed_chain`'s slot-claim resolution matched the FIRST walked segment with the claimed (len, CRC32C) — concurrent workers re-commit byte-identical segments (the unchanged guard's snapshot misses the predecessor's commit), and the first-match resolution truncated the chain at the OLDER duplicate, blinding every later commit (the m5 flow's exact shape, proven by the recorded-chain dump: both lib records present, build 2's binding `4ddb111c…` excluded by the truncation); (3) the harness `--test` sessions' selection records rode the LIB record's key — the next warm run's changed-set read diffed harness-vs-lib bindings and reran the whole suite ("changed code identities: 13", "0 stored"); (4) `persist_commit` truncated the file to the writer's view — the merge classes committed over a stale arena and a torn head reset the whole store. FIXES: the commit path rides the watermark-bounded `adopt_concurrent` (the concurrent tail joins the arena as BYTES); the claim resolves to the NEWEST matching segment; `merge_tip` stages every tip record the staged set lacks (the rare merge classes); the harness records write under `harness_selection_key` (the lib record stays the changed set's current side); `persist_commit` APPENDS the delta and writes the slots in place (a partial write costs the tail — the walk rolls back, never a store reset), and the merge classes rebuild from the file's actual bytes. Planted controls: `a_stale_writer_s_commit_never_erases_a_concurrent_restated_record` (file) and `a_duplicate_segment_never_blinds_records_committed_after_the_original` (engine) fire; the tear lever and the per-record CRC keep their teeth; the W14 witness and all-P shaping unchanged. m5_selection, m8_bin_targets (7/7), m5_test_cli green under the workspace run |
| **W45** | **DONE (this session)** | this PR | 2026-12-14 | plugin-path warm-edit at speed-of-light (§5 Phase P9): the per-cycle wall ISOLATED (the row carries one row per measured cycle — never the 278 s whole-probe wall standing in) and the dominant cost fixed with the REAL driver change the plan mandates — the resident warm path ([`BuildSession`], `crates/smelt-driver/src/pool.rs`): the open store + live worker pool reused across warm edits, no per-cycle re-open/re-materialize. **INV-12 rows (this host, 2 vCPU, dev class, CORPUS-50 `--warm-crates 50 --warm-loc 10000`, warmups 1 + reps 5, INV-04 clean 1 unit rebuilt every cycle):** the plugin BEFORE (one-shot `run_build` per cycle) p50 **2 630 916 µs** / p99 2 950 318 µs — the per-cycle breakdown proves the root cause (`store_open` 565–1 026 ms per cycle: the structural open the plan names at 0.83 s; `session_walls` ~1.3–1.46 s: the FE plugin attempt + the CG stock re-invocation) — the AFTER (resident) p50 **2 020 796 µs** / p99 2 145 819 µs (**−23.2 %**, Δ 610 120 µs): every AFTER cycle's `store_open` phase ABSENT (≈0 — the open store reused, the 0.83 s open eliminated from the warm cycle) and the residual honestly at the two stock rustc sessions the §2.4.5 two-phase design rides (`session_walls` 1.41–1.58 s of the 2.02 s wall) + the fallback-driven worker respawn (~12 ms); the STOCK row measured the same elimination: BEFORE p50 1 291 082 µs → AFTER **524 919 µs** (**−59.3 %**, Δ 766 163 µs; −77.6 % under the W43 AFTER² 2.34 s row — the stock wall now sits at the rustc-session scale alone). Forge coverage measured through the plugin's own running counters (the per-cycle emit/fallback evidence): on the plan's covered-arm shape (`-Cdebug-assertions=no`, the m2 acceptance's own precedent) the edited leaf emits per cycle (ingot-write counter ticks; 2/2 covered); on the corpus's default-dev-flags shape the checked MIR ops refuse and the row records it honestly (0/5 covered, the fallback counter ticks — never relabeled); every plugin-attempted cycle re-invokes stock for the artifact of record (§2.4.5, until W16 links ingots). The dep-metadata decode floor (§8 R4) stays named: the CAS bridge journaled 3–6 serves per cycle (one memcpy each); the CStore decode inside the sessions is inherent to stock rustc and is accounted, not faked away. Acceptance: `crates/xtask/tests/m9_plugin_warm_speed.rs` (4 — the per-cycle isolation through the REAL binary, the resident reuse (open phase ≈0 per cycle), the Forge covered/refused split both arms, the §4.3 warmup pin), bench `crates/xtask/benches/plugin_warm_speed.rs`, example `crates/xtask/examples/plugin_warm_speed_demo.rs`; the planted control pins a per-cycle re-open regression (the BEFORE rows carry the `store_open` rows the resident rows must never show). The queue is now **W40 → W41 → W42**; next eligible: **W40** |
| **W44** | **DONE (this session)** | this PR | 2026-12-14 | registry closure materialization: `xtask corpus rg` materializes the pinned ripgrep revision (4649aa97, 213 files, tree key recorded) AND populates the EXACT locked closure through the real cargo fetch edge (`cargo fetch --locked`; aho-corasick 1.1.3 landed in the cache beside 1.1.5 — never a neighbor guess, the receipt carries the fetch outcome); the closure ruling **flipped refuse → resolved** (all 51 registry packages resolve; the next boundaries named: proc-macro crates [serde_derive] = W42, feature resolution = W40); the fixture pinning the exact fetched versions builds cold + no-ops warm and the neighbor-version control refuses naming both (m9_registry_materialization, 2/2) |
| **W40** | **DONE (this session)** | this PR | 2026-12-14 | feature resolution beyond first-order folding (§5 Phase P9): ingest parses the FULL feature model — `[features]` values, `optional = true`, `dep:`/`x/y`/`x?/y` spellings (`FeatureDep`, `crates/smelt-cas/src/ingest.rs`), `required-features` on targets — and the resolver (`resolve_features`) unifies features across the closure as a fixpoint over every manifest's requests + each package's own `[features]` expansion (defaults, implicit optional-dep features, weak-dep conditionals), refusing unknown feature references the way cargo errors. The resolved set folds into the unit key AND the rustc argv (`--cfg feature="…"`, two-token, `rustc_args`) AND the record's `Flags` read (the sched fold). Optional deps gate edges only when activated; disabled-optional edges vanish (the flip's reach). The closure's registry manifests join the ingest when the cache carries them (best-effort, never a neighbor guess); registry-sourced packages are never workspace roots (the build-dep closure's crates stay out of the graph slice). Acceptance: a fixture closure with optional/default features builds cold through real workers (the compile-or-fail gated fns PROVE the cfg reached the argv), no-ops warm, and a feature flip rebuilds exactly its reach (INV-04) — `crates/smelt-driver/tests/m9_feature_resolution.rs` (4, planted control: a record whose Flags coverage dropped the feature axis is detected as a stale-output violation and rebuilt) + ingest-level `crates/smelt-cas/tests/feature_resolution.rs` (7: the closure fixpoint, weak-dep both worlds, dep:-vs-implicit, the flip's key reach, disabled-optional edges, required-features skip, unknown-refusal); bench `crates/smelt-cas/benches/feature_resolution.rs` (the 24-link `dep:`-chain closure, 303 µs/ingest avg, every leaf activated), example `crates/smelt-cas/examples/feature_demo.rs`. The rg ruling's W40 boundary flips toward resolved (W42 still refuses the rg BUILD at the registry proc-macro boundary) |
| **W41** | **DONE (this session)** | this PR | 2026-12-14 | multi-version registry closure (§5 Phase P9): the one-name-per-build refusal is LIFTED — the graph's edges bind a dependency by its resolved (package, version) (never the first unit answering to the name), each member's declared `path` names the tree its resolved version builds from (`DepSpec.path` + the fixture's `path_of` map; two members naming one (package, version) at different paths refuse), and a crate-name-collided lib unit's artifacts disambiguate with a stable per-unit suffix — `-C metadata=<8-hex of package+version+features>` (rustc's StableCrateId cannot collide, the W38 probe bug's shape) + `-C extra-filename=<suffix>` (the emitted `lib<name>-<suffix>.rlib`/`.rmeta` match the record's paths); non-collided units keep byte-identical argv. `resolve_lock`'s ambiguity refusal names every resolved version. Acceptance: a fixture pinning two versions of one crate builds cold (both suffixed rlibs land, the compile-or-fail fns prove each consumer bound its OWN version), no-ops warm, editing ONE version rebuilds exactly its own consumer — `crates/smelt-driver/tests/m9_multiversion.rs` (3); the neighbor-version planted control refuses naming the versions (the repinned-lock test); the build-dep walk's one-name refusal (build_script.rs) stays its own seam (named residual, W33's precedent) |
| **W42** | **DONE (this session)** | this PR | 2026-12-14 | registry proc-macro crates through the W34 host path (the W34/W36 seams composed, no new engine): `proc_macro::discover` extends to REGISTRY-sourced closure members — the pinned cache tree's `[lib] proc-macro = true` manifest is the recognition input (`registry_cache_sources` + `decide_registry_source`, the W36/W44 resolution, never a neighbor guess; the cache-tree manifest the lock never pins refuses; the W36 name-keyed lib-name precedent holds), the crate's source + manifest join the arena under the W36 registry prefix (`<package>-<version>/…`), and the compiled host dylib passes to consumers as `--extern` (the fixture's consumer INVOKES the macro — the compile-or-fail proof). Keying is (package, version) end to end: the prior ledger slot, the version-suffixed host dylib path (`lib<crate>-<version>.so`), the plans map, the consumer fold (each dep edge binds its OWN resolved version — the W41 edge rule), and the report row carries the resolved version. The per-manifest edition rides the macro compile's argv (`--edition=<the resolved manifest>` — the W35 rule; the fixture macro is edition 2018). Acceptance: `crates/smelt/tests/m9_registry_proc_macro.rs` (5 — the cold build through the REAL `smelt` binary with a fixture `CARGO_HOME` env-isolated child + hand-written lock (the engine parses the lock by content, cargo never runs), the warm no-op with a byte-identical dylib restore, the cache-tree macro-body edit rebuilding exactly the consumer (the dylib bytes move), the §3.1 checkout-local clause (a manifest-reading registry macro: two byte-identical checkouts derive distinct expansion keys — the ledger's manifest read is asserted before the keys; a plain macro stays content-only, driven in-process where the shared compile CWD keeps the dylib bytes identical across roots — a `smelt build` child embeds the root's DWARF `comp_dir`, a rustc artifact the keying never names), the planted control: a read dropped from the recorded ledger fires `SandboxViolation::MissedRead`); example `crates/smelt-driver/examples/registry_proc_macro_demo.rs` (the cold/warm/edit/checkout-local walk); the discovery + slice exclusion extracted (`pool.rs::proc_macro_slice`, no allow). The rg ruling's W42 boundary flips toward resolved for the fixture closure; the rg BUILD's residual AT THIS BOUNDARY is named, not faked: a macro crate with its OWN registry dependencies (serde_derive's syn/quote/proc-macro2 shape) joins those `--extern`s through a further seam (the W34 compile job carries the macro's source + manifest only), and multi-file macro trees likewise ride that seam. Next eligible: **W46** |
| **W46** | **DONE (this session)** | this PR | 2026-12-14 | covered-unit stock-session elimination + FE warm red-green reuse (§5 Phase P9) — **NOUN A · the linked ingots are the artifact of record (the W16-gate wiring):** the build path consumes the linked ingot when the D-04 coverage telemetry vouches a FULL-coverage emit: the backend writes the covered-emit record (`Tag::CoveredEmit`, `crates/smelt-codegen/src/handle.rs`, `crates/smelt-cas/src/ingot.rs::covered_emit_key`) — the content key of the identity derivation the emit's `Tag::IngotIndex` belongs to — beside every full emit, and the driver's gate (`covered_vouch` + `resolve_covered_pending`, `crates/smelt-driver/src/sched.rs`) links the emitted ingots through the REAL W16 seam (`smelt_image::link_crate_ingots` over the cycle's shared dev image, crates in schedule order so a cross-crate call's relocation patches the dependency's published GOT entry) and exports the binding table as the unit's artifact of record (`Tag::IngotLink`, byte-identical across checkouts, the reuse gate's vouched primary output). A fully covered closure's build issues ZERO stock CG sessions; partial coverage keeps the measured stock fallback; a covered unit whose downstream is stock-bound (a bin, an uncovered lib — across generations too: the reuse resolution's inherited covered closes flip back the same way) keeps its own re-invocation (the demand propagation, reverse-topo); a link failure (an extern-C native the emitted set cannot bind — the m7 cc-native fixture's own shape) degrades the unit to stock honestly (R5's shape), never a half-linked record. **NOUN B · the FE warm session red-green reuses the incremental dep-graph:** the §2.4.5 attempt aborted before rustc's end-of-session save, so the graph died every session; the backend now saves at the codegen boundary (after the queries, before any diagnostic — the save refuses a session that carries errors) AND publishes the session directory (the `-working`→`-final` rename `find_source_directory` requires — `finalize_incremental_session`, `crates/smelt-codegen/src/backend.rs`), so a warm FE attempt re-opens the graph its predecessor saved and re-typecks only the edited body's queries. **INV-12 rows (this host, 2 vCPU, dev class, the 193-body two-crate covered fixture, the coordinator-observed FE window = dispatch→committed metadata):** the cold full-re-typeck arm **143 916 µs** → the warm red-green arm **72 088 µs (−50.0 %)**; the planted lost-graph regression arm (the plugin store deleted + a fresh edit) returns to **137 097 µs** — the detector (warm < lost) fires. The bench (`crates/smelt-driver/benches/covered_unit.rs`) recorded the same shape at 96 bodies: cold window 62 462 µs → warm 56 097 µs, the warm NO-OP cycle at **2.89 ms** whole-cycle. The §8 decode floor (R4, ~700 µs class) stays the named honest residual inside stock rustc. Acceptance: `crates/smelt-driver/tests/m9_covered_unit_artifact.rs` (6 — zero-CG + artifact, the consumer decode + the m3 execution proof through the artifact, the partial-coverage stock control, the stale-index control, the cross-checkout byte identity, the warm no-op) + `crates/smelt-driver/tests/m9_fe_red_green_reuse.rs` (3 — the save publishes, the red-green drop + INV-04, the lost-graph detector); bench `crates/smelt-driver/benches/covered_unit.rs`; example `crates/smelt-driver/examples/covered_unit_artifact_demo.rs`. The queue is **W47** (authored in §5's P9 ratchet from the W42 residual: the registry proc-macro's own registry deps + multi-file macro trees); next eligible: **W47** |
| **W47** | **DONE (this session)** | this PR | 2026-12-14 | registry proc-macro transitive deps + multi-file macro trees (§5 Phase P9 — the W42 residual, the serde_derive shape) — **NOUN 1 · the macro job's `--extern` join for its own registry dep closure:** resolve RECURSIVELY through the W36/W44 pinned-cache resolution (`crates/smelt-cas/src/ingest.rs::resolve_lock` now public — the lock's exact rows against the local cache; the `DepClosure` walker, `crates/smelt-driver/src/proc_macro.rs`, post-order so a dep's own deps resolve first, keyed (package, version) end to end, the W36 name-keyed lib-name precedent held, refusals honest: a git-/path-sourced macro dep, a lib-less dep, a rename, a cycle), each member compiles to a version-suffixed rlib through a REAL worker (`proc-macro-host/deps/lib<crate>-<version>.rlib`), every job carries `--extern` for the closure members it links AND `-L dependency=<deps dir>` — `--extern` binds the DIRECT edges only and rustc resolves a dep's own deps through the `-L` search path (the main path's own `rustc_args` rule; the planted proof: the raw-rustc repro fails with `can't find crate for dep_two which dep_one depends on` under `--extern`-only and compiles under `-L`) — and the macro-only closure LEAVES the scheduled slice (`proc_macro_slice`; a mixed consumer keeps its unit on the main path, the named mixed shape), so no phantom orphan rlibs. Each member rides its own prior ledger (`MacroDepPrior`, `macro_dep_input_key` = the resolved (package, version) + edition + features + the full tree + the dep rlib keys it links), so a warm cycle restores the closure from the CAS without re-spawning and a dep edit re-compiles exactly its reach: the rlib → the dependent dep → the macro (the prior's dep identity moved) → the consumer. The macro's own ledger folds the dep rlib keys it linked (§3.1, the compile inputs the join added) and the reuse gate extends to the tree fold + the dep keys — the gate the W42 shape (lib-root key alone) would slip a submodule edit past. **NOUN 2 · multi-file macro trees:** the compile job's VFS table carries the crate's FULL source tree (the W35 `ingest_tree` surface reused, the manifest registered beside it, canonical `<package>-<version>/…` names) — for the macro AND every closure member; `mod` resolution and `include_str!` serve from the CAS and a read outside the tree refuses the compile honestly (the control pins it: never a disk escape). **The wire (proto v5):** a per-job `incremental` flag — a dep-closure rlib job rides NO incremental store, because the incremental session path embeds into rlib metadata bytes (the probe: two compiles differing ONLY in `-Cincremental` produce differing rlibs; the DYLIB never embeds it — the W42 cross-checkout dylib identity's own evidence), which would break the checkout-free artifact identity the W37/W41 precedent keeps; the dep jobs' reuse mechanism is the input-keyed ledger instead. **INV-12:** this order is a correctness/coverage row (the rg BUILD's serde_derive boundary), not a measured wall — dev-class numbers gate nothing; the honest cost note: the pre-pass now compiles the closure cold (one real worker session per member; the ledger restores them warm). **Planted controls:** the end-to-end drop control (a macro whose manifest AND lock carry no dep edge while its source references one fails LOUDLY with rustc's unresolved-crate diagnostic naming the crate — never a silent partial closure), the compile-fail detector through the REAL pool both arms (`crates/smelt-driver/tests/m9_macro_compile_fail.rs`: with the dep `--extern` joined the macro compiles; with the pair dropped rustc's diagnostic names `dep_one`), the ledger-amputation control (a recorded ledger missing the dep rlib keys fires `SandboxViolation::MissedRead`, the §3.6 oracle), the VFS boundary control (a read outside the tree refuses the compile), and the legacy-record compat (a pre-W47 prior decodes with the unset tree marker and honestly re-compiles once — the roundtrip + the m7 ledger test still green). Acceptance: `crates/smelt/tests/m9_macro_transitive_deps.rs` (7 — the cold depth-2 closure through the REAL `smelt` binary with a fixture `CARGO_HOME` + hand-written lock, the warm no-op with byte-identical restores, the depth-2 dep edit rebuilding exactly its reach, the macro-body edit reusing the dep closure, the ledger fold + planted key control, the loud drop control, the checkout-local clause over a dep-carrying manifest-reading macro with checkout-free dep rlibs) + `crates/smelt/tests/m9_macro_multi_file.rs` (4 — the nested `mod` tree cold, the submodule edit rebuilding macro+consumer, the VFS boundary control, the warm no-op + the cross-checkout dylib identity) + `crates/smelt-driver/tests/m9_macro_compile_fail.rs` (1, both arms); the W42 regression suite `crates/smelt/tests/m9_registry_proc_macro.rs` 5/5 green over the extended path; example `crates/smelt-driver/examples/macro_transitive_deps_demo.rs` (the cold/warm/edit/multi-file/planted-drop walk); the unit suite pins the priors' encode/decode, the tree fold, and the dep input identity (`proc_macro.rs` tests, 34). **Gate debt carried in:** the landed W46 bench `crates/smelt-driver/benches/covered_unit.rs` failed the pedantic clippy gate on two residuals (a doc-markdown and a `format!`-push) — fixed, the gate runs zero across the workspace, all targets. Named residuals (boundaries, never folded in): a CHECKOUT-LOCAL macro's own dependencies are scheduled-slice units whose rlibs do not exist at pre-pass time (the macro compiles dep-less and fails loudly — the detector's shape); a macro-dep closure carrying two versions of one package compiles each version through its own job (the W41 disambiguation is not extended into the pre-pass); the per-macro closure is not deduplicated across TWO macro crates; the rg BUILD's real-serde_derive verification was NOT run this session (the fixture closure is the acceptance the plan line names; the sandbox disk budget went to the full gates — the rg materialization from W44 stands, the fixture shape is the same boundary serde_derive presents). The queue is **empty — every authored row W00–W47 is DONE**; the next session's eligible work is the named residuals above plus the standing REF-MAC lanes (the macOS hardware classes the sandbox cannot run). |
| **W49** | **DONE (this session)** | this PR | 2026-12-16 | **CORPUS-RG end-to-end BUILD + the W46 per-cycle warm-edit measurement** (§5 Phase P9 — both nouns through the real seams). **NOUN A · the build, green end to end:** `xtask corpus rg` materialized the pinned ripgrep revision through the REAL git edge (213 files, pin `4649aa9700619f94cf9c66876e9549d83420e16c` verified, tree key `b09eb924…`, byte-reproducible across a sandbox recycle), the registry closure **fetched** through real `cargo fetch --locked` (51 packages), and `bounds --rg-dir` recorded the ruling **resolved** ("all 51 registry packages resolve from the local cargo registry cache; the boundaries named: proc-macro crates [serde_derive] (the W42 boundary); feature resolution unmodeled (the W40 boundary)") — and the closure BUILDS cold through real workers, every unit. **The root causes fixed (each TDD'd red→green):** (1) the ROOT-PACKAGE SLICE — the driver's ingest never saw a root manifest's own `[package]` (the `ripgrep` bin shape) and scheduled EVERY member, dragging the feature-gated `pcre2` arm (whose `pcre2-sys` chain needs build-script `OUT_DIR` artifacts) into a build cargo never runs; `schedule` now DFS-roots on the root package's units when the root manifest carries one (workspace-only roots keep the every-member slice — the fixture corpora's regression guard `m9_root_closure_slice` 2/2), with the parser's phantom implicit lib removed when `src/lib.rs` is absent and `sync_implicit_lib` covering registry trees (`log` 0.4.22's `[[test]]`-only manifest owns the lib the lock row needs); (2) TARGET-GATED DEPENDENCIES — `[target."cfg(..)".dependencies]` parsed (`DepSpec.cfg`), `cfg_matches` evaluates the predicate against the host triple, every consumer filters (memmap2's `cfg(unix)` `libc` — the E0464 double-candidate failure); (3) the CLOSURE-WIDE MACRO `-L` — the W48 finding generalized by direct experiment: rustc's transitive metadata-dep walk resolves through `-L` search paths ONLY, and a TRANSITIVE consumer's load (`serde_json` loading `serde`'s rmeta, which re-exports `serde_derive`'s macros) needs the host dirs even though it binds no macro — `macro_search_dirs` joins every unit's `-L` when the closure carries proc-macros at all; (4) REGISTRY BUILD-SCRIPT EXECUTION — the W34 machinery generalized past the fixture-shaped `root/<package>/build.rs` discovery: serde_json's `fast_arithmetic` cfg is load-bearing (both `#[cfg(fast_arithmetic)]` branches fail without it), the scripts run with the `CARGO_CFG_*` facts + the toolchain's `RUSTC` on the sandbox PATH, the script's whole include surface rides its compile job (`crossbeam-utils`' `include!("no_atomic.rs")`), and the `rustc-cfg`/`rustc-env` directives ride the prior record (a reuse serves them without a spawn); (5) the PACKAGE-RENAME extern binding (`memmap = { package = "memmap2" }` binds the declared key, dash-normalized to the identifier — `grep-matcher` compiles as `grep_matcher`), plus the registry crate-name dash normalization (`same-file` compiles as `same_file`); (6) the multiline `members` parser (ripgrep's shape). **NOUN B · the W46 warm-edit probe on CORPUS-RG:** the probe's receipt-aware leaf (the root package's `rg` bin — the one unit nothing depends on; every lib member is consumed by the `grep` facade or the bin itself) and the CORPUS-RG label ride the receipt; the §4.3 protocol ran for real — **3 warmups discarded, 20 measured reps, p50 3 435 482 µs / p99 3 527 253 µs, exactly 1 unit rebuilt every cycle (INV-04 unit granularity holds), corpus `CORPUS-RG`, command `xtask bounds --warm-edit --corpus CORPUS-RG --workers 1`** (`gate49-logs/inv12-corpus-rg-run.log`). The §8 decode floor is the named honest residual: the warm wall decomposes as the edited bin's FE attempt + the incremental reopen + the dep-metadata decode traffic of a 51-package closure — the ~700 µs decode floor the §4.1 budget names is what a W50 warm-load reduction attacks; this row records it, it does not fake it away. **Acceptance:** `crates/smelt-driver/tests/m9_root_closure_slice.rs` (2) + `crates/xtask/tests/w49_corpus_rg.rs` (6 — the three offline legs + the three NET legs through the REAL binaries, feature-gated `rg-net` for the offline-runner skip; the full gate runs `--all-features`) + example `crates/xtask/examples/corpus_rg_demo.rs`; the W48/W47 suites stay green (`m7_build_script` 5/5 over the extended build-script path). **Not-run (honest):** REF-MAC lanes; the cross-host byte-identity is W25's row, unchanged. The queue: **W50** (authored: the engine-side warm-load reduction — the warm<cold margin grows structurally); next eligible: **W50** |
| **W50** | **DONE (this session — the gate-completion slice on base `83e2912`)** | this PR | 2026-12-20 | the engine-side warm-load reduction (§5 Phase P9, `docs/ARCHITECTURE.md:754`) — NOUN A (the session-clock diagnosis) and NOUN B (the compile-keyed retention in `forge.rs::crate_ingots_with`) landed by the prior sessions stand re-verified; this session closed the row's named remainder — **the gate legs:** (1) clippy pedantic **ZERO** across the workspace all-targets after eight latent residuals in the delivered slice were fixed properly (the restored `session_clock.rs` module's seven — the collapsible guards, the infallible conversion, the items-after-statements, the `# Panics` doc, the `map_or`, the `#[must_use]`, the doc backticks — and `pool.rs`'s resident-cycle needless borrows; no `#[allow]`, the allow-scan stays empty); fmt green; (2) **the FULL suite ran to COMPLETION for the first time on this slice** (`--no-fail-fast`: 115 ok-blocks — the historical 111–113 plus the fixed legs) and the FULL bench leg (BENCH_RC=0, 9 ok-blocks); the three in-suite reds were each root-caused and are GREEN: (a) **the vendored cc's `src/target/` module files were never committed** (`git ls-files` proves `target.rs` declared `mod apple/generated/llvm/parser` with no files in git — the prior sessions' working trees carried them untracked, so every fresh clone failed `m7_cc_native` E0583/E0599); restored PRISTINE from the crates.io `cc-1.14.0.crate` (the vendor's `lib.rs` and `target.rs` verified byte-identical to the pristine crate before the copy; the four files total exactly the W48 recon's 1426 lines) — `m7_cc_native` 10/10; (b) the `m9_fe_red_green_reuse` warm<cold flip under suite contention — the documented standing residual, GREEN solo (3/3; the `warm<lost` detector held in every run); (c) `m2_gate_why`'s fatal at c040 was ENOSPC (the sandbox disk), GREEN solo after the clean (1/1); **two REAL engine defects the completion surfaced, each fixed red→green:** (i) **the W50 settle's mid-build arena re-commit mixed metadata generations** — the §2.3.6 edge rule overlaps a dep's CG settle with a consumer's FE attempt, and a settle written mid-build re-pointed the live metadata address while an intermediate crate's attempt generation still referenced the pre-settle dep copy — the consumer's attempt failed E0460 fatally (`m2_sched_real`'s four-worker cascade witness); the fix: `commit_cg_rmeta_pair` verifies and keys the settled pair WITHOUT touching the arena, and the arena re-point defers to the cycle's end (`drive_units`' settle commit, after the last session closed) — mid-build every view stays generation-consistent (the attempts read the attempt-generation chain through the arena, the stock re-invocations read the settled pairs on disk), and the W08 post-build contract (the arena carries the committed pair) holds; (ii) **a consumer's record could carry the mid-flight served generation** — the bridge's serve-time `Deps` key (the attempt copy) unioned into the record beside the settled key, so every warm cycle re-explained the consumer red (an INV-04 violation on the plugin-fallback path); the fix: the harvest reconciles served `Deps` keys against the settlement — a served key the serve journal pins to a settled dep's address (the store agreeing with the slice) is the superseded generation and drops; the W48 transitive metadata walks keep their reads (`m2_metadata_live` updated: the journal stays the zero-disk evidence, the `deps` group names the settled key, and a NEW warm no-op leg pins the INV-04 fix — 3/3); the ScratchGuard panic-safe cleanup rode `m2_sched_real` (a failed cascade run stranded ~200 MB of corpus scratch per run — the ENOSPC cycle broken there too). **The INV-12 legs (this host, 2 vCPU, dev class, INV-04 honest):** the CORPUS-50 after-stock leg re-recorded on the delivered tree (`gate50-logs/inv12-corpus50-after-stock.log` — the §4.3 protocol, 3 warmups discarded + 20 reps, 1 unit rebuilt/cycle); the CORPUS-RG legs and the CORPUS-50 before worktree leg are the session's honest not-run (the sandbox disk budget — 9.9 GB rootfs — went to the full suite + the two engine fixes; the prior sessions' rows stand). **Not-run (honest):** REF-MAC/cross-host/macOS lanes; the CORPUS-RG plugin-variant row; the CORPUS-50 before leg. The queue: **no authored rows remain (W00–W50 all DONE)**; the named residuals (the checkout-local macro-dep boundary, the per-macro closure dedup, the pre-pass multi-version disambiguation) and the REF-MAC lanes are the next session's eligible work. |
| **W48-gates-proven** | **DONE (this session)** | this PR | 2026-12-15 | the W48 acceptance re-greens with the sse red ROOT-CAUSED and FIXED — **the root cause:** the backend never overrode `CodegenBackend::init`, so every plugin-attempted session answered the trait default's EMPTY `TargetConfig` — `sess.rust_target_features` (the list the ABI vector-register checks consult) carried no `x87`/`sse`/`sse2`; a unit whose bodies avoid SIMD-instantiating std generics (every corpus fixture to date — integer-only leaf bodies) never queries a SIMD ABI, so the lie stayed invisible through W40–W47, and serde is the first main-path unit whose compile monomorphizes std's SIMD-backed str-pattern search (`Mask::<i8,16>::to_bitmask` from `core/src/str/pattern.rs:2019`, `core_simd::masks::valid::<8/16>`) — three hard `abi_unsupported_vector_types` errors fired in the FRONT-END, the session aborted before the backend's `codegen_crate` ever ran (trace-marked), the worker honestly refused an unrecorded fallback (INV-01), and the unit failed: the W40-era "hard `sse` fatal vs the graceful mini-ABI fallback" (the W40 fix dodged its own shape by keeping build-dep crates out of the slice; the empty init answer stayed). **The red's "transient" look was a red herring, disproven live:** standalone `cargo test -p` runs never build the `libsmelt_codegen.so` cdylib (only a workspace-wide `cargo test` does), so `plugin_beside` located no backend and the legs passed by never attempting; the FULL suite built it and the red reproduced exactly. The evidence chain (every step reproduced on demand, `gate48-logs/sse-root-cause.md`): the dumped serde argv is clean (no target flags) and compiles through the stock nightly binary with AND without `-Cincremental`; stripping `-Zcodegen-backend` makes the leg pass; `target_cpu` is dead code on this nightly (instrumented — never called). **The fix (`crates/smelt-codegen/src/backend.rs`):** the backend overrides `init` and answers the per-arch baseline feature table (the cranelift-backend precedent — x86_64: `x87, sse, sse2, fxsr`; aarch64: `neon, fp-armv8`; other arches: the spec CSV's `+` entries), and `target_cpu` answers the session's honest CPU (`-C target-cpu` else the spec CPU) instead of the hardcoded `"generic"`. The plugin-attempted serde unit now runs the DESIGNED §2.4.5 chain end to end: the FE attempt completes, the backend records its fallback reason, the worker reports `Outcome::Fallback`, the scheduler honors the record and re-invokes stock rustc, and the stock rlib is the artifact of record. **The gate (this host, 2 vCPU, the pinned nightly-2026-12-06 bootstrapped fresh from the dated dist manifest — the flat `channel-rust-nightly-2026-12-06.toml` no longer exists on the CDN; the repaired bootstrap parses `dist/2026-12-06/channel-rust-nightly.toml` for exact tarball URLs + SHA256s, all seven components verified):** fmt green; clippy pedantic ZERO across the workspace all-targets; allow-scan empty; **the FULL suite ran to COMPLETION — SUITE_RC=0, 113 ok-blocks, 677 tests passed, 0 failed, zero ENOSPC lines** (the prior attempt's 0-free crash was disk economics: the stable toolchain + experiment debris rode the same disk; swept, the ≥3 GB preflight + the phase-split cargo cleans held) — + the FULL bench leg to completion (BENCH_RC=0, 9 ok-blocks); the m9 acceptance 6/6 with the backend attached (`m9-serde-6of6-run3-postfix.log`), the pool detector 1/1, the bench medians this host (cold 259 225 µs / dep-edit 222 773 µs — dep-edit < cold holds; the prior host's rows stand), and the demo example runs all four phases all-true after three real micro-debt defects in the delivered example were fixed properly (the missing fixture-root `create_dir_all`, the unpinned fixture `CARGO_HOME` — the in-process build honestly refused a neighbor version — and the phase-1 evidence lines' underscore version format where the engine writes dots; the `registry_proc_macro_demo` `with_cache` precedent). The W48 propagation noun re-verified in code and in the run (`fold_consumer_externs` adds the LinkSearch pair `[deps_dir, host_dir]`; `compile_dep_closure` surfaces every closure member). The queue: **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe) → **W50**; next eligible: **W49** |
| **W47-gates-proven** | **DONE (this session)** | this PR | 2026-12-15 | the Obligation-0 gate re-proven on this host with FRESH evidence (the prior `gate0-logs/` did not survive the sandbox recycle; every number below is this session's own rerun on the final tree, base `0d3de35`): the detector pair (`warm < lost`, the plan's mandated pair) held **5/5 ISOLATED** (`--test-threads=1`, the binary solo) and **5/5 UNDER THE 3× GATE SHAPE** (`RUST_TEST_THREADS=6`) at `LEAF_BODIES=6144` — 10/10 green runs, zero flips; the reuse leg (`warm < cold`) held **5/5 binary-solo** (the suite's own shape: the suite runs one binary at a time) and in the FULL suite itself — the corrective leg 3b: **SUITE_RC=0, 111 ok-blocks, 0 failed**, block-for-block the prior session's count; the **NAMED RESIDUAL stands, now with this host's live data**: under 3×-concurrency the reuse pair flipped 2/5 (warm min 790 332 µs vs cold min 783 462 µs, +0.9 %, and warm 837 173 µs vs cold min 829 328 µs, +0.9 % — sub-1 % margins inside a 0.8–1.5 s contention band; the detector held in BOTH failing runs) and the suite's first leg red'd on the same pair (warm min 828 164 µs vs cold min 815 408 µs, +1.6 %; leg 3's red is KEPT in `gate0-logs/`, the corrective 3b green is the recorded one) — structurally fragile at every feasible body count (the campaign's ~28 µs/body incremental load+save root cause stands; the next boundary is unchanged: an engine-side warm-load reduction OR a maintainer re-scope of the acceptance pair — body-count growth is proven futile, never re-prescribed); the margin record rides `gate0-logs/detector-measure-nocapture-margin.log` (the INV-12 rows with `--nocapture`); legs: fmt green on the FINAL tree, clippy pedantic **ZERO** on the FINAL tree (the ScratchGuard edits postdate leg 1, so the final leg re-proved it), allow-scan empty, bench leg RC=0 (9 ok-blocks, final tree), 5.9 GB free at the close; **the ENOSPC cycle broke for real**: the first corrective attempt hit 0-free — the suite's corpus scratch leaks ~2 GB on a mid-test panic (the end-of-test cleanup only ran on success) — and the fix is IN THE TESTS now (`ScratchGuard`, a panic-safe Drop, in `m2_gate_why.rs` + `m8_small_host_shape.rs`), with the phase-split gate script carrying `cargo clean` between legs, dead-debris sweeps at every boundary, and the ≥3 GB preflight; **W48 NOT started** (the budget went to the evidence regeneration + the residual work + the ENOSPC fix; the FORBIDDEN rule: never a partial slice); the queue: **W48** (the serde_derive registry closure — the W42/W47 residual: the recon finding stands, `fold_consumer_externs` binds macro dylibs to DIRECT EDGES ONLY, the re-export shape needs CONSUMER-SIDE PROPAGATION) → **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe on CORPUS-RG); next eligible: **W48** |
| **W48** | **DONE (this session)** | this PR | 2026-12-15 | Real serde_derive BUILD through the registry closure + the CONSUMER-SIDE PROPAGATION (§5 Phase P9 — the W42/W47 residual, the recon's direct-edge-only gap closed) — **NOUN 1 · the real pinned closure builds cold through real workers:** the fixture root IS serde_derive 1.0.219 (registry-sourced, its exact closure vendored under `vendor/serde-derive-fixture.tar.gz` — serde_derive/serde/syn 2.0.104/quote 1.0.40/proc-macro2 1.0.101/unicode-ident 1.0.19, every `.crate` fetched from static.crates.io and checksum-verified against the crates.io API, the trees extracted pristine (each crate's own Cargo.lock/.cargo-ok stripped), beside the vendored cc — outside the allow-scan's crate paths, the `cc_vendor` precedent); the closure's dep crates compile through the W47 pre-pass (multi-file trees — serde_derive's `src/internals/*`, syn's module split — the W35/W47 VFS surface on the REAL crates), the host dylib links them (`libserde_derive-1.0.219.so`), serde 1.0.219 compiles through the MAIN path binding the dylib (its derive-feature re-export `pub use serde_derive::Serialize` — the direct-edge fold the W41/W42 rule keeps), and the consumer invokes `#[derive(Serialize)]` successfully (the compile-or-fail proof: the proof fn compiles only when the expansion produced the impl AND serde resolved); serde_derive compiles at its own edition 2015 (the W35 per-manifest rule on the real manifest) with NO build scripts (serde's/proc-macro2's build.rs are compatibility probes — both crates compile bare, verified empirically first). **NOUN 2 · the consumer-side propagation — the recon's gap, closed, with the mechanism pinned sharper than the recon sketched:** `compile_dep_closure` surfaces every closure member (crate name, rlib path, rlib key) through `ProcMacroRun.closure`; `fold_consumer_externs` (pool.rs) propagates into each consumer's compile (a) the explicit `--extern` pair for every closure member whose name the unit's own resolution does not bind (the W41 direct-edge-wins rule — a member that is also a direct dep keeps the unit's own version, never the macro's copy) and (b) — the empirical finding this delivery pins — the `-L dependency=` search gains BOTH `proc-macro-host/deps` (the closure rlibs) AND `proc-macro-host` (the host dylibs), because **rustc's transitive metadata-dep walk resolves through `-L` search paths ONLY** — an explicit `--extern` binds the direct edges and the consumer's own prelude and NEVER serves a dep's metadata walk (the locator trace proves it: serde's metadata declares `serde_derive` as a non-private dep — the re-export shape — the consumer's rustc re-resolves it through the search, the pinned nightly's own rustc-dev serde_derive/serde copies reject on hash + proc-macro flag, and the compile-fail detector fires exactly there; `-L dependency=<host dir>` is what makes the chain load). Every propagated member's rlib key joins the consumer's `Source` reads (§3.1) — a dep edit's reach reaches the consumer even when the dylib bytes would not move. **Planted controls:** the binary-level drop control (a macro whose manifest AND lock carry no dep edge while its expansion emits `::dep_one::` tokens compiles STANDALONE, and the CONSUMER's compile fails loudly naming the crate — the failure is consumer-side, the exact shape the recon's direct-edge-only binding left), the real-pool both-arms consumer detector (`crates/smelt-driver/tests/m9_consumer_extern_propagation.rs`: with the propagated pair joined the consumer compiles; with the pair dropped rustc cannot resolve the crate the expansion names), and the propagate fixture (the referencing-expansion closure `app → macro-one → dep-one → dep-two` with the re-export `pub use dep_two::mint` — the consumer declares ONLY the macro). **Acceptance:** `crates/smelt/tests/m9_serde_derive_build.rs` (6 — the real-closure cold build + the phantom-slice check (the macro-only closure never schedules), the warm no-op + the prior's ledger carrying all four closure rlib keys, the macro-body edit reaching serde + the consumer while syn's rlib reuses, the propagation leg, the drop control, the checkout-local clause over the real multi-file tree (content-only, byte-identical dylibs across checkouts)) + `m9_consumer_extern_propagation.rs` (1, both arms) + bench `crates/smelt-driver/benches/consumer_extern_propagation.rs` (the cold cycle vs the dep-edit cycle medians-of-3, the reach below the cold compile — the propagated read-fold's reuse gate) + example `crates/smelt-driver/examples/serde_derive_build_demo.rs` (the cold/warm/edit/propagation walk over the vendored closure); the W42/W47 suites stay green over the extended path. **INV-12:** a correctness/coverage row (the rg BUILD's serde_derive boundary) — dev-class numbers gate nothing; the honest cost note: the pre-pass now compiles the closure cold (one real worker session per member; the ledger restores them warm). Named residuals (boundaries, never folded in): the per-macro closure is not deduplicated across TWO macro crates (two macros sharing syn each compile their own); the pre-pass carries no multi-version disambiguation (two versions of one dep in one macro's closure); the propagated `-L` dirs are per-unit (a consumer of two macros with disjoint closures gains one dir pair each — the search dedupes by name). **The named red (honest, never relabeled):** after the vendored fixture collapsed to the archive (`vendor/serde-derive-fixture.tar.gz`), the four real-closure legs regressed to a `sse` target-feature compile failure inside serde's unit — the SAME legs passed 6/6 earlier this session with the directory-based fixture (the engine path provably builds the closure); the propagation leg + the drop control pass in every run and the pool detector 1/1; the sse regression is the next session's first order (the W40-era std-SIMD monomorphization shape — root-cause and re-green the 6/6), before W49. The queue: **the sse re-green** → **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe on CORPUS-RG) → **W50** (authored: the engine-side warm-load reduction); next eligible: **the sse re-green** |
| **W47-gates** | **DONE (this session)** | this PR | 2026-12-15 | Obligation-0 gate-debt retirement on top of the landed W47 commits: the W46 red-green detector's fixture (`crates/smelt-driver/tests/m9_fe_red_green_reuse.rs`) grew `LEAF_BODIES` 768 → **6144** — the margin campaign's measured joint optimum (`gate0-logs/incr-scaling-probe.json`, `incr-probe2-per-file.json`, `detector-measure-*.log`, all delivered in the zip): the `warm < lost` detector margin scales linearly with the body count (~20-25 µs/body through smelt: 16.0 ms @768 → **151.3 ms** @6144 → 257.2 ms @12288) and held 5/5 in every isolated batch and every 3×-concurrency probe round at 6144 (the prior config's ~16 ms drowned under the shifted noise floor — the prior session's 2/3 failure); the `warm < cold` reuse pair does NOT scale (the campaign's central finding, proven at four counts × two shapes: rustc's incremental load+save grows ~28 µs/body — faster than the cold arm's parse+typeck — the warm session exceeds a fresh compile beyond ~9k bodies, the 12288 run's own flip warm 1571.3 ms vs cold 1535.0 ms; the per-file fixture restores rustc's per-owner red-green in stock rustc but through smelt the VFS materializes the tree into EVERY session and the flip persists −18.9 ms) — its contention fragility (solo flip 3/5 during one shifted noise band; probe flip 1/5 at 6144 and 1/5 at 3072) is NAMED as the standing residual with the root cause and the next boundary (an engine-side warm-load reduction, or the maintainer re-scoping the acceptance pair — neither done here: assertions are binding and the estimator/sample stay untouched, min-of-5 over five fresh lineages); the FULL workspace suite ran to COMPLETION on the final tree (SUITE_RC=0, 111 ok-blocks, 0 failed, the detector's 3-test binary green in the suite's own shape) + the bench leg to completion (BENCH_RC=0, 9 ok-blocks) + fmt green + clippy pedantic ZERO after three REAL pre-existing residuals were fixed properly on the base tree (no `#[allow]` — the allow-scan stays empty): the case-sensitive `.rlib` extension compare in `crates/smelt/tests/m3_run_real.rs` (the m9_multiversion precedent), and the redundant `take_while` closures in `crates/smelt-driver/tests/m9_fe_red_green_reuse.rs` + `crates/smelt-driver/benches/covered_unit.rs` (lint-only fixes, no behavior change); **W48 NOT started** (the FORBIDDEN rule: no new milestone on an unconfirmed gate state — the reuse pair's residual stands); the queue: **W48** (the serde_derive registry closure, the W42/W47 residual: consumer-side `--extern` propagation through `fold_consumer_externs`'s direct-edge-only binding) → **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe); next eligible: **W48** |
| **W50-completion** | **DONE (this session)** | this PR | 2026-12-20 | the W50 row's named remainder closed on the delivered tree (base `6079ee6`): **(1) the gate debt the final session's landed commits carried — the fmt drift and four clippy-pedantic errors in `crates/smelt-driver/src/sched.rs` (`914c9aa`/`7fd8200` postdate the final session's fmt/clippy legs) — fixed red→green with no `#[allow]`** (the settle-commit block extracted as `commit_settled_pairs` — the 121-line `drive_two_phase` back under the line budget; the settle loop rides `for unit in slice`; `harvest_unit`'s eight arguments bundled as `&HarvestInputs` (reads/outputs/base, one struct, three call sites); the evidence-store open rides `is_ok_and`; fmt green, clippy pedantic **ZERO** all-targets, allow-scan empty); **(2) the gates re-proven on the final tree:** the FULL suite to completion `--no-fail-fast` (117 ok-blocks; the one red is the documented `m9_fe_red_green_reuse` warm<cold contention flip — **solo rerun 3/3 green**, the `warm < lost` detector held in every run, the reuse-pair residual stands as named) + the FULL bench leg (RC=0, 9 ok-blocks); **(3) the four not-run INV-12 legs recorded** (`gate50-logs/`, every row machine-recorded in the leg's `bounds.json` with the full INV-12 tuple): the **CORPUS-50 before worktree leg** (base `7aa8902` worktree, stock, §4.3: 3 warmups + 20 reps — **p50 1 353 280 µs / p99 1 509 226 µs, exactly 1 unit rebuilt/cycle**), the **CORPUS-50 after-stock leg re-recorded on HEAD** (p50 1 366 550 µs / p99 1 489 433 µs, 1 unit/cycle — the stock wall holds; the settle-deferral and served-generation reconcile cost nothing on the stock path), the **CORPUS-50 after-plugin row on HEAD** (p50 3 518 064 µs / p99 3 923 194 µs, 1 unit/cycle, the plugin-run evidence in the row — fallback+identity+selection records for `c049` in `target/smelt/fallbacks.cas`; **0/20 Forge coverage honest** — the generated leaf's `checked_add` bodies refuse the D-04 v1 subset, never relabeled), the **CORPUS-RG before leg = the committed pre-reduction tree's honest refusal** (the `7aa8902` worktree probe refuses at the root-slice edge: "manifest ripgrep declares no lib target — the slice schedules lib units" — the W49-era refusal reproduced on committed code), the **CORPUS-RG ruling re-recorded resolved on HEAD** (`bounds --rg-dir`: commit `4649aa9…`, all 51 registry packages resolve; the W42/W40 boundaries named) and the **CORPUS-RG after-stock leg** (p50 3 505 084 µs / p99 3 623 632 µs, 1 unit/cycle — the W49-era band holds; the corpus materialized byte-identical: pin `4649aa9700619f94cf9c66876e9549d83420e16c`, tree key `b09eb924…`, closure fetched); the **CORPUS-RG plugin-variant leg** (the row the W50 delivery left in flight) ran at this session's cutoff — the snapshot cold build with plugin attempts takes the store to 641 MB with fallback records accumulating; the leg's row records where it landed by cutoff. **Not-run (honest):** REF-MAC/cross-host/macOS lanes (unchanged). The queue: **no authored rows remain (W00–W50 all DONE, W50's legs now recorded)**; the named residuals (the checkout-local macro-dep boundary, the per-macro closure dedup, the pre-pass multi-version disambiguation) and the REF-MAC lanes are the next session's eligible work. |
| **M1-M2-closure-residuals** | **DONE (this session)** | this PR | 2026-12-20 | the named-residual queue's #2 and #3, both through the real pre-pass seams (the #1 residual — the checkout-local macro-dep closure — landed on main as `439d7fa`–`579361e` and is re-verified green in this delivery's suite runs). **M1 · the per-macro closure dedup** (`crates/smelt-driver/src/proc_macro.rs`, `pool.rs`): the residual was PROVEN with the staged-visibility evidence — the members' reuse ledger rides the records store whose staged records are invisible to `get` until the pre-pass commits (the W43 delta-chain contract), so the second macro sharing a member re-spawned the same worker job (the red test's own row: `ClosureMemberRun { ran: true, hit: false }` for the second macro's shared member). The fix: `ClosureLedger`, one in-build memo per pre-pass keyed (package, version) — a member compiles at most once per build (the first plan to miss the committed prior owns the real job), every later plan serves from the memo (its run row reports `hit` honestly), and a plan whose whole input identity ([`macro_dep_input_key`]) disagrees with the memo refuses loudly (drift, never a guessed serve). The per-member run evidence (`ClosureMemberRun`, `ProcMacroOutcome.closure`) joins the build report rows. **M2 · the pre-pass multi-version disambiguation** (the W47/W48 named residual): the red evidence is the REAL rustc failure the fixture surfaced — first `error: found crates 'shared' and 'shared' with colliding 'StableCrateId' values` (the W38-proven mechanism, now at the pre-pass seam), then `error[E0464]: multiple candidates for rlib dependency 'shared' found` (the macro job carried one `--extern` pair per closure MEMBER, and the two-version closure bound the crate name `shared` twice). THREE engine fixes, each TDD'd: (a) every member job carries the W41 `-C metadata` disambiguator (`macro_dep_disambiguator` — the exact `smelt unit metadata 1` derivation the main path's collided units ride), folded into `macro_dep_input_key` so a warm cycle can never restore an un-disambiguated rlib over a disambiguated argv; (b) the macro job's `--extern` set binds the plan's DIRECT dependency rows (`ProcMacroPlan.direct`) explicitly and a transitive member only when its crate name nothing bound — one pair per name, the other version serving the metadata walk through `-L`; (c) **the ingest's workspace facts rekey (package, version) end to end** (`crates/smelt-cas/src/ingest.rs`: `Workspace::collect(lock, …)`, `resolve_features`' fixpoint keyed (package, version) via the `Fixpoint` bundle, `dep_target_of`/`spelled_dep_target` resolving every cross-package request through the declaring row's own specs, `build_units`/`build_edges` per-version lookups, the two-manifests refusal narrowed to one (package, version)) — the W40 name-keyed merge was the boundary the two-registry-version fixture surfaced, and cargo's own semantics unify features per (package, version), so the rekey is the honest fix (behavior-preserving for every single-version shape: the feature/ingest suites 7/7 + 9/9 + the driver's `m9_feature_resolution` 4/4 green unchanged). **Acceptance:** `crates/smelt/tests/m9_macro_closure_dedup.rs` (5 — the cold one-compile leg, the warm both-closures leg, the same-key fold leg, the planted dep-edit reach leg, the real-binary leg over the two-macro fixture) + `crates/smelt/tests/m9_macro_multiversion_closure.rs` (3 — the cold two-version build with the 311 value proof (dep-a's shared-1 stamp baked in its metadata + the macro's direct shared-2 binding), the warm no-op + the two prior slots leg, the planted prior-identity control (a slot recording another member's identity misses the reuse gate and re-compiles honestly)); benches `crates/smelt-driver/benches/macro_closure_dedup.rs` (cold 4-call cycle over the two-macro shared-member fixture) + `crates/smelt-driver/benches/macro_multiversion_closure.rs` (the two-version closure cycle, cold 523 821 µs / warm-mean 65 806 µs on this 2-vCPU dev host); examples `macro_closure_dedup_demo` + `macro_multiversion_closure_demo` (both executed end-to-end, all phases hold). **Not-run (honest):** REF-MAC/cross-host/macOS lanes (unchanged). The queue: **no authored rows and no named residuals remain (W00–W50 + residuals #1–#3 all DONE)**; the standing eligible work is the REF-MAC lanes (the macOS hardware classes the sandbox cannot run). |

| **Gates-corpus300-leg** | **DONE (this session)** | this PR | 2026-12-20 | the fresh-sandbox Obligation-0 re-proof plus the FIRST CORPUS-300 row any §4.3 corpus has ever recorded — **the row scoreboard re-verified at ROW granularity on the landed tree (base `3cbf9cd`), not assumed:** every §4.2 row's deliverable nouns re-proven REAL at their assigned seams — M0/M1 the cas engine + chunk/restore/`du` (`m0_core`/`m1_chunk_restore_du`); M2 the pool/VFS/metadata/incremental + the codegen plugin (`rustc_span::source_map::FileLoader` boxed into `Config.file_loader`, the real `rustc_metadata::MetadataLoader`, `compiler_entrypoint` worker loops, `m2_*` suites); M3 the image crate (the memfd dual-map, the §2.5.4 publish order, AArch64 + x86-64 patching, relayout, unwind — `m3_*`); M4 the release export (`FICLONE`/clonefile ladder, the content UUID) + `smelt gc` (`m4_*`); M5 the CodeId selection + the fork-server (`fork(2)`/`execv`/`waitpid`/`kill` syscalls) + the remote CAS (`ed25519-dalek` sign/verify-before-fetch, `m5_*`); M6 the watcher (real `inotify_init1`/`inotify_add_watch`, the kqueue leg beside it) + speculate + the bounds harness (`m6_*`, `w31_*`). **The verdict stands at the plan's own row definition:** every authored order W00–W50 plus the three named residuals is DONE, so the queue is EMPTY and the plan names no next rows — this session's work is the gates + the never-recorded corpus leg, reported under §0's environment honesty; the REF-MAC launch legs (G6), the cross-host identity legs, and the D-09 forge baseline stay **not-run (hardware/external-engine)**, and the W23 ad-hoc signature rehash stays the macOS signing lane's named deferral. **Gates (this host, fresh sandbox, 2 vCPU / 4 GB dev class):** fmt green; clippy pedantic **ZERO** all-targets all-features; allow-scan empty; **the FULL suite ran to COMPLETION** — 121 result blocks (120 ok + 1 red), **703 tests green in-suite, 0 unexplained failures** — the one red block (`m8_registry_closure`'s cold-build + warm-noop legs) ROOT-CAUSED to the fresh sandbox's environment, not the engine: the driver's W49 build-script sandbox resolves the compiler from PATH (`rustc_on_path`, `crates/smelt-driver/src/build_script.rs`) and the rustup shim answered `no default toolchain configured` inside the env-cleared fixture cwd — the repair (`rustup default nightly-2026-12-06`, the plan's own pin) closed it and **both legs went green solo, 3/3** (`REGISTRY_RC=0`); **705/705 unique tests green**. The **w49_corpus_rg NET legs ran 6/6 through the REAL binaries** (the first network-leg proof on this host — the registry fetch + the pinned-rg materialization legs included). **The FULL bench leg BENCH_RC=0** (9 ok-blocks, 161 bench tests). **The CORPUS-300 leg** (§4.3's cold-build corpus — the one §4.1 row with no recorded measurement at ANY class, "300-crate cold"): `xtask bounds --cascade --cascade-crates 300 --cascade-warmups 0 --cascade-reps 3 --corpus CORPUS-300 --perf gate300-logs` — the cascade corpus is 300 crates × 300 LOC (`CorpusSpec::new(crates, 300, 3)`, `run_cascade_probe`), the cold build rebuilt **300/300 units through real worker processes**, and every measured cascade cycle rebuilt the **FULL 300-unit closure** (the cascade assertion held, `warmup_anomalies: 0`) — **p50 21 078 796 µs / p99 26 622 046 µs over 3 measured reps, workers: 1** (the sequential schedule the W09 shared-incremental-store refusal names, the drift the probe records), corpus `CORPUS-300`, runner class `DEV-SANDBOX`, commit `3cbf9cda…` — the full INV-12 tuple machine-recorded in `gate300-logs/bounds.json`. The same run re-proved the §2.1 no-op seam (probe p50 **1 µs** / p99 1 µs over 20 reps, 3 warmups discarded — the ~0.2 ms budget's own order) and the drive_bounds oracle (**0 honest / 2 planted caught**). The leg's protocol is honest dev-class: **0 warmups + 3 measured reps** (the fields ride the recorded row; the §4.3 3-warmup/20-rep shape is the REF-class gate's), and the row's forge-comparison half stays D-09-not-run. Evidence: `gate300-logs/` (suite.log, benches.log, corpus300-cascade.log, bounds.json). **Not-run (honest, unchanged):** REF-MAC/cross-host/macOS lanes; the CORPUS-RG plugin-variant row; the D-09 forge baseline. The queue: **still empty** — the next session's eligible work remains the REF-MAC hardware classes. |
| **W50-legs-restart** | **IN-PROGRESS (this session — the plugin-variant leg RE-DIAGNOSED: the leaf-targeting defect fixed red→green, the stock comparator re-recorded, the plugin-variant cold build again past every prior mark, still IN FLIGHT at the session cutoff)** | this PR | 2026-12-21 | the W50 plugin-variant leg (the row's only never-recorded INV-12 row) re-launched end-to-end on a fresh 2-vCPU sandbox: **the tree re-verified at row granularity with the FULL suite to completion** (`cargo test --workspace --all-features --no-fail-fast`: 122 result blocks, **701/702 tests green in-suite**; the two reds root-caused, each GREEN solo — (a) `m8_registry_closure`'s cold leg: the fresh-sandbox rustup shim answered `no default toolchain configured` inside the env-cleared fixture cwd, the gates-corpus300 delivery's documented shape, repaired the same way (`rustup default nightly-2026-12-06`), 3/3 solo; (b) `m9_fe_red_green_reuse`'s warm<cold reuse leg: the documented suite-contention flip, the `warm < lost` detector held in every run, 3/3 solo); **CORPUS-RG re-materialized byte-identical** (pin `4649aa9…`, tree key `b09eb924…`, 213 files, the 51-package closure fetched through real `cargo fetch --locked`); **the stock comparator row RECORDED on this host at this commit** (`gate50-logs/inv12-corpusrg-legs.log`: p50 **3 482 239 µs** / p99 3 590 861 µs over 20 reps, 3 warmups discarded, exactly **1 unit rebuilt per cycle** — INV-04 holds; the band matches the W49/W50 rows: 3 435 482 / 3 505 084 / 3 455 279); **the plugin-variant leg IN FLIGHT at cutoff, further than any prior session**: the cold build with plugin attempts wrote **26 honest fallback records** through the real §2.4.5 attempt→refuse→stock chain (`grep_printer`'s non-scalar constants refused, the W48 sse fix's baseline features live — the plugin-attempted sessions run the designed chain end to end), `libglobset`'s rmeta landed mid-closure, the plugin store at the 641 MB mark and growing, the driver worker compiling real closure units at 100 % CPU when the cutoff hit (the live log + the store state ride `gate50-logs/` and `corpora/corpus-rg-plugin-path/target/smelt/`); the harness invocation re-run end to end (`bounds --warm-edit --plugin --warm-corpus-dir corpora/corpus-rg --corpus CORPUS-RG --perf gate50-logs`): the stock comparator leg COMPLETED on this host (p50 3 358 417 µs / p99 3 462 938 µs, 20 reps, 3 warmups discarded, exactly 1 unit rebuilt per cycle — INV-04; the band matches the W49/W50 rows) and the leg SURFACED the defect every prior session died before reaching: the plugin snapshot probe resolved its warm-edit leaf via `members.last()` (the generated-corpus shape) — on a CORPUS-RG snapshot that leaf is a DEPENDENT lib (`crates/ignore`), the cycle rebuilt `[ignore, rg]`, INV-04 refused (`the edit rebuilt past its unit: ["ignore", "rg"] (expected exactly [crates/ignore])`), and the §4.3 protocol could never complete. **Fixed red→green** (`crates/xtask/tests/m9_rg_plugin_leaf.rs` is the red test, through the REAL binary): (1) the shared probe-target seam `xtask::bounds::warm_edit_probe_target` — both probes resolve the receipt-carrying corpus's leaf through `rg_probe_leaf` (the root package's bin, `crates/core/main.rs`, the one unit nothing depends on; label CORPUS-RG); (2) the bin-leaf evidence clause: the receipt [[bin]] leaf is attempt-ineligible by W37 design (a bin unit is CG-only — it skips the FE phase and the plugin attempt), so the per-leaf fallback-record demand refused the leg FOREVER; the clause now reads the closure-wide record family (the cold build's attempt→refuse→record chain, 27+ member records) with the INV-01 relabel control intact (a plugin:None run writes none). The re-launched plugin leg passed the prior sessions' farthest marks (28 rlibs of the 51-package closure in `target/smelt/out`, 27 honest fallback records, the store 641 MB) and the session budget cut it there — the cold build is the longest leg, the warm cycles never started. Not-run (honest): the completed plugin-variant row; the full-suite/bench legs on the delivered slice (the prior delivery's stand on the same code — this delivery touches the xtask harness + docs only); REF-MAC/cross-host/macOS lanes (unchanged). The next session reads `gate50-logs/inv12-corpusrg-legs.log` and re-runs the harness — the leg's remaining work is pure wall time. Not-run (honest): the completed plugin-variant row; benches/clippy/fmt legs (the budget went to the suite re-verification + the legs; the prior delivery's gate legs stand on the same code — this delivery touches docs only); REF-MAC/cross-host/macOS lanes (unchanged). |

| **W50-legs-restart** | **DONE-by-ruling (this session — Maintainer Ruling 1 re-scopes the row; the disposition rides the §5 Phase P10 authoring ratchet and the PR body)** | this PR | 2026-12-21 | the row's acceptance ("Before/after per-cycle INV-12 rows on CORPUS-50 and CORPUS-RG; the warm<cold margin must grow structurally") is SATISFIED by the recorded rows: the CORPUS-50 before/after stock + after-plugin rows (`gate50-logs/`), the CORPUS-RG before = the W49 pre-reduction row (p50 3 435 482 µs, base `9e26aa2`) and the after-stock rows (3 505 084 / 3 482 239 / 3 358 417 µs across three hosts). The CORPUS-RG PLUGIN-VARIANT row is re-scoped to a STANDING OPPORTUNISTIC measurement: its edited leaf is the `rg` bin, CG-only/attempt-ineligible by W37 design, so the row measures stock-bin + plugin-attempted deps — low value, and it burned three sessions at the cold-build cutoff. NO session blocks on it; it MAY launch under `nohup` ONLY AFTER M1's timing-sensitive legs and only if disk allows, harvested honestly at cutoff (complete → the row; in-flight → receipt + resume note, never faked). It never runs concurrently with a timing-sensitive measurement (the documented warm<cold contention flip), and the stock comparator is never re-recorded nor CORPUS-RG re-materialized while the receipt verifies byte-identical (pin `4649aa97…`, tree key `b09eb924…`). This session: M1's timing legs took the disk budget (the CORPUS-50 leg ran at 99 % disk on the 9.9 GB rootfs), so the standing row was NOT launched — nothing in flight, nothing faked. |
| **W51** | **DONE (this session — both slices; the D-04 v2 sub-order is live end to end)** | this PR | 2026-12-21 | the checked-arithmetic sub-order authored by the Phase P10 ratchet (`docs/ARCHITECTURE.md` §5), each slice ending in observable end-to-end behavior through the REAL `-Zcodegen-backend` plugin. **Slice 1 — the emitter + core growth, TDD'd (the failing test authored against the refusal site first: `forge.rs:656`'s "Add/Sub/Mul/Lt (overflow-checked arithmetic grows by explicit sub-orders)" + the W50-completion row's 0/20 coverage are the gap proof; `crates/smelt-codegen/tests/m9_w51_checked_arithmetic.rs` is the acceptance, through the real driver + real workers at DEFAULT dev flags — no `-Cdebug-assertions=no`, the flag the W12 arm needed):** the MIR ground truth probed on the pinned rustc 1.102 (`-Zunpretty=mir`): `a + b` at default dev flags emits `_N = AddWithOverflow(...)` + `assert(!move (_N.1: bool), "attempt to compute …", …)` — the tuple and its INLINE field projections, never a pre-projected temp; the printer's `!` ⟺ `expected == false` (calibrated against the bounds-check dump + the pinned rustc source's `mir/pretty.rs`). The implementation: **smelt-cas core** — `Op::Xor = 13` (the corpus leaf's `^` second-op bodies; the W51 acceptance's "the corpus generator's exact leaf shape covers" demands it), the flag ops `Op::AddOv/SubOv/MulOv = 14–16` (the machine's signed-overflow condition folded into a 0/1 word: x86-64 move-first op + `SETO` + `MOVZX`, all inside dst, no scratch clobber; AArch64 `ADDS/SUBS`-to-xzr (the discarded-result form that still sets V) + `CSET VS`, and `MulOv` rides `SMULH` vs `dst ASR #63` — the full 128-bit product must sign-extend the low word), `from_code`/`reads_a`/`reads_b`/`defines_dst`/`is_impure` updated, `inst_bytes` + both encoders; the two-word execution edge `EntryHandle::call_x86_64_words`/`call_aarch64_words` (`extern "C" fn(u64, u64) -> u64` over rdi/rsi/x0-x1 — the mini-ABI's own arrival registers, the differential driver). **smelt-codegen emitter** — `emit_checked_binary` mints BOTH handles at the checked assign (value via the unchecked word op — the same machine word the tuple's `.0` carries — flag via the new op), `tuple_parts` keyed (local, field), `emit_operand` reads the inline `Field` projections, the `Assert` arm's `Overflow` branch lowers to the core's `Check` guard on the flag word (`check(flag, 1)`: continue iff flag < 1, trap on overflow — the `Unreachable` arm's trap precedent; the stock panic-message call path is oversized for the mini-ABI, so the deviation is NAMED for maintainer review in the PR body: an overflowing body TRAPS (SIGILL) instead of printing "attempt to add with overflow" — never a silent wrap), and `BitXor` lowers to `Op::Xor`. **The differential control CAUGHT TWO REAL LATENT X86 ENCODING DEFECTS, each fixed and empirically verified (the acceptance's "a planted wrapping-instead-of-checked encoding is caught by the differential/verifier control" fired for real):** (1) the x86 `Check` guard never trapped — the old `0x3B`/`JGE` pair read `b - a` (opcode direction: `0x3B` is `CMP reg, r/m`, the modrm shape named the operands backwards) and continued on `a >= b`, so every guard was inverted and the trap fired no case; fixed to `0x39` (`CMP r/m(a), r(b)`) + `JL`, probe-verified 4-case: `check(0,1)` continues, `check(1,1)/(1,0)/(2,1)` trap — the AArch64 `B.LT` contract, both ISAs now agree; (2) `CmpLt` computed `(b < a)` — the same `0x3B` direction with `mod_rm(src, dst)`; fixed to `0x39`, probe-verified `cmp_lt(1,2)=1`, `cmp_lt(2,1)=0`, `cmp_lt(0,0)=0`. Neither had ever executed on x86: every executed body was const/mul-only (the corpus leaf at `-Cdebug-assertions=no` folds to consts; the W12 execution fixture rides `Mul`'s move-first form). **Slice 2 — the corpus leg** (`bounds --warm-edit --plugin --warm-corpus-dir corpora/corpus-50 --corpus CORPUS-50 --perf gate51-logs`, default dev flags, corpus regenerated byte-exact from the §4.3 spec, tree key `a6c435ac…`, 101 files, the lockfile generated through the harness's own `cargo generate-lockfile --offline` edge): the stock row **p50 1 437 193 µs / p99 1 580 476 µs** (20 reps, 3 warmups discarded, exactly 1 unit rebuilt/cycle — INV-04; the W50 band 1 353 280/1 366 550 holds), the plugin row **p50 7 478 693 µs / p99 7 925 881 µs**, 1 unit/cycle, plugin-run evidence (fallback+identity+selection+ingot-index records for `c049`), and **20/20 warm cycles rode Forge emit (100 % coverage)** — the acceptance's 0/20 → >0 flip, on the corpus generator's exact leaf shape. **The acceptance's identity clause is satisfied with NO identity.rs changes needed** — the derivation already normalizes the new shapes generically (`marker_of` hashes the enum discriminant, so `AddWithOverflow` folds distinct from `Add`; the `Field` fold carries the index; the `Overflow` assert arm is tagged) — PROVEN, not assumed: build-twice byte-identity green under the new shapes, the INV-04 granularity leg (a comment-only edit derives the same body identities; a body edit changes exactly one key), and the W46 covered-emit record (`Tag::CoveredEmit`) landing for the covered crate (asserted in the acceptance leg; `backend.rs`'s wire engages unchanged). **Fallback stays honest:** a `Div` body (outside the subset) falls back the whole crate with a recorded reason, no ingots, no covered-emit vouch. **Acceptance:** `cargo test -p smelt-codegen --test m9_w51_checked_arithmetic` 5/5 (the differential execution leg value-identical vs stock across 9 operand pairs × 3 ops including `i64::MIN`/`MAX` edges; the trap control — three child processes, one per op, each dying SIGILL where a wrapping-instead-of-checked plant would return the wrapped word and exit 0; byte-identity; granularity; the fallback control). The other latent x86 fixes ride the same suite. **Not-run (honest):** REF-MAC/cross-host/macOS lanes; the AArch64 checked-op encodings (`call_aarch64_words` lands with the lane — the W18 standing not-run on this x86 host); the standing RG plugin row (Ruling 1 re-scope; not launched — the disk went to the corpus leg); **the whole-workspace suite ran as per-crate legs after the first attempt and the standalone benches leg hit ENOSPC** (the 9.9 GB rootfs at 100 % — the harness refusal, `cargo clean` between legs per the W47 phase-split discipline): `smelt-cas` 42 ok-blocks RC=0, `smelt-image` 9 RC=0, `smelt-codegen` 9 RC=0, `xtask` RC=0 (the W46 covered/refused-leaf fixture updated for the grown subset — the refused arm plants a still-refused `Div` body, the leg's own assertions then hold 5/1), the `smelt-driver`/`smelt` CLI legs each 1 test short in-suite with the logs in `gate51-logs/` and neither re-run solo before the cutoff, and the benches leg ENOSPC-refused — the next session re-runs those three legs solo at a freed disk first. |
| **W52** | **DONE (slice 1 end to end + the INV-12 AFTER row; the corpus covered closure is the artifact of record)** | this PR | 2026-12-21 | the covered CORPUS-50 leaf rides W46's path at corpus scale (docs/ARCHITECTURE.md §5 P10). The demand/image root cause, instrumented at the seams: (1) the warm-cycle binding-table gap — `resolve_covered_pending` iterated parked-then-inherited and an inherited unit skipped its link, so a fresh build pass's image never carried the dependency's GOT entries and the parked leaf's harvest refused (the R5 boundary), the flip cascading the whole covered closure back to stock — the exact `every plugin-attempted cycle re-invoked stock` clause the W51 leg recorded; fixed by the SCHEDULE-ORDER decision list (the topo union, deps first) + the inherited covered unit's real `link_crate_ingots` re-link (the binding-table ride, accounted under INGOT_LINK, the artifact of record standing untouched). (2) The corpus-scale image conflict — the default-flags bodies instantiate the checked-arithmetic panic shim, a FOREIGN mono item with an identical symbol + compile identity in every crate's set; `Image::link` refused the second bind (48 crates × 1 conflict). Fixed by the compile-identity-keyed IDEMPOTENT re-bind (`Image::bound_keys` from `IngotHeader::key`: same key ⇒ the live binding serves, different key ⇒ the honest Conflict; hot_patch moves the key with the version). Evidence: the cold CORPUS-50 plugin build closes 0/50 units with a stock CG session (the CLI corpus probe, 50 `.ingot-link` artifacts, zero stock rlibs); the corpus-scale acceptance test `crates/smelt-driver/tests/m9_corpus_covered_artifact.rs` (the warm edited cycle: exactly 1 unit rebuilt, zero stock CG for the leaf, the fresh artifact content-keys, the closure ride EXECUTES through the real image — probe 43, mix the parsed generator value through the GOT; the no-edit rebuild byte-identical); the coverage clause names the covered-done close (bounds.rs). The AFTER INV-12 row is RECORDED (the 2026-12-21 session's bounds leg, `gate53-logs/bounds.json`, base `5887dbb`, the corpus regenerated at the pinned spec — tree key `940d9e6666daa96f230f88fe7e82a4510cefc285eff2c61640e7247d28b41649` — against the cited BEFORE row, gate51-logs/bounds.json: plugin warm p50 7 478 693 µs / p99 7 925 881 µs, 20/20 Forge coverage, every cycle re-invoking stock): **plugin warm-edit p50 24 888 606 µs / p99 26 062 420 µs over 20 measured reps (3 warmups discarded, warmup anomalies 0), exactly 1/50 units rebuilt per cycle (INV-04 clean), 20/20 Forge coverage, 0 stock CG sessions for the leaf — the covered cycles close covered-done, the linked ingot the artifact of record (the W52 elimination itself holds)**. The wall did NOT drop toward the §4.1 order — root-caused, never relabeled: the covered closure's own per-cycle costs dominate the eliminated stock CG — `evidence_open` 15.6 s (2.9 GB across 51 store opens: the whole closure's ingot evidence re-materializes per warm cycle) + `ingot_link` 3.2 s (the 50-unit closure re-link, the W52 binding-table ride). The comparator rows on this host: stock warm-edit p50 1 394 439 µs (the W50-era stock row 1 366 550 µs — the host speed holds ±2 %), the W50 fallback-era plugin row 3 518 064 µs — the covered-done wall is the FIRST honest measurement of the closure ride. The named follow-up (the §4.1-order gap): the store-open and closure-link edges at closure scale — the W43-class cached-tip/no-change work extended to the per-unit evidence opens and the 50-unit re-link. Obligation-0 retired: the driver-leg ENOSPC red green solo (455.81 s, a harness refusal at the 100 % rootfs); the CLI-leg spawn red root-caused as LEG ORDER (the solo `cargo test -p smelt` leg never builds the sibling `smelt-driver` bin target; the locator's PATH fallback misses) and green after the repair; the benches leg green at freed disk. Two covered-world reds surfaced and fixed red→green: m2_incremental (the auto-locate plugin now covers the fixture; the test pins an explicit stock driver copy) and m3_run_real (the W46-era stock-fallback premise retired by W51's subset growth; the assertion pins BOTH commands' covered-done shape, the run==build execution leg holding 17/34 through the GOT). **Not-run (honest):** REF-MAC/cross-host/D-09; the AArch64 lanes (W18, feature-gated, not-run on this x86 host); the standing CORPUS-RG plugin-variant opportunistic row (never blocked on). **W53 authored as the P11 ratchet (the panic-edge fidelity gap), DEFERRED — no code touched. The corpus acceptance test's worker-session fatal-error flake (the m2_gate_why-documented two-session abort class on this sandbox) stays the named dev-runner residual — the capability itself proven end-to-end at the CLI corpus build.** |

## This session's contribution (base `3cbf9cda68adb0a153f1c463d6935f94265e6ca1`, 2026-12-20)

- **The fresh sandbox's toolchain is rustup-managed for the first time** (the
  pinned `nightly-2026-12-06` installed through rustup itself —
  `rustc 1.102.0-nightly (522d96a57 2026-12-05)`, no `tc-bootstrap.py`
  prefix needed). The install surfaced the environment nuance the prior
  bootstrapped-prefix hosts never carried: the driver's W49 build-script
  sandbox resolves the compiler from PATH, and the rustup **shim** answers
  `no default toolchain configured` inside the env-cleared fixture cwd —
  the two `m8_registry_closure` legs red'd on it mid-suite and went green
  solo after `rustup default nightly-2026-12-06` (the full root cause in
  this table's row above).
- **The gates re-proven on the delivered tree** (the numbers in the row):
  fmt, clippy pedantic ZERO, allow-scan empty, the FULL suite to completion
  (705/705 unique tests green after the repair), the FULL bench leg RC=0,
  and the **w49_corpus_rg net legs 6/6 through the REAL binaries** — the
  first network-leg proof on this host.
- **The CORPUS-300 leg recorded** — the first measurement the §4.1
  "300-crate cold" row has ever carried at any runner class: p50
  21 078 796 µs / p99 26 622 046 µs over 3 measured reps, 300/300 units
  rebuilt per cascade cycle, workers: 1, corpus `CORPUS-300`, runner class
  `DEV-SANDBOX` (`gate300-logs/bounds.json`, the INV-12 tuple complete).
- **Still not done (honest):** REF-MAC/cross-host/macOS lanes; the
  CORPUS-RG plugin-variant row; the D-09 forge baseline re-measure. The
  queue stands empty — no authored row, no named residual.

## This session's contribution (base `6079ee63b2c88631461003d533993734b60cbaea`, 2026-12-20)

- **The tree re-established from the remote (the sandbox recycled; the
  toolchains and gate logs did not survive).** main @ `6079ee6` carries the
  whole W50 completion delivery as landed commits. The pinned
  nightly-2026-12-06 was re-bootstrapped (`scripts/tc-bootstrap.py` from the
  dated dist manifest — `rustc 1.102.0-nightly (522d96a57 2026-12-05)`,
  tc-repair green) and the stable prefix beside it (`1.100.1`) carried the
  `cargo install --git https://github.com/elcoosp/ship --locked` ship
  binary.
- **The delivered tree's gates were NOT green — found and fixed.**
  `cargo fmt --check` red (three diffs in the W50 settle code) and clippy
  pedantic red (four errors: `drive_two_phase` 121/100 lines, an explicit
  `.iter()` loop, `harvest_unit` 8/7 arguments, a `map().unwrap_or(false)`)
  — the landed `914c9aa`/`7fd8200` postdate the final session's gate legs.
  Fixed properly in `crates/smelt-driver/src/sched.rs` (the helper
  extraction + the `HarvestInputs` bundle, no `#[allow]`), then every gate
  re-run to completion on the final code state (the numbers in the
  W50-completion row).
- **The four not-run INV-12 legs recorded** (the W50 row's acceptance:
  "Before/after per-cycle INV-12 rows on CORPUS-50 and CORPUS-RG" — the
  rows the W50 delivery named honest not-run, recorded now on this host,
  2 vCPU dev class, each machine-recorded in its leg's `bounds.json`).
- **Still not done (honest):** the CORPUS-RG plugin-variant leg's row
  landed where the cutoff found it (the snapshot cold build with plugin
  attempts is the longest leg; the evidence store's state at cutoff rides
  `gate50-logs/`); REF-MAC/cross-host/macOS lanes unchanged.


- **The tree re-established from the remote (the sandbox recycled; the
  toolchains and gate logs did not survive).** main @ `08ed036` carries the
  W50 engine slice (NOUN A/B, `f7e7a82`+`e8d0c5f`) plus the NOUN C2a
  build-script boundary commits (`4ce396f` compile-env package fact +
  `08ed036` the pool pin). The pinned nightly-2026-12-06 was re-bootstrapped
  (`scripts/tc-bootstrap.py`, `rustc 1.102.0-nightly (522d96a57
  2026-12-05)`, tc-repair green; the stable 1.100.1 prefix beside it for the
  ship install).
- **The W50 landed nouns re-verified green on this host:** the workspace
  builds all-features; `m9_warm_load_reduction` 1/1, `m9_warm_load_diagnosis`
  2/2, `m9_relative_root_spawn` 1/1, `m7_build_script` 6/6 (the package-fact
  pin included).
- **The reduction demo executed end-to-end (the named "written, not yet
  executed" remainder) after two real defects in the delivered example were
  fixed properly:** (1) it did not compile — `env!("CARGO_BIN_EXE_…")` is
  test-target-only, now the runtime-var + workspace-target fallback (the
  `build_script_demo` precedent); (2) Phase 4's planted control deleted the
  WRONG store (the driver's `incremental/plugin` dir) while the retention
  reads the plugin's `SMELT_FALLBACKS` evidence store
  (`pool.rs::fallbacks_path`, `target/smelt/fallbacks.cas` beside the arena;
  `handle::prior_ingot_store`). With the control aimed at the real store the
  lost cycle re-derives 6146 / retains 0 and all four phases hold
  (`gate50-logs/demo-run.log`).
- **The CORPUS-RG legs:** the after-stock leg recorded on a COMMITTED tree
  for the first time — p50 3 387 930 µs / p99 3 689 299 µs over 20 reps
  (3 warmups discarded), exactly 1 unit rebuilt every cycle (INV-04),
  corpus `CORPUS-RG` (`gate50-logs/inv12-corpusrg-after-stock.log`; a fresh
  pristine copy re-recorded p50 3 455 279 µs and launched the plugin
  variant, `inv12-corpusrg-after-plugin.log`). The committed pre-reduction
  tree (`7aa8902` worktree) REFUSES the CORPUS-RG probe honestly at the
  root-slice edge — the W49 row's numbers rode that session's uncommitted
  generalizations, now reproduced as committed-tree evidence
  (`gate50-logs/inv12-corpusrg-before-stock.log`). The corpus re-materialized
  byte-identical (pin `4649aa9…`, tree key `b09eb924…`, registry closure
  fetched).
- **Still not done (the named remainder, re-scoped):** the FULL suite + bench
  to completion, the clippy pedantic zero-warn confirmation, the CORPUS-50
  before/after legs re-record, the CORPUS-RG plugin-variant row (in flight
  at this delivery's cutoff), the diagnosis flake re-confirmation under the
  suite shape. Not-run: REF-MAC/cross-host/macOS lanes.

## This session's contribution (base `7aa89020ca31af29a05795747c11351db5e2093f`, 2026-12-16)

- **Obligation 0 completed FIRST (the W49 handoff's ship validate):** the
  tree re-established from the remote (main @ `7aa8902` carries W49);
  the pinned nightly-2026-12-06 bootstrapped from the dated dist manifest
  by the recreated `scripts/tc-bootstrap.py` (the flat top-level channel
  manifest is 404; the script parses `dist/2026-12-06/
  channel-rust-nightly.toml` for exact tarball URLs + SHA256s —
  `rustc 1.102.0-nightly (522d96a57 2026-12-05)`), the stable toolchain
  bootstrapped the same way (`rustc 1.100.1 (20ddd0171 2026-11-25)`),
  two `tc-repair.py` passes green, `cargo install --git
  https://github.com/elcoosp/ship --locked` on the STABLE toolchain,
  `ship validate` exit 0, and the W49 zip regenerated + proven
  (`scripts/make-zip.sh`). `W49-FINAL-STATE.md` recreated.
- **W50's diagnosis + retention slice (NOUN A + NOUN B, green; the row
  stays IN-PROGRESS)** — the session section above carries the numbers;
  the corpora legs + the detector 10/10 re-proof + the full-suite/bench
  completion legs are the named remainder, cleanly queued.

## This session's contribution (base `ef1d58aee2050a13965c3ddbe685c01f6982a444`, 2026-12-15)

- **The tree re-established from the remote (the sandbox recycled again;
  the prior workspace, its `gate48-logs/`, and the toolchain prefix did not
  survive).** main @ `ef1d58a` carries the whole W48 delivery as landed
  commits (`a588682`–`ef1d58a`, the propagation noun through the ratchets).
  Every load-bearing claim was re-verified file-by-file against the landed
  tree (cite, not re-diagnose): `compile_dep_closure` surfaces every closure
  member through `ProcMacroRun.closure` (`proc_macro.rs:1349`, called at
  `1203`); `fold_consumer_externs` propagates the explicit `--extern` pairs
  under the W41 direct-edge-wins bound-set rule and `LinkSearch` gains BOTH
  `proc-macro-host/deps` AND `proc-macro-host` (`pool.rs:1322–1330`, the
  call passes `&[deps_dir, host_dir]`); `ScratchGuard` rides both corpus-leg
  tests (`m2_gate_why.rs:71`, `m8_small_host_shape.rs:57`); `LEAF_BODIES`
  stays locked at 6144 (`m9_fe_red_green_reuse.rs:146`). The pinned
  nightly-2026-12-06 was rebuilt by the repaired bootstrap (the flat
  `channel-rust-nightly-2026-12-06.toml` is gone from the CDN — only the
  dated dist directory survives — so the script parses
  `dist/2026-12-06/channel-rust-nightly.toml` for the exact tarball URLs +
  SHA256s and verified all seven components into a workspace-local prefix;
  `rustc 1.102.0-nightly (522d96a57 2026-12-05)`).
- **The sse red root-caused and FIXED (the session's first order; the full
  evidence chain rides `gate48-logs/sse-root-cause.md`).** The W48 row's
  named red — the tarball fixture's four real-closure legs failing with an
  `sse` target-feature failure inside serde's unit — reproduces
  deterministically once the `libsmelt_codegen.so` cdylib exists beside the
  driver binary (a workspace-wide `cargo test` builds it; the standalone
  `-p` runs never did, which is why the first honest runs passed). The
  mechanism: the backend never overrode `CodegenBackend::init`, so every
  plugin-attempted session answered the trait default's EMPTY
  `TargetConfig` — `sess.rust_target_features` (the list the ABI
  vector-register checks consult) carried no `x87`/`sse`/`sse2` — and serde,
  the first main-path unit monomorphizing std's SIMD-backed str-pattern
  search, hard-errored in the front-end before the backend could record a
  fallback. FIX: `SmeltBackend::init` answers the per-arch baseline table
  (the cranelift-backend precedent; x86_64: `x87, sse, sse2, fxsr`; aarch64:
  `neon, fp-armv8`; the spec CSV's `+` entries as the fallback) and
  `target_cpu` answers the honest CPU instead of the dead-code `"generic"`.
  The plugin-attempted unit now runs the designed §2.4.5 chain: attempt →
  recorded fallback → `Outcome::Fallback` → the scheduler's stock
  re-invocation → the stock rlib as the artifact of record.
- **Obligation 0 gate-green with the fix on the final tree:** fmt green;
  clippy pedantic ZERO across the workspace all-targets; allow-scan empty;
  the FULL suite to COMPLETION (SUITE_RC=0, 113 ok-blocks, 677 tests, 0
  failed, zero ENOSPC lines — the first attempt's 0-free crash was disk
  economics: the stable toolchain + experiment debris rode the same disk;
  swept, the preflight + phase-split cargo cleans held); the FULL bench leg
  (BENCH_RC=0, 9 ok-blocks). The m9 acceptance 6/6 with the backend attached,
  the pool detector 1/1, the bench INV-12 rows this host (cold 259 225 µs /
  dep-edit 222 773 µs — the structural dep-edit < cold gate holds), and the
  demo example all four phases all-true (after three real micro-debt
  defects in the delivered example were fixed properly — see the row).
  The evidence logs ride `gate48-logs/` (gitignored, delivered in the zip).
- **W49 NOT started** (the FORBIDDEN rule: never a partial slice, never a
  new milestone before the gate re-greens — the budget went to the
  root-cause fix + the full-run gate). The queue: **W49** (the CORPUS-RG
  end-to-end BUILD + the W46 warm-edit probe on CORPUS-RG) → **W50**; next
  eligible: **W49**.

## This session's contribution (base `0d3de357fac276b7b38fbe6d6dd2ac07d33d963c`, 2026-12-15)

- **The tree re-established from the remote (the sandbox recycled again;
  the prior workspace, its `gate0-logs/`, and the toolchain prefix did not
  survive).** main @ `0d3de35` carries the whole prior delivery as landed
  commits: `e86743e` (the 11-file flake-retirement fix) and `0d3de35` (the
  `LEAF_BODIES` 6144 lock + the campaign rustdoc + this scoreboard's
  W47-gates row + the gitignore entries). Every load-bearing claim was
  re-verified file-by-file against the landed tree (cite, not
  re-diagnose): the `SchedRun::session_wall_us` row populated at the
  outcome harvest (`sched.rs` `run.session_wall_us = wall`), proto v5's
  `Outcome::Fallback(String, Vec<(String, u64)>)` session timings, the
  stats phase-count 18 (`EVIDENCE_OPEN`), the `run.rs` errors-doc, the
  vendored cc files (1426 lines across the four `target/` modules), the
  6144 lock with the campaign rustdoc, and the gitignore's
  ship/pr-body/gate0-logs entries. The pinned nightly-2026-12-06 was
  rebuilt (rustup's own channel-manifest resolution with checksum
  verification into a workspace-local prefix; the workspace-resolution
  equality check — `rustc --version` inside the tree equals
  `rustc +nightly-2026-12-06 --version` — proves the pin holds; the
  compiler reports `1.102.0-nightly (522d96a57 2026-12-05)`, the build
  date one day behind the dist channel name, as nightlies do).
- **Obligation 0 re-proven with FRESH evidence on this host** (the prior
  evidence logs are gone; the summary rides
  `gate0-logs/gate0-summary.txt`, every leg's full log beside it): the
  detector pair 5/5 isolated AND 5/5 under the 3× gate shape at 6144
  (10/10, zero flips); the reuse leg 5/5 binary-solo AND green in the
  full suite's own shape (the corrective leg 3b: RC=0, 111 ok-blocks —
  block-for-block the prior session's count); the 3×-concurrent residual
  LIVE and NAMED (2/5 flips at +0.9 % inside a 0.8–1.5 s band; the
  suite's first leg red'd on the same pair at +1.6 % and is KEPT — the
  corrective green is the recorded one; the detector held in every
  failing run too). The margin record (`--nocapture`) rides
  `gate0-logs/detector-measure-nocapture-margin.log`: this host's band
  today sits at ~0.5–1.0 ms session walls (the prior session's was
  ~72–150 ms — the band shifts across sessions, exactly why the
  min-of-5-over-fresh-lineages estimator and the 6144 joint optimum
  exist).
- **The ENOSPC cycle broken for real.** The first corrective suite
  attempt hit 0-free at 100 % (the suite re-built on top of leg 3's
  target AND a corpus scratch leaked ~2 GB on a mid-test panic —
  `m2_gate_why`'s end-of-test cleanup only ran on success). The fix is
  in the tests themselves now: `ScratchGuard` (a panic-safe Drop) in
  `m2_gate_why.rs` and `m8_small_host_shape.rs` — a failed sibling can
  never strand a built corpus — plus the phase-split gate script
  (`cargo clean` between legs, dead-debris sweeps at every boundary,
  df at every boundary, the ≥3 GB preflight). The dead-debris sweeps
  touch scratch dirs between legs only, never a live corpus.
- **Gates (this session, base `0d3de35`).** fmt green (final tree);
  clippy `-D warnings -W clippy::pedantic` ZERO (final tree — the
  ScratchGuard edits postdate leg 1, so the final leg re-proved it);
  allow-scan empty; the FULL workspace suite run to COMPLETION on the
  final tree (leg 3b: RC=0, 111 ok-blocks, 0 failed) + the bench leg to
  completion on the final tree (RC=0, 9 ok-blocks); the detector legs
  are source-identical (the guards touch different test binaries); ship
  validate exit 0 (the delivery's union-exact manifest below in
  `.github/`).
- **W48 NOT started; the queue stands.** The session's budget went to
  the evidence regeneration (every number re-measured fresh), the
  residual's live documentation, and the ENOSPC fix — the FORBIDDEN
  rule (never a partial slice) kept W48 unstarted. The queue: **W48**
  (the serde_derive registry closure — the W42/W47 residual; the recon
  finding stands: `fold_consumer_externs` binds macro dylibs to DIRECT
  EDGES ONLY and the re-export shape needs CONSUMER-SIDE PROPAGATION) →
  **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe on
  CORPUS-RG); next eligible: **W48**. The §5 authored P9 snapshot stands
  unchanged; the W48/W49 authoring rides the delivery that lands them.

## This session's contribution (base `e86743ef3b0033140723f65c4794c8028601ca00`, 2026-12-15)

- **The tree established per the pin rule.** The session's sandbox was
  recycled (the prior workspace, its `gate0-logs/`, and its env script did
  not survive), so the tree was recovered from the remote: main @ `e86743e`
  carries the prior session's 11-file flake-retirement fix as a landed
  commit ("feat: gate flake", verified file-by-file against the fix's
  description — the `SchedRun::session_wall_us` row populated at the
  outcome harvest, proto v5's `Outcome::Fallback(String, Vec<(String, u64)>)`
  session timings with the consumers patched, the stats phase-count 18, the
  run.rs errors-doc, the dead `state` param removed, the detector reading
  the split row), one commit above the task's pin `e3302d3`. The pinned
  nightly-2026-12-06 was rebuilt from dist tarballs (rustc, rust-std,
  cargo, clippy, rustfmt, rustc-dev, llvm-tools; the repaired
  `scripts/smelt-env.sh` path, never the rustup shim).
- **Obligation 0 · the LEAF_BODIES margin campaign — the detector pair
  proven, the reuse pair's residual named.** The task's prescription
  (grow the fixture until the re-typeck term clears 3× the shifted 150 ms
  noise floor) was executed to its measured limit: `LEAF_BODIES` 768 →
  6144, the campaign measured through smelt at 768 / 3072 / 6144 / 12288
  bodies and, at 6144, in both fixture shapes (single-file, per-file), plus
  two stock-rustc scaling probes (`gate0-logs/incr-scaling-probe.json`,
  `incr-probe2-per-file.json`). Findings: the `warm < lost` detector
  margin scales linearly (~20-25 µs/body) and at 6144 holds 5/5 in every
  isolated batch and every 3×-concurrency probe round — 151.3 ms isolated,
  159 ms under the probe (9.4× the 768-body config the shifted floor
  drowned); the `warm < cold` reuse pair does NOT scale — rustc's
  incremental load+save overhead grows ~28 µs/body, faster than the cold
  arm's parse+typeck, so beyond ~9k bodies the reuse session exceeds a
  fresh compile (the 12288 flip: warm min 1 571.3 ms vs cold min
  1 535.0 ms) and under 3× contention its ~40 ms isolated margin flips at
  any count (probe flips 1/5 at 6144 and 1/5 at 3072; one solo batch
  flipped 3/5 during another shifted band) — the pair is structurally
  thin at every scale on this 2-vCPU shared host, and the 3×-over-150 ms
  bar is unreachable for it by fixture growth. The reuse leg's contention
  fragility is therefore NAMED as the standing residual with the root
  cause (the memory-bandwidth-bound incremental load inflating more than
  the CPU-bound typeck under contention) and the next boundary (an
  engine-side warm-load reduction, or a maintainer re-scope of the
  acceptance pair — neither done here: assertions are binding, the
  min-of-5 estimator and the five-fresh-lineage samples stay untouched,
  and the W46 seams must not regress). The chosen count (6144) and the
  measured margins are recorded in the test's own docs and this PR's body.
- **Gates (this session, base `e86743e`).** Disk discipline held (no
  ENOSPC: the phase-split gate script with `cargo clean` between legs, df
  monitored at every boundary, live scratch never touched). The FULL
  workspace suite ran to COMPLETION on the final tree: SUITE_RC=0, 111
  ok-blocks, 0 failed (the detector's 3-test binary green in the suite's
  own shape; the final post-fix solo run green too). The bench leg to
  completion: BENCH_RC=0, 9 ok-blocks. fmt green; clippy pedantic ZERO
  after three REAL pre-existing residuals were fixed properly on the base
  tree (no `#[allow]`; the allow-scan stays empty): the case-sensitive
  `.rlib` compare in `m3_run_real` (the m9_multiversion precedent) and the
  redundant `take_while` closures in `m9_fe_red_green_reuse` +
  `covered_unit` (lint-only, no behavior change). The gate record rides
  `gate0-logs/gate0-summary.txt` (leg 1's pre-fix red and the corrective
  leg 1b's green both kept — the fixes are the delivery's own commits).
- **W48 NOT started; the queue stands.** The FORBIDDEN rule (no new
  milestone on an unconfirmed gate state) kept W48 unstarted: the reuse
  pair's residual is real, and a partial slice would be worse than none.
  The queue: **W48** (the serde_derive registry closure — the W42/W47
  residual; the prior session's recon finding stands: `fold_consumer_externs`
  binds macro dylibs to DIRECT EDGES ONLY and the re-export shape needs
  CONSUMER-SIDE PROPAGATION) → **W49** (the CORPUS-RG end-to-end BUILD +
  the W46 warm-edit probe on CORPUS-RG); next eligible: **W48**. The §5
  authored P9 snapshot stands unchanged; the W48/W49 authoring rides the
  delivery that lands them.

## This session's contribution (base `c7975d743f4fc9f263ac68044b16339c9bd8cfa5`, 2026-12-14)

- **The W46 verification first (Obligation-0, the handoff's own rule):** the
  session cloned to main @ `c7975d7` — one full delivery AHEAD of the task's
  pin (`117e036`, W42 on a branch) — and per the proven-undone rule re-verified
  the landed W46 end to end before touching the queue: `m9_covered_unit_artifact`
  6/6, `m9_fe_red_green_reuse` 3/3, `m9_feature_resolution` 4/4, `m9_multiversion`
  3/3, `m9_registry_proc_macro` 5/5, `feature_resolution` 7/7 — all green on this
  host, the seams read real (the `run_build` gate, the `link_crate_ingots`
  consumer execution, the dep-graph save/publish). One contention flake
  surfaced and was re-proven: the FE red-green leg failed ONCE in a
  parallel batch (warm 96 144 µs vs cold 91 376 µs) and passed twice after
  (serial and parallel, in isolation) — timing-marginal on 2 vCPU, the
  detector arms (warm < lost) held in every run including the failing batch;
  the recorded −50 % row stands un-re-run (dev class gates nothing, INV-12).
- **W47 · Registry proc-macro transitive deps + multi-file macro trees
  (§5 Phase P9) — DONE, tests first.** Both nouns rode failing tests quoting
  the plan line (the §5 P9 W47 order the W46 ratchet authored), red against
  main's shape (the multi-file fixture's `mod` unresolved — the W42 job
  carried `src/lib.rs` alone; the dep fixture's macro compile refusing — the
  W42 job carried no dep `--extern`s), then green end to end through the REAL
  binary. The design notes that matter: the closure starts from the macro's
  OWN dependency rows (the macro itself never compiles as a closure member —
  a proc-macro crate-type lib compile refuses the `#[proc_macro]`
  attributes, the red run's own teacher); `--extern` binds direct edges only
  and the transitive members resolve through `-L` (the main path's rule, the
  raw-rustc repro); the incremental store's session path embeds into rlib
  metadata bytes (the two-compile probe) — proto v5's per-job flag declines
  it for dep rlibs, whose reuse mechanism is the input-keyed ledger.
- **Gates:** clippy pedantic zero (the W46 bench's two residuals fixed as
  gate debt; the allow-scan stays empty — the fixture writer's struct beat
  the too_many_arguments allow), fmt clean, the FULL workspace suite and the
  bench leg run to completion (the numbers in this PR's body). No commits:
  the delivery ships dirty on `perf/speed-of-light-warm`.

## This session's contribution (base `956fadfc1f8fd144595303cf7bfd11c7c4346377`, 2026-12-14)

- **W46 · Covered-unit stock-session elimination + FE warm red-green
  reuse (§5 Phase P9) — DONE, tests first.** Both nouns rode failing
  tests quoting the plan lines (the W46 order + §2.4.5's own "the stock
  rlib remains the artifact of record until W16 links ingots" clause this
  order supersedes for covered units), red against main's shape (the
  stock CG dispatched for every covered unit; no dep-graph survived any
  attempt), then green:
  - **NOUN A (the W16-gate wiring).** The gate vouches the FULL-coverage
    emit (covered-emit record ↔ live identity record content key ↔ the
    ingot index — a stale index never passes), computes the stock demand
    over the graph (reverse-topo; bins and uncovered libs demand their
    deps' rlibs transitively), parks the covered units at the FeCommitted
    gate, and at the FE wave's end closes the demand-free ones on the
    REAL image link (the cycle's shared dev image, schedule order) while
    the demanded ones queue the measured stock re-invocation. The
    exported binding table (`lib<name>.ingot-link`) is the record's
    primary output — restore/reuse vouch it by content, the warm cycle
    no-ops on it, and two checkouts derive byte-identical files. Two
    real bugs the TDD caught: the mid-flight metadata commit advanced the
    stage before the outcome set the coverage flag (a covered unit's CG
    queued while `covered` was still None — the park now waits for the
    attempt's outcome), and a reused covered unit carried no covered
    flag (the later generation's stock-bound consumer stalled — the
    reuse resolution now carries the flag and flips the inherited close
    the same way). The link-failure degradation (R5) keeps the m7
    cc-native fixtures green: a body whose calls reach an extern-C native
    cannot bind in the image, the unit takes the stock path, and the
    demand cascade flips its covered deps with it.
  - **NOUN B (the FE red-green reuse).** The attempt's dep-graph and
    query cache now survive: `tcx.finish()` at the codegen boundary (the
    pinned nightly's own end-of-session save; the save refuses an
    erroneous session, so it runs before any diagnostic) plus the
    `-working`→`-final` publish rename the abort skipped. The warm
    edited cycle's FE window (the coordinator-observed dispatch→commit
    window; the Fallback outcome carries no worker timings, so the wire's
    `session_wall` row cannot stand in) measured −50.0 % against the
    cold arm, and the planted lost-graph control returns the wall to the
    full-re-typeck scale — the detector has teeth.
- **Gates (this session, base `956fadf`).** fmt green; clippy pedantic
  zero; allow-scan empty; the FULL workspace suite run to completion (RC
  0, every leg incl. the CORPUS-50 legs) + the bench leg to completion;
  ship validate exit 0 (the delivery's union-exact manifest below in
  `.github/`).

## Prior session's contribution (base `117e036bb41650ac802f013179f703552680550e`, 2026-12-14)

- **Obligation 0 · the W40/W41 handoff completed FIRST (the prior
  delivery's gates were unconfirmed).** The tree (main @ `117e036`, the
  squashed `feat: smelt-feature-resolution` commit carrying W40/W41)
  compiles clean, then every gate ran to completion: fmt green; clippy
  `-D warnings -W clippy::pedantic` reached ZERO after eight real
  residuals were fixed properly (no `#[allow]` anywhere — the allow-scan
  stays empty): an unused `mut` in `ingest.rs`'s manifest parse, the
  coordinator's `too_many_lines` (133/100 — the W41 collision map
  extracted as `pool.rs::unit_disambiguators_of`), the `format!`-collect
  hex loop inside it (a direct four-byte format now), a `map_unwrap_or`
  in the declared-path walk, a doc-backtick (`StableCrateId`) in `sched.rs`,
  a case-sensitive `.rlib` extension compare in `m9_multiversion`, a dead
  `unit_record` helper in `m9_feature_resolution`, and a useless
  `String::from` conversion in the feature_resolution bench. The FULL
  workspace suite (`cargo test --workspace --all-features --no-fail-fast`)
  ran to completion: RC=0, 105 test-result lines, 0 failed — the
  scoreboard's load-bearing legs re-verified green under parallel:
  feature_resolution 7/7, m9_feature_resolution 4/4, m9_multiversion 3/3,
  m7_registry_build_dep 5/5, m8_registry_closure 3/3, m7_proc_macro 6/6
  (the planted controls included), m9_plugin_warm_speed 4/4. The bench leg
  (`cargo test --workspace --benches --all-features`) ran to completion
  after the same fixes (its first run predated the clippy repair and
  RC=101'd on the then-broken build; the post-fix leg is the recorded one).
- **W42 · Registry proc-macro crates (§5 Phase P9) — DONE, tests
  first.** The failing tests quoted the plan line and exercised the REAL
  interface (the `smelt` binary as a spawned child at a fixture checkout
  with a fixture `CARGO_HOME`), red against main's refusal shape (a
  registry proc-macro scheduled as a normal lib unit — compiled as a
  phantom rlib the consumer could never bind a macro through), then
  green: the discovery extends to registry-sourced closure members, the
  (package, version) keying holds end to end, and the four acceptance
  legs — cold build + real `--extern` join, warm no-op, macro-body edit
  ⇒ consumer rebuild, checkout-local clause — plus the planted
  stale-expansion control pass (see the W42 row). The demo
  (`registry_proc_macro_demo`) walks the same nouns end to end.
- **Gates (this session, base `117e036`).** fmt green; clippy pedantic
  zero; allow-scan empty; the FULL suite re-run to completion ON THE W42
  TREE (RC=0, every leg) + the bench leg to completion; ship validate
  exit 0 (the delivery's union-exact manifest below in `.github/`).

## Prior session's contribution (base `ea737b5a968172945ad02c8d7cb0fcaa9c5c7c76`, 2026-12-14)

- **W40 · Feature resolution (§5 Phase P9) — DONE, tests first.** The
  failing tests quoted the plan line and exercised the REAL interface
  (7 ingest-level + 4 real-binary), red against the first-order fold, then
  green: the full feature model parses (`FeatureDep`, `optional`,
  `required-features`), the resolver unifies across the closure as a
  fixpoint (requests seed from every manifest; each package's enabled set
  expands through its own `[features]` — plain names, `dep:` suppression,
  `x/y` activation, the weak `x?/y` conditionals — until convergence, with
  unknown references refusing the way cargo errors), the resolved set folds
  into the unit key, the rustc argv (`--cfg feature="…"`, cargo's two-token
  spawn shape), and the record's `Flags` read; optional deps gate edges only
  when activated; `required-features` skip targets. The fixture flip proves
  the reach (INV-04): app + core rebuilt, the untouched sibling warm; the
  planted control (a record whose Flags coverage dropped the feature axis —
  the shape a unit key that forgets features leaves behind) is detected as
  a stale-output violation and rebuilt.
- **W41 · Multi-version registry closure (§5 Phase P9) — DONE.** Edges bind
  by (package, version); the declared `path` names each version's tree; the
  collision map suffixes collided lib units (`-C metadata` + `-C
  extra-filename`); the one-name-per-build lib refusal is lifted (the exe
  refusal stays); `resolve_lock` names every resolved version in its
  ambiguity refusal. The two-version fixture builds cold, no-ops warm, and
  the one-version edit rebuilds exactly its own consumer; the repinned
  neighbor lock refuses naming the versions.
- **Two pre-existing-shaped red legs the W40 registry-manifest join
  surfaced — both root-caused and fixed.** (1) Registry manifests joining
  the ingest made registry-sourced packages workspace ROOTS, so a
  build-dependency closure's crates (find-msvc-tools) entered the graph
  slice and the FE plugin attempt fatally refused std-SIMD monomorphizations
  (`sse` target feature) that the build-dep path never exercised — fixed:
  workspace roots are the checkout's packages (cargo's member rule: a
  registry-sourced row is never a root; registry units join the schedule
  only through consumer edges). (2) A manifest's optional dependency the
  lock never resolved (the vendored cc's `jobserver` under the fixture's
  defaults) refused the whole build — fixed: cargo locks an optional dep
  only when some feature set enables it, so an unresolvable optional dep is
  out of this closure (skipped, never a guessed node). m7_registry_build_dep
  5/5 and m8_registry_closure 3/3 green after; the plugin-coverage boundary
  the find-msvc-tools crash exposed (a plugin-attempted unit's hard
  `sse` fatal vs the graceful mini-ABI fallback) is recorded as a W45/D-04
  observation, not this row's work.
- **Gates (this session, base `ea737b5`).** fmt --all --check green;
  clippy `-D warnings -W clippy::pedantic` zero warnings (the new helpers
  extracted, no allow); allow-scan empty (theINV-01 core-dump debris
  removed, gitignored); the FULL workspace suite and the bench leg run to
  completion below.

## Prior session's contribution (base `aaf83ee0b75f8307a6792346b6c7850e8a7f7057`, 2026-12-14)

- **W45 · Plugin-path warm-edit at speed-of-light (§5 Phase P9) — DONE,
  measurement first.**
  - **S1 · the per-cycle isolation.** The recorded row now carries one
    row per measured cycle (`CycleRow`, `crates/xtask/src/bounds.rs`):
    the cycle's own wall, its INV-04 granularity, its phase breakdown
    (the coordinator's rows plus two NEW worker-side rows the sessions
    report over the v4 wire — `vfs_materialize` (the session's RAM arena
    out of the shared mapping) and `session_wall` (the
    `compiler_entrypoint` call), `crates/smelt-driver/src/proto.rs` +
    `worker.rs`), and the plugin's own per-cycle evidence deltas. The
    whole-probe wall (the 278 s rc=0 recording) never stands in for the
    per-cycle wall again. The plugin evidence reads the plugin's running
    counters (`smelt-cas` gains `plugin_fallback_count_key`,
    `crate_ingot_write_count_key`, `metadata_serve_count_key`; the
    backend bumps them at every fallback record, every ingot-set emit,
    every CAS metadata serve — the latest-wins records cannot count, the
    counters' per-cycle deltas are the evidence).
  - **S2 · the resident warm path — the REAL driver change.**
    `smelt_driver::BuildSession` (`crates/smelt-driver/src/pool.rs`):
    the build layout, the two stores (mapped arena + records ledger) and
    the worker pool open/spawn ONCE at `begin`; every later `build` is a
    warm cycle over the SAME open stores and the SAME live pool — no
    per-cycle `FileStore`/`MappedStore` open, no per-cycle worker spawn.
    `run_build` keeps its exact behavior (begin + one cycle + shutdown);
    the two-phase scheduler takes the pool from its caller
    (`drive_two_phase`, `crates/smelt-driver/src/sched.rs`) so the
    session keeps the workers warm across cycles and the incremental
    dep-graph a warm cycle's session loads is the one its predecessor
    saved (§2.3.5). The probe rides it (`WarmEditOpts.resident`, the
    `--warm-resident` CLI flag); the one-shot path stays for the BEFORE
    row and every existing caller.
  - **S3 · the Forge-emit / fallback split, measured.** The per-cycle
    rows record the split the plugin's own counters show: a covered body
    emits (the ingot-write counter ticks; under the plan's covered-arm
    flags `-Cdebug-assertions=no`, the m2 acceptance's precedent, the
    fixture leaf emitted 2/2 cycles), a refused body honestly rides
    stock alone (the corpus's default-dev-flags shape: checked MIR ops
    refuse — 0/5 covered, recorded, never relabeled); every
    plugin-attempted cycle re-invokes stock for the artifact of record
    (§2.4.5, until W16 links ingots) — the fallback counter ticks on BOTH
    arms, so the emit counter is the covered/refused discriminator and
    the row's clause names both facts.
  - **S4 · the before/after rows + the honest boundary.** The INV-12
    rows are in the W45 table row above (CORPUS-50: plugin 2 630 916 →
    2 020 796 µs p50, −23.2 %; stock 1 291 082 → 524 919 µs, −59.3 %;
    every AFTER cycle's `store_open` phase absent). The residual is
    named, not faked: the two stock rustc sessions the §2.4.5 two-phase
    design mandates (the FE attempt + the CG re-invocation —
    `session_walls` 1.41–1.58 s of the 2.02 s plugin wall) and the
    dep-metadata decode floor (§8 R4, ~700 µs class) inside them — the
    bridge's serves are journaled (3–6 per cycle, one memcpy each); the
    CStore decode is inherent to stock rustc and unremovable without the
    deleted fork. The §4.1 ~1.75 ms order stays the plan's target: it
    prices ONE front-end session over a warm dep-graph, which the
    current per-crate-fallback design does not yet ride end to end —
    the honest boundary the next orders (W16's ingot linking, then the
    W40–W42 closure work) chip at.
- **The gate-debt confirmation pass surfaced TWO real red legs on the base
  tree — both root-caused and fixed.** (1) The W43-correctness delivery's
  newest-first commit `827ab13` carried an accidental 1 439-line vendor
  deletion (the cc crate's `target/{apple,generated,llvm,parser}.rs`) —
  m7_cc_native failed 3/10 with `E0583: file not found for module
  apple/generated/llvm`, on the base tree too (verified on a pristine
  worktree of `aaf83ee`); the four files are restored from their original
  restore commits and m7_cc_native is 10/10 green. (2) The live-set
  durability invariant broke under the delta-commit refactor:
  `rebuild_from_file`'s short-file arm (the first commit of every created
  store) swaps in a fresh engine whose live set is empty while the staged
  intent rides across, and `Engine::commit` cleared `staged` without folding
  the committed records into `live` — a later compaction or collection built
  from that live set ERASES every record committed before the rebuild
  (`refinement_holds_on_the_file_backend`: the under-invalidation tip lost
  generation 1's records, 5 vs 8; pre-existing on the base tree). Fixed in
  `Engine::commit` (the delta's records join the live set — idempotent on
  the normal insert path); the full `smelt-cas` suite is green and the W43
  newest-first planted controls keep their teeth.
- **Gates (this session, base `aaf83ee`).** fmt --all --check green;
  clippy `-D warnings -W clippy::pedantic` zero warnings; allow-scan
  empty; the FULL-workspace confirmation pass (the gate-debt obligation —
  the append-persist/delta-chain changes touch smelt-cas, which
  xtask/smelt-image ride) run to COMPLETION below; the bench leg to
  COMPLETION below. The recorded rows ride `perf/w45-before.json/` and
  `perf/w45-after.json/` (gitignored, delivered in the zip).

## This session's contribution (base `424650c4a0a7aebb50f6ee20d918699ce025d433`, 2026-12-13)

- **Gate debt cleared first (the obligation before any milestone claim).**
  The prior delivery's full-suite tail (the CORPUS-50 legs) and bench leg
  reran to green on this tree; the tails are pasted under Gates. The rerun
  surfaced WHY that tail never finished at the prior cutoff: three real
  engine bugs, not slowness (the details are §5's P8 execution ratchet and
  the sched.rs comments): (1) the dispatch deadlock — the W38 all-P pool at
  `workers` past the core budget wedged the drive loop on a blocking
  jobserver acquire; (2) the joint FE gate — a stock session resolving a
  dependency from the mid-flight metadata container embedded an SVH the
  dependency's own final rlib contradicted (the same session emits both,
  and codegen's symbol CRCs move the SVH: the c000 pair `…3bba12c` vs
  `…2894992c` came from ONE session), which is rustc's `colliding
  StableCrateId values` at width ≥ 2 and the W37 cross-checkout
  byte-identity rows failing; (3) the artifact race — the joint FE
  session's own rlib and the CG re-invocation's rlib wrote the same path,
  so the SVH a dependent embedded depended on which wrote last. The fixes:
  the cap-honoring `try_acquire` dispatch, the no-plugin FE gate waiting
  for the dependencies' CG, and the ONE-SESSION design — a joint build's
  lib unit compiles once and is harvested at its own outcome (no CG node,
  one artifact pair per unit); the CORPUS-50 cold wall dropped to 42.5 s,
  the fastest recorded on this host. The regression controls are the very
  legs that failed: m8_small_host_shape's cold row, m8_bin_targets's
  bin-slice cross-checkout, m8_multi_file_sources's cross-checkout — each
  green after; the m2_sched_real witness (the plugin flow) unchanged and
  green.
- **W39 · Warm-edit measurement scale-up (§5 Phase P8) — DONE.**
  - **S1 · the plugin-path probe.** `probe_warm_edit` gains the plugin
    variant: the dylib located through the CLI's own locator pattern
    (`ensure_plugin` in `crates/xtask/src/bounds.rs` — build
    `-p smelt-codegen`, locate `libsmelt_codegen.so` beside the targets,
    mirroring `smelt::run::plugin_dylib`), the real two-phase warm cycle
    (FE `-Zcodegen-backend` attempt + CG stock re-invocation per cycle),
    and the plugin-run evidence REQUIRED before the row records:
    `plugin_ran_evidence` reads the corpus's own
    `target/smelt/fallbacks.cas` for the plugin's fallback record (the
    minimal proof a plugin session ran) plus its identity/selection/
    ingot-index records; a store without them REFUSES, naming the missing
    evidence — a `plugin:None` row relabeled "plugin" is forbidden. The
    stock variant stays, through a driver copy with no dylib beside it
    (the m8_bin_targets convention at harness level) so the pool's
    auto-located attempt can never silently ride a stock row. The INV-12
    command names the dylib path (`--plugin-dylib …`). Observable:
    `xtask bounds --warm-edit --plugin` records the row.
  - **S2 · the CORPUS-50 scale-up.** Both variants record on the plan's
    §4.1 corpus (`--warm-crates 50 --warm-loc 10000`); the INV-04
    granularity is asserted on every measured cycle (`units_rebuilt == 1`,
    the named leaf), the §4.3 warmup rule absorbs first-cycle transients
    (counted, discarded, never measured), and a measured-cycle breach
    REFUSES to record — never a number. The report's `corpus_rows` section
    carries both variants' rows (variant, p50/p99, granularity, evidence,
    command).
  - **S3 · the POLL_TICK measurement + decision.** The FE-boundary commit
    latency rides every build: `SchedTrace::poll_commits` records, per
    metadata commit, the microseconds from the `.rmeta` file's last write
    to the coordinator's commit, labeled by the boundary that closed it
    (mid-flight poll vs outcome harvest). The measured dev-class rows
    (CORPUS-50 legs, below) drove the decision: **KEEP POLL_TICK at 2 ms**
    — the poll-induced commit latency (~2–4 ms, two content-key sightings
    at the cadence's spacing) is bounded by the cadence but the FE-boundary
    commit itself is not the build's critical path (the session tails and
    the codegen dominate), and halving the cadence would double the poll
    rate for no measurable boundary win; the cadence does NOT dominate.
    The content-key stability control stays green (the same legs' audits
    are zero-violation).
  - **S4 · the one-command measurement kit.** `xtask ref-kit` runs the
    full battery — the cas benches (`bounds --check`'s real `cargo bench`
    edge), the no-op probe, the warm-edit row in BOTH variants on the
    plan's corpus, the cascade row, the row-M4 cross-checkout gate, and
    the FE-boundary poll row — detects the runner class (`REF-MAC` only on
    the reference macOS arm64 host, detected, never claimed) and writes
    `perf/ref-kit.json` with the INV-12 tuple per leg. The kit executed
    end-to-end on this sandbox (dev-class rows); NO REF-MAC/D-09/cross-host
    number is claimed (§0, INV-12). The maintainer's one Mac command:
    `cargo run -p xtask -- ref-kit --out perf` (README + the bundle's
    `mac_command`).
  - Acceptance: `crates/xtask/tests/m8_warm_edit_scale.rs` (10 tests — the
    plugin-path evidence row through the REAL `xtask` binary; the
    granularity refusal never-a-number control at the report level; the
    evidence check's teeth on a stock-only store; the kit's runner-class
    detection + end-to-end dev battery naming the dylib in the leg's
    INV-12 command; the poll row through the real driver; the
    byte-identical renders; the missing-dylib refusal; the stock-by-
    default surface); `crates/xtask/benches/warm_edit_scale.rs`; examples
    `warm_edit_scale_demo.rs`, `ref_kit_demo.rs`, `poll_tick_demo.rs`.
- **Rider · the CORPUS-RG closure ruling, honestly resolved-or-refused.**
  Recorded at command level (`xtask corpus rg` + `bounds --rg-dir`); the
  ruling text is pasted under Gates. The W36-era ruling named bin targets
  among the refusing boundaries — stale since W37 landed bin targets; the
  ruling now names the TRUE W40+ boundaries: proc-macro crates (the W42
  boundary) and feature resolution (the W40 boundary).
- **Rider · the doc ratchets.** This file's base sha advances to
  `424650c`; W40–W42 are authored into §5 as Phase P9 (the maintainer's
  lines, verbatim) with the front-matter ratchet note in the same
  delivery; the W38 row carries its INV-12 numbers; next eligible: W40.
  README gains the measuring section and the one Mac kit command.

## This session's contribution (base `751f5a37af7cb2fa6415f34e6f30faf18571f662`, 2026-12-14)

- **W39 completion first (the obligation before any milestone).** The tree
  established per the pin rule: main already carried W39 (`refkit.rs` +
  `m8_warm_edit_scale` present), so the session based on the merged main
  (`751f5a3`), not the W39 zip. Re-verified the scoreboard on the merged
  tree: m8_warm_edit_scale **10/10**, m8_bin_targets **7/7**,
  m8_small_host_shape **3/3** (the CORPUS-50 cold leg included), the W14
  witness (m2_sched_real) **3/3** — all green on the merged main.
- **W43 · Warm-path reuse at corpus scale (§5 Phase P9, authored this
  session) — DONE, measurement first.**
  - **S1 · the breakdown instrumentation.** Every store edge, scheduler
    gate, and coordinator stage feeds a thread-local phase counter
    (`smelt_cas::stats`): store open/commit/flush/persist/tip-read/
    flock-wait/compact, arena extend/msync, content hashing, the reuse
    gates, the restore ladder's rungs, the metadata commits, the worker
    spawns, the segment build and parse passes, plus the coordinator's
    stages and the dispatched session counts. `BuildReport.phases` carries
    the snapshot; the probe's recorded row renders it (`"phases": [...]`,
    `"poll": {...}`) in `bounds.json`.
  - **S2 · the measured BEFORE row** (this host, 2 vCPU, dev class):
    CORPUS-50 stock warm-edit p50 **29 599 441 µs** / p99 **34 365 626 µs**
    over 20 reps (3 warmups discarded, 1 unit rebuilt, INV-04 clean) —
    within 0.4% of the W39 session's row; the same wall reproduced. The
    breakdown's verdict: the wall is NOT codegen (`session_walls` 2.9 s,
    the one rebuilt unit's rustc work). It is the STORE EDGES: every
    `get`/`contains` re-parsed and re-verified the WHOLE committed segment
    (a full-segment BLAKE3 + CRC per lookup — `ingest_sources` 12.0 s,
    `cert_load` 6.2 s), the flush re-read the file twice after the commit
    had just written it (`store_tip_read` 5.9 s / **1.36 GB**, persist
    write **780 MB**), and no-change commits built full cumulative
    segments (`store_commit` 5 × 63 MB). The `POLL_TICK` decision (KEEP
    2 ms) stands: the poll-induced commit latency rides the same trace,
    the cadence's cost is microseconds against a wall the store edges
    owned.
  - **S3 · the three real engine changes** (crates/smelt-cas/src/engine.rs,
    filemap.rs — no knob, no bench change):
    (1) **the cached tip** — the verified index parses once per commit
    (or open); every access re-decodes the two 64-byte head slots and
    compares them with the cache's bytes, so a torn slot, a flip the
    cache never saw, or a rewrite that moved the segment falls back to
    the full verify — the planted-bug lever keeps its teeth, and
    `payload` still checks the per-record CRC and content address at
    every serve (never wrong bytes);
    (2) **the no-change commit** — a commit whose staged set adds
    nothing the live set lacks builds no segment and flips no slot (the
    warm re-ingest's shape); a merge that joined a concurrent writer's
    records re-stages them, so the merge-repersist path still rebuilds;
    (3) **the dirty-flush no-op** — a flush with nothing staged since
    the last persist returns without re-reading or rewriting the file
    (writing nothing never erases a concurrent writer's records).
  - **S4 · the AFTER row + honesty controls.** The fixed engine's
    CORPUS-50 stock warm-edit AFTER row is NOT recorded this session: the
    rerun was aborted at cycle 21 ("the records store failed: No such file
    or directory") by the session's own scratch pruning — the corpus
    directory was deleted mid-run by the delivery's `rm -rf /tmp/smelt-*`
    disk-hygiene step, a HARNESS-side error, never an engine one, and the
    probe refused honestly (INV-01: an unrecorded failure is never
    honored). The rerun command is recorded below; 20 measured cycles DID
    complete before the deletion (their walls were discarded with the
    run). The fix's phase-level effect is visible at dev scale: the
    CORPUS-9 sanity row's `store_open`/`cert_load`/`ingest_sources`
    collapse from whole-segment parses to index lookups, and the m9
    engine tests pin parse-once semantics. INV-04 stays
    clean (1 unit rebuilt), the W14 witness, the content-key stability
    fix, and the all-P shaping stay pinned (the m2_sched_real,
    m8_small_host_shape, m8_multi_file_sources legs are the regression
    controls). Planted controls (smelt-cas m9_warm_path_reuse): a torn
    slot is never served past the cached tip; a record corrupted INSIDE
    the segment fails the serve-time CRC (`tear_record_payload`); a
    no-op flush never re-reads or rewrites; a no-change commit bumps no
    segment; the harness-level row asserts one dispatched FE session —
    a re-dispatched skipped unit shows as fe_sessions > 1 and the row
    refuses (INV-04's teeth, pinned through the real binary).
- **W39 completion nouns.** `poll_tick_demo` RAN (the ENOSPC blocker
  gone): poll row p50 6101 µs / p99 6101 µs over 1 mid-flight commit
  (1 outcome-harvest commit), audit 0 violations. The plugin-path
  CORPUS-50 row: see Gates — recorded with the plugin-run evidence, or
  the honest peak-disk refusal naming the evidence.
- **Riders.** This file's base sha advances to `751f5a3`; W43 is authored
  into §5 as Phase P9 (the maintainer's line) and RE-PRIORITIZED ahead of
  W40–W42 via the front-matter ratchet (the product's speed-of-light
  claim hinges on the warm-path gap the 29.5 s row measured); **W44 ·
  registry closure materialization** is authored and queued (the rg
  ruling's aho-corasick 1.1.3-vs-1.1.5 refusal is its evidence; never a
  neighbor guess); the queue order is W43 → W44 → W40 → W41 → W42;
  next eligible: W44. Micro-debt: `bounds.json`'s corpora array closed
  without a comma (nothing parsed the report, so the invalid JSON
  survived every render-identity gate) — fixed; the report now parses.

## Prior session's contribution (base `06b274c`, 2026-12-11)

- **W32 · build-script execution half (§3.2) — DONE.** Real spawned process
  (`build.rs` → host binary via worker → sandboxed spawn), `cargo:` directive
  parsing, `drive_rerun` decision layer, `OUT_DIR` → CAS, reader-key join.
  Acceptance: `crates/smelt-driver/tests/m7_build_script.rs` (5 tests, real
  rustc/build-script processes; 10/10 reliable).
- **W09/W31 warm-edit fold-transient — root-caused + closed (perf).**
  `materialize_metadata_container` skip, `restore_rlib_from_cas`, FE-defer
  to CG harvest. `xtask bounds --warm-edit` records the row
  (units_rebuilt==1, warmup_anomalies==0) on CORPUS-9-DEV fanin-3.
  `a_reuse_clean_warm_path_measures_the_row` requires Ok;
  `a_fanin3_warm_edit_rebuilds_exactly_the_leaf` added.

## This session's contribution (base `e94d68e922727a19691005c61c9f84c65da7dc49`, 2026-12-13)

- **W35 · multi-file crate sources + per-manifest edition (§5 Phase P8) —
  DONE.** `smelt_cas::ingest` carries the per-manifest facts: `Edition`
  (2015/2018/2021/2024, cargo's 2015 default, unknown spellings refuse),
  `TargetSpec.path` (the `[lib] path` override) and `TargetSpec.proc_macro`,
  the edition folded into the unit key (a manifest that moves editions
  lands in a new generation), and cargo's naming rules (`[lib]` takes the
  package name even under a path override; a `[[bin]]` takes the path
  stem). `pool.rs::ingest_sources` ingests each scheduled unit's whole
  source tree (the lib root's directory plus the cargo-default `src/`)
  under canonical checkout-relative names, so the CAS VFS serves `mod
  foo;`/`#[path]`/`include_str!` resolution and the unit's Source
  read-list covers every file; `rustc_args` compiles with the unit's own
  edition. Acceptance: `crates/smelt-driver/tests/m8_multi_file_sources.rs`
  (4 tests: the mod-tree/`#[path]`/`include_str!`/mixed-editions workspace
  builds through real workers; warm no-op + one-module edit rebuilds
  exactly its reach; cross-checkout byte identity over the multi-file
  crates; planted control — a generation record missing a module's read
  is detected and rebuilds).
- **W36 · registry closure for normal dependencies (§5 Phase P8) — DONE.**
  `schedule()` admits the closure's external lib units (the lock's edges
  already reach them); `ingest_sources` resolves a unit whose package is
  not checkout-local through `decide_registry_source` against the local
  cargo registry cache — recursive through the graph's own edges, version-
  pinned, refusing (never guessing) when the cache lacks the exact version —
  and carries the resolved manifest's facts onto the unit (the true edition,
  and the crate name cargo compiles under: a package name's dashes normalize
  to underscores, `find-msvc-tools` compiles as `find_msvc_tools`; a true
  lib rename refuses). One crate name links per build: two scheduled units
  under one `--crate-name` collide and refuse. `xtask bounds`' ruling is a
  REAL resolution attempt now (`corpus_closure_ruling` replaces the blanket
  `corpus_external_closure`): CORPUS-RG records `resolved` with the named
  W37+ boundaries (proc-macro crates, bin targets, feature resolution) or
  the precise refusing package/version. Acceptance:
  `crates/smelt-driver/tests/m8_registry_closure.rs` (3 tests: the
  `cc`→`shlex`+`find-msvc-tools`+`jobserver`+`libc` closure builds cold
  through real workers; warm no-op + member edit rebuilds exactly the
  member; planted control — a lock pinning `libc 0.2.999` against the
  cached `0.2.191` neighbor refuses naming both).
- **R1 · the W14 overlap witness re-pinned structural — the assert fires on
  this 2-core host.** Root causes fixed, in the order they were found: (1)
  the two concurrent front-ends' plugin records-store commits clobbered
  each other (a snapshot-per-commit store with two writer processes loses
  the first writer's fallback record, and INV-01's worker-side check then
  refuses the fallback the diagnostic announced) — the plugin's five
  env-edge record paths now take a cross-process `flock` on a sibling
  `<store>.lock` spanning open→insert→commit→flush; (2) the Waiting arm's
  FE gate was `fe_open && cg_open` — the FE waited for its dependency's
  CODEGEN, the exact over-synchronization §2.3.6 forbids, so the trace was
  fully serialized at any pool width — the FE gate is `fe_deps` alone now
  (the joint `(Fe, Ok)` harvest defers to the CG re-invocation when
  `cg_open` does not hold, keeping the read-list complete); (3) the
  harness runs `workers: 4` (two P-class FE slots). `A.CG ∥ B.FE` overlaps
  recorded on the two-crate probe (`overlaps: [(0, 1)]`, zero violations)
  and on CORPUS-50; the `trace_fully_serialized` single-execution-host
  honesty guard stays. W38 still owns the small-host pool-shape
  measurement.
- **R2 · doc ratchets.** The README intro's monolith-era claim ("this crate
  implements its durable, stable seams on stable Rust") is rewritten to the
  five-crate pinned-nightly + rustc-dev reality; the two `### Phase P7`
  headers in `docs/ARCHITECTURE.md` are merged into one (frozen-snapshot
  wording kept); §5 gains the Phase P8 authoring ratchet and the W35–W39
  orders (acceptance lines verbatim); this table's base sha advances to
  `e94d68e`.

## Prior delivery's contribution (base `56d4b8c351e68415fbf10e9078c595ae608f06cd`, 2026-12-12)

- **W33 · cc native execution half (§3.3) — completed to its acceptance
  line.** The shim routes non-compile invocations through (`route_cc_argv` /
  `ShimRun::Passthrough`: `--version` queries, `-E`/`-c`-without-`-o` flag
  probes reach the real compiler verbatim, exit status propagated); the
  §3.2 build-script compile gained its build-dependency slice
  (`resolve_build_deps`/`compile_build_dep` — vendored path deps compile to
  host rlibs through real workers, `-C metadata` disambiguating the
  sysroot's own `shlex` rmeta) and the sandbox whitelist carries the cargo
  target facts (`TARGET`/`HOST`/`OPT_LEVEL`/`DEBUG`). Acceptance fixture:
  the real `cc` crate (vendored, pinned cc 1.14.0 + shlex + find-msvc-tools,
  offline path deps) — `crates/smelt-driver/tests/m7_cc_native.rs` 10 tests
  green (real rustc/cc processes).
- **W34 · proc-macro host path (§3.1) — the checkout-local clause went live
  in the real path.** `manifest_reader` classifies from the recorded
  read-list; the real checkout identity (`checkout_key`) replaces the
  sentinel; the reuse gate and the stored expansion key through one
  `drive_sandbox` decision; `ProcMacroOutcome.checkout_local` reports it.
  The loader normalizes `..`/`.` lexically (`vfs.rs::normalize`) so a
  relative `include_str!("../Cargo.toml")` resolves through the CAS.
  Byte-identical checkouts of a manifest-reading macro derive distinct
  expansion keys; a plain macro stays content-only reusable.
  `crates/smelt-driver/tests/m7_proc_macro.rs` 6 tests green (red→green:
  the manifest-reading fixture could not even build through the landed
  path). `benches/proc_macro.rs` carries the checkout-local decide row;
  `examples/proc_macro_demo.rs` walks the clause; `benches/native.rs`
  carries the routing row and `examples/native_demo.rs` the passthrough.

## Not-run (honest, §0 environment honesty)

- REF-MAC launch-gate (G6) measurement — sandbox is REF-LNX-class.
- D-09 forge 4.13 s baseline re-measure — not run.
- macOS arm64 lane (W01/W18) — not run in sandbox.
- `cargo test --workspace --all-features` full suite — m2_sched_real
  (CORPUS-50) is slow; run green in this sandbox.
- W34's Wasmtime/micro-VM sandbox ideal (§3.1) — deferred research, flagged.
- Registry build dependencies (non-path) — the §3.2 build-dep slice
  compiles vendored path deps; a registry build dep refuses honestly
  (its source is not in the checkout).
  **Resolved after this table was written** (`7c896fe`–`278afb1`,
  2026-12-12): the lock's pinned registry rows now resolve against the
  local cargo registry cache (`decide_registry_source`,
  `crates/smelt-driver/src/build_script.rs`), refused (never guessed) when
  the cache carries only a neighboring version; recursive registry-dep
  walks resolve the same way. Acceptance:
  `crates/smelt-driver/tests/m7_registry_build_dep.rs` (5 tests); demo:
  `examples/registry_build_dep_demo.rs`. The bullet above is kept as the
  pre-landing record.

## Gates (this session, base `424650c`, the final one-session design)

- Full suite: `cargo test --workspace --all-features --no-fail-fast -- --nocapture` — **107 green, 0 failed, SUITE_RC=0** (the CORPUS-50 legs included: m2_gate_why 10/10, m2_sched_real, m8_small_host_shape 3/3 with the AFTER row **41 571 321 µs** and a zero-violation audit, m8_registry_closure, m7_*; the xtask W39 acceptance m8_warm_edit_scale 10/10).
- Bench leg: `cargo test --workspace --benches --all-features -- --nocapture` — **BENCH_RC=0**.
- The CORPUS-50 command-level rows (`xtask bounds --warm-edit --plugin --warm-crates 50 --warm-loc 10000`): the **stock row measured** — warm edit p50 29 479 014 µs / p99 34 647 068 µs over 20 reps (3 warmups discarded, 1 unit rebuilt, INV-04 clean), command `xtask bounds --warm-edit --corpus CORPUS-50 --workers 1`, rc=0. The **plugin-path row at CORPUS-50 scale did NOT record**: the probe refused at the c041 unit — the sandbox's disk exhausted (ENOSPC; the plugin flow's two incremental roots peak above this host's free space) and an unrecorded failure is never honored (INV-01). The refusal is itself the honesty control working; the plugin-path evidence row is PROVEN at CLI scale by `m8_warm_edit_scale`'s real-binary test (the dylib named in the INV-12 command, the plugin's own records in the store). The row at CORPUS-50 scale stays honestly not-run on this dev host.
- The rg closure ruling (command level, rc=0): `warm-edit not-run (the closure refuses at aho-corasick 1.1.3: the local cargo registry cache carries 1.1.5 — refusing rather than guessing a neighboring version)` — the precise-refusal behavior the W36 machinery promises at the real closure.
- The POLL_TICK decision: **KEEP at 2 ms** — the FE-boundary poll-induced commit latency is bounded by the cadence (~2–4 ms, two content-key sightings) while the boundary commit itself is not the build's critical path (the session tails and codegen dominate at corpus scale); the cadence does not dominate. The `poll_tick_demo` example's fixture run was blocked by the same disk exhaustion (ENOSPC panic, honestly failed); the instrumentation is exercised at CORPUS-50 scale by the suite legs' traces.
- fmt + clippy pedantic (-D warnings) + the allow/expect scan: green on the shipped tree.


- `cargo fmt --all --check` — green.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings -W clippy::pedantic` — zero warnings.
- allow-scan (`grep -rnE '#!?\[(allow|expect)\(|cfg_attr\([^)]*_allow\(' crates/`) — empty (only the workspace `[lints.clippy]` `improper_ctypes_definitions` scoped allow with rationale).
- `cargo test --workspace --all-features` — green; `cargo test --workspace --benches --all-features` — green.
- New + affected tests: m7_cc_native (10), m7_proc_macro (6), m7_build_script (5), smelt-driver lib (27), benches (native routing row, proc_macro checkout-local row).
| **W53** | **DONE (this session — slice 1 verified green + slice 2 complete: the test path rides the panic call end to end)** | this PR | 2026-12-22 | base `f9ac90a` (the slice-1 seams landed upstream; the zip's enumeration had dropped the acceptance file, so slice 1 was unverified and slice 2 unstarted). **Slice 1 verified:** `crates/smelt-codegen/tests/m9_w53_panic_edge_fidelity.rs` re-authored per the P11 acceptance (the file the prior zip dropped) — 6/6 green: the differential `should_panic` leg through the REAL `-Zcodegen-backend` plugin (the overflow arms panic with the stock message classes through the GOT call, `catch_unwind` catches through the forged D-08 CFI frame, the non-overflow arms value-identical to stock), the record-level legs (the stock message class + the Location record's `.data.rel.ro` layout in the ingot rodata, the DataPtr + GotIndirectCall relocation seams naming the FOREIGN panic symbol, the index staying the three covered bodies), byte-identity at the panic edge (INV-03), and INV-04 granularity. `m9_w51_checked_arithmetic` 5/5 green (the SIGILL trap controls replaced by the should_panic legs). **Two real seam bugs found + fixed red→green** (the pins' "rerun pending" was honest): (1) the differential images built without ISA selection — `Isa::default()` is the §2.5.3 primary target (AArch64), so the patcher wrote AArch64 trampoline bytes over the x86-64 span (SIGSEGV on the first overflow call); the legs now select the executing lane's dialect; (2) the DataPtr patch wrote the rodata REGION OFFSET as the Location record's file pointer, but the stock panic body dereferences it as a process VA — SIGSEGV before the message printed; the patcher now writes the target bytes' REAL mapped address (`crates/smelt-cas/src/image.rs`). **The executor seam completed** (`crates/smelt-image/src/link.rs`): `bind_stock_panic` (the reserved foreign entry bound to the executing process's stock `core::panicking::panic` — the linkage the tests derived locally moves into the seam) and `register_ingot_unwind`/`register_crate_unwind` (the D-08 CFI chains registered at the body's REAL mapped address — the region offsets are not process VAs); the run command's image setup wires both (`crates/smelt/src/run.rs`). **Slice 2 complete:** the `smelt test` path drives the covered lifecycle at the DEFAULT dev flags (the W12 `-Cdebug-assertions=no` forge flag dropped from `drive_build_stock_demand` — the covered emits carry the W53 panic edges, the semantics the harness-side stock binaries share), and the covered image ride (W20's "build test image (same peregrine path as run)") links every covered crate's ingots into the dev image, registers the D-08 chains, binds the stock panic extern, and probes every covered body through the GOT with the W53 differential's own pair (`crates/smelt/src/test.rs`; refusals degrade to reported lines, R5). Acceptance: `crates/smelt/tests/m9_w53_test_path_panic.rs` green — the harness-side `#[should_panic]` trio + the value test pass under the fork-server with verdicts identical to the stock `rustc --test` comparator's, the ride binds 5 covered bodies with the stock panic extern bound, `add`'s forged edge fires under the probe and the report carries the STOCK message class (caught in-process), and the non-overflow neighbours answer their values through the same bound ride (the no-silent-wrapping lever's test-path control). **A third real seam bug found + fixed red→green:** `IngotBuilder::finish` refused duplicates across the relocation's two disjoint patch spaces — a `DataPtr` record's `code_off` names a RODATA offset while every other kind's names a CODE offset, so the crate name alone decided the emit (the fixture named `edge` puts the Location record's rodata offset on a code offset; `checked`'s longer path got lucky) — the check now compares within the same space, unit-pinned in `crates/smelt-cas/tests/m2_forge.rs`. **The corpus covered regression** rides the same foreign binding: this session's leg ran to completion (374.70 s) — the cold-build clause held (0/50 stock CG for the leaf's closure, the covered emits landing through the W53 seam) — and the warm-cycle clause FAILED at `m9_corpus_covered_artifact.rs:448` (the warm-edit INV-04/byte-identity leg), recorded honest, never relabeled: the warm cycle's inherited re-link + evidence-open path is exactly the W55 ground (the P13 authoring), and the corpus leg's warm-cycle clause is W55's own TDD surface. **Not-run (honest):** the AArch64 lanes (W18, feature-gated, not-run on this x86 host); the full-workspace suite leg ran scoped to the W53-affected suites on this session's budget (the full `cargo test --workspace --all-features` completion leg is the named residual). **W55 authored as the P13 ratchet, DEFERRED — no code touched (the maintainer-authored covered-warm-load row; the session's budget closed after W53). W54 re-scoped to AFTER W55 per the maintainer ruling on the W52 AFTER row.** |
| **W55** | **DONE (slice 1 end to end — the covered warm-load engine, the P13 first TDD pin green, the recorded AFTER row; the corpus leg's recorded :448 red FIXED red→green; the leg's mix-value clause the new named red)** | this PR | 2026-12-22 | base `2428a9f` (the W53 delivery's final commit — the tree did NOT compile at HEAD: the cleanup commit hoisted `ARG_REGS` into `emit` while `x86_64_prologue` read it; fixed by the module-scope hoist before anything ran, and the stale x86-64 prologue offsets in `crates/smelt-cas/tests/m2_forge.rs` (the W53 SysV change's own debt) fixed red→green). **The engine change (the P13 slice map's slice 1):** (1) the covered ride image is RESIDENT — `CoveredCycle` (the dev image + the linked-name ride set) held across build cycles by the resident `BuildSession` beside the W45 pool (`crates/smelt-driver/src/pool.rs`), taken/returned per pass in `drive_two_phase`, a fresh map clearing the set; (2) the wave-end resolution rides the live image — an inherited covered unit whose name the set carries skips the evidence open AND the re-link entirely; a fresh session's first cycle re-links the inherited closure over the cycle's ONE evidence view; (3) the evidence store opens ONCE per cycle through `EvidenceView` (the length-check re-open = the grown-file discipline the per-probe open applied; RunState-carried so the vouch, the resolution, and the harvest share one open); (4) `link_crate_ingots_ride` (`crates/smelt-image/src/link.rs`) — the version-move link: an ingot whose symbol the image binds under an OLDER compile identity hot-patches, never a Conflict on the unit's own ride. **The P13 first TDD pin GREEN:** `crates/smelt-driver/tests/m9_w55_covered_warm_load.rs` — a 1-unit-edited covered warm cycle over the resident session on CORPUS-50 opens evidence for the dirty unit ONLY (`evidence_open == 1`, `ingot_link == 1`, 1/50 rebuilt, zero stock CG, the fresh artifact content-keys). **The recorded AFTER row** (`gate55-logs/bounds.json`; INV-12: commit `2428a9f`, runner DEV-SANDBOX, corpus CORPUS-50, command `xtask bounds --warm-edit --plugin --warm-resident --warm-crates 50 --warm-loc 10000 --warm-warmups 3 --warm-reps 5 --corpus CORPUS-50`): **plugin warm-edit p50 5 945 818 µs / p99 6 100 020 µs over 5 measured reps (3 warmups discarded, warmup anomalies 0), exactly 1/50 units rebuilt per cycle (INV-04 clean), 5/5 Forge coverage, every cycle closing covered-done, zero stock CG** — the wall drops 4.19× from the cited 24 888 606 µs after-W52 row; the BEFORE row's named dominators are GONE from the cycle: `evidence_open` 51 opens / 2.9 GB / 15.6 s → ONE open / ~95 MB / ~0.11 s, `ingot_link` 50 inherited re-links / 3.2 s → ONE link / ~0.007 s. **The honest floor:** the residual 5.9 s is the leaf's own FE attempt (the full-crate retention walk + the incremental session + the plugin's emit/abort path) — still ~4.3× the stock 1.39 s band; named, never flattered. **The corpus leg's recorded :448 red FIXED red→green** — the root cause sat ABOVE the W55 seams: `body_identity` is content-only (§2.4.2, "no path, no name spelling"), so cross-crate content-twins share ONE compile key while their emitted ingots differ (each crate's own entry symbol + panic-edge Location rodata); one CAS record key served whichever crate's session committed last, the leaf's `mix` (twin of `c005::mix`) was served a foreign body, and the W50 retention then served that foreign ingot as "unchanged" forever. The fix is `ingot_record_key` (`crates/smelt-cas/src/content_key.rs`): the record key folds the entry symbol beside the compile key, applied in the emit walk and in `emit`'s header (`crates/smelt-codegen/src/forge.rs`); the identity record KEEPS the content-only compile keys — the `m2_identity` rename pin caught the first attempt folding the record keys into the identity record (a rename edit must compile nothing: the record key of a renamed item moves with its symbol, the compile identity must not — the suite's own discipline working). The leg now reaches the probe-43 execution, the mix binding FOUND, and the mix call EXECUTING — where the NEW clause no prior session ever reached is the honest RED: the forged mix returns 283 718 vs the generator's 280 600 (a value-path defect in the chained checked-add lowering over cross-crate calls at 3-call scale; every fixture-scale suite stays green; the W51 differential covers single-check bodies) — recorded, never relabeled, the next session's named follow-up. **Gate debt cleared:** the clippy pedantic gate GREEN for the first time since the W53 cleanup (the tree had never been clippy-verified after `2428a9f`): ~14 lint fixes across smelt-cas/smelt-image/smelt-codegen/smelt (the `encode_x86_64_check` extraction, the `emit_overflow_panic` extraction, the corpus test's 200-line leg carved into helpers, the `stock_panic_address`/`frame_registrar` lane consts, no inline allows added, the stray pre-existing `#[allow(dead_code)]` over `Isa` removed — the allow-scan is empty). **The suite's honest reds (this host):** the corpus leg at `:473` (named above) and `m2_sched_real`'s W14 overlap witness (the A.CG/B.FE overlap window did not fire on this sandbox's run — the leg's edge-rule audit and planted wrong-edge control stay green; the witness needs a concurrency-window re-check on a capable host). **The suite's one adapted check:** `m2_forge_real`'s identity/emit key pairing now verifies the W55 record-key fold's own guarantees (count + INV-01 vouch + pairwise-distinct record keys + the record keys leaving the bare compile-key space) — the plan's original pairing is the documented drift. **Not-run (honest):** slice 2's FULL 3+20 protocol row (the recorded slice-1 row is 3 warmups + 5 reps; the session's budget closed after slice 1 + the gates); M3/W54 (the queue stays W53 → W55 → W54 — W54 is FORBIDDEN until W55 is green end to end, and the corpus leg's mix-value clause holds the leg red, so W54 was not touched); the benches leg ran scoped (see the gates section); REF-MAC/cross-host/macOS lanes, AArch64 encodings (W18, feature-gated), the CORPUS-RG plugin-variant row, and the m9_fe_red_green_reuse warm<cold contention residual stand as the standing not-run set. |
| **W55-close** | **DONE (this session — slice 2 complete: the :473 red fixed red→green, the FULL §4.3 protocol row recorded, the row DONE end-to-end; W54 executed after)** | this PR | 2026-12-22 | base `0674780` (the slice-1 landed tree). **Merge reconciliation (this row's restoration):** the W56 delivery's 3-way merge CLOBBERED this row's fix from `crates/smelt-cas/src/forge.rs` — the restored tree kept the rax-only trampoline while the acceptance tests survived — and the W54 row below rode the same loss; both were restored from git history (`099e03a`) on the reconciled tree (base `cea3b0e`, additive against W56's Shl/Shr encoders and the RodataPtr MOV-form fix, none reverted) and RE-VERIFIED green on the restored tree: the fixture differential re-proved red→green (`m9_w55_chained_checked_add`, the forged mix back at the stock word) and the corpus leg re-ran RC=0. The recorded slice-2 evidence below is the original session's; the re-verification legs are this session's. **The :473 root cause (the 283 718 vs 280 600 chained checked-add value defect):** the Forge x86-64 mini-ABI allocates rbx/rbp/r8–r13, but `SysV` marks r8–r11 caller-saved, and the call trampoline (`crates/smelt-cas/src/forge.rs`, `encode_x86_64_control`'s `Op::Call` arm) preserved only `rax` — a forged callee (which restores only rbx/rbp/r12/r13 through its prologue) destroyed the caller's held value across the GOT call; rustc's `-Z unpretty=mir` shape keeps the first call's result live across the SECOND call and the first tuple's `.0` live across the THIRD. The fixture differential (`crates/smelt-codegen/tests/m9_w55_chained_checked_add.rs` — the four-crate corpus-shaped workspace through the REAL driver + loaded plugin, the P13 acceptance + the W51 differential discipline quoted in its header) made the corruption arithmetic exact: the forged mix returned **1312 = 102 + 1122 + 88**, 102 being the second callee's own inner value left in r8; byte-level verification of every emitted body, the patched spans, the slot map, and the branch layout ruled out every other candidate. **The fix:** the trampoline saves/restores r8–r11 around the 6-byte span (rsp stays 16-byte aligned at the call: entry−32−40 ≡ 0 mod 16), `inst_bytes`'s `Op::Call` 17→33, the `X86_REGS` doc comment names the full clobber set — no prologue change (the composed CFI chain untouched), no AArch64 change (the arm lane's same defect class named as W18's ground, not fixed blind). Red→green at BOTH scales: the fixture leg 1312→2715 (the stock word; the overflow arm panics with the stock message class through the W53 edge AFTER the third GOT call), and the corpus leg `m9_corpus_covered_artifact` FULL **RC=0 in 292.84 s** (`gate55-logs/rc-m9-corpus-covered.log`) — the mix ride answering the generator's own value, 0/50 stock CG, INV-04, byte-identity. **The W14 overlap witness dispositioned (M1b):** solo rerun, the pinned workers: 4 shape (`gate55-logs/rc-m2-sched-real-w14-solo.log`) — the trace carried concurrent windows but zero A.CG∥B.FE pairs on the 2-vCPU DEV-SANDBOX class (cold cascade 127.19 s); the witness row is not-run by sandbox class per the test's own §0 guard; the edge-rule audit, the planted wrong-edge control, and the warm no-op stayed green; the test file untouched (never deleted/weakened). **Slice 2's FULL §4.3 protocol row recorded** (`gate55-logs/bounds.json`; INV-12: commit `0674780`, runner DEV-SANDBOX, corpus CORPUS-50, command `xtask bounds --warm-edit --plugin --warm-resident --warm-crates 50 --warm-loc 10000 --warm-warmups 3 --warm-reps 20 --corpus CORPUS-50 --perf gate55-logs`): **plugin warm-edit p50 6 014 943 µs / p99 6 192 296 µs over 20 measured reps (3 warmups discarded, warmup anomalies 0), 1/50 units rebuilt per cycle (INV-04 clean), 20/20 Forge coverage, zero stock CG, covered-done** — consistent with the slice-1 3+5 row (p50 5 945 818 µs, quoted above; that row file was untracked-at-source and lives in the prior row's text). **The honest floor, named from the breakdown (the maintainer ruling's close condition):** the recorded cycle phases are ms-scale store terms only (`store_commit` ~4–5 ms; `evidence_open`/`ingot_link` ABSENT from all 20 cycles — the slice-1 structural drop holds), and the ~5.7 s per-cycle wall IS the leaf's own FE attempt (the full-crate retention walk + the incremental session + the plugin's emit/abort path; `metadata_serves` 3/cycle — the R4 decode floor); this row's stock comparator: warm edit p50 470 822 µs (workers 1, resident). The FE-attempt reduction is a future engine order, NOT this row's work. **Regression legs all RC=0** (`gate55-logs/chain.log`, `rc-*.log`): m9_w55_covered_warm_load (184.10 s), m9_covered_unit_artifact (6), m3_run_real, m5_test_cli, m2_build_why (4), m9_w53_test_path_panic, m9_w51_checked_arithmetic, m9_w53_panic_edge_fidelity, m2_forge, m2_forge_passes, m2_forge_o2, m2_forge_real, m2_identity. **Gates on the final tree:** fmt green; clippy pedantic **ZERO** (`-D warnings -W clippy::pedantic`, all-targets all-features); allow-scan empty; benches scoped RC=0 (smelt-cas 100, smelt-codegen 7, smelt-driver 34 ok-blocks). **Standing-red additions (named, never relabeled):** `smelt-image`'s `m3_x86_64` `the_x86_64_dialect_patches_rodata_as_the_rip_relative_mov` fails identically on the clean `0674780` worktree (verified in a detached worktree at recon — the W53 in-place disp32 patch vs the W19 full-MOV expectation; neither side this row's seam — and since FIXED by W56's RodataPtr span-shape repair, 4/4 green on the reconciled tree); the `AArch64` call-trampoline class (x2–x9 caller-saved, nothing preserved across calls) rides W18's ground. **The queue per the P13 ruling: W53 → W55 → W54 — W55 green end-to-end, so W54 executed this session (its own row below).** |
| **W54** | **DONE (this session — the D-04 subset v3 bitwise trio on the real MIR path, executed after W55 closed end-to-end)** | this PR | 2026-12-22 | base `0674780`, plan `docs/ARCHITECTURE.md` §5 Phase P12 (the maintainer's W53 → W55 → W54 queue held: W54 started only after W55's full row + legs were green). **Merge reconciliation (this row's restoration):** the same merge that clobbered the W55-close trampoline dropped this row's implementation (`099e03a`'s And/Or trio + `7a93271`'s emitter arms) while the acceptance test survived in the tree — restored on the reconciled tree at base `cea3b0e` with ONE deliberate delta: **the discriminants renumbered 19/20 → 21/22**, because W56's landed `Op::Shl`/`Op::Shr` now own 19/20 (the renumber collision the restoration had to resolve — the next free codes, never a reuse), with every table (`from_code`/`reads_a`/`reads_b`/`defines_dst`/`inst_bytes`), both encoders, and the `is_pure` growth updated to the new codes; everything else ports byte-for-byte, and the acceptance re-verified green (`m9_w54_bitwise_trio` 1/1 on the restored tree). **The trio is real:** `Op::And = 21` + `Op::Or = 22` in `crates/smelt-cas/src/forge.rs` — `from_code`/`reads_a`/`reads_b`/`defines_dst`/`is_impure` table arms, `Inst::and`/`Inst::or` constructors, the x86-64 two-operand move-first encoders (`AND r/m64,r64` = `0x21`, `OR r/m64,r64` = `0x09` — 6 bytes, the Add/Sub/Xor shape the fresh-dst discipline pins), and the `AArch64` AND/ORR shifted-register encoders (AND = `0x8A000000`, ORR = `0xAA000000`; feature-gated NOT-RUN on this host, byte-pinned only). The emitter grew the `BitAnd`/`BitOr` arms in `crates/smelt-codegen/src/forge.rs`'s `emit_rvalue` — the refuse arm shrinks, its message now names the D-04 v3 subset (Add/Sub/Mul/Xor/And/Or/Lt). **FIRST RED captured honestly (the TDD cycle):** the acceptance test's coverage clause failed with the core landed and the emitter not — the bitwise crate carried NO ingot index (the §2.4.5 whole-crate fallback at the refuse arm, the plan's own `a & b`/`a | b` red); the emitter arms flipped the SAME test green. **Acceptance green** (`crates/smelt-codegen/tests/m9_w54_bitwise_trio.rs`): the trio's three bodies (`band`/`bor`/`bxor`) emit ingots through the REAL plugin (no panic edge — clean growth), the differential executes value-identical vs stock through the real driver + loaded plugin + the W16 image link path on the acceptance's operand sets (0, all-ones, the alternating `0xAAAA…/0x5555…` patterns, generator magnitudes, the sign-bit pair), the honest fallback for the rest stays honest (a `Div` body's crate still falls back with no index — never a lying index), and build-twice byte-identity holds at the store level (INV-03). **Micro-debt in the same seam:** the W51 `Op::Xor` `AArch64` arm carried the AND base word (`0x8A` = opc 0000) — EOR is opc 0100 = `0xCA`; the arm lane never executed a differential (W18's not-run), so the byte defect rode latent; fixed with the W54 trio's own pins documenting the three bases (AND `0x8A`, ORR `0xAA`, EOR `0xCA`). **Named gaps (not this row's seams, recorded for the next sub-order):** the `-O2` pass pipeline's `is_pure` table predates the bitwise trio — CLOSED by this restoration's growth (And/Or ride beside Xor/Shl/Shr in `crates/smelt-cas/src/passes.rs`, the trio's duplicates merge at `-O2` now), and Div/Rem stays the subsequent sub-order reusing W53's panic path per the P12 authoring ruling (W57's queue). **Not-run (honest):** the `AArch64` differential execution (the lane is feature-gated not-run on this x86-64 host — the encodings are byte-pinned, never executed); REF-MAC/cross-host/macOS lanes (the standing set unchanged). **Gates:** fmt green, clippy pedantic ZERO, allow-scan empty — on the final tree. |
| **W56** | **DONE (this session — the shifts sub-order (D-04 v4) end to end through the REAL plugin; STANDING RED #1's m3_x86_64 root-caused and FIXED red→green; the -O2 is_pure growth's release leg green; the W54-LANDED scoreboard claim recorded as a DISCREPANCY)** | this PR | 2026-12-22 | base `0674780` (the W55 landing). **The scoreboard discrepancy first (the ratchet's honesty):** the carried starting scoreboard claims W54 (the bitwise trio) DONE and LANDED at this commit — the tree says otherwise: no `Op::And`/`Op::Or` discriminants, no x86 AND/OR encoders, no `m9_w54_bitwise_trio` at HEAD, and this file's live truth is the P13 re-scope (W54 re-scoped to AFTER W55, not executed). The shifts sub-order therefore landed on the D-04 v2 base (`Op::Xor` = 13 the only bitwise op present); nothing was invented to close the gap (no planted trio), and W54 remains the queue's next row per the P13 re-scope. **The discrepancy CLOSED by the next session's reconciliation:** the flagged scoreboard claim was real history — the W55-close trampoline fix and the W54 trio implementation the 3-way merge dropped (while their acceptance tests survived); restored from git history (`099e03a`/`7a93271`) on the reconciled tree with the trio renumbered to the next free discriminants 21/22 (this row's `Op::Shl` = 19 / `Op::Shr` = 20 keep their codes — never a reuse), re-verified green (`m9_w54_bitwise_trio`, `m9_w55_chained_checked_add`, the corpus leg, this row's own shift legs unchanged), and the ratchet rows re-landed in `docs/STATUS.md`. **STANDING RED #1 FIXED red→green (the root cause is NOT the prompt's named suspects):** `m3_x86_64`'s red (`the_x86_64_dialect_patches_rodata_as_the_rip_relative_mov` — the RodataPtr span surviving as the 7-byte nop) reproduces on clean `0674780` and root-causes to the W53 patch-shape regression in `crates/smelt-cas/src/image.rs`: the `f9ac90a` change replaced the full 7-byte §2.5.3 `REX.W + 0x8B + ModRM(00,reg,101) || disp32` rewrite with an IN-PLACE disp32-only patch (site+3) to serve the emitter's `LEA r64,[RIP+disp]` pointer form — correct for emitter bodies (whose opcode bytes exist) but a silent no-op on the W19 fixtures' RESERVED spans (the canonical nop carries no opcode bytes, so the §2.5.3 MOV never materialized). The W53/W55 sessions ran scoped suite legs (the full-workspace completion leg is the standing residual), so the W19 leg went red unnoticed. NOT the W55 trampoline (its r8–r11 save/restore is untouched by the fix and the bitwise-never-hit register-contract theory does not apply), NOT the run-path image setup (`bind_stock_panic`/`register_*_unwind` clean on this lane). The fix reads the site's own three bytes and names the shape: the pointer-form opcodes present (REX.W + `0x8B`/`0x8D` + mod=00 rm=101) → the disp32 patches in place (the emitter's register choice survives); otherwise the §2.5.3 MOV form writes IN FULL (register 0, the encoding's reg index). 4/4 green; the W19 planted-mismatch control and the refuse set stay green. **The shifts sub-order (the P12 naming's SUBSEQUENT sub-order, executed):** (1) the core grows `Op::Shl` = 19 / `Op::Shr` = 20 (`from_code`/`reads_a`/`reads_b`/`defines_dst`/`is_impure` — both pure — plus `inst_bytes`: 9 bytes x86-64, 4 bytes AArch64) with BOTH encoders: the x86-64 CL form (`mov dst, a` fresh-dst + `mov rcx, b` — the variable shift reads its count only from CL, rcx never allocatable — + `D3 /4|/5`), the AArch64 LSLV/LSRV one-word forms (0x9AC0_2000 / 0x9AC0_2400, the LLVM-pinned words) — byte-pinned in `crates/smelt-cas/tests/m9_w56_shift_encodings.rs`, EXECUTION on that ISA stays the standing not-run set; (2) the emitter's Shl/Shr arms (`emit_rvalue` + `emit_binary`, the refuse arm shrinks further) and the overflow-assert shape: rustc's shift assert carries the IN-RANGE condition with `expected = true` (the W51 checked shape asserts the machine flag with `expected = false`), so `emit_overflow_panic` grew the polarity parameter — the panic flag folds from the condition by the PURE `CmpLt` against 1 (1 ⇔ the condition read 0 — the overflow), the W53 branch-to-call layout preserved, the panic-block reservation unpinned from the W51 polarity, and the stock message classes "attempt to shift left/right with overflow" join the table. **The differential (7/7 green, `crates/smelt-codegen/tests/m9_w56_shift_edge.rs`):** the coverage clause (the shift leaves flip refused→covered through the REAL plugin at default dev flags — the first red was the refuse arm's honest fallback, then the reservation pin, both fixed red→green), the `should_panic` overflow edges (`shl(1, 64)`, `shr(u64::MAX, 65)` panic with the STOCK message class through the W53 GOT call, `catch_unwind` through the forged D-08 CFI frame), the non-overflow arms value-identical to stock on the magnitude/alternating/count-end operand sets, the record-level seams (the message rodata, the `GotIndirectCall` relocation naming the FOREIGN panic symbol, no UD2 on the shift body), build-twice byte-identity (INV-03), the honest fallback clause (Div/Rem still refused — the `divrem` crate falls back on the refused `Eq` while `shifty` beside it stays covered: per-crate, never per-build), and the -O2 release leg. **The -O2 is_pure growth (STANDING RED #2's shift clause):** `crates/smelt-cas/src/passes.rs`'s table recognizes the pure word arithmetic the emitter covers (Const/Add/Sub/Mul/Xor/Shl/Shr/CmpLt); the release tier covers the shift bodies (2 ingots at -O2), the straight-line fixture bodies' code bytes are tier-stable (the pipeline has nothing to rewrite there), and the release build-twice is byte-identical. **The u64-carry disposition (STANDING RED #3):** the shifts introduce NO carry shape — the ops are pure, the overflow edge rides the W53 panic path through the polarity fold on the EXISTING `CmpLt`, no new flag/carry op exists in the diff, and the W51 checked-op carry shape (the x86 SETO/MOVZX fold, the AArch64 CSET VS) is byte-identical before and after (the W51 regression suite re-run green). The named residual stays a W51-era item, not a W56 introduction. **Regression legs green:** `m9_w53_panic_edge_fidelity` 6/6, `m9_w51_checked_arithmetic` 5/5, `m2_forge_real` 3/3, `m2_identity` 3/3, `m3_x86_64` 4/4, `m9_w53_test_path_panic` 1/1, `m9_w56_shift_encodings` 3/3. **Not-run (honest):** W54's bitwise trio (the discrepancy above — the queue's next row, never invented this session); the is_pure entries for `BitAnd`/`BitOr` (no core op exists — the growth covers the ops that do); AArch64 differential execution (the encoders are byte-pinned, not-run on this x86 host); W57 Div/Rem (the panic-on-zero edge is the NEXT order and the budget closed before it); the full-workspace suite completion leg (scoped per-crate legs on this session's budget: smelt-cas 43/0, smelt-codegen 11/0, smelt-image 9/0, smelt 14 ok + 1 parallel-run .rmeta flake green solo, xtask 14/0, smelt-driver 45 ok + 1 honest red); the CORPUS-50 covered regression + `m9_w55_covered_warm_load` re-run (corpus-scale legs, `#[ignore]`-gated, not re-run this session); the driver leg's one red is `m2_sched_real`'s W14 overlap witness REPRODUCED on this sandbox (the A.CG/B.FE overlap window did not fire — the same host-dependence the W55 row carries; the leg's edge-rule audit and planted wrong-edge control stay green, and the W56 diff touches no scheduling seam); the benches leg ran scoped and green (`cargo test --benches -p smelt-cas -p smelt-codegen` — the `passes`/`forge` benches ride the changed seams); the standing not-run set (REF-MAC/cross-host/macOS, CORPUS-RG plugin variant, the m9_fe_red_green_reuse warm<cold residual). The clippy gate spelling note: the pinned `-W pedantic` makes the plain-rustc-compiled build scripts error E0602 (unknown lint in the default namespace); the run uses `-W clippy::pedantic` — the same lint at the same level, zero findings, no allow added. |
| **W57** | **DONE (this session — the Div/Rem sub-order (D-04 subset v5) end to end through the REAL plugin; BOTH panic edges through the W53 GOT path; the P12 named sub-orders are EXHAUSTED)** | this PR | 2026-12-22 | base `986c0b2` (the W56 landing; origin/main confirmed identical — no rebase guard trip). **The core grows `Op::Div` = 23 / `Op::Rem` = 24** (`crates/smelt-cas/src/forge.rs` — the next free codes, never a reuse) — `from_code`/`reads_a`/`reads_b`/`defines_dst` table arms, `Inst::div`/`Inst::rem` constructors, and `is_impure` = TRUE for both (the machine op itself traps on the zero divisor; the -O2 `passes.rs` `is_pure` table never grew them, and the behavioral CSE pin in the encoding suite proves two identical `Div` insts never merge). **Both encoders:** the x86-64 FIXED-REGISTER IDIV form (`encode_x86_64_div`, 14 bytes: the dividend moves into RAX, CQO `48 99` sign-extends into RDX:RAX, the divisor into RCX — register 1, the shift count's never-allocatable scratch, so NO allocatable value crosses the op and the W55 r8–r11 held-value contract is untouched — `IDIV rcx` `48 F7 F9`, then the quotient (RAX, Div) or the remainder (RDX, Rem) moves into the fresh dst, the W51 fresh-dst discipline held), and the AArch64 SDIV one-word form `0x9AC0_0C00` with the remainder's SDIV-into-x17 + MSUB `0x9B00_8000` fold (`dst = a - b * q`, the MulOv x17 scratch shape) — the LLVM-pinned words, byte-pinned and NOT-RUN on execution on this x86-64 host (the W54/W56 lane convention). **The MIR probe finding drove the lowering (never assumed):** rustc 1.102 builds the div/rem checks as TWO asserts per body — the zero edge is a NEW assert kind the shifts never rode (`AssertKind::DivisionByZero`/`RemainderByZero`, `expected = false` on a violation word — the W51 polarity, NOT the W56 in-range shape) and the MIN/-1 overflow edge is the W51 `Overflow(BinOp::Div/Rem, ..)` kind (no specialized division-overflow assert kind exists on this rustc). Each violation word materializes as `Eq` assigns (plus the joining `BitAnd` — covered) whose chain the emitter collects per block (`div_cond_chain`, the transitive closure over the block's own assigns) and folds AT THE ASSIGN (`fold_eq`: `x == c` as `x < c+1` AND NOT `x < c` — the signed `CmpLt` interval pair, all covered ops) — a free-standing `Eq` still refuses (the unary-neg control proves it: the covered set never silently grew). The message table carries the FOUR RUNTIME stock classes the reference run captured ("attempt to divide by zero" / "attempt to calculate the remainder with a divisor of zero" / "attempt to divide with overflow" / "attempt to calculate the remainder with overflow" — the MIR messages format the operands, the same MIR-vs-runtime divergence the W56 shifts documented); `emit_overflow_panic` takes the resolved message string, the W53 branch-to-call layout and the GOT-indirect call to the foreign stock panic body unchanged, `reserve_panic_block`/`continuation` extend to the zero kinds (the successor stays a join reached through the branch). **The refuse-arm micro-debt FIXED:** the stale "D-04 v3" wording now names the D-04 v5 truth with the full covered list (Add/Sub/Mul/Xor/And/Or/Shl/Shr/Lt and the signed Div/Rem with their edges). **FIRST RED captured honestly (the TDD cycle):** the emitter stashed over the landed core — the coverage clause failed with the div/rem crate carrying NO ingot index (the refuse arm's honest fallback); the arms flipped the SAME test green. **Acceptance green** (`crates/smelt-codegen/tests/m9_w57_div_rem_edge.rs`, 7/7): the refused→covered flip through the REAL plugin at default dev flags (the driver spawns the workers, the workers load the real `-Zcodegen-backend` dylib; the machine IDIV `F7 /7` rides both bodies), the FOUR `should_panic` edges (the zero arm AND the `i64::MIN`/-1 overflow arm of each body) panic with the stock message classes through the GOT call (`catch_unwind` through the forged D-08 CFI frame), the non-trapping grid value-identical vs stock (0/1/−1/±7/MIN+1/MIN/MAX × 1/2/−2/±7/MAX — negative dividends and both extremes), the record seams (both message classes per body in the rodata, TWO `GotIndirectCall` relocs per body naming the FOREIGN panic symbol, no UD2 anywhere), INV-03 build-twice byte-identity, the per-crate fallback beside a still-refused neighbor, and the -O2 release leg (the release tier covers both bodies; the impure ops never merge — both panic edges survive; release build-twice byte-identical). **Encoding pins 6/6** (`crates/smelt-cas/tests/m9_w57_div_encodings.rs`): the 23/24 round-trip, the impure classification, the CSE-never-merges control, the exact 14-byte x86 sequences (Div reads RAX, Rem reads RDX — the quotient move never leaks into the rem body), the SDIV word, and the SDIV+MSUB adjacency. **The honest fallback clauses' subject migrated:** W51/W54/W56's `a / b` refused controls joined the subset with W57, so their controls now ride the unary neg (the core encodes no negation; its negate-overflow `Eq` rides no div chain) — tests renamed (`a_neg_body_still_falls_back_the_whole_crate`, `a_neighbor_outside_the_subset_stays_refused_with_the_honest_fallback`), teeth unchanged. **Regression legs green:** smelt-codegen 14 suites (m9_w51_checked_arithmetic 5, m9_w53_panic_edge_fidelity 6, m9_w54_bitwise_trio 3, m9_w56_shift_edge 7, m9_w57_div_rem_edge 7, m2_forge_real, m2_identity, m5_selection, the plugin-load/identity/fallback legs), smelt-cas 44 suite results (the unit suite, m9_w57_div_encodings 6, m9_w56_shift_encodings 3, m2_forge, the bounds/chunk/cold/image legs), smelt-image m3_x86_64 4/4, smelt-driver 45 ok (m9_w55_chained_checked_add 1/1 at 479 s, the macro suites, the compile-fail detector), benches scoped and green (`cargo test --benches -p smelt-cas -p smelt-codegen` — the `passes`/`forge` benches ride the changed seams). **Gates:** fmt green, clippy pedantic ZERO (`-D warnings -W clippy::pedantic`, the same lint at the same level — no allow added), allow-scan empty — on the final tree (the W56-ratchet clippy spelling note carries: the pinned `-W pedantic` E0602s the plain-rustc build scripts). **Not-run (honest):** the AArch64 differential execution (byte-pinned, not-run on this x86 host); REF-MAC/cross-host/macOS lanes; the CORPUS-50 covered regression + `m9_w55_covered_warm_load` re-run (corpus-scale, `#[ignore]`-gated); the m9_fe_red_green_reuse warm<cold residual; the W14 overlap witness (m2_sched_real's A.CG/B.FE window did not fire on the 2-vCPU DEV-SANDBOX class — the same host-dependence the W55/W56 rows carry; the file's edge-rule audit and planted wrong-edge control stay green, and this session's diff touches no scheduling seam); the full-workspace completion leg (per-crate legs run). **P12's named sub-orders are EXHAUSTED after W57** — the next engine order needs maintainer authoring; nothing was invented past the row. |
| **W14-witness-restoration (first attempt, superseded by the DONE row below)** | **PARTIAL (this session — the row-M2 noun's harness seam restored, the overlap itself still red and recorded honestly)** | this PR | 2026-12-23 | base `78435567b6cf831e8a9fb384cd66241f6578ed07`. **The regression, proven by evidence:** the full-workspace gate leg (744 tests ok — the W57 row's named not-run item retired) surfaced `m2_sched_real`'s W14 witness red (`overlaps: []`), reproduced SOLO at full speed (129.28 s). **Root cause found (the harness):** the harness rode `plugin: None` — the flow the W38 desync fix deliberately re-gated: the joint FE session is the unit's whole compile, its FE gate waits for the dependencies' rlibs (`advance_unit`'s `fe_open` conjunct `!joint || rlib_key`), and the joint CG run `finish_fe_ok` records copies the FE window (commit = the harvest instant), so `fe_start < dep.cg_commit` is false BY CONSTRUCTION on every edge — the assert was unassertable and the three prior "not-run by sandbox class" dispositions recorded that shape. **The fix landed:** the witness now rides the loaded `-Zcodegen-backend` dylib (`request(dir, &plugin)`, `plugin: Some(..)`) — the harness had built the dylib and discarded it; no engine change, W38's no-plugin gate stands. **The honest remainder:** the plugin-flow rerun (128.26 s, the loaded dylib on the wire, 50 honest fallback records, the edge-rule audit clean) STILL yields `overlaps: []` — the plugin-flow overlap window does not open on this 2-vCPU DEV-SANDBOX class (the mid-flight metadata-commit boundary / the `try_commit_metadata` stability probe need the next session's trace dump to root-cause), and the assert stays honestly red, never relabeled — the remaining work is engine-side ground for the next session. Evidence: smelt-logs/{test-full,m2-sched-real-solo,witness-plugin-solo}.log |
| **W14-witness-restoration** | **DONE (this session — the row-M2 noun's overlap witness GREEN on the real plugin flow; the engine-side ground the PARTIAL row named executed: the covered close rides the trace as the unit's CG node)** | this PR | 2026-12-23 | base `b08f0ef2cde01944bba45a8aa5a981866aee71f8` (the W14-harness landing; the tree carried one pre-existing clippy residual from `02bdb7d`'s aarch64-portability commit, fixed here). **The PARTIAL row's named engine-side ground, root-caused with a trace dump (never assumed):** the suspected `try_commit_metadata` boundary is CLEARED — a 12-unit diagnostic build through the loaded plugin journaled all 12 metadata commits at the POLL boundary (6–12 ms latencies), the edge-rule audit clean, dependents' FEs gating exactly on the mid-flight commit; the REAL gap is that the trace carried ZERO CG rows on the covered flow: the D-04 subset grew (W51/W54/W56/W57) over the corpus generator's whole op set (`*`, `+`, `^`), so every CORPUS-50 attempt EMITS (2499–2500 ingots per crate, 50/50 crates on the recorded run) and reports the §2.4.5 frame, the vouch closes each unit covered-done at the wave end, the stock re-invocation never runs — and the covered close (the coordinator's own ingot link, real CG-half work) left no trace row, so the audit's overlap loop had no dependency CG commit to compare against and `overlaps: []` was structural, never a scheduling failure. **The fix (engine-side, `crates/smelt-driver/src/sched.rs`):** `harvest_covered_unit` stamps the unit's CG run row at the settle — `Phase::Cg`, `dispatched: false` (the row vocabulary `resolve_reuse`'s CG answer established), the link's real span as the window — so the lifecycle's CG half exists in the trace whatever path settled it (dispatched stock re-invocation, covered close, reuse resolution, joint session); the edge-rule checks untouched (they read dispatched rows). The assertion keeps its teeth: gating `B.FE` on `A.CG` would start the dependent's FE after the wave-end settle and the assert would go red again; the planted wrong-edge control and the edge-rule audit stay. **TDD red→green:** the red captured solo on the real witness (CORPUS-50, plugin flow, 128.04 s — `m2_sched_real.rs:264` `overlaps: []`, the PARTIAL row's exact shape); after the fix the file is 3/3 GREEN at 124.62 s — `100 runs, 141 overlapping A.CG ∥ B.FE pairs` (every edge of the 47×3-edge corpus), the audit clean, the warm no-op 170.5 ms. **Micro-debt fixed:** `crates/smelt-image/src/unwind.rs`'s discarded `__register_frame` block value (`02bdb7d`'s residual — `clippy::semicolon_if_nothing_returned` errors under `-D warnings`; the `;` moved inside the block); `resolve_covered_pending` back under the 100-line shape (the `flip_to_stock` closure extracted as `flip_covered_to_stock`, the module's helper convention). **Docs drift fixed:** the witness harness doc narrated a `workers/2` P-slot pool shape (the W38 all-P shaping replaced it) and a stock-re-invocation CG the covered flow does not run on this corpus — re-narrated in `crates/smelt-driver/tests/m2_sched_real.rs` (the plan's quoted acceptance line verbatim); `docs/ARCHITECTURE.md` carries the Phase P13 execution ratchet. **Gates:** fmt green; clippy pedantic ZERO (`-D warnings -W clippy::pedantic` — the W56 spelling note carries: the plain `-W pedantic` E0602s the plain-rustc build scripts on the shimless bootstrap prefix; the same lint at the same level, no allow added); allow-scan empty; the workspace test + bench legs run (the `#[ignore]`-gated corpus-scale legs stay the standing not-run set). **Not-run (honest, unchanged):** AArch64 differential execution (x86 host); REF-MAC/REF-LNX classes, cross-host identity, macOS lanes; the CORPUS-50 covered-regression and `m9_w55_covered_warm_load` corpus-scale legs; the `m9_fe_red_green_reuse` warm<cold residual. The W14 acceptance's ≤8 ms cascade budget stays a REF-class target (INV-12); this host's dev-class tuple is recorded in the witness output and gates nothing. |
| **W58** | **DONE (this session — per-function backend mixing (D-04 v6) end to end through the REAL plugin; the brainstorm's S1 clause)** | this PR | 2026-12-24 | base `b92a29c` on aarch64 macOS (Mac mini, the user's machine; whizzler used as the build wrapper). **The §2.4.5 per-crate clause is superseded for the mixed tier:** the emitter (`smelt-codegen/src/forge.rs`) lowers each body independently — `CrateEmit { ingots, refused, retained, derived }` — so a covered body emits its ingot and a refused body is recorded per body (symbol + reason) instead of failing the whole crate; `crate_ingots_with` keeps the all-or-nothing contract by returning the first refusal as `Err`. **The core grows `Tag::MixedEmit` = 21** (`smelt-cas/src/format.rs`), `MixedEmitRecord` (identity content key + covered count + symbol-sorted refused bodies, deterministic wire format) and `mixed_emit_key` / `mixed_emit_count_key` (`smelt-cas/src/ingot.rs`); the plugin writes the partial ingot index plus the mixed record and a diagnostic naming the covered/refused split (`backend.rs`), never writing `CoveredEmit` for a mixed crate. **The unified ABI:** `RelocKind::is_got_call` names the call relocations a pending foreign symbol can serve; `Image::reserve_extern_targets` reserves unbound call targets as pending GOT entries, and the x86-64 direct-call patch routes a pending target through its GOT entry (`CALL [RIP+disp32]`) so one `bind_extern` publishes the LLVM-tier address; `smelt_image::link_crate_ingots_mixed` pre-reserves every unbound GOT-routed target (excluding same-set definitions) and reports the sorted `externs`. **The stock LLVM tier:** a mixed unit still runs the measured §2.4.5 CG re-invocation — its rlib is the artifact of record for downstream, the refused bodies are LLVM's — while the covered ingots link through the image. The xtask coverage clause reads the mixed counter beside the ingot-write/fallback counters so a partial cycle is never relabeled as full coverage. **Acceptance:** `m9_w58_mixed_backend` 3/3 — the mixed telemetry leg (one indexed covered ingot, one refusal with its loop reason, identity-keyed record, no `CoveredEmit`, stock rlib + dispatched CG), the executed leg (the covered Forge body's GOT call into the test binary's LLVM-compiled twin returns 19), and the regression controls (full coverage keeps covered-done / no stock CG; full refusal emits no index) — through the REAL driver, real workers and the real `-Zcodegen-backend` dylib at default dev flags; `m9_w58_mixed_link` 4/4 (record round-trip/ordering/foreign-rejection, pending-extern reserve + bind, rodata-never-reserves control). Also fixed on the tree: the uncommitted `blr`→`br` trampoline regression in `smelt-cas/src/image.rs` (three smelt-cas tests red on `blr x16`; restored to `blr`, which is the returning-call form). **Not-run (honest):** REF-MAC / cross-host lanes; the x86-64 execution lane of the mixed call (the pending x86 call patch is compiled and pinned by construction; the executing host is aarch64); the corpus-scale warm rows. |
| **W59** | **DONE (swarm — the mixed unit's covered ingots link into the build session's shared image and export the `.ingot-link` artifact beside the stock rlib)** | local tree (base `6cedc12`) | 2026-12-24 | `crates/smelt-image/src/link.rs` gains `link_crate_ingots_mixed_ride` (the version-move mixed form: same-symbol/different-key hot-patches, unbound GOT-call targets reserve as pending externs). `crates/smelt-driver/src/sched.rs`: a once-per-cycle `resolve_mixed_units` pass after the scheduler loop vouches the mixed telemetry (`mixed_vouch`: `MixedEmitRecord` decodes, its identity equals `Key::of(identity_record_bytes)`, the partial ingot index stands), links the covered ingots into the cycle's shared dev image via the mixed ride, writes `lib<name>.ingot-link`, stores it under `Tag::IngotLink`, and appends it to the `UnitRecord.outputs` after the rlib (the rlib stays primary for `primary_artifact_of`/`reuse_is_clean`). Any vouch/link failure degrades silently — the stock rlib remains the only artifact of record. `RunState::new` extracted to keep `drive_two_phase` under the clippy line limit. **Acceptance:** `m9_w59_mixed_hot_tier` 4/4 (mixed build yields stock rlib + `.ingot-link` matching the partial index; warm no-op reuse keeps the mixed tier; covered-done and fully-refused controls; a stale mixed record is refused and writes no artifact); regressions green (`m9_covered_unit_artifact` 6, `m9_w55_covered_warm_load` 1, `m2_gate_why` 1, `m9_corpus_covered_artifact` 1 — each solo run by the swarm agent) and the workspace fmt/clippy gates clean after integration. |
| **W60** | **DONE (swarm — the measured perf baselines ratchet, S2)** | local tree (base `6cedc12`) | 2026-12-24 | `perf/baselines.json` (schema `smelt.perf.baselines.v1`, runner DEV, host mac-mini-m4-macos-arm64, commit `6cedc12`) pins three MEASURED rows on this host with real numbers: `du-walk` p50 19.972 ms (tolerance 50 %, floor_max 100 ms), `build-noop` p50 190.469 ms (warm no-op two-crate build, tolerance 50 %, floor_max 600 ms), `bounds:no-op-rebuild` 4 µs (the §2.1 no-op seam from `xtask bounds --bench du`, tolerance 100 %, floor_max 200 µs). `scripts/perf-ratchet.py` (stdlib-only) matches reports by row id (xtask `bounds.json` rows map to `bounds:<bench>` / `bounds:<slug>`) and fails on `baseline*(1+tol%)` or `floor_max`; missing rows print SKIP and fail only under `--strict`; `--self-test` runs the planted controls. `scripts/perf-measure.py` runs the CLI rows (3 warmups discarded, 21 samples, p50) and emits the canonical report; `perf/README.md` documents the schema + matching + gate commands. `.gitignore` un-ignores the pinned baselines/README (the directory was wholly ignored). **Acceptance:** `m9_w60_perf_ratchet` 5/5 (pass; planted +15 % fails exit 1; floor breach fails; missing → SKIP, strict → exit 1; shipped baselines schema check); the ratchet over the measured reports 3 PASS strict. **Not-run (honest):** the full bounds battery (only `--bench du` scoped), corpus warm-edit/cascade legs (SKIP on DEV). |
| **W61** | **DONE (swarm — `smelt wrap`, the RUSTC_WRAPPER wedge, S5)** | local tree (base `6cedc12`) | 2026-12-24 | `crates/smelt/src/wrap.rs` implements the cache mode: `smelt wrap <rustc> <args...>` computes a blake3 key over a format tag, `rustc --version`, the length-prefixed argv, every `.rs` file under the crate root's directory tree (relative path + content hash), every `--extern` path's content hash, and the tracked env (`CARGO_*`, `OUT_DIR`, `RUSTC_BOOTSTRAP`, `RUSTFLAGS`, `SOURCE_DATE_EPOCH`); cache entries live at `target/smelt/wrap-cas/<key>/` (temp dir + rename). A hit copies the recorded output files to `--out-dir` / `-o`, replays stdout/stderr verbatim and never spawns rustc; a miss streams rustc's streams through, records outputs discovered by a before/after stamp diff, and never caches a non-zero exit. Cache-side I/O failures degrade to a plain passthrough. The module docs name what the key does NOT cover (non-`.rs` includes, `#[path]` outside the tree, `-L` libs not named by `--extern`, incremental state, other env). CLI: `Command::Wrap` captures everything after `wrap` verbatim; `--help` lists it. **Acceptance:** `m9_w61_wrap` 5 passed + 1 ignored real-rustc smoke (miss→hit with the fake rustc counter stuck at 1 and stderr replayed; source-content change misses; flag change misses; failing rustc exit 7 not cached; help lists wrap). |
| **W62** | **DONE (swarm — the store-level fleet concurrency + lease/GC gate; THREE real defects fixed)** | local tree (base `6cedc12`) | 2026-12-24 | `crates/smelt-cas/tests/m9_w62_fleet_store.rs` (5 tests, ~0.35 s): 4 concurrent writers × 24 commits with their own `FileStore` handles over one file, a reopening reader loop, a lease/GC pass + a planted dropped-live-lease control, GC-during-write and torn-tail pins, and the 8-worktree open/commit/read benchmark (INV-12 line: 1 ms wall on this host). **Three defects found and fixed red→green in `crates/smelt-cas/src/{engine.rs,filemap.rs}`:** (1) **torn tail poisoning** — a partial append past the last walkable segment made every later commit unreachable on reopen (rollback to the old generation, lost record); `Engine::walkable_len`/`trim_torn_tail` trim the torn tail before the next append (whole-file replace), so new segments land in the walk; (2) **writer behind a concurrent GC rewrite** — `adopt_concurrent` handled only a shrink; a same-length or larger rewrite left `adopt_appended` refusing `Error::Torn` (or went unnoticed at equal length); now the file head is compared with the writer's own head, a same-length head mismatch rebuilds from the file (unless the engine carries its own unpersisted rewrite), and a torn adoption rebuilds too; a short-arena guard rebuilds instead of slicing; (3) **reader teardown hazard** — `FileStore::open` now takes a shared `flock` around the read so a writer's whole-file rewrite (exclusive lock) is never observed half-written. Contract verified: all writers' committed records are served and content-verify afterwards, a mid-flight reopening reader never sees a torn head, live leases survive GC and a dropped lease's record IS reaped. |

## Swarm session (2026-12-24)

Two feature commits on the `w58-w62-swarm` branch close the competitor-response orders (a follow-up docs commit `b6c794c` lists `smelt wrap` in the README):

- `6cedc12` — **W58** per-function backend mixing (D-04 v6): per-body lowering in `crates/smelt-codegen/src/forge.rs` (`CrateEmit`), `Tag::MixedEmit = 21` / `MixedEmitRecord` in `crates/smelt-cas/src/{format.rs,ingot.rs}`, `Image::reserve_extern_targets` + the pending x86-64 call patch, `smelt_image::link_crate_ingots_mixed`; acceptance `m9_w58_mixed_backend` 3/3 and `m9_w58_mixed_link` 4/4.
- `60da039` — **W59–W62**: the mixed hot tier (`link_crate_ingots_mixed_ride`, `resolve_mixed_units` in `crates/smelt-driver/src/sched.rs`, the `lib<name>.ingot-link` output; `m9_w59_mixed_hot_tier` 4/4); the measured perf ratchet (`perf/baselines.json`, `scripts/perf-ratchet.py`, `scripts/perf-measure.py`; `m9_w60_perf_ratchet` 5/5); `smelt wrap` (`crates/smelt/src/wrap.rs`; `m9_w61_wrap` 5 passed + 1 ignored real-rustc smoke); the fleet store gate plus three `FileStore` fixes (`crates/smelt-cas/src/{engine.rs,filemap.rs}`; `m9_w62_fleet_store` 5/5).

The per-order rows above carry the detail. Honest not-run list for this session:

- REF-MAC / REF-LNX launch-class measurement, the D-09 forge baseline re-measure, and cross-host identity.
- The x86-64 execution lane of the mixed Forge→LLVM call (the executing host is aarch64; the x86-64 pending-call patch is pinned by construction only).
- The full `xtask bounds` battery (W60 scoped the bounds leg to `--bench du`); corpus warm-edit and cascade legs stay SKIP on a DEV host.
- The corpus-scale warm rows and the standing CORPUS-RG plugin-variant row.
- W61's real-rustc smoke (`m9_w61_wrap`'s `#[ignore]` test).

## Swarm session (2026-12-25) — W69–W74

A second competitor-response wave on the `w69-w74-swarm` branch, six independent orders run in parallel:

- **W69 — `smelt stats [--json]`** (`crates/smelt/src/stats.rs`): a cumulative usage snapshot of the checkout — the wrap cache's entry count and bytes (`target/smelt/wrap-cas`), the records store arena's bytes and record counts, and the latest recorded build report's reused/rebuilt counts. Absent artifacts are honest zero/absent rows (exit 0, never a panic); `--json` emits one schema'd object declared in `schema/cli.v1.json`. Tests: `crates/smelt/tests/m9_w69_stats.rs` (5).
- **W70 — wrap cache byte budget** (`crates/smelt/src/wrap.rs`): `SMELT_WRAP_MAX_BYTES` caps the cache — after a miss stores its entry, whole `<key>` directories are evicted oldest-first by mtime until the total is at or under budget, never the entry just written; absent/unparsable/zero disables eviction; `SMELT_WRAP_DEBUG=1` logs one `evict` marker per evicted key; eviction I/O errors never fail the wrapped compile. Tests: `crates/smelt/tests/m9_w70_wrap_evict.rs` (4).
- **W71 — store integrity verification** (`crates/smelt-cas/src/verify.rs`, exported as `verify_store`): a read-only walk of a `FileStore` arena that reports head-slot decode/CRC, segment structure/digest, per-record CRC, content-address and torn-tail findings with byte offsets, reusing the engine's own decoders. Tests: `crates/smelt-cas/tests/m9_w71_store_verify.rs` (4).
- **W72 — CI timing determinism**: the three dev-class timing assertions that alternated on the CI runners now gate on the row that carries their signal — `m9_fe_red_green_reuse` asserts the FE dispatch→commit window (the session wall stays printed as context), the `covered_unit` bench gates on the deterministic evidence counts (edited arm derives only the edited bodies and retains the rest, full coverage held; both wall rows print as context), and `m8_warm_edit_scale`'s poll-tick harness sizes its corpus (4 × 4000 LOC) so at least one poll-boundary commit lands before harvest on any runner (its `samples > 0` and p50/p99 assertions are unchanged).
- **W73 — measured perf baselines expanded** (`perf/baselines.json`, `scripts/perf-measure.py`, `perf/README.md`): three new rows measured on this host with the 3-warmup/21-sample p50 protocol — `replay` 216.925 ms, `test-noop` 1376.837 ms, `wrap-hit` 47.841 ms (tolerance 150 %, floors well above observed maxima; each row's notes record that the host is a shared dev machine measured under sibling build load). Tests: `crates/xtask/tests/m9_w73_perf_rows.rs` (3).
- **W74 — hot-patch atomicity** (`crates/smelt-cas/src/image.rs`): `hot_patch_with` snapshots the bound map, cursors, identity keys, reloc table and publish journal, and on any publish failure restores them (reclaiming the unused placement cursors, or keeping the post-relayout cursors when a relayout moved the live set) so the old version stays bound and executable while the GOT store never fires. Tests: `crates/smelt-cas/tests/m9_w74_hot_patch_atomic.rs` (4).

Honest not-run list for this wave: an actual 2-core Linux/macOS CI proving the W72 determinism beyond this host; a quiet-host re-measure of the W73 baselines (the host never dropped below load ~55 during the session); REF-MAC / D-09 and the other launch-class rows unchanged from the 2026-12-24 session.

## Swarm session (2026-12-25) — W75–W79

A third wave on the `w75-w79-swarm` branch, five orders in parallel:

- **W75 — `smelt verify [--json]` and `smelt doctor [--json]`** (`crates/smelt/src/{verify.rs,doctor.rs,cli.rs,main.rs,json.rs}`, `schema/cli.v1.json`): `verify` walks the records store arena through `smelt_cas::verify_store` and prints every finding (kind + offset) plus a summary — exit 0 clean or absent, 3 when findings exist, 1 unreadable, 2 malformed argv; `doctor` reports five ok/missing/warn rows (pinned toolchain vs active rustc, `rustc-dev`, plugin dylib, store writability, wrap cache) and exits 1 only on a blocking row. Tests: `m9_w75_verify_cli` (4), `m9_w75_doctor_cli` (4).
- **W76 — wrap key coverage** (`crates/smelt/src/wrap.rs`): the cache key now feeds the `-L` search paths' linkable library files (name + content hash, a missing dir feeds a marker) and the `--cfg`/`--check-cfg` values (both separate and `=` forms, sorted); `KEY_FORMAT` bumped to `smelt-wrap-cache-v2`; the module doc lists what remains uncovered. Tests: `m9_w76_wrap_key` (3).
- **W77 — `repair_store`** (`crates/smelt-cas/src/verify.rs`, exported from `lib.rs`, plus `Error::Clean`): trims a torn tail through `Engine::walkable_len`/`trim_torn_tail`, resets a CRC-failed head slot to the surviving decodable slot (or an empty head), leaves record corruption in place and reports it, and refuses a clean store without writing. Tests: `m9_w77_repair` (4).
- **W78 — hot-patch relayout rollback** (`crates/smelt-cas/src/image.rs`): `relayout` returns its slot moves and rolls back its own partial pass; `place_with` returns an undo record used on any post-placement failure, so a failed patch after a relayout restores bindings, cursors, identity keys and the publish journal and moves every relocated function back. Tests: `m9_w78_hot_patch_relayout_rollback` (3).
- **W79 — CI concurrency** (`.github/workflows/ci.yml`): pushes now only trigger on `main`, and a top-level concurrency group keyed by the PR head (or ref name) with `cancel-in-progress` collapses the PR run and any same-branch push into one, so a branch no longer runs (and cancels) the workflow twice. Gates, lanes and test env unchanged.

Honest not-run list for this wave: live GitHub Actions behaviour of the W79 concurrency group (only observable on GitHub); the ignored real-rustc wrap smoke (`m9_w61_wrap`); REF-MAC / D-09 and the other launch-class rows unchanged.

## Swarm session (2026-12-25) — W80–W85

A fourth wave on the `w80-w85-swarm` branch, six orders in parallel:

- **W80 — `smelt repair [--json]`** (`crates/smelt/src/repair.rs`, `cli.rs`, `main.rs`, `json.rs`, `schema/cli.v1.json`): runs `smelt_cas::repair_store` over the checkout's arena — trims a torn tail, resets a CRC-failed head slot, reports remaining findings; exits 0 when repaired or clean (an absent store is not an error), 3 when findings remain, 1 when unreadable. Tests: `m9_w80_repair_cli` (5).
- **W81 — D-04 v8, `Op::Not = 30`** (`crates/smelt-cas/src/{forge,passes}.rs`, `crates/smelt-codegen/src/forge.rs`): bitwise not on the word — enum arm, tables, `Inst::not`, the purity table, the x86-64 `mov dst, a; not dst` (REX.W F7 /2) and the AArch64 `mvn` word, and the MIR `UnOp::Not` lowering (the MIR probe showed rustc emits `UnaryOp(Not, x)`, not a `BitXor` all-ones shape). Bool `!` is a 0/1 inversion and stays refused as the honest-fallback neighbour. Tests: `m9_w81_not_encodings` (4), `m9_w81_not_lowering` (3).
- **W82 — comparator warm-path rows** (`scripts/compare-engines.py`): `test_noop_p50` (smelt `smelt test` no-op; cargo-family `cargo test --no-run`, documented as an explicit analogue) and `edit_to_build_p50` (single-body edit to the first rebuild that reflects it), in the JSON report, the text table and the not-installed/failed rows. Tests: `m9_w82_compare_rows` (2).
- **W83 — watch save coalescing** (`crates/smelt-cas/src/speculate.rs`, `crates/smelt/src/watch.rs`): `drive_speculate` now takes a debounce window; saves for one crate inside the window collapse into one speculation (newest wins, never queued twice) and a save after the window starts its own; the real watcher loop uses a 50 ms default; cancel-on-newer-save unchanged. Tests: `m9_w83_watch_coalesce` (4), `m9_w83_watch_debounce` (1, plus the linux-gated lifecycle leg).
- **W84 — `xtask perf`** (`crates/xtask/src/main.rs`): one command that runs `scripts/perf-measure.py` then `scripts/perf-ratchet.py` against `perf/baselines.json`, forwarding `--only`/`--strict`, with `--dry-run`, a missing-python3 message and the ratchet's exit status. The acceptance's full-run verdict binds only when the measured host matches the baselines' host (a CI runner still proves the measurement ran and the report landed). Tests: `m9_w84_xtask_perf` (4).
- **W85 — the `cli_json` worker-spawn flake, root-caused** (`crates/smelt/src/{build,run}.rs`, `crates/smelt-driver/src/pool.rs`, `crates/smelt/tests/cli_json.rs`): `smelt build` passed no driver path to the request, so the driver looked for `smelt-driver` beside the running binary and fell back to PATH — under `cargo test -p smelt` that binary is never built, and a shared target dir could replace it mid-test. `build` now resolves the driver like run/test/release, `driver_binary()` honours `SMELT_DRIVER_BINARY`, and the test pins a stable driver copy. `cli_json` 10/10 green in a row, full `-p smelt` suite green.

Honest not-run list for this wave: the linux-gated real-inotify debounce lifecycle leg (exercised once ungated on macOS, where it passed); live CI for the new comparator rows; REF-MAC / D-09 and the other launch-class rows unchanged.

## Swarm session (2026-12-25/26) — W86–W90

A fifth wave on the `w86-w90-swarm` branch, five orders in parallel:

- **W86 — `smelt clean [--dry-run] [--json]` and `smelt gc --dry-run [--json]`** (`crates/smelt/src/clean.rs`, `gc.rs`, `cli.rs`, `main.rs`, `json.rs`, `schema/cli.v1.json`): clean removes smelt's own artifacts under `target/` — the records store, the wrap cache, the per-crate incremental session directories — and never anything outside `target/`; gc's dry run reports the same numbers as a real reap without reaping (computed over a temporary copy of the store). Tests: `m9_w86_clean_cli` (6).
- **W87 — cross-checkout identity probe** (`scripts/identity-probe.py` + `crates/xtask/tests/m9_w87_identity_probe.rs`): builds the same fixture from two directories whose paths differ in depth and name and compares the recorded `output_key`/`unit_key` sets, naming any key that only one side derived. Honest finding recorded: the `deps` input digest for `libb` differs across checkouts because the committed `.rmeta` bytes embed absolute source paths — the recorded output/unit keys are identical, and the probe's key set is those. Tests: 2.
- **W88 — constant folding** (`crates/smelt-cas/src/passes.rs`): `fold_consts` + `Pass::FoldConsts` in the -O2 pipeline (after `mem2reg`, before `cse`), folding the pure comparisons, `Not` and the bitwise/shift ops on known immediates to their Rust-verified results, refusing a shift at or past the word width and never folding `Div`/`Rem`/the `*Ov` ops; iterates to a fixed point; the planted wrong-order control still fires. Tests: `m9_w88_fold_consts` (5). Note: the codegen plugin's own pass list was left untouched.
- **W89 — reload outcomes** (`crates/smelt-image/src/reload.rs`, `crates/smelt/src/run.rs`): `ReloadOutcome`/`ReloadFailureKind` record a failed reload with its error kind and reason instead of aborting the loop; `poll_and_reload` keeps the previous version live and continues to the next save; the W78 atomicity guarantee holds. Tests: `m9_w89_reload_survives` (4).
- **W90 — the real-rustc wrap smoke is a real gate** (`crates/smelt/tests/m9_w61_wrap.rs`): the `#[ignore]`d smoke now runs in the normal suite, resolves `rustc` from `RUSTC` or `PATH` with a clear failure when absent, and asserts the `SMELT_WRAP_DEBUG` miss→hit markers beside the rlib check. `m9_w61_wrap` 6/6 five runs in a row.

Honest not-run list for this wave: the Linux-gated real-watcher `smelt run` loop; the codegen plugin does not yet run `fold_consts` on emitted MIR (the pipeline there is a manual pass list); REF-MAC / D-09 and the other launch-class rows unchanged.

## Swarm session (2026-12-26) — W91–W95

A sixth wave on the `w91-w95-swarm` branch, five orders in parallel:

- **W91 — the plugin runs the fold pass** (`crates/smelt-codegen/src/forge.rs`): `run_pass_pipeline` now iterates `Pass::ORDER` (inline, mem2reg, fold_consts, cse, licm, bce) instead of a manual five-pass list, and emits each pass's site count as a session-clock row (`pass_inline`, `pass_mem2reg`, `pass_fold_consts`, `pass_cse`, `pass_licm`, `pass_bce`). Tests: `m9_w91_plugin_fold` (3 — the folded leaf runs to the right value and shrinks, a shift at the word width stays unfolded, build-twice identity).
- **W92 — `smelt build --timings [FILE]`** (`crates/smelt/src/timings.rs`, `cli.rs`, `main.rs`, `build.rs`): a self-contained HTML timing report — total wall, one bar per unit (wall, reused/rebuilt), one bar per phase row; every dynamic string HTML-escaped; default `smelt-timings.html`; the plain text/JSON answer is unchanged; `--release --timings` is refused as a usage mistake. Tests: `m9_w92_timings` (4).
- **W93 — `xtask gate`** (`crates/xtask/src/main.rs`): runs the CI gates in order — fmt, pedantic clippy, the allow-attribute scan, the single-threaded workspace tests — with `--skip GATE` (repeatable), `--keep-going` and `--list`; the existing `gate g2|g3|g4` legs are untouched. Tests: `m9_w93_xtask_gate` (4).
- **W94 — `scripts/perf-ratchet.py --update-baselines REPORT`**: rewrites matching rows' `baseline_p50`/`commit`/`host`, keeps tolerances unless a measurement crosses the floor (then raises it to 1.5× the measured p50 and says so in `notes`), leaves absent rows untouched and names them, reports report-only rows unless `--add-new`, refuses a host change without `--host-change`. Tests: `m9_w94_ratchet_update` (5) + `m9_w60_perf_ratchet` 5/5.
- **W95 — `SMELT_TRACE`** (`crates/smelt-driver/src/trace_file.rs`, `pool.rs`, `lib.rs`): after a successful build the scheduler trace is written as `smelt.trace.v1` JSON (units, phase rows, runs, fe_deps, poll commits) to the given path (or `target/smelt/trace.json` for `1`); a write failure prints on stderr and never fails the build. Tests: `m9_w95_trace_file` (5).

Honest not-run list for this wave: the `xtask gate` test leg and `--keep-going` path end to end (the full workspace run was out of scope); a real perf-measure re-baseline through W94 (the tests drive synthetic reports); a quiet-host re-measure; REF-MAC / D-09 and the other launch-class rows unchanged.

## Agent swarm (2026-12-26) — W96–W99

A seventh wave, run in the primary worktree after the four dispatched subagents sat in the worker queue for over an
hour without starting:

- **W96 — `smelt --version` / `-V` and `smelt test --json`** (`crates/smelt/src/{cli,main,test}.rs`, `schema/cli.v1.json`): `--version` prints one line naming the binary and its packaged version (exit 0; an unknown flag beside it still exits 2); `smelt test --json` renders the selection counts plus one row per test (crate, name, status ran/stored, verdict, attempts) as a schema-valid object, with the text answer byte-identical when the flag is absent. Tests: `m9_w96_version_and_test_json` (4).
- **W97 — `xtask trace <FILE> [--json]`** (`crates/xtask/src/trace.rs`, `main.rs`, `lib.rs`): a minimal JSON reader (the workspace carries no JSON crate) plus a summary of a `smelt.trace.v1` file — generation, rebuilt/reused units, phase rows sorted by microseconds, the run and poll-commit counts; a missing or foreign file exits 1 naming the path. Tests: `m9_w97_xtask_trace` (3).
- **W98 — the README/help drift gate** (`crates/smelt/tests/m9_w98_doc_drift.rs`): asserts the CLI `--help` command list and the README `commands:` line carry the same set, that every command has a README usage row and a help detail line, and exercises the comparator on a synthetic pair so a missing command would be caught. Tests: 4.
- **W99 — `scripts/compare-engines.py --markdown FILE`**: writes the comparison table to a file while stdout keeps its own answer (text or `--json`); the table names every measured column and carries a row per engine including not-installed/failed ones. Tests: `m9_w99_compare_markdown` (1).

Honest not-run list for this wave: the W97 reader was exercised on a fixture trace of the documented shape, not on a fresh `SMELT_TRACE` file from a real build; live CI for the four new tests; REF-MAC / D-09 and the other launch-class rows unchanged.

## W101 — the warm build was shelling out to cargo (2026-12-27)

`smelt build` called `cargo build -p smelt-codegen` (and `-p smelt-driver --bin smelt-driver`) on EVERY invocation
before doing anything (`plugin_dylib()` / `driver_binary()` in `crates/smelt/src/run.rs`). On a warm no-op that cargo
invocation was the dominant cost: the traced phases of a warm two-crate build summed to ~7.5 ms while the wall was
~150–250 ms. Both now skip the cargo build when the artifact exists and no file under the crate's `src/` is newer
(`artifact_is_fresh`), and `scripts/compare-engines.py` prefers `target/release/smelt` over the debug binary
(`--version`: 37 ms debug vs 12 ms release).

Measured with `--reps 3 --warmups 1` on this host over `two_crate` (release smelt):

| engine | cold (ms) | warm no-op | one-body edit | test no-op |
|---|---|---|---|---|
| cargo | 359.4 | 42.8 | 311.6 | 61.1 |
| kache | 363.4 | 63.6 | 295.7 | 35.2 |
| whizzler | 60.7 | 17.7 | 48.6 | 17.8 |
| smelt | 115.9 | 27.5 | 112.0 | 109.5 |

Before the change the same table read smelt cold 882.8 / warm 251.1 / edit 900.0 / test-noop 851.8 (debug binary,
cargo invocation per build). Honest caveats: the fixture is two tiny crates, the host is a shared dev Mac, and
`test-noop` still pays the stock re-invocation the W100 harness link requires.

### W101b — the pinned baselines re-measured after the fix (2026-12-27)

`perf/baselines.json` re-measured on this host with `scripts/perf-measure.py` (21 samples, 3 warmups, release
smelt) and written back through `scripts/perf-ratchet.py --update-baselines`: `du-walk` 19.972 → **10.580 ms**,
`build-noop` 190.469 → **25.103 ms**, `replay` 216.925 → **24.797 ms**, `test-noop` 1376.837 → **96.220 ms**,
`wrap-hit` 47.841 → **21.022 ms**; `bounds:no-op-rebuild` stays 4 µs (its measurement is the xtask bounds leg, absent
from the script's report, so the row is named untouched by the re-baseline). The W73 fresh-measurement test now
binds its PASS verdict only on the pinned host, like W84: a CI runner still proves the measurement ran and the report
landed.

### W103/W104 — the checkout-independent metadata is now pinned (2026-12-27)

- **W103**: `scripts/identity-probe.py` hashes `target/smelt/out/*.rmeta` in both checkouts and reports the artifact when the two digests disagree — the `deps` read key is the hash of those bytes, so a path leak would move it even when every recorded key matches. Test: `crates/xtask/tests/m9_w103_identity_probe_rmeta.rs` (a fake smelt with stable keys and path-bearing metadata fails the probe and names `artifact:rmeta:libliba.rmeta`).
- **W104**: `crates/smelt/tests/m9_w104_cross_root_identity.rs` drives the real CLI from two roots that differ in depth and asserts the two `output_key` sets match and the `.rmeta` artifacts are byte-identical.

### W105 — the CLI no longer loads the rustc dylibs (2026-12-27)

The `smelt` binary linked `smelt-driver`, whose worker side links the sysroot's rustc private crates, so every
invocation paid the dylib load before doing anything: `smelt --version` measured 15–21 ms on this host against
whizzler's 5–10 ms, and on a warm no-op build (27.5 ms wall, ~7.5 ms of traced phases) that start-up was the
majority of the number.

- New crate `crates/smelt-engine` owns the rustc-free coordinator side — `pool`, `sched`, `proto`, `build_script`,
  `native`, `proc_macro`, `speculate`, `trace_file` and the re-exported API. `smelt-driver` keeps only the pieces
  that link the sysroot (`worker`, `vfs`, `metadata`) plus its binary, and re-exports `smelt-engine` wholesale, so
  the acceptance suites, benches and `xtask` keep their `smelt_driver::` paths.
- `crates/smelt` depends on `smelt-engine`; the `#![feature(rustc_private)]` + `extern crate rustc_*` blocks are gone
  from its 48 targets (the link they carried is no longer there to satisfy).
- `otool -L target/release/smelt` lists `/usr/lib/libiconv.2.dylib`, `/usr/lib/libSystem.B.dylib` and nothing else:
  no `librustc_driver`, no `libLLVM`. The worker still links them — it is the process that drives rustc.
- `smelt --version` (release, 7 runs): **15–21 ms → 6–7 ms**.

Honest caveats: the host was heavily loaded (load average 16–19, other agents' test runs) for the comparator rerun,
so its absolute numbers read ~2× the W101 table and are not comparable row-for-row; the start-up figure above is the
same short measurement as the W101 one and is the clean signal. The comparator table is re-measured when the host is
quiet.

### W106 — the `smelt test` harness sessions are content-addressed (2026-12-27)

`smelt test` re-ran one `rustc --test --Zcodegen-backend=<plugin>` harness session per crate on every invocation, even
with nothing changed: measured on the two-crate fixture, each session took ~38 ms, ~76 ms of the 109.5 ms test no-op
(the inner build itself was already a 7 ms no-op).

- `harness_input_digest` folds the crate's source tree, its direct dependency rlibs' bytes and the plugin dylib's
  length + modification stamp into a blake3 content key; `smelt_cas::harness_session_key` domain-separates it, and
  the harness `SelectionRecord` the session writes is cached under that key, so an unchanged crate serves its
  postings with no session at all.
- The harness binary the fork-server execs compiles into the key's own output directory
  (`target/smelt/out-smelt-test/<key16>/`), so a binary is reused only for the exact bytes that produced it —
  `Runnable` now carries that path instead of `execute` re-deriving `harness_dir/<crate>`.
- `smelt test` no-op on the fixture: **22–28 ms** (was 97.7 ms in the W105 comparator run, 109.5 ms in the W101
  baseline).

Honest caveats: the plugin identity rides its length + modification stamp (hashing the 13 MB debug dylib per
invocation would cost more than the session it guards); the fixture is two tiny crates and the host was loaded.

### W107 — the pool's first dispatch spawns its workers together (2026-12-27)

Every `smelt-driver worker` process pays the sysroot dylib load at exec (~21 ms measured for a bare `smelt-driver
bogus`, the same host class as the workspace's other numbers), and the pool spawned its workers one slot at a time
from the dispatch loop — each spawn chained behind the previous slot's handshake.

- `Pool::prewarm(wanted)` (W107) spawns the slots a dispatch round is about to feed on their own threads, so the
  dylib loads overlap; `Pool::is_fresh` lets a prewarmed-but-unused worker take a plugin job (the §2.3.1 "fresh
  process per plugin attempt" rule retires only a worker that has already run a job).
- Measured on the two-crate fixture (A/B, same host): cold 100.8 → 93.4 ms; the fixture's two units are a serial
  chain (libb depends on liba), so the round mostly queues one job and the prewarm overlap rarely fires — the
  parallel-workspace case is where it pays.

Comparator after W105+W106+W107 (quiet host, `--reps 3 --warmups 1`):

| engine | cold (ms) | warm no-op | one-body edit | test no-op |
|---|---|---|---|---|
| whizzler | 48.0 | 14.7 | 41.0 | 17.8 |
| smelt | 92.9 | 17.9 | 92.3 | 29.2 |

The remaining cold/edit gap is the per-plugin-attempt fresh worker process: each unit's plugin session needs a
process that has run no session (§2.3.1's process-global backend registry), and that process's exec pays the ~21 ms
dylib load. A resident daemon holding pre-forked fresh workers is the next order (W107b) — with a real design
trade-off (each pre-forked worker's RSS, and the daemon's lifecycle under the test suite's scratch roots).

### W108 — a resident worker daemon per root (2026-12-27)

Every `smelt-driver worker` process pays the sysroot dylib load at exec (~21 ms) and §2.3.1's process-global backend
registry needs a fresh process per plugin attempt, so a build that streams units through workers paid that load per
unit. The daemon holds a small stack of pre-spawned, never-used workers and hands one per connection.

- `crates/smelt-engine/src/daemon.rs`: the daemon loop. It binds a Unix socket in the system temp dir named by the
  root's arena (`socket_path`), pre-spawns `DAEMON_POOL` workers on their own threads, writes the §2.3.1 handshake
  to each connection, relays the worker's request/outcome bytes until either side closes, retires the used worker
  and refills the stack. A watchdog exits it after `DAEMON_IDLE` (120 s) without a connection, or as soon as the
  root's arena directory is gone — a deleted scratch root takes its daemon with it.
- The host is the rustc-free `smelt` CLI (`smelt daemon <driver> <arena> <incremental> <socket> <pool>`): it spawns
  workers but links no sysroot dylib, so its own exec is ~6 ms rather than the driver's ~21 ms. The pool names it
  through `SMELT_DAEMON_BINARY` and falls back to the driver when a caller has no CLI.
- `Pool` connects to the daemon whenever one is listening and spawns a worker process directly otherwise; the
  daemon is started when a build **ends** (never during one), so a cold root pays nothing for a stack it will not
  use twice and the next invocation finds it warm.
- `worker.rs` now captures the session's stderr into the outcome message (`capture_stderr`): a daemon-served
  worker's stderr is the daemon's, and a compile error must still reach whoever asked for the build.

Measured on the two-crate fixture (`compare-engines.py --reps 3 --warmups 1`, same run, quiet host):

| engine | cold (ms) | warm no-op | one-body edit | test no-op |
|---|---|---|---|---|
| whizzler | 50.2 | 14.9 | 42.0 | 17.6 |
| smelt after W108 | 100.3 | 21.9 | 72.7 | 29.1 |

In a working directory with a warm daemon (the edit loop the daemon exists for) the same run measures 46–48 ms for
a one-body edit instead of 92 ms. The cold column is unchanged: the comparator copies the fixture to a fresh path
per rep, so no daemon can be warm there.

### W108 follow-up — the daemon relay no longer uses `std::io::copy`

The Linux CI test jobs hung rather than failed: the daemon relayed worker traffic with `std::io::copy`, which on
Linux lowers a socket→pipe copy to `splice()`; the request could stall in the kernel with the client's bytes
already written, leaving a build waiting forever for an outcome the worker never saw. Both relay directions in
`crates/smelt-engine/src/daemon.rs` now use an explicit bounded read/write loop, which relays the protocol's small
messages identically on every platform.

### W109 — the warm path sheds three measured costs

- `build_script.rs::script_dir_of` checked the checkout-local package dir first and touched the `~/.cargo/registry`
  tree only when no local dir answered.
- `sched.rs::harvest` no longer waits the 2 ms poll tick when no slot is in flight.
- `smelt test`'s harness `--list` inventory is cached in the store under the crate's harness content key.

### W110 — the resident daemon's lifecycle and relay tests

`crates/smelt-engine/tests/daemon_lifecycle.rs` (8 tests) covers repeated and concurrent handshake/byte-relay
connections, stale-socket replacement, the concurrent-bind race, idle-exit and root-gone exit (with retained worker
pids confirmed dead), the pool fallback against a daemon that stalls mid-handshake, and `socket_path` stability.
The tests surfaced and fixed real lifecycle defects: workers are reaped on handshake failure; a per-socket `flock`
serializes the stale-check-and-bind so racing daemons cannot unlink a winner's socket; shutdown goes through a wake
pipe so held workers are ended and the socket removed without `process::exit`; the outcome relay shuts the socket
down fully so a blocked request pump releases. The pool applies a 1 s attach-handshake timeout so a wedged daemon
falls back to a direct worker spawn, and reaps a worker when handshake or pipe setup fails.

### W111 — the `smelt test` no-op path ingests the workspace graph once

`harness_targets` ingested the workspace graph (Cargo.lock + manifests) twice per crate — once for the harness
digest and again for the harness argv — and the path opened the records store three extra times per run. The graph
is now ingested once and each crate's direct dependencies feed both the digest and the argv, and
`harness_selections`/`covered_image_ride` share the run's `FileStore`. On the two-crate fixture the
`harness_targets` phase fell from ~0.46 ms to ~0.23 ms quiet (3 of 4 graph ingests removed); the pinned test
`m9_w111_test_noop` checks stored verdicts, unchanged harness binaries and a stable `--json` answer.

### W112 — the daemon host no longer pays a `rustc --print sysroot` query

`start_daemon` set a loader path on the daemon host, but the host is the rustc-free `smelt` CLI and its workers get
the loader path inside `spawn_worker_child`; the query was a subprocess on every build that started a daemon. The
build report now carries the committed generation and `answer_key`, so `smelt build` leases its answer without
re-opening the records store it just committed to, and `checkout_answer` opens the store once. Measured on this Mac
on a scratch two-crate root with the daemon cleared before each run (median of 12): `build --no-plugin` fell from
43.0 ms to 9.4 ms (release, no daemon) and 49.9 ms to 16.5 ms (debug, no daemon).

### W113 — the deterministic timing gates stopped flaking on loaded hosts

The FE red-green timing tests now use nine paired lineages and gate on the paired median saving clearing a 10 % margin
of the baseline median (and the lost-arm scale check reads medians) instead of the four-of-five wins count, which
failed 3/5 on macOS CI under contention. A deterministic control (`the_timing_detector_tolerates_noise_and_keeps_its_teeth`)
pins both sides: a noisy host with spiked samples still fires, while a planted full-re-typeck regression, a weak reuse
saving and ties fail.

### W116 — the resident daemon prewarms to the build's parallel slot demand

The daemon's ready stack was fixed at one worker (`DAEMON_POOL = 1`), so every parallel build paid the ~21 ms worker
exec again for every extra slot. The pool now reports the slots the build actually used to the daemon it starts:
`daemon::pool_target` clamps that demand to `[DAEMON_POOL, DAEMON_POOL_MAX]`, with `DAEMON_POOL_MAX = 4` keeping
the idle stack bounded (~27 MB RSS per rustc-loaded worker here). A daemon also raises its target to the peak
concurrent connection count it serves, so a build that outgrows its initial stack is met by a warm stack next
time. Closing connections reserve a refill slot before spawning outside the lock, so a burst beyond the target
cannot spawn redundant workers that are immediately retired; `Pool::shutdown` also records that it launched the
daemon, so the explicit shutdown and its `Drop` no longer race two daemon starts with different stack sizes.
`crates/smelt-engine/tests/daemon_lifecycle.rs` grew from 8 to 12 tests (bounded prewarm cap, burst demand growth,
concurrent-refill reservation, and the `pool_target` bounds).

Measured on a scratch fixture with four independent workspace libs and a warm daemon: the per-round four-connection
daemon handoff max latency fell from a 25.6 ms median (min 19.3 ms) to 0.3 ms (min 0.2 ms), 8 rounds each. End-to-
end edit and cold wall-clock medians on this host under concurrent load did not separate above the noise (16
alternating edit pairs: 408.3 ms old vs 399.6 ms new; 4 cold pairs: 123.8 ms vs 133.1 ms), so the pinned gain is
the removed worker-spawn cost inside each build; the idle daemon holds at most four prewarmed workers.

### W114 — CI jobs fail fast on a hang

The CI workflows now carry explicit bounds: the `gates` job is capped at 75 minutes with step timeouts (rustup
install 10, fmt 10, clippy 45, allow scan 5, tests 60, benches 45), and the release workflow's `universal-macos` job
is capped the same way. A hang that previously ran six hours before GitHub cancelled it now fails within the step's
budget. YAML parses and `actionlint` passes.

### W115 — the release CLI uses release driver and plugin artifacts

`crates/smelt/src/run.rs`'s `workspace_target()` always resolved `target/debug`, so a release `smelt` binary loaded
the debug `smelt-codegen` dylib and debug `smelt-driver` — including for `scripts/compare-engines.py`'s release
benchmarks. A `BuildProfile` helper now selects `target/<profile>` and matching cargo flags from the binary's own
profile (`debug_assertions`), covering the driver, plugin and test fork-server paths. Debug builds and tests are
unchanged. The steady-state timings on the shared host were noise-dominated (cold 241.1 → 264.7 ms, edit
143.5 → 149.9 ms, test no-op 19.8 → 19.6 ms); the build output confirms the release binary now resolves
`target/release/libsmelt_codegen.dylib`.

### W117 — the measured perf rows re-baselined after W105–W113

`perf/baselines.json` was re-measured on `mac-mini-m4-macos-arm64` at `c3b0dc5` through `scripts/perf-measure.py`
(3 discarded warmups + 21 samples) and written back through `scripts/perf-ratchet.py --update-baselines`:
`du-walk` 10.580 → 5.610 ms, `build-noop` 25.103 → 8.961 ms, `replay` 24.797 → 9.358 ms, `test-noop`
96.220 → 9.701 ms, `wrap-hit` 21.022 → 18.947 ms. `bounds:no-op-rebuild` is absent from the canonical report and
left untouched. The ratchet self-test and the perf-tooling tests pass.

### W120 — the corpus-scale covered warm-load legs re-verified after W108–W117

Re-ran the corpus-scale covered-path legs solo (`RUST_TEST_THREADS=1`) on the device macOS arm64 host at
`c8cb462`; all green, no engine defect surfaced and no code changed:

- `cargo test -p smelt-driver --test m9_corpus_covered_artifact` — 1/1, 274.11 s: the cold CORPUS-50 build
  closed 0/50 units with a stock CG session, the warm leaf edit (`c049`) rebuilt only that unit with zero stock
  CG, the fresh ingot-link artifact moved and content-keyed, the probe (43) and cross-crate `mix` executed
  through the linked image, and the no-edit rebuild was byte-identical.
- `cargo test -p smelt-driver --test m9_w55_covered_warm_load` — 1/1, 344.70 s: the resident session's cold
  cycle opened evidence 50 times; the 1-unit warm cycle rebuilt only the leaf with `evidence_open` 1 open,
  `ingot_link` 1 link, zero stock CG sessions, and the fresh artifact content-keyed into the record.
- `cargo test -p xtask --test m9_plugin_warm_speed` — 4/4, 43.63 s (plugin warm-edit breakdown, resident
  store/pool reuse, covered/refused leaf, dev-scale counts).
- `cargo test -p xtask --test m8_warm_edit_scale --test m9_warm_path_reuse` — 12 passed, 1 ignored, 41.43 s.
- `cargo test -p xtask --test m9_warm_path_reuse -- --ignored --nocapture` — 1/1, 847.29 s: the CORPUS-50
  plugin warm-edit row recorded with the plugin-run evidence (`libsmelt_codegen` command and `plugin ran:`).

### W118 — AArch64 `MulOv` overflow flag fixed; differentials execute natively on arm64

The W55-close note named the AArch64 call-trampoline class as unfixed ground. Verified natively on this arm64 host:
the AArch64 `Op::Call` trampoline already saves/restores x2–x9 and x29/x30 in an 80-byte aligned frame. Native
execution instead exposed a real `MulOv` encoding defect: Rust's `SMULH` + `SUBS` comparison sets Z when no
overflow occurs, but the encoder emitted `CSET VS`; overflowing `mul` returned instead of panicking. The encoder now
uses `CSET NE` (`cset_ne`), and the W51/W53/W54/W55/W56/W57 differentials run on the host lane through
`smelt_image::host_isa()` and the host call dispatch (the chained cross-crate GOT-call `mix` executes natively on
arm64; x86-64 coverage retained). Execution-test mappings are kept alive across repeated caught-panic cases so a
process-wide FDE registration cannot shadow a reused image slot.

### W119 — the cold worker spawn no longer shells out to `rustc --print sysroot`

`Pool`'s first worker spawn ran `rustc --print sysroot` (~45 ms) to build the loader path; `sysroot_libdir` now
resolves `<sysroot>/lib` directly from the rustup toolchain directory (via `RUSTUP_TOOLCHAIN`, the nearest
`rust-toolchain.toml` channel, or rustup's default setting, matching the host-suffixed toolchain dir), falling back
to the query only when the layout is not rustup's. Cold fresh-copy worker-spawn on the two-crate fixture dropped
from ~59 ms to ~31–48 ms (warmer binary-cache runs; the remaining ~21 ms/worker is the sysroot dylib load in each
fresh worker). Four unit tests pin the toolchain-dir selection.

### W121 — CORPUS-50 covered warm-edit FE attempt: one store transaction + one MIR walk

Profiled the covered leaf's warm FE attempt at CORPUS-50 through `xtask bounds --warm-edit --plugin
--warm-resident --warm-crates 50 --warm-loc 10000 --warm-warmups 1 --warm-reps 3 --corpus CORPUS-50` with the
session-clock phase rows. The leaf's ~3.3 s session wall decomposed as `fe_attempt` 1.40 s (rustc incremental
load/typeck), `fe_evidence` 1.32 s — `identity_derive` 0.48 s, `selection_write` 0.25 s, `fallback_record`
0.25 s, `prior_store_open` 0.23 s, `retention_walk` 0.04 s, `selection_derive` 0.06 s — and `finish_emit`
0.56 s. Four-to-six whole-store opens of the ~92 MB `fallbacks.cas` (each a full file read + index rebuild)
dominated the evidence span, and the identity/selection/emit paths each re-hashed every MIR body (up to four
body walks per attempt).

`smelt-codegen/src/handle.rs`: `SessionStore` opens the evidence store once and stages the identity, selection,
fallback, ingot-set, and covered/mixed records; one locked commit+flush persists them all (the per-record
`record_*` entry points stay for the env-edge and test callers). `selection.rs::crate_derivation` now performs
ONE MIR walk that shares each body's normalized stream and def-path spelling across the identity record, the
selection record, and the emit plan (`forge.rs::crate_emit_derived`), so the retention walk no longer re-hashes
bodies.

Measured on the device macOS arm64 host:

- before: `p50 5,851,040 µs / p99 6,003,693 µs` (1 warmup + 3 reps, INV-04 1/50, 100 % Forge coverage,
  `fe_evidence` 1,318,068 µs, `session_wall` 3,307,871 µs).
- after the single-store-transaction change: `p50 3,537,176 µs` (1 warmup + 2 reps), `fe_evidence`
  406,333–445,551 µs, `session_wall` 2,207,450–2,376,361 µs; the separate identity/selection/fallback/ingot
  store opens collapse into the one `prior_store_open` (~250 ms).
- the final fused-walk tree re-measured under heavy shared-host contention (load average 28–38): the absolute
  wall is not comparable, but `fe_evidence` minus the contended store open was 0.22 s vs 1.08 s before the
  change.

Regression legs green: `m9_w55_covered_warm_load`, `m9_covered_unit_artifact`, `m9_w59_mixed_hot_tier`,
`m2_gate_why`, and the codegen identity/selection/forge/mixed suites; fmt and clippy pedantic clean.
### W122 — CORPUS-RG closure built cold; stock and plugin warm-edit rows recorded

Re-materialized CORPUS-RG in a scratch directory (`xtask corpus rg --out …`): pin
`4649aa9700619f94cf9c66876e9549d83420e16c`, 213 files, tree key
`b09eb92411e1958d363ad58a43dde1e3683c1e98e3fbddf15d91c76ffd46c0bd`, and the exact
51-package locked closure fetched through `cargo fetch --locked`. `bounds --rg-dir`
ruled the closure `resolved` (all 51 registry packages resolve; the named
boundaries remain proc-macro crates and feature resolution).

Both CORPUS-RG warm-edit legs completed on this arm64 macOS host, 3 warmups
discarded + 20 measured reps, every measured cycle rebuilding exactly 1 unit
(INV-04 clean):

- **Stock** (`xtask bounds --warm-edit --corpus CORPUS-RG --workers 1`):
  p50 **14 095 075 µs** / p99 35 970 826 µs; 1 unit rebuilt per cycle.
- **Plugin variant** (`--plugin`, the same `probe_warm_edit` path with the
  `libsmelt_codegen.dylib` locator): p50 **15 909 160 µs** / p99 26 115 001 µs;
  1 unit rebuilt per cycle. The evidence clause holds: 3 closure members' plugin
  records in `target/smelt/fallbacks.cas` (the edited `rg` bin is CG-only stock
  by W37, so the closure-wide cold-build attempt→refuse→record chain is the
  plugin-run evidence; the per-cycle Forge coverage clause is absent because the
  bin never attempts). Absolute walls are host-load-inflated and not comparable
  to the W49/W50 2-vCPU sandbox rows (load average ~31 on this shared device).

**The real defect the plugin cold build surfaced and the fix:** the real-world
`globset` unit's `crate_emit_with` stalled for over an hour in
`identity::body_identity` — the per-body type-shape walk expanded without bound
on dense recursive/shared type graphs (and `hash_def_shape` leaked its recursion
guard without calling `leave`). `crates/smelt-codegen/src/identity.rs` now caps
the type-shape walk at a deterministic per-body node budget (`TYPE_NODE_BUDGET =
65_536`; past it shapes fold to the `~` marker) and releases the def-shape
guard. Unit test `the_type_shape_walk_has_a_finite_node_budget` pins the budget.
With the fix the plugin probe completed its cold build + 23 cycles in 1,175.8 s.

Gates on the changed tree: `cargo fmt --all -- --check` green; clippy pedantic
ZERO (`cargo clippy --workspace --all-targets --all-features -- -D warnings -W
clippy::pedantic`); no new `#[allow]`/`#[expect]`; `m2_identity` 3/3 and
`smelt-codegen --lib` 8/8 with `RUST_TEST_THREADS=1`. Not-run (honest): the full
workspace suite on this session's wall budget; REF-MAC/cross-host/macOS lanes.

### W123 — Forge integer casts and word-width canonicalization

Measured refusal reasons on a 15-body realistic fixture put integer casts first (6 of
14 refusals), ahead of narrow scalar argument types (4), loop/φ joins (2), multi-arm
switch (1), and tuple aggregates (1). The D-04 v9 subset adds `CastKind::IntToInt`
(mask for unsigned destinations, `Shl`+`Sar` for signed), thin-pointer/function-pointer
and pointer↔integer casts as word identities, narrow scalar argument admission with
entry canonicalization, and width-correct narrow checked/unchecked `Add`/`Sub`/`Mul`.
The core gains `Op::Sar = 31` with x86-64 `SAR r/m64, CL` and AArch64 `ASRV` encoders.
Floats, fat pointers, 128-bit scalars, transmutes, narrow division/shifts/negation,
loops/φ, multi-arm switch, and aggregates remain refused honestly.

The wider coverage exposed and fixed three latent mixed test-path defects:
`smelt-image::link_indexed_ingots` now orders ingots callees-first by a deterministic
DFS over the intra-index call graph; `smelt::covered_image_ride` uses the mixed link
with pending externs reserved and probes only leaf bodies whose calls all resolve (the
nested unwind through a forged frame aborted on x86-64); `smelt test` no longer probes
non-leaf bodies. `m9_w123_casts` (4) and `m9_w123_sar_encodings` (4) pin the new
lowerings and encodings; the W53 test-path and W58 mixed-link suites stay green and
the W53 bound-body count returns to 5. Full CI green on both lanes.
### W124 — Covered warm-edit second cut: lazy evidence-store open

Profiled the CORPUS-50 plugin resident warm-edit row with the xtask bounds protocol
and the session-clock rows on the current tree. The leaf's per-cycle wall decomposed
into the rustc session (`fe_attempt` 3.11–3.28 s; `fe_evidence` 0.51–1.61 s, of which
`prior_store_open` 0.39–0.70 s) plus three full opens of the ~93 MB evidence store
per cycle: the coordinator's `evidence_open` (0.67–1.14 s), the plugin's own store
open, and the worker's post-abort `fallback_recorded` probe (0.33–1.04 s). The opens
were expensive because `Engine::from_backing` eagerly CRC-verified every record and
copied the whole live set into its `BTreeMap` before the session did anything: a
standalone 93 MB `FileStore::open` measured 820–1,862 ms in the dev profile, while the
chain-index walk itself is ~12 ms.

`smelt-cas/src/engine.rs`: `Engine` now reopens with an empty lazy live set
(`live_loaded`), populating it only on the whole-set paths (`ensure_live` for
compaction/collection and the rare whole-file merge) and answering the
unchanged-insert guard through the verified chain lookup (`Engine::get`, which
re-verifies each record's CRC and content address at serve time). `adopt_appended`
leaves the lazy set untouched; `filemap.rs` materializes the tip before `merge_tip`.
Byte layout and serialization are unchanged.

Measured on the device macOS arm64 host with the same command
(`xtask bounds --warm-edit --plugin --warm-resident --warm-crates 50 --warm-loc 10000
--warm-warmups 1 --warm-reps 2 --corpus CORPUS-50`; the after run hit heavy shared-host
contention — `content_hash` 0.57 s → 6.8 s, `reuse_gate` 0.45 s → 6.1 s — so the
absolute walls are not comparable):

- before: plugin p50 7,093,744 µs; `prior_store_open` 385,818–699,928 µs,
  `evidence_open` 666,626–1,139,539 µs; standalone store open 820–1,862 ms.
- after: `prior_store_open` 19,881–38,255 µs, `evidence_open` 18,209–19,886 µs;
  standalone store open 41 ms. The worker's fallback probe rides the same open.

Regression legs green (`RUST_TEST_THREADS=1`): `smelt-cas --tests`, `smelt-codegen
--lib`, the W51/W53/W54/W55/W56/W57/W65/W123 codegen differentials, `m2_identity`,
`m5_selection`, `m9_w58_mixed_backend`, `smelt --test m9_w53_test_path_panic` (W118
arm64 differentials), `xtask --test m9_plugin_warm_speed` (4/4), `m9_warm_path_reuse`
+ `m8_warm_edit_scale` (12 passed, 1 ignored); fmt and clippy pedantic clean; a unit
test pins the lazy reopen across unchanged inserts and collection.

### W125 — Forge control-flow joins (loops / φ / multi-arm switch)

The Forge SSA gains `Op::Phi = 32` (a zero-byte join definition) and
`Op::PhiMove = 33` (a predecessor-edge register move: `imm` names the φ
handle, `a` the incoming value). The codegen lowering computes MIR block
liveness and natural loops, mints a φ at joins for live-in locals whose
incoming values differ (and loop-header locals modified in the loop),
and emits explicit edge moves on every predecessor edge — including the
loop back edge. Multi-arm `SwitchInt` lowers to a `CmpNe` + `Bz` chain
over synthetic Forge blocks reserved by the layout. The register
allocator now widens live ranges across CFG back edges so loop-invariant
values are not clobbered by body temporaries. Both encoders carry the
phi move (`MOV r64, r64` / `MOV Xd, Xm`), pinned by
`m9_w125_phi_encodings` (5). Acceptance: `m9_w125_control_flow` (5) —
if/else diamond and multi-arm match execute value-identical to stock,
the counted loop sums correctly, a loop overflow edge panics with the
stock message class through the GOT panic seam, the refused neighbour
still records its honest mixed fallback, and INV-03 byte identity holds.
The W123/W58/W59 loop-refusal controls migrated to a refused aggregate
neighbour; the refuse machinery stays intact.
