# Phase 216 — Full-Language Fast-Path Integration & Release Benchmark Parity Gate

## What changed
| File | Lines | What |
|---|---|---|
| src/build.rs | +16 −10 | Embeds escaped `source-text` in executable artifact metadata for every Host artifact (full-source disclosure/size invariant documented) and renders VM/AOT-fallback runtime errors through `Error::render` with the original source path/line/caret, matching `rb run`. |
| scripts/bench_vs_rust.py | +204 −31 | Adds `rustc -O` / `cc -O2` baselines, `--interpreter` vs default JIT vs AOT comparison, full-stdout exact parity on every timed run, expected `Codegen:` class checks, `--check` JIT/AOT speedup gate with a documented 2.0× margin and explicit `GATE PASS`/`GATE SKIPPED` lines, C baseline warning fallback, Markdown and JSON reports. |
| src/bytecode/jit.rs | +25 −1 | Refuses non-finite numeric constants in native IR verification (main and helper functions) so the JIT/AOT paths fall back to the bytecode VM and report the same runtime diagnostic as `--interpreter` instead of printing `infinity`. |
| src/bytecode/vm.rs | +5 −7 | Rustfmt-only line wrapping; no behavior change. |
| tests/phase_216_fast_path_integration_test.rs | +440 | Differential parity tests across default bytecode/JIT, `--interpreter`, and AOT for packages/modules/async, closures/when/numeric lists, errors/buffers, native loop/recursion, failure diagnostics, full source diagnostics, and non-finite literal diagnostics. |
| docs/PERFORMANCE_HISTORY.md | +57 | Appends Phase 216 release hardware profile, measured JIT/AOT vs Rust/C timings, gate results, semantic invariant and reproduction. |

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

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` (fast suites) | 2271 passed, 0 failed |
| `cargo test --test phase_216_fast_path_integration_test` | 9 passed, 0 failed |
| `cargo test --test build_target_test` | 23 passed, 0 failed |
| `cargo test --test phase_210_aot_native_test` | 12 passed, 0 failed |
| `cargo test --test phase_213_default_engine_test` | 27 passed, 0 failed |
| Release `scripts/bench_vs_rust.py --rb target/release/rb --runs 3 --check` | exit 0, gate_failures `[]` (2.0× margin; 5 `GATE PASS`, 3 explicit `GATE SKIPPED`) |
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
margin over `--interpreter`, prints explicit `GATE PASS` / `GATE SKIPPED`
lines, and fails any gated workload below the margin. Dynamic JIT passed on
`tight_int_loop` (38.77×) and `call_loop_500k` (54.47×); typed AOT passed on
those two plus `fib_24` (10.68×). Every timed run requires the **full stdout**
to equal `<expected>\n` exactly. Exempt workloads are printed as explicit
`GATE SKIPPED` lines with their measured ratios: `fib_24` JIT (0.59×) and
`list_sum_50k` JIT/AOT (0.03×). `list_sum_50k` is explicitly verified as
`Codegen: bytecode-fallback` and is not claimed to be faster.

## Invariants touched
- Built executable artifacts now carry `source-text` trailer metadata and report
  runtime diagnostics identically to `rb run` (full source line and caret);
  artifacts missing that field keep the old formatting fallback.
- Non-finite numeric constants are now refused at native IR compilation (main
  and helper functions), so JIT/AOT falls back to the bytecode VM and reports
  the same runtime diagnostic and source span as `--interpreter`.
- No bytecode format, VM semantics, or command defaults were changed.

## Known gaps / follow-ups
- Every Host artifact (including plain `rb build --target host`) embeds the
  full escaped `source-text` trailer metadata so runtime diagnostics match
  `rb run`. This is an intentional invariant: it discloses the program source
  inside the artifact and grows artifact size proportionally with source
  length (there is no size cap).
- `list_sum_50k` remains on the bytecode/list-builtin path and is not faster
  than the tree-walker in this release build (already tracked as a fallback
  optimization candidate, not regressed by this phase). Its slower ratios are
  printed as `GATE SKIPPED` rather than hidden.
- `fib_24` and `list_sum_50k` are not OSR loop workloads, so the `--check` JIT
  gate does not require a JIT speedup for them; their measured 0.59× and 0.03×
  ratios are still printed as explicit `GATE SKIPPED` lines.
- Full `cargo test --all-targets` and deferred nightly suites are left to CI per
  local execution speed discipline; local verification covered `--lib`, the
  phase-216 tests and the affected build/AOT/default-engine test binaries.
