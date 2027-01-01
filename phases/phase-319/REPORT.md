# Phase 319 — Complete Decimal stdlib API with explicit rounding modes, quantize & canonical hash/key fix (F-054-02)

## Reproduction

- Before the change, `rb run` on `say decimal.mul(decimal.from_text("1.25"), decimal.from_text("4"))` failed with
  `Runtime("Module 'decimal' has no function 'mul'")`.
- `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` listed F-054-02 as `[OPEN]` for trailing-zero canonical
  keys, and `tests/decimal_complete_test.rs` was added first with failing tests for the missing
  members, explicit rounding modes, `quantize`, BigInt-backed scale, and canonical trailing-zero
  equality/hash/Counter keys.

## What changed

| File | Lines | What |
|---|---|---|
| src/decimal.rs | +561 −35 | Added `RoundingMode` (7 modes), BigInt-backed `wide: Option<BigInt>` mantissa for scales above 18 (up to `MAX_PRECISION = 1000`), canonical Display/Eq/Hash, `rounded_with_mode`, `quantized_with_mode`, `divide_with_mode`, and BigInt-aware arithmetic/comparison helpers. |
| src/runtime.rs | +257 −12 | Wired all 19 `decimal.*` builtins with typed argument validation and descriptive `Error::Runtime` messages for bad modes/places, division and modulo by zero, scale overflow, and mixed decimal/number operands; kept clone/hash handling canonical for non-`Copy` decimals. |
| src/stdlib.rs | +115 −8 | Registered `decimal.sub/mul/div/rem/abs/neg/cmp/min/max/round/floor/ceil/quantize/div_with_mode`, member table entries, signatures, and docs-test coverage rows. |
| src/bigint.rs | +37 −0 | Added `BigInt::from_i128` and `BigInt::to_i128` for the wide decimal mantissa path. |
| src/capability.rs | +14 −0 | Added the new decimal module members to `PURE_BUILTINS` capability metadata. |
| tests/decimal_complete_test.rs | +287 −0 | New 8-test acceptance suite covering all members, rounding boundary vectors, `div_with_mode`/`quantize`, canonical trailing-zero keys, scales above 18, error messages, financial ledger, and tree-walker/bytecode parity. |
| tests/stdlib_module_docs_test.rs | +70 −0 | Added runnable API examples for every new decimal member. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marked **F-054-02** `[RESOLVED]` with canonical Display/hash/equality/record-key verification. |
| SPEC.md | +28 −28 | Documented the complete decimal API, rounding modes, `quantize` BigInt-backed precision, and error behavior. |
| README.md | +8 −1 | Updated the Decimal reference block with every exposed member and mode spelling. |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_decimal_module_exposes_arithmetic_and_comparison_members` | empty/singleton/boundary, all `sub/mul/div/rem/abs/neg/cmp/min/max` members |
| `edge_every_rounding_mode_matches_boundary_vectors` | numeric boundary and tie rules for all 7 modes (`half_even`, `half_up`, `half_down`, `down`, `up`, `floor`, `ceil`) |
| `edge_div_with_mode_and_quantize_use_the_requested_tie_rule` | rounding-mode interaction and fixed-scale trailing zeros |
| `edge_from_text_trailing_zeros_share_display_hash_eq_and_counter_key` | duplicate/equal keys and canonical Display/Eq/Hash/record/Counter keys (`1.50` vs `1.5`) |
| `edge_quantize_supports_bigint_backed_scales_above_eighteen` | precision boundary: scale 25 works, scale 1001 is a descriptive runtime failure |
| `edge_decimal_failures_are_descriptive_runtime_errors` | malformed input, type mismatch, out of bounds, division/modulo by zero, bad places/mode |
| `edge_financial_ledger_has_zero_float_drift` | 10,000 × 0.01 plus tax exact cents, contrast with `0.1 + 0.2 != 0.3` |
| `edge_decimal_module_matches_on_both_engines` | tree-walker and bytecode engines agree on values and failures |

AGENTS.md §3.2 matrix coverage:
- empty: covered (`decimal.sum([])`, empty/zero financial values).
- singleton: covered (`min`/`max` on equal and singleton values, single-digit arithmetic).
- boundary: covered (`MAX_SCALE` 18, `MAX_PRECISION` 1000, 19-places via `quantize`).
- out_of_bounds: covered (places 1001, negative/non-whole places, modulo/division by zero).
- type_mismatch: covered (`decimal.sub("x", ...)`, non-decimal list element in `decimal.sum`).
- numeric_boundary: covered (rounding ties for ± values, tiny scales near 1e-18).
- unicode: N/A — decimal grammar accepts ASCII digits, signs, and radix point only; non-ASCII/malformed text is rejected as malformed input.
- nesting_recursion: N/A — decimal is a flat scalar with no recursive containers or closures.
- duplicate_missing_keys: covered (record/Counter keys built from `1.50` and `1.5` collapse to one key).
- malformed_input: covered (empty text, bad signs/points, bad mode names, non-integer places).
- resource_limit: covered (scale past `MAX_PRECISION` and mantissa range overflow report clean
  `Error::Runtime` instead of panicking).

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1236 passed, 0 failed |
| `cargo test --test decimal_complete_test --test statistics_decimal_test --test stdlib_module_names_test --test stdlib_module_docs_test --test stdlib_signature_docs_test --test doc_blocks_test` | 201 passed, 0 failed (8 + 34 + 24 + 90 + 15 + 30) |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-319"` | PREFLIGHT CLEAN (manifest, report, diff hygiene, test policy all passed; build gates skipped by preflight and verified separately above) |

## Invariants touched

- `Decimal` is now `Clone` rather than `Copy` because the optional BigInt-backed mantissa owns heap data; value layout (`Value` remains one word with `ValueKind::Decimal(Box<Decimal>)`) is unchanged.
- `decimal` text parsing/display canonicalizes trailing fractional zeros (`1.50` displays as `1.5`), equality, hashing, and record/Counter keys agree; `quantize` intentionally preserves the requested fixed scale including trailing zeros.
- Ordinary parse/arithmetic remain bounded at 18 fractional places; `quantize` can hold scales above 18 up to `MAX_PRECISION = 1000` using `BigInt`, and rejects larger requests with a catchable `RuntimeError`.
- Division defaults to 18 places rounded half away from zero; `div_with_mode` selects any of the 7 explicit modes. Division/modulo by zero and mixed decimal/number operators report `RuntimeError`.

## Known gaps / follow-ups

- `context`-based ambient decimal precision was not added because no decimal `context` state exists in the language; precision is requested explicitly per `quantize` call. Revisit only if a separate phase introduces decimal context objects.
- No separate phase-local `FINDINGS.md` was needed; F-054-02 is closed in the master ledger.
