# Phase 165 — WASI 0.2 Host Runtime Adapter & Module Export Bridge

## Reproduced finding
Before this change `grep -rn "wasi\|Wasi\|WASI" src tests docs wasm Cargo.toml`
matched only `docs/FUTURE_ROADMAP_AND_DEFERRED.md`; `src/wasm.rs` had the
playground's `rb_*` pointer/length ABI and the `rb_set_clock` shim, but no
structured WASI 0.2 stdio, clock or filesystem binding, no bounds-checked
linear-memory window and no named `WasmError` to carry a washed-out length,
invalid offset or capability refusal across the host boundary.

## What changed
| File | Lines | What |
|---|---|---|
| src/capability.rs | +74 −30 | Structured `PathRefusal` (`Denied`, `Rejected(String)`, `Outside(String)`) and `Sandbox::check_read_call_refusal`/`check_write_call_refusal` so an adapter can keep the scoped-grant path-rule explanation (the `..` guard, an unresolvable spelling, or a real path that cannot be resolved) instead of flattening it into a missing capability; `require_path` delegates to the same structured check so existing `check_*_call` rendering is unchanged. |
| src/wasm.rs | +1287 | `WASI_VERSION`, `MAX_HOST_SLICE_BYTES`, `WALL_CLOCK_BYTES`; named `WasmError` (`BufferTooLarge`, `OutputTooLarge`, `FileTooLarge`, `MemoryOutOfBounds`, `OffsetOverflow`, `BufferTooSmall`, `CapabilityDenied`, `PathRefused`, `InvalidClock`, `NoClock`, `ClockOverflow`, `Io`) with `Display`, `Error`, canonical WASI `wasi_code()`; `HostMemory` bounds-checked linear-memory window with zero-length-at-end boundary, pre-validated writes and `read_u32`; `HostStdio` stdin/stdout/stderr adapter with a cumulative per-stream `MAX_OUTPUT_BYTES` bound; `WallClock` (`datetime` seconds/nanos LE record with canonical padding) and `HostClock` (wall time validation, monotonic counter with overflow check); `HostFs` with explicit per-instance `Sandbox` capability checks routed through the structured refusal (a scoped-grant `..` path keeps the full `PathRefused` explanation) and bounded `crate::vfs::read_bytes_bounded` (`Read::take(capacity + 1)` on native) plus `BufferTooSmall`/`FileTooLarge` instead of truncation or unbounded allocation; composite `WasiHost`; exported C ABI `rb_wasi_version_ptr`/`rb_wasi_version_len`, the new `rb_bridge_error`, and the `rb_wasi_*` shim set (`rb_wasi_reset`, `rb_wasi_grant`, `rb_wasi_set_stdin`, `rb_wasi_stdout_len`/`rb_wasi_stderr_len`/`rb_wasi_stdin_remaining`, `rb_wasi_read_stdout`/`rb_wasi_read_stderr`, `rb_wasi_write_stdout`/`rb_wasi_write_stderr`, `rb_wasi_read_stdin`, `rb_wasi_set_wall_clock`/`rb_wasi_clear_wall_clock`/`rb_wasi_write_wall_time`/`rb_wasi_write_monotonic`/`rb_wasi_advance_monotonic`, `rb_wasi_fs_read`/`rb_wasi_fs_write`) over one process-global `WasiHost` behind `run_lock`. The new `rb_bridge_error` (and every new shim pointer argument) refuses a null pointer for every length/capacity and lengths past `MAX_HOST_SLICE_BYTES` before constructing a slice; a non-null zero-length pointer is an empty region, and `host_window` builds that empty region from a dangling non-null pointer rather than a promoted `&mut []`. |
| src/vfs.rs | +66 −3 | `read_bytes_bounded(path, limit)` on both native (`metadata().is_file()` before opening, then `Read::take(limit + 1)`, so a FIFO, device, socket or directory is a clean `InvalidInput` instead of a blocking open or an unbounded allocation) and the in-memory filesystem twin, re-exported per target. |
| tests/wasm_test.rs | +1439 | Eighteen integration tests: one integrated host wrapper round trip and seventeen `edge_*` tests covering zero-length slices, oversized lengths/invalid offsets/partial-write refusal, cumulative stdout/stderr limits, capability denial inside the host, the scoped-grant `..` refusal preserving its actionable explanation, invalid/missing clocks, short buffers/missing files/unicode round trip, stdin cursor and slice preservation, fs/clock bad-range refusals, the ABI error-channel bridge, bounded fs reads on oversized and non-regular files, the in-memory bounded-read twin, the `rb_wasi_*` shim set (success and refusal paths, including oversized stdin, null pointers at zero length, an out-of-window fs write and the memory-window bound), clock clearing/memory word reads/error display, and the exported WASI version and C ABI error bridge. |

The existing `rb_*` ABI and `rb_set_clock` behaviour are unchanged; the new
adapters are additive. `HostFs` is deny-by-default because it holds an explicit
`Sandbox::new()` rather than the CLI's compatibility mode.

## Tests added
| Test | Edge class covered |
|---|---|
| wasi_host_binds_stdio_clock_and_fs_adapters | success path binding stdio, clock and fs adapters together |
| edge_zero_length_slices_are_accepted_only_inside_memory | empty and boundary: zero-length at start/end valid, past end refused; zero-length stdin read consumes nothing; empty file round trip |
| edge_oversized_lengths_and_invalid_offsets_fail_with_named_wasm_errors | resource_limit, out_of_bounds, boundary: `BufferTooLarge` for slice/write/stdout, `MemoryOutOfBounds` without partial writes, `wasi_code()` mapping |
| edge_repeated_stdout_and_stderr_writes_past_the_limit_keep_what_fitted | resource_limit, boundary: exactly the output limit fits each stream, the next write is `OutputTooLarge` and leaves what fitted intact |
| edge_capability_denial_inside_the_wasm_host_refuses_read_and_write | asserts a failure: denied read/write with empty sandbox, file untouched, scoped grant refuses outside path and allows inside |
| edge_scoped_grant_refuses_parent_dir_with_actionable_reason | asserts a failure: a `..` path under a read/write scoped grant is `PathRefused` (`wasi_code() == "access"`) with the `never accepts a '..' segment` explanation and `name the file inside the granted directory` hint, not a missing-capability message; refused read leaves guest memory untouched and refused write leaves the target file intact |
| edge_invalid_clock_values_and_a_missing_wall_clock_are_named_errors | numeric_boundary: NaN/±Infinity/negative refused, nanos boundary, epoch zero, `NoClock`, `u64::MAX` monotonic overflow |
| edge_short_guest_buffers_and_missing_files_map_to_named_wasm_errors | asserts a failure: `BufferTooSmall` leaves memory untouched, missing file `Io`, unicode path/content round trip |
| edge_stdin_read_consumes_once_and_leaves_the_rest_of_the_slice_alone | singleton through partial read; only returned bytes written, exhausted stdin zero, out-of-bounds zero-length read |
| edge_fs_and_clock_bindings_refuse_bad_ranges_without_touching_state | asserts a failure: `HostFs::write_from`/`read_into` refuse oversized and out-of-bounds ranges with `BufferTooLarge`/`MemoryOutOfBounds` leaving file and guest memory untouched; `HostClock::write_wall_time` refuses an out-of-bounds pointer leaving memory and installed clock untouched |
| edge_bridge_error_writes_the_message_to_the_exported_channel | asserts a failure: `bridge_error` returns `-1`, writes message to `rb_read_error`, keeps output written before the refusal, code mapping |
| edge_bounded_fs_reads_refuse_oversized_files_without_reading_them_all | resource_limit, out_of_bounds: `read_into` on a 64-byte file into 8 bytes and on a >4 MiB file into 8 bytes both report `needed: 9` (bounded read stops one byte past capacity) and leave memory untouched; `HostFs::read` on a `MAX_HOST_SLICE_BYTES + 1` file returns `FileTooLarge` with `file-too-large` |
| edge_bounded_fs_reads_refuse_non_regular_files_without_opening_them | malformed_input, resource_limit: `HostFs::read` on a directory is a named `WasmError::Io` whose message says the path is not a regular file, and `vfs::read_bytes_bounded` refuses it too — a FIFO/device/directory cannot block or stream forever |
| edge_memory_bounded_reads_stop_one_byte_past_the_limit | boundary, empty: the in-memory twin returns exactly `limit + 1` bytes for a file one byte past the limit, the whole file at exactly the limit, zero bytes for an empty file, and an error for a missing one |
| wasi_c_abi_shims_drive_stdio_clock_and_fs | success path for the exported shims: reset/grant, stdin cursor, stdout/stderr capture and copy-out, wall-clock `datetime` record, monotonic advance, and a filesystem write/read round trip |
| edge_wasi_c_abi_shims_refuse_denied_and_oversized_calls | asserts a failure: empty-sandbox read names the denied capability, oversized host flag/stdin strings are refused before they are read, null pointers are refused at zero length/capacity as well as non-zero (unified family rule), a memory window past `MAX_HOST_SLICE_BYTES` is refused, out-of-window guest stdout and fs writes name the range (the fs write creates no file), a NaN wall clock is refused, and a negative window length is refused |
| edge_clock_clearing_memory_word_reads_and_error_display_are_pinned | boundary, empty: `read_u32` at the last aligned offset, crossing the end, starting at the end, and little-endian decode; install then `clear_wall_clock` returns `NoClock` and leaves memory untouched; `wall_resolution() == (0, 1ns)`; `Display` for `NoClock`, `ClockOverflow`, `InvalidClock`, `OffsetOverflow` |
| edge_wasi_version_and_bridge_error_are_exported_over_the_c_abi | ABI contract: `WASI_VERSION == "wasi@0.2.0"` and matches the `rb_wasi_version_ptr`/`rb_wasi_version_len` export bytes; `rb_bridge_error` returns `-1`, carries the host message, keeps prior output, and refuses null (with zero or non-zero length), negative, and over-limit lengths without clobbering the previous message |

### Edge-case matrix
- empty — covered: zero-length memory slices, empty stdin read, empty file write/read, empty stdout capture after refusal, empty in-memory file through the bounded-read twin.
- singleton — covered: one remaining stdin byte read into a larger slice writes only that byte; single empty file; one-second/nanosecond boundaries.
- boundary — covered: offset at and one past memory end, zero-capacity read of empty file, `WallClock::new(0, 999_999_999)`, epoch `0.0`, `u64::MAX` monotonic value, a file of exactly `limit` bytes through the bounded-read twin.
- out_of_bounds — covered: offsets past linear memory, writes and reads crossing the end, zero-length slice past the end, fs read/write ranges and wall-clock pointer past the end, path outside a scoped capability root.
- type_mismatch — N/A: the adapters are statically typed Rust APIs moving bytes; no dynamic coercion or new Redblue `Value` behaviour is introduced.
- numeric_boundary — covered: NaN/±Infinity/negative wall clock, nanoseconds `>= 1_000_000_000`, monotonic `u64` overflow refused without changing state.
- unicode — covered: unicode filename and emoji/CJK content round trip through `HostFs`.
- nesting_recursion — N/A: the new adapters borrow one flat memory window and do not traverse or recurse over nested structures.
- duplicate_missing_keys — covered: missing host file maps to `WasmError::Io`, missing wall clock maps to `WasmError::NoClock`; duplicate keys are N/A because the adapters introduce no key/value map.
- malformed_input — covered: invalid guest offsets/lengths, oversized lengths, a non-regular filesystem path, a NaN clock and invalid UTF-8 host strings all produce a refusal rather than a panic or a hang.
- resource_limit — covered: `MAX_HOST_SLICE_BYTES` refusals for slice/write/stdout and host strings, cumulative per-stream `MAX_OUTPUT_BYTES` refusal for stdout/stderr, buffer-too-small refusal, monotonic overflow, non-regular files refused before they can block, and capability denial.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 853 passed, 0 failed |
| cargo test --test wasm_test | 64 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-165 | pass — PREFLIGHT CLEAN |

The full `cargo test --all-targets` is left to the dispatcher as instructed;
the targeted library and touched-suite runs above are the counts observed here.

## Invariants touched
- None. Existing `rb_*` exports, error rendering, `rb_set_clock` and language
  behaviour are unchanged; all additions are new public adapter types and
  functions in `src/wasm.rs`.

## Known gaps / follow-ups
- This phase is a host-runtime adapter phase: it provides structured host bindings over a caller-supplied linear-memory window (native Rust library API, since they carry a `Sandbox` and borrow memory) and exports them over the C ABI as the `rb_wasi_*` shim set, so a browser/Node host that only sees the module's wasm exports can grant capabilities, supply stdin, read stdout/stderr, drive the wall/monotonic clock and read/write sandboxed files. `rb_wasi_version_ptr`/`rb_wasi_version_len` and `rb_bridge_error` are part of the same exported surface. It does not add WASI component instantiation (for example a `wasmtime` dependency).
- `wasm/redblue.js` still wraps only the run/version/keyword ABI; the `rb_wasi_*` exports are driven directly from `tests/wasm_test.rs` rather than from the page's JavaScript glue.
- `HostFs::read_into` reports `needed = capacity + 1` when a file is larger than the guest buffer, because the bounded read never allocates the whole file to learn its real size.
- `read_bytes_bounded` refuses a non-regular path (FIFO, socket, device, directory) before opening it, so allocation and wall-clock time are both bounded; a regular file on a slow network mount can still take as long as the mount does, which is the same behaviour as `std::fs::read` and outside what a path check can promise.
