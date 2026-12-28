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
