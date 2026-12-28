//! Shared validation for structured `parallel` scopes.
//!
//! `parallel.run` accepts either a list of zero-argument functions or the
//! functions as separate arguments. Every child is joined before the scope
//! returns, so no child outlives the block that started it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

/// The step-budget refusal message shared by both engines.
pub(crate) fn step_budget_message(max_steps: usize) -> String {
    format!("Step budget of {max_steps} reached before the program finished")
}

/// Charges `amount` already-measured steps in deterministic item order.
///
/// When `shared` is present the charge is also reserved against the enclosing
/// parallel scope's atomic budget; otherwise the parent VM's own counter moves
/// forward. `amount == 0` succeeds even at the exact budget so an item that ran
/// no callback (a reduce chunk's first element, say) is not charged for steps
/// it did not take.
pub(crate) fn charge_deterministic_steps(
    shared: Option<&SharedStepBudget>,
    local_steps: &mut usize,
    amount: usize,
    max_steps: usize,
) -> Result<(), String> {
    if let Some(shared) = shared {
        loop {
            let used = shared.load(Ordering::Acquire);
            if amount > max_steps.saturating_sub(used) {
                // The budget is exhausted; saturate it so a caught Limit cannot
                // let the same program keep spending steps afterwards.
                if used < max_steps
                    && shared
                        .compare_exchange(used, max_steps, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                {
                    continue;
                }
                *local_steps = (*local_steps).max(max_steps);
                return Err(step_budget_message(max_steps));
            }
            let next = used.saturating_add(amount);
            if shared
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                *local_steps = (*local_steps).max(next);
                return Ok(());
            }
        }
    }
    if amount > max_steps.saturating_sub(*local_steps) {
        *local_steps = (*local_steps).max(max_steps);
        return Err(step_budget_message(max_steps));
    }
    *local_steps = local_steps.saturating_add(amount);
    Ok(())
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
    tasks: Vec<Box<dyn FnOnce() -> R + Send + 'static>>,
    workers: usize,
) -> Result<Vec<R>, String>
where
    R: Send + 'static,
{
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    if tasks.len() == 1 {
        if let Some(task) = tasks.into_iter().next() {
            return match std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)) {
                Ok(value) => Ok(vec![value]),
                Err(_) => Err("parallel loop worker failed: task panicked".to_string()),
            };
        }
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

/// One item's ordered output lines, spent steps and outcome from a parallel
/// collection.
pub(crate) struct ItemOutcome {
    pub output: Vec<String>,
    pub result: Result<Value, Error>,
    /// Steps this item consumed on its own local counter, charged to the parent
    /// deterministically in item order during the ordered merge.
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
}
