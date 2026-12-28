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
use std::time::{Duration, Instant};

use crate::reactor::{Reactor, ReactorError, Token};

/// One process-wide reactor drives every blocking-I/O completion wait, so
/// repeated calls do not create and destroy a backend descriptor each time.
static SHARED_IO_REACTOR: OnceLock<Option<Reactor>> = OnceLock::new();

fn shared_io_reactor() -> Option<&'static Reactor> {
    SHARED_IO_REACTOR
        .get_or_init(|| Reactor::new().ok())
        .as_ref()
}

/// The maximum number of dedicated blocking-I/O worker threads that may run
/// concurrently. Additional calls wait in a bounded queue that honours their
/// timeout instead of spawning an unbounded number of OS threads.
pub const MAX_DEDICATED_IO_WORKERS: usize = 16;

/// Slots reserved for timed blocking-I/O calls such as `network.get` and
/// `network.post`. No-timeout calls such as `files.read` cannot consume these,
/// so blocked file readers can never turn timed network calls into queue
/// failures.
const MAX_TIMED_DEDICATED_IO_WORKERS: usize = 8;

/// Slots reserved for no-timeout blocking-I/O calls such as `files.read`.
const MAX_UNTIMED_DEDICATED_IO_WORKERS: usize =
    MAX_DEDICATED_IO_WORKERS - MAX_TIMED_DEDICATED_IO_WORKERS;

/// The longest a no-timeout blocking-I/O call waits for a free worker slot
/// before returning [`TaskError::PoolBusy`].
///
/// A call that has acquired a slot still waits for its blocking syscall for as
/// long as it takes (`files.read` keeps its blocking contract), but queueing
/// cannot starve every later file read in the process forever when the untimed
/// pool is saturated by stuck descriptors.
pub const UNTIMED_IO_QUEUE_WAIT: Duration = Duration::from_secs(30);

/// Bounds concurrent dedicated blocking-I/O worker threads.
struct IoWorkerSemaphore {
    capacity: usize,
    available: Mutex<usize>,
    ready: Condvar,
}

impl IoWorkerSemaphore {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            available: Mutex::new(capacity),
            ready: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.capacity
    }

    fn acquire(self: &Arc<Self>, timeout: Option<Duration>) -> Option<IoWorkerPermit> {
        let started = Instant::now();
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if *available > 0 {
                *available -= 1;
                return Some(IoWorkerPermit {
                    semaphore: Arc::clone(self),
                });
            }
            match timeout {
                None => {
                    available = self
                        .ready
                        .wait(available)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(limit) => {
                    let remaining = limit.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        return None;
                    }
                    let (next, result) = self
                        .ready
                        .wait_timeout(available, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    available = next;
                    if result.timed_out() && *available == 0 {
                        return None;
                    }
                }
            }
        }
    }

    fn release(&self) {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *available = available.saturating_add(1).min(self.capacity);
        self.ready.notify_one();
    }
}

/// Releases one dedicated blocking-I/O worker slot when its thread exits.
struct IoWorkerPermit {
    semaphore: Arc<IoWorkerSemaphore>,
}

impl Drop for IoWorkerPermit {
    fn drop(&mut self) {
        self.semaphore.release();
    }
}

static SHARED_TIMED_IO_SEMAPHORE: OnceLock<Arc<IoWorkerSemaphore>> = OnceLock::new();
static SHARED_UNTIMED_IO_SEMAPHORE: OnceLock<Arc<IoWorkerSemaphore>> = OnceLock::new();

fn shared_io_semaphore(
    cell: &'static OnceLock<Arc<IoWorkerSemaphore>>,
    capacity: usize,
) -> Arc<IoWorkerSemaphore> {
    Arc::clone(cell.get_or_init(|| Arc::new(IoWorkerSemaphore::new(capacity))))
}

fn shared_timed_io_semaphore() -> Arc<IoWorkerSemaphore> {
    shared_io_semaphore(&SHARED_TIMED_IO_SEMAPHORE, MAX_TIMED_DEDICATED_IO_WORKERS)
}

fn shared_untimed_io_semaphore() -> Arc<IoWorkerSemaphore> {
    shared_io_semaphore(
        &SHARED_UNTIMED_IO_SEMAPHORE,
        MAX_UNTIMED_DEDICATED_IO_WORKERS,
    )
}

/// Returns the portion of `timeout` still left since `started`.
fn timeout_remaining(started: Instant, timeout: Option<Duration>) -> Option<Duration> {
    timeout.map(|limit| limit.saturating_sub(started.elapsed()))
}

/// The largest number of worker threads a scheduler accepts.
pub const MAX_WORKERS: usize = 64;

/// The default bounded capacity of each worker's local run queue.
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;

/// How long [`Scheduler::run_io_batch`] waits for a reactor completion signal
/// before returning [`TaskError::Timeout`] for tasks that have not finished.
pub const DEFAULT_IO_BATCH_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// The caller's bounded wait elapsed before the task produced a result.
    Timeout,
    /// No blocking-I/O worker slot became free before the caller's timeout.
    PoolBusy,
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskError::Panicked(message) => write!(formatter, "task panicked: {message}"),
            TaskError::Cancelled => write!(formatter, "task was cancelled"),
            TaskError::Timeout => write!(formatter, "task timed out waiting for completion"),
            TaskError::PoolBusy => {
                write!(
                    formatter,
                    "task timed out waiting for a free blocking I/O worker slot"
                )
            }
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
                Ok(handle) => {
                    #[cfg(test)]
                    TEST_SPAWNED_WORKERS.with(|slot| slot.set(slot.get() + 1));
                    handles.push(handle);
                }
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

    /// Whether every worker thread has exited and its join handle has been
    /// taken by a completed shutdown. Test-only evidence that teardown really
    /// joined the pool rather than merely requesting cancellation.
    #[cfg(test)]
    pub(crate) fn test_worker_teardown_complete(&self) -> bool {
        let handles_empty = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty();
        handles_empty && self.inner.live_workers.load(Ordering::Acquire) == 0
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

    /// Runs a batch on scheduler workers with an optional completion timeout.
    ///
    /// Callers from a worker thread are handled before this helper is reached.
    /// Unfinished slots become [`TaskError::Timeout`] when the limit elapses.
    fn run_batch_with_timeout<F, R>(
        &self,
        tasks: Vec<F>,
        timeout: Option<Duration>,
    ) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let total = tasks.len();
        if total == 0 {
            return Vec::new();
        }
        let batch = Arc::new(TaskBatch::new(total, Arc::clone(&self.inner), None));
        self.submit_batch(tasks, &batch);
        if batch.wait_until_done_with_timeout(timeout) {
            batch.take_results_with_missing(TaskError::Timeout)
        } else {
            batch.take_results()
        }
    }

    /// Runs a batch of blocking I/O tasks on scheduler workers and waits for
    /// their completion through the reactor event loop.
    ///
    /// Each closure runs on a worker thread so the blocking syscall never
    /// occupies the caller, while the calling thread parks on the shared
    /// process-wide [`Reactor`] for the manual completion handle signalled by
    /// the last finishing task. Results are returned in input order and a task
    /// panic is captured as [`TaskError::Panicked`] without losing the
    /// completion signal. The wait is bounded by [`DEFAULT_IO_BATCH_TIMEOUT`]
    /// so a stuck task yields [`TaskError::Timeout`] instead of parking the
    /// caller forever.
    pub fn run_io_batch<F, R>(&self, tasks: Vec<F>) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.run_io_batch_with_timeout(tasks, Some(DEFAULT_IO_BATCH_TIMEOUT))
    }

    /// Like [`Scheduler::run_io_batch`] but with an explicit reactor wait
    /// bound. `None` waits until the tasks complete; `Some(limit)` returns
    /// [`TaskError::Timeout`] for every task that has not produced a result
    /// when the limit elapses.
    pub fn run_io_batch_with_timeout<F, R>(
        &self,
        tasks: Vec<F>,
        timeout: Option<Duration>,
    ) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.run_io_batch_with(
            tasks,
            shared_io_reactor(),
            |reactor| reactor.manual(),
            |reactor, token, limit| reactor.park(token, limit).map(|_| ()),
            timeout,
        )
    }

    fn run_io_batch_with<F, R, M, W>(
        &self,
        tasks: Vec<F>,
        reactor: Option<&Reactor>,
        acquire_token: M,
        wait: W,
        timeout: Option<Duration>,
    ) -> Vec<TaskResult<R>>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
        M: FnOnce(&Reactor) -> Result<Token, ReactorError>,
        W: FnOnce(&Reactor, Token, Option<Duration>) -> Result<(), ReactorError>,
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
        let started = Instant::now();
        let Some(reactor) = reactor else {
            return self.run_batch_with_timeout(tasks, timeout_remaining(started, timeout));
        };
        let token = match acquire_token(reactor) {
            Ok(token) => token,
            Err(_) => {
                return self.run_batch_with_timeout(tasks, timeout_remaining(started, timeout))
            }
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
        match wait(reactor, token, timeout_remaining(started, timeout)) {
            Ok(()) => batch.take_results(),
            Err(ReactorError::Timeout) => {
                if batch.is_done() {
                    return batch.take_results();
                }
                // Release the manual handle and consume its terminal outcome
                // so a completion arriving later cannot leak an outcome.
                let _ = reactor.cancel(token);
                let _ = reactor.park(token, Some(Duration::ZERO));
                batch.take_results_with_missing(TaskError::Timeout)
            }
            Err(_) => {
                // The reactor could not drive the completion wait, but the
                // batch is already submitted; wait on the scheduler's condition
                // variable under the same timeout so a stuck task still yields
                // Timeout instead of parking the caller forever.
                let _ = reactor.cancel(token);
                let _ = reactor.park(token, Some(Duration::ZERO));
                if batch.wait_until_done_with_timeout(timeout_remaining(started, timeout)) {
                    batch.take_results_with_missing(TaskError::Timeout)
                } else {
                    batch.take_results()
                }
            }
        }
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
        let _ = self.wait_until_done_with_timeout(None);
    }

    /// Waits for completion or the optional limit. Returns `true` only when the
    /// limit elapsed while tasks were still outstanding and workers alive.
    fn wait_until_done_with_timeout(&self, timeout: Option<Duration>) -> bool {
        let _waiter = WaitCounter::new(&self.inner.batch_waiters);
        let started = Instant::now();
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
                return false;
            }
            match timeout {
                None => {
                    sched_state = self
                        .inner
                        .batch_progress
                        .wait(sched_state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(limit) => {
                    let left = limit.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return true;
                    }
                    let (next, _) = self
                        .inner
                        .batch_progress
                        .wait_timeout(sched_state, left)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    sched_state = next;
                }
            }
        }
    }

    fn is_done(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remaining
            == 0
    }

    fn take_results(&self) -> Vec<TaskResult<R>> {
        self.take_results_with_missing(TaskError::Cancelled)
    }

    fn take_results_with_missing(&self, missing: TaskError) -> Vec<TaskResult<R>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let results = std::mem::take(&mut state.results);
        results
            .into_iter()
            .map(|slot| slot.unwrap_or_else(|| Err(missing.clone())))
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

/// Removes a completed task result from its result slot, if present.
fn take_result_slot<T>(slot: &(Mutex<Option<TaskResult<T>>>, Condvar)) -> Option<TaskResult<T>> {
    slot.0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

/// Waits on a dedicated worker's result condition variable, bounded by the
/// optional timeout. Returns `None` only when a bound elapsed first.
fn wait_for_result_slot<T>(
    slot: &(Mutex<Option<TaskResult<T>>>, Condvar),
    timeout: Option<Duration>,
) -> Option<TaskResult<T>> {
    let started = Instant::now();
    let mut guard = slot
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if let Some(result) = guard.take() {
            return Some(result);
        }
        match timeout {
            None => {
                guard = slot
                    .1
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Some(limit) => {
                let remaining = limit.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return guard.take();
                }
                let (next, wait) = slot
                    .1
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
                if let Some(result) = guard.take() {
                    return Some(result);
                }
                if wait.timed_out() {
                    return None;
                }
            }
        }
    }
}

/// A fixed-size pool of persistent blocking-I/O worker threads fed by one
/// bounded-semaphore-guarded job queue. Workers are spawned once and reused so
/// repeated calls such as `files.read` or `network.get` do not create and detach
/// an OS thread per call while concurrency stays capped by the reserved
/// semaphores.
struct DedicatedIoPool {
    queue: Mutex<VecDeque<Job>>,
    ready: Condvar,
    workers: AtomicUsize,
}

impl DedicatedIoPool {
    fn new(capacity: usize) -> Arc<Self> {
        let pool = Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            workers: AtomicUsize::new(0),
        });
        for index in 0..capacity {
            let worker_pool = Arc::clone(&pool);
            let name = format!("redblue-blocking-io-{index}");
            if thread::Builder::new()
                .name(name)
                .spawn(move || worker_pool.worker_loop())
                .is_ok()
            {
                pool.workers.fetch_add(1, Ordering::AcqRel);
            }
        }
        pool
    }

    fn live_workers(&self) -> usize {
        self.workers.load(Ordering::Acquire)
    }

    fn submit(&self, work: Job) -> std::io::Result<()> {
        if self.live_workers() == 0 {
            drop_without_unwinding(work);
            return Err(std::io::Error::other(
                "no dedicated blocking I/O worker threads are available",
            ));
        }
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(work);
        self.ready.notify_one();
        Ok(())
    }

    fn worker_loop(&self) {
        loop {
            let job = {
                let mut queue = self
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                loop {
                    if let Some(job) = queue.pop_front() {
                        break job;
                    }
                    queue = self
                        .ready
                        .wait(queue)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            };
            let _worker_guard = DedicatedIoWorkerGuard::enter();
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
    }
}

thread_local! {
    /// True while the current thread is executing a job from the dedicated
    /// blocking-I/O pool, so a nested blocking call runs inline instead of
    /// queueing behind (or waiting on a permit held by) its own worker.
    static IN_DEDICATED_IO_WORKER: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Test-only count of scheduler worker threads spawned on this thread.
    static TEST_SPAWNED_WORKERS: Cell<usize> = const { Cell::new(0) };
}

/// Resets the test-only count of scheduler worker threads spawned on this
/// thread. Tests use it to prove a collection's worker reservation matches the
/// real OS threads it starts.
#[cfg(test)]
pub(crate) fn reset_test_spawned_workers() {
    TEST_SPAWNED_WORKERS.with(|slot| slot.set(0));
}

/// Number of scheduler worker threads spawned on this thread since the last
/// [`reset_test_spawned_workers`] call.
#[cfg(test)]
pub(crate) fn test_spawned_workers() -> usize {
    TEST_SPAWNED_WORKERS.with(Cell::get)
}

struct DedicatedIoWorkerGuard {
    previous: bool,
}

impl DedicatedIoWorkerGuard {
    fn enter() -> Self {
        let previous = IN_DEDICATED_IO_WORKER.with(|flag| flag.replace(true));
        Self { previous }
    }
}

impl Drop for DedicatedIoWorkerGuard {
    fn drop(&mut self) {
        IN_DEDICATED_IO_WORKER.with(|flag| flag.set(self.previous));
    }
}

fn on_dedicated_io_worker() -> bool {
    IN_DEDICATED_IO_WORKER.with(|flag| flag.get())
}

static SHARED_DEDICATED_IO_POOL: OnceLock<Arc<DedicatedIoPool>> = OnceLock::new();

fn shared_dedicated_io_pool() -> Arc<DedicatedIoPool> {
    Arc::clone(
        SHARED_DEDICATED_IO_POOL.get_or_init(|| DedicatedIoPool::new(MAX_DEDICATED_IO_WORKERS)),
    )
}

/// Submits one blocking-I/O job to the shared persistent worker pool.
fn dispatch_dedicated_io_worker(
    _name: &str,
    work: Box<dyn FnOnce() + Send + 'static>,
) -> std::io::Result<()> {
    shared_dedicated_io_pool().submit(work)
}

/// Runs one blocking I/O task on a persistent dedicated worker thread while the
/// calling thread parks on the shared reactor's manual completion handle.
///
/// Dedicated workers are capped by [`MAX_DEDICATED_IO_WORKERS`] across two
/// reserved pools: timed calls (`network.get` / `network.post`) and no-timeout
/// calls (`files.read`) each get a fixed budget, so blocked file readers can
/// never starve timed network calls and vice versa. Calls beyond a pool's cap
/// queue for a slot instead of spawning an unbounded number of OS threads; a
/// timed call returns [`TaskError::PoolBusy`] when its timeout elapses while a
/// no-timeout call waits at most [`UNTIMED_IO_QUEUE_WAIT`] for a slot and then
/// returns [`TaskError::PoolBusy`], so a saturated untimed pool cannot hang every
/// later file read in the process forever. The reactor wait keeps concurrent
/// calls parallel rather than serialising them behind a fixed two-worker pool.
/// A nested call made from a dedicated worker thread executes inline, so it
/// cannot deadlock waiting for a permit its own caller holds.
///
/// `timeout` bounds both the queue wait and the completion wait: when the
/// completion wait elapses the caller receives [`TaskError::Timeout`] and the
/// manual handle is cancelled so a later completion signal cannot leak an
/// outcome; `None` waits as long as the task does after obtaining a slot,
/// preserving the blocking contract of calls such as `files.read`. A timed-out
/// worker is left running but retains its slot permit until the task exits,
/// keeping the live thread count bounded. If the reactor or its manual handle
/// is unavailable the caller waits on the result condition variable under the
/// same timeout, and a worker dispatch failure runs the task inline on this
/// thread while keeping the slot permit until the inline call returns.
pub(crate) fn run_dedicated_io<T, F>(task: F, timeout: Option<Duration>) -> TaskResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    run_dedicated_io_on_pools(
        task,
        timeout,
        shared_timed_io_semaphore(),
        shared_untimed_io_semaphore(),
    )
}

/// Routes a call to its reserved worker pool: timed calls use the timed budget
/// and no-timeout calls use the untimed budget, so neither can starve the
/// other.
fn run_dedicated_io_on_pools<T, F>(
    task: F,
    timeout: Option<Duration>,
    timed: Arc<IoWorkerSemaphore>,
    untimed: Arc<IoWorkerSemaphore>,
) -> TaskResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let semaphore = match timeout {
        Some(_) => timed,
        None => untimed,
    };
    run_dedicated_io_with_semaphore(task, timeout, semaphore)
}

fn run_dedicated_io_with_semaphore<T, F>(
    task: F,
    timeout: Option<Duration>,
    semaphore: Arc<IoWorkerSemaphore>,
) -> TaskResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    run_dedicated_io_with(
        task,
        timeout,
        semaphore,
        shared_io_reactor(),
        |reactor, token, limit| reactor.park(token, limit).map(|_| ()),
        dispatch_dedicated_io_worker,
    )
}

fn run_dedicated_io_with<T, F, W, S>(
    task: F,
    timeout: Option<Duration>,
    semaphore: Arc<IoWorkerSemaphore>,
    reactor: Option<&Reactor>,
    wait: W,
    dispatch_worker: S,
) -> TaskResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    W: FnOnce(&Reactor, Token, Option<Duration>) -> Result<(), ReactorError>,
    S: FnOnce(&str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
{
    let queue_wait = timeout.unwrap_or(UNTIMED_IO_QUEUE_WAIT);
    run_dedicated_io_with_queue_wait(
        task,
        timeout,
        queue_wait,
        semaphore,
        reactor,
        wait,
        dispatch_worker,
    )
}

fn run_dedicated_io_with_queue_wait<T, F, W, S>(
    task: F,
    timeout: Option<Duration>,
    queue_wait: Duration,
    semaphore: Arc<IoWorkerSemaphore>,
    reactor: Option<&Reactor>,
    wait: W,
    dispatch_worker: S,
) -> TaskResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    W: FnOnce(&Reactor, Token, Option<Duration>) -> Result<(), ReactorError>,
    S: FnOnce(&str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
{
    if on_dedicated_io_worker() {
        return execute_task(task);
    }
    let started = Instant::now();
    let Some(permit) = semaphore.acquire(Some(queue_wait)) else {
        return Err(TaskError::PoolBusy);
    };
    let reactor_token =
        reactor.and_then(|reactor| reactor.manual().ok().map(|token| (reactor, token)));
    let task_slot = Arc::new(Mutex::new(Some(task)));
    let permit_slot = Arc::new(Mutex::new(Some(permit)));
    let result_slot: Arc<(Mutex<Option<TaskResult<T>>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let worker_signal = reactor_token.map(|(reactor, token)| (reactor.handle(), token));
    let worker_task = Arc::clone(&task_slot);
    let worker_permit = Arc::clone(&permit_slot);
    let worker_result = Arc::clone(&result_slot);
    let worker_work: Box<dyn FnOnce() + Send + 'static> = Box::new(move || {
        let _permit = worker_permit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let task = worker_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let result = match task {
            Some(task) => execute_task(task),
            None => Err(TaskError::Panicked(
                "blocking I/O task was already taken".to_string(),
            )),
        };
        {
            let (lock, ready) = &*worker_result;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            ready.notify_all();
        }
        if let Some((handle, token)) = worker_signal {
            let _ = handle.signal(token);
        }
    });
    if dispatch_worker("redblue-blocking-io", worker_work).is_err() {
        // The dispatch failed and dropped the closure without running it, so
        // the task is still in `task_slot` and the permit is still in
        // `permit_slot`. Release the manual handle and run it inline on this
        // thread, keeping the permit held until the inline call returns so a
        // concurrent caller cannot acquire the slot and exceed the pool cap.
        if let Some((reactor, token)) = reactor_token {
            let _ = reactor.cancel(token);
            let _ = reactor.park(token, Some(Duration::ZERO));
        }
        let inline_permit = permit_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let task = task_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let result = match task {
            Some(task) => execute_task(task),
            None => Err(TaskError::Cancelled),
        };
        drop(inline_permit);
        return result;
    }
    // The worker reports its result before signalling the reactor, so on a
    // successful park the result is already in the slot. A worker that outlives
    // a timeout keeps running detached; its permit keeps the total live worker
    // count bounded until the task exits.
    match reactor_token {
        Some((reactor, token)) => match wait(reactor, token, timeout_remaining(started, timeout)) {
            Ok(()) => match take_result_slot(&result_slot) {
                Some(result) => result,
                None => Err(TaskError::Panicked(
                    "the blocking I/O worker stopped before reporting a result".to_string(),
                )),
            },
            Err(ReactorError::Timeout) => {
                let completed = take_result_slot(&result_slot);
                let _ = reactor.cancel(token);
                let _ = reactor.park(token, Some(Duration::ZERO));
                match completed.or_else(|| take_result_slot(&result_slot)) {
                    Some(result) => result,
                    None => Err(TaskError::Timeout),
                }
            }
            Err(_) => {
                let _ = reactor.cancel(token);
                let _ = reactor.park(token, Some(Duration::ZERO));
                match wait_for_result_slot(&result_slot, timeout_remaining(started, timeout)) {
                    Some(result) => result,
                    None => Err(TaskError::Timeout),
                }
            }
        },
        None => match wait_for_result_slot(&result_slot, timeout_remaining(started, timeout)) {
            Some(result) => result,
            None => Err(TaskError::Timeout),
        },
    }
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
            |_, _, _| Err(ReactorError::Unsupported),
            None,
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
            |_, _, _| Ok(()),
            None,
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
            |_, _, _| {
                Err(ReactorError::Io {
                    operation: "injected wait",
                    message: "simulated reactor wait failure".to_string(),
                })
            },
            None,
        );
        assert_eq!(
            results,
            vec![Ok(5), Ok(6)],
            "a failed reactor wait still returns every submitted task result"
        );
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_timeout_bounds_unavailable_reactor_fallback() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let started = std::time::Instant::now();
        let results = scheduler.run_io_batch_with(
            vec![move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                9
            }],
            None,
            |_| Err(ReactorError::Unsupported),
            |_, _, _| Err(ReactorError::Unsupported),
            Some(Duration::from_millis(25)),
        );
        assert_eq!(
            results,
            vec![Err(TaskError::Timeout)],
            "the unavailable-reactor fallback must honour the supplied timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the fallback wait must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_timeout_bounds_refused_token_fallback() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let reactor = Reactor::new().expect("reactor starts");
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let started = std::time::Instant::now();
        let results = scheduler.run_io_batch_with(
            vec![move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                10
            }],
            Some(&reactor),
            |_| Err(ReactorError::TooManyHandles { max: 0 }),
            |_, _, _| Ok(()),
            Some(Duration::from_millis(25)),
        );
        assert_eq!(
            results,
            vec![Err(TaskError::Timeout)],
            "the refused-token fallback must honour the supplied timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the refused-token fallback must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_timeout_bounds_reactor_wait_failure_fallback() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let reactor = Reactor::new().expect("reactor starts");
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let started = std::time::Instant::now();
        let results = scheduler.run_io_batch_with(
            vec![move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                11
            }],
            Some(&reactor),
            |reactor| reactor.manual(),
            |_, _, _| {
                Err(ReactorError::Io {
                    operation: "injected wait",
                    message: "simulated reactor wait failure".to_string(),
                })
            },
            Some(Duration::from_millis(25)),
        );
        assert_eq!(
            results,
            vec![Err(TaskError::Timeout)],
            "the failed-wait fallback must honour the supplied timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the failed-wait fallback must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_run_io_batch_times_out_without_parking_forever() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
        let started = std::time::Instant::now();
        let results = scheduler.run_io_batch_with_timeout(
            vec![move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                9
            }],
            Some(Duration::from_millis(25)),
        );
        assert_eq!(
            results,
            vec![Err(TaskError::Timeout)],
            "a task that outlives the reactor wait reports a clean timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the bounded reactor wait must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
        scheduler.shutdown().expect("scheduler shuts down cleanly");
    }

    #[test]
    fn edge_dedicated_io_calls_do_not_starve_behind_blocked_workers() {
        let gate = Arc::new((Mutex::new((0usize, false)), Condvar::new()));
        let mut callers = Vec::new();
        for _ in 0..4 {
            let release = Arc::clone(&gate);
            callers.push(thread::spawn(move || {
                run_dedicated_io(
                    move || {
                        let (lock, condvar) = &*release;
                        let mut state =
                            lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.0 += 1;
                        condvar.notify_all();
                        while !state.1 {
                            state = condvar
                                .wait(state)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        42
                    },
                    Some(Duration::from_secs(5)),
                )
            }));
        }
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while state.0 < 4 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "all four dedicated I/O calls must start concurrently, only {} did",
                    state.0
                );
                let (next, timeout) = condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
                assert!(
                    !timeout.timed_out() || state.0 >= 4,
                    "only {} of four dedicated I/O calls started before the deadline",
                    state.0
                );
            }
            state.1 = true;
            condvar.notify_all();
        }
        for caller in callers {
            assert_eq!(
                caller.join().expect("caller thread joins"),
                Ok(42),
                "every concurrent blocking call completes on its own worker"
            );
        }
    }

    #[test]
    fn edge_dedicated_io_timeout_reports_clean_error() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let started = std::time::Instant::now();
        let result = run_dedicated_io(
            move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                5
            },
            Some(Duration::from_millis(20)),
        );
        assert_eq!(
            result,
            Err(TaskError::Timeout),
            "the dedicated I/O reactor wait returns a clean timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the bounded reactor wait must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
    }

    #[test]
    fn edge_dedicated_io_worker_cap_queues_and_honours_timeout() {
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let release = Arc::clone(&gate);
        let first_semaphore = Arc::clone(&semaphore);
        let first = thread::spawn(move || {
            run_dedicated_io_with_semaphore(
                move || {
                    let (lock, condvar) = &*release;
                    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.0 = true;
                    condvar.notify_all();
                    while !state.1 {
                        state = condvar
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    42
                },
                Some(Duration::from_secs(5)),
                first_semaphore,
            )
        });
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !state.0 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next, _) = condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
            assert!(
                state.0,
                "the first dedicated worker must start and hold the only slot"
            );
        }
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_flag = Arc::clone(&ran);
        let queued_started = std::time::Instant::now();
        let queued = run_dedicated_io_with_semaphore(
            move || {
                ran_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                7
            },
            Some(Duration::from_millis(25)),
            Arc::clone(&semaphore),
        );
        let queued_elapsed = queued_started.elapsed();
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.1 = true;
            condvar.notify_all();
        }
        assert_eq!(
            queued,
            Err(TaskError::PoolBusy),
            "a queued dedicated call must report a busy pool cleanly instead of spawning past the cap"
        );
        assert!(
            !ran.load(std::sync::atomic::Ordering::SeqCst),
            "a queued call that times out before acquiring a slot must not run"
        );
        assert!(
            queued_elapsed < Duration::from_secs(2),
            "the queued timeout must be bounded: {:?}",
            queued_elapsed
        );
        assert_eq!(
            first.join().expect("first caller joins"),
            Ok(42),
            "the first dedicated worker completes once released"
        );
        let third = run_dedicated_io_with_semaphore(|| 9, Some(Duration::from_secs(1)), semaphore);
        assert_eq!(
            third,
            Ok(9),
            "a slot released by a finished worker can be reused"
        );
    }

    #[test]
    fn edge_dedicated_io_reserves_timed_and_untimed_worker_pools() {
        let timed = shared_timed_io_semaphore();
        let untimed = shared_untimed_io_semaphore();
        assert!(
            !Arc::ptr_eq(&timed, &untimed),
            "timed network calls and no-timeout files.read calls must not share one worker pool"
        );
        let timed_capacity = timed.capacity();
        let untimed_capacity = untimed.capacity();
        assert_eq!(timed_capacity, MAX_TIMED_DEDICATED_IO_WORKERS);
        assert_eq!(untimed_capacity, MAX_UNTIMED_DEDICATED_IO_WORKERS);
        assert!(
            timed_capacity > 0,
            "the timed worker pool must reserve at least one slot"
        );
        assert!(
            untimed_capacity > 0,
            "the untimed worker pool must reserve at least one slot"
        );
        assert_eq!(
            timed_capacity + untimed_capacity,
            MAX_DEDICATED_IO_WORKERS,
            "the two reserved pools must stay within the process-wide worker cap"
        );
    }

    #[test]
    fn edge_dedicated_io_pools_isolate_blocked_untimed_and_timed_calls() {
        let timed = Arc::new(IoWorkerSemaphore::new(1));
        let untimed = Arc::new(IoWorkerSemaphore::new(1));
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let release_untimed = Arc::clone(&gate);
        let untimed_pool = Arc::clone(&untimed);
        let blocked_untimed = thread::spawn(move || {
            run_dedicated_io_on_pools(
                move || {
                    let (lock, condvar) = &*release_untimed;
                    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.0 = true;
                    condvar.notify_all();
                    while !state.1 {
                        state = condvar
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    31
                },
                None,
                Arc::new(IoWorkerSemaphore::new(1)),
                untimed_pool,
            )
        });
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !state.0 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "the blocked untimed worker must start before the deadline"
                );
                let (next, _) = condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        let timed_result = run_dedicated_io_on_pools(
            || 32,
            Some(Duration::from_millis(200)),
            Arc::clone(&timed),
            Arc::clone(&untimed),
        );
        assert_eq!(
            timed_result,
            Ok(32),
            "a blocked untimed worker must not occupy the reserved timed pool"
        );
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.1 = true;
            condvar.notify_all();
        }
        assert_eq!(
            blocked_untimed.join().expect("untimed caller joins"),
            Ok(31),
            "the untimed worker completes once released"
        );

        let timed_gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let release_timed = Arc::clone(&timed_gate);
        let timed_pool = Arc::clone(&timed);
        let blocked_timed = thread::spawn(move || {
            run_dedicated_io_on_pools(
                move || {
                    let (lock, condvar) = &*release_timed;
                    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.0 = true;
                    condvar.notify_all();
                    while !state.1 {
                        state = condvar
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    33
                },
                Some(Duration::from_secs(5)),
                timed_pool,
                Arc::new(IoWorkerSemaphore::new(1)),
            )
        });
        {
            let (lock, condvar) = &*timed_gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !state.0 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "the blocked timed worker must start before the deadline"
                );
                let (next, _) = condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        let untimed_result = run_dedicated_io_on_pools(
            || 34,
            None,
            Arc::new(IoWorkerSemaphore::new(1)),
            Arc::clone(&untimed),
        );
        assert_eq!(
            untimed_result,
            Ok(34),
            "a blocked timed worker must not occupy the reserved untimed pool"
        );
        {
            let (lock, condvar) = &*timed_gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.1 = true;
            condvar.notify_all();
        }
        assert_eq!(
            blocked_timed.join().expect("timed caller joins"),
            Ok(33),
            "the timed worker completes once released"
        );
    }

    #[test]
    fn edge_dedicated_io_falls_back_when_reactor_is_unavailable() {
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let result = run_dedicated_io_with(
            || 17,
            Some(Duration::from_secs(2)),
            semaphore,
            None,
            |_, _, _| Err(ReactorError::Unsupported),
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            result,
            Ok(17),
            "a missing reactor must fall back to the result condition variable and still return the result"
        );
    }

    #[test]
    fn edge_dedicated_io_falls_back_when_reactor_wait_fails() {
        let reactor = Reactor::new().expect("reactor starts");
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let result = run_dedicated_io_with(
            || 19,
            Some(Duration::from_secs(2)),
            semaphore,
            Some(&reactor),
            |_, _, _| {
                Err(ReactorError::Io {
                    operation: "injected wait",
                    message: "simulated reactor wait failure".to_string(),
                })
            },
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            result,
            Ok(19),
            "a failed reactor wait must fall back to the result condition variable and still return the result"
        );
    }

    #[test]
    fn edge_dedicated_io_falls_back_when_reactor_wait_is_cancelled() {
        let reactor = Reactor::new().expect("reactor starts");
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let result = run_dedicated_io_with(
            || 21,
            Some(Duration::from_secs(2)),
            semaphore,
            Some(&reactor),
            |_, _, _| Err(ReactorError::Cancelled),
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            result,
            Ok(21),
            "a cancelled reactor wait must fall back to the result condition variable and still return the result"
        );
    }

    #[test]
    fn edge_dedicated_io_timeout_bounds_unavailable_reactor_fallback() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let started = std::time::Instant::now();
        let result = run_dedicated_io_with(
            move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                25
            },
            Some(Duration::from_millis(25)),
            semaphore,
            None,
            |_, _, _| Err(ReactorError::Unsupported),
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            result,
            Err(TaskError::Timeout),
            "the unavailable-reactor fallback must honour the supplied timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the unavailable-reactor fallback must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
    }

    #[test]
    fn edge_dedicated_io_timeout_bounds_failed_reactor_wait_fallback() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::clone(&gate);
        let reactor = Reactor::new().expect("reactor starts");
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let started = std::time::Instant::now();
        let result = run_dedicated_io_with(
            move || {
                let (lock, condvar) = &*release;
                let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*open {
                    open = condvar
                        .wait(open)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                27
            },
            Some(Duration::from_millis(25)),
            semaphore,
            Some(&reactor),
            |_, _, _| {
                Err(ReactorError::Io {
                    operation: "injected wait",
                    message: "simulated reactor wait failure".to_string(),
                })
            },
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            result,
            Err(TaskError::Timeout),
            "the failed-wait fallback must honour the supplied timeout"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the failed-wait fallback must not park indefinitely: {:?}",
            started.elapsed()
        );
        {
            let (lock, condvar) = &*gate;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            condvar.notify_all();
        }
    }

    #[test]
    fn edge_dedicated_io_runs_inline_when_worker_spawn_fails() {
        let reactor = Reactor::new().expect("reactor starts");
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let queued_semaphore = Arc::clone(&semaphore);
        let result = run_dedicated_io_with(
            move || {
                let other_semaphore = Arc::clone(&queued_semaphore);
                let concurrent = thread::spawn(move || {
                    run_dedicated_io_with(
                        || 99,
                        Some(Duration::from_millis(50)),
                        other_semaphore,
                        None,
                        |_, _, _| Ok(()),
                        dispatch_dedicated_io_worker,
                    )
                });
                let concurrent = concurrent.join().expect("concurrent caller joins");
                assert_eq!(
                    concurrent,
                    Err(TaskError::PoolBusy),
                    "the permit must stay held while the inline task runs so the pool cap still holds"
                );
                23
            },
            Some(Duration::from_secs(2)),
            Arc::clone(&semaphore),
            Some(&reactor),
            |_, _, _| Ok(()),
            |_, work| {
                drop(work);
                Err(std::io::Error::other("simulated spawn failure"))
            },
        );
        assert_eq!(
            result,
            Ok(23),
            "a thread spawn failure must run the task inline and return its result"
        );
        let next = run_dedicated_io_with(
            || 24,
            Some(Duration::from_millis(200)),
            semaphore,
            None,
            |_, _, _| Ok(()),
            dispatch_dedicated_io_worker,
        );
        assert_eq!(
            next,
            Ok(24),
            "a failed spawn must release its worker slot for later calls"
        );
    }

    #[test]
    fn edge_dedicated_io_untimed_queue_wait_is_bounded_and_reports_pool_busy() {
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let release = Arc::clone(&gate);
        let first_semaphore = Arc::clone(&semaphore);
        let first = thread::spawn(move || {
            run_dedicated_io_with_queue_wait(
                move || {
                    let (lock, condvar) = &*release;
                    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.0 = true;
                    condvar.notify_all();
                    while !state.1 {
                        state = condvar
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    41
                },
                None,
                UNTIMED_IO_QUEUE_WAIT,
                first_semaphore,
                None,
                |_, _, _| Ok(()),
                dispatch_dedicated_io_worker,
            )
        });
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !state.0 {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "the blocking untimed worker must acquire the only slot before the deadline"
                );
                let (next, _) = condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
        }
        let queued_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let queued_flag = Arc::clone(&queued_ran);
        let started = std::time::Instant::now();
        let queued = run_dedicated_io_with_queue_wait(
            move || {
                queued_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                42
            },
            None,
            Duration::from_millis(25),
            Arc::clone(&semaphore),
            None,
            |_, _, _| Ok(()),
            dispatch_dedicated_io_worker,
        );
        let elapsed = started.elapsed();
        {
            let (lock, condvar) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.1 = true;
            condvar.notify_all();
        }
        assert_eq!(
            queued,
            Err(TaskError::PoolBusy),
            "a queued no-timeout call must return PoolBusy when its bounded queue wait elapses"
        );
        assert!(
            !queued_ran.load(std::sync::atomic::Ordering::SeqCst),
            "a queued untimed call that times out before acquiring a slot must not run"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the untimed queue wait bound must return promptly instead of hanging: {elapsed:?}"
        );
        assert!(
            UNTIMED_IO_QUEUE_WAIT > Duration::ZERO
                && UNTIMED_IO_QUEUE_WAIT <= Duration::from_secs(60),
            "the untimed queue wait must be a finite, documented cap"
        );
        assert_eq!(
            first.join().expect("blocked untimed caller joins"),
            Ok(41),
            "the blocking untimed call still completes once released"
        );
    }

    #[test]
    fn edge_dedicated_io_reuses_persistent_workers_without_thread_churn() {
        let mut thread_ids = std::collections::HashSet::new();
        for _ in 0..32 {
            let id = run_dedicated_io(|| thread::current().id(), Some(Duration::from_secs(5)))
                .expect("dedicated call completes");
            thread_ids.insert(id);
        }
        assert!(
            thread_ids.len() <= MAX_DEDICATED_IO_WORKERS,
            "dedicated I/O must run on a bounded pool, saw {} distinct threads",
            thread_ids.len()
        );
        assert!(
            thread_ids.len() < 32,
            "dedicated I/O must reuse persistent workers instead of spawning one thread per call, saw {} distinct threads",
            thread_ids.len()
        );
    }

    #[test]
    fn edge_dedicated_io_nested_call_on_worker_runs_inline() {
        let semaphore = Arc::new(IoWorkerSemaphore::new(1));
        let inner_semaphore = Arc::clone(&semaphore);
        let result = run_dedicated_io_with_semaphore(
            move || {
                let outer_thread = thread::current().id();
                let inner = run_dedicated_io_with_semaphore(
                    move || (thread::current().id(), 77),
                    Some(Duration::from_millis(200)),
                    Arc::clone(&inner_semaphore),
                );
                let (inner_thread, value) = inner.expect("nested call succeeds inline");
                assert_eq!(
                    inner_thread, outer_thread,
                    "a nested blocking call on a dedicated worker must run inline on the same thread"
                );
                value
            },
            Some(Duration::from_secs(2)),
            semaphore,
        );
        assert_eq!(
            result,
            Ok(77),
            "a nested blocking call must not self-deadlock waiting for its own permit"
        );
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
