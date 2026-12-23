# Hill-climbing baseline for v0.7.0 preparation

**December 14, 2026** · Runtime `12cec5260`, release build, API 34 x86_64.
The working tree included the new grader. No runtime patch was under evaluation.
Use the [runner instructions](../../../tools/README.md#hill-climbing-with-the-art-task-suite)
to repeat a comparison on the same Host.

| Run | Correct trials | Negative trials with intended error | False passes | M11 | Round spread | Decision |
|---|---:|---:|---:|---:|---:|---|
| Initial | 33/33 | 33/33 | 0 | 265.24 | 19.263% | Inconclusive, above 15% spread |
| Repeat | 33/33 | 33/33 | 0 | 281.09 | 4.513% | Eligible baseline |

M11 measures verified tasks per GiB-minute at N=10 across three rounds using
job and guest anon+shmem. The repeat had 66 distinct scopes. Its bootstrap
95% interval was 183.27–532.23. T05 (data-preserving upgrade) remains
unsupported and excluded. Each of the other 11 tasks has a positive and
deliberately wrong variant. Both runs used the same release binaries and
workload SHA-256 `c99b344af2920195fe6dad113b48112c264f7f9ad3616d623b159f196ad9d85c`.

The historical W52 result used different APK hashes for counter, form-validation,
hello-views and todo-list. Treat this as a new series. No speedup or release
qualification is implied. Raw evidence is stored outside git under
`~/acos-evidence/hill-climb-20261214/` (base.json, warm.json, inputs.json and logs).

The slowest positive was T10, the list workflow (3,137 ms median). T07 and T12
negatives intentionally wait for absent log messages. Their five-second
timeouts are part of the workload. Preserve them when investigating T10.

## First stabilization sample

The strict release matrix ran eight ART cases twice each. Foreground-service
notifications, freeform windows, accessibility overlay dragging and decoded
video output passed. The corresponding negative checks for notification flags,
window bounds, touch leakage and TextureView support failed as intended.
No cases skipped, no unclassified errors and zero false passes. The video
check proves visible color variation only. Decoder crop fidelity remains open.
This sample does not qualify the entire release.
