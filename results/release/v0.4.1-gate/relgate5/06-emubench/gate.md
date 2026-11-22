| Metric | ACOS | Emulator | Unit | Better | Delta | Verdict |
|---|---:|---:|---|---|---:|---|
| Cold boot -> first app frame | 4120 | 13632 | ms | ACOS | -69.8 % | better |
| Warm launch -> readable settled UI tree | 288.1 | 5050 | ms | ACOS | -94.3 % | better |
| Tap -> settled UI result (counter) | 950.3 | 1931 | ms | ACOS | -50.8 % | better |
| Tap -> settled UI result (form) | 930.2 | 1946 | ms | ACOS | -52.2 % | better |
| UI tree read with text | 41.4 | 1928 | ms | ACOS | -97.9 % | better |
| Fresh PNG screenshot | 11.7 | 527.1 | ms | ACOS | -97.8 % | better |
| Install -> APK ready to launch | -- | 1359 | ms | -- | -- | **NOT_MEASURED** |
| Reset -> first correct screen | 331.3 | 530.8 | ms | ACOS | -37.6 % | better |
| Instance memory, PSS | 239.3 | 3578.0 | MiB | ACOS | -93.3 % | better |
| Instance memory, anon+shmem | 59.4 | 3531.6 | MiB | ACOS | -98.3 % | better |
| Idle CPU | 0.5 | 13.1 | % of one core | ACOS | -95.8 % | better |
| Verified tasks / GiB-minute | 62.84 | 2.54 | tasks/GiB-min | ACOS | -96.0 % | better |
| Warm launch -> launcher-frame change (frame only, not gated) | 288.1 | 286.1 | ms | -- | -- | REFERENCE (not gated) |

ACOS side: `/home/user/.t3/worktrees/acos/t3-8432ccd8-1d58d051095d020b/results/release/v0.4.1-gate/relgate5/06-emubench/acos-rc-gate.json` (relgate5, commit bf943b4f, 2026-11-22T16:05:03+00:00). Emulator side: `/home/user/.t3/worktrees/acos/t3-8432ccd8-1d58d051095d020b/results/release/v0.4.1-gate/relgate5/06-emubench/emubench-relgate5.json` (2026-11-22T16:08:41Z, phases n1-cold, n1-warm, n1-warm-tree, n2, n4).
