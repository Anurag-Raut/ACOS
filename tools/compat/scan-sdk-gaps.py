#!/usr/bin/env python3
"""Scan local APKs for public Android SDK manager calls that reach unsupported Raydo Binder APIs."""

import argparse
import glob
import json
import os
import re
import struct
import zipfile
from collections import Counter, defaultdict
from pathlib import Path


MANAGER_SOURCES = {
    "android.app.ActivityManager": ("android.app.IActivityManager", ["core/java/android/app/ActivityManager.java"]),
    "android.app.ActivityTaskManager": ("android.app.IActivityTaskManager", ["core/java/android/app/ActivityTaskManager.java"]),
    "android.app.AlarmManager": ("android.app.IAlarmManager", ["core/java/android/app/AlarmManager.java"]),
    "android.app.AppOpsManager": ("com.android.internal.app.IAppOpsService", ["core/java/android/app/AppOpsManager.java"]),
    "android.app.KeyguardManager": ("android.app.trust.ITrustManager", ["core/java/android/app/KeyguardManager.java"]),
    "android.app.NotificationManager": ("android.app.INotificationManager", ["core/java/android/app/NotificationManager.java"]),
    "android.app.SearchManager": ("android.app.ISearchManager", ["core/java/android/app/SearchManager.java"]),
    "android.app.StatusBarManager": ("com.android.internal.statusbar.IStatusBarService", ["core/java/android/app/StatusBarManager.java"]),
    "android.app.UiModeManager": ("android.app.IUiModeManager", ["core/java/android/app/UiModeManager.java"]),
    "android.app.UsageStatsManager": ("android.app.usage.IUsageStatsManager", ["core/java/android/app/usage/UsageStatsManager.java"]),
    "android.app.WallpaperManager": ("android.app.IWallpaperManager", ["core/java/android/app/WallpaperManager.java"]),
    "android.app.admin.DevicePolicyManager": ("android.app.admin.IDevicePolicyManager", ["core/java/android/app/admin/DevicePolicyManager.java"]),
    "android.app.job.JobScheduler": ("android.app.job.IJobScheduler", ["apex/jobscheduler/framework/java/android/app/job/JobScheduler.java", "core/java/android/app/JobSchedulerImpl.java"]),
    "android.appwidget.AppWidgetManager": ("com.android.internal.appwidget.IAppWidgetService", ["core/java/android/appwidget/AppWidgetManager.java"]),
    "android.content.ClipboardManager": ("android.content.IClipboard", ["core/java/android/content/ClipboardManager.java"]),
    "android.content.ContentResolver": ("android.content.IContentService", ["core/java/android/content/ContentResolver.java"]),
    "android.content.RestrictionsManager": ("android.content.IRestrictionsManager", ["core/java/android/content/RestrictionsManager.java"]),
    "android.content.pm.LauncherApps": ("android.content.pm.ILauncherApps", ["core/java/android/content/pm/LauncherApps.java"]),
    "android.content.pm.PackageManager": ("android.content.pm.IPackageManager", ["core/java/android/app/ApplicationPackageManager.java"]),
    "android.content.pm.ShortcutManager": ("android.content.pm.IShortcutService", ["core/java/android/content/pm/ShortcutManager.java"]),
    "android.hardware.biometrics.BiometricManager": ("android.hardware.biometrics.IAuthService", ["core/java/android/hardware/biometrics/BiometricManager.java"]),
    "android.hardware.display.DisplayManager": ("android.hardware.display.IDisplayManager", ["core/java/android/hardware/display/DisplayManager.java", "core/java/android/hardware/display/DisplayManagerGlobal.java"]),
    "android.hardware.input.InputManager": ("android.hardware.input.IInputManager", ["core/java/android/hardware/input/InputManager.java", "core/java/android/hardware/input/InputManagerGlobal.java"]),
    "android.hardware.usb.UsbManager": ("android.hardware.usb.IUsbManager", ["core/java/android/hardware/usb/UsbManager.java"]),
    "android.location.LocationManager": ("android.location.ILocationManager", ["location/java/android/location/LocationManager.java"]),
    "android.media.AudioManager": ("android.media.IAudioService", ["media/java/android/media/AudioManager.java"]),
    "android.media.MediaRouter": ("android.media.IMediaRouterService", ["media/java/android/media/MediaRouter.java"]),
    "android.media.MediaRouter2": ("android.media.IMediaRouterService", ["media/java/android/media/MediaRouter2.java"]),
    "android.media.session.MediaSessionManager": ("android.media.session.ISessionManager", ["media/java/android/media/session/MediaSessionManager.java"]),
    "android.nfc.NfcAdapter": ("android.nfc.INfcAdapter", ["core/java/android/nfc/NfcAdapter.java"]),
    "android.os.BatteryManager": ("android.os.IBatteryPropertiesRegistrar", ["core/java/android/os/BatteryManager.java"]),
    "android.os.PowerManager": ("android.os.IPowerManager", ["core/java/android/os/PowerManager.java"]),
    "android.os.UserManager": ("android.os.IUserManager", ["core/java/android/os/UserManager.java"]),
    "android.os.Vibrator": ("android.os.IVibratorManagerService", ["core/java/android/os/Vibrator.java"]),
    "android.os.VibratorManager": ("android.os.IVibratorManagerService", ["core/java/android/os/VibratorManager.java"]),
    "android.os.storage.StorageManager": ("android.os.storage.IStorageManager", ["core/java/android/os/storage/StorageManager.java"]),
    "android.print.PrintManager": ("android.print.IPrintManager", ["core/java/android/print/PrintManager.java"]),
    "android.telecom.TelecomManager": ("com.android.internal.telecom.ITelecomService", ["telecomm/java/android/telecom/TelecomManager.java"]),
    "android.telephony.TelephonyManager": ("com.android.internal.telephony.ITelephony", ["telephony/java/android/telephony/TelephonyManager.java"]),
    "android.view.accessibility.AccessibilityManager": ("android.view.accessibility.IAccessibilityManager", ["core/java/android/view/accessibility/AccessibilityManager.java"]),
    "android.view.autofill.AutofillManager": ("android.view.autofill.IAutoFillManager", ["core/java/android/view/autofill/AutofillManager.java"]),
    "android.view.inputmethod.InputMethodManager": ("com.android.internal.view.IInputMethodManager", ["core/java/android/view/inputmethod/InputMethodManager.java"]),
    "android.view.textservice.TextServicesManager": ("android.view.textservice.ITextServicesManager", ["core/java/android/view/textservice/TextServicesManager.java"]),
}


def read_uleb128(buf, pos):
    result = 0
    shift = 0
    while pos < len(buf):
        b = buf[pos]
        pos += 1
        result |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            break
        shift += 7
    return result, pos


def dex_method_refs(dex_bytes, target_descriptors):
    """Return set of (class_descriptor, method_name) referenced in a DEX file."""
    if len(dex_bytes) < 0x70 or dex_bytes[:4] != b"dex\n":
        return set()
    (
        string_ids_size,
        string_ids_off,
        type_ids_size,
        type_ids_off,
        _proto_ids_size,
        _proto_ids_off,
        _field_ids_size,
        _field_ids_off,
        method_ids_size,
        method_ids_off,
    ) = struct.unpack_from("<10I", dex_bytes, 56)

    strings = {}

    def get_string(idx):
        if idx in strings:
            return strings[idx]
        if idx >= string_ids_size:
            return ""
        data_off = struct.unpack_from("<I", dex_bytes, string_ids_off + idx * 4)[0]
        _, p = read_uleb128(dex_bytes, data_off)
        end = dex_bytes.find(b"\x00", p)
        if end == -1:
            return ""
        val = dex_bytes[p:end].decode("utf-8", errors="replace")
        strings[idx] = val
        return val

    target_type_ids = {}
    for tid in range(type_ids_size):
        desc_idx = struct.unpack_from("<I", dex_bytes, type_ids_off + tid * 4)[0]
        desc = get_string(desc_idx)
        if desc in target_descriptors:
            target_type_ids[tid] = desc

    if not target_type_ids:
        return set()

    found = set()
    for mid in range(method_ids_size):
        class_idx, _proto_idx, name_idx = struct.unpack_from(
            "<HHI", dex_bytes, method_ids_off + mid * 8
        )
        desc = target_type_ids.get(class_idx)
        if desc is not None:
            name = get_string(name_idx)
            if name and not name.startswith("<") and "$" not in name:
                found.add((desc, name))
    return found


def scan_apk(apk_path, target_descriptors):
    refs = set()
    try:
        with zipfile.ZipFile(apk_path, "r") as zf:
            for name in zf.namelist():
                if name.endswith(".dex") and "/" not in name:
                    refs.update(dex_method_refs(zf.read(name), target_descriptors))
    except (OSError, zipfile.BadZipFile, struct.error):
        return set()
    return refs


def load_aidl_tables(repo_root):
    """Parse crates/raydo-aidl/src/generated/tables.rs into interface -> set(method_names)."""
    tables_path = repo_root / "crates" / "raydo-aidl" / "src" / "generated" / "tables.rs"
    aidl = defaultdict(set)
    cur_iface = None
    iface_re = re.compile(r'descriptor:\s*"([^"]+)"')
    name_re = re.compile(r'name:\s*"([a-z][A-Za-z0-9_]*)"')
    for line in tables_path.read_text(errors="replace").splitlines():
        m = iface_re.search(line)
        if m:
            cur_iface = m.group(1)
            continue
        if cur_iface:
            nm = name_re.search(line)
            if nm:
                aidl[cur_iface].add(nm.group(1))
    return aidl


def collect_raydo_implemented(repo_root):
    """Collect handled method names in core raydo-services and registered/tombstoned interfaces."""
    src_dir = repo_root / "crates" / "raydo-services" / "src"
    handled_methods = set()
    arm_re = re.compile(r'"([a-z][A-Za-z0-9_]{2,})"')
    for path in src_dir.rglob("*.rs"):
        text = path.read_text(errors="replace")
        for line in text.splitlines():
            if "UnsupportedAndroidApi" in line or "unsupported(" in line:
                continue
            for m in arm_re.findall(line):
                handled_methods.add(m)

    registry_text = (src_dir / "registry.rs").read_text(errors="replace")
    module_text = (src_dir / "module.rs").read_text(errors="replace")
    published_ifaces = set(re.findall(r'"([a-z]+\.[a-z0-9_.]+\.I[A-Za-z0-9_]+)"', registry_text))
    tombstone_ifaces = set(
        re.findall(r'descriptor:\s*"([a-z]+\.[a-z0-9_.]+\.I[A-Za-z0-9_]+)"', module_text)
    )
    return handled_methods, published_ifaces, tombstone_ifaces


def extract_manager_to_aidl_map(aosp_base, aidl_tables):
    """Parse AOSP manager Java files and keep only real AIDL calls present in tables.rs."""
    mapping = defaultdict(set)
    call_re = re.compile(r"(?:^|[^A-Za-z0-9_$])([a-z][A-Za-z0-9_]*)\s*\(")
    method_def_re = re.compile(
        r"^\s*public\s+(?:final\s+|synchronized\s+|static\s+)*[\w<>\[\].,?@ ]+\s+([a-z][A-Za-z0-9_]*)\s*\("
    )
    for mgr_cls, (iface, rels) in MANAGER_SOURCES.items():
        valid_aidl = aidl_tables.get(iface, set())
        if not valid_aidl:
            continue
        for rel in rels:
            java_file = aosp_base / rel
            if not java_file.is_file():
                continue
            current = None
            brace_depth = 0
            pending = []
            for line in java_file.read_text(errors="replace").splitlines():
                m = method_def_re.match(line)
                is_def = False
                if m and brace_depth <= 1:
                    is_def = True
                    prefix = "\n".join(pending)
                    hidden = any(
                        token in prefix for token in ("@hide", "@SystemApi", "@TestApi")
                    )
                    current = None if hidden else m.group(1)
                    pending = []
                if current and not is_def:
                    for callee in call_re.findall(line):
                        if callee in valid_aidl:
                            mapping[(mgr_cls, current)].add(callee)
                previous_depth = brace_depth
                brace_depth += line.count("{") - line.count("}")
                if brace_depth <= 1 and "}" in line:
                    current = None
                if previous_depth <= 1 and brace_depth <= 1 and line.rstrip().endswith(";"):
                    pending = []
                elif previous_depth <= 1 and brace_depth <= 1 and "}" in line:
                    pending = []
                else:
                    pending.append(line)
                    if len(pending) > 60:
                        pending = pending[-60:]
    return mapping


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=".", help="Path to Raydo repo root")
    parser.add_argument("--aosp", default=".cache/aosp/base", help="Path to AOSP frameworks/base")
    parser.add_argument("--apk-dirs", nargs="+", required=True, help="Directories with APKs")
    parser.add_argument("--min-apks", type=int, default=2, help="Minimum APK count to display")
    parser.add_argument("--json-out", help="Optional JSON output path")
    args = parser.parse_args()

    repo_root = Path(args.repo).resolve()
    aosp_base = Path(args.aosp).resolve()
    apks = []
    for d in args.apk_dirs:
        apks.extend(sorted(glob.glob(os.path.join(d, "*.apk"))))

    desc_to_cls = {
        "L" + cls.replace(".", "/") + ";": cls for cls in MANAGER_SOURCES
    }
    counts = Counter()
    for apk in apks:
        refs = scan_apk(apk, desc_to_cls)
        for desc, method in refs:
            counts[(desc_to_cls[desc], method)] += 1

    aidl_tables = load_aidl_tables(repo_root)
    handled_methods, published_ifaces, tombstone_ifaces = collect_raydo_implemented(repo_root)
    mgr_aidl_map = extract_manager_to_aidl_map(aosp_base, aidl_tables) if aosp_base.is_dir() else {}

    rows = []
    for (cls, method), apk_count in counts.most_common():
        if apk_count < args.min_apks:
            continue
        iface = MANAGER_SOURCES[cls][0]
        aidl_calls = sorted(mgr_aidl_map.get((cls, method), set()))
        if not aidl_calls:
            continue
        missing_calls = [c for c in aidl_calls if c not in handled_methods]
        service_missing = iface not in published_ifaces and iface in tombstone_ifaces
        if missing_calls or (service_missing and not aidl_calls):
            rows.append({
                "apk_count": apk_count,
                "manager": cls,
                "method": method,
                "interface": iface,
                "aidl_calls": aidl_calls,
                "missing_aidl_calls": missing_calls,
                "service_tombstoned": service_missing,
            })

    print(f"Scanned {len(apks)} APKs; found {len(rows)} unsupported/tombstoned SDK methods (>= {args.min_apks} APKs)")
    for r in rows[:80]:
        flag = "[TOMBSTONE]" if r["service_tombstoned"] else "[UNHANDLED]"
        print(
            f"{r['apk_count']:3d}  {flag:11s} {r['manager']}.{r['method']} -> {r['interface']} :: {', '.join(r['missing_aidl_calls'] or r['aidl_calls'])}"
        )
    if args.json_out:
        Path(args.json_out).write_text(json.dumps({"apk_count": len(apks), "rows": rows}, indent=2))


if __name__ == "__main__":
    main()
