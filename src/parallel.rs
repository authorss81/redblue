//! Shared validation for structured `parallel` scopes.
//!
//! `parallel.run` accepts either a list of zero-argument functions or the
//! functions as separate arguments. Every child is joined before the scope
//! returns, so no child outlives the block that started it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::error::{Error, Span};
use crate::value::{FunctionValue, Value, ValueKind};

/// The runtime module that spells structured parallel execution.
pub(crate) const MODULE: &str = "parallel";

/// Receiver name the compiler uses for the native `parallel for each` statement.
///
/// A program identifier cannot contain `$`, so a `set parallel to ...` binding
/// or declared module cannot shadow the contextual loop's own primitive call.
pub(crate) const NATIVE_SYNTAX_RECEIVER: &str = "$parallel";

/// The most child tasks one `parallel.run` scope may start at once. A bound
/// rather than a guess: every child is a live worker thread until joined.
pub(crate) const MAX_PARALLEL_CHILDREN: usize = 64;

/// The most live parallel worker threads one program may hold across nested
/// scopes, so a scope started inside every child cannot multiply threads
/// without bound.
pub(crate) const MAX_LIVE_PARALLEL_WORKERS: usize = 256;

/// A refusal from `parallel.run`.
#[derive(Debug)]
pub(crate) enum ParallelFailure {
    Runtime(String),
    Limit(String),
}

impl ParallelFailure {
    pub(crate) fn into_error(self, span: Span) -> Error {
        match self {
            ParallelFailure::Runtime(message) => Error::Runtime(message, span),
            ParallelFailure::Limit(message) => Error::Limit(message, span),
        }
    }
}

fn runtime(message: impl Into<String>) -> ParallelFailure {
    ParallelFailure::Runtime(message.into())
}

/// A step counter shared by a parent and every parallel descendant. Charging
/// uses a compare-and-swap so concurrent children cannot spend past the
/// program's one step budget.
pub(crate) type SharedStepBudget = Arc<AtomicUsize>;

/// Charges one step against `shared`, returning the new total, or `None` once
/// the program's `max_steps` budget is exhausted.
pub(crate) fn charge_shared_step(shared: &SharedStepBudget, max_steps: usize) -> Option<usize> {
    loop {
        let used = shared.load(Ordering::Acquire);
        if used >= max_steps {
            return None;
        }
        let next = used + 1;
        if shared
            .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Some(next);
        }
    }
}

/// The deterministic step allowance for chunk `chunk_index` of `chunk_count`,
/// partitioning `remaining_steps` across the chunks so their combined in-flight
/// work can never exceed the remaining program budget.
///
/// The split depends only on the chunk count and remaining budget, never on
/// thread scheduling, so which item exhausts the budget stays deterministic.
pub(crate) fn planned_chunk_step_allowance(
    remaining_steps: usize,
    chunk_index: usize,
    chunk_count: usize,
) -> usize {
    if chunk_count == 0 || chunk_index >= chunk_count {
        return 0;
    }
    let base = remaining_steps / chunk_count;
    let extra = remaining_steps % chunk_count;
    base + usize::from(chunk_index < extra)
}

/// The step counter a chunk item starts from, given the start of the chunk's
/// allocated step window and the steps already spent by earlier items of the
/// same chunk.
///
/// Each chunk gets a deterministic share of the remaining program budget via
/// [`planned_chunk_step_allowance`], so a chunk's window starts at
/// `max_steps - allowance` and its items advance through that window. The
/// sum of all chunk allowances is at most the remaining budget, so no chunk
/// can spend another chunk's share and the total in-flight work cannot exceed
/// the program budget.
pub(crate) fn next_chunk_step_start(
    chunk_start: usize,
    chunk_consumed: usize,
    max_steps: usize,
) -> usize {
    chunk_start.saturating_add(chunk_consumed).min(max_steps)
}

/// Advances a shared step budget by `amount` without moving it backwards or
/// past `max_steps`.
///
/// Collection workers charge private counters so their item outcomes are
/// deterministic; this folds the ordered merge's accepted steps back into an
/// enclosing scope's shared budget.
pub(crate) fn advance_shared_steps(shared: &SharedStepBudget, amount: usize, max_steps: usize) {
    if amount == 0 {
        return;
    }
    let mut current = shared.load(Ordering::Acquire);
    loop {
        let next = current.saturating_add(amount).min(max_steps);
        if next == current {
            return;
        }
        match shared.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(observed) => current = observed,
        }
    }
}

/// Adds the bytes one finished item buffered to its chunk's running output
/// total, clamped to `limit`.
pub(crate) fn accumulate_output_bytes(buffered: usize, lines: &[String], limit: usize) -> usize {
    lines.iter().fold(buffered, |total, line| {
        total
            .saturating_add(line.len().saturating_add(1))
            .min(limit)
    })
}

/// A real program-wide cap on the bytes retained by parallel collection
/// workers while a collection call is in flight.
///
/// The gate hands output admission to chunks in deterministically increasing
/// chunk order: chunk `i` may charge bytes only after every earlier chunk has
/// finished, and only one chunk can charge at a time. The bytes retained by
/// finished chunks stay counted, so the sum of every chunk's buffered output
/// plus the parent's already-committed output can never exceed the program
/// output limit, regardless of how many chunks run concurrently. A later chunk
/// that needs output waits on the condition variable until its turn, which
/// keeps admission independent of thread scheduling while still letting
/// output-free work run in parallel.
pub(crate) struct ChunkOutputGate {
    state: Mutex<ChunkOutputState>,
    ready: Condvar,
}

struct ChunkOutputState {
    limit: usize,
    used: usize,
    base_full: bool,
    next_chunk: usize,
    done: Vec<bool>,
}

impl ChunkOutputGate {
    pub(crate) fn new(
        base_bytes: usize,
        base_full: bool,
        chunk_count: usize,
        limit: usize,
    ) -> Self {
        Self {
            state: Mutex::new(ChunkOutputState {
                limit,
                used: base_bytes.min(limit),
                base_full,
                next_chunk: 0,
                done: vec![false; chunk_count],
            }),
            ready: Condvar::new(),
        }
    }

    /// Charges `amount` output bytes for `chunk_index`, waiting until every
    /// earlier chunk has finished. Returns false without changing the count
    /// when the program output limit would be exceeded.
    pub(crate) fn charge(&self, chunk_index: usize, amount: usize) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if chunk_index >= state.done.len() {
            return false;
        }
        while chunk_index > state.next_chunk {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if chunk_index < state.next_chunk || state.base_full {
            return false;
        }
        let Some(next) = state.used.checked_add(amount) else {
            return false;
        };
        if next > state.limit {
            return false;
        }
        state.used = next;
        true
    }

    /// Marks `chunk_index` finished, releasing the next chunk's output turn.
    pub(crate) fn finish(&self, chunk_index: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if chunk_index >= state.done.len() || state.done[chunk_index] {
            return;
        }
        state.done[chunk_index] = true;
        while state.next_chunk < state.done.len() && state.done[state.next_chunk] {
            state.next_chunk += 1;
        }
        drop(state);
        self.ready.notify_all();
    }

    /// Bytes currently accounted against the aggregate output cap.
    pub(crate) fn used(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .used
    }

    /// Whether the parent's output budget was already full when this gate was
    /// created.
    pub(crate) fn base_is_full(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .base_full
    }
}

/// Marks one chunk finished when its task ends, including on unwind, so a
/// later chunk waiting for its output turn cannot hang.
pub(crate) struct ChunkOutputGuard {
    gate: Arc<ChunkOutputGate>,
    index: usize,
}

impl ChunkOutputGuard {
    pub(crate) fn new(gate: Arc<ChunkOutputGate>, index: usize) -> Self {
        Self { gate, index }
    }
}

impl Drop for ChunkOutputGuard {
    fn drop(&mut self) {
        self.gate.finish(self.index);
    }
}

/// The step-budget refusal message shared by both engines.
pub(crate) fn step_budget_message(max_steps: usize) -> String {
    format!("Step budget of {max_steps} reached before the program finished")
}

/// Charges `amount` bytes to one VM's private output budget, returning `false`
/// and marking the budget full once `limit` would be exceeded.
///
/// A parallel worker gets a private copy seeded with the parent's committed
/// output bytes, so worker admission never depends on thread timing; the
/// ordered merge in the parent remains the sole owner of program-wide output
/// admission.
pub(crate) fn charge_output_budget(
    output_bytes: &mut usize,
    output_full: &mut bool,
    amount: usize,
    limit: usize,
) -> bool {
    if *output_full || (*output_bytes).saturating_add(amount) > limit {
        *output_full = true;
        return false;
    }
    *output_bytes = (*output_bytes).saturating_add(amount);
    true
}

/// Whether `error` is the program-wide output-limit refusal.
pub(crate) fn is_output_limit_error(error: &Error, limit: usize) -> bool {
    matches!(error, Error::Limit(message, _) if *message == crate::fiber::output_limit_message(limit))
}

/// Reads the child functions of a `parallel.run` call.
pub(crate) fn parse_tasks(args: &[Value]) -> Result<Vec<FunctionValue>, ParallelFailure> {
    let values: Vec<&Value> = if args.len() == 1 {
        match args[0].kind() {
            ValueKind::List(items) => items.iter().collect(),
            ValueKind::Function(_) => vec![&args[0]],
            _ => {
                return Err(runtime(format!(
                    "parallel.run expects a list of functions or function arguments, got {}",
                    args[0]
                )))
            }
        }
    } else {
        args.iter().collect()
    };
    if values.len() > MAX_PARALLEL_CHILDREN {
        return Err(ParallelFailure::Limit(format!(
            "parallel.run: at most {MAX_PARALLEL_CHILDREN} child tasks may run in one scope, got {}",
            values.len()
        )));
    }
    let mut functions = Vec::with_capacity(values.len());
    for value in values {
        match value.kind() {
            ValueKind::Function(function) => {
                if !function.params.is_empty() {
                    return Err(runtime(format!(
                        "parallel.run expects zero-argument functions, got '{}' which expects {} parameter(s)",
                        function.name,
                        function.params.len()
                    )));
                }
                functions.push((**function).clone());
            }
            _ => {
                return Err(runtime(format!(
                    "parallel.run requires functions, got {value}"
                )))
            }
        }
    }
    Ok(functions)
}

/// The most OS worker threads one `parallel for each` / `parallel.map` /
/// `parallel.reduce` call starts through the work-stealing scheduler.
pub(crate) const MAX_WORK_STEAL_WORKERS: usize = 16;

/// One collection pipeline call (`parallel.map`, `parallel.for_each` or
/// `parallel.reduce`), after its arguments have been validated.
pub(crate) struct CollectionCall {
    pub items: Vec<Value>,
    pub function: FunctionValue,
    pub start: Option<Value>,
}

/// Validates the list and callback arguments of a collection pipeline call.
pub(crate) fn parse_collection_call(
    method: &str,
    args: &[Value],
) -> Result<CollectionCall, ParallelFailure> {
    let expected_params = if method == "reduce" { 2 } else { 1 };
    let allowed = if method == "reduce" { 2..=3 } else { 2..=2 };
    if !allowed.contains(&args.len()) {
        return Err(runtime(format!(
            "parallel.{method} expects {} argument(s), got {}",
            if method == "reduce" { "2 or 3" } else { "2" },
            args.len()
        )));
    }
    let items = match args[0].kind() {
        ValueKind::List(list) => list.iter().cloned().collect(),
        other => {
            return Err(runtime(format!(
                "parallel.{method} expects a list as its first argument, got {}",
                other.type_name()
            )))
        }
    };
    let function = match args[1].kind() {
        ValueKind::Function(function) => (**function).clone(),
        other => {
            return Err(runtime(format!(
                "parallel.{method} expects a function as its second argument, got {}",
                other.type_name()
            )))
        }
    };
    if function.params.len() != expected_params {
        return Err(runtime(format!(
            "parallel.{method} expects a function with {expected_params} parameter(s), got '{}' which expects {}",
            function.name,
            function.params.len()
        )));
    }
    let start = if method == "reduce" {
        args.get(2).cloned()
    } else {
        None
    };
    Ok(CollectionCall {
        items,
        function,
        start,
    })
}

/// The most chunks one collection call partitions its items into. The split is
/// a pure function of the item count so the ordered merge of per-item outcomes
/// cannot vary with the machine's core count or which worker steals which
/// chunk.
pub(crate) const MAX_WORK_STEAL_CHUNKS: usize = 64;

/// The bounded OS worker count a collection call starts for `len` items.
pub(crate) fn planned_workers(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let available = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    available
        .clamp(1, MAX_WORK_STEAL_WORKERS)
        .min(len)
        .min(MAX_WORK_STEAL_CHUNKS)
}

/// Splits `len` items into work-stealing chunks. The partition depends only on
/// the item count, never on core count or scheduling, so the ordered merge of
/// per-item outcomes is deterministic.
pub(crate) fn planned_chunks(len: usize) -> Vec<std::ops::Range<usize>> {
    if len == 0 {
        return Vec::new();
    }
    let target_chunks = len.min(MAX_WORK_STEAL_CHUNKS);
    let base = len / target_chunks;
    let extra = len % target_chunks;
    let mut chunks = Vec::with_capacity(target_chunks);
    let mut start = 0usize;
    for index in 0..target_chunks {
        let size = base + usize::from(index < extra);
        chunks.push(start..start + size);
        start += size;
    }
    chunks
}

/// Plans one collection call's chunks and reserves its real OS worker threads
/// against the program-wide live-worker cap. A single chunk runs on the
/// calling thread without spawning, so it reserves no worker thread. The
/// returned reservation releases its slots on drop.
pub(crate) fn plan_collection(
    len: usize,
    program: &Arc<crate::channel::ChannelProgram>,
) -> Result<
    (
        Vec<std::ops::Range<usize>>,
        usize,
        crate::channel::CollectionWorkerReservation,
    ),
    String,
> {
    let chunks = planned_chunks(len);
    let workers = planned_workers(len);
    let requested_threads = if chunks.len() <= 1 {
        0
    } else {
        workers
            .clamp(1, chunks.len())
            .min(crate::scheduler::MAX_WORKERS)
    };
    let reservation = program.reserve_collection_workers(requested_threads)?;
    let granted = reservation.workers();
    Ok((chunks, granted, reservation))
}

/// Runs chunk tasks on the phase-169 Chase-Lev work-stealing scheduler and
/// returns their results in submission order.
pub(crate) fn run_work_stealing<R>(
    mut tasks: Vec<Box<dyn FnOnce() -> R + Send + 'static>>,
    workers: usize,
) -> Result<Vec<R>, String>
where
    R: Send + 'static,
{
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let first = tasks.remove(0);
    if tasks.is_empty() {
        return match std::panic::catch_unwind(std::panic::AssertUnwindSafe(first)) {
            Ok(value) => Ok(vec![value]),
            Err(_) => Err("parallel loop worker failed: task panicked".to_string()),
        };
    }
    // The first task runs on the calling thread while the remaining tasks run
    // on the scheduler pool. Ordered output admission lets chunk `i` emit only
    // after chunks `0..i` finish; keeping chunk zero on the caller guarantees
    // that chain always makes progress even when every pool worker is waiting
    // on an earlier chunk's turn.
    let (first_result, rest_result) = std::thread::scope(|scope| {
        let rest = scope.spawn(move || run_work_stealing_rest(tasks, workers));
        let first_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(first));
        let rest_result = match rest.join() {
            Ok(result) => result,
            Err(_) => Err("parallel loop worker failed: task panicked".to_string()),
        };
        (first_result, rest_result)
    });
    let first_value = match first_result {
        Ok(value) => value,
        Err(_) => return Err("parallel loop worker failed: task panicked".to_string()),
    };
    let rest_values = rest_result?;
    let mut values = Vec::with_capacity(rest_values.len() + 1);
    values.push(first_value);
    values.extend(rest_values);
    Ok(values)
}

fn run_work_stealing_rest<R>(
    tasks: Vec<Box<dyn FnOnce() -> R + Send + 'static>>,
    workers: usize,
) -> Result<Vec<R>, String>
where
    R: Send + 'static,
{
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let worker_count = workers
        .clamp(1, tasks.len())
        .min(crate::scheduler::MAX_WORKERS);
    let scheduler =
        crate::scheduler::Scheduler::new(crate::scheduler::SchedulerConfig::new(worker_count, 256))
            .map_err(|error| format!("parallel loop could not start its worker pool: {error}"))?;
    let results = scheduler.run_batch(tasks);
    let shutdown = scheduler.shutdown();
    let mut values = Vec::with_capacity(results.len());
    for result in results {
        match result {
            Ok(value) => values.push(value),
            Err(error) => return Err(format!("parallel loop worker failed: {error}")),
        }
    }
    if let Err(error) = shutdown {
        return Err(format!(
            "parallel loop worker pool failed to shut down: {error}"
        ));
    }
    Ok(values)
}

/// One item's ordered output lines, outcome, and cancellation state from a
/// parallel collection.
pub(crate) struct ItemOutcome {
    pub output: Vec<String>,
    pub result: Result<Value, Error>,
    /// Whether the failure in `result` was induced by cancelling this scope
    /// rather than being the scope's original failure.
    pub cancelled: bool,
    /// Steps this item charged on its private counter. The ordered merge adds
    /// them in item order so exhaustion never depends on scheduling.
    pub steps: usize,
}

/// Spawns one parallel child with a named, bounded worker stack.
pub(crate) fn spawn_worker<F, T>(
    name: String,
    stack_size: usize,
    task: F,
) -> std::io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name(name)
        .stack_size(stack_size)
        .spawn(task)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildFault {
    None,
    FailSpawn,
    PanicAfterGuard,
}

#[cfg(test)]
thread_local! {
    static CHILD_FAULT: std::cell::Cell<ChildFault> = const { std::cell::Cell::new(ChildFault::None) };
}

#[cfg(test)]
pub(crate) fn inject_child_fault(fault: ChildFault) {
    CHILD_FAULT.with(|slot| slot.set(fault));
}

#[cfg(test)]
pub(crate) fn take_child_fault() -> ChildFault {
    CHILD_FAULT.with(|slot| slot.replace(ChildFault::None))
}

#[cfg(test)]
pub(crate) fn panic_after_guard_if_injected(fault: ChildFault) {
    if matches!(fault, ChildFault::PanicAfterGuard) {
        panic!("injected parallel child panic");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(count: usize, value: Value) -> Vec<Value> {
        (0..count).map(|_| value.clone()).collect()
    }

    #[test]
    fn edge_shared_step_budget_charges_exactly_to_the_limit_across_threads() {
        let shared: SharedStepBudget = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let budget = Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                let mut charged = 0;
                while charge_shared_step(&budget, 100).is_some() {
                    charged += 1;
                }
                charged
            }));
        }
        let total: usize = handles
            .into_iter()
            .map(|handle| handle.join().expect("charging thread finishes"))
            .sum();
        assert_eq!(
            total, 100,
            "concurrent children must charge exactly the shared limit, no more"
        );
        assert_eq!(shared.load(Ordering::Acquire), 100);
        assert_eq!(
            charge_shared_step(&shared, 100),
            None,
            "a full budget refuses further steps"
        );
        let zero: SharedStepBudget = Arc::new(AtomicUsize::new(0));
        assert_eq!(charge_shared_step(&zero, 0), None);
    }

    #[test]
    fn edge_parallel_rejects_more_than_the_child_limit() {
        let args = [Value::list(values(
            MAX_PARALLEL_CHILDREN + 1,
            Value::Nothing(),
        ))];
        assert!(
            matches!(parse_tasks(&args), Err(ParallelFailure::Limit(_))),
            "a list past the child cap must fail with a resource limit"
        );
        let args = values(MAX_PARALLEL_CHILDREN + 1, Value::Nothing());
        assert!(
            matches!(parse_tasks(&args), Err(ParallelFailure::Limit(_))),
            "varargs past the child cap must fail with a resource limit"
        );
    }

    #[test]
    fn edge_parallel_parses_empty_and_refuses_non_functions() {
        let empty = [Value::list(Vec::new())];
        assert!(
            parse_tasks(&empty).is_ok_and(|tasks| tasks.is_empty()),
            "an empty task list is a valid no-op scope"
        );
        assert!(parse_tasks(&[]).is_ok_and(|tasks| tasks.is_empty()));
        let not_a_function = [Value::Number(1.0)];
        assert!(matches!(
            parse_tasks(&not_a_function),
            Err(ParallelFailure::Runtime(_))
        ));
        let list_with_non_function = [Value::list(vec![Value::Number(2.0)])];
        assert!(matches!(
            parse_tasks(&list_with_non_function),
            Err(ParallelFailure::Runtime(_))
        ));
    }

    #[test]
    fn edge_output_budget_accepts_exact_limit_and_stays_full() {
        let mut used = 0usize;
        let mut full = false;
        assert!(charge_output_budget(&mut used, &mut full, 6, 10));
        assert!(charge_output_budget(&mut used, &mut full, 4, 10));
        assert_eq!(used, 10);
        assert!(
            !charge_output_budget(&mut used, &mut full, 1, 10),
            "a full budget refuses a one-byte charge"
        );
        assert!(full, "a refused charge must mark the budget full");
        assert_eq!(used, 10);
        assert!(
            !charge_output_budget(&mut used, &mut full, 0, 10),
            "a full budget stays refused even for a zero-byte charge"
        );
        let mut zero_used = 0usize;
        let mut zero_full = false;
        assert!(charge_output_budget(&mut zero_used, &mut zero_full, 0, 10));
        assert_eq!(zero_used, 0);
        assert!(!zero_full);
    }

    #[test]
    fn edge_output_budget_error_is_clean() {
        let mut used = 8usize;
        let mut full = false;
        assert!(
            !charge_output_budget(&mut used, &mut full, 5, 10),
            "a charge past the private limit must fail cleanly"
        );
        assert!(full);
        assert_eq!(
            used, 8,
            "a refused charge must leave the byte count unchanged"
        );
        let mut fitting_used = 8usize;
        let mut fitting_full = false;
        assert!(
            charge_output_budget(&mut fitting_used, &mut fitting_full, 2, 10),
            "a charge that fits the remaining budget succeeds"
        );
        assert!(!fitting_full);
        assert_eq!(fitting_used, 10);
    }

    #[test]
    fn edge_chunk_output_allowance_accumulates_across_items() {
        let limit = 12;
        let base = 4;
        let first = vec!["abc".to_string(), "de".to_string()];
        let after_first = accumulate_output_bytes(base, &first, limit);
        assert_eq!(
            after_first, 11,
            "a chunk must add every buffered line to its running output bytes"
        );
        let second = vec!["x".to_string()];
        let after_second = accumulate_output_bytes(after_first, &second, limit);
        assert_eq!(
            after_second, limit,
            "the running chunk allowance must clamp at the program limit"
        );
        let mut used = after_second;
        let mut full = false;
        assert!(
            !charge_output_budget(&mut used, &mut full, 1, limit),
            "the next item must inherit the chunk's spent output budget"
        );
        assert!(full);
        let mut reset = base;
        let mut reset_full = false;
        assert!(
            charge_output_budget(&mut reset, &mut reset_full, 2, limit),
            "resetting to the constant base would let each item overspend the limit"
        );
    }

    #[test]
    fn edge_output_budget_private_workers_do_not_share_admission() {
        let mut admissions = Vec::new();
        for _ in 0..3 {
            let mut used = 0usize;
            let mut full = false;
            let mut admitted = Vec::new();
            for line in [3usize, 3, 3] {
                if charge_output_budget(&mut used, &mut full, line, 7) {
                    admitted.push(line);
                }
            }
            admissions.push(admitted);
        }
        assert_eq!(
            admissions,
            vec![vec![3, 3], vec![3, 3], vec![3, 3]],
            "private worker budgets must admit the same lines regardless of scheduling"
        );
    }
    #[test]
    fn edge_chunk_step_start_carries_consumed_budget_forward() {
        assert_eq!(next_chunk_step_start(10, 0, 25), 10);
        assert_eq!(next_chunk_step_start(10, 8, 25), 18);
        assert_eq!(
            next_chunk_step_start(10, 99, 25),
            25,
            "a spent chunk budget must cap at the program limit, not wrap or reset"
        );
        let mut consumed = 0usize;
        for _ in 0..10 {
            let item_start = next_chunk_step_start(10, consumed, 25);
            let used = (25 - item_start).min(6);
            consumed += used;
        }
        assert_eq!(
            consumed, 15,
            "items in one chunk must spend at most the remaining program budget"
        );
    }

    #[test]
    fn edge_chunk_step_allowances_sum_to_remaining_budget() {
        for (remaining, chunks) in [(0usize, 1usize), (1, 64), (25, 8), (100, 64)] {
            let allowances: Vec<usize> = (0..chunks)
                .map(|index| planned_chunk_step_allowance(remaining, index, chunks))
                .collect();
            assert_eq!(
                allowances.iter().sum::<usize>(),
                remaining,
                "chunk allowances must partition the remaining budget exactly"
            );
            assert!(allowances.iter().all(|allowance| *allowance <= remaining));
        }
        assert_eq!(planned_chunk_step_allowance(25, 0, 0), 0);
        assert_eq!(planned_chunk_step_allowance(25, 8, 8), 0);
    }

    #[test]
    fn edge_shared_output_budget_caps_aggregate_bytes() {
        let budget = ChunkOutputGate::new(4, false, 2, 10);
        assert!(
            budget.charge(0, 6),
            "reservation up to the cap succeeds"
        );
        assert!(
            !budget.charge(0, 1),
            "a reservation past the aggregate cap is refused"
        );
        assert!(
            budget.charge(0, 0),
            "zero bytes stay admissible at the cap"
        );
        budget.finish(0);
        let clamped = ChunkOutputGate::new(20, false, 1, 10);
        assert!(!clamped.charge(0, 0));
        assert_eq!(clamped.used(), 10);
    }

    #[test]
    fn edge_shared_output_budget_races_without_overspending() {
        let budget = Arc::new(ChunkOutputGate::new(4, false, 4, 40));
        let mut handles = Vec::new();
        for index in 0..4 {
            let budget = Arc::clone(&budget);
            handles.push(std::thread::spawn(move || {
                let mut granted = 0usize;
                while budget.charge(index, 5) {
                    granted += 1;
                }
                budget.finish(index);
                granted
            }));
        }
        let total: usize = handles
            .into_iter()
            .map(|handle| handle.join().expect("reserving thread finishes"))
            .sum();
        assert_eq!(
            total, 7,
            "four chunks may reserve only the 35 bytes that fit under the cap"
        );
        assert_eq!(budget.used(), 39);
        let remainder = ChunkOutputGate::new(39, false, 1, 40);
        assert!(remainder.charge(0, 1));
        assert!(!remainder.charge(0, 1));
    }
}
