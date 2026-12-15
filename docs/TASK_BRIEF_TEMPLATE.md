# Task Brief & Handoff Template

Use this for every fresh-session brief and disk handoff. Replace placeholders and keep it concise.

## Goal
State the outcome in one paragraph: what changes, why, and the done condition.

## Scope
- Crate(s):
- Entry points (`file:line`):
- Out of scope:
- Related docs / ADRs:

## Commands
```bash
source tools/dev/agent-env.sh
export CARGO_TARGET_DIR="$PWD/.cache/target"
tools/guard/guarded.sh --mem 4G --time 900 -- tools/dev/q test -p <crate>
```
- Check/build/clippy: `tools/dev/q check|build|clippy -p <crate>`
- Focused test: `tools/dev/q test -p <crate> <filter>`
- Full log: `.cache/logs/q-<timestamp>-<pid>.log`

## Constraints
- Branch and push rules:
- Files or APIs that must not change:
- Host memory/time limits and cleanup:

## Verification
- Commands to run:
- Expected results:
- Not verified (if any):

## Handoff Summary
- `git status`:
- Commit SHA:
- Last `q` log path:
- Verification result:
- Open items / next step:
