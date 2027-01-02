# Raydo v0.12.0, APKSim, and Google droidsim

## Summary

| Same APK on Linux x86_64 | Raydo | APKSim | Google droidsim |
|---|---:|---:|---:|
| Counter launch to runtime readiness | 357 ms | 671 ms | 341 ms |
| Public Compose app launch to runtime readiness | 1,831 ms | 1,196 ms | 755 ms |
| Counter idle PSS, one instance | 177 MiB | 202 MiB | 283 MiB |
| Counter idle PSS, five instances | 376 MiB | 658 MiB | 853 MiB |
| Extra Counter instance, PSS | 49 MiB | 114 MiB | 142 MiB |
| Extra Counter instance, anonymous and shared memory | 58 MiB | 112 MiB | 142 MiB |
| Public Compose app idle PSS, one instance | 434 MiB | 350 MiB | 373 MiB |

Raydo used the least memory for five Counter instances. Google droidsim reached the public Compose app's first frame fastest.
All three passed the 76 CTS utility cases. APKSim alone returned valid results for the 32 upstream UI tests.

## Run setup

- Host: Linux x86_64, AMD Ryzen 9 9950X. Each arm used the same four physical cores and ran separately on January 2, 2027.
- Raydo: v0.12.0 release branch tip `c66d71101`, with the same source tree as merge `fa4729c6a`. The release binaries came from the existing release build. The guest uses Android 14, API 34.
- APKSim: v0.112.0 Linux x64 package, default Robolectric engine. Standby JVMs were off, which is the Linux default.
- Google droidsim: `0.1.0-bazel`, Android CLI pack `1.1.17205650`. APKSim and droidsim use Android 17, API 37.
- All launches were headless. Raydo used strict settle, with the network module off. Droidsim used software rendering. APKSim used its default Linux renderer.
- The scope cap was 6 GiB per arm. Raydo's guest scopes had a separate 768 MiB cap for the launch and CTS arms.

## Launch and memory measurement

Counter launch time is the median of the first instance in three cohorts. Compose launch time is the median of five launches.
Each instance had one unmeasured launch to populate caches. The clock starts when the tool is invoked.
Raydo ends at its strict settled launch reply. APKSim ends at its first-frame log entry.
Droidsim ends at its software renderer's first window drawing event. These endpoints give each tool's readiness time.

The runner samples memory three seconds after readiness, with one and five instances live for Counter.
PSS apportions shared resident pages across their users. Anonymous and shared memory comes from cgroup counters.
The runner includes Raydo's Session Controller and each Guest App Process scope.
The per-instance increase is the median of the paired five-instance minus one-instance samples, divided by four.
The Compose app uses a single instance. Its memory values show how app choice changes the result.

## Instrumentation

| Workload | Workers | Raydo | APKSim | Google droidsim |
|---|---:|---:|---:|---:|
| CTS 14 utility classes | 1 | 76/76 in 0.31 s | 76/76 in 0.77 s | 76/76 in 0.51 s |
| CTS 14 utility classes | 4 | 76/76 in 0.37 s | 76/76 in 1.12 s | 76/76 in 1.02 s |
| APKSim public Compose and Views classes | 1 | Runner error, 12.13 s | 32/32 in 3.17 s | Runner error, 11.48 s |
| APKSim public Compose and Views classes | 4 | Runner error, 7.19 s | 32/32 in 2.44 s | Runner error, 6.10 s |
| Raydo fixture, Espresso and JUnit | 1 | 7 pass, 2 skip, 0 fail | 3 pass, 2 skip, 4 fail | 3 pass, 2 skip, 4 fail |

The CTS rows are medians of three runs. All 18 runs passed the same 76 test IDs.
Four workers took longer than one on this short workload because process startup dominated.
The other rows are single attempts. Droidsim's suite clock starts after its explicit APK installs.
Raydo and APKSim stage APKs through their test entry points, so staging is part of their clock.

The public suite declares `HarnessRunner`, which writes test events through AndroidX Test Storage.
Raydo found the installed provider, but it rejected writes to the listener's missing parent directories.
Droidsim installed the companion APK, but the listener could not resolve the provider.
Each reported 32 test starts and no valid terminal test outcomes in either worker configuration.
APKSim supplies its own Test Storage implementation and passed the 32 selected tests in both configurations.
The error timings describe failed attempts and give no throughput comparison.

The Raydo fixture used its signed x86_64 app APK. Both API 37 runtimes passed the three JNI and JUnit checks.
Their four Espresso tests failed when the fixture's AndroidX test library reflected on `InputManager.getInstance()`.
One ignored test and one failed assumption account for the two skips on each runtime.

## Upstream throughput

The published **4,107-test** workload used a private Kotlin Multiplatform app.
APKSim reports 4 min 44 s on an M4 Pro and 8 min 17 s in a four-vCPU Linux VM under Rosetta.
The same private APKs are required to reproduce those results on Raydo. [APKSim CI testbed](https://github.com/aglose/apksim/blob/v0.112.0/docs/ci-testbed.md)

APKSim also publishes a **972-test** benchmark for an earlier version of its public app.
On a four-core Linux x86_64 GitHub runner, it reports 91 s with one process, 32 s with four workers, and 30 s with six.
That benchmark uses a different APK revision. [APKSim parallel benchmark](https://github.com/aglose/apksim/blob/v0.112.0/docs/parallel.md#measuring-a-machine)

On this Host, APKSim's `throughput.py` with `workers-4` reported **2,152 results in 84.1 s** for the v0.112.0 public app.
There were 1,606 passes, 73 failures, and 473 skips. This was one run, with partly warm caches from earlier runs.
The upstream script rejected the run for its throughput comparison because tests failed.
The public suite shares the same listener that blocked valid results for the 32 selected tests on Raydo and droidsim.

## How to repeat the comparison

Use the same APK bytes for every arm. Run each command in a fresh guarded scope.
Set `RAYDO_ART_SYSROOT` to the release sysroot for Raydo. Set `APKSIM_HOME` to a dedicated directory for APKSim.
Install Google's droidsim pack with Android CLI before timing it.

```sh
tools/guard/guarded.sh --mem 6G --time 165 -- taskset -c 0,2,4,6 \
  python3 tools/bench/compare-android-simulators.py launch raydo \
  --binary /path/to/raydo --apk fixtures/build/apps/counter.apk \
  --parallel 5 --rounds 3 --out .cache/sim-bench/counter-raydo
```

Repeat with `apksim` and `droidsim` in place of `raydo`. For droidsim, pass the path to Google's `android` binary.
Set `--parallel 1 --rounds 5` to repeat the public Compose app launch.

For the public Compose tests, use the [APKSim release workflow's testapp artifact](https://github.com/aglose/apksim/actions/runs/53067462713).
Its app APK matches the [v0.112.0 release asset](https://github.com/aglose/apksim/releases/tag/v0.112.0).
The app SHA-256 is `91e28f90d68ce3db0733db24e0ad112c36d6476e03cd5d8dcd5f315d4d4dc899`.
The test APK SHA-256 is `4352e09221ea29022b420a45613458e569d4c1acdbcd8c257619b4bf745a2d8c`.
Use the [AndroidX Test Services 1.6.0 APK](https://dl.google.com/dl/android/maven2/androidx/test/services/test-services/1.6.0/test-services-1.6.0.apk) as a companion.

```sh
classes=dev.apksim.composeapp.conformance.ComposeUiConformanceTest,dev.apksim.composeapp.upgrade.ViewsUpgradeTest
tools/guard/guarded.sh --mem 6G --time 180 -- taskset -c 0,2,4,6 \
  python3 tools/bench/compare-android-simulators.py test droidsim \
  --binary /path/to/android --apk /path/to/app-debug.apk \
  --test-apk /path/to/app-debug-androidTest.apk \
  --extra-apk /path/to/test-services-1.6.0.apk \
  --runner dev.apksim.composeapp.test/dev.apksim.composeapp.HarnessRunner \
  --classes "$classes" --parallel 4 --timeout 110 --out .cache/sim-bench/public-droidsim
```

Repeat with one shard and four shards on each runtime. For CTS, pass `CtsUtilTestCases.apk` as both APK arguments.
The [Raydo CTS report](../V012-CTS/REPORT.md) identifies the CTS 14 R14 download and APK path.
Use runner `android.util.cts/androidx.test.runner.AndroidJUnitRunner`.
Select `ArrayMapTest`, `ArraySetTest`, `LruCacheTest`, `RangeTest`, `SizeTest`, `SparseArrayTest`, and `SparseIntArrayTest` in `android.util.cts`.

For the full upstream run, use APKSim's `scripts/throughput.py` with the public app and test APK.
Pass `--arms workers-4 --rounds 1 --no-warm-up` and pass `--test-timeout 35` after `--`.

The comparison tool saves command logs and test statuses under `--out`. Raw logs from this run stay in `.cache/bench-evidence/`.
