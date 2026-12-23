# Phase 191 — Out-of-scope findings

## F-191-01 — Ops tooling commit `43f0ee8` is selected by the history audit but not acknowledged by the ops pipeline

- **Location**: `tests/unreviewed_work_ack_test.rs` (`ACKNOWLEDGED` / `is_unreviewed_subject`)
- **Observed**: Commit `43f0ee8` (`fix(ops): save test fixtures in WIP checkpoints, clean failed 3-way apply, and match rbops review severity parsing`) is on `HEAD`'s history. Its subject contains the substring `checkpoint`, so `tests/unreviewed_work_ack_test.rs` selects it as unreviewed work. It changes only `scripts/sync_ecosystem_repos.py`, an ops-pipeline tooling file unrelated to this phase's bytecode IR work.
- **Why this phase does not acknowledge it**: Round 2 added a SHA-pinned entry to `ACKNOWLEDGED`, which is an allowlist edit made to silence a gate check and clears an audit finding for another subsystem's commit (AGENTS.md hard rules 2 and 7). Round 3 reverted that change.
- **Reproduction**:
  ```bash
  git show --stat 43f0ee8
  cargo test --test unreviewed_work_ack_test
  ```
  On `HEAD` without an acknowledgement for `43f0ee8`, the audit reports `43f0ee8...` as `UNACKNOWLEDGED`.
- **Owner action**: the ops pipeline (or its auto-acknowledge step) should acknowledge its own `fix(ops)` tooling commits, or keep them out of the Redblue history. This phase does not modify ops tooling or the audit's allowlist.
