# Phase 317 — Add IANA timezones, monotonic nanosecond clock & sub-second DateTime support (verify F-096-01)

## What changed

Before this phase `to_text(time.from_unix(-0.5))` dropped the fractional part and answered
`1969-12-31 23:59:59`, and `time.in_zone` / `time.to_zone` / `time.offset_seconds` /
`time.is_dst` / `time.zones` / `time.monotonic_ns` / `time.elapsed_ms` did not exist.
After this phase `time.from_unix(-0.5)` is the exact instant
`1969-12-31T23:59:59.500Z` with `500_000_000` nanoseconds, `time.unix` reads it back as
`-0.5`, and the 117 embedded IANA zones resolve their offsets and DST transitions on both
engines.

| File | Lines | What |
|---|---|---|
| src/tz.rs | new (1343) | Embedded sorted IANA zone table (117 names), `Rule` DST calculators for US/EU/Australia/New Zealand/Chile/Egypt, `offset_seconds`, `is_dst`, `local_time`, `utc_time`, `rfc3339_in_zone`, and 12 unit tests including the vendored 2025 offset reference for every embedded zone (Casablanca fixed UTC+1 included) |
| src/runtime.rs | +326 −36 | `instant_for_timestamp` preserves floors and nanosecond remainders with carry; `time.format` and `time.from_unix` share it; `time.format` gained optional timezone argument; `time.monotonic_ns` (native `Instant`, host WASI clock on wasm) and `time.elapsed_ms`; timezone argument parsing, `time.in_zone`, `time.to_zone`, `time.offset_seconds`, `time.is_dst`, `time.zones`; `unknown_zone_error` names the invalid zone |
| src/stdlib.rs | +51 | Registered the seven new `time` module members, builtins, signatures and names (builtin count 199 → 206, member count 211 → 218) |
| src/capability.rs | +7 | Classified the monotonic calls as effectful and the timezone queries as pure |
| src/lib.rs | +1 | Exposed `pub mod tz` |
| src/wasm.rs | +10 | WASI host exposes its monotonic counter to the wasm runtime; wall-clock installation/clearing never touches it |
| src/stdlib.rs, README.md, SPEC.md, SURVEY.md | docs | Documented all seven members in `SPEC.md` and `README.md`, updated the time precision/monotonic/timezone prose, and remapped the documentation-block line registry |
| tests/datetime_tz_test.rs | new | 16 integration tests covering precision, Euclidean pre-epoch division, formatting, required zones, DST transitions, gap refusal, unknown-zone errors, monotonic clocks, argument failures and tree-walker/bytecode parity |
| tests/time_builtin_test.rs | +44 −18 | Updated stale expectations that asserted fractions were dropped; added fractional-format and round-trip assertions; fixed reserved-word variable usage in the touched tests |
| tests/stdlib_module_docs_test.rs | +35 | Added explicit documented-call rows for the seven new builtins |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | 2 | Marked `F-096-01` `[RESOLVED]` with the observed pre-epoch result |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt | mappings | Remapped SPEC.md opening-fence lines after the new time examples (verified exact match with `doc_blocks_test`) |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_time_from_unix_preserves_pre_epoch_nanoseconds` (tests/datetime_tz_test.rs) | pre-epoch boundary, exact nanoseconds, `time.unix` round-trip |
| `edge_time_from_unix_uses_euclidean_division_before_the_epoch` | `-0.5`, `-0.001`, `-1.9`, `-0.0`, positive sub-second, carry and round-trip |
| `edge_time_format_keeps_the_nanosecond_fraction_it_names` | fractional layout, whole-second layout, date value and numeric input |
| `time_in_zone_resolves_the_required_zones_at_fixed_instants` | UTC, America/New_York, Europe/Berlin, Asia/Tokyo, both argument orders, text/date/number instants, optional format |
| `edge_time_zone_dst_spring_forward_and_fall_back` | US and EU spring-forward and fall-back instants, offsets, `is_dst` |
| `edge_time_to_zone_reads_local_wall_clock_and_refuses_the_gap` | local-to-UTC inverse, ambiguous fall-back earlier reading, spring gap refused with zone and local time |
| `edge_unknown_timezone_errors_name_the_invalid_zone` | unknown zone in every timezone builtin and both both-text argument orders (including bad instant paired with bad zone, proving the zone is named first); catchable `Runtime` error naming the zone |
| `time_zones_lists_the_embedded_iana_names_sorted` | list contents, sorted ordering, required zones, both engines |
| `edge_monotonic_clocks_never_go_backwards_and_refuse_bad_arguments` | monotonic non-decreasing, sleep progress, `elapsed_ms` forms, bad arity/type/negative/non-finite/`1e300` out-of-u64-range errors |
| `edge_monotonic_clock_is_independent_of_wall_clock_adjustments` | `HostClock` and WASI C-ABI wall-clock forwards/backwards/clear changes do not move monotonic time; host monotonic advance is observed |
| `edge_time_builtin_argument_and_boundary_errors_are_catchable` | wrong types, missing/extra arguments, `1e300`, `-1e300`, window top and fractional window edge, language-level catch |
| `edge_the_tree_walker_and_bytecode_agree_on_datetime_timezone_features` | full feature surface compared across both engines |
| `edge_time_format_with_zone_localizes_date_values_as_utc_instants` | date-value instant localization and fractional formatting in a zone |
| `edge_timezone_queries_refuse_bad_arguments` | wrong argument types, malformed instant text and explicit-offset refusal on both engines (`is_err`) |
| `edge_casablanca_is_embedded_as_a_fixed_utc_plus_one_zone` | fixed UTC+1 offset and never-DST for the vendored Casablanca entry |
| `tz::tests::*` (12 unit tests in src/tz.rs) | US/EU/Egypt/southern-hemisphere transitions, Chatham quarter-hour and Casablanca fixed UTC+1, fixed and half-hour zones, unknown zone, gap and ambiguity, RFC 3339 nanoseconds/offset, weekday helper bounds and the vendored 2025 offset reference for every embedded zone |

Existing tests were not deleted, ignored, re-scoped or weakened. `tests/time_builtin_test.rs`
expectations were updated because they asserted the old fraction-dropping behavior that this
phase replaces.

### Edge-case matrix

| Row | Coverage |
|---|---|
| empty | Covered: empty timezone name and empty argument lists are refused in `edge_unknown_timezone_errors_name_the_invalid_zone` / `edge_time_builtin_argument_and_boundary_errors_are_catchable`; empty layout parsing remains covered by existing time tests |
| singleton | Covered: single instant `0`, single zone lookup, single-millisecond host advance, and one-argument `time.elapsed_ms` |
| boundary | Covered: epoch `-0.0`, pre-epoch `-0.5`/`-0.001`/`-1.9`, positive window top `253402300800`, DST transition second boundaries |
| out_of_bounds | Covered: past-window timestamps `1e300`/`-1e300`/`253402300800.5`, final-second fraction refused, nonexistent local gap refused; no index operation exists in this surface |
| type_mismatch | Covered: text where number expected, list where instant expected, number where zone text expected, non-text format |
| numeric_boundary | Covered: `-0.0`, `-0.5`, `-1.9`, `0.123456789`, `253402300800` and `253402300800.5`, `1e300`, negative/non-finite/out-of-`u64`-range elapsed readings (including `1e300`); existing time tests cover NaN/infinity and leap seconds |
| unicode | Covered: non-ASCII invalid zone name (with surrounding spaces) is refused and named; existing test suite covers Unicode text formatting/parsing |
| nesting_recursion | N/A: this phase adds no recursive data-structure operation; timezone table lookup is a flat slice search and DST rules are fixed-shape calculations |
| duplicate_missing_keys | Covered by existing record-field tests; new builtins return no records except unchanged `time.now()`; duplicate/unknown zone specifiers have no key lookup |
| malformed_input | Covered: malformed instant text, wrong zone text, out-of-range arguments, and invalid layouts on the timezone format argument; existing `time_builtin_test` covers malformed ISO timestamps |
| resource_limit | Covered: the WASI host monotonic advance checks overflow and returns an error rather than panicking; timestamp window checks prevent `SystemTime`/`chrono` overflow panics; `time.sleep` limit remains covered by existing tests |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1236 passed, 0 failed, 0 ignored |
| cargo test --test datetime_tz_test | 16 passed, 0 failed, 0 ignored |
| cargo test --test time_builtin_test | 64 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_module_names_test | 24 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_signature_docs_test | 15 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_gap_survey_test | 9 passed, 0 failed, 0 ignored |
| cargo test --test doc_blocks_test | 30 passed, 0 failed, 0 ignored |
| cargo test --test wasm_test | 64 passed, 0 failed, 0 ignored |
| cargo test --all-targets | not run locally (heavy/differential/self-host suites are deferred to CI per AGENTS.md local-execution speed discipline) |

## Invariants touched

- Added builtins and module members only; existing `Value` variants, error variants,
  `.rb`/`.rbl` source handling and parser grammar are unchanged.
- `time.from_unix` and `time.format` now preserve sub-second precision instead of discarding it;
  layouts without a fraction still print whole seconds.
- `time.monotonic_ns` and `time.elapsed_ms` are non-decreasing and independent of wall-clock changes;
  on wasm32 the monotonic reading is the WASI host's monotonic counter. Readings are `f64`
  numbers, exact to `2^53` ns (~104 days), and `time.elapsed_ms` refuses negative, non-finite
  or larger-than-`u64` readings; `time.format` validates its zone before reading its instant.

## Known gaps / follow-ups

- The embedded timezone table covers 117 common IANA zones with current/recent DST rule families;
  it is not the full historical IANA tzdata database (historical pre-1970 offsets and rare rule
  changes are simplified). Adding full historical tzdata would require vendoring a generated table.
- Full `cargo test --all-targets`, docs and example sweeps are left to CI per the phase's
  local-execution discipline; the targeted suites above and preflight gate were run locally.
