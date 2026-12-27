# Phase 169 — M:N multi-threaded Chase-Lev work-stealing run queue

## What changed
| File | Lines | What |
|---|---|---|
| src/scheduler.rs | +1351 | New public `scheduler` module: bounded lock-free Chase-Lev ring deque with unique `!Sync` owner handle (`push`/`pop` take `&mut self`) plus shareable `DequeStealer` handles exposing only concurrent-safe `steal`; `AtomicPtr` slots with SeqCst fence pair for last-item handoff; validated `SchedulerConfig`/`SchedulerError` bounds including a global `workers * queue_capacity` slot budget (`MAX_TOTAL_QUEUE_SLOTS`); fixed worker pool where each worker exclusively owns its deque while peers hold thief handles, bounded injector refilled only by each owning worker, local pop plus peer stealing, idle `Condvar` parking, live-worker tracking that closes the scheduler and wakes capacity/batch waiters when the last worker dies, `run_batch` input-order results with injector-capacity/closed backpressure (never waiting on its own unqueued completion), inline execution for worker-thread re-entry with closed-scheduler cancellation, panic capture as `TaskError::Panicked` with unwind-safe payload dropping, cooperative cancellation via `CancelHandle`, serialized concurrent/repeated `shutdown` with an unwind-safe lifecycle guard that joins all workers before draining, panic-isolated job destructor draining on all rejection and deque owner-drop paths, and rejection of worker self-shutdown with `SchedulerError::SelfShutdown`; unit tests for bounded overflow and the last-item race |
| src/lib.rs | +1 | Registers `pub mod scheduler;` |
| tests/phase_169_work_stealing_scheduler_test.rs | +1102 | Integration coverage for parallel/single-worker result parity, 1,000 tiny fibers, captured worker exceptions, cancel-on-shutdown, standalone `CancelHandle::cancel`/`Scheduler::cancel`, concurrent and repeated shutdown, worker self-shutdown rejection with later join, injector-full backpressure progress with unrelated queued work, backpressure and pending-batch liveness when the last worker dies, inline nested `run_batch` from a worker (including cancellation on a closed scheduler and panicking-destructor payload isolation), panicking job destructors during worker and owner drains plus rejected submissions and owner-side unwind deque drops, re-entrant owner shutdown and panicked-worker `WorkerPanicked` reporting, default config/Debug/Display surfaces, global slot-budget boundaries, bounded limits, empty concurrent steals, concurrent owner/thief integrity using owner/stealer handles, and scheduler reuse after panic |
| phases/phase-169/REPORT.md | +70 | Phase evidence report |

## Tests added
| Test | Edge class covered |
|---|---|
| parallel_batch_matches_single_worker_scheduler_output | Deterministic single-vs-multi-worker batch result parity and input order |
| edge_one_thousand_tiny_fibers_complete_identically | 1,000 tiny fiber workloads match on 1 and 4 workers with no loss or duplication |
| edge_worker_exception_is_captured_and_scheduler_keeps_running | Worker panic becomes `TaskError::Panicked` with Unicode payload intact; peers finish and scheduler remains reusable |
| edge_cancel_on_shutdown_stops_running_and_queued_fibers | Shutdown cancels running fiber via `CancelHandle`, drops queued fibers as `Cancelled`, refuses new work, and joins cleanly |
| edge_cancel_handle_and_scheduler_cancel_stop_work_without_shutdown | Standalone `CancelHandle::cancel()` and `Scheduler::cancel()` stop running/queued work without shutdown; later and repeated shutdown remain clean |
| edge_concurrent_and_repeated_shutdown_are_serialized_and_idempotent | Two threads race concurrent `shutdown()`; both return the same successful result, later repeated shutdowns are safe, and the scheduler stays closed |
| edge_shutdown_from_worker_task_is_rejected_and_later_join_succeeds | A worker task calling `shutdown()` gets `SelfShutdown`, requests cancellation, keeps its handle retained, and a later external shutdown joins every worker |
| edge_empty_deque_steals_and_bounded_limits_are_safe | Empty pop/steal, concurrent empty steals, bounded capacity wrap/refusal preserving value, invalid worker/queue/config limits, exact global slot-budget acceptance and over-budget rejection (including 64 x 1_000_000), empty batch, worker count |
| edge_submit_respects_bounded_queue_and_refuses_after_shutdown | Bounded submission queue returns `QueueFull`, post-shutdown submit returns `Shutdown`, post-shutdown batch reports `Cancelled` |
| edge_run_batch_backpressure_unblocks_when_injector_holds_unrelated_work | `run_batch` backpressure parks on injector capacity (observed via `blocked_on_capacity`) and resumes when unrelated queued work frees a slot, never deadlocking on its own unqueued jobs |
| edge_run_batch_backpressure_unblocks_and_cancels_when_last_worker_dies | A batch parked on injector capacity wakes and reports `Cancelled` when the last worker dies; scheduler then refuses new submissions as closed and shutdown reports `WorkerPanicked` |
| edge_run_batch_unblocks_when_last_worker_dies_with_pending_task | A batch parked waiting for a queued task wakes when the last worker dies and reports the pending task as `Cancelled` instead of parking forever |
| edge_run_batch_from_worker_after_cancel_returns_cancelled | Inline `run_batch` from a worker on a cancelled scheduler returns `Cancelled` for every task without executing any of them |
| edge_run_batch_panicking_payload_destructor_stays_panicked | A task panicking with a panicking-destructor payload is still reported as `Panicked`, and the worker survives to run later tasks and shut down cleanly |
| edge_run_batch_from_worker_runs_inline_without_deadlocking | Calling `run_batch` from a worker runs nested tasks inline, preserves order, and captures nested panics instead of deadlocking the only worker |
| edge_shutdown_survives_panicking_job_destructors_during_drain | A panicking queued-job destructor during worker or owner drain is isolated and cannot wedge shutdown or later shutdowns |
| edge_shutdown_reentrant_owner_and_panicked_worker_report_cleanly | Panicked worker reports `WorkerPanicked`; re-entrant shutdown from the owning drain thread returns `SelfShutdown`; later shutdown returns the stored terminal result |
| edge_concurrent_owner_and_thieves_never_duplicate_or_lose_values | Concurrent owner push/pop and three thieves over bounded ring deliver every value exactly once across 32 rounds |
| scheduler::tests::edge_bounded_deque_refuses_overflow_and_keeps_its_value | Unit: full bounded deque refuses overflow and returns refused value unchanged; FIFO steal/LIFO pop |
| scheduler::tests::edge_owner_pop_and_steal_race_for_the_last_item_once | Unit: owner pop and thief steal race for the last value; exactly one side wins |
| edge_default_config_debug_handles_and_display_messages_are_informative | `SchedulerConfig::default`/`with_workers` validation, `ChaseLevDeque`/`DequeStealer` Debug fields, and every `SchedulerError`/`SubmitError`/`TaskError` Display message |
| edge_submit_rejected_panicking_job_destructor_returns_error | Rejecting a job whose captured value panics on drop returns `QueueFull`/`Shutdown` cleanly instead of unwinding |
| edge_worker_unwind_isolates_queued_panicking_job_destructor | Worker unwind while its local deque still contains a panicking-destructor job is isolated and shutdown still reports `WorkerPanicked` without aborting |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1027 passed, 0 failed, 0 ignored |
| cargo test --test phase_169_work_stealing_scheduler_test | 21 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-169" | PREFLIGHT CLEAN — diff-based checks only; no build run |

## Invariants touched
- No language syntax, `Value` variants, error enum, or engine pipeline behavior changed.
- New Rust API only: `redblue::scheduler::{ChaseLevDeque, Scheduler, SchedulerConfig, CancelHandle, ...}`.
- Scheduler queues are bounded by `MAX_WORKERS`/`MAX_QUEUE_CAPACITY`, a global `MAX_TOTAL_QUEUE_SLOTS` (`workers * queue_capacity`) budget, and per-scheduler capacity; owner-only local pushes are preserved by routing submissions through a bounded injector, and owner-side deque operations are statically exclusive (`!Sync` owner handle plus `&mut self` push/pop) while only `steal` is shareable.
- Cancellation is cooperative for running tasks and deterministic for queued tasks (`TaskError::Cancelled`); non-worker shutdown serializes concurrent/repeated callers, joins all workers before draining, and worker-thread self-shutdown is rejected with `SchedulerError::SelfShutdown` while retaining handles for a later join.

## Test matrix coverage
- empty: covered by empty deque pop/steal, concurrent empty steals, and empty `run_batch` input.
- singleton: covered by one-slot deque limit and single-worker scheduler paths.
- boundary: covered by exact-capacity overflow/refill, last-item owner/thief race, and 1,000-fiber high-water batch.
- out_of_bounds: covered by zero/oversized worker and queue configuration refusals plus full-deque returned value.
- type_mismatch: N/A at runtime — the Rust scheduler API is statically typed (`FnOnce() -> R + Send + 'static`, `Send` results).
- numeric_boundary: queue indices use wrapping arithmetic for ring reuse; overflow is practically unreachable and no floating-point arithmetic is involved.
- unicode: covered by the Unicode panic payload assertion in `edge_worker_exception_is_captured_and_scheduler_keeps_running`.
- nesting_recursion: covered for scheduler calls by inline nested `run_batch` from a worker; fiber VM nesting remains a later phase.
- duplicate_missing_keys: covered by concurrent owner/thief exact-once value check and unique-result check across 1,000 fibers.
- malformed_input: covered by invalid config bounds, shutdown-closed scheduler submissions, and full-queue refusal.
- resource_limit: covered by bounded deque/injector capacity, bounded worker count, the global `workers * queue_capacity` slot budget, and shutdown joining every worker.

## Known gaps / follow-ups
- This phase exposes the M:N work-stealing scheduler as a Rust runtime module. Redblue-level `fiber.spawn`/`fiber.resume` still use the Phase 168 cooperative single-thread fiber driver until a later phase wires the scheduler into the language runtime (Phase 170 I/O integration and Phase 171 structured concurrency are the roadmap follow-ups).
- Cancellation of an already-running task is cooperative: a task that never observes its `CancelHandle` cannot be forcibly preempted, so `shutdown` waits for it to return. Queued tasks are always dropped and reported as `TaskError::Cancelled`.
- Thread-spawn failure is represented by `SchedulerError::ThreadSpawn` but cannot be deterministically provoked in a portable test.
- `shutdown()` called from a worker thread is rejected with `SchedulerError::SelfShutdown` rather than detaching its handle; the task finishes normally and a later non-worker `shutdown()` joins every worker.
