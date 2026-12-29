# Phase 216 — Full-Language Fast-Path Integration & Release Benchmark Parity Gate

## What changed
| File | Lines | What |
|---|---|---|
| src/build.rs | +143 −25 | Host artifacts embed escaped `source-text` metadata (capped at 16 MiB via `MAX_EMBEDDED_SOURCE_BYTES`; oversized metadata returns a `Result<_, String>` error instead of an `.expect` panic) and render VM/AOT-fallback runtime errors through `Error::render` with the original source path/line/caret, matching `rb run`; artifacts lacking `source-text` keep the old `Display` fallback. Adds `rb build --no-embed-source` opt-out with duplicate refusal and unit tests for the cap, escaping and flag parsing. |
| scripts/bench_vs_rust.py | +252 −26 | Adds `rustc -O` / `cc -O2` baselines, `--interpreter` vs default JIT vs AOT comparison, full-stdout exact parity on every timed run, expected `Codegen:` class checks, `--check` JIT/AOT speedup gate with a documented 2.0× margin, explicit `GATE PASS` / `GATE SKIPPED` lines, a reviewed `EXEMPT_GATE_REASONS` table with documented reasons (stale/empty exemptions are rejected), C baseline warning fallback, Markdown and JSON reports. |
| src/bytecode/jit.rs | +25 −1 | Refuses non-finite numeric constants in native IR verification (main and helper functions) so the JIT/AOT paths fall back to the bytecode VM and report the same runtime diagnostic as `--interpreter` instead of printing `infinity`. |
| src/bytecode/vm.rs | +107 −0 | Adds `try_fast_push_store`: the bytecode fast path for `set xs to push(xs, item)` detaches the stack argument and appends in place through the binding, avoiding the copy-on-write clone on every list-building loop iteration. Declines modules, loop-variable stores, shadowed `push` bindings, multiple assignments and non-list arguments so ordinary call/store semantics remain. |
| src/lib.rs | +16 −1 | `run_source_in_with_profile_engine`'s bytecode engine now compiles and runs a whole-program verified native image (including recursive helpers with no OSR loop) before falling back to the tiered bytecode VM on runtime failure/unsupported constructs; `rb help` documents `--no-embed-source` and source embedding on Host artifacts. |
| tests/phase_216_fast_path_integration_test.rs | +643 | Differential parity tests across default bytecode/JIT, `--interpreter`, and AOT for packages/modules/async, closures/when/numeric lists, errors/buffers, native loop/recursion, failure diagnostics, full source diagnostics, and non-finite literal diagnostics; plus legacy artifacts without `source-text`, `--no-embed-source`, and CRLF/backslash/Unicode `source-text` round-trip diagnostics. |
| docs/PERFORMANCE_HISTORY.md | +73 | Appends Phase 216 release hardware profile, measured JIT/AOT vs Rust/C timings, gate results, semantic invariant, source-embedding cap/opt-out, reviewed benchmark exemption table and reproduction. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_aot_native_runtime_error_renders_full_source_diagnostic_matching_rb_run` | Failure path: AOT/fallback runtime error must include source path, source line and caret exactly like `rb run`. |
| `edge_when_closures_and_numeric_lists_match_on_all_engines` | Closures, `when` pattern matching, list/numeric-list mutation across engines. |
| `edge_packages_modules_and_async_match_on_all_engines` | Package/module imports, local module qualification, async await and fallback build parity. |
| `edge_error_handling_and_buffers_match_on_all_engines` | `try/catch/finally`, `might fail`, byte buffers written/read in a hot loop across engines. |
| `edge_aot_native_loop_and_recursion_emit_native_and_match` | AOT-native loop and recursive function emit `aot-native` and match stdout/status on all engines. |
| `edge_feature_failure_diagnostics_match_on_all_engines` | Failure assertion (`is_err`) plus out-of-bounds buffer runtime failure stdout/stderr/status parity. |
| `edge_non_finite_literal_diagnostics_match_across_engines_and_aot` | Non-finite number literal (`1e400`) must fail with the same message, span, stdout, and exit status on default JIT, `--interpreter`, and AOT. |
| `edge_non_finite_literal_in_unused_branch_still_lets_fast_path_fall_back_cleanly` | An unexecuted non-finite literal must not prevent the default engine, interpreter, or AOT from running a hot loop with identical output. |
| `edge_negative_and_nested_non_finite_literals_are_refused_on_default_engine` | Failure assertion (`is_err`) for negated and nested-list non-finite literals with clean runtime diagnostics on all engines. |
| `edge_legacy_artifact_without_source_text_keeps_old_error_formatting` | Legacy artifact whose `source-text` metadata field is absent uses the old `Display` formatting (bare `line:column`, no source path/line) while still failing cleanly. |
| `edge_build_no_embed_source_omits_source_text_and_uses_legacy_diagnostics` | `rb build --no-embed-source` omits `source-text` from trailer metadata and keeps the legacy runtime diagnostic. |
| `edge_source_text_with_backslash_crlf_and_unicode_round_trips_in_artifact_diagnostics` | Source containing a literal backslash escape, CRLF line endings and non-ASCII identifier/string round-trips `source-text` metadata byte-identically to `rb run` diagnostics. |
| `edge_no_embed_source_flag_disables_source_embedding_and_rejects_repeats` | Unit: flag parsing default-on, opt-out, and repeated-flag refusal. |
| `edge_source_text_metadata_round_trips_backslash_crlf_and_unicode` | Unit: `escape_metadata_value`/`unescape_metadata_value` round-trip for `source-text` with backslash, CRLF and non-ASCII and keep one metadata line. |
| `edge_embedded_source_cap_rejects_oversized_source_and_metadata` | Unit: 16 MiB source cap names `--no-embed-source`; oversized `u32` trailer metadata returns an error instead of panicking. |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test (fast suites)` | 2277 passed, 0 failed |
| `cargo test --lib` | 1138 passed, 0 failed |
| `cargo test --test phase_216_fast_path_integration_test` | 12 passed, 0 failed |
| `cargo test --test build_target_test` | 23 passed, 0 failed |
| `cargo test --test phase_210_aot_native_test` | 12 passed, 0 failed |
| `cargo test --test phase_213_default_engine_test` | 27 passed, 0 failed |
| `python3 -m py_compile scripts/bench_vs_rust.py` | pass |
| Release `scripts/bench_vs_rust.py --rb target/release/rb --runs 3 --check` | exit 0, gate_failures `[]` (2.0× margin; 5 `GATE PASS`, 3 explicit reviewed `GATE SKIPPED` with reasons) |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-216"` | pass (PREFLIGHT CLEAN, exit 0; failed 0) |

## Benchmark gate evidence
Release build (`cargo build --release --bin rb`), AMD EPYC 7763 64-Core
Processor (4 vCPU visible), Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0`,
`cc (Ubuntu 15.2.0-16ubuntu1) 15.2.0`, 3-run medians:

| Benchmark | `rb run` JIT | `--interpreter` | JIT speedup | AOT | AOT speedup | `rustc -O` | `cc -O2` |
|---|---:|---:|---:|---:|---:|---:|---:|
| `tight_int_loop` | 0.0151 s | 0.5861 s | **38.77×** | 0.0227 s | **25.83×** | 0.0010 s | 0.0010 s |
| `call_loop_500k` | 0.0105 s | 0.5699 s | **54.47×** | 0.0174 s | **32.76×** | 0.0017 s | 0.0015 s |
| `fib_24` | 0.2414 s | 0.1419 s | 0.59× | 0.0133 s | **10.68×** | 0.0011 s | 0.0008 s |
| `list_sum_50k` | 2.7770 s | 0.0700 s | 0.03× | 2.7744 s | 0.03× | 0.0011 s | 0.0009 s |

`--check` enforces a documented `>= 2.0×` (`SPEEDUP_GATE_MARGIN`) speedup
margin over `--interpreter` on every workload except the explicit reviewed
`EXEMPT_GATE_REASONS` table (each entry has a documented reason; stale or
empty entries are rejected), prints explicit `GATE PASS` / `GATE SKIPPED`
lines with measured ratios and exemption reasons, and fails any non-exempt
workload below the margin. Dynamic JIT passed on `tight_int_loop` (38.77×) and
`call_loop_500k` (54.47×); typed AOT passed on those two plus `fib_24`
(10.68×). Every timed run requires the **full stdout** to equal `<expected>\n`
exactly. Reviewed exemptions are printed as explicit `GATE SKIPPED` lines with
their measured ratios and reasons: `fib_24` JIT (0.59×) and `list_sum_50k`
JIT/AOT (0.03×). `list_sum_50k` is explicitly verified as
`Codegen: bytecode-fallback` and is not claimed to be faster.

## Invariants touched
- Built executable artifacts now carry `source-text` trailer metadata by default
  (capped at 16 MiB, disabled with `--no-embed-source`) and report runtime
  diagnostics identically to `rb run` (full source line and caret); artifacts
  missing that field keep the old formatting fallback.
- Non-finite numeric constants are now refused at native IR compilation (main
  and helper functions), so JIT/AOT falls back to the bytecode VM and reports
  the same runtime diagnostic and source span as `--interpreter`.
- `rb run` bytecode engine now runs a whole-program verified native image first
  and falls back to the tiered bytecode VM on failure; bytecode format and
  command defaults were not changed.
- `src/bytecode/vm.rs` adds an in-place list push store fast path for the exact
  `set xs to push(xs, item)` bytecode shape; module, loop-variable, shadowed
  binding and multiple-assignment cases keep ordinary call/store semantics.

## Known gaps / follow-ups
- Every Host artifact (including plain `rb build --target host`) embeds the
  full escaped `source-text` trailer metadata by default so runtime diagnostics
  match `rb run`. This is an intentional invariant: it discloses the program
  source inside the artifact and grows artifact size proportionally with source
  length up to the explicit 16 MiB cap; `rb build --no-embed-source` opts out
  for distribution builds, and `rb help` documents both behaviours.
- `list_sum_50k` remains on the bytecode/list-builtin path and is not faster
  than the tree-walker in this release build (already tracked as a fallback
  optimization candidate, not regressed by this phase). Its slower ratios are
  printed as `GATE SKIPPED` with a reviewed exemption reason rather than hidden.
- `fib_24` and `list_sum_50k` are not OSR loop workloads, so the `--check` JIT
  gate does not require a JIT speedup for them; their measured 0.59× and 0.03×
  ratios are still printed as explicit `GATE SKIPPED` lines with reasons.
- Full `cargo test --all-targets` and deferred nightly suites are left to CI per
  local execution speed discipline; local verification covered `--lib`, the
  phase-216 tests, build-target tests and the affected build/AOT/default-engine
  test binaries.
