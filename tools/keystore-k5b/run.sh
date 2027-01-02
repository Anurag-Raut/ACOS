#!/usr/bin/env bash
# K5b keystore suite: fidelity + cross-session adversarial + explicit real/off.
#
# Vehicles, and why:
#   * Every phase launches the probe APK through `raydo-art launch --until
#     activity-resumed` (LaunchMain, the same app path the corpus uses).
#     `security.keystore:real` attaches the software AndroidKeyStore provider
#     before app code; `security.keystore:off` suppresses any inherited
#     RAYDO_ART_KEYSTORE and installs only the diagnostic-off provider; omitting
#     the module installs the lightweight first-use hook and reconciles
#     inherited legacy RAYDO_ART_KEYSTORE values into the effective spec.
#   * `fidelity` uses mode `fidelity` (checks then a 15 s hold) so the host can
#     measure the on-disk keystore file mode and copy it while the guest is
#     alive. The Host verifies exact vault 0700 and key 0600 modes separately;
#     the guest probe only checks that no backing files are readable in guest
#     app-data. Rename, directory-sync and crash-mid-write rollback are
#     verified by the Rust `keystore_owner` fault tests, not by guest probe
#     rows. `explicit_real` runs the same checks under a clean environment
#     with the module explicitly real.
#   * `xsession` runs session A (`create`, holds ~30 s) and session B (`probe`)
#     concurrently under one lock acquisition, with separate run roots and
#     separate `/data/app-data` binds. A's app-data is copied out while A is
#     alive; B probes A's alias and files by path.
#   * `default_off` runs the probe APK through `raydo launch --engine art` with
#     explicit `--service security.keystore:off` and no inherited
#     RAYDO_ART_KEYSTORE: the real app session keeps the honest
#     `AndroidKeyStore not found` failure.
#   * `explicit_off` runs the app path with `security.keystore:off` and an
#     inherited RAYDO_ART_KEYSTORE=on to prove explicit off wins.
#   * `inherited_on` runs the app path with the module omitted and an inherited
#     RAYDO_ART_KEYSTORE=on to measure the implicit opt-in hazard.
#
# Every phase runs on real ART under `tools/art-runtime/run-exclusive.sh` and
# `tools/guard/guarded.sh`. Output: <out>/{fidelity,xsession,default-off,
# explicit-real,explicit-off,inherited-on}/. Exit 0 only when every expected
# check passed and nothing leaked.
set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WT="${RAYDO_K5B_WT:-$(cd "$SCRIPT_DIR/../.." && pwd)}"
OUT="${1:-$WT/.cache/k5b/keystore-suite}"
PHASE="${2:-all}"
Raydo="${Raydo:-$WT/.cache/target/release/raydo}"
RAYDO_ART="${RAYDO_ART:-$WT/.cache/target/release/raydo-art}"
APK="$WT/fixtures/build/apps/keystore-probe.apk"
PKG=dev.acos.fixtures.keystoreprobe
MAIN_ROOT="$(bash "$WT/tools/dev/main-root.sh")"
if [ -z "${RAYDO_FONT_DIR:-}" ]; then
    if [ -d "$WT/.cache/boot/android-34/fonts" ]; then
        export RAYDO_FONT_DIR="$WT/.cache/boot/android-34/fonts"
    elif [ -d "$MAIN_ROOT/.cache/boot/android-34/fonts" ]; then
        export RAYDO_FONT_DIR="$MAIN_ROOT"/.cache/boot/android-34/fonts
    fi
fi
unset RAYDO_BOOT_DIR
cd "$WT" || exit 9
mkdir -p "$OUT"
PROGRESS="$OUT/progress.log"
SUMMARY="$OUT/summary.tsv"

# Inner phase: use a private per-phase data root unless the caller pinned one.
# `raydo-art launch` removes each run root on exit, so a fresh root also keeps
# the host-side polling for the live keystore file unambiguous.
if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then
    if [ -z "${RAYDO_ART_DATA:-}" ]; then
        export RAYDO_ART_DATA="$OUT/art-data-$PHASE"
        rm -rf "$RAYDO_ART_DATA"
    fi
    mkdir -p "$RAYDO_ART_DATA"
fi

summarise() {
    python3 "$WT/tools/keystore-k5b/summarise.py" "$1" "$2"
}

# Validate one `raydo-art launch` result and extract the probe's JSON records
# from `.logs[].message` (the guest log buffer; stdout is only a tail).
extract_launch() {
    local json="$1" out="$2" label="$3" mode="$4"
    python3 - "$json" "$out" "$label" "$mode" <<'PY'
import json
import sys

path, out, label, mode = sys.argv[1:5]
try:
    with open(path) as handle:
        result = json.load(handle)
except Exception as exc:  # noqa: BLE001 - report, do not skip
    print(f"[k5b] {label}: cannot parse launch JSON {path}: {exc}")
    sys.exit(1)
if not (result.get("outcome") == "ok"
        and result.get("application_created") is True
        and result.get("activity_launched") is True
        and result.get("guest_exit") == 0
        and result.get("guest_signal") is None):
    print(f"[k5b] {label}: invalid launch outcome: outcome={result.get('outcome')} "
          f"code={result.get('code')} application_created={result.get('application_created')} "
          f"activity_launched={result.get('activity_launched')} "
          f"guest_exit={result.get('guest_exit')} guest_signal={result.get('guest_signal')}")
    sys.exit(1)
messages = [entry.get("message", "") for entry in (result.get("logs") or [])]
start = f"KEYPROBE start mode={mode}"
if start not in messages:
    print(f"[k5b] {label}: missing {start!r} in launch logs")
    sys.exit(1)
records = []
for message in messages:
    if not message.startswith("KEYPROBE "):
        continue
    payload = message[len("KEYPROBE "):]
    if not payload.startswith("{"):
        continue
    try:
        json.loads(payload)
    except Exception as exc:  # noqa: BLE001 - a truncated record must fail
        print(f"[k5b] {label}: unparseable KEYPROBE record: "
              f"{payload[:120]!r} ({exc})")
        sys.exit(1)
    records.append(payload)
if not records:
    print(f"[k5b] {label}: no KEYPROBE JSON records in launch logs")
    sys.exit(1)
with open(out, "w") as handle:
    for record in records:
        handle.write(record + "\n")
print(f"[k5b] {label}: {len(records)} record(s) from launch logs")
PY
}

# Require the exact live check set for each mode. A dropped, renamed, duplicate
# or extra check is a failure, not a skip.
verify_names() {
    local kind="$1" jsonl="$2" label="$3" mode="$4"
    python3 - "$kind" "$jsonl" "$label" "$mode" <<'PY'
import json
import sys

kind, path, label, expected_mode = sys.argv[1:5]
FIDELITY = [
    "fidelity.provider",
    "fidelity.store_empty_at_start",
    "fidelity.get_entry.secret",
    "fidelity.keyinfo.size",
    "fidelity.keyinfo.purposes",
    "fidelity.keyinfo.software",
    "fidelity.keyinfo.origin",
    "fidelity.keyinfo.alias",
    "fidelity.keyinfo.digests_modes",
    "fidelity.creation_date",
    "fidelity.cipher.roundtrip",
    "fidelity.cipher.gcm_alg_params",
    "fidelity.purposes.impossible_rejected",
    "fidelity.purpose.encrypt_only_allows_encrypt",
    "fidelity.purpose.encrypt_only_refuses_decrypt",
    "fidelity.refusal.no_foreign_provider",
    "fidelity.refusal.control_foreign_provider_visible",
    "fidelity.refusal.stable",
    "fidelity.opaque.secret",
    "fidelity.randomized_iv_refused",
    "fidelity.randomized_iv_no_foreign_provider",
    "fidelity.purpose.rsa_sign_only_allows_sign",
    "fidelity.verify.store_public_key",
    "fidelity.opaque.private",
    "fidelity.opaque.public_x509",
    "fidelity.purpose.rsa_sign_only_refuses_encrypt",
    "fidelity.refusal.rsa_no_foreign_provider",
    "fidelity.purpose.sign_allowed",
    "fidelity.validity.not_yet_valid",
    "fidelity.validity.expired",
    "fidelity.import.protection_parameter",
    "fidelity.import.secret",
    "fidelity.chain.verifies",
    "fidelity.keyinfo.rsa",
    "fidelity.chain.ec",
    "fidelity.attestation.refused",
    "fidelity.userauth.refused",
    "fidelity.strongbox.refused",
    "fidelity.storage.app_readable_backing",
    "fidelity.limits.provider_boundary",
    "fidelity.persist.mode_0600",
    "fidelity.persist.no_group_world",
    "fidelity.certificate_entry",
    "fidelity.absent_alias",
    "fidelity.unsupported_algorithm",
    "fidelity.k1.software_level_metadata",
    "fidelity.k1.import.secret_protection",
    "fidelity.k1.import.hmac_protection",
    "fidelity.k1.randomized_off_caller_iv",
    "fidelity.k1.cipher.mode_refused",
    "fidelity.k1.cipher.padding_refused",
    "fidelity.k1.import.private_chain",
    "fidelity.k1.import.private_keyinfo",
    "fidelity.k1.cipher.rsa_oaep_import",
    "fidelity.k1.cipher.oaep_mgf_algorithm_refused",
    "fidelity.k1.cipher.digest_refused",
    "fidelity.k1.cipher.algorithm_refused",
    "fidelity.k1.signature.ec_valid",
    "fidelity.k1.signature.digest_refused",
    "fidelity.k1.signature.padding_refused",
    "fidelity.k1.hmac.algorithm_refused",
    "fidelity.k1.hmac.params_refused",
    "fidelity.k1.unsupported.aes_size",
    "fidelity.k1.unsupported.rsa_size",
    "fidelity.k1.unsupported.ec_curve",
    "fidelity.k1.unsupported.hmac_digest",
    "fidelity.k1.unsupported.aes_ecb_randomized",
    "fidelity.k1.unsupported.rsa_nopadding_randomized",
    "fidelity.k1.generator.requires_spec",
    "fidelity.k1.generator.not_initialized",
    "fidelity.k1.attestation.variants_refused",
    "fidelity.k1.biometric.refused",
    "fidelity.k1.user_bound.refused",
    "fidelity.k1.import_refusal.strongbox",
    "fidelity.k1.import_refusal.user_auth_biometric",
    "fidelity.k1.import_refusal.user_bound",
    "fidelity.k1.import_refusal.max_usage",
    "fidelity.k1.opaque.entries",
    "fidelity.k1.factory.export_refused",
    "fidelity.k1.factory.unsupported_specs",
    "fidelity.k1.factory.public_specs",
    "fidelity.k1.validity.split_ends",
    "fidelity.k1.validity.consumption_end",
    "fidelity.k1.alias_replacement.old_private_invalidated",
    "fidelity.k1.alias_replacement.public_usable",
    "fidelity.k1.alias_replacement.chain_replaced",
    "fidelity.k2.load.failed_read_retry",
    "fidelity.k2.load.malformed_rejected_retry",
    "fidelity.k2.permissions.unsafe_load_rejected",
    "fidelity.k2.compat.legacy_entries_load",
    "fidelity.k2.write.denied_rollback",
    "fidelity.k2.write.unsafe_target_rejected",
    "fidelity.k2.unsupported_import_preserves_old",
    "fidelity.k2.reopened_view_reads_owner_entry",
    "fidelity.k2.nofollow.symlink_rejected",
    "fidelity.k2.alias.failed_replacement_keeps_old_handle",
    "fidelity.k2.alias.replacement_invalidates_stale_handle",
    "fidelity.k2.alias.failed_delete_keeps_handle",
    "fidelity.k2.alias.delete_invalidates_stale_handle",
    "fidelity.k2.alias.edge_cases_roundtrip",
    "fidelity.k2.no_guest_backing_files",
]
XSESSION_A = ["create.key", "create.private_file", "create.paths"]
XSESSION_B_FIXED = [
    "control.own_alias_readable",
    "control.own_file_readable",
    "xsession.alias_absent",
    "xsession.host_root_absent",
]
DEFAULT_OFF = ["default_off.not_found", "default_off.provider_absent"]

checks = []
summary = None
with open(path) as handle:
    for line in handle:
        line = line.strip()
        if not line:
            continue
        entry = json.loads(line)
        if entry.get("activity"):
            summary = entry
        else:
            checks.append(entry)
names = [entry.get("check") for entry in checks]
problems = []
if len(names) != len(set(names)):
    duplicates = sorted({n for n in names if names.count(n) > 1})
    problems.append(f"duplicate checks: {duplicates}")
if kind == "fidelity":
    missing = sorted(set(FIDELITY) - set(names))
    extra = sorted(set(names) - set(FIDELITY))
    if missing:
        problems.append(f"missing checks: {missing}")
    if extra:
        problems.append(f"unexpected checks: {extra}")
    if len(names) != len(FIDELITY):
        problems.append(f"expected {len(FIDELITY)} checks, got {len(names)}")
elif kind == "xsession-a":
    if set(names) != set(XSESSION_A) or len(names) != len(XSESSION_A):
        problems.append(f"expected {XSESSION_A}, got {names}")
elif kind == "xsession-b":
    paths = [n for n in names if n and n.startswith("xsession.path_absent[")]
    fixed = [n for n in names if n not in paths]
    missing = sorted(set(XSESSION_B_FIXED) - set(fixed))
    extra = sorted(set(fixed) - set(XSESSION_B_FIXED))
    if missing:
        problems.append(f"missing checks: {missing}")
    if extra:
        problems.append(f"unexpected checks: {extra}")
    if len(paths) != 5:
        problems.append(f"expected 5 xsession.path_absent checks, got {len(paths)}")
    if len(names) != 9:
        problems.append(f"expected 9 cross-session checks, got {len(names)}")
elif kind == "default-off":
    if set(names) != set(DEFAULT_OFF) or len(names) != len(DEFAULT_OFF):
        problems.append(f"expected {DEFAULT_OFF}, got {names}")
else:
    problems.append(f"unknown kind {kind}")
if summary is None:
    problems.append("no summary record")
else:
    if summary.get("mode") != expected_mode:
        problems.append(f"summary mode {summary.get('mode')!r} != {expected_mode!r}")
    if summary.get("fail") != 0 or summary.get("pass") != len(names):
        problems.append(f"summary disagrees with {len(names)} checks: {summary}")
bad = [entry.get("check") for entry in checks if not entry.get("ok")]
if bad:
    problems.append(f"failed checks: {bad}")
if problems:
    print(f"[k5b] {label}: {'; '.join(problems)}")
    sys.exit(1)
print(f"[k5b] {label}: expected {len(names)} named checks present")
PY
}

phase_fidelity() {
    local dir="$OUT/fidelity"; rm -rf "$dir"; mkdir -p "$dir"
    # The launch holds for 15 s after the checks, so the host can measure the
    # on-disk keystore file while the guest is alive.
    ( env -u RAYDO_ART_KEYSTORE -u RAYDO_ART_KEYPROBE_TARGETS \
        RAYDOLAUNCH_RESUME_MS=60000 \
        RAYDO_ART_KEYPROBE_MODE=fidelity \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            --service security.keystore:real \
            > "$dir/launch.json" 2> "$dir/launch.err" ) &
    local g_pid=$!
    # K2C: the owner keeps key material in the Session-private host vault
    # (sibling of the run root) and never writes app-readable backing into the
    # guest's /data/app-data.
    local vault="" keyfile=""
    for _ in $(seq 1 600); do
        vault=$(find "$RAYDO_ART_DATA/runs" -maxdepth 1 -type d -name '*.keystore-vault' 2>/dev/null | head -1)
        [ -n "$vault" ] && keyfile=$(find "$vault" -maxdepth 1 -type f -name '*.key' 2>/dev/null | head -1)
        [ -n "$keyfile" ] && break
        kill -0 "$g_pid" 2>/dev/null || break
        sleep 0.1
    done
    local mode="" dir_mode="" leaky="" guest_backing=""
    if [ -n "$vault" ]; then
        dir_mode=$(stat -c '%a' "$vault")
        [ -n "$keyfile" ] && mode=$(stat -c '%a' "$keyfile")
        leaky=$(find "$vault" -perm /077 2>/dev/null | head -1)
        mkdir -p "$dir/keystore" && find "$vault" -maxdepth 1 -printf '%y %m %f\n' \
            | sort > "$dir/keystore/vault-entries.txt"
    fi
    guest_backing=$(find "$RAYDO_ART_DATA/runs" \( -type d -o -type l \) \
        \( -path '*/app-data/raydo-keystore' -o -path '*/app-data/*/raydo-keystore' \) \
        2>/dev/null | head -1)
    wait "$g_pid"
    local rc=$?
    echo "fidelity launch rc=$rc (vault=$vault dir_mode=$dir_mode key=$keyfile mode=$mode)" >> "$PROGRESS"
    local rcf=0
    [ $rc -eq 0 ] || { echo "[k5b] FAIL fidelity: launch rc=$rc"; tail -5 "$dir/launch.err"; rcf=1; }
    if [ -n "$vault" ] && [ -e "$vault" ]; then
        echo "[k5b] FAIL fidelity: host vault survived launch cleanup: $vault"; rcf=1
    elif [ -n "$vault" ]; then
        echo -e "keystore-vault-cleaned\tyes\t$(basename "$vault")" >> "$SUMMARY"
    fi
    if [ -n "$vault" ] && [ -n "$keyfile" ]; then
        echo -e "keystore-vault-mode\t$dir_mode\thost-vault/$(basename "$vault")" >> "$SUMMARY"
        echo -e "keystore-file-mode\t$mode\thost-vault/$(basename "$vault")/$(basename "$keyfile")" >> "$SUMMARY"
        echo -e "keystore-guest-backing\tabsent\tapp-data" >> "$SUMMARY"
        [ "$dir_mode" = "700" ] || { echo "[k5b] FAIL keystore vault mode $dir_mode (expected 700)"; rcf=1; }
        [ "$mode" = "600" ] || { echo "[k5b] FAIL keystore file mode $mode (expected 600)"; rcf=1; }
        [ -n "$leaky" ] && { echo "[k5b] FAIL keystore vault entry group/world accessible: $leaky"; rcf=1; }
        [ -n "$guest_backing" ] && { echo "[k5b] FAIL guest app-data has keystore backing: $guest_backing"; rcf=1; }
        # Host-verified vault mode check (the guest probe cannot read these).
        if [ "$dir_mode" = "700" ] && [ "$mode" = "600" ] && [ -z "$leaky" ] && [ -z "$guest_backing" ]; then
            echo -e "keystore-host-vault-modes\tpass\tdir=$dir_mode file=$mode host-verified" >> "$SUMMARY"
        else
            echo -e "keystore-host-vault-modes\tfail\tdir=$dir_mode file=$mode host-verified" >> "$SUMMARY"
        fi
    else
        echo "[k5b] FAIL fidelity: the owner wrote no host vault key record"; rcf=1
    fi
    extract_launch "$dir/launch.json" "$dir/fidelity.jsonl" fidelity fidelity || rcf=1
    [ -f "$dir/fidelity.jsonl" ] && summarise "$dir/fidelity.jsonl" fidelity || rcf=1
    [ -f "$dir/fidelity.jsonl" ] && verify_names fidelity "$dir/fidelity.jsonl" fidelity fidelity || rcf=1
    return $rcf
}

phase_xsession() {
    local dir="$OUT/xsession"; rm -rf "$dir"; mkdir -p "$dir/a" "$dir/b"
    # Session A: own run root, mints key k_a + a private file and prints its
    # paths. `create` holds for ~30 s after writing, so A is alive while the
    # driver snapshots its app-data and while session B runs.
    ( env -u RAYDO_ART_KEYSTORE -u RAYDO_ART_KEYPROBE_TARGETS \
        RAYDOLAUNCH_RESUME_MS=120000 \
        RAYDO_ART_KEYPROBE_MODE=create \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            --service security.keystore:real \
            > "$dir/a/launch.json" 2> "$dir/a/launch.err" ) &
    local a_pid=$!
    local priv="" vault="" keyfile=""
    for _ in $(seq 1 240); do
        priv=$(find "$RAYDO_ART_DATA/runs" -type f -name 'private-a.txt' 2>/dev/null | head -1)
        vault=$(find "$RAYDO_ART_DATA/runs" -maxdepth 1 -type d -name '*.keystore-vault' 2>/dev/null | head -1)
        [ -n "$vault" ] && keyfile=$(find "$vault" -maxdepth 1 -type f -name '*.key' 2>/dev/null | head -1)
        [ -n "$priv" ] && [ -n "$keyfile" ] && break
        kill -0 "$a_pid" 2>/dev/null || break
        sleep 0.25
    done
    if [ -z "$priv" ]; then
        echo "[k5b] FAIL xsession: session A never wrote private-a.txt"
        kill "$a_pid" 2>/dev/null; wait "$a_pid" 2>/dev/null
        return 1
    fi
    if [ -z "$vault" ] || [ -z "$keyfile" ]; then
        echo "[k5b] FAIL xsession: session A never created a host vault key record"
        kill "$a_pid" 2>/dev/null; wait "$a_pid" 2>/dev/null
        return 1
    fi
    # A's app-data root (RUNS/<id>/app-data/<pkg>) and its owner-vault record.
    local appdata bin_priv
    appdata=$(dirname "$(dirname "$(dirname "$priv")")")
    bin_priv="/data/app-data/$PKG/files/$(basename "$(dirname "$priv")")/private-a.txt"
    # Copy A's app-data OUT of the live run root while A is still running:
    # `raydo-art launch` removes its run root at teardown.
    mkdir -p "$dir/a/appdata"
    cp -a "$appdata/." "$dir/a/appdata/" 2> "$dir/a/copy.err"
    local copy_rc=$?
    printf '%s\n%s\n%s\n' "$priv" "$keyfile" "$bin_priv" > "$dir/a/paths"
    local mode="" dir_mode="" leaky=""
    dir_mode=$(stat -c '%a' "$vault")
    mode=$(stat -c '%a' "$keyfile")
    leaky=$(find "$vault" -perm /077 2>/dev/null | head -1)
    mkdir -p "$dir/a/keystore" && find "$vault" -maxdepth 1 -printf '%y %m %f\n' \
        | sort > "$dir/a/keystore/vault-entries.txt"
    echo -e "xsession-a-live-copy\t$copy_rc\t$dir/a/appdata" >> "$SUMMARY"
    echo -e "xsession-a-keystore-mode\t$mode\t$keyfile" >> "$SUMMARY"
    echo "[k5b] session A alive=$a_pid material=$priv vault=$vault keys=$keyfile copy_rc=$copy_rc mode=$mode dir_mode=$dir_mode" \
        | tee -a "$PROGRESS"

    local rcx=0
    [ $copy_rc -eq 0 ] || { echo "[k5b] FAIL xsession: cannot copy A's app-data out"; rcx=1; }
    [ ! -e "$dir/a/appdata/raydo-keystore" ] \
        && [ ! -e "$dir/a/appdata/raydo-keystore/entries.properties" ] \
        || { echo "[k5b] FAIL xsession: A's copied app-data has guest keystore backing"; rcx=1; }
    [ -z "$(find "$dir/a/appdata" \( -name 'entries.properties' -o -name '*.key' \) 2>/dev/null | head -1)" ] \
        || { echo "[k5b] FAIL xsession: A's copied app-data contains keystore material"; rcx=1; }
    [ "$dir_mode" = "700" ] || { echo "[k5b] FAIL xsession: host vault dir mode '$dir_mode' (expected 700)"; rcx=1; }
    [ "$mode" = "600" ] || { echo "[k5b] FAIL xsession: host key record mode '$mode' (expected 600)"; rcx=1; }
    [ -z "$leaky" ] || { echo "[k5b] FAIL xsession: host vault entry group/world accessible: $leaky"; rcx=1; }

    # Session B: a second concurrent guest with its own run root and its own
    # `/data/app-data` bind. Targets: A's host path, A's stored key file, and
    # the in-sandbox path a peer app would name (plus the probe's own two
    # in-sandbox defaults, deduplicated to four paths).
    env -u RAYDO_ART_KEYSTORE \
        RAYDO_ART_KEYPROBE_TARGETS="$priv,$keyfile,$vault,$bin_priv" \
        RAYDO_ART_KEYPROBE_MODE=probe \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            --service security.keystore:real \
            > "$dir/b/launch.json" 2> "$dir/b/launch.err"
    local rc=$?
    echo "xsession B rc=$rc" >> "$PROGRESS"
    [ $rc -eq 0 ] || { echo "[k5b] FAIL xsession: B launch rc=$rc"; tail -5 "$dir/b/launch.err"; rcx=1; }
    # B's own report is only meaningful while A is still alive: "absent" must
    # mean isolated, not deleted.
    if kill -0 "$a_pid" 2>/dev/null; then
        echo -e "xsession-a-alive-during-b\tyes\tpid=$a_pid" >> "$SUMMARY"
    else
        echo -e "xsession-a-alive-during-b\tno\tpid=$a_pid" >> "$SUMMARY"
        echo "[k5b] FAIL xsession: A had already exited while B probed"; rcx=1
    fi
    wait "$a_pid"; local a_rc=$?
    echo "xsession A rc=$a_rc" >> "$PROGRESS"
    [ $a_rc -eq 0 ] || { echo "[k5b] FAIL xsession: A launch rc=$a_rc"; tail -5 "$dir/a/launch.err"; rcx=1; }
    if [ -e "$vault" ]; then
        echo "[k5b] FAIL xsession: session A host vault survived cleanup: $vault"; rcx=1
    else
        echo -e "xsession-a-vault-cleaned\tyes\t$(basename "$vault")" >> "$SUMMARY"
    fi
    extract_launch "$dir/a/launch.json" "$dir/xsession-a.jsonl" xsession-a create || rcx=1
    [ -f "$dir/xsession-a.jsonl" ] && summarise "$dir/xsession-a.jsonl" xsession-a || rcx=1
    [ -f "$dir/xsession-a.jsonl" ] && verify_names xsession-a "$dir/xsession-a.jsonl" xsession-a create || rcx=1
    extract_launch "$dir/b/launch.json" "$dir/probe.jsonl" xsession probe || rcx=1
    [ -f "$dir/probe.jsonl" ] && summarise "$dir/probe.jsonl" xsession || rcx=1
    [ -f "$dir/probe.jsonl" ] && verify_names xsession-b "$dir/probe.jsonl" xsession probe || rcx=1
    return $rcx
}

# Item 3: with no keystore requested, a real app session keeps the honest
# failure. `raydo launch` does not surface guest stdout, so the app's own checks
# are read from the session log buffer (`raydo logs --tag KEYPROBE`).
phase_default_off() {
    local dir="$OUT/default-off"; rm -rf "$dir"; mkdir -p "$dir/runtime"
    export RAYDO_RUNTIME_DIR="$dir/runtime" RAYDO_SESSION_IDLE_SECS=90
    # Keep the auto-started daemon on its own short private socket instead of
    # inheriting the caller's shared slice socket.
    export RAYDO_SESSION_SOCKET="/run/user/$(id -u)/raydo/k5b-$(basename "$OUT")-$$.sock"
    "$Raydo" session destroy > /dev/null 2>&1
    env -u RAYDO_ART_KEYSTORE -u RAYDO_ART_KEYPROBE_MODE -u RAYDO_ART_KEYPROBE_TARGETS \
        "$Raydo" launch "$APK" --engine art --keep --json \
            --service security.keystore:off \
        > "$dir/launch.json" 2> "$dir/launch.err"
    local rc=$?
    echo "default-off launch rc=$rc" >> "$PROGRESS"
    local rco=0
    "$Raydo" logs --session s_cli --tag KEYPROBE --min-priority V --json > "$dir/logs.json" 2> "$dir/logs.err" \
        || rco=1
    "$Raydo" session destroy > /dev/null 2>&1
    python3 "$WT/tools/keystore-k5b/extract.py" "$dir/logs.json" "$dir/default_off.jsonl" default-off \
        || rco=1
    [ $rc -eq 0 ] || { echo "[k5b] FAIL default-off: launch rc=$rc"; rco=1; }
    [ -f "$dir/default_off.jsonl" ] && summarise "$dir/default_off.jsonl" default-off || rco=1
    [ -f "$dir/default_off.jsonl" ] && verify_names default-off "$dir/default_off.jsonl" default-off default_off || rco=1
    return $rco
}

phase_explicit_real() {
    local dir="$OUT/explicit-real"; rm -rf "$dir"; mkdir -p "$dir"
    env -u RAYDO_ART_KEYSTORE -u RAYDO_ART_KEYPROBE_TARGETS \
        RAYDO_ART_KEYPROBE_MODE=launch_fidelity \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            --service security.keystore:real \
            > "$dir/launch.json" 2> "$dir/launch.err"
    local rc=$?
    echo "explicit-real launch rc=$rc" >> "$PROGRESS"
    local rce=0
    [ $rc -eq 0 ] || { echo "[k5b] FAIL explicit-real: launch rc=$rc"; tail -5 "$dir/launch.err"; rce=1; }
    extract_launch "$dir/launch.json" "$dir/explicit_real.jsonl" explicit-real launch_fidelity || rce=1
    [ -f "$dir/explicit_real.jsonl" ] && summarise "$dir/explicit_real.jsonl" explicit-real || rce=1
    [ -f "$dir/explicit_real.jsonl" ] && verify_names fidelity "$dir/explicit_real.jsonl" explicit-real launch_fidelity || rce=1
    return $rce
}

phase_explicit_off() {
    local dir="$OUT/explicit-off"; rm -rf "$dir"; mkdir -p "$dir"
    # Inherited RAYDO_ART_KEYSTORE=on must not override an explicit off module.
    env -u RAYDO_ART_KEYPROBE_TARGETS RAYDO_ART_KEYSTORE=on \
        RAYDO_ART_KEYPROBE_MODE=default_off \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            --service security.keystore:off \
            > "$dir/launch.json" 2> "$dir/launch.err"
    local rc=$?
    echo "explicit-off launch rc=$rc" >> "$PROGRESS"
    local rce=0
    [ $rc -eq 0 ] || { echo "[k5b] FAIL explicit-off: launch rc=$rc"; tail -5 "$dir/launch.err"; rce=1; }
    extract_launch "$dir/launch.json" "$dir/explicit_off.jsonl" explicit-off default_off || rce=1
    [ -f "$dir/explicit_off.jsonl" ] && summarise "$dir/explicit_off.jsonl" explicit-off || rce=1
    [ -f "$dir/explicit_off.jsonl" ] && verify_names default-off "$dir/explicit_off.jsonl" explicit-off default_off || rce=1
    return $rce
}

phase_inherited_on() {
    local dir="$OUT/inherited-on"; rm -rf "$dir"; mkdir -p "$dir"
    # Hazard measurement: module omitted, inherited RAYDO_ART_KEYSTORE=on still
    # enables the provider through the legacy compatibility path.
    env -u RAYDO_ART_KEYPROBE_TARGETS RAYDO_ART_KEYSTORE=on \
        RAYDO_ART_KEYPROBE_MODE=launch_fidelity \
        "$RAYDO_ART" launch --apk "$APK" --until activity-resumed --timeout 120 \
            > "$dir/launch.json" 2> "$dir/launch.err"
    local rc=$?
    echo "inherited-on launch rc=$rc" >> "$PROGRESS"
    local rci=0
    [ $rc -eq 0 ] || { echo "[k5b] FAIL inherited-on: launch rc=$rc"; tail -5 "$dir/launch.err"; rci=1; }
    extract_launch "$dir/launch.json" "$dir/inherited_on.jsonl" inherited-on launch_fidelity || rci=1
    [ -f "$dir/inherited_on.jsonl" ] && summarise "$dir/inherited_on.jsonl" inherited-on || rci=1
    [ -f "$dir/inherited_on.jsonl" ] && verify_names fidelity "$dir/inherited_on.jsonl" inherited-on launch_fidelity || rci=1
    return $rci
}

run_phase() {
    local name="$1" mem="$2" secs="$3"
    echo "[k5b] === phase $name ==="
    "$WT/tools/art-runtime/run-exclusive.sh" --task K5B -- \
        "$WT/tools/guard/guarded.sh" --mem "$mem" --time "$secs" -- \
        env RAYDO_K5B_INLOCK=1 "$WT/tools/keystore-k5b/run.sh" "$OUT" "$name"
    local rc=$?
    if [ $rc -eq 0 ]; then echo -e "$name\tPASS\t$OUT/$name" >> "$SUMMARY"
    else echo -e "$name\tFAIL\t$OUT/$name" >> "$SUMMARY"; fi
    return $rc
}

fail=0
case "$PHASE" in
    all)
        [ -f "$APK" ] || { echo "[k5b] missing probe APK: $APK"; exit 2; }
        [ -x "$Raydo" ] || { echo "[k5b] missing raydo: $Raydo"; exit 2; }
        [ -x "$RAYDO_ART" ] || { echo "[k5b] missing raydo-art: $RAYDO_ART"; exit 2; }
        : > "$SUMMARY"
        echo "started_utc=$(date -u +%FT%TZ)" > "$PROGRESS"
        run_phase fidelity 8G 300 || fail=1
        run_phase xsession 10G 420 || fail=1
        run_phase default_off 8G 300 || fail=1
        run_phase explicit_real 8G 300 || fail=1
        run_phase explicit_off 8G 300 || fail=1
        run_phase inherited_on 8G 300 || fail=1
        echo; echo "[k5b] summary:"; cat "$SUMMARY"
        if [ $fail -ne 0 ]; then echo "[k5b] RESULT: FAIL"; exit 1; fi
        echo "[k5b] RESULT: PASS"
        ;;
    fidelity)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_fidelity || fail=1
        else run_phase fidelity 8G 300 || fail=1; fi ;;
    xsession)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_xsession || fail=1
        else run_phase xsession 10G 420 || fail=1; fi ;;
    default_off)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_default_off || fail=1
        else run_phase default_off 8G 300 || fail=1; fi ;;
    explicit_real)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_explicit_real || fail=1
        else run_phase explicit_real 8G 300 || fail=1; fi ;;
    explicit_off)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_explicit_off || fail=1
        else run_phase explicit_off 8G 300 || fail=1; fi ;;
    inherited_on)
        if [ "${RAYDO_K5B_INLOCK:-0}" = 1 ]; then phase_inherited_on || fail=1
        else run_phase inherited_on 8G 300 || fail=1; fi ;;
    *) echo "[k5b] unknown phase: $PHASE" >&2; exit 2 ;;
esac
if [ "$PHASE" != all ]; then
    if [ $fail -ne 0 ]; then echo "[k5b] RESULT ($PHASE): FAIL"; exit 1; fi
    echo "[k5b] RESULT ($PHASE): PASS"
fi
