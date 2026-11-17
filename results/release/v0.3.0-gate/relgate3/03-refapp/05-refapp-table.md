# RELGATE3 item 3 — the 20 RefApp gate rows (10 positive + 10 negative), each in a FRESH artifact dir

| scenario | expected | got | error code | steps | verdict path | as declared |
|---|---|---|---|---:|---|---|
| `scenarios/refapp-home.yaml` | pass | pass |  | 14 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-home/artifacts/verdict.json` | OK |
| `scenarios/refapp-tabs.yaml` | pass | pass |  | 22 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-tabs/artifacts/verdict.json` | OK |
| `scenarios/refapp-settings.yaml` | pass | pass |  | 33 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-settings/artifacts/verdict.json` | OK |
| `scenarios/refapp-search.yaml` | pass | pass |  | 22 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-search/artifacts/verdict.json` | OK |
| `scenarios/refapp-lesson.yaml` | pass | pass |  | 29 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-lesson/artifacts/verdict.json` | OK |
| `scenarios/refapp-kanji.yaml` | pass | pass |  | 33 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-kanji/artifacts/verdict.json` | OK |
| `scenarios/refapp-recognition.yaml` | pass | pass |  | 33 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-recognition/artifacts/verdict.json` | OK |
| `scenarios/refapp-support.yaml` | pass | pass |  | 27 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-support/artifacts/verdict.json` | OK |
| `scenarios/refapp-backstack.yaml` | pass | pass |  | 25 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-backstack/artifacts/verdict.json` | OK |
| `scenarios/refapp-content-welcome.yaml` | pass | pass |  | 4 | `results/release/v0.3.0-gate/relgate3/03-refapp/refapp-content-welcome/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-home-wrong.yaml` | fail | fail |  | 8 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-home-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-tabs-wrong.yaml` | fail | fail |  | 8 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-tabs-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-settings-wrong.yaml` | fail | fail |  | 13 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-settings-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-search-wrong.yaml` | fail | fail |  | 17 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-search-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-lesson-wrong.yaml` | fail | fail |  | 11 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-lesson-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-kanji-wrong.yaml` | fail | fail |  | 20 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-kanji-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-recognition-wrong.yaml` | fail | fail |  | 29 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-recognition-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-support-wrong.yaml` | fail | fail |  | 14 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-support-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-backstack-wrong.yaml` | fail | fail |  | 24 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-backstack-wrong/artifacts/verdict.json` | OK |
| `scenarios/negative/refapp-content-welcome-wrong.yaml` | fail | fail |  | 2 | `results/release/v0.3.0-gate/relgate3/03-refapp/negative__refapp-content-welcome-wrong/artifacts/verdict.json` | OK |

20 rows, 20 as declared, 0 not as declared
