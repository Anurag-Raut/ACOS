# CLEANUP-CANARY: why `guest_cannot_overwrite_boot_art_or_the_classpath` was red

Base: origin/main 68d3d5b3a. Test: `crates/acos-art/tests/cleanup.rs`
(`guest_cannot_overwrite_boot_art_or_the_classpath`, the S4 canary).

## Verdict

Not a sandbox hole. The test's before/after md5 snapshot included a file the
launcher itself legitimately re-installs on every run (`<data>/shim/libartshim.so`),
and the snapshot was taken from a stale shared warm `/data`. No guest write was
involved.

## Evidence

1. Reproduced on origin/main: the guest-side assertions (`READ`, `DENIED`, no
   `WROTE`) all passed; only the host-side `assert_eq!(before, after)` failed.
   The md5 vectors differ at exactly one index, 2 = `/data/shim/libartshim.so`
   (`ccc0dae0...` -> `509bc5ea...`). `acos.properties`, `classpath`, `classes.dex`
   and `ld.config.txt` were identical before and after, so both earlier hints
   (acos.properties, the 2026-11-11 `classes.dex`) are refuted on current main (the
   acos.properties regeneration was already handled by a pre-snapshot refresh).
2. No guest involved: on a copy of the warm data, `acos-art build-shim --data <copy>`
   alone (a host-side command, no sandbox, no guest) changes `shim/libartshim.so`
   from `ccc0dae0...` to `509bc5ea...`, the same "after" hash the canary saw.
3. The writer is `build_shim()` -> `build_cache::install()` in the launcher
   (`crates/acos-art/src/lib.rs`, `build_cache.rs`). Every `run`/`launch`/`session`
   compiles (or fetches from the content-addressed build cache) the shim for the
   *current* `artshim.c` and atomically renames it over `<data>/shim/libartshim.so`
   whenever the sha256 differs. The shared warm copy
   (`.cache/art/data/shim/libartshim.so`, 2026-12-06 20:04) was last installed by a
   launcher whose `artshim.c` differs from main's, so any checkout whose source
   differs from whichever checkout last launched against the shared warm data sees
   the shim "change". That is why it failed "deterministically on several branches"
   with and without their changes: it depends on the state of the shared warm cache,
   not on the branch diff.
4. The guest cannot write the shim: `/data/shim` is `--ro-bind` in the guest and
   Landlock grants write only on the per-run roots.

## Second finding: the boot.art target was silently dropped

The canary only added `/data/img/x86_64/boot.art` when the host already had an
image (`.cache/art/data/img` or `.cache/art-exp/data/img`). This host has neither
(`.cache/art/data/img` is empty), so the test, named after boot `.art`, was checking
five targets, not six. `acos-art build-image` takes about 7 s here.

## Fix (test only; no sandbox change, nothing weakened)

* Prime run: one no-op launcher run (the `Canary` class now exits on any argument)
  before the "before" snapshot, so every derived input the launcher regenerates
  (`acos.properties`, linkerconfig, classpath pair, `libartshim.so`) is current.
  The before/after comparison then covers only what the guest did in the second
  run. This replaces the single-file `acos.properties` refresh and works from any
  stale warm cache.
* The `boot.art` target is mandatory: the test builds an image into its scratch dir
  with `acos-art build-image` (see the review follow-up below; a host that cannot is
  a loud failure, never a silent narrowing).
* Positive control: the guest also writes `/data/misc/canary-control` (a path the
  sandbox legitimately leaves writable) and the test requires `CONTROL-WROTE`, so the
  `DENIED` lines are known to be sandbox refusals and not a canary that cannot write
  at all (Java reports EACCES/EROFS as `FileNotFoundException`, so the exception name
  alone cannot tell them apart).
* The canary set is unchanged (six targets, now always six) and still requires
  `READ`, `DENIED`, no `WROTE`, and identical host md5s.

## Does the test still bite?

Mutation runs (all reverted):

* `/data/img` bind made writable in the sandbox command builder alone: still passes,
  because Landlock independently denies the write (defense in depth, expected).
* Same bind made writable and `/data/img` added to `landlock::READ_WRITE_ROOTS`:
  the test fails with `WROTE /data/img/x86_64/boot.art`.

## Results

* Before the fix, origin/main with the shared stale warm data: FAILED (reproduced
  twice, same md5 index).
* After the fix: passes (about 4 s) in a worktree whose shared warm copy still holds
  the stale `libartshim.so` (the test works on a private copy; the shared cache is
  untouched) and which has no boot image on disk. A worktree has no warm state of
  its own (`.cache/art` is a symlink), so this is both the fresh-worktree and the
  stale-warm-cache case.
* `cargo test -p acos-art --test cleanup`: 9 passed (second full run). One earlier
  parallel run had `log_spam_keeps_the_launcher_peak_rss_under_256_mib` fail with
  "the session did not exit after `close` within 10 s" while several suites were
  loading the host; it passed alone and in the following suite run (a load-sensitive
  flake, untouched by this change).
* `cargo test -p acos-art`: all lib and integration suites pass except tests that
  need `fixtures/build/{apps,dexprogs}` (counter.apk, dexprogs), which a fresh
  worktree does not have (environment, not a regression). With `fixtures/build`
  linked from the main checkout, `cleanup`, `launch_hang` and `r3_crash_evidence`
  pass.
* `tools/verify/check-layout.sh`: ok.

## Review follow-up (PR #42)

The test must never pass vacuously, so the first version was tightened:

* **boot.art prerequisite and build failure.** The prerequisite is now checked
  directly (`dex2oat64` in the sysroot, via `require_prereq`). `acos-art build-image`
  must then succeed: a failure, a timeout or a missing `boot.art` is an `assert!`
  whose message carries the full build-image stdout and stderr.
* **Image never shared.** The image is always built fresh into the test's scratch dir
  (about 7 s), never taken from `.cache/art/data/img` or `.cache/art-exp`. A regression
  that let the guest write it cannot damage a shared image, and the files are mode
  0644, so only the sandbox (bwrap bind plus Landlock) refuses the write.
* **More canary targets.** `/system/framework/framework.jar` and
  `/apex/com.android.art/javalib/core-oj.jar` (separate read-only mounts) are now
  guest targets with host-side md5 comparison (six targets became eight, plus the
  control write).
* **No silent None.** A javac or d8 spawn error goes through `require_prereq(false, ..)`;
  scratch I/O uses `expect()`; a missing `classes.dex` after a successful d8 is an
  `assert!`. Every `None` path is now a loud prerequisite failure or a counted skip.
* **Timeout and cleanup.** `build-image` runs under `Reaper::wait_or_kill` (300 s,
  output to a scratch log). A `ScratchGuard` drop guard removes the scratch dir (copy
  of `/data`, image) even when the test panics.

Mutation re-run (sysroot copied to `.cache/sysroot-mut` and selected with
`ACOS_ART_SYSROOT`, so the shared sysroot was never at risk; reverted and deleted):
the apex module bind made writable and `/apex/com.android.art` added to
`landlock::READ_WRITE_ROOTS` makes the test fail with
`the guest was not denied write access to /apex/com.android.art/javalib/core-oj.jar`
(`WROTE /apex/com.android.art/javalib/core-oj.jar`, `CONTROL-WROTE`). The analogous
`/system` mutation broke `build-image` itself (exit 2), which now fails the test loudly
with the build log instead of passing.

Results after the follow-up: `cargo test -p acos-art --test cleanup` 9 passed
(fixtures/build linked from the main checkout), `tools/verify/check-layout.sh` ok.
