# Phase 154 — Enforce POSIX Euclidean Time Math for Fractional Pre-Epoch Instants

## What changed
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +10 −11 | `seconds_for_instant` floors a fractional timestamp (`timestamp.floor() as i64`) instead of truncating toward zero, and its doc comment states the POSIX rule |
| src/runtime.rs | +25 −0 | new unit test `edge_seconds_for_instant_refuses_non_finite_instants` |
| tests/time_builtin_test.rs | +57 −30 | pre-epoch fraction tests updated to floor semantics; added floor, round-trip and format tests |
| SPEC.md | +6 −5 | `time.from_unix` / `time.format` documented as flooring, with `-0.5` → `1969-12-31 23:59:59` and `-1.9` → `1969-12-31 23:59:58` |
| tests/doc_blocks_runs.txt | +5 −5 | refreshed SPEC.md run-block line anchors shifted by the SPEC edit so the doc-block registry stays in sync |
| tests/unreviewed_work_ack_test.rs | +7 −0 | acknowledged the merged ops commit `59ab86e` whose prose subject contains “checkpoint”, which the audit's substring selector selects as unreviewed work |

## Reproduced wrong output
```
$ cargo run --quiet --bin rb -- run ./target/tmp/repro154.rbl   # before the change
1970-01-01 00:00:00      # time.from_unix(-0.5)
YYYY-MM-DD HH:mm:ss      # time.format(-0.5, ...)
```
After the change both print `1969-12-31 23:59:59` (format renders the floored instant).

## Tests added
| Test | Edge class covered |
|---|---|
| edge_time_from_unix_floors_a_pre_epoch_fraction | boundary (`-0.5`, `-0.001`, `-1.0`, `-1.9`, `-0.0`) |
| edge_time_format_of_a_fractional_number_floors_like_posix | boundary / numeric boundary (both builtins agree) |
| edge_time_from_unix_round_trips_a_whole_second_across_the_epoch | boundary (negative, zero, positive, window edge) |
| edge_seconds_for_instant_refuses_non_finite_instants | malformed/non-finite input; asserts a failure (`NaN`, `±Infinity`) |

## Edge-case matrix
| Row | Covered / N/A |
|---|---|
| empty | N/A — timestamps are numbers; there is no empty numeric value |
| singleton | covered — `-1`, `0`, `1` in the round-trip test |
| boundary | covered — `-0.5`, `-0.001`, `-1.0`, `-1.9`, `-0.0`, window edge |
| out_of_bounds | covered — existing `edge_time_from_unix_of_an_instant_outside_the_shared_window_is_an_error` |
| type_mismatch | covered — existing `time.from_unix("0")`, `[0]`, `()` refusals |
| numeric_boundary | covered — `-0.0`, `NaN`, `±Infinity`; existing `1e300` refusals |
| unicode | N/A — no text is parsed in the changed numeric path |
| nesting_recursion | N/A — a timestamp is a scalar, not nested data |
| duplicate_missing_keys | N/A — no records are involved |
| malformed_input | covered — non-finite numbers are refused by the unit test |
| resource_limit | N/A — the conversion is O(1) and already bounded by the shared year-10000 window |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test | 3773 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo test --test time_builtin_test | 64 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| RBOPS_PREFLIGHT=1 RBOPS_BASE_REF=origin/main ../rbops/verify.sh phase-154 | PREFLIGHT CLEAN (diff-based checks; no build) |

## Invariants touched
- `time.from_unix` and `time.format` now floor fractional seconds instead of truncating toward zero: `-0.5` names `1969-12-31 23:59:59`. `time.unix` still answers a fractional number for a date value that holds one.

## Known gaps / follow-ups
- None.
