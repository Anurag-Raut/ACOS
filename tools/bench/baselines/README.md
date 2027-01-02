# Accepted metrics baselines

Accepted `raydo-metrics-report/1` JSON reports belong here, named `vX.Y.Z.json`
for the release they describe. Generate one with:

```bash
tools/bench/metrics.sh --tier release --accept-baseline tools/bench/baselines/vX.Y.Z.json --emit-release vX.Y.Z
```

Do not hand-edit baseline files. Raw phase logs, per-run artifacts and unaccepted
reports stay under `.cache/metrics/` and are never committed.
