# Phase 179 — Add Explicit Arbitrary-Precision `BigInt`

## What changed
| File | Lines | What |
|---|---|---|
| src/bigint.rs | +506 −0 | New `BigInt` type: sign plus little-endian base-`10^9` limbs; checked decimal parsing/display, `from_i64`, finite-whole `from_f64`, limb-based `to_f64`, `abs`, negation, add/sub/mul with a 1,000-limb magnitude cap (`Error::Limit`), truncating quotient/remainder with zero-divisor errors, comparison, and unit tests |
| src/value.rs | +18 −0 | Registered `ValueKind::BigInt(Box<BigInt>)` with display, `type_name` `bigint`, truthiness, equality, and exact whole-number BigInt/Number equality |
| src/runtime.rs | +310 −0 | Added exact BigInt `+ - * / %`, unary `-`, comparisons/equality/membership, same-kind sorting, limb-based hashing consistent with equal whole numbers, JSON number output, the five `bigint` calls, magnitude-cap `Error::Limit` mapping, and checked mixed Number promotion/refusals |
| src/stdlib.rs | +41 −4 | Registered the `bigint` module and its five members/calls/signatures; extended `abs`, `floor`, `ceil`, `round` to preserve BigInt |
| src/capability.rs | +5 −0 | Declared all five BigInt builtins pure for capability auditing |
| src/repl/weight.rs | +3 −0 | Accounted for BigInt values in REPL memory weight |
| src/testing/runner.rs | +1 −0 | Mapped `ValueKind::BigInt` in test type assertions |
| tests/common/vm.rs | +1 −0 | Rendered `BigInt` deterministically in cross-engine typed values |
| src/lib.rs | +1 −0 | Exported `pub mod bigint` |
| tests/bigint_test.rs | +359 −0 | Six integration tests exercising both tree-walking and bytecode engines |
| src/bytecode/format.rs | +6 −6 | Updated the `NATIVE.md` variant-count check from twelve to thirteen `ValueKind` variants |
| NATIVE.md | +4 −4 | Updated ValueKind variant count and shifted `src/value.rs` line citations |
| SPEC.md | +54 −5 | Documented `bigint` semantics, promotion/refusal rules, and an executable example block |
| README.md | +19 −1 | Documented the BigInt module and its boundary/refusal rules |
| SURVEY.md | +37 −36 | Updated builtin/module/member counts (188→193, 26→27, 194→199), inventory row, and shifted citations |
| tests/doc_blocks_runs.txt | +19 −18 | Classified the new `SPEC.md:1671` example as RUNS and shifted later block anchors |
| tests/doc_blocks_fragments.txt | +2 −2 | Shifted SPEC anchor after inserted example |
| tests/doc_blocks_known_fail.txt | +2 −2 | Shifted SPEC anchors after inserted example |
| tests/stdlib_module_docs_test.rs | +25 −0 | Added executable documentation examples for all five BigInt calls |
| tests/stdlib_module_names_test.rs | +5 −0 | Added a working executable example for the `bigint` module |

## Tests added
| Test | Edge class covered |
|---|---|
| src/bigint.rs::edge_parse_and_display_round_trip_boundaries | empty/zero, singleton, numeric boundary, base-limb boundaries, negative values |
| src/bigint.rs::arithmetic_and_division_match_hand_computed_values | boundary `2^53 + 1`, negative truncating division/remainder, multiplication |
| src/bigint.rs::edge_results_past_the_limb_cap_are_refused | failure assertion for addition, multiplication and parsing past the magnitude cap |
| src/bigint.rs::edge_division_and_modulo_by_zero_are_refused | failure assertion for both zero-divisor operations |
| tests/bigint_test.rs::bigint_parses_and_adds_past_two_to_the_fifty_three | boundary beyond `2^53`, exact addition/subtraction, result type, `type_of` |
| tests/bigint_test.rs::edge_bigint_factorial_of_fifty_is_exact_on_both_engines | exact 50! across walker and bytecode; comparisons against small numbers |
| tests/bigint_test.rs::edge_bigint_division_and_modulo_by_zero_fail_cleanly | zero divisor raises catchable `RuntimeError` on both engines; truncating negatives; number-left mixed division/modulo |
| tests/bigint_test.rs::edge_bigint_parsing_and_conversion_refuse_bad_input | malformed text, fractions, wrong types, non-BigInt arguments, missing arguments, unicode rejection |
| tests/bigint_test.rs::edge_bigint_zero_one_negatives_and_mixed_boundaries | zero/one, signs, i64 boundaries, large multiplication/division/modulo, number-left mixed division/modulo, fractional comparison, mixed whole-number equality/membership/grouping, lossy/overflow `to_number`, sorting |
| tests/bigint_test.rs::edge_bigint_magnitude_growth_is_refused_on_both_engines | repeated squaring, addition and parsing past the documented 9,000-digit cap fail cleanly with `Error::Limit` on both engines |

Edge-case matrix:
- empty — covered by `bigint.from_text("")`/whitespace refusal and zero/empty-list grouping cases.
- singleton — covered by one-element parse/arithmetic and singleton list equality/membership.
- boundary — covered by `2^53 ± 1`, `i64::MIN/MAX`, base-`10^9` limb limits, and 38-digit multiplication.
- out_of_bounds — N/A: the BigInt API exposes no indexing or slicing operation.
- type_mismatch — covered by non-text/non-number/non-BigInt arguments and mixed fractional/text arithmetic refusals.
- numeric_boundary — covered by `2^53` precision, i64 extremes, exact factorial of 50, `to_number` rounding, and overflow refusal.
- unicode — covered by rejecting non-ASCII digit text such as `"很久"`; integer text is ASCII-only by contract.
- nesting_recursion — BigInt parsing/arithmetic are iterative; value-layer nesting is covered by list equality, membership, and `groupby` with BigInt/Number keys.
- duplicate_missing_keys — N/A: BigInt has no record/key representation; missing function arguments are rejected by every `bigint` call.
- malformed_input — covered by empty text, lone signs, decimals, exponents, trailing letters, unicode digits, fractions, infinities, wrong types, and missing arguments.
- resource_limit — covered by the documented 1,000-limb (9,000-digit) magnitude cap: parsing, addition and multiplication past it return `Error::Limit("The bigint is too large")`, so repeated squaring cannot exhaust the host; `to_number` refuses values outside finite `f64` range, and VM step/output guards remain in place.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 884 passed, 0 failed |
| cargo test --test bigint_test | 6 passed, 0 failed |
| cargo test --test capability_test | 19 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test statistics_decimal_test | 34 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 24 passed, 0 failed |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed |
| cargo test --test stdlib_profile_test | 19 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-179" | PASS — PREFLIGHT CLEAN (diff-based checks only; no build run) |

## Invariants touched
- Additive `ValueKind::BigInt` variant and explicit `bigint` module; existing `number` literal/f64 behavior is unchanged. No grammar or source-extension changes.
- `bigint` arithmetic is exact and iterative, bounded by a documented 1,000-limb magnitude cap that fails with `Error::Limit`; mixed fraction/non-finite Number promotion is refused with catchable `RuntimeError`.
- Whole-number BigInt/Number equality, membership, hashing, and grouping agree; fractional comparisons are exact and never round the BigInt through `f64`.
- BigInt `abs`/`floor`/`ceil`/`round` preserve the BigInt kind; JSON emits an exact decimal number token.

## Known gaps / follow-ups
- None. BigInt is opt-in through the `bigint` module rather than a new literal suffix or implicit promotion of `number` literals.
