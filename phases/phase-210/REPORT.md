# Phase 210 — AOT Native Machine-Code Backend (`rb build --native`)

## What changed
| File | Lines | What |
|---|---|---|
| `src/bytecode/jit.rs` | +309 −7 | Record absolute-address AOT relocations for every emitted runtime trampoline call and loop-header liveness-root pointer; expose `AotSymbol`, `AotRelocationKind`, `AotRelocation`, `NativeProgram::aot_relocations`, and `load_aot_chunk` (relocates build-time machine code to process addresses and maps it W^X without re-emitting machine code); reject oversized AOT code before relocation. |
| `src/build.rs` | +394 −11 | Parse `--native`, emit machine code at build time via `compile_chunk`, encode/decode the checksummed `RBAOT001` payload (`chunk + machine code + relocations`), embed it in the native executable trailer, strictly report corrupt AOT payloads, classify emit/run outcomes through pure helpers (`classify_aot_emit`, `classify_native_run`) so only unsupported-subset/fallback cases fall back while `InvalidIr`/`TooLarge`/`Memory` emitter and loader errors are surfaced, and replay only genuine native runtime failures/traps through the bytecode VM. |
| `src/lib.rs` | +1 −1 | Update `rb build` help text to document `--native`. |
| `scripts/bench_vs_rust.py` | +28 −7 | Build each benchmark with `rb build --native`, run it, verify output parity, and report AOT vs `rb run` and `rustc -O` medians and ratios. |
| `docs/PERFORMANCE_HISTORY.md` | +49 | Append phase-210 hardware profile, AOT benchmark table, fallback explanation, and reproduction commands. |
| `tests/phase_210_aot_native_test.rs` | +430 | 12 integration tests covering AOT parity, emitted machine-code metadata/relocations, live-list relocation success and float-slot recycling, fallback, runtime-error parity, flag errors, alias payload identity, and corrupt payload checksum/magic rejection. |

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
| `aot_native_loaded_program_run_returns_ok_with_expected_output` | Asserts loaded AOT `program.run` returns `Ok` with expected output rather than a masked VM replay |
| `edge_aot_native_recycles_dynamic_float_slots_in_a_loop` | Fresh-process AOT float loop past the slot cap exercises relocated root lists and matches `rb run` |
| `edge_target_native_and_host_aliases_emit_identical_bytecode_payloads` | Pins `--target native` and `--target host` to identical plain-bytecode payloads |
| `edge_aot_loader_rejects_bad_machine_code_and_relocations` | Asserts empty code, out-of-bounds relocation, and missing live-list block are rejected |
| `bytecode::jit::tests::edge_aot_live_list_relocation_patches_loaded_root_pointer` | Asserts the patched LiveList immediate equals this process's root-list pointer |
| `bytecode::jit::tests::edge_aot_live_list_relocation_recycles_dynamic_float_slots` | Loaded AOT loop allocates past the float-slot cap and recycles successfully |
| `bytecode::jit::tests::edge_aot_load_rejects_oversized_machine_code_before_relocating` | Oversized AOT code returns `TooLarge` before relocation runs |
| `build::tests::parse_build_args_accepts_native_flag_and_rejects_repeats` | `--native` parsing and repeated-flag refusal |
| `build::tests::edge_aot_payload_round_trips_and_rejects_malformed_bytes` | Payload round-trip plus truncation, trailing bytes, checksum corruption, bad tag/symbol, out-of-bounds relocation |
| `build::tests::classify_aot_emit_falls_back_only_on_unsupported_subset_errors` | Asserts unsupported opcode/operation/platform fall back while `InvalidIr`, `TooLarge`, and `Memory` are propagated as build errors |
| `build::tests::classify_aot_emit_emits_compiled_machine_code` | Asserts a native-subset program emits non-empty machine code |
| `build::tests::classify_native_run_surfaces_loader_errors_and_replays_user_failures` | Asserts `Ok` emits output, `Runtime`/`Trap` replay on the VM, and loader/emitter failures are surfaced |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1130 passed, 0 failed |
| `cargo test --test phase_210_aot_native_test` | 12 passed, 0 failed |
| `cargo test --test build_target_test` | 23 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-210"` | PREFLIGHT CLEAN (all diff/report/test-policy checks passed) |

## Invariants touched
- None. Language syntax, `Value`, error variants, and existing `rb build --target` bytecode artifact format are unchanged. `rb build --native` adds the `RBAOT001` payload inside the existing trailer; `--target host` and `--target native` remain aliases emitting the same plain-bytecode payload.

## Known gaps / follow-ups
- Native machine code is emitted for the verified x86-64 Unix backend subset only. Programs using unsupported lowering (recursion, list construction, imports, etc.) still build and run via bytecode VM fallback instead of native code.
- Built native executables currently package the `rb` runtime binary plus the AOT payload, so artifact size remains ~31 MB in debug builds.
