use std::fs;
use std::path::PathBuf;
use std::process::Command;

use raydo_art::SHIM_SOURCE;

const DRIVER: &str = r#"#include <stdio.h>
#include <stddef.h>
#include <dlfcn.h>
typedef int (*logfn)(int, const char *, const char *, ...);
static logfn lp;
static int idx;
#define CASE(...) do { char b[1024]; char t[16]; snprintf(b, sizeof b, __VA_ARGS__); printf("%d\t%s\n", idx, b); snprintf(t, sizeof t, "T%d", idx); lp(4, t, __VA_ARGS__); idx++; } while (0)
int main(int argc, char **argv) {
  void *h = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
  if (!h) return 2;
  lp = (logfn)dlsym(h, "__android_log_print");
  if (!lp) return 3;
  unsigned int fourcc = 0x32315659u;
  CASE("ignoring local param %s (%#x) as it is already %s", "output.format", fourcc, "set");
  CASE("[%5d] [%-5d] [%05d] [%+d] [% d] [%.3d]", 42, 42, 42, 42, 42, 7);
  CASE("[%x] [%X] [%#X] [%08x] [%#010x] [%#o] [%o]", 255u, 255u, 255u, 0xbeefu, 0xbeefu, 8u, 8u);
  CASE("[%hhd] [%hhu] [%hd] [%hu]", 300, 300, 70000, 70000);
  CASE("[%ld] [%lld] [%lu] [%zu] [%td] [%jd]", -5L, -9000000000LL, 18446744073709551615UL, (size_t)12345, (ptrdiff_t)-3, (long long)77);
  CASE("[%*d] [%-*d] [%.*s] [%*.*s]", 6, 9, 4, 9, 3, "abcdef", 6, 2, "xyz");
  CASE("[%s] [%10s] [%-10s|] [%.2s]", "hi", "right", "left", "truncate");
  CASE("[%c] [%3c] [%-3c|] [%%]", 'a', 'b', 'c');
  CASE("[%f] [%.2f] [%8.3f] [%-8.1f|] [%+.1f] [%08.2f]", 3.5, 2.125, -1.0 / 3.0, 0.25, 7.0, -2.5);
  CASE("[%.0f] [%#.0f] [%e] [%.3E] [%e]", 2.4, 3.0, 12345.678, 0.00012, 0.0);
  CASE("[%g] [%g] [%g] [%G] [%g] [%#g] [%.3g]", 0.5, 100000.0, 1000000.0, 1e-5, 1.25, 2.0, 3.14159);
  CASE("[%f] [%F] [%f]", 1.0 / 0.0, -1.0 / 0.0, 0.0 / 0.0 == 0.0 / 0.0 ? 1.0 : 1.0);
  CASE("[%d] [%s] [%u] [%x] [%s]", -2147483647 - 1, "mid", 4294967295u, 0u, "end");
  CASE("[%.0d] [%.0x] [%5.0d|] [%#x]", 0, 0u, 0, 0u);
  CASE("%s=%lld %s=%u %s=%.1f %s", "a", 1LL, "b", 2u, "c", 3.25, "d");
  return 0;
}
"#;

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.cache/shim-printf");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn cc() -> String {
    std::env::var("CC").unwrap_or_else(|_| "clang".into())
}

#[test]
fn sb_fmt_matches_libc_printf_for_flags_widths_precision_and_lengths() {
    let dir = scratch();
    let src = dir.join("artshim.c");
    let so = dir.join("libartshim.so");
    fs::write(&src, SHIM_SOURCE).expect("write shim source");
    let st = Command::new(cc())
        .args([
            "-nostdlib",
            "-ffreestanding",
            "-fno-builtin",
            "-fPIC",
            "-shared",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Wno-unused-parameter",
            "-Werror",
            "-DACOSART_LOGD_SOCK=\"no-such-dir/logdw\"",
            "-o",
        ])
        .arg(&so)
        .arg(&src)
        .status()
        .expect("run the C compiler");
    assert!(
        st.success(),
        "the shim must build cleanly with -Wall -Wextra -Werror"
    );

    let drv_src = dir.join("driver.c");
    let drv = dir.join("driver");
    fs::write(&drv_src, DRIVER).expect("write driver");
    let st = Command::new(cc())
        .args(["-O0", "-w", "-o"])
        .arg(&drv)
        .arg(&drv_src)
        .arg("-ldl")
        .status()
        .expect("run cc for the driver");
    assert!(st.success(), "driver must build");

    let out = Command::new(&drv)
        .arg(&so)
        .current_dir(&dir)
        .output()
        .expect("run driver");
    assert!(out.status.success(), "driver exited with {:?}", out.status);
    let expected = String::from_utf8(out.stdout).expect("utf8 stdout");
    let actual = String::from_utf8(out.stderr).expect("utf8 stderr");

    let mut checked = 0;
    for line in expected.lines() {
        let (idx, want) = line.split_once('\t').expect("index\\tvalue");
        let marker = format!("[art] T{idx}: ");
        let got = actual
            .lines()
            .find_map(|l| l.strip_prefix(&marker))
            .unwrap_or_else(|| panic!("case {idx} missing from shim output:\n{actual}"));
        assert_eq!(got, want, "case {idx}");
        checked += 1;
    }
    assert_eq!(checked, 15);
    let _ = fs::remove_dir_all(&dir);
}
