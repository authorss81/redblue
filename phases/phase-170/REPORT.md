# Phase 170 — Integrate Non-Blocking Async I/O Event Poller & Reactor Loop

## Evidence reproduced
- `grep -rn "reactor\|epoll\|kqueue\|IOCP" src` matched no reactor implementation before this phase.
- `cargo test --test phase_170_reactor_test async_timer_wakes_parked_thread` failed with `unresolved import redblue::reactor` because no async timer or stream readiness primitive existed.

## What changed
| File | Lines | What |
|---|---|---|
| src/reactor.rs | +2233 | New public `reactor` module: opaque never-reused one-shot `Token` handles, `Interest`/`Readiness`/`ReactorEvent` (including unattended `Cancelled` events), `Reactor::{timer, register_timer, readable, register_stream, manual, signal, cancel, wake, park, wait_events}`, cloneable `ReactorHandle`, Linux/Android `epoll` backend, macOS/iOS/FreeBSD/DragonFly `kqueue` backend, other-Unix `poll` fallback that reports `POLLNVAL` as a closed handle instead of readiness, Windows IOCP completion-port wait/wake backend with checked Winsock stream readiness (`POLLNVAL` maps to `ClosedHandle`), and a timer-only condvar fallback for targets with neither backend returning `Unsupported` for streams with clamped waits. Wake pipes use `pipe2(O_NONBLOCK \| O_CLOEXEC)` on Linux/Android, checked `F_GETFD`/`F_SETFD`/`F_SETFL` in the fallback, and are drained per waiter after a broadcast wake; monotonic `BTreeSet` timer queue, bounded live handles (`MAX_HANDLES`) and outcomes (`MAX_COMPLETED_OUTCOMES`) whose eviction skips parked waiters' pinned outcomes, handle-type-safe state removal, parked-outcome ownership, deterministic token-ordered events, and timeout/closed-handle error paths. `wait_events` checks for a closed outcome before removing any ready outcomes, so a `ClosedHandle` error never discards earlier readiness or cancellation events; unit tests cover immediate zero-delay timers, readiness flags, parked outcome ownership, pinned outcome survival past the outcome bound, and closed-outcome error preservation |
| src/scheduler.rs | +190 −12 | Adds `Scheduler::run_io_batch`: submits blocking tasks to scheduler workers and waits on a manual reactor handle completed by the final task, using one process-wide shared `Reactor` (`OnceLock`) and `Reactor::park` on a per-call manual token so concurrent batches cannot consume each other's outcomes; returning results in input order and preserving panic/cancellation capture. `TaskBatch` gains an optional completion callback and `run_batch`/`submit_batch` share submission logic; the injectable `run_io_batch_with` seam pins the unavailable-reactor, refused-manual-token, and failed-wait fallbacks |
| src/runtime.rs | +75 −1 | Routes `files.read` and `network.get` / `network.post` through a shared scheduler worker pool while the calling thread parks in the shared reactor (`run_blocking_io` → `Scheduler::run_io_batch` → `Reactor::park`); error text, timeouts, body cap, charset decoding and wasm32 direct-file fallback are preserved |
| src/lib.rs | +1 | Registers `pub mod reactor;` |
| tests/phase_170_reactor_test.rs | +816 | Integration coverage for parked timer wakeups, zero-millisecond timers and zero-timeout polls, closed/fired/cancelled handles, cancellation before timer/socket readiness, concurrent multi-waiter cancellation, timer overflow refusal, bounded and unbounded waits, stream readiness and payload reads, duplicate stream registration refusal/reuse, bounded handle budget, schedule/worker reactor integration, unattended cancellation events, manual completion handles, `run_io_batch`, and stdlib `files.read`/`network.get` through the reactor-backed scheduler path |
| phases/phase-170/REPORT.md | +83 | Phase evidence report |

## Tests added
| Test | Edge class covered |
|---|---|
| async_timer_wakes_parked_thread | Parked waiter thread wakes on timer deadline without early firing or hanging |
| edge_zero_millisecond_timer_and_zero_timeout_poll | 0ms timeout/timer boundary and non-blocking zero-timeout poll |
| edge_already_closed_handle_is_refused | Already-closed descriptors and cancelled/fired/consumed handle refusals |
| edge_cancellation_before_readiness_wakes_waiter_promptly | Cancellation before timer readiness wakes parked waiter promptly |
| edge_cancellation_before_socket_readiness_wakes_waiter | Cancellation before stream readiness wakes waiter without peer activity |
| edge_park_timeout_leaves_handle_live_for_retry | A timed-out timer handle stays live and fires on a retried `park` |
| edge_stream_park_timeout_leaves_handle_live_for_readiness | A timed-out stream handle stays live and reports readiness on a retried `park` |
| edge_unbounded_park_wakes_on_timer_deadline | `park(token, None)` from a thread wakes when its timer deadline elapses |
| edge_unbounded_wait_events_wakes_on_handle_wake | `wait_events(None)` is interrupted by `ReactorHandle::wake` and returns the next ready timer event |
| edge_outcome_bound_evicts_oldest_and_keeps_recent_cancellations | Cancelling more than `MAX_COMPLETED_OUTCOMES` handles evicts the oldest outcome while retaining recent ones |
| edge_timeout_fires_without_hanging_the_waiter | Bounded park and `wait_events` timeouts return cleanly |
| edge_multiple_timers_wake_in_deadline_order | Multiple timers fire in deadline order via `wait_events` even after a scheduling stall |
| edge_socket_readiness_wakes_parked_thread_and_supports_nonblocking_read | Non-blocking Unix socket readable/writable readiness wakes waiter thread and payload reads cleanly |
| edge_duplicate_stream_registration_is_refused_and_reusable_after_fire | Duplicate descriptor refusal, cancellation reuse, and non-reused tokens |
| edge_handles_and_wakeup_surface_are_bounded | Live handle bound refusal and slot reuse after cancel |
| edge_cancellation_wakes_intended_waiter_among_multiple_parked_threads | Concurrent parked waiter threads receive the cancellation meant for the cancelled token promptly |
| edge_timer_overflow_is_refused | `Duration::MAX` timer is refused with `TimerOverflow` through both timer entry points |
| edge_windows_stream_registration_refuses_closed_sockets_as_closed_handle | Windows closed/invalid socket descriptors return `ClosedHandle` while timers still work (cfg Windows) |
| edge_non_unix_stream_readiness_is_cleanly_unsupported | Targets without a readiness backend return `Unsupported` while timers still work (cfg not(any(unix, windows))) |
| edge_max_duration_wait_events_clamps_deadline_and_wakes_on_timer | `Duration::MAX` timeout clamps to a bounded wait and still observes a registered timer instead of panicking or hanging (cfg not Unix) |
| edge_scheduler_worker_task_parks_on_reactor_and_wakes_on_timer_or_cancel | Reactor timer/cancellation integration with `Scheduler` worker threads |
| edge_wait_events_reports_unparked_cancellation | `wait_events` surfaces a cancellation with no parked waiter as `ReactorEvent::Cancelled` and consumes the one-shot outcome |
| edge_manual_completion_handle_signals_and_cancels_cleanly | Manual completion handles signal, refuse non-manual signalling, and cancel parked waiters cleanly |
| edge_scheduler_run_io_batch_completes_through_reactor | `Scheduler::run_io_batch` returns ordered worker results while the caller waits through the reactor |
| edge_stdlib_files_read_uses_reactor_backed_scheduler_path | `files.read` reads a real file and reports a missing path cleanly through the reactor-backed scheduler path |
| edge_stdlib_network_get_runs_through_reactor_backed_scheduler_path | `network.get` completes a loopback HTTP request through the reactor-backed scheduler path |
| reactor::tests::edge_zero_delay_timer_is_due_immediately | Unit: zero-delay timer is due immediately |
| reactor::tests::edge_interest_and_readiness_flags_compose | Unit: interest and readiness flag composition |
| reactor::tests::edge_wait_events_leaves_ready_outcome_for_parked_waiter | Unit: `wait_events` never consumes a ready outcome owned by a parked waiter |
| reactor::tests::edge_wait_events_closed_outcome_preserves_other_ready_outcomes | Unit: a closed outcome reports `ClosedHandle` without dropping earlier or later ready events |
| reactor::tests::edge_parked_outcome_survives_outcome_bound_eviction | Unit: a parked waiter's outcome survives eviction past `MAX_COMPLETED_OUTCOMES` while unowned outcomes stay bounded |
| scheduler::tests::edge_run_io_batch_falls_back_when_reactor_is_unavailable | Unit: unavailable reactor falls back to the scheduler batch path |
| scheduler::tests::edge_run_io_batch_falls_back_when_manual_token_is_refused | Unit: refused manual token falls back without losing results |
| scheduler::tests::edge_run_io_batch_falls_back_when_reactor_wait_fails | Unit: failed reactor wait still returns every submitted task result |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1035 passed, 0 failed, 0 ignored |
| cargo test --test phase_170_reactor_test | 23 passed, 0 failed, 0 ignored |
| cargo check --target x86_64-apple-darwin --lib --test phase_170_reactor_test | pass (kqueue backend) |
| cargo check --target x86_64-pc-windows-gnu --lib --test phase_170_reactor_test | pass (IOCP completion-port wait/wake + Winsock readiness backend) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-170" | PREFLIGHT CLEAN — manifest, report, diff hygiene, test policy pass; fmt/examples skipped by preflight |

## Invariants touched
- No Redblue language syntax, `Value` variants, parser, analyzer, or engine error enum changed; new Rust runtime API only: `redblue::reactor::*`, `Scheduler::run_io_batch`, and an optional completion hook on internal `TaskBatch`.
- `files.read`, `network.get`, and `network.post` now execute their blocking call on a scheduler worker while the caller parks in the reactor event loop; argument checks, return values, timeouts, body cap, charset behavior, and error wording are unchanged, and wasm32 keeps its direct filesystem path.
- Reactor handles are bounded and one-shot with monotonic tokens; timeouts leave the handle live for retry/cancel; cancellation is delivered promptly through per-waiter wake pipes (or per-waiter IOCP completion ports on Windows) broadcast by one shared generation counter, and unowned cancellations are observable through `wait_events`.

## Test matrix coverage
- empty: covered by empty `wait_events` timeout returning no events, zero-length timer queue, and empty `run_io_batch` returning no results.
- singleton: covered by single timer wakeup, one-slot stream registration, one-shot token completion, and single manual handle completion.
- boundary: covered by 0ms timer, zero-timeout poll, `MAX_HANDLES` exact bound plus one, and event ordering at token/deadline boundaries.
- out_of_bounds: covered by negative/non-open descriptors and one handle past `MAX_HANDLES` refused cleanly.
- type_mismatch: N/A at runtime — the Rust reactor API is statically typed (`Interest`, `Token`, `ReactorEvent`); signalling a non-manual handle is refused with `NotSignalable`.
- numeric_boundary: covered by zero-duration timer/timeout, `Duration::MAX` timer refused with `TimerOverflow`, and bounded wait deadlines clamped to a bounded `Instant::checked_add`/timeout conversion instead of becoming an infinite or overflowed wait; no floating-point arithmetic.
- unicode: N/A — reactor tokens/descriptors/timers carry no text payload; error strings are static ASCII diagnostics.
- nesting_recursion: N/A — reactor operations are flat handle registrations; scheduler worker calls to blocking I/O execute inline so nested calls cannot self-deadlock.
- duplicate_missing_keys: covered by duplicate descriptor registration refusal, missing/closed handle refusal, and a missing file through `files.read`.
- malformed_input: covered by negative descriptor, duplicate registration, closed handle rejections, and a non-URL network argument refusal preserved through the scheduler boundary.
- resource_limit: covered by `MAX_HANDLES` exact-bound refusal, `MAX_COMPLETED_OUTCOMES` eviction/retention, parked-outcome pinning past the outcome bound, bounded wait timeouts, unbounded-wait wake tests, a fixed two-worker shared I/O scheduler, one process-wide shared reactor (`OnceLock`) with no per-call backend descriptor creation or per-wait thread creation, and fallback tests for unavailable-reactor, refused-token, and failed-wait paths.

## Known gaps / follow-ups
- On Windows the reactor's blocking wait, wake, and cancellation notifications run through an IOCP completion port, while socket readiness is probed with Winsock `WSAPoll` in bounded slices rather than overlapped zero-byte recv/send registration; invalid/closed sockets report `ClosedHandle`, and cross-compilation is verified, but the runtime socket path has not been executed on a Windows host in this Linux runner.
- The macOS kqueue backend cross-checks with `cargo check --target x86_64-apple-darwin`; the FreeBSD/DragonFly kqueue branch shares the same code but could not be cross-checked here because the FreeBSD target's OpenSSL sysroot is unavailable. Other-Unix targets use the `poll` fallback.
- Stdlib blocking calls are scheduled onto worker threads and parked on the reactor, which makes the reactor and scheduler the single blocking-I/O wait path for `files.read`/`network.get`/`network.post`; explicit language-level async fiber suspension keywords and the bytecode VM's own call dispatch still remain a follow-up, as does non-blocking descriptor-level file streaming through the reactor.
