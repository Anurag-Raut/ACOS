| Metric | ACOS | Emulator | Unit | Better | Delta | Verdict |
|---|---:|---:|---|---|---:|---|
| Cold boot -> first app frame | 4039 | 13632 | ms | ACOS | -70.4 % | better |
| Warm launch -> readable settled UI tree | 287.0 | 4956 | ms | ACOS | -94.2 % | better |
| Tap -> settled UI result (counter) | 951.0 | 1931 | ms | ACOS | -50.8 % | better |
| Tap -> settled UI result (form) | 923.6 | 1946 | ms | ACOS | -52.5 % | better |
| UI tree read with text | 41.6 | 1928 | ms | ACOS | -97.8 % | better |
| Fresh PNG screenshot | 11.7 | 527.1 | ms | ACOS | -97.8 % | better |
| Install -> APK ready to launch | 0.0 | 1359 | ms | ACOS | -100.0 % | better |
| Reset -> first correct screen | 331.9 | 530.8 | ms | ACOS | -37.5 % | better |
| Instance memory, PSS | 240.9 | 3578.0 | MiB | ACOS | -93.3 % | better |
| Instance memory, anon+shmem | 59.3 | 3531.6 | MiB | ACOS | -98.3 % | better |
| Idle CPU | 0.6 | 13.1 | % of one core | ACOS | -95.7 % | better |
| Verified tasks / GiB-minute | 62.84 | 2.54 | tasks/GiB-min | ACOS | -96.0 % | better |
| Warm launch -> launcher-frame change (frame only, not gated) | 287.0 | 286.1 | ms | -- | -- | REFERENCE (not gated) |

ACOS side: `/home/user/.t3/worktrees/acos/t3-f4bcc4d4-5c49b0ef4f83b639/results/release/v0.4.0-gate/relgate4/06-emubench/acos-rc-gate.json` (relgate4, commit ee32548d, 2026-11-20T07:22:16+00:00). Emulator side: `/home/user/.t3/worktrees/acos/t3-f4bcc4d4-5c49b0ef4f83b639/results/release/v0.4.0-gate/relgate4/06-emubench/emubench-relgate4.json` (2026-11-20T07:24:35Z, phases n1-cold, n1-warm, n1-warm-tree, n2, n4).
