#!/usr/bin/env bash
# run-rep.sh <first> <last>: refapp-bubble-overlay repetitions (one lock acquisition)
for i in $(seq "$1" "$2"); do
  results/handoff/REFAPPE2E/run-arm.sh rep-$i scenarios/refapp-bubble-overlay.yaml
done
