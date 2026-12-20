# Phase 172 — Audit & Harden Numeric, Decimal & Temporal Boundary Edge Cases

## Reproduced finding
`math.median` and `math.percentile` averaged their two neighbours as
`a * (1 - w) + b * w` (or `a / 2 + b / 2`), so each term was rounded on its own.
At the bottom of the `f64` range every one of those products rounds to zero:
`5e-324` is the smallest positive `f64`, and halving it underflows. The smallest
command that showed it:

```
$ ./target/debug/rb run target/tmp/repro.rbl
0
0.000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000005
0
```

`median([tiny, tiny])` and `percentile([tiny, tiny], 50)` answered `0` while
`mean([tiny, tiny])` answered `5e-324` — the median and percentile of two equal
values must be that value.

Temporal bounds (`time.format`/`time.unix`/`time.from_unix`) were probed on the
same binary (`time.format(-0.5)` → `1969-12-31 23:59:59`, `time.format(253402300800)`
→ `+10000-01-01 00:00:00`, one second past refused, `2024-02-30` refused) and
already behave correctly; no change was needed there. `src/decimal.rs` was read
and its exact-arithmetic boundaries are already pinned by tests.

## What changed
| File | Lines | What |
|---|---|---|
| src/statistics.rs | +186 −9 | Added `interpolate(low, high, weight)`: returns the endpoint at weight 0 or 1, computes the exact span and fuses its scale into the addition (`span.mul_add(weight, low)`) so a one-ULP subnormal span does not underflow before it meets `low` — adjacent subnormals now round their 1.5-ULP midpoint to the even upper neighbour, and opposite-sign subnormals give positive zero. Only an infinite span (the `[-MAX, MAX]` case) falls back to the fused scaled sum. `median_of` and `percentile_of` now both call it instead of halving/scaling each term separately. `numbers_from` now rejects non-finite inputs up front so every statistic, including odd-length `median` and `mode`, refuses `NaN`/`±Infinity` with the exact `… is not a finite number` runtime error. |
| src/statistics.rs | +144 −4 | Strengthened the three new `#[test]` functions in `statistics::tests`: adjacent-subnormal median/percentile now assert the correctly rounded `1e-323` and the positive-zero opposite-sign midpoint, exact per-input non-finite messages (including odd-length median and correlation's right list), an independent literal reference for the cross-sign quarter rank, and `percentile` rank-path coverage for `NaN`, `+Infinity` and `-Infinity` by message. |
| tests/statistics_decimal_test.rs | +49 −0 | One new differential test driving the same programs through the tree-walking interpreter and the bytecode VM, including adjacent subnormals. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_median_and_percentile_keep_a_subnormal_midpoint_alive | numeric_boundary, singleton: `median` and `percentile` of `[5e-324, 5e-324]` answer `5e-324` (previously `0`), alongside `mean`; adjacent subnormals `[5e-324, 1e-323]` answer the correctly rounded `1e-323`, and `median([-5e-324, 5e-324])` is positive zero |
| edge_median_and_percentile_stay_finite_at_the_extremes | numeric_boundary, boundary: even median of `[f64::MAX, f64::MAX]` and `[f64::MIN, f64::MIN]`, cross-sign `[f64::MIN, f64::MAX]` → `0`, percentile at ranks 0/50/100 of `f64::MAX` and the cross-sign quarter rank checked against the literal `-8.988465674311579e307` |
| edge_statistics_refuse_a_non_finite_value_that_reaches_them | asserts a failure; numeric_boundary, type_mismatch: `NaN`, `+Infinity`, `-Infinity` reaching `mean`, `median` (including odd-length lists), `mode`, `variance`, `standard_deviation`, `percentile`, `correlation` (either list) produce a catchable `Runtime` error with the exact `NaN`/`infinity`/`-infinity is not a finite number` message, never a stored non-finite number |
| edge_percentile_refuses_a_rank_outside_zero_to_one_hundred | asserts a failure; numeric_boundary: ranks `-1`, `101`, `NaN`, `+Infinity` and `-Infinity` all take the rank guard and report `percentile needs a rank from 0 to 100` |
| edge_subnormal_and_extreme_statistics_agree_across_both_engines | both engines: `rb run` and `rb vm` agree on the subnormal/extreme medians, percentiles, mean, decimal conversion, and both refuse the non-finite variance |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test --lib | 867 passed, 0 failed, 0 ignored |
| cargo test --test statistics_decimal_test | 34 passed, 0 failed, 0 ignored |
| rbops/verify.sh | pass |

## Edge-case matrix
- empty — N/A: the change is interpolation between existing elements; empty lists are refused by the unchanged `non_empty` guard and already pinned by `edge_statistics_refuse_an_empty_list`.
- singleton — covered: `[5e-324, 5e-324]` and the even-length boundary; odd-length `[5]` unchanged.
- boundary — covered: `f64::MIN`/`f64::MAX` endpoints and ranks 0/50/100.
- out_of_bounds — N/A: no indexing/slicing path changed.
- type_mismatch — covered: non-finite numbers refused with the `not a finite number` runtime error.
- numeric_boundary — covered: subnormal `5e-324`, `f64::MIN`/`f64::MAX`, `NaN`, `±Infinity`.
- unicode — N/A: no text handling in this change.
- nesting_recursion — N/A: no recursion or nesting in this change.
- duplicate_missing_keys — N/A: no record/list map keys in this change.
- malformed_input — N/A: numeric-only inputs, already parsed before these functions.
- resource_limit — N/A: interpolation is O(1) over the sorted list; `percentile` and `median` already sort, unchanged.

## Invariants touched
- None: `median` and `percentile` answers change only at the subnormal and
  extreme ends of the `f64` range, and only toward the exact value.

## Known gaps / follow-ups
- `src/statistics.rs` `variance_of` still refuses `variance([1e308, -1e308])`
  as non-finite because the true answer `Infinity` is not representable; the
  refusal is deliberate and pinned.
