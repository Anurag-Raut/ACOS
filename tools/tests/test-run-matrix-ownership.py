#!/usr/bin/env python3
"""tools/verify/run-matrix.sh: the harness must not own the artifacts directory.

`acos verify --artifacts <dir>` owns that directory (ADR-0026, one run owns one
artifacts directory): an existing directory with files in it is another run's
evidence and is refused with INVALID_ARGUMENT. `run-matrix.sh` used to
`mkdir` the row directory and write its own `stdout.json` into it *before*
launching verify, so every row came back `verdict=error class=harness`
(REL3P, `results/handoff/REL3P/art/matrix-counter-refapp.json`).

This test extracts the driver the script actually embeds, runs it against a
stub `acos` that enforces the same ownership rule, and requires both rows to be
real passes. Before the fix the stub sees a non-empty directory and both rows
are harness errors, so the test fails; after it, verify creates the directory
and the harness moves its logs in afterwards.

Run: python3 tools/tests/test-run-matrix-ownership.py
"""
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
SCRIPT = os.path.join(REPO, "tools", "verify", "run-matrix.sh")

PASSES = FAILURES = 0


def check(name, cond, detail=""):
    global PASSES, FAILURES
    if cond:
        PASSES += 1
        print("PASS %s" % name)
    else:
        FAILURES += 1
        print("FAIL %s%s" % (name, (" -- " + detail) if detail else ""))


def extract_driver(text):
    """The `cat >"$ARTIFACTS/driver.py" <<'PY' ... PY` heredoc body."""
    m = re.search(r"cat >\"\$ARTIFACTS/driver\.py\" <<'PY'\n(.*?)\nPY\n", text, re.S)
    if not m:
        raise SystemExit("run-matrix.sh: driver heredoc not found")
    return m.group(1)


STUB_ACOS = """#!/usr/bin/env bash
# Stub of `acos verify` with the real artifacts-ownership rule.
set -uo pipefail
if [ "${1:-}" = "verify" ] && [ "${2:-}" = "--help" ]; then
    echo "Usage: acos verify <scenario> [--json] [--artifacts DIR]"
    exit 0
fi
scenario=""
adir=""
while [ $# -gt 0 ]; do
    case "$1" in
        --artifacts) adir="$2"; shift 2 ;;
        --engine) shift 2 ;;
        --apk) shift 2 ;;
        --help) echo "Usage: acos verify"; exit 0 ;;
        -*) shift ;;
        *) scenario="$1"; shift ;;
    esac
done
if [ -n "$adir" ] && [ -d "$adir" ] && [ -n "$(ls -A "$adir" 2>/dev/null)" ]; then
    printf '{"ok":false,"status":"error","error":{"code":"INVALID_ARGUMENT","message":"artifacts directory already holds an incomplete earlier run, so this run may not write into it"}}'
    exit 1
fi
[ -n "$adir" ] && mkdir -p "$adir" && printf '{"request_id":"stub"}' > "$adir/run.json"
printf '{"ok":true,"status":"pass","result":{"verdict":{"steps":[{"step":"launch","duration_ms":1.5,"frame_seq":1}]},"app":{"sha256":"deadbeef"}},"metrics":{"wall_ms":1.5}}'
exit 0
"""

STUB_SYSTEMD_RUN = """#!/usr/bin/env bash
# Drop systemd-run's own flags and run the command directly (no user manager
# in the test environment).
while [ $# -gt 0 ]; do
    case "$1" in
        --unit) shift 2 ;;
        --property=*) shift ;;
        --user|--scope|--quiet|--collect) shift ;;
        *) break ;;
    esac
done
exec "$@"
"""


def write_exec(path, text):
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


# Run the embedded matrix driver with stub binaries and collect its evidence files.
def run_driver(driver_py, work, bin_dir, acos, acos_art, scenarios, name, extra_env=None):
    out = os.path.join(work, "%s.json" % name)
    artifacts = os.path.join(work, "artifacts-%s" % name)
    argv = [
        sys.executable, driver_py, REPO, out, "release", acos, acos_art, "auto",
        "1", "100", "0", "120", artifacts, "", "0",
    ] + list(scenarios)
    env = dict(os.environ)
    env["PATH"] = bin_dir + os.pathsep + env.get("PATH", "")
    if extra_env:
        env.update(extra_env)
    proc = subprocess.run(argv, capture_output=True, text=True, timeout=180, env=env)
    matrix = None
    if os.path.exists(out):
        with open(out) as f:
            matrix = json.load(f)
    invalid = None
    invalid_path = out + ".invalid.json"
    if os.path.exists(invalid_path):
        with open(invalid_path) as f:
            invalid = json.load(f)
    tsv_path = os.path.splitext(out)[0] + ".tsv"
    return proc, matrix, invalid, tsv_path


STUB_ENV_ACOS = """#!/usr/bin/env bash
set -uo pipefail
if [ "${1:-}" = "verify" ] && [ "${2:-}" = "--help" ]; then
    echo "Usage: acos verify <scenario> [--json] [--artifacts DIR]"
    exit 0
fi
if [ "${1:-}" = "doctor" ] && [ "${2:-}" = "--json" ]; then
    printf '{"checks":[{"name":"pasta","status":"%s","detail":"stub pasta"}]}' "${STUB_PASTA_STATUS:-warn}"
    exit 0
fi
adir=""
while [ $# -gt 0 ]; do
    case "$1" in
        --artifacts) adir="$2"; shift 2 ;;
        --engine|--apk) shift 2 ;;
        -*) shift ;;
        *) shift ;;
    esac
done
[ -n "$adir" ] && mkdir -p "$adir" && printf '{"request_id":"stub"}' > "$adir/run.json"
status="${STUB_STATUS:-pass}"
code="${STUB_CODE:-ASSERTION_FAILED}"
reason="${STUB_REASON:-}"
if [ "$status" = "pass" ]; then
    printf '{"ok":true,"status":"pass","result":{"verdict":{"steps":[{"step":"launch","duration_ms":1.5,"frame_seq":1}]},"app":{"sha256":"deadbeef"}},"metrics":{"wall_ms":1.5}}'
    exit 0
fi
printf '{"ok":false,"status":"%s","error":{"code":"%s","message":"stub failure","details":{"reason":"%s"}},"result":{"verdict":{"verdict":"%s","steps":[],"failure":{"code":"%s","step_index":0,"error":{"code":"%s","message":"stub failure","details":{"reason":"%s"}}}},"app":{"sha256":"deadbeef"}},"metrics":{"wall_ms":1.5}}' \
    "$status" "$code" "$reason" "$status" "$code" "$code" "$reason"
exit 1
"""


# Exercise artifact ownership and the release decision for each kind of outcome.
def main():
    if not os.path.exists(SCRIPT):
        print("SKIP test-run-matrix-ownership: %s missing" % SCRIPT)
        return 0
    with open(SCRIPT) as f:
        driver = extract_driver(f.read())

    work = tempfile.mkdtemp(prefix="run-matrix-ownership-", dir=os.path.join(REPO, ".cache"))
    try:
        acos = os.path.join(work, "acos")
        acos_env = os.path.join(work, "acos-env")
        acos_art = os.path.join(work, "acos-art")
        write_exec(acos, STUB_ACOS)
        write_exec(acos_env, STUB_ENV_ACOS)
        write_exec(acos_art, "#!/usr/bin/env bash\nexit 0\n")
        bin_dir = os.path.join(work, "bin")
        os.makedirs(bin_dir)
        write_exec(os.path.join(bin_dir, "systemd-run"), STUB_SYSTEMD_RUN)

        scenario = os.path.join(work, "row.yaml")
        app = os.path.join(work, "app.apk")
        with open(app, "wb") as f:
            f.write(b"apk")
        app_rel = os.path.relpath(app, REPO)
        with open(scenario, "w") as f:
            f.write("version: 1\nname: ownership-row\napp: %s\nexpectation: pass\n" % app_rel)

        driver_py = os.path.join(work, "driver.py")
        with open(driver_py, "w") as f:
            f.write(driver)

        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos, acos_art, [scenario, scenario], "ownership"
        )
        check("driver exited 0", proc.returncode == 0,
              "rc=%s stderr=%s" % (proc.returncode, proc.stderr[-800:]))
        check("matrix written and valid", matrix is not None,
              "stdout=%s stderr=%s" % (proc.stdout[-800:], proc.stderr[-800:]))
        if matrix:
            rows = matrix.get("runs") or []
            check("two rows", len(rows) == 2, repr(len(rows)))
            for i, row in enumerate(rows):
                err = row.get("error") or {}
                check(
                    "row %d is a real verdict, not a harness error" % i,
                    row.get("verdict") == "pass" and err.get("class") != "harness",
                    "verdict=%s error=%s" % (row.get("verdict"), err),
                )
                check(
                    "row %d keeps the harness logs beside the run's evidence" % i,
                    os.path.exists(os.path.join(row["artifacts"].replace("./", ""),
                                                "stdout.json"))
                    or os.path.exists(os.path.join(REPO, row["artifacts"], "stdout.json")),
                    row.get("artifacts"),
                )
            summary = matrix.get("summary") or {}
            check("no harness/timeout rows", summary.get("harness_or_timeout") == 0,
                  repr(summary))

        proc, matrix, _, tsv_path = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [scenario], "pos-fail",
            {"STUB_STATUS": "fail", "STUB_CODE": "ASSERTION_FAILED"},
        )
        check("positive failure exits non-zero", proc.returncode != 0, repr(proc.returncode))
        check("positive failure preserves json and tsv", matrix is not None and os.path.exists(tsv_path))
        check("positive failure preserves summary output",
              "run-matrix: summary " in proc.stdout and "positive_failed=1" in proc.stderr,
              proc.stderr[-400:])

        neg_pinned = os.path.join(work, "neg-pinned.yaml")
        with open(neg_pinned, "w") as f:
            f.write(
                "version: 1\nname: neg-pinned\napp: %s\nexpectation: fail\nexpect_error: {code: INPUT_NOT_HANDLED, reason: expect_handled}\n"
                % app_rel
            )
        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [neg_pinned], "neg-pin-mismatch",
            {"STUB_STATUS": "fail", "STUB_CODE": "ASSERTION_FAILED"},
        )
        check("negative pin mismatch exits non-zero", proc.returncode != 0, repr(proc.returncode))
        check("negative pin mismatch preserves diagnostics",
              matrix is not None and matrix["summary"]["gates"]["negative_all_correct"] is False)

        neg_unpinned = os.path.join(work, "neg-unpinned.yaml")
        with open(neg_unpinned, "w") as f:
            f.write("version: 1\nname: neg-unpinned\napp: %s\nexpectation: fail\n" % app_rel)
        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [neg_unpinned], "neg-harness",
            {"STUB_STATUS": "error", "STUB_CODE": "INTERNAL"},
        )
        check("negative harness failure exits non-zero", proc.returncode != 0, repr(proc.returncode))
        check("negative harness failure sets negative_all_correct false",
              matrix is not None and matrix["summary"]["gates"]["negative_all_correct"] is False)
        check("negative harness failure increments harness_or_timeout",
              matrix is not None and matrix["summary"]["harness_or_timeout"] == 1)

        neg_invalid_arg = os.path.join(work, "neg-invalid-arg.yaml")
        with open(neg_invalid_arg, "w") as f:
            f.write(
                "version: 1\nname: neg-invalid-arg\napp: %s\nexpectation: non_pass\nexpect_error: {code: INVALID_ARGUMENT}\n"
                % app_rel
            )
        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [neg_invalid_arg], "neg-expected-invalid-arg",
            {"STUB_STATUS": "error", "STUB_CODE": "INVALID_ARGUMENT"},
        )
        check("expected negative INVALID_ARGUMENT exits 0", proc.returncode == 0,
              "rc=%s stderr=%s" % (proc.returncode, proc.stderr[-400:]))
        check("expected negative INVALID_ARGUMENT does not increment harness_or_timeout",
              matrix is not None and matrix["summary"]["harness_or_timeout"] == 0
              and matrix["summary"]["gates"]["harness_timeout_within_2pct"] is True
              and matrix["summary"]["gates"]["negative_all_correct"] is True)

        opt_scenario = os.path.join(work, "opt.yaml")
        with open(opt_scenario, "w") as f:
            f.write("version: 1\nname: opt-pasta\napp: %s\nexpectation: pass\nneeds_env: [pasta]\n" % app_rel)
        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [scenario, opt_scenario], "opt-default",
            {"STUB_STATUS": "pass", "STUB_PASTA_STATUS": "warn", "ACOS_MATRIX_STRICT": "0"},
        )
        check("optional needs_env skip passes in default mode", proc.returncode == 0,
              "rc=%s stderr=%s" % (proc.returncode, proc.stderr[-400:]))
        check("optional needs_env recorded in skipped_needs_env",
              matrix is not None and len(matrix["summary"]["skipped_needs_env"]) == 1
              and len(matrix["summary"]["skipped_required"]) == 0)

        proc, matrix, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [scenario, opt_scenario], "opt-strict",
            {"STUB_STATUS": "pass", "STUB_PASTA_STATUS": "warn", "ACOS_MATRIX_STRICT": "1"},
        )
        check("optional needs_env skip fails in strict mode", proc.returncode != 0, repr(proc.returncode))
        check("strict mode records skipped_required and preserves diagnostics",
              matrix is not None and len(matrix["summary"]["skipped_required"]) == 1
              and matrix["summary"]["gates"]["no_skipped_required"] is False)

        proc, _, invalid, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [opt_scenario], "all-skipped",
            {"STUB_STATUS": "pass", "STUB_PASTA_STATUS": "warn", "ACOS_MATRIX_STRICT": "0"},
        )
        check("all scenarios skipped fails non-zero", proc.returncode != 0, repr(proc.returncode))
        check("all scenarios skipped writes invalid json", invalid is not None)

        proc, _, _, _ = run_driver(
            driver_py, work, bin_dir, acos_env, acos_art, [], "empty-driver",
        )
        check("empty driver selection fails non-zero", proc.returncode != 0, repr(proc.returncode))

        empty_cli = subprocess.run(
            ["bash", SCRIPT, "--scenarios", "", "--list"],
            cwd=REPO, capture_output=True, text=True, timeout=30,
        )
        check("empty --scenarios CLI selection fails non-zero", empty_cli.returncode != 0,
              empty_cli.stderr[-200:])

        strict_debug = subprocess.run(
            ["bash", SCRIPT, "--strict", "--profile", "debug", "--allow-debug",
             "--no-build", "--scenario", scenario],
            cwd=REPO, capture_output=True, text=True, timeout=30,
        )
        check("--strict rejects non-release profile", strict_debug.returncode == 5,
              strict_debug.stderr[-200:])
    finally:
        shutil.rmtree(work, ignore_errors=True)

    print("\n%d passed, %d failed" % (PASSES, FAILURES))
    return 0 if FAILURES == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
