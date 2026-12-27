# V012 CTS trial: which Android 14 CTS modules run on ACOS

## Summary

CTS 14 R14 (x86_64, `android-cts-14_r14-linux_x86-x86.zip`) test APKs ran through the existing `acos test` instrumentation seam. Emulator baseline is the stock API 34 `google_apis` x86_64 image with the same runner arguments and the same 570 s test limit.

| Module | Tests | Pass | Fail | Skip | Not run | Emulator pass | Share of emulator pass |
|---|---:|---:|---:|---:|---:|---:|---:|
| `CtsUtilTestCases` | 353 | 315 | 38 | 0 | 0 | 353 | 315 / 353 (89.2 %) |
| `CtsTextTestCases` | 740 | 730 | 3 | 4 | 3 | 735 | 729 / 735 (99.2 %) |
| `CtsViewTestCases` | 972 | 51 | 12 | 0 | 909 | pending | pending |
| `CtsPreferenceTestCases` | 69 | 37 | 26 | 0 | 6 | pending | pending |
| `CtsDatabaseTestCases` | 21 | 15 | 0 | 0 | 6 | pending | pending |
| `CtsWidgetTestCases` | 3195 | 48 | 10 | 0 | 3137 | pending | pending |
| `CtsWebkitTestCases` | 291 | 0 | 1 | 0 | 290 | pending | pending |
| `CtsContentTestCases` | 117 | 0 | 1 | 0 | 116 | pending | pending |
| `CtsAppTestCases` | 387 | 49 | 102 | 8 | 228 | pending | pending |
| `CtsGraphicsTestCases` | pending | pending | pending | pending | pending | pending | pending |
| `CtsOsTestCases` | pending | pending | pending | pending | pending | pending | pending |

`Tests` is the module test count discovered on the API 34 emulator where it completed, otherwise the count announced by the runner. `Skip` is ignored or assumption-failed. `Not run` includes tests that never reported a result, missing tests, and tests the ACOS runner did not discover. `Share` is the intersection of ACOS-passed and emulator-passed tests over emulator-passed tests.

Module outcomes on ACOS: `CtsUtilTestCases` and `CtsTextTestCases` ran every test and then crashed in the runner teardown (`APP_CRASHED`, UiAutomation disconnect). `CtsViewTestCases` crashed after 63/972 tests (setPointerIconType). `CtsPreferenceTestCases`, `CtsWidgetTestCases`, and `CtsAppTestCases` hit the 570 s limit. `CtsDatabaseTestCases` finished with 15 of 21 results (missing `android.test.AndroidTestCase`). `CtsWebkitTestCases` and `CtsContentTestCases` crashed on their first test.

## Gaps by root cause

Pending final ordering after all modules finish.

## Groups left out

Pending.

## Repeat the run

Pending.
