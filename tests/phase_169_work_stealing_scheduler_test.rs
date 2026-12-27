//! Phase 169 — bounded Chase-Lev work-stealing scheduler for isolated fiber
//! workloads.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use redblue::scheduler::{
    ChaseLevDeque, Scheduler, SchedulerConfig, SchedulerError, SubmitError, TaskError,
    DEFAULT_QUEUE_CAPACITY, MAX_QUEUE_CAPACITY, MAX_TOTAL_QUEUE_SLOTS, MAX_WORKERS,
};

struct PanicOnDrop;

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("destructor boom");
    }
}

struct ShutdownOnDrop {
    scheduler: Arc<Scheduler>,
    result: Arc<Mutex<Option<Result<(), SchedulerError>>>>,
}

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        let outcome = self.scheduler.shutdown();
        *self
            .result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcome);
    }
}

fn wait_for(what: &str, predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::yield_now();
    }
}

fn run_batch(workers: usize, capacity: usize, tasks: usize) -> Vec<u64> {
    let scheduler =
        Scheduler::new(SchedulerConfig::new(workers, capacity)).expect("scheduler starts");
    let jobs: Vec<_> = (0..tasks)
        .map(|index| {
            move || {
                let mut value = index as u64;
                for round in 0..64u64 {
                    value = value.wrapping_mul(6364136223846793005).wrapping_add(round);
                }
                value
            }
        })
        .collect();
    scheduler
        .run_batch(jobs)
        .into_iter()
        .map(|result| result.expect("task should complete"))
        .collect()
}

#[test]
fn parallel_batch_matches_single_worker_scheduler_output() {
    let single = run_batch(1, 256, 64);
    let many = run_batch(4, 8, 64);
    assert_eq!(
        single, many,
        "a multi-worker schedule must preserve every task's result and input order"
    );
}

#[test]
fn edge_one_thousand_tiny_fibers_complete_identically() {
    let single = run_batch(1, 8, 1000);
    let many = run_batch(4, 8, 1000);
    assert_eq!(
        single.len(),
        1000,
        "every tiny fiber must produce exactly one result"
    );
    assert_eq!(
        single, many,
        "1,000 tiny fibers must produce identical ordered results on one and four workers"
    );
    let unique: HashSet<u64> = single.iter().copied().collect();
    assert_eq!(
        unique.len(),
        1000,
        "the multi-worker batch must not duplicate or drop any fiber result"
    );
}

#[test]
fn edge_worker_exception_is_captured_and_scheduler_keeps_running() {
    let scheduler =
        Scheduler::new(SchedulerConfig::new(4, 8)).expect("scheduler starts with workers");
    let jobs: Vec<_> = (0..64u64)
        .map(|index| {
            move || {
                assert!(index != 17, "worker boom {index} λ");
                index * 3
            }
        })
        .collect();
    let results = scheduler.run_batch(jobs);
    assert_eq!(results.len(), 64, "every submitted fiber has a result slot");
    assert!(
        results[17].is_err(),
        "a panicking worker fiber must yield an error result"
    );

    match &results[17] {
        Err(TaskError::Panicked(message)) => assert!(
            message.contains("worker boom 17 λ"),
            "panic payload must name the failing worker with Unicode intact, got: {message}"
        ),
        other => panic!("expected the failing fiber to be captured as Panicked, got: {other:?}"),
    }

    for (index, result) in results.into_iter().enumerate() {
        if index == 17 {
            continue;
        }
        assert_eq!(
            result,
            Ok(index as u64 * 3),
            "healthy fiber {index} must still complete after a peer panics"
        );
    }

    let after: Vec<_> = (0..8u64).map(|index| move || index * 5).collect();
    let recovered = scheduler.run_batch(after);
    for (index, result) in recovered.into_iter().enumerate() {
        assert_eq!(
            result,
            Ok(index as u64 * 5),
            "the scheduler must remain usable after capturing a worker exception"
        );
    }
}

#[test]
fn edge_cancel_on_shutdown_stops_running_and_queued_fibers() {
    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 4)).expect("single-worker scheduler starts");
    let cancel = scheduler.cancel_handle();
    assert!(
        !cancel.is_cancelled(),
        "a fresh scheduler must not start cancelled"
    );
    let started = Arc::new(AtomicUsize::new(0));
    let ran = Arc::new(AtomicUsize::new(0));
    let (start_tx, start_rx) = mpsc::channel();
    let total = 32usize;
    let tasks: Vec<_> = (0..total)
        .map(|index| {
            let cancel = cancel.clone();
            let started = Arc::clone(&started);
            let ran = Arc::clone(&ran);
            let start_tx = start_tx.clone();
            move || {
                started.fetch_add(1, Ordering::SeqCst);
                ran.fetch_add(1, Ordering::SeqCst);
                let _ = start_tx.send(index);
                while !cancel.is_cancelled() {
                    thread::yield_now();
                }
                index
            }
        })
        .collect();
    drop(start_tx);

    let results = thread::scope(|scope| {
        let batch = scope.spawn(|| scheduler.run_batch(tasks));
        let started_index = start_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a fiber must start running before cancellation");
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "the single worker must be occupied by exactly one fiber"
        );
        scheduler
            .shutdown()
            .expect("shutdown must cancel, drain, and join the worker");
        assert!(
            scheduler.cancel_handle().is_cancelled(),
            "shutdown must leave the cancellation flag set"
        );
        assert_eq!(
            scheduler.submit(Box::new(|| {})),
            Err(SubmitError::Shutdown),
            "a shut down scheduler must refuse new work"
        );
        let results = batch.join().expect("batch thread finishes after shutdown");
        (started_index, results)
    });

    let (started_index, results) = results;
    let mut completed = Vec::new();
    let mut cancelled = 0usize;
    for result in results {
        match result {
            Ok(value) => completed.push(value),
            Err(TaskError::Cancelled) => cancelled += 1,
            Err(other) => panic!("unexpected non-cancellation error: {other}"),
        }
    }
    assert_eq!(
        completed,
        vec![started_index],
        "only the already-running fiber may finish during shutdown"
    );
    assert_eq!(
        cancelled,
        total - 1,
        "every queued fiber must be reported as cancelled"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "queued fibers must never start after shutdown"
    );
}

#[test]
fn edge_empty_deque_steals_and_bounded_limits_are_safe() {
    let mut single_slot = ChaseLevDeque::<u32>::new(1).expect("a one-slot deque starts");
    assert_eq!(single_slot.capacity(), 1);
    assert_eq!(single_slot.len(), 0);
    assert!(single_slot.is_empty());
    assert_eq!(single_slot.pop(), None);
    assert_eq!(single_slot.steal(), None);

    let mut empty = ChaseLevDeque::<u32>::new(2).expect("deque starts");
    assert_eq!(empty.pop(), None);
    empty.push(10).expect("first value fits");
    empty.push(20).expect("second value fits");
    assert_eq!(empty.len(), 2);
    assert_eq!(
        empty.push(30),
        Err(30),
        "a full bounded deque must hand back the refused value"
    );
    assert_eq!(empty.steal(), Some(10), "steal takes the oldest value");
    empty.push(30).expect("a freed slot accepts a new value");
    assert_eq!(
        empty.steal(),
        Some(20),
        "steal wraps around the bounded ring"
    );
    assert_eq!(empty.pop(), Some(30), "pop takes the newest value");
    assert_eq!(empty.pop(), None);
    assert_eq!(empty.steal(), None);

    let empty = ChaseLevDeque::<u32>::new(1).expect("empty deque starts");
    let empty_stealer = empty.stealer();
    let mut threads = Vec::new();
    for _ in 0..4 {
        let deque = empty_stealer.clone();
        threads.push(thread::spawn(move || {
            for _ in 0..1000 {
                assert_eq!(deque.steal(), None, "an empty deque always refuses a steal");
            }
        }));
    }
    for handle in threads {
        handle.join().expect("empty deque stealer joins");
    }
    assert_eq!(empty.steal(), None);

    assert!(matches!(
        ChaseLevDeque::<u8>::new(0),
        Err(SchedulerError::ZeroQueueCapacity)
    ));
    assert!(matches!(
        ChaseLevDeque::<u8>::new(MAX_QUEUE_CAPACITY + 1),
        Err(SchedulerError::QueueCapacityTooLarge { .. })
    ));
    assert_eq!(
        Scheduler::new(SchedulerConfig::new(0, 1)).err(),
        Some(SchedulerError::ZeroWorkers)
    );
    assert!(matches!(
        Scheduler::new(SchedulerConfig::new(MAX_WORKERS + 1, 1)),
        Err(SchedulerError::TooManyWorkers { .. })
    ));
    assert!(matches!(
        Scheduler::new(SchedulerConfig::new(1, 0)),
        Err(SchedulerError::ZeroQueueCapacity)
    ));
    assert!(matches!(
        Scheduler::new(SchedulerConfig::new(1, MAX_QUEUE_CAPACITY + 1)),
        Err(SchedulerError::QueueCapacityTooLarge { .. })
    ));

    // Global worker x capacity slot budget: the exact accepted maximum is
    // valid, one slot past it or the 64 x 1_000_000 combination is rejected.
    assert_eq!(
        SchedulerConfig::new(1, MAX_TOTAL_QUEUE_SLOTS).validate(),
        Ok(()),
        "the exact global slot budget must be accepted"
    );
    assert_eq!(
        SchedulerConfig::new(MAX_WORKERS, MAX_TOTAL_QUEUE_SLOTS / MAX_WORKERS,).validate(),
        Ok(()),
        "the exact global slot budget must be accepted across the worker maximum"
    );
    assert!(matches!(
        SchedulerConfig::new(2, MAX_TOTAL_QUEUE_SLOTS / 2 + 1).validate(),
        Err(SchedulerError::QueueBudgetExceeded { .. })
    ));
    assert!(
        matches!(
            SchedulerConfig::new(MAX_WORKERS, MAX_QUEUE_CAPACITY).validate(),
            Err(SchedulerError::QueueBudgetExceeded { .. })
        ),
        "64 x 1_000_000 slots must be rejected before allocating queues"
    );
    let max_scheduler = Scheduler::new(SchedulerConfig::new(1, MAX_TOTAL_QUEUE_SLOTS))
        .expect("scheduler at the exact slot budget starts");
    assert_eq!(max_scheduler.worker_count(), 1);
    max_scheduler
        .shutdown()
        .expect("boundary-budget scheduler shuts down cleanly");

    let direct = Scheduler::new(SchedulerConfig::new(2, 2)).expect("two-worker scheduler starts");
    assert_eq!(direct.worker_count(), 2);
    let no_jobs: Vec<fn() -> u64> = Vec::new();
    let no_results: Vec<Result<u64, TaskError>> = direct.run_batch(no_jobs);
    assert!(
        no_results.is_empty(),
        "an empty batch must return an empty result vector"
    );
}

#[test]
fn edge_submit_respects_bounded_queue_and_refuses_after_shutdown() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1, 1)).expect("one-slot scheduler starts");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }))
        .expect("first job fits in the empty scheduler");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the first job must start running");
    scheduler
        .submit(Box::new(|| {}))
        .expect("one queued job fits the bounded submission queue");
    assert_eq!(
        scheduler.submit(Box::new(|| {})),
        Err(SubmitError::QueueFull),
        "submission beyond the bounded queue must fail cleanly"
    );
    release_tx.send(()).expect("release the running job");
    scheduler.shutdown().expect("shutdown joins workers");

    assert_eq!(
        scheduler.submit(Box::new(|| {})),
        Err(SubmitError::Shutdown),
        "a shut down scheduler must reject later submissions"
    );
    assert_eq!(
        scheduler.run_batch(vec![|| 1u64]),
        vec![Err(TaskError::Cancelled)],
        "a shut down scheduler reports new batch work as cancelled"
    );
}

#[test]
fn edge_concurrent_owner_and_thieves_never_duplicate_or_lose_values() {
    let total = 200u64;
    for round in 0..32u64 {
        let mut deque = ChaseLevDeque::new(4).expect("bounded deque starts");
        let stealer = deque.stealer();
        let stop = Arc::new(AtomicBool::new(false));
        let stolen = Arc::new(Mutex::new(Vec::new()));
        let mut thieves = Vec::new();
        for _ in 0..3 {
            let stealer = stealer.clone();
            let stop = Arc::clone(&stop);
            let stolen = Arc::clone(&stolen);
            thieves.push(thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if let Some(value) = stealer.steal() {
                        stolen.lock().expect("stolen values lock").push(value);
                    } else {
                        thread::yield_now();
                    }
                }
            }));
        }

        let base = round * total;
        let mut next = 0u64;
        let mut attempts = 0u64;
        let mut owned = Vec::new();
        while next < total {
            let value = base + next;
            match deque.push(value) {
                Ok(()) => {
                    next += 1;
                    attempts += 1;
                    if attempts % 3 == 0 {
                        if let Some(popped) = deque.pop() {
                            owned.push(popped);
                        }
                    }
                }
                Err(returned) => {
                    assert_eq!(
                        returned, value,
                        "a full bounded deque must return the refused value"
                    );
                    if let Some(popped) = deque.pop() {
                        owned.push(popped);
                    } else {
                        thread::yield_now();
                    }
                }
            }
        }
        stop.store(true, Ordering::Release);
        for thief in thieves {
            thief.join().expect("thief joins cleanly");
        }
        while let Some(value) = deque.pop() {
            owned.push(value);
        }
        owned.extend(stolen.lock().expect("stolen values lock").iter().copied());
        owned.sort_unstable();
        let expected: Vec<u64> = (0..total).map(|offset| base + offset).collect();
        assert_eq!(
            owned, expected,
            "round {round}: owners and thieves must deliver every value exactly once"
        );
    }
}

#[test]
fn edge_cancel_handle_and_scheduler_cancel_stop_work_without_shutdown() {
    // CancelHandle::cancel() without shutdown: running task observes cancel,
    // queued task stays cancelled, and a later shutdown still joins cleanly.
    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 4)).expect("single-worker scheduler starts");
    let cancel = scheduler.cancel_handle();
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let task_cancel = cancel.clone();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            while !task_cancel.is_cancelled() {
                thread::yield_now();
            }
            let _ = done_tx.send(());
        }))
        .expect("cancellable job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("task starts before cancellation");
    scheduler
        .submit(Box::new(|| {
            panic!("queued job must never run after cancel")
        }))
        .expect("queued job fits");
    assert!(!cancel.is_cancelled(), "cancellation flag starts clear");
    cancel.cancel();
    assert!(
        cancel.is_cancelled(),
        "CancelHandle::cancel() must set the cancellation flag without shutdown"
    );
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("running task observes CancelHandle cancellation before shutdown");
    assert_eq!(
        scheduler.submit(Box::new(|| {})),
        Err(SubmitError::Shutdown),
        "a cancelled scheduler must refuse new submissions before shutdown"
    );
    scheduler
        .shutdown()
        .expect("shutdown after standalone cancel joins the worker cleanly");

    // Scheduler::cancel() directly and repeated shutdown idempotence.
    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts");
    scheduler.submit(Box::new(|| {})).expect("job submits");
    scheduler.cancel();
    assert!(
        scheduler.cancel_handle().is_cancelled(),
        "Scheduler::cancel() must set cancellation without shutdown"
    );
    scheduler
        .shutdown()
        .expect("shutdown after Scheduler::cancel joins cleanly");
    scheduler
        .shutdown()
        .expect("repeated shutdown after cancel remains safe");
}

#[test]
fn edge_concurrent_and_repeated_shutdown_are_serialized_and_idempotent() {
    let scheduler =
        Arc::new(Scheduler::new(SchedulerConfig::new(4, 8)).expect("four-worker scheduler starts"));
    let cancel = scheduler.cancel_handle();
    for _ in 0..4 {
        let task_cancel = cancel.clone();
        scheduler
            .submit(Box::new(move || {
                while !task_cancel.is_cancelled() {
                    thread::yield_now();
                }
            }))
            .expect("shutdown blocker job submits");
    }
    let barrier = Arc::new(Barrier::new(2));
    let mut callers = Vec::new();
    for _ in 0..2 {
        let scheduler = Arc::clone(&scheduler);
        let barrier = Arc::clone(&barrier);
        callers.push(thread::spawn(move || {
            barrier.wait();
            scheduler.shutdown()
        }));
    }
    for caller in callers {
        caller
            .join()
            .expect("concurrent shutdown caller joins")
            .expect("concurrent shutdown succeeds exactly once per caller");
    }
    scheduler
        .shutdown()
        .expect("shutdown after concurrent callers is safe");
    scheduler
        .shutdown()
        .expect("repeated shutdown remains safe after completion");
    assert_eq!(
        scheduler.submit(Box::new(|| {})),
        Err(SubmitError::Shutdown),
        "a scheduler shut down concurrently must stay closed"
    );
}

#[test]
fn edge_shutdown_from_worker_task_is_rejected_and_later_join_succeeds() {
    let scheduler =
        Arc::new(Scheduler::new(SchedulerConfig::new(2, 4)).expect("two-worker scheduler starts"));
    let (tx, rx) = mpsc::channel();
    let task_scheduler = Arc::clone(&scheduler);
    scheduler
        .submit(Box::new(move || {
            let result = task_scheduler.shutdown();
            let _ = tx.send(result);
        }))
        .expect("self-shutdown job submits");
    let result = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker task reports its self-shutdown result");
    assert!(
        matches!(result, Err(SchedulerError::SelfShutdown)),
        "a worker task must be refused with SelfShutdown, got: {result:?}"
    );
    assert!(
        scheduler.cancel_handle().is_cancelled(),
        "a rejected self-shutdown still requests cancellation"
    );
    scheduler
        .shutdown()
        .expect("a later non-worker shutdown must join every worker including the task worker");
    scheduler
        .shutdown()
        .expect("repeated shutdown after self-shutdown rejection remains safe");
}

#[test]
fn edge_run_batch_backpressure_unblocks_when_injector_holds_unrelated_work() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1, 1)).expect("one-slot scheduler starts");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }))
        .expect("blocking job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("blocking job starts running");
    scheduler
        .submit(Box::new(|| {}))
        .expect("unrelated filler job occupies the single injector slot");

    let results = thread::scope(|scope| {
        let batch = scope.spawn(|| {
            let tasks: Vec<fn() -> u64> = vec![|| 7, || 8];
            scheduler.run_batch(tasks)
        });
        // Wait until the batch caller has actually parked on the full injector
        // before releasing the worker, so the resume path is pinned.
        wait_for("batch caller parked on injector capacity", || {
            scheduler.blocked_on_capacity() > 0
        });
        release_tx.send(()).expect("release the blocking job");
        batch.join().expect("batch thread joins")
    });
    assert_eq!(
        results,
        vec![Ok(7), Ok(8)],
        "batch backpressure must wake on injector capacity without waiting for its own unqueued jobs"
    );
    scheduler
        .shutdown()
        .expect("scheduler shuts down cleanly after backpressure resumes");
}

#[test]
fn edge_run_batch_backpressure_unblocks_and_cancels_when_last_worker_dies() {
    let scheduler =
        Arc::new(Scheduler::new(SchedulerConfig::new(1, 1)).expect("one-slot scheduler starts"));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            std::panic::panic_any(PanicOnDrop);
        }))
        .expect("crashing job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("crashing job starts running");
    scheduler
        .submit(Box::new(|| {}))
        .expect("unrelated filler job occupies the single injector slot");

    let batch = thread::spawn({
        let scheduler = Arc::clone(&scheduler);
        move || {
            let tasks: Vec<fn() -> u64> = vec![|| 7, || 8];
            scheduler.run_batch(tasks)
        }
    });
    wait_for("batch caller parked on injector capacity", || {
        scheduler.blocked_on_capacity() > 0
    });
    release_tx.send(()).expect("release the crashing job");

    let results = batch
        .join()
        .expect("batch thread joins after the last worker dies");
    assert_eq!(
        results,
        vec![Err(TaskError::Cancelled), Err(TaskError::Cancelled)],
        "a batch parked on injector capacity must cancel cleanly when no worker remains"
    );
    assert_eq!(
        scheduler.submit(Box::new(|| {})),
        Err(SubmitError::Shutdown),
        "a scheduler whose last worker died must refuse new submissions as closed"
    );
    assert!(
        matches!(scheduler.shutdown(), Err(SchedulerError::WorkerPanicked(_))),
        "the dead worker must still be reported by shutdown"
    );
}

#[test]
fn edge_run_batch_unblocks_when_last_worker_dies_with_pending_task() {
    let scheduler = Arc::new(
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts"),
    );
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            std::panic::panic_any(PanicOnDrop);
        }))
        .expect("crashing job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("crashing job starts running");

    let batch = thread::spawn({
        let scheduler = Arc::clone(&scheduler);
        move || {
            let tasks: Vec<fn() -> u64> = vec![|| 9];
            scheduler.run_batch(tasks)
        }
    });
    wait_for("batch caller waiting with a queued task", || {
        scheduler.waiting_batches() > 0
    });
    release_tx.send(()).expect("release the crashing job");

    let results = batch
        .join()
        .expect("batch thread joins after the last worker dies with a queued task");
    assert_eq!(
        results,
        vec![Err(TaskError::Cancelled)],
        "a pending batch task must be reported cancelled instead of parking forever when the pool dies"
    );
    assert!(matches!(
        scheduler.shutdown(),
        Err(SchedulerError::WorkerPanicked(_))
    ));
}

#[test]
fn edge_run_batch_from_worker_after_cancel_returns_cancelled() {
    let scheduler = Arc::new(
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts"),
    );
    let cancel = scheduler.cancel_handle();
    let (started_tx, started_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let task_scheduler = Arc::clone(&scheduler);
    let task_cancel = cancel.clone();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            while !task_cancel.is_cancelled() {
                thread::yield_now();
            }
            let tasks: Vec<fn() -> u64> =
                vec![|| -> u64 { panic!("cancelled inline batch must not execute its tasks") }];
            let results = task_scheduler.run_batch(tasks);
            let _ = result_tx.send(results);
        }))
        .expect("cancellable job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("cancellable job starts");
    cancel.cancel();

    let results = result_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker reports inline batch results after cancellation");
    assert_eq!(
        results,
        vec![Err(TaskError::Cancelled)],
        "an inline worker batch on a cancelled scheduler must return Cancelled without running tasks"
    );
    scheduler
        .shutdown()
        .expect("scheduler shuts down cleanly after cancelled inline batch");
}

#[test]
fn edge_run_batch_panicking_payload_destructor_stays_panicked() {
    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 4)).expect("single-worker scheduler starts");
    let tasks: Vec<fn() -> u64> = vec![|| -> u64 { std::panic::panic_any(PanicOnDrop) }, || 5];
    let results = scheduler.run_batch(tasks);
    assert!(
        matches!(&results[0], Err(TaskError::Panicked(_))),
        "a task panicking with a panicking-destructor payload must stay Panicked, got: {:?}",
        results[0]
    );
    assert_eq!(
        results[1],
        Ok(5),
        "the worker must survive a panicking payload destructor"
    );
    scheduler
        .shutdown()
        .expect("the worker must still be alive after the destructor panic");
}

#[test]
fn edge_run_batch_from_worker_runs_inline_without_deadlocking() {
    let scheduler = Arc::new(
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts"),
    );
    let (tx, rx) = mpsc::channel();
    let task_scheduler = Arc::clone(&scheduler);
    scheduler
        .submit(Box::new(move || {
            let tasks: Vec<fn() -> u64> = vec![|| 11, || panic!("nested boom"), || 22];
            let results = task_scheduler.run_batch(tasks);
            let _ = tx.send(results);
        }))
        .expect("nested-batch job submits");
    let results = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("nested batch from a worker must run inline instead of deadlocking");
    assert_eq!(results.len(), 3, "every nested task must yield a result");
    assert_eq!(results[0], Ok(11), "nested tasks keep their input order");
    assert!(
        matches!(&results[1], Err(TaskError::Panicked(message)) if message.contains("nested boom")),
        "a nested task panic must be captured as Panicked, got: {:?}",
        results[1]
    );
    assert_eq!(results[2], Ok(22), "tasks after a nested panic still run");
    scheduler
        .shutdown()
        .expect("scheduler shuts down cleanly after nested inline batch");
}

#[test]
fn edge_shutdown_survives_panicking_job_destructors_during_drain() {
    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 4)).expect("single-worker scheduler starts");
    let (started_tx, started_rx) = mpsc::channel();
    let cancel = scheduler.cancel_handle();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            while !cancel.is_cancelled() {
                thread::yield_now();
            }
        }))
        .expect("blocker job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("blocker job starts");
    let bomb = PanicOnDrop;
    scheduler
        .submit(Box::new(move || {
            let _hold = bomb;
        }))
        .expect("drop-bomb job queues behind the blocker");
    scheduler
        .shutdown()
        .expect("a panicking queued-job destructor during worker drain must not wedge shutdown");
    scheduler
        .shutdown()
        .expect("repeated shutdown after a drain panic remains safe");

    let scheduler =
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            std::panic::panic_any(PanicOnDrop);
        }))
        .expect("worker-crashing job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker-crashing job starts");
    let bomb = PanicOnDrop;
    scheduler
        .submit(Box::new(move || {
            let _hold = bomb;
        }))
        .expect("drop-bomb job queues for owner-side drain");
    release_tx.send(()).expect("release worker-crashing job");
    let first = scheduler.shutdown();
    assert!(
        matches!(first, Err(SchedulerError::WorkerPanicked(_))),
        "a panicked worker must be reported as WorkerPanicked, got: {first:?}"
    );
    let second = scheduler.shutdown();
    assert!(
        matches!(second, Err(SchedulerError::WorkerPanicked(_))),
        "a panicking destructor during owner drain must not wedge the lifecycle; got: {second:?}"
    );
}

#[test]
fn edge_shutdown_reentrant_owner_and_panicked_worker_report_cleanly() {
    let scheduler = Arc::new(
        Scheduler::new(SchedulerConfig::new(1, 2)).expect("single-worker scheduler starts"),
    );
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            std::panic::panic_any(PanicOnDrop);
        }))
        .expect("worker-crashing job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker-crashing job starts");

    let reentrant_result = Arc::new(Mutex::new(None));
    let probe = ShutdownOnDrop {
        scheduler: Arc::clone(&scheduler),
        result: Arc::clone(&reentrant_result),
    };
    scheduler
        .submit(Box::new(move || {
            let _probe = probe;
        }))
        .expect("queued reentrant-shutdown probe fits");
    release_tx.send(()).expect("release worker-crashing job");

    let outer = scheduler.shutdown();
    assert!(
        matches!(outer, Err(SchedulerError::WorkerPanicked(_))),
        "the panicked worker must surface as WorkerPanicked, got: {outer:?}"
    );
    let reentrant = reentrant_result
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert_eq!(
        reentrant,
        Some(Err(SchedulerError::SelfShutdown)),
        "re-entrant shutdown from the owning drain thread must return SelfShutdown without hanging"
    );
    let repeated = scheduler.shutdown();
    assert!(
        matches!(repeated, Err(SchedulerError::WorkerPanicked(_))),
        "later shutdown must observe the stored terminal result, got: {repeated:?}"
    );
}

#[test]
fn edge_default_config_debug_handles_and_display_messages_are_informative() {
    let default = SchedulerConfig::default();
    assert!(
        (1..=MAX_WORKERS).contains(&default.workers),
        "default worker count {} must stay within 1..={MAX_WORKERS}",
        default.workers
    );
    assert_eq!(
        default.queue_capacity, DEFAULT_QUEUE_CAPACITY,
        "default config must use the documented default queue capacity"
    );
    assert_eq!(
        default.validate(),
        Ok(()),
        "the default scheduler configuration must validate"
    );

    let explicit = SchedulerConfig::with_workers(2);
    assert_eq!(
        explicit.workers, 2,
        "with_workers must preserve its worker count"
    );
    assert_eq!(
        explicit.queue_capacity, DEFAULT_QUEUE_CAPACITY,
        "with_workers must use the default queue capacity"
    );
    assert_eq!(explicit.validate(), Ok(()));

    let mut deque = ChaseLevDeque::<u32>::new(3).expect("deque starts");
    deque.push(7).expect("one value fits");
    let stealer = deque.stealer();
    let deque_debug = format!("{deque:?}");
    assert!(deque_debug.contains("ChaseLevDeque"));
    assert!(deque_debug.contains("capacity: 3"));
    assert!(deque_debug.contains("len: 1"));
    let stealer_debug = format!("{stealer:?}");
    assert!(stealer_debug.contains("DequeStealer"));
    assert!(stealer_debug.contains("capacity: 3"));
    assert!(stealer_debug.contains("len: 1"));

    let zero_workers = SchedulerError::ZeroWorkers.to_string();
    assert!(zero_workers.contains("at least one"));
    let too_many = SchedulerError::TooManyWorkers {
        requested: MAX_WORKERS + 1,
        max: MAX_WORKERS,
    }
    .to_string();
    assert!(too_many.contains(&(MAX_WORKERS + 1).to_string()));
    assert!(too_many.contains(&MAX_WORKERS.to_string()));
    let zero_queue = SchedulerError::ZeroQueueCapacity.to_string();
    assert!(zero_queue.contains("non-zero"));
    let too_large = SchedulerError::QueueCapacityTooLarge {
        requested: MAX_QUEUE_CAPACITY + 1,
        max: MAX_QUEUE_CAPACITY,
    }
    .to_string();
    assert!(too_large.contains(&(MAX_QUEUE_CAPACITY + 1).to_string()));
    assert!(too_large.contains(&MAX_QUEUE_CAPACITY.to_string()));
    let budget = SchedulerError::QueueBudgetExceeded {
        workers: 2,
        queue_capacity: 3,
        max_slots: MAX_TOTAL_QUEUE_SLOTS,
    }
    .to_string();
    assert!(budget.contains('2'));
    assert!(budget.contains('3'));
    assert!(budget.contains(&MAX_TOTAL_QUEUE_SLOTS.to_string()));
    assert!(SchedulerError::SelfShutdown
        .to_string()
        .contains("own scheduler"));
    let spawn = SchedulerError::ThreadSpawn("no thread slots".to_string()).to_string();
    assert!(spawn.contains("no thread slots"));
    let worker = SchedulerError::WorkerPanicked("worker stopped".to_string()).to_string();
    assert!(worker.contains("worker stopped"));

    assert!(SubmitError::QueueFull.to_string().contains("full"));
    assert!(SubmitError::Shutdown.to_string().contains("shutting down"));
    let panicked = TaskError::Panicked("boom".to_string()).to_string();
    assert!(panicked.contains("boom"));
    assert!(TaskError::Cancelled.to_string().contains("cancelled"));
}

#[test]
fn edge_submit_rejected_panicking_job_destructor_returns_error() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1, 1)).expect("one-slot scheduler starts");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }))
        .expect("blocking job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("blocking job starts");
    scheduler
        .submit(Box::new(|| {}))
        .expect("filler occupies the bounded injector");

    let bomb = PanicOnDrop;
    let full = scheduler.submit(Box::new(move || {
        let _hold = bomb;
    }));
    assert_eq!(
        full,
        Err(SubmitError::QueueFull),
        "a rejected full-queue job with a panicking destructor must fail cleanly"
    );

    release_tx.send(()).expect("release blocking job");
    scheduler
        .shutdown()
        .expect("shutdown drains filler and joins the worker");

    let bomb = PanicOnDrop;
    let closed = scheduler.submit(Box::new(move || {
        let _hold = bomb;
    }));
    assert_eq!(
        closed,
        Err(SubmitError::Shutdown),
        "a rejected closed-scheduler job with a panicking destructor must fail cleanly"
    );
}

#[test]
fn edge_worker_unwind_isolates_queued_panicking_job_destructor() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1, 4)).expect("worker starts");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    scheduler
        .submit(Box::new(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }))
        .expect("blocking job submits");
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("blocking job starts");

    // Queue the drop bomb before the crashing job: FIFO refill places both in
    // the worker's local deque, and the owner's LIFO pop runs the crashing job
    // while the bomb is still queued for the deque's Drop path.
    let bomb = PanicOnDrop;
    scheduler
        .submit(Box::new(move || {
            let _hold = bomb;
        }))
        .expect("drop-bomb job queues");
    let (crash_started_tx, crash_started_rx) = mpsc::channel();
    scheduler
        .submit(Box::new(move || {
            let _ = crash_started_tx.send(());
            std::panic::panic_any(PanicOnDrop);
        }))
        .expect("crashing job queues");

    release_tx.send(()).expect("release blocking job");
    crash_started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("crashing job starts with the drop bomb still in the local deque");

    let outcome = scheduler.shutdown();
    assert!(
        matches!(outcome, Err(SchedulerError::WorkerPanicked(_))),
        "the crashing worker must still surface as WorkerPanicked, got: {outcome:?}"
    );
    let repeated = scheduler.shutdown();
    assert!(
        matches!(repeated, Err(SchedulerError::WorkerPanicked(_))),
        "a panicking destructor during deque drop must not wedge shutdown, got: {repeated:?}"
    );
}
