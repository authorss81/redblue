# Phase 201 — Complete Self-Hosting Bootstrap S4 Verification & Full Parity

## What changed
| File | Lines | What |
|---|---|---|
| `bootstrap/compiler.rb` | +501 −5 (inherited preserved work) | Ports the post-135 language surface into the self-hosted compiler: `when ... matches` arm/pattern/guard parsing, `repeat ... until` post-test loops with `until` line detection, keyword/expression-statement tables, and matching statement dispatch so stage 1 (Rust frontend) and stage 2 (`compiler.rb` compiled by itself) emit byte-identical `.rbc` files. |
| `tests/bootstrap_selfhost_test.rs` | +74 −0 | Adds parity coverage for post-135 features plus failure-path/edge coverage: the inherited `edge_post_135_features_compile_identically_in_stage2` test, plus `edge_post_135_nested_when_inside_repeat_until_compiles_identically`, `edge_post_135_malformed_repeat_and_when_are_refused`, and `edge_post_135_guarded_when_arms_and_repeat_until_compile_identically` in this resumed pass. |
| `phases/phase-201/REPORT.md` | +57 (new file) | Phase report recording the diff, tests, observed gates and edge-case matrix for phase-201. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_post_135_features_compile_identically_in_stage2` | feature parity / singleton and combined post-135 fixtures (`repeat ... until`, `when` literals, patterns, guards) compile byte-identically in stage 2 |
| `edge_post_135_nested_when_inside_repeat_until_compiles_identically` | nesting/coverage — a `when` with literal, guarded and variable patterns nested inside a post-test `repeat ... until` loop compiles byte-identically |
| `edge_post_135_malformed_repeat_and_when_are_refused` | failure assertion / malformed input — `repeat` closed by `end` without `until` and `when` missing `end` are refused by stage 1 (`is_err`) and stage 2 (non-zero, no output file, error message) |
| `edge_post_135_guarded_when_arms_and_repeat_until_compile_identically` | guarded-arm ordering / single-iteration boundary — guarded `when` arms and a single-iteration `repeat ... until` compile byte-identically |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1015 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_post_135_nested_when_inside_repeat_until_compiles_identically` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_post_135_malformed_repeat_and_when_are_refused` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_post_135_features_compile_identically_in_stage2` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_post_135_guarded_when_arms_and_repeat_until_compile_identically` | 1 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-201"` | PREFLIGHT CLEAN |

The full local `cargo test --all-targets` was not run per AGENTS.md section 9; the dispatcher runs the full gate after this phase stops.

## Edge-case matrix
- **empty / zero / nothing** — covered by inherited tests (empty source, comment-only source, empty list/text fixtures in `bootstrap_selfhost_test.rs`); no new behavior 空 case introduced.
- **singleton and boundary** — covered by single-statement and combined post-135 fixtures; the new nested fixture exercises one `when` arm per match kind and one loop body.
- **boundary** — covered by loop termination at `until i is 4` and arm ordering (literal before guarded before variable before `otherwise`).
- **out_of_bounds** — N/A: this phase adds compiler parser/bytecode parity for source constructs, not indexing semantics; existing indexing suites cover bounds.
- **type_mismatch** — N/A: this phase changes source-to-bytecode translation, not runtime type checking; malformed syntax refusal is covered instead.
- **numeric_boundary** — N/A: no numeric arithmetic changes in this phase; inherited parity fixtures use ordinary integer loop bounds only.
- **unicode** — N/A for the added tests: this phase ports control-flow/matching parser constructs, and existing self-host tests cover non-ASCII source byte identity.
- **nesting_recursion** — covered by `edge_post_135_nested_when_inside_repeat_until_compiles_identically` (`when` nested inside `repeat ... until`) and inherited nested parser fixtures.
- **duplicate_missing_keys** — covered by malformed `when` missing `end` refusal; duplicate record-key behavior is runtime/parser covered by existing suites.
- **malformed_input** — covered by `edge_post_135_malformed_repeat_and_when_are_refused` (missing `until` and missing `end`, both stages refuse cleanly with no `.rbc`).
- **resource_limit** — covered by inherited call-depth/block-budget and self-compilation step-budget tests in `bootstrap_selfhost_test.rs`; no new resource-limit logic was added.

## Invariants touched
- No change to `.rb` source extension, grammar outside the already-landed post-135 features, `Value`/`Error` public API, workflows, or `SPEC.md`/`docs/GRAMMAR.md` behavior.
- `bootstrap/compiler.rb` remains the S2 compiler and stage 1 remains the Rust frontend; no Rust-only shim or fast path was added.

## Known gaps / follow-ups
- The full `cargo test --test bootstrap_selfhost_test` suite is heavy (self-compilation/corpus tests); the three new tests and the inherited post-135 test were each run and passed individually, while the dispatcher's post-stop gate is authoritative for the complete run.
- No production Rust code was changed in the resumed pass; the preserved `bootstrap/compiler.rb` implementation is retained as-is because its targeted post-135 parity tests pass.
