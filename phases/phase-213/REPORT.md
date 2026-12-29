# Phase 213 — Wire Bytecode VM + OSR/JIT Tiering as Default Engine for rb run, rb test, and rb bench

## What changed
| File | Lines | What |
|---|---|---|
| README.md | +7 −0 | Documented that `rb run` defaults to the tiered bytecode VM, that its runtime diagnostics are line-granular at column 1 (like `rb vm`) while frontend errors stay column-exact, and that `rb run --interpreter` is the only `rb run` path keeping exact runtime columns. |
| SPEC.md | +9 −0 | Explicitly specified the CLI diagnostic column contract: frontend diagnostics are always column-exact; default `rb run` runtime failures are line-granular at column 1; exact runtime columns are only available under `rb run --interpreter`, with differential runs pinning the interpreter column. |
| src/lib.rs | +226 −48 | Added `Engine`, `--interpreter` parsing for `rb run` and `rb test`, defaulted CLI execution to the tiered `BytecodeVm`, preserved tree-walker fallback and coverage instrumentation, documented the column-1 limitation in CLI help, and routed project test execution through the shared `testing::run_test_files_with_options` helper without duplicating the harness loop. |
| src/bytecode/vm.rs | +70 −10 | Added tiered VM constructors and test-suite VM construction with feature pins; used the explicit `SET_PROPERTY_RECEIVER_LOAD` aux flag on receiver `LOAD`s so `set Missing.field to value` evaluates its value then no-ops without scanning stack shapes or the following bytecode; ordinary unflagged loads still report `Unknown variable`; reset the window handle table at test-program boundaries. |
| src/bytecode/ir.rs | +14 −6 | Carried the `SET_PROPERTY_RECEIVER_LOAD` flag into `IrOp::Load { name, receiver }`, preserving receiver semantics through SSA lowering and updating verifier/liveness/name-use matches. |
| src/bytecode/jit.rs | +32 −19 | Honored the receiver flag in the portable evaluator and x86-64 emitter (unbound receiver loads produce `nothing`, not `Unknown variable`) and updated IR consumers and test fixtures. |
| src/bytecode/opcode.rs | +16 −0 | Defined and documented `SET_PROPERTY_RECEIVER_LOAD` as the aux signal on a `SetProperty` receiver `Load`. |
| src/bytecode/mod.rs | +1 −0 | Re-exported `SET_PROPERTY_RECEIVER_LOAD` alongside the bytecode markers. |
| src/bytecode/codegen.rs | +3 −2 | Emitted receiver `LOAD`s for `Statement::SetProperty` with `SET_PROPERTY_RECEIVER_LOAD` in `aux`; other loads stay at `0`. |
| bootstrap/compiler.rb | +4 −1 | Taught the self-hosted compiler to emit the same receiver-`LOAD` aux flag for `setproperty` statements, preserving stage1/stage2 bytecode parity. |
| docs/BYTECODE.md | +7 −1 | Documented that `LOAD`'s `aux` is `1` for a `SET_PROPERTY` receiver and `0` otherwise. |
| src/testing/harness.rs | +29 −0 | Added selectable test execution engine; test bodies default to bytecode with OSR, while coverage collection stays on the instrumented tree-walker. |
| src/testing/mod.rs | +27 −10 | Added shared `run_test_files_with_options`; existing engine/coverage wrappers now delegate to it for both coverage and non-coverage runs. |
| tests/phase_213_default_engine_test.rs | +780 −0 | Added 16 CLI/VM tests covering the default engine, interpreter fallback, say flush, arguments, package imports/sandboxing, test failures, unbound property-target parity and value-expression forms, line-granular diagnostic columns, explicit receiver-flag negatives, unbound non-receiver statement starts, loop/if/function bodies, `might fail`/nested-marker value expressions, nested/index target and property-read negatives, and missing-module errors. |
| tests/package_security_test.rs | +84 −0 | Added two regression tests for the default-engine switch: package module capability scoping and catchable exported-function capability refusals must keep working when `rb run` moves to the bytecode VM. |
| tests/phase_192_native_jit_test.rs | +41 −11 | Updated manual IR function fixtures to the explicit `IrOp::Load { name, receiver }` shape. |
| tests/spec_conformance_test.rs | +160 −9 | Made the CLI differential harness observe `rb run --interpreter` as the exact-column reference, assert its exact expected column, and verify default `rb run` stays line-granular at column 1; added guard coverage for interpreter column drift. |
| tests/stdlib_signature_docs_test.rs | +3 −3 | Re-keyed the `finally` SPEC.md block line after the +9-line diagnostic documentation edit (1283 → 1292). |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | +46 −46 | Re-keyed SPEC.md blocks after line 1230 by +9 and README.md blocks after line 119 by +7 to follow the new prose/diagnostic documentation without changing any classification. |
| docs/PERFORMANCE_HISTORY.md | +63 −0 | Recorded release-mode `scripts/bench_vs_rust.py` timings, hardware profile, and same-machine default vs `--interpreter` A/B measurements, preserving Phase 210 and Phase 214 sections. |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | +/− | Re-keyed SPEC.md block line numbers after the documentation edit so every block is classified exactly once. |
| tests/stdlib_signature_docs_test.rs | +/− | Re-keyed the `finally` SPEC.md block line after the documentation edit (1292 → 1289). |
| tests/phase_213_default_engine_test.rs | +80 −0 | Added CLI/library parity tests for frontend columns, runtime error spans, empty/Unicode programs, and missing files. |

## Tests added
| Test | Edge class covered |
|---|---|
| `run_engine_tests::edge_run_options_default_to_bytecode_and_accept_interpreter` | default engine selection and fallback parsing |
| `run_engine_tests::edge_run_options_refuse_interpreter_after_file_unless_separated` | argument boundary, `--` passthrough, and missing file |
| `run_engine_tests::edge_test_options_default_to_bytecode_and_parse_coverage_and_interpreter` | mixed flag ordering for `rb test` |
| `run_engine_tests::edge_test_options_refuse_unknown_flags_and_extra_paths` | malformed CLI input rejected |
| `edge_run_accepts_interpreter_fallback_and_matches_default_output` | output parity between engines |
| `edge_run_default_and_interpreter_flush_say_and_match_error_span` | pre-failure output flush and diagnostic span parity |
| `edge_run_default_engine_reports_line_granular_runtime_column` | mid-line failure pins default column 1 vs interpreter exact column and line agreement |
| `edge_run_default_engine_resolves_package_imports_and_sandbox` | package imports and capability sandbox on default engine |
| `edge_unbound_set_property_is_noop_and_does_not_hide_value_failure` | missing property target parity, value-expression failure, and unbound load still failing |
| `edge_unbound_set_property_evaluates_value_expression_forms_then_noops` | index, function-literal, `and`/`or`/`not`, list, record, interpolation, and call value forms |
| `edge_unbound_set_property_requires_explicit_receiver_flag` | unflagged unbound `LOAD` still fails before or beside a flagged receiver |
| `edge_unbound_statement_starts_are_not_receiver_noops` | unbound non-receiver statement starts (`set x to`, `if`, `for each`, `give back`, `expect`, call) fail like the interpreter |
| `edge_unbound_set_property_noop_in_loop_branch_and_function_bodies` | unbound property target inside loop, branch, and function body |
| `edge_unbound_set_property_value_expression_markers_still_noop` | `might fail` value expression and nested `STATEMENT_MARKER` in value expression |
| `edge_unbound_set_property_rejects_nested_index_targets_and_property_reads` | nested property target, index target, and property-read negatives |
| `edge_run_rejects_interpreter_after_file_and_passes_it_after_separator` | flag placement refusal and program argument passthrough |
| `edge_test_default_engine_reports_same_failure_as_interpreter` | failing expectation parity under `rb test` |
| `edge_bytecode_default_engine_reports_missing_module_as_error` | bytecode default engine returns a named error for a missing module |
| `edge_module_with_no_capabilities_imports_and_runs_pure_function` | module import under its own declared capability scope on default engine |
| `edge_module_capability_refusal_from_exported_function_is_catchable` | capability denial inside an exported module function is catchable on default engine |
| `edge_unbound_receiver_load_tiers_through_ir_without_unknown_variable` | flagged unbound receiver `LOAD` survives SSA lowering and executes in tiered OSR/IR without error or deopt |
| `edge_unbound_receiver_load_ir_returns_nothing_on_every_jit_backend` | portable and native JIT backends return `nothing` for an unbound receiver `LOAD` |
| `edge_cli_differential_pins_interpreter_column_while_default_stays_line_granular` | CLI differential pair accepts default 1-column plus exact interpreter column and rejects drift on either side |

| `edge_default_engine_frontend_error_column_is_exact` | frontend diagnostic column parity and failure path |
| `edge_default_engine_and_interpreter_agree_on_runtime_failure_span` | runtime failure parity |
| `edge_default_engine_runs_empty_and_unicode_programs` | empty input and Unicode text |
| `edge_default_engine_missing_file_is_a_clean_error` | missing resource failure path |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1135 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test phase_213_default_engine_test` | 21 passed, 0 failed |
| `cargo test --test stdlib_signature_docs_test` | 15 passed, 0 failed |
| `cargo test --test package_security_test` | 7 passed, 0 failed |
| `cargo test --test spec_conformance_test` | 32 passed, 0 failed |
| `cargo test --test phase_192_native_jit_test` | 28 passed, 0 failed |
| `cargo test --test phase_191_hot_loop_ir_test` | 31 passed, 0 failed |
| `cargo test --test phase_193_osr_deopt_test` | 20 passed, 0 failed |
| `cargo test --test phase_209_jit_expansion_test` | 30 passed, 0 failed |
| `cargo test --test phase_210_aot_native_test` | 12 passed, 0 failed |
| `cargo test --test bytecode_docs_test` | 22 passed, 0 failed |
| `cargo test --test bytecode_test` | 53 passed, 0 failed |
| `cargo test --test bytecode_vm_test` | 86 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-213"` | pass |

## Invariants touched
- `rb run` and `rb test` now default to `BytecodeVm` with OSR/JIT tiering; `--interpreter` selects the tree-walking engine for fallback and differential checks.
- `rb run` runtime diagnostics on the default bytecode engine are line-granular and report column 1, as documented in README, SPEC and `rb --help`; `rb run --interpreter` keeps exact statement columns and is the differential reference asserted by the CLI conformance suite, and frontend lexer/parser/analyzer diagnostics remain column-exact on both paths.
- `IrOp::Load` carries `receiver` from `SET_PROPERTY_RECEIVER_LOAD`, so tiered OSR/IR and both JIT backends treat an unbound receiver load as `nothing` while unflagged loads still raise `Unknown variable`.
- Public `run_source*` library entry points retain tree-walker behavior; `run_source_in_with_profile_engine` is the explicit engine-selecting path used by the CLI.
- `set Missing.field to value` matches the tree-walker's no-op after evaluating the value expression because the compiler marks the receiver `LOAD` with `aux = 1` (`SET_PROPERTY_RECEIVER_LOAD`); plain `Missing` loads (aux `0`) still fail with `Unknown variable`.
- No `.rbc` layout/version, grammar, or capability/import/say-flush/frontend-span change; the self-hosted compiler emits the same receiver `LOAD` aux flag as the Rust compiler, preserving stage1/stage2 bytecode parity.

## Known gaps / follow-ups
- Bytecode runtime failures are line-granular at column 1 (format limit documented in SPEC/README and pinned by the interpreter differential in the conformance suite); frontend diagnostics remain column-exact.
- Same-machine release A/B shows default bytecode + OSR at 3.79× on `tight_int_loop` and 6.82× on `call_loop_500k`, while `fib_24` and `list_sum_50k` were slower than `--interpreter` in that run; these are recorded in `docs/PERFORMANCE_HISTORY.md` as follow-up optimization candidates.
