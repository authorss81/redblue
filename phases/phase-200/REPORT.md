# Phase 200 — Build Formal Spec Conformance Corpus & Differential Property Suite

## What changed
| File | Lines | What |
|---|---|---|
| `tests/spec_conformance_test.rs` | +4269 (new file) | New integration suite implementing the formal conformance corpus and differential property checks. It defines six categories (`Lexer`, `Parser`, `ControlFlow`, `Stdlib`, `Oop`, `Errors`) combining hand-written curated programs with fixed-enumeration deterministic expansions (no clock, seed, environment, or filesystem walk) for **10,635 total cases** (floor asserted at `>= 10,000`). Every case is executed on both the tree-walking interpreter (`common::vm::tree_walk`) and the bytecode compiler plus VM (`common::vm::bytecode`), with expected stdout or expected failure label/message/source-position checked independently for each engine and engine agreement checked through `Outcome::agrees_within_format_limits` (stdout, returned value, failure label, message, line and format-limited column convention). Position conformance and curated error cases assert the expected failure line and column, while a curated print-then-fail case asserts buffered pre-failure output. The in-process harness clears the configurable interpreter limit variables before running, and CLI children run with a cleared, minimal environment, so results do not depend on the host environment. The suite also drives the real CLI engines `rb run` versus `rb compile` + `rb vm` over every curated case plus a deterministic generated sample per category, comparing normalized stdout, failure title, diagnostic line and column under the same format-limit convention as `tests/common/vm.rs`, curated expected positions, and exit behaviour. A full-corpus frontend/formatter/analyzer check verifies lexer, parser and analyzer stage labels and messages, formatter refusal for `LexerError`/`ParserError`, formatter acceptance and idempotence for frontend-valid programs, while a representative subset re-executes formatted source on both engines to prove semantics are preserved. Deterministic replay checks regenerate every category identically and repeat execution outcomes. Three `edge_*` mismatch guards inject deliberate stdout, value, failure-message, failure-label, failure-line, failure-column and CLI title/line/column/expected-position/stdout divergences and assert the comparators reject them. |

No production source, grammar, workflow, manifest, or documentation-promise file was changed.

## Tests added
| Test | Edge class covered |
|---|---|
| `spec_corpus_meets_case_floor_and_covers_every_category` | empty/completeness — every category is populated, has curated cases, unique case names, non-empty sources, and the combined corpus meets the `>= 10,000` floor (observed 10,635) |
| `lexer_conformance_matches_spec_on_both_engines` | lexer literals, escapes, unicode, BOM/CRLF, comments, trailing commas, interpolation, numeric spellings, operator arithmetic across both engines |
| `parser_conformance_matches_spec_on_both_engines` | precedence, associativity, parentheses, symbol and word comparisons, booleans, grouping, indexing, field access/record assignment, closures, `when matches`, parameter calls across both engines |
| `control_flow_conformance_matches_spec_on_both_engines` | `if`/`else if`/`else`, `unless`, `while`, nested conditionals/loops, range loops with `by`, `repeat N times`, `repeat ... until`, `skip`/`break`, recursion, `try`/`catch`/`finally`, `when` destructuring across both engines |
| `stdlib_conformance_matches_spec_on_both_engines` | text transforms/predicates/split/join/replace, math builtins and numeric boundaries, type predicates, list operations/indexing, `bytes`, `hex`, JSON and CSV parse/stringify round trips across both engines |
| `oop_conformance_matches_spec_on_both_engines` | object defaults, field access/reassignment, methods and parameters, `this` mutation and chaining, inheritance and overriding across two/three levels, nested object declarations, multiple independent objects across both engines |
| `errors_conformance_matches_spec_on_both_engines` | exact `LexerError`, `ParserError`, `AnalyzerError` and `RuntimeError` outcomes: unterminated strings, malformed unicode escapes, missing `end`/`then`, reserved words, incomplete expressions/unclosed lists, unknown variables/functions/modules, out-of-bounds indexes, division/modulo by zero, constant/object redeclaration, invalid stdlib inputs, and asserted source-position progression (exact line and format-limited column on both engines) |
| `cli_run_and_compile_vm_agree_on_differential_sample` | actual `rb run` versus `rb compile` + `rb vm` parity over all curated cases and a deterministic generated sample per category; stdout (including expected empty stdout on failure and a curated print-then-fail case), failure labels/messages, diagnostic line and column, curated expected positions, and compile-stage versus runtime-stage classification |
| `formatter_and_analyzer_are_consistent_across_the_corpus` | full-corpus frontend consistency: lexer/parser/analyzer accepted or refused at the expected stage with expected message, formatter refuses `LexerError`/`ParserError`, formatter succeeds on valid/AnalyzerError/RuntimeError sources, and formatted output is non-empty and idempotent |
| `formatted_programs_preserve_semantics_on_both_engines` | formatter semantic preservation: representative executable sources are formatted and re-run through both engines with the same expected stdout or failure outcome, including AnalyzerError and RuntimeError cases |
| `corpus_generation_and_execution_are_deterministic` | determinism — regenerating every category yields identical case lists and unique names; repeated runs of curated cases produce identical outcomes on both engines |
| `edge_mismatch_guard_detects_output_and_value_divergence` | failure assertion / mismatch guard — mutates stdout and returned value in an otherwise agreeing `Outcome` and asserts the comparator reports `Err`; also asserts a wrong expected stdout is rejected |
| `edge_mismatch_guard_detects_failure_message_label_and_position_divergence` | failure assertion / mismatch guard — mutates failure message, label, line and column and asserts comparisons reject each divergence; negative/edge classes: zero-division failure, wrong expected message, success where failure expected |
| `edge_mismatch_guard_detects_cli_stdout_title_and_position_divergence` | failure assertion / mismatch guard — mutates CLI stdout, failure title, diagnostic line, diagnostic column, curated expected position, and compile/runtime stage classification and asserts the CLI checker rejects each divergence |

## Gates
| Gate | Result |
|---|---|
| `cargo test --lib --bins --test <every tests/*.rs except differential_test, bootstrap_selfhost_test, bootstrap_ship_test>` (the fast-suite selection `rbops/verify.sh` runs; run with `TERM=xterm-256color` to avoid the local shell's pre-existing `TERM=dumb` `repl_color_test` banner assumption) | 4689 passed, 0 failed |
| `cargo test --lib` | 1001 passed, 0 failed |
| `cargo test --test spec_conformance_test` | 28 passed, 0 failed (14 phase-200 tests + 14 `common::vm` self-tests included by the shared harness module) |
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-200"` | PREFLIGHT CLEAN |

`cargo test --all-targets` was not run locally per AGENTS.md section 9; the fast-suite selection above is the same set `rbops/verify.sh` executes apart from the three long-pole suites deferred to CI.

## Edge-case matrix
- **empty / zero / nothing** — covered by curated and generated cases: empty text/list/record, zero repeats, zero ranges, `length("")`, `join([], ...)`, empty CSV/JSON structures, zero-loop bodies and empty failure stdout checks.
- **singleton and boundary** — covered by one-item lists, index `0`, last index, range start/end, `by` step boundaries, list length `1`, and corpus floor checks.
- **out of bounds** — covered by generated index errors (`index == len`, `len+1`, `len+5`, `99`, `1000`) asserting exact `RuntimeError` message and clean failure on both engines.
- **type mismatch** — covered by `is_number/is_text/is_list/is_record` predicates and runtime errors for `1 + "x"`, `"x" + 1`, booleans in arithmetic, `length(nothing)`/`length(number)`, bad split separator and invalid JSON/hex input.
- **type coercion boundaries** — covered by integer and fractional arithmetic, division rendering, modulo by zero, numeric spellings (`1e-3`, negative, fractional) and exact Rust-computed expected values.
- **Unicode and escapes** — covered by emoji/CJK/RTL strings, combining marks, escaped quotes/backslashes/newlines/tabs, valid `\u` escapes, malformed unicode escapes, UTF-8 bytes/hex round trips, BOM and CRLF line endings.
- **nesting and recursion** — covered by nested lists/records, nested object declarations, three-level inheritance chains, nested loops/conditionals, nested function calls and recursive factorial/Fibonacci.
- **duplicate and missing keys** — covered by duplicate constant/object declarations, missing record/module/function/variable names, repeated record keys across generated records, and out-of-range record patterns in `when matches`.
- **malformed input** — covered by unterminated strings, missing `end` for all block openers at varying line offsets, missing `then`, reserved words in variable position, incomplete expressions, unclosed lists and invalid stdlib payloads.
- **resource and state** — covered by repeated object mutations, independent objects, function-local state, error recovery through `catch error`/`finally`, and deterministic replay; no new unbounded loop/recursion behavior was introduced in production code.

## Invariants touched
- None. This phase adds tests only: no change to `.rb` source extension, `Value`/`Error` public API, grammar, interpreter/VM semantics, stdlib behavior or workflows.

## Known gaps / follow-ups
- The real-process CLI differential (`rb run` versus `rb compile` + `rb vm`) runs all curated cases plus a deterministic generated sample per category rather than spawning processes for all 10,635 cases; the full 10,635-case corpus is executed in-process on both engines. Process-spawn cost for every generated case would multiply CI time without adding a new engine comparison path.
- Formatter acceptance, non-emptiness, idempotence and frontend analyzer consistency cover the entire corpus; semantic re-execution of formatted source covers all curated cases plus a deterministic representative slice (every eighth generated case). The deterministic expansion is a fixed enumeration, not a seeded random property generator, so each run produces the same case list by construction.
- The fast-suite local run required `TERM=xterm-256color` because the local shell was set to `TERM=dumb` and the pre-existing `repl_color_test` banner test assumes `TERM=dumb` forces ASCII even with `REDBLUE_ASCII` removed; under `TERM=xterm-256color` the fast suite is green and no production/test code was changed for it.
