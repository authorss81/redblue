# Phase 213 — Wire Bytecode VM + OSR/JIT Tiering as Default Engine for rb run, rb test, and rb bench

## What changed
| File | Lines | What |
|---|---|---|
| src/lib.rs | +235 −44 | Added `Engine`, `--interpreter` parsing for `rb run` and `rb test`, defaulted CLI execution to the tiered `BytecodeVm`, preserved tree-walker fallback and coverage instrumentation, and added option-parsing unit tests. |
| src/bytecode/vm.rs | +94 −4 | Added tiered VM constructors and test-suite VM construction with feature pins; matched the tree-walker's no-op behavior for `set Missing.field to value` without letting unbound ordinary loads succeed. |
| src/testing/harness.rs | +29 | Added selectable test execution engine; test bodies default to bytecode with OSR, while coverage collection stays on the instrumented tree-walker. |
| src/testing/mod.rs | +6 | Threaded engine selection through project test-file execution while keeping existing test-file default on bytecode. |
| tests/phase_213_default_engine_test.rs | +256 | Added six CLI tests for default engine, interpreter fallback, say flush, diagnostics, argument passthrough, package imports, sandboxing, test failures, and unbound property targets. |
| tests/spec_conformance_test.rs | +21 −5 | Updated the CLI differential harness so default `rb run` runtime columns follow bytecode's line-granular format limit while frontend diagnostics remain column-exact. |
| docs/PERFORMANCE_HISTORY.md | +61 | Recorded release-mode `scripts/bench_vs_rust.py` timings, hardware profile, and same-machine default vs `--interpreter` A/B measurements, preserving Phase 210 and Phase 214 sections. |

## Tests added
| Test | Edge class covered |
|---|---|
| `run_engine_tests::edge_run_options_default_to_bytecode_and_accept_interpreter` | default engine selection and fallback parsing |
| `run_engine_tests::edge_run_options_refuse_interpreter_after_file_unless_separated` | argument boundary and `--` passthrough |
| `run_engine_tests::edge_test_options_default_to_bytecode_and_parse_coverage_and_interpreter` | mixed flag ordering for `rb test` |
| `run_engine_tests::edge_test_options_refuse_unknown_flags_and_extra_paths` | malformed CLI input rejected |
| `edge_run_accepts_interpreter_fallback_and_matches_default_output` | output parity between engines |
| `edge_run_default_and_interpreter_flush_say_and_match_error_span` | pre-failure output flush and diagnostic span parity |
| `edge_run_rejects_interpreter_after_file_and_passes_it_after_separator` | flag placement refusal and program argument passthrough |
| `edge_test_default_engine_reports_same_failure_as_interpreter` | failing expectation parity under `rb test` |
| `edge_run_default_engine_resolves_package_imports_and_sandbox` | package imports and capability sandbox on default engine |
| `edge_unbound_set_property_is_noop_and_does_not_hide_value_failure` | missing property target parity, value-expression failure, and unbound load still failing |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1134 passed, 0 failed |
| `cargo test --test phase_213_default_engine_test` | 6 passed, 0 failed |
| `cargo test --test spec_conformance_test` | 31 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-213"` | pass (diff-based checks clean; build/test gates skipped under preflight) |

## Invariants touched
- `rb run` and `rb test` now default to `BytecodeVm` with OSR/JIT tiering; `--interpreter` selects the tree-walking engine for fallback and differential checks.
- Public `run_source*` library entry points retain tree-walker behavior; `run_source_in_with_profile_engine` is the explicit engine-selecting path used by the CLI.
- `set Missing.field to value` matches the tree-walker's no-op after evaluating the value expression; plain `Missing` loads still fail with `Unknown variable`.
- No `.rbc` format, grammar, or self-hosted compiler bytecode change; capability checks, package imports, say flushing, and frontend diagnostic spans remain shared.

## Known gaps / follow-ups
- Bytecode runtime failures are line-granular at column 1 (format limit documented in existing differential tests); frontend diagnostics remain column-exact.
- Same-machine release A/B shows default bytecode + OSR at 3.79× on `tight_int_loop` and 6.82× on `call_loop_500k`, while `fib_24` and `list_sum_50k` were slower than `--interpreter` in that run; these are recorded in `docs/PERFORMANCE_HISTORY.md` as follow-up optimization candidates.
