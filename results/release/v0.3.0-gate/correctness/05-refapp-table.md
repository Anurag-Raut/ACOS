# Item 4 — the 20 RefApp gate rows (10 positive + 10 negative), each in a FRESH artifact dir

| scenario | expected | got | error code | steps | verdict path | as declared |
|---|---|---|---|---|---|---|
| `refapp-home.yaml` | pass | pass |  | 14 | `05-refapp/refapp-home/artifacts/verdict.json` | OK |
| `refapp-tabs.yaml` | pass | pass |  | 22 | `05-refapp/refapp-tabs/artifacts/verdict.json` | OK |
| `refapp-settings.yaml` | pass | pass |  | 33 | `05-refapp/refapp-settings/artifacts/verdict.json` | OK |
| `refapp-search.yaml` | pass | pass |  | 22 | `05-refapp/refapp-search/artifacts/verdict.json` | OK |
| `refapp-lesson.yaml` | pass | timeout | TIMEOUT | 26 | `05-refapp/refapp-lesson/artifacts/verdict.json` | **NOT OK** |
| `refapp-kanji.yaml` | pass | pass |  | 33 | `05-refapp/refapp-kanji/artifacts/verdict.json` | OK |
| `refapp-recognition.yaml` | pass | pass |  | 33 | `05-refapp/refapp-recognition/artifacts/verdict.json` | OK |
| `refapp-support.yaml` | pass | pass |  | 27 | `05-refapp/refapp-support/artifacts/verdict.json` | OK |
| `refapp-backstack.yaml` | pass | pass |  | 25 | `05-refapp/refapp-backstack/artifacts/verdict.json` | OK |
| `refapp-content-welcome.yaml` | pass | pass |  | 4 | `05-refapp/refapp-content-welcome/artifacts/verdict.json` | OK |
| `negative/refapp-home-wrong.yaml` | fail | fail | ASSERTION_FAILED | 8 | `05-refapp/negative__refapp-home-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-tabs-wrong.yaml` | fail | fail | ASSERTION_FAILED | 8 | `05-refapp/negative__refapp-tabs-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-settings-wrong.yaml` | fail | fail | ASSERTION_FAILED | 13 | `05-refapp/negative__refapp-settings-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-search-wrong.yaml` | fail | fail | ASSERTION_FAILED | 17 | `05-refapp/negative__refapp-search-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-lesson-wrong.yaml` | fail | fail | ASSERTION_FAILED | 11 | `05-refapp/negative__refapp-lesson-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-kanji-wrong.yaml` | fail | fail | ASSERTION_FAILED | 20 | `05-refapp/negative__refapp-kanji-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-recognition-wrong.yaml` | fail | fail | ASSERTION_FAILED | 29 | `05-refapp/negative__refapp-recognition-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-support-wrong.yaml` | fail | fail | ASSERTION_FAILED | 14 | `05-refapp/negative__refapp-support-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-backstack-wrong.yaml` | fail | fail | ASSERTION_FAILED | 24 | `05-refapp/negative__refapp-backstack-wrong/artifacts/verdict.json` | OK |
| `negative/refapp-content-welcome-wrong.yaml` | fail `ASSERTION_FAILED/None` | fail | ASSERTION_FAILED | 2 | `05-refapp/negative__refapp-content-welcome-wrong/artifacts/verdict.json` | OK |

20 rows, 19 as declared, 1 not as declared
