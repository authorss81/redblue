# Phase 213 — Wire Bytecode VM + OSR/JIT Tiering as Default Engine for rb run, rb test, and rb bench

## What changed
| File | Lines | What |
|---|---|---|
| README.md | +8 −1 | Documented that `rb run` defaults to the tiered bytecode VM and reports the failing statement's exact line and column, that `--interpreter` selects the tree-walking fallback, and that the `.rbc` chunk format is v10. |
| SPEC.md | +9 −3 | Specified that caught failure records and CLI diagnostics carry the failing statement's exact source line and column on both engines, replacing the former line-only/`.rbc` column-limit language. |
| NATIVE.md | +15 −14 | Updated the native-backend study for `.rbc` format v10, widened instruction records, and shifted source line references. |
| docs/BYTECODE.md | +35 −20 | Documented format v10 (17-byte instruction records with a source column), `LOAD`'s receiver `aux` flag (`SET_PROPERTY_RECEIVER_LOAD`), and the updated `rb dis` output format. |
| docs/PERFORMANCE_HISTORY.md | +63 −0 | Recorded Phase 213 release-mode `scripts/bench_vs_rust.py` timings, hardware profile, same-machine default vs `--interpreter` A/B measurements, reproduction commands, and verification snapshot. |
| bootstrap/compiler.rb | +334 −307 | Taught the self-hosted lexer/parser/codegen to track character-based statement columns (including UTF-8 continuation bytes and BOM handling), carry `col` through every statement node, encode v10 17-byte instructions with columns, and emit the receiver `LOAD` aux flag for `setproperty`; updated `column_after`'s comment to describe character-column accounting for adjacency and emitted absolute columns. |
| src/bytecode/format.rs | +15 −4 | Bumped `FORMAT_VERSION` from 9 to 10, widened `Instruction` from 13 to 17 bytes by adding `column`, and updated encode/decode plus the documentation-pinning test. |
| src/bytecode/opcode.rs | +16 −0 | Defined and documented `SET_PROPERTY_RECEIVER_LOAD` as the `LOAD` aux flag marking a `set OBJECT.field to value` receiver. |
| src/bytecode/mod.rs | +1 −0 | Re-exported `SET_PROPERTY_RECEIVER_LOAD`. |
| src/bytecode/codegen.rs | +258 −166 | Threaded the statement/condition source column through expression and statement compilation into every emitted instruction, marked `SetProperty` receiver loads with `SET_PROPERTY_RECEIVER_LOAD`, and preserved columns on inserted `DROP` instructions. |
| src/bytecode/ir.rs | +14 −6 | Replaced `IrOp::Load(name)` with `IrOp::Load { name, receiver }` and lowered the bytecode receiver flag into it for SSA/IR consumers. |
| src/bytecode/jit.rs | +68 −37 | Honored the receiver flag in the portable evaluator and x86-64 emitter (unbound receiver reads produce `nothing`, unflagged reads still raise `Unknown variable`), and propagated source columns into compiled instruction spans and inlined call sites. |
| src/bytecode/vm.rs | +84 −17 | Added tiered constructors and `new_test_in_with_features`; reported failures through `instruction_span(line, column)` instead of `Span::new(line, 1)`; implemented flagged unbound-receiver `LOAD` semantics; moved the module package-capability guard into effect after `compile_module` so loading a module file is not denied by the module's own capability declaration; entered package scopes under `module_package.package` rather than the import name for both imported and declared modules. |
| src/manifest.rs | +1 −1 | Used the module manifest's declared `name` (falling back to the imported name) as the `PackageCapability` identity so diagnostics and captured function scopes attribute the canonical package. |
| src/interpreter.rs | +9 −3 | Aligned the tree-walking engine's module and declared-module package guards with the bytecode VM by entering `module_package.package`. |
| src/bytecode/disasm.rs | +7 −2 | Printed non-zero `LOAD` aux values and `line:column` source-position comments. |
| src/failure.rs | +6 −8 | Updated the failure-record contract documentation: both engines now report identical label, message, line, and column. |
| src/lib.rs | +226 −48 | Added `Engine`, `--interpreter` parsing for `rb run`, option parsing for `rb test` (`--coverage`, `--interpreter`, optional single path), defaulted CLI and project test execution to the tiered bytecode VM, preserved tree-walker/coverage paths, added the explicit engine-selecting library entry point, shared test-suite options helper, and CLI option unit tests. |
| src/repl/mod.rs | +50 −26 | Updated `.compare` and engine diagnostics documentation/tests to compare exact shared source positions, replaced old divergence tests with agreement tests, and added a comparison-key test detecting a moved failure column. |
| src/testing/harness.rs | +32 −0 | Added selectable test execution engine (default bytecode with OSR), executed test bodies on the tiered VM without coverage, kept coverage collection on the tree-walker, and passed manifest features through `new_test_in_with_features` for both file-rooted and inline (`None`) harness runs. |
| src/testing/mod.rs | +27 −10 | Added shared `run_test_files_with_options` and engine-aware wrappers so coverage and non-coverage suite runs share one harness path. |
| tests/phase_213_default_engine_test.rs | +1128 −0 | Added 27 CLI/library tests for default engine selection and `--interpreter`, output/flush/error/span parity, package imports and sandboxing, receiver-write parity across control flow and IR/JIT paths, missing-module errors, exact runtime/frontend columns, UTF-8/empty/comment-only/malformed/missing-file cases, inline harness feature forwarding, and canonical package attribution when a module's manifest name differs from its import name. |
| tests/bootstrap_selfhost_test.rs | +92 −0 | Added `edge_stage2_utf8_statement_columns_match_stage1`, covering multi-byte UTF-8 before a failing statement both inline and after a newline, asserting stage1/stage2 byte-identical bytecode and identical `rb vm` diagnostics at the exact character column, plus matching exact-column diagnostics from `rb run` and `rb run --interpreter`. |
| tests/package_security_test.rs | +84 −0 | Added regression tests for importing/calling a zero-capability module and for catching an exported module function's capability refusal without creating a file. |
| tests/disasm_cli_test.rs | +38 −0 | Added a test that `rb dis` prints a non-zero `LOAD` receiver aux flag and `line:column`; added `column` to instruction fixtures. |
| tests/spec_conformance_test.rs | +157 −60 | Made the CLI differential harness run `rb run --interpreter` as the exact reference, assert exact columns for default `rb run`, `--interpreter`, `rb compile`, and `rb vm`, reject column drift on any path, and added a CLI differential guard test. |
| tests/common/vm.rs | +33 −162 | Removed `column_exact` and format-limited comparisons; `agrees_with` now compares exact source positions; replaced the convention test with an exact-column test and column-mutation checks. |
| tests/differential_test.rs | +34 −60 | Switched differential checks to exact `agrees_with`; rewrote the corpus column test to require equal columns and detect a moved column on either engine. |
| tests/common/corpus.rs | +0 −1 | Removed the obsolete `column_exact` field from a fixture. |
| tests/common/generator.rs | +2 −3 | Updated a generator comment to describe exact shared positions. |
| tests/common/shrink.rs | +1 −2 | Updated divergence predicate to exact `agrees_with`. |
| tests/bytecode_test.rs | +9 −1 | Updated expected `.rbc` size from `13 * code.len()` to `17 * code.len()` and added `column` to manual instruction fixtures. |
| tests/bytecode_vm_test.rs | +8 −1 | Added `column` to manual instruction fixtures. |
| tests/interpolation_test.rs | +3 −4 | Expected bytecode failure column updated from 1 to the statement column (5), matching the interpreter. |
| tests/might_fail_test.rs | +5 −3 | Updated comparison documentation to include exact columns and added `column` to fixtures. |
| tests/typed_catch_test.rs | +16 −21 | Asserted identical failure-record rendering on both engines and updated the format-version guard to 10. |
| tests/phase_192_native_jit_test.rs | +47 −11 | Updated manual IR fixtures to `IrOp::Load { name, receiver }` and added instruction columns. |
| tests/phase_156_drop_insertion_test.rs | +2 −0 | Added `column: 0` to synthetic instruction fixtures. |
| tests/phase_187_escape_test.rs | +3 −0 | Added `column: 1` to instruction fixtures. |
| tests/phase_188_numeric_specialization_test.rs | +1 −0 | Added `column: 1` to an instruction fixture. |
| tests/phase_191_hot_loop_ir_test.rs | +1 −0 | Added `column: 1` to the instruction test helper. |
| tests/phase_193_osr_deopt_test.rs | +14 −0 | Added `column: 1` to the OSR unsupported-chunk fixture. |
| tests/stdlib_signature_docs_test.rs | +3 −3 | Re-keyed the `finally` SPEC.md block from line 1283 to 1289 after the +6-line docs edit. |
| tests/doc_blocks_runs.txt | +36 −36 | Re-keyed SPEC.md block lines by +6 and README.md block lines by +7 to follow the documentation changes. |
| tests/doc_blocks_fragments.txt | +6 −6 | Re-keyed SPEC.md fragment line numbers by +6. |
| tests/doc_blocks_known_fail.txt | +4 −4 | Re-keyed SPEC.md known-fail line numbers by +6. |

## Tests added
| Test | Edge class covered |
|---|---|
| `run_engine_tests::edge_run_options_default_to_bytecode_and_accept_interpreter` | default engine selection and `--interpreter` parsing |
| `run_engine_tests::edge_run_options_refuse_interpreter_after_file_unless_separated` | flag placement refusal, `--` passthrough, and missing file |
| `run_engine_tests::edge_test_options_default_to_bytecode_and_parse_coverage_and_interpreter` | mixed `rb test` flag ordering and defaults |
| `run_engine_tests::edge_test_options_refuse_unknown_flags_and_extra_paths` | malformed CLI input rejected |
| `repl::tests::...::edge_compare_key_reports_difference_when_one_engine_moves_a_failure` | moved failure column changes comparison key |
| `repl::tests::...::edge_compare_reports_agreement_when_both_engines_place_a_failure_identically` | exact position agreement renders AGREE on both engines |
| `repl::tests::...::edge_engine_specific_failure_names_the_engine_and_exact_column` | each engine names itself and the exact shared column |
| `edge_run_accepts_interpreter_fallback_and_matches_default_output` | default vs `--interpreter` output parity |
| `edge_run_default_and_interpreter_flush_say_and_match_error_span` | pre-failure say flush and identical diagnostics |
| `edge_run_rejects_interpreter_after_file_and_passes_it_after_separator` | flag placement refusal and program argument passthrough |
| `edge_test_default_engine_reports_same_failure_as_interpreter` | failing `rb test` output parity |
| `edge_run_default_engine_resolves_package_imports_and_sandbox` | package import resolution and `--allow-read` write denial |
| `edge_unbound_set_property_is_noop_and_does_not_hide_value_failure` | missing property target no-op, value failure, and ordinary unbound load |
| `edge_run_default_engine_reports_statement_runtime_column` | default bytecode engine and interpreter both report `2:5` |
| `edge_bound_fieldless_receiver_write_matches_interpreter` | field write on bound number/list/text receiver parity |
| `edge_unbound_set_property_noop_in_loop_branch_and_function_bodies` | receiver no-op inside loop, branch, and function body |
| `edge_unbound_set_property_value_expression_markers_still_noop` | `might fail` value expression and nested statement marker |
| `edge_unbound_set_property_rejects_nested_index_targets_and_property_reads` | nested property target, index target, and property-read negatives |
| `edge_bytecode_default_engine_reports_missing_module_as_error` | missing module produces named failure |
| `edge_unbound_statement_starts_are_not_receiver_noops` | unbound non-receiver statement starts still fail like interpreter |
| `edge_unbound_set_property_evaluates_value_expression_forms_then_noops` | index, lambda, boolean, list, record, interpolation, and call value forms |
| `edge_unbound_set_property_requires_explicit_receiver_flag` | unflagged unbound load fails before or beside a flagged receiver |
| `edge_unbound_receiver_load_tiers_through_ir_without_unknown_variable` | flagged receiver survives OSR/IR lowering without deopt or unknown variable |
| `edge_unbound_receiver_load_ir_returns_nothing_on_every_jit_backend` | portable and x86-64 JIT return `nothing` for receiver load |
| `edge_default_engine_frontend_error_column_is_exact` | frontend diagnostic parity and column exactness |
| `edge_default_engine_and_interpreter_agree_on_runtime_failure_span` | runtime failure string/span parity |
| `edge_default_engine_runs_empty_and_unicode_programs` | empty input and Unicode output |
| `edge_default_engine_missing_file_is_a_clean_error` | missing-file IO error path |
| `edge_default_engine_utf8_text_round_trip_matches_interpreter` | UTF-8 round-trip parity |
| `edge_default_engine_rejects_unterminated_unicode_string_identically` | malformed Unicode input failure parity |
| `edge_default_engine_comment_only_program_prints_nothing_like_interpreter` | comment-only input parity |
| `edge_default_engine_rejects_malformed_program_as_error` | malformed input error path |
| `edge_test_harness_inline_root_forwards_selected_features` | inline harness VM enforces selected manifest features through `None` root |
| `edge_stage2_utf8_statement_columns_match_stage1` | bootstrap UTF-8 character columns inline and after newline, bytecode and diagnostic parity across `rb run`, `rb run --interpreter`, and stage1/stage2 `rb vm` |
| `edge_packaged_module_capability_diagnostic_names_package_not_import_name` | packaged module whose manifest package name differs from its import name attributes capability refusal to the manifest package on both engines |
| `edge_module_with_no_capabilities_imports_and_runs_pure_function` | zero-capability module import and pure call |
| `edge_module_capability_refusal_from_exported_function_is_catchable` | catchable exported-function capability refusal with no file written |
| `edge_disasm_prints_a_nonzero_load_receiver_aux_and_column` | disassembler prints receiver aux and `line:column` |
| `edge_cli_differential_pins_exact_column_for_both_engines` | CLI differential rejects column drift on default `rb run`, `--interpreter`, and `rb vm` |
| `edge_both_engines_name_the_exact_statement_column` | exact shared column on both engines and moved-column detection |
| `edge_columns_are_compared_exactly_over_the_corpus` | corpus-wide exact column equality and moved-column visibility |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1135 passed, 0 failed |
| `cargo test --test phase_213_default_engine_test` | 27 passed, 0 failed |
| `cargo test --test package_security_test` | 7 passed, 0 failed |
| `cargo test --test manifest_test` | 148 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_stage2_utf8_statement_columns_match_stage1` | 1 passed, 0 failed (73 filtered out) |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-213"` | pass |

## Invariants touched
- `.rbc` format version bumped from 9 to 10: every instruction record grew from 13 to 17 bytes to carry a 1-based source column; a v9 reader refuses v10 by version rather than decoding shifted records.
- `rb run` and `rb test` now default to `BytecodeVm` with OSR/JIT tiering; `--interpreter` selects the tree-walking fallback, and coverage collection remains on the tree-walker.
- Runtime diagnostics on the default bytecode engine now report the same exact statement line and column as the tree-walking interpreter; frontend lexer/parser/analyzer diagnostics remain column-exact. README, SPEC, `rb --help`, `rb dis`, and the differential/spec/corpus tests pin this contract.
- `set OBJECT.field to value` receiver loads carry the explicit `SET_PROPERTY_RECEIVER_LOAD` aux flag; an unbound receiver evaluates its value then no-ops like the tree-walker in the VM, SSA IR, portable JIT, x86-64 JIT, and self-hosted compiler, while every unflagged `LOAD` still raises `Unknown variable`.
- `bootstrap/compiler.rb` derives source columns in characters (skipping UTF-8 continuation bytes), carries statement columns through parsing/codegen, and emits the same v10 bytes and receiver-load flag as the Rust compiler; stage1/stage2 parity is covered by the new UTF-8 column test.
- Public library `run_source_in_with_profile` keeps its tree-walking behavior; `run_source_in_with_profile_engine` is the explicit engine-selecting entry point used by the CLI.
- Module package capability scope is entered after the module source is read/compiled, matching the tree-walker so a module declaring no capabilities can still be imported while its runtime actions remain sandboxed.

## Known gaps / follow-ups
- Performance follow-ups from the same-machine A/B table remain in `docs/PERFORMANCE_HISTORY.md`: `fib_24` and `list_sum_50k` were slower on the default tiered engine than on `--interpreter` in that release run, though `tight_int_loop` and `call_loop_500k` gained 3.79× and 6.82×.
- Bytecode instruction positions identify the start of the statement they were compiled from (matching the interpreter's statement span), not arbitrary sub-expression columns.
