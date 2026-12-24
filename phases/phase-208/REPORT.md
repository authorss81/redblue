# Phase 208 — Flush already-executed `say` output before reporting an uncaught failure on both engines

## What changed
| File | Lines | What |
|---|---|---|
| src/interpreter.rs | +7 −9 | `Vm::run` flushes buffered `say` output unconditionally, including after an uncaught error; updated the split-entry-point doc |
| src/bytecode/vm.rs | +1 −1 | `BytecodeVm::run` flushes buffered `say` output whenever `echo` is on, including after an uncaught error |
| src/runtime.rs | +0 −9 | Removed the now-unused `exit_requested` helper whose only purpose was the old "flush only on success or deliberate exit" condition |
| src/repl/mod.rs | +6 −12 | Removed the tree-walker error-path reprint now that `Vm::run` emits buffered lines itself; corrected the stale comment |
| tests/wasm_test.rs | +4 −6 | Updated the existing output-before-failure test to the new contract: buffered `say` lines survive a failure too |
| tests/phase_208_say_flush_test.rs | +398 −0 | New end-to-end CLI tests for both `rb run` and `rb compile` + `rb vm`, plus library-level failure assertions, an echo-off host-silence probe, a `run_quietly` host-silence probe, and a REPL exact-once output test on both engines |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marked F-180-01 resolved with a pointer to phase-208 |

## Tests added

### tests/phase_208_say_flush_test.rs
| Test | Edge class covered |
|---|---|
| edge_failure_after_one_said_line_flushes_output_before_diagnostic_on_both_engines | singleton: one said line before failure, both engines, non-zero exit |
| edge_failure_after_several_said_lines_flushes_all_of_them_on_both_engines | boundary: multiple said lines all preserved before failure, both engines |
| edge_failure_before_any_say_prints_no_extra_blank_line_on_both_engines | empty: failure with no prior output produces no extra blank line |
| edge_uncaught_failure_is_produced_on_both_engines | failure assertion: tree-walker and bytecode both return `Err` |
| edge_echo_off_silences_host_but_keeps_buffered_say_lines_on_failure | echo-off boundary: no host bytes while `take_output` still retains `"x"` |
| edge_run_quietly_silences_host_but_keeps_buffered_say_lines_on_failure | quiet-path boundary: tree-walker `run_quietly` emits nothing to the host while `take_output` retains `"x"` on failure |
| edge_repl_reports_an_errored_lines_say_output_once_on_both_engines | REPL error path: both engines emit an errored line's `say` output exactly once |

## Test matrix coverage
- empty: covered by `edge_failure_before_any_say_prints_no_extra_blank_line_on_both_engines` (no prior output).
- singleton: covered by `edge_failure_after_one_said_line_flushes_output_before_diagnostic_on_both_engines`, which captures both streams into one file and asserts the said line precedes the diagnostic.
- boundary: covered by `edge_failure_after_several_said_lines_flushes_all_of_them_on_both_engines`, `edge_run_quietly_silences_host_but_keeps_buffered_say_lines_on_failure`, and `edge_repl_reports_an_errored_lines_say_output_once_on_both_engines`.
- out_of_bounds: N/A — this change only controls when buffered output is flushed; it adds no indexing or collection access.
- type_mismatch: covered indirectly as the failure trigger (`1 + "a"` -> `RuntimeError: Cannot add non-numbers`) in every new test.
- numeric_boundary: N/A — no numeric arithmetic or coercion changed.
- unicode: N/A — flushing is byte-for-byte the existing `say` line emission; no text transformation changed.
- nesting_recursion: N/A — no call/recursion behavior changed.
- duplicate_missing_keys: N/A — no record access changed.
- malformed_input: N/A — lexer/parser failures happen before buffered output exists and are unchanged.
- resource_limit: N/A — buffered output accounting and `charge_output` limits are unchanged.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1010 passed, 0 failed |
| cargo test --test phase_208_say_flush_test | 7 passed, 0 failed |
| cargo test --test repl_test | 123 passed, 0 failed |
| cargo test --test wasm_test | 64 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| cargo test --test failure_channel_test | 4 passed, 0 failed |
| cargo test --test catch_binding_test | 23 passed, 0 failed |
| cargo test --test typed_catch_test | 19 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-208" | preflight clean: manifest, report, diff hygiene, test policy pass; report honesty warns under-claim (1010 lib vs stale 4789 full-suite log) |

## Invariants touched
- On an uncaught failure, both engines now emit buffered `say` lines that executed before the failure, while the process still reports the diagnostic and exits non-zero.
- The REPL tree-walker error path no longer reprints lines `Vm::run` already emitted; each buffered line appears once on both engines.
- `run_quietly` still emits nothing; `take_output` buffering and the output byte limit are unchanged.
- `runtime::exit_requested` was removed because no caller remains; `take_requested_exit` and `sys.exit` behavior are unchanged.

## Known gaps / follow-ups
- `print` writes immediately while `say` is buffered until the run ends, so a program mixing both can show `print` output ahead of earlier `say` lines on failure. That buffering model predates this phase and was left unchanged.
