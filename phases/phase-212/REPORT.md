# Phase 212 — OS-Level Window, Pixel Surface, and Non-Blocking Input Events

## What changed
| File | Lines | What |
|---|---|---|
| `src/window.rs` | +842 | New capability-gated `window` module implementing deterministic headless RGBA8 surfaces with `rbos` framebuffer layout parity, opaque serialised window handles, full-frame `present`/`pixels`/`fill`, and bounded non-blocking FIFO input event queues with validated `key_down`/`key_up`/`pointer_move`/`pointer_down`/`pointer_up`/`resize` events. |
| `src/capability.rs` | +57 −5 | Add `Capability::Window` and `Need::Window`, the opt-in `--allow-window` grant (no path), `Sandbox.window`, `check_window`, capability names/aliases, help text, and `NEEDS` rows for all nine `window_*` builtins. |
| `src/stdlib.rs` | +75 | Register `window` in `MODULES`, its nine members in `MODULE_MEMBERS`, the nine `window_*` names in `MODULE_ONLY_BUILTINS`/`BUILTIN_SIGNATURES`/`EFFECTFUL_BUILTINS`, and dispatch `window::builtin` in `resolve_builtin`. |
| `src/lib.rs` | +13 −6 | Declare `pub mod window`, accept `--allow-window` in `rb run`, reject `--allow-window=<path>`, and include the flag in capability help/validation. |
| `src/interpreter.rs` | +3 | Reset the thread-local window registry beside the stream resets. |
| `src/bytecode/vm.rs` | +3 | Reset the thread-local window registry beside the stream resets. |
| `src/repl/mod.rs` | +2 | Reset the thread-local window registry beside the stream resets. |
| `tests/phase_212_window_test.rs` | +712 | 17 integration tests driving the real `rb` binary over headless rendering parity, capability denial/grant, bounds, handle forgery, event validation/FIFO/resize, and tree-walker/bytecode equality. |
| `SPEC.md` | +57 | Document `window` module, capability gate, RGBA8 surface parity, handles, bounds, and event contract. |
| `README.md` | +27 | Document the `### Window` module table and opt-in behaviour. |
| `tests/stdlib_module_names_test.rs` | +15 | Add the `window` documented-module callable row (denied without `--allow-window`). |
| `SURVEY.md` | +38 −37 | Reconcile module/member counts, add the `window` inventory row, and re-anchor shifted `src/stdlib.rs` citations. |
| `tests/doc_blocks_fragments.txt`, `tests/doc_blocks_runs.txt` | +5 −4 | Re-anchor shifted `SPEC.md` fence keys and classify the new running `window` example. |

## Tests added
| Test | Edge class covered |
|---|---|
| `window_without_allow_window_is_a_permission_error` | Capability failure: missing `--allow-window` names the call and flag |
| `edge_a_denied_window_call_with_no_arguments_is_still_a_permission_error` | Capability checked before argument validation for all nine members |
| `edge_allow_read_alone_does_not_grant_window` | Opt-in boundary: another capability flag does not grant window |
| `edge_a_denied_window_call_is_catchable_and_does_not_abort` | Denial is a catchable runtime error, not an abort |
| `edge_allow_window_takes_no_path` | Invalid CLI form `--allow-window=<path>` is refused cleanly |
| `edge_allow_window_after_the_program_path_is_refused` | Misplaced capability flag after file path is refused |
| `allow_window_opens_renders_presents_and_reports_backend` | Happy path: open, size, fill, pixels, present, backend record, close |
| `edge_present_requires_the_full_surface_and_rgba_bytes` | Too short/long pixel list, out-of-range/fractional byte, non-list |
| `edge_fill_requires_four_rgba_bytes` | Wrong RGBA list length, out-of-range byte, non-list |
| `edge_open_refuses_invalid_dimensions_titles_and_surface_size` | Zero/over-max/fractional/wrong-type dimensions, long/wrong-type title, 16 MiB cap, missing argument |
| `edge_open_refuses_beyond_the_live_window_limit` | Resource bound: 65th live window refused |
| `edge_forged_closed_and_wrong_kind_window_handles_are_refused` | Forged serial, unknown id, wrong kind, closed handle reuse, double close, non-record |
| `edge_push_event_validates_and_polls_in_fifo_order` | Empty queue returns `nothing`, FIFO order, all six event kinds normalised |
| `edge_push_event_refuses_malformed_events` | Missing/wrong-type/unknown/empty/overlong fields and invalid resize dimensions |
| `edge_event_queue_is_bounded_and_poll_never_blocks` | 1024-event queue cap enforced; draining 1024 events and empty poll do not block |
| `edge_resize_event_reallocates_and_preserves_the_top_left_pixels` | Resize grow/shrink preserves top-left overlap and zero-fills new pixels |
| `window_surface_and_events_agree_between_the_tree_walker_and_bytecode_vm` | Both engines return identical records/lists for the same window operations |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1130 passed, 0 failed |
| `cargo test --test phase_212_window_test` | 17 passed, 0 failed |
| `cargo test --test capability_test` | 19 passed, 0 failed |
| `cargo test --test stdlib_module_names_test` | 24 passed, 0 failed |
| `cargo test --test stdlib_signature_docs_test` | 15 passed, 0 failed |
| `cargo test --test stdlib_module_docs_test` | 90 passed, 0 failed |
| `cargo test --test stdlib_gap_survey_test` | 6 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test repl_module_completion_test` | 2 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-212"` | PREFLIGHT CLEAN (all diff/report/test-policy checks passed) |

## Invariants touched
- `--allow-window` added as an opt-in capability flag (sandbox engages with any capability flag; `window.*` is denied without this explicit grant even when no sandbox is installed).
- `window` added to `MODULES` and nine module-only `window.<member>` names added to `MODULE_MEMBERS`; `BUILTIN_NAMES` remains unchanged at 196.
- No language grammar, `Value` variants, or existing error variants changed.

## Known gaps / follow-ups
- The implemented backend is deterministic headless RGBA8 (`parity: "rbos-framebuffer"`, `gpu: no`); no native OS window/GUI toolkit is linked in this build, matching the cross-platform headless contract used for CI on Linux and Windows.
