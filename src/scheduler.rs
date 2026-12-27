//! Bounded multi-worker fiber run queue with Chase-Lev work stealing.
//!
//! Phase 169 adds the M:N side of the fiber runtime: a fixed pool of worker
//! threads, one bounded Chase-Lev deque per worker, and a work-stealing loop.
//! The deque is lock-free on the hot path: the owning worker pushes and pops
//! from the top, while idle workers steal from the bottom with a compare-exchange
//! on the top index. Shutdown is deterministic: cancellation stops new work,
//! queued work is dropped and reported as cancelled, and every worker is joined
//! before a non-worker shutdown call returns (a worker calling shutdown on its
//! own scheduler is rejected with `SchedulerError::SelfShutdown`).

use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{fence, AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::Duration;

use crate::reactor::{Reactor, ReactorError, Token};

/// One process-wide reactor drives every blocking-I/O completion wait, so
/// repeated calls do not create and destroy a backend descriptor each time.
static SHARED_IO_REACTOR: OnceLock<Option<Reactor>> = OnceLock::new();

fn shared_io_reactor() -> Option<&'static Reactor> {
    SHARED_IO_REACTOR
        .get_or_init(|| Reactor::new().ok())
        .as_ref()
}

/// The largest number of worker threads a scheduler accepts.
pub const MAX_WORKERS: usize = 64;

/// The default bounded capacity of each worker's local run queue.
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;

/// The largest local queue capacity a scheduler or deque accepts.
///
/// A deque allocates one atomic pointer slot per entry up front, so an
/// unbounded capacity would let a caller reserve arbitrary memory.
pub const MAX_QUEUE_CAPACITY: usize = 1_000_000;

/// The largest total number of queue slots (`workers * queue_capacity`) a
/// scheduler accepts.
///
/// Each slot is an `AtomicPtr` (8 bytes on 64-bit targets), so this caps the
/// scheduler's eager queue allocation at roughly 8 MiB before thread stacks.
/// The per-field bounds alone would allow `64 * 1_000_000` slots, which is far
/// too much memory for constrained hosts.
pub const MAX_TOTAL_QUEUE_SLOTS: usize = 1_000_000;

/// A unit of work submitted to the scheduler.
pub type Job = Box<dyn FnOnce() + Send + 'static>;

/// The result of one task run through [`Scheduler::run_batch`].
pub type TaskResult<T> = Result<T, TaskError>;

/// Scheduler configuration: a bounded worker count and queue capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerConfig {
    pub workers: usize,
    pub queue_capacity: usize,
}

impl SchedulerConfig {
    /// Builds a configuration with explicit worker and per-worker queue bounds.
    pub fn new(workers: usize, queue_capacity: usize) -> Self {
        Self {
            workers,
            queue_capacity,
        }
    }

    /// Builds a configuration with the default per-worker queue capacity.
    pub fn with_workers(workers: usize) -> Self {
        Self {
            workers,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
        }
    }

    /// Checks the bounds before any thread or queue is allocated.
    pub fn validate(&self) -> Result<(), SchedulerError> {
        if self.workers == 0 {
            return Err(SchedulerError::ZeroWorkers);
        }
        if self.workers > MAX_WORKERS {
            return Err(SchedulerError::TooManyWorkers {
                requested: self.workers,
                max: MAX_WORKERS,
            });
        }
        if self.queue_capacity == 0 {
            return Err(SchedulerError::ZeroQueueCapacity);
        }
        if self.queue_capacity > MAX_QUEUE_CAPACITY {
            return Err(SchedulerError::QueueCapacityTooLarge {
                requested: self.queue_capacity,
                max: MAX_QUEUE_CAPACITY,
            });
        }
        match self.workers.checked_mul(self.queue_capacity) {
            Some(total) if total <= MAX_TOTAL_QUEUE_SLOTS => {}
            _ => {
                return Err(SchedulerError::QueueBudgetExceeded {
                    workers: self.workers,
                    queue_capacity: self.queue_capacity,
                    max_slots: MAX_TOTAL_QUEUE_SLOTS,
                });
            }
        }
        Ok(())
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        let available = thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1);
        Self {
            workers: available.clamp(1, MAX_WORKERS),
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
        }
    }
}

/// Configuration or lifecycle failures reported by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    ZeroWorkers,
    TooManyWorkers {
        requested: usize,
        max: usize,
    },
    ZeroQueueCapacity,
    QueueCapacityTooLarge {
        requested: usize,
        max: usize,
    },
    QueueBudgetExceeded {
        workers: usize,
        queue_capacity: usize,
        max_slots: usize,
    },
    SelfShutdown,
    ThreadSpawn(String),
    WorkerPanicked(String),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchedulerError::ZeroWorkers => {
                write!(formatter, "a scheduler needs at least one worker thread")
            }
            SchedulerError::TooManyWorkers { requested, max } => write!(
                formatter,
                "scheduler worker count {requested} exceeds the bound of {max}"
            ),
            SchedulerError::ZeroQueueCapacity => {
                write!(formatter, "a scheduler queue needs a non-zero capacity")
            }
            SchedulerError::QueueCapacityTooLarge { requested, max } => write!(
                formatter,
                "scheduler queue capacity {requested} exceeds the bound of {max}"
            ),
            SchedulerError::QueueBudgetExceeded {
                workers,
                queue_capacity,
                max_slots,
            } => write!(
                formatter,
                "scheduler queue allocation of {workers} workers x {queue_capacity} slots exceeds the total slot budget of {max_slots}"
            ),
            SchedulerError::SelfShutdown => write!(
                formatter,
                "a scheduler worker cannot shut down its own scheduler"
            ),
            SchedulerError::ThreadSpawn(message) => {
                write!(formatter, "could not start a scheduler worker: {message}")
            }
            SchedulerError::WorkerPanicked(message) => {
                write!(
                    formatter,
                    "a scheduler worker stopped unexpectedly: {message}"
                )
            }
        }
    }
}

impl std::error::Error for SchedulerError {}

/// Why [`Scheduler::submit`] refused a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    /// The bounded submission queue was at capacity.
    QueueFull,
    /// The scheduler was cancelled or shutting down.
    Shutdown,
}

impl fmt::Display for SubmitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SubmitError::QueueFull => write!(formatter, "the scheduler submission queue is full"),
            SubmitError::Shutdown => write!(formatter, "the scheduler is shutting down"),
        }
    }
}

impl std::error::Error for SubmitError {}

/// How one scheduled task ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// The task panicked. The worker stayed alive and the message is captured.
    Panicked(String),
    /// The task was still queued when the scheduler was cancelled or shut down.
    Cancelled,
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskError::Panicked(message) => write!(formatter, "task panicked: {message}"),
            TaskError::Cancelled => write!(formatter, "task was cancelled"),
        }
    }
}

impl std::error::Error for TaskError {}

/// A cache-line padded atomic, kept separate so owner and thief indices do not
/// share a cache line on small worker counts.
#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> CachePadded<T> {
    fn new(value: T) -> Self {
        Self(value)
    }
}

/// Shared state of a bounded Chase-Lev work-stealing deque.
///
/// Owner mutations are exposed only through [`ChaseLevDeque`], which is a
/// unique, `!Sync` owner handle whose `push`/`pop` require `&mut self`.
/// Concurrent access goes through [`DequeStealer`], which only exposes `steal`
/// and length queries.
struct DequeInner<T> {
    top: CachePadded<AtomicUsize>,
    bottom: CachePadded<AtomicUsize>,
    slots: Box<[AtomicPtr<T>]>,
    capacity: usize,
    _owns: PhantomData<T>,
}

// SAFETY: values in the deque are moved between threads, never aliased; the
// atomics only transfer ownership of each heap allocation to one winner.
unsafe impl<T: Send> Send for DequeInner<T> {}
// SAFETY: the owner end is reachable only through `ChaseLevDeque`, which is
// `!Sync` and requires `&mut self` for push/pop. The only shared method is
// `steal`, whose compare-exchange hands each allocation to at most one thief.
unsafe impl<T: Send> Sync for DequeInner<T> {}

impl<T> DequeInner<T> {
    fn new(capacity: usize) -> Result<Self, SchedulerError> {
        if capacity == 0 {
            return Err(SchedulerError::ZeroQueueCapacity);
        }
        if capacity > MAX_QUEUE_CAPACITY {
            return Err(SchedulerError::QueueCapacityTooLarge {
                requested: capacity,
                max: MAX_QUEUE_CAPACITY,
            });
        }
        let slots = (0..capacity)
            .map(|_| AtomicPtr::new(ptr::null_mut()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Ok(Self {
            top: CachePadded::new(AtomicUsize::new(0)),
            bottom: CachePadded::new(AtomicUsize::new(0)),
            slots,
            capacity,
            _owns: PhantomData,
        })
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn len(&self) -> usize {
        let bottom = self.bottom.0.load(Ordering::Acquire);
        let top = self.top.0.load(Ordering::Acquire);
        let len = bottom.wrapping_sub(top);
        if len > self.capacity {
            0
        } else {
            len
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push(&self, value: T) -> Result<(), T> {
        let bottom = self.bottom.0.load(Ordering::Relaxed);
        let top = self.top.0.load(Ordering::Acquire);
        if bottom.wrapping_sub(top) >= self.capacity {
            return Err(value);
        }
        let slot = &self.slots[bottom % self.capacity];
        let pointer = Box::into_raw(Box::new(value));
        slot.store(pointer, Ordering::Relaxed);
        self.bottom
            .0
            .store(bottom.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    fn pop(&self) -> Option<T> {
        let bottom = self.bottom.0.load(Ordering::Relaxed);
        let top = self.top.0.load(Ordering::Relaxed);
        if bottom == top {
            return None;
        }
        let new_bottom = bottom.wrapping_sub(1);
        self.bottom.0.store(new_bottom, Ordering::Relaxed);
        // SeqCst fence: orders the owner's bottom decrement before the top
        // check, pairing with the thief's SeqCst fence. Without this pair a
        // thief could observe a stale bottom and claim the slot the owner took.
        fence(Ordering::SeqCst);
        let observed_top = self.top.0.load(Ordering::Relaxed);
        if observed_top <= new_bottom {
            let slot = &self.slots[new_bottom % self.capacity];
            let pointer = slot.load(Ordering::Relaxed);
            if observed_top == new_bottom {
                if self
                    .top
                    .0
                    .compare_exchange(
                        observed_top,
                        observed_top.wrapping_add(1),
                        Ordering::SeqCst,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    self.bottom
                        .0
                        .store(observed_top.wrapping_add(1), Ordering::Relaxed);
                    if pointer.is_null() {
                        None
                    } else {
                        // SAFETY: this owner won the last-item compare-exchange
                        // and is the only thread that can own this pointer.
                        Some(unsafe { *Box::from_raw(pointer) })
                    }
                } else {
                    // A thief won the last item; restore the empty bottom.
                    self.bottom
                        .0
                        .store(observed_top.wrapping_add(1), Ordering::Relaxed);
                    None
                }
            } else if pointer.is_null() {
                // The deque never stores null for an active slot; return cleanly
                // instead of dereferencing the null pointer if one is observed.
                None
            } else {
                // SAFETY: `bottom` was decremented past `new_bottom`, reserving
                // this slot for the owner; the paired fences stop a thief from
                // claiming it after decrement.
                Some(unsafe { *Box::from_raw(pointer) })
            }
        } else {
            // Stealers emptied the deque after the bottom was decremented.
            self.bottom.0.store(bottom, Ordering::Relaxed);
            None
        }
    }

    fn steal(&self) -> Option<T> {
        let top = self.top.0.load(Ordering::Acquire);
        // SeqCst fence: if this steal is ordered after the owner's pop fence,
        // the subsequent bottom load must observe the owner's decrement.
        fence(Ordering::SeqCst);
        let bottom = self.bottom.0.load(Ordering::Acquire);
        let len = bottom.wrapping_sub(top);
        if len == 0 || len > self.capacity {
            return None;
        }
        let slot = &self.slots[top % self.capacity];
        let pointer = slot.load(Ordering::Relaxed);
        if pointer.is_null() {
            return None;
        }
        if self
            .top
            .0
            .compare_exchange(
                top,
                top.wrapping_add(1),
                Ordering::SeqCst,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            // SAFETY: the winning compare-exchange transfers exclusive
            // ownership of the pointer loaded before the CAS to this thief.
            Some(unsafe { *Box::from_raw(pointer) })
        } else {
            None
        }
    }
}

/// A bounded Chase-Lev work-stealing deque's unique owner handle.
///
/// Only the owning thread may call [`push`](Self::push) and [`pop`](Self::pop),
/// and both require exclusive `&mut self`. The owner handle is `!Sync`, so safe
/// code cannot call owner operations concurrently through an `Arc`. Create any
/// number of [`DequeStealer`] handles with [`stealer`](Self::stealer) to let
/// other threads steal from the opposite end concurrently.
///
/// The owner end is LIFO and the thief end is FIFO, matching the usual
/// work-stealing locality: a worker consumes its newest work while idle workers
/// take the oldest work from the bottom.
///
/// Slots are atomic pointers into individual heap allocations. A loser in a
/// last-item race only discards the raw pointer it loaded; exactly the thread
/// that wins ownership converts it back into a value, so a value is never
/// dropped twice and a stale thief never dereferences a freed allocation.
pub struct ChaseLevDeque<T> {
    inner: Arc<DequeInner<T>>,
    // `Cell` is `Send` but `!Sync`, making the owner handle `!Sync` while
    // keeping it movable to its owning worker thread.
    _owner: PhantomData<Cell<()>>,
}

impl<T> ChaseLevDeque<T> {
    /// Creates an empty bounded deque with `capacity` slots.
    pub fn new(capacity: usize) -> Result<Self, SchedulerError> {
        Ok(Self {
            inner: Arc::new(DequeInner::new(capacity)?),
            _owner: PhantomData,
        })
    }

    /// Creates a shareable thief handle for this deque.
    pub fn stealer(&self) -> DequeStealer<T> {
        DequeStealer {
            inner: Arc::clone(&self.inner),
        }
    }

    /// The bounded number of values the deque can hold.
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// The current number of queued values, saturated to `0` during a
    /// transient concurrent pop/steal update.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether no values are currently queued.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Pushes `value` at the owner end, returning it unchanged when full.
    ///
    /// Only the owning thread may push, enforced by `&mut self` and `!Sync`.
    pub fn push(&mut self, value: T) -> Result<(), T> {
        self.inner.push(value)
    }

    /// Pops the newest value at the owner end, or `None` when empty.
    ///
    /// Only the owning thread may pop. A thief racing for the last value is
    /// settled by a compare-exchange on `top`: exactly one side receives it.
    pub fn pop(&mut self) -> Option<T> {
        self.inner.pop()
    }

    /// Steals the oldest value from the thief end, or `None` when empty or a
    /// competing owner/thief took it first.
    pub fn steal(&self) -> Option<T> {
        self.inner.steal()
    }
}

/// A shareable handle that may only steal from a [`ChaseLevDeque`].
///
/// Any number of these handles may call [`steal`](Self::steal) concurrently.
/// It deliberately exposes no owner mutations.
pub struct DequeStealer<T> {
    inner: Arc<DequeInner<T>>,
}

impl<T> Clone for DequeStealer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> DequeStealer<T> {
    /// The bounded number of values the deque can hold.
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// The current number of queued values, saturated to `0` during a
    /// transient concurrent pop/steal update.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether no values are currently queued.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Steals the oldest value from the thief end, or `None` when empty or a
    /// competing owner/thief took it first.
    ///
    /// Any number of idle workers may call this concurrently; a failed
    /// compare-exchange simply reports that no value was claimed.
    pub fn steal(&self) -> Option<T> {
        self.inner.steal()
    }
}

impl<T> Drop for ChaseLevDeque<T> {
    fn drop(&mut self) {
        while let Some(value) = self.pop() {
            drop_without_unwinding(value);
        }
    }
}

impl<T> fmt::Debug for ChaseLevDeque<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChaseLevDeque")
            .field("capacity", &self.capacity())
            .field("len", &self.len())
            .finish()
    }
}

impl<T> fmt::Debug for DequeStealer<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DequeStealer")
            .field("capacity", &self.capacity())
            .field("len", &self.len())
            .finish()
    }
}

struct SchedState {
    injector: VecDeque<Job>,
    idle_waiters: usize,
}

struct SchedulerInner {
    stealers: Vec<DequeStealer<Job>>,
    queue_capacity: usize,
    cancelled: AtomicBool,
    shutdown: AtomicBool,
    live_workers: AtomicUsize,
    capacity_waiters: AtomicUsize,
    batch_waiters: AtomicUsize,
    submit_gate: Mutex<()>,
    state: Mutex<SchedState>,
    wake: Condvar,
    space_ready: Condvar,
    batch_progress: Condvar,
}

enum PushOutcome {
    Pushed,
    Full(Job),
    Closed(Job),
}

impl SchedulerInner {
    fn is_closed(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.shutdown.load(Ordering::Acquire)
            || self.live_workers.load(Ordering::Acquire) == 0
    }

    fn notify_idle_workers(&self, state: &SchedState) {
        if state.idle_waiters > 0 {
            self.wake.notify_all();
        }
    }

    fn request_cancel(&self) {
        let _gate = self
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.cancelled.store(true, Ordering::SeqCst);
        let _state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.wake.notify_all();
        self.space_ready.notify_all();
    }

    /// Waits until the bounded injector has room for another job or the
    /// scheduler is closed, so batch submission backpressure never depends on
    /// completion of work that was never enqueued.
    fn wait_for_capacity(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.is_closed() && state.injector.len() >= self.queue_capacity {
            let _waiter = WaitCounter::new(&self.capacity_waiters);
            while !self.is_closed() && state.injector.len() >= self.queue_capacity {
                state = self
                    .space_ready
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
    }

    fn drain_queued(&self, worker_index: usize, local: &mut ChaseLevDeque<Job>) {
        let count = self.stealers.len();
        loop {
            let mut drained = false;
            let injected: Vec<Job> = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.injector.drain(..).collect()
            };
            for job in injected {
                drop_job(job);
                drained = true;
            }
            while let Some(job) = local.pop() {
                drop_job(job);
                drained = true;
            }
            for offset in 1..count {
                let victim = (worker_index + offset) % count;
                if let Some(job) = self.stealers[victim].steal() {
                    drop_job(job);
                    drained = true;
                }
            }
            if !drained {
                break;
            }
        }
    }

    /// Drains any remaining jobs after every worker thread has been joined.
    ///
    /// This uses only thief-side `steal` operations, so it can never violate
    /// the owner-only invariant of a live worker.
    fn drain_all(&self) {
        let injected: Vec<Job> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.injector.drain(..).collect()
        };
        for job in injected {
            drop_job(job);
        }
        for stealer in &self.stealers {
            while let Some(job) = stealer.steal() {
                drop_job(job);
            }
        }
    }
}

/// Drops a value without letting a panicking destructor unwind through worker
/// or shutdown bookkeeping.
fn drop_without_unwinding<T>(value: T) {
    let _ = catch_unwind(AssertUnwindSafe(move || drop(value)));
}

/// Counts a caller parked on one of the scheduler's wait paths for the
/// lifetime of the guard.
struct WaitCounter<'a>(&'a AtomicUsize);

impl<'a> WaitCounter<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}

impl Drop for WaitCounter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Decrements the live worker count when a worker thread exits, normally or
/// by unwinding, and wakes any parked callers once the last worker is gone.
struct LiveWorkerGuard {
    inner: Arc<SchedulerInner>,
}

impl Drop for LiveWorkerGuard {
    fn drop(&mut self) {
        let previous = self.inner.live_workers.fetch_sub(1, Ordering::SeqCst);
        if previous == 1 {
            let _state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.inner.wake.notify_all();
            self.inner.space_ready.notify_all();
            self.inner.batch_progress.notify_all();
        }
    }
}

/// Drops a queued job without letting a panicking captured-value destructor
/// unwind through worker or shutdown bookkeeping.
fn drop_job(job: Job) {
    drop_without_unwinding(job);
}

/// A handle that can cancel a scheduler from another thread without owning it.
#[derive(Clone)]
pub struct CancelHandle {
    inner: Arc<SchedulerInner>,
}

impl CancelHandle {
    /// Requests cancellation. Queued tasks are dropped without running and
    /// resolve as [`TaskError::Cancelled`].
    pub fn cancel(&self) {
        self.inner.request_cancel();
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }
}

/// A bounded multi-worker work-stealing scheduler.
///
/// The scheduler owns a fixed set of worker threads and one bounded
/// [`ChaseLevDeque`] per worker. Workers pop their own newest task, then steal
/// from the bottom of their peers' deques. `run_batch` returns results in input
/// order and captures panics so one failed task cannot kill a worker.
pub struct Scheduler {
    inner: Arc<SchedulerInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    worker_ids: Vec<ThreadId>,
    lifecycle: Mutex<LifecyclePhase>,
    lifecycle_done: Condvar,
}

enum LifecyclePhase {
    Idle,
    InProgress(ThreadId),
    Done(Result<(), SchedulerError>),
}

struct LifecycleGuard<'a> {
    scheduler: &'a Scheduler,
    finished: bool,
}

impl<'a> LifecycleGuard<'a> {
    fn finish(mut self, result: Result<(), SchedulerError>) {
        self.finished = true;
        self.scheduler.set_done(result);
    }
}

impl Drop for LifecycleGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.scheduler.set_done(Err(SchedulerError::WorkerPanicked(
                "shutdown unwound before completing worker teardown".to_string(),
            )));
        }
    }
}

impl Scheduler {
    /// Starts a scheduler with the given worker and queue bounds.
    pub fn new(config: SchedulerConfig) -> Result<Self, SchedulerError> {
        config.validate()?;
        let mut deques = Vec::with_capacity(config.workers);
        let mut stealers = Vec::with_capacity(config.workers);
        for _ in 0..config.workers {
            let deque = ChaseLevDeque::new(config.queue_capacity)?;
            stealers.push(deque.stealer());
            deques.push(deque);
        }
        let inner = Arc::new(SchedulerInner {
            stealers,
            queue_capacity: config.queue_capacity,
            cancelled: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            live_workers: AtomicUsize::new(0),
            capacity_waiters: AtomicUsize::new(0),
            batch_waiters: AtomicUsize::new(0),
            submit_gate: Mutex::new(()),
            state: Mutex::new(SchedState {
                injector: VecDeque::new(),
                idle_waiters: 0,
            }),
            wake: Condvar::new(),
            space_ready: Condvar::new(),
            batch_progress: Condvar::new(),
        });
        let mut handles = Vec::with_capacity(config.workers);
        for (index, deque) in deques.into_iter().enumerate() {
            let worker_inner = Arc::clone(&inner);
            let builder = thread::Builder::new().name(format!("redblue-fiber-worker-{index}"));
            inner.live_workers.fetch_add(1, Ordering::SeqCst);
            match builder.spawn(move || worker_loop(worker_inner, index, deque)) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    inner.live_workers.fetch_sub(1, Ordering::SeqCst);
                    inner.request_cancel();
                    for handle in handles {
                        let _ = handle.join();
                    }
                    inner.drain_all();
                    return Err(SchedulerError::ThreadSpawn(error.to_string()));
                }
            }
        }
        let worker_ids = handles.iter().map(|handle| handle.thread().id()).collect();
        Ok(Self {
            inner,
            workers: Mutex::new(handles),
            worker_ids,
            lifecycle: Mutex::new(LifecyclePhase::Idle),
            lifecycle_done: Condvar::new(),
        })
    }

    /// The number of worker threads in this scheduler.
    pub fn worker_count(&self) -> usize {
        self.inner.stealers.len()
    }

    /// A cloneable cancellation handle for this scheduler.
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            inner: Arc::clone(&self.inner),
        }
    }

    /// The number of callers currently parked waiting for injector capacity.
    pub fn blocked_on_capacity(&self) -> usize {
        self.inner.capacity_waiters.load(Ordering::Acquire)
    }

    /// The number of batches currently waiting for task results.
    pub fn waiting_batches(&self) -> usize {
        self.inner.batch_waiters.load(Ordering::Acquire)
    }

    /// Requests cancellation without joining the workers yet.
    ///
    /// Queued tasks are dropped and reported as cancelled; running tasks finish
    /// or observe cancellation through their own [`CancelHandle`].
    pub fn cancel(&self) {
        self.inner.request_cancel();
    }

    /// Submits one job, failing cleanly when all bounded queues are full or the
    /// scheduler is closed.
    pub fn submit(&self, job: Job) -> Result<(), SubmitError> {
        match self.try_push(job) {
            PushOutcome::Pushed => Ok(()),
            PushOutcome::Full(job) => {
                drop_job(job);
                Err(SubmitError::QueueFull)
            }
            PushOutcome::Closed(job) => {
                drop_job(job);
                Err(SubmitError::Shutdown)
            }
        }
    }

    /// Runs a batch of isolated tasks and returns one result per input, in
    /// input order.
    ///
    /// A task that panics yields [`TaskError::Panicked`] without taking down
    /// its worker, and a task still queued at cancellation/shutdown yields
    /// [`TaskError::Cancelled`]. Submission honours the bounded queues: when
    /// the submission queue is full, the batch waits for injector capacity or
    /// scheduler closure before submitting more work. Calling this from one of
    /// the scheduler's own worker threads runs the batch inline on that worker
    /// instead of blocking the worker on work only it could execute.
    pub fn run_batch<F, R>(&self, tasks: Vec<F>) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let total = tasks.len();
        if total == 0 {
            return Vec::new();
        }
        if self.worker_ids.contains(&thread::current().id()) {
            if self.inner.is_closed() {
                for task in tasks {
                    drop_without_unwinding(task);
                }
                return (0..total).map(|_| Err(TaskError::Cancelled)).collect();
            }
            return tasks.into_iter().map(execute_task).collect();
        }
        let batch = Arc::new(TaskBatch::new(total, Arc::clone(&self.inner), None));
        self.submit_batch(tasks, &batch);
        batch.wait_until_done();
        batch.take_results()
    }

    /// Runs a batch of blocking I/O tasks on scheduler workers and waits for
    /// their completion through the reactor event loop.
    ///
    /// Each closure runs on a worker thread so the blocking syscall never
    /// occupies the caller, while the calling thread parks on the shared
    /// process-wide [`Reactor`] for the manual completion handle signalled by
    /// the last finishing task. Results are returned in input order and a task
    /// panic is captured as [`TaskError::Panicked`] without losing the
    /// completion signal.
    pub fn run_io_batch<F, R>(&self, tasks: Vec<F>) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.run_io_batch_with(
            tasks,
            shared_io_reactor(),
            |reactor| reactor.manual(),
            |reactor, token| reactor.park(token, None).map(|_| ()),
        )
    }

    fn run_io_batch_with<F, R, M, W>(
        &self,
        tasks: Vec<F>,
        reactor: Option<&Reactor>,
        acquire_token: M,
        wait: W,
    ) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
        M: FnOnce(&Reactor) -> Result<Token, ReactorError>,
        W: FnOnce(&Reactor, Token) -> Result<(), ReactorError>,
    {
        let total = tasks.len();
        if total == 0 {
            return Vec::new();
        }
        if self.worker_ids.contains(&thread::current().id()) {
            if self.inner.is_closed() {
                for task in tasks {
                    drop_without_unwinding(task);
                }
                return (0..total).map(|_| Err(TaskError::Cancelled)).collect();
            }
            return tasks.into_iter().map(execute_task).collect();
        }
        let Some(reactor) = reactor else {
            return self.run_batch(tasks);
        };
        let token = match acquire_token(reactor) {
            Ok(token) => token,
            Err(_) => return self.run_batch(tasks),
        };
        let handle = reactor.handle();
        let completion = Box::new(move || {
            let _ = handle.signal(token);
        });
        let batch = Arc::new(TaskBatch::new(
            total,
            Arc::clone(&self.inner),
            Some(completion),
        ));
        self.submit_batch(tasks, &batch);
        if wait(reactor, token).is_err() {
            // The reactor could not drive the completion wait, but the batch
            // is already submitted; wait on the scheduler's condition variable
            // so no task result is ever lost, then release the manual handle.
            let _ = reactor.cancel(token);
            let _ = reactor.park(token, Some(Duration::ZERO));
            batch.wait_until_done();
        }
        batch.take_results()
    }

    fn submit_batch<F, R>(&self, tasks: Vec<F>, batch: &Arc<TaskBatch<R>>)
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let mut jobs: VecDeque<Job> = tasks
            .into_iter()
            .enumerate()
            .map(|(index, task)| {
                let guard = CompletionGuard::new(Arc::clone(batch), index);
                Box::new(move || {
                    let result = execute_task(task);
                    guard.complete(result);
                }) as Job
            })
            .collect();

        while let Some(job) = jobs.pop_front() {
            match self.try_push(job) {
                PushOutcome::Pushed => {}
                PushOutcome::Full(job) => {
                    jobs.push_front(job);
                    if self.inner.is_closed() {
                        for pending in jobs.drain(..) {
                            drop_job(pending);
                        }
                        break;
                    }
                    self.inner.wait_for_capacity();
                }
                PushOutcome::Closed(job) => {
                    drop_job(job);
                    for pending in jobs.drain(..) {
                        drop_job(pending);
                    }
                    break;
                }
            }
        }
    }

    /// Cancels queued work, joins every worker, and drops any remaining queued
    /// jobs.
    ///
    /// Calling this repeatedly or concurrently from multiple non-worker
    /// threads is safe: shutdown is serialised, every waiting caller observes
    /// the same result, and the queues are drained only after all workers have
    /// been joined. Calling it from one of this scheduler's own worker threads
    /// requests cancellation and returns [`SchedulerError::SelfShutdown`]
    /// without taking or dropping any worker handle, so a later non-worker
    /// shutdown still joins every worker.
    pub fn shutdown(&self) -> Result<(), SchedulerError> {
        let current = thread::current().id();
        self.inner.request_cancel();
        self.inner.shutdown.store(true, Ordering::SeqCst);
        if self.worker_ids.contains(&current) {
            return Err(SchedulerError::SelfShutdown);
        }

        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &*lifecycle {
                LifecyclePhase::Idle => {
                    *lifecycle = LifecyclePhase::InProgress(current);
                    break;
                }
                LifecyclePhase::InProgress(owner) => {
                    if *owner == current {
                        // Re-entrant shutdown on the owning caller cannot wait
                        // for itself; report it instead of deadlocking.
                        return Err(SchedulerError::SelfShutdown);
                    }
                    lifecycle = self
                        .lifecycle_done
                        .wait(lifecycle)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                LifecyclePhase::Done(result) => return result.clone(),
            }
        }
        drop(lifecycle);
        let guard = LifecycleGuard {
            scheduler: self,
            finished: false,
        };

        let handles = {
            let mut guard = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut panicked = None;
        for handle in handles {
            if let Err(payload) = handle.join() {
                panicked = Some(panic_message(payload));
            }
        }
        self.inner.drain_all();
        let result = match panicked {
            Some(message) => Err(SchedulerError::WorkerPanicked(message)),
            None => Ok(()),
        };
        guard.finish(result.clone());
        result
    }

    fn set_done(&self, result: Result<(), SchedulerError>) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *lifecycle = LifecyclePhase::Done(result);
        self.lifecycle_done.notify_all();
    }

    fn try_push(&self, job: Job) -> PushOutcome {
        let _gate = self
            .inner
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.is_closed() {
            return PushOutcome::Closed(job);
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.injector.len() >= self.inner.queue_capacity {
            return PushOutcome::Full(job);
        }
        state.injector.push_back(job);
        self.inner.notify_idle_workers(&state);
        PushOutcome::Pushed
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn worker_loop(inner: Arc<SchedulerInner>, index: usize, mut local: ChaseLevDeque<Job>) {
    let _alive = LiveWorkerGuard {
        inner: Arc::clone(&inner),
    };
    loop {
        if inner.cancelled.load(Ordering::Acquire) {
            inner.drain_queued(index, &mut local);
            break;
        }
        if let Some(job) = local.pop() {
            run_worker_job(job);
            continue;
        }
        if let Some(job) = steal_from_peers(&inner, index) {
            run_worker_job(job);
            continue;
        }
        if refill_local_from_injector(&inner, &mut local) {
            continue;
        }
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.cancelled.load(Ordering::Acquire) {
            drop(state);
            inner.drain_queued(index, &mut local);
            break;
        }
        if !state.injector.is_empty() || inner.stealers.iter().any(|stealer| !stealer.is_empty()) {
            drop(state);
            continue;
        }
        state.idle_waiters += 1;
        let mut state = inner
            .wake
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.idle_waiters -= 1;
        drop(state);
    }
}

/// Moves a bounded batch of injected jobs into this worker's local deque so
/// their execution can be stolen from the owner end. The worker owns its local
/// deque, so this is the only place external submissions enter a local queue.
fn refill_local_from_injector(inner: &SchedulerInner, local: &mut ChaseLevDeque<Job>) -> bool {
    let mut state = inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut transferred = 0usize;
    while let Some(job) = state.injector.pop_front() {
        match local.push(job) {
            Ok(()) => {
                transferred += 1;
            }
            Err(job) => {
                state.injector.push_front(job);
                break;
            }
        }
    }
    if transferred > 0 {
        inner.notify_idle_workers(&state);
        inner.space_ready.notify_all();
    }
    let has_local = !local.is_empty();
    drop(state);
    has_local
}

fn steal_from_peers(inner: &SchedulerInner, index: usize) -> Option<Job> {
    let count = inner.stealers.len();
    if count <= 1 {
        return None;
    }
    for offset in 1..count {
        let victim = (index + offset) % count;
        if let Some(job) = inner.stealers[victim].steal() {
            return Some(job);
        }
    }
    None
}

fn run_worker_job(job: Job) {
    let _ = catch_unwind(AssertUnwindSafe(job));
}

struct BatchState<R> {
    results: Vec<Option<TaskResult<R>>>,
    remaining: usize,
}

struct TaskBatch<R> {
    state: Mutex<BatchState<R>>,
    inner: Arc<SchedulerInner>,
    on_complete: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl<R> TaskBatch<R> {
    fn new(
        total: usize,
        inner: Arc<SchedulerInner>,
        on_complete: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        Self {
            state: Mutex::new(BatchState {
                results: (0..total).map(|_| None).collect(),
                remaining: total,
            }),
            inner,
            on_complete: Mutex::new(on_complete),
        }
    }

    fn complete(&self, index: usize, result: TaskResult<R>) {
        let mut updated = false;
        let mut finished = false;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(slot) = state.results.get_mut(index) {
                if slot.is_none() {
                    *slot = Some(result);
                    state.remaining = state.remaining.saturating_sub(1);
                    updated = true;
                    finished = state.remaining == 0;
                }
            }
        }
        if updated {
            // Synchronise with waiters through the scheduler state mutex so a
            // completion cannot be lost between a waiter's check and its park.
            {
                let _sched = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                self.inner.batch_progress.notify_all();
            }
            if finished {
                let callback = self
                    .on_complete
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if let Some(callback) = callback {
                    callback();
                }
            }
        }
    }

    fn wait_until_done(&self) {
        let _waiter = WaitCounter::new(&self.inner.batch_waiters);
        let mut sched_state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            let remaining = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remaining;
            if remaining == 0 || self.inner.live_workers.load(Ordering::Acquire) == 0 {
                break;
            }
            sched_state = self
                .inner
                .batch_progress
                .wait(sched_state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn take_results(&self) -> Vec<TaskResult<R>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let results = std::mem::take(&mut state.results);
        results
            .into_iter()
            .map(|slot| slot.unwrap_or(Err(TaskError::Cancelled)))
            .collect()
    }
}

struct CompletionGuard<R> {
    batch: Arc<TaskBatch<R>>,
    index: usize,
    armed: bool,
}

impl<R> CompletionGuard<R> {
    fn new(batch: Arc<TaskBatch<R>>, index: usize) -> Self {
        Self {
            batch,
            index,
            armed: true,
        }
    }

    fn complete(mut self, result: TaskResult<R>) {
        self.armed = false;
        self.batch.complete(self.index, result);
    }
}

impl<R> Drop for CompletionGuard<R> {
    fn drop(&mut self) {
        if self.armed {
            self.batch.complete(self.index, Err(TaskError::Cancelled));
        }
    }
}

fn execute_task<F, R>(task: F) -> TaskResult<R>
where
    F: FnOnce() -> R,
{
    match catch_unwind(AssertUnwindSafe(task)) {
        Ok(value) => Ok(value),
        Err(payload) => Err(TaskError::Panicked(panic_message(payload))),
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    let message = if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "task panicked".to_string()
    };
    drop_without_unwinding(payload);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_bounded_deque_refuses_overflow_and_keeps_its_value() {
        let mut deque = ChaseLevDeque::new(2).expect("queue starts");
        assert_eq!(deque.capacity(), 2);
        assert!(deque.is_empty());
        assert_eq!(deque.pop(), None);
        assert_eq!(deque.steal(), None);

        deque.push(10).expect("first push fits");
        deque.push(20).expect("second push fits");
        assert_eq!(deque.len(), 2);
        assert_eq!(
            deque.push(30),
            Err(30),
            "a full bounded deque must return the refused value unchanged"
        );
        assert_eq!(deque.len(), 2);

        assert_eq!(deque.steal(), Some(10), "thieves take the oldest value");
        assert_eq!(deque.pop(), Some(20), "the owner takes the newest value");
        assert_eq!(deque.pop(), None);
    }

    #[test]
    fn edge_run_io_batch_falls_back_when_reactor_is_unavailable() {
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let results = scheduler.run_io_batch_with(
            vec![|| 11, || 22],
            None,
            |_| Err(ReactorError::Unsupported),
            |_, _| Err(ReactorError::Unsupported),
        );
        assert_eq!(
            results,
            vec![Ok(11), Ok(22)],
            "a missing reactor falls back to the scheduler batch path"
        );
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_falls_back_when_manual_token_is_refused() {
        let reactor = Reactor::new().expect("reactor starts");
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let results = scheduler.run_io_batch_with(
            vec![|| 3, || 4],
            Some(&reactor),
            |_| Err(ReactorError::TooManyHandles { max: 0 }),
            |_, _| Ok(()),
        );
        assert_eq!(
            results,
            vec![Ok(3), Ok(4)],
            "a refused manual handle falls back without losing task results"
        );
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_falls_back_when_reactor_wait_fails() {
        let reactor = Reactor::new().expect("reactor starts");
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let results = scheduler.run_io_batch_with(
            vec![|| 5, || {
                thread::sleep(Duration::from_millis(20));
                6
            }],
            Some(&reactor),
            |reactor| reactor.manual(),
            |_, _| {
                Err(ReactorError::Io {
                    operation: "injected wait",
                    message: "simulated reactor wait failure".to_string(),
                })
            },
        );
        assert_eq!(
            results,
            vec![Ok(5), Ok(6)],
            "a failed reactor wait still returns every submitted task result"
        );
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_owner_pop_and_steal_race_for_the_last_item_once() {
        for round in 0..64 {
            let mut deque = ChaseLevDeque::new(1).expect("queue starts");
            deque.push(round).expect("one item fits");
            let thief_deque = deque.stealer();
            let thief = thread::spawn(move || thief_deque.steal());
            let owner = deque.pop();
            let stolen = thief.join().expect("thief thread joins");
            assert_eq!(
                owner.is_some() as usize + stolen.is_some() as usize,
                1,
                "exactly one side must receive the last item"
            );
            assert_eq!(owner.or(stolen), Some(round));
            assert_eq!(deque.pop(), None);
            assert_eq!(deque.steal(), None);
        }
    }
}
