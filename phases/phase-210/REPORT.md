# Phase 210 — AOT Native Machine-Code Backend (`rb build --native`)

## What changed
| File | Lines | What |
|---|---|---|
| `src/bytecode/jit.rs` | +309 −7 | Record absolute-address AOT relocations for every emitted runtime trampoline call and loop-header liveness-root pointer; expose `AotSymbol`, `AotRelocationKind`, `AotRelocation`, `NativeProgram::aot_relocations`, and `load_aot_chunk` (relocates build-time machine code to process addresses and maps it W^X without re-emitting machine code). |
| `src/build.rs` | +394 −11 | Parse `--native`, emit machine code at build time via `compile_chunk`, encode/decode the checksummed `RBAOT001` payload (`chunk + machine code + relocations`), embed it in the native executable trailer, strictly report corrupt AOT payloads, and replay native runtime failures through the bytecode VM for exact diagnostics/exit parity. |
| `src/lib.rs` | +1 −1 | Update `rb build` help text to document `--native`. |
| `scripts/bench_vs_rust.py` | +28 −7 | Build each benchmark with `rb build --native`, run it, verify output parity, and report AOT vs `rb run` and `rustc -O` medians and ratios. |
| `docs/PERFORMANCE_HISTORY.md` | +49 | Append phase-210 hardware profile, AOT benchmark table, fallback explanation, and reproduction commands. |
| `tests/phase_210_aot_native_test.rs` | +338 | 9 integration tests covering AOT parity, emitted machine-code metadata/relocations, fallback, runtime-error parity, flag errors, and corrupt payload checksum/magic rejection. |

## Tests added
| Test | Edge class covered |
|---|---|
| `aot_native_build_runs_integer_loop_and_matches_rb_run` | Happy path: build-time emitted x86-64 integer loop runs standalone with parity |
| `edge_aot_native_direct_call_inlined_matches_rb_run` | Inlined direct call + loop parity |
| `edge_aot_native_float_loop_matches_rb_run` | Unboxed float fast path parity |
| `edge_aot_native_empty_program_is_runnable` | Empty program / zero output boundary |
| `edge_aot_native_unsupported_list_program_falls_back_cleanly` | Runtime bytecode fallback for list construction |
| `edge_aot_native_runtime_error_matches_rb_run` | Asserts division-by-zero failure, message, buffered output, and exit status parity |
| `edge_aot_native_corrupted_payload_reports_an_error` | Asserts corrupt magic and corrupt machine code (checksum) fail instead of running or falling back to CLI |
| `edge_aot_native_flag_conflicts_with_target_and_repeats` | Asserts `--native --target` conflict and repeated `--native` are refused with no artifact |
| `edge_aot_loader_rejects_bad_machine_code_and_relocations` | Asserts empty code, out-of-bounds relocation, and missing live-list block are rejected |
| `build::tests::parse_build_args_accepts_native_flag_and_rejects_repeats` | `--native` parsing and repeated-flag refusal |
| `build::tests::edge_aot_payload_round_trips_and_rejects_malformed_bytes` | Payload round-trip plus truncation, trailing bytes, checksum corruption, bad tag/symbol, out-of-bounds relocation |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1018 passed, 0 failed |
| `cargo test --test phase_210_aot_native_test` | 9 passed, 0 failed |
| `cargo test --test build_target_test` | 23 passed, 0 failed |
| `cargo test --test phase_192_native_jit_test` | 28 passed, 0 failed |
| `cargo test --test phase_209_jit_expansion_test` | 30 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-210"` | PREFLIGHT CLEAN (all diff/report/test-policy checks passed) |
| `scripts/bench_vs_rust.py --runs 3` | tight_int_loop AOT 0.5429 s vs rb 2.4202 s / rust 0.0006 s; call_loop_500k AOT 0.2790 s vs rb 2.8703 s / rust 0.0007 s; table in `docs/PERFORMANCE_HISTORY.md` |

## Invariants touched
- None. Language syntax, `Value`, error variants, and existing `rb build --target` bytecode artifact format are unchanged. `rb build --native` adds the `RBAOT001` payload inside the existing trailer; `--target host` without `--native`/`--target native` keeps the bytecode payload.

## Known gaps / follow-ups
- Native machine code is emitted for the verified x86-64 Unix backend subset only. Programs using unsupported lowering (recursion, list construction, imports, etc.) still build and run via bytecode VM fallback instead of native code.
- Built native executables currently package the `rb` runtime binary plus the AOT payload, so artifact size remains ~31 MB in debug builds.
