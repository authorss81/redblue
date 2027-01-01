//! Shared validation for structured `parallel` scopes.
//!
//! `parallel.run` accepts either a list of zero-argument functions or the
//! functions as separate arguments. Every child is joined before the scope
//! returns, so no child outlives the block that started it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::error::{Error, LimitKind, Span};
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
            ParallelFailure::Limit(message) => {
                Error::Limit(LimitKind::ParallelWorkers, message, span)
            }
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

/// A deterministic cap on the speculative work one parallel collection chunk
/// may perform.
///
/// Every chunk gets its own budget, initialized to that chunk's partitioned
/// share from [`planned_chunk_step_allowance`], so no two concurrent chunks
/// race over a shared allowance and the total speculative work of a collection
/// is the deterministic sum of its chunk allowances. The counter is atomic only
/// because a worker VM carrying the budget must stay `Send + Sync`; in practice
/// one chunk thread owns the budget while its items run sequentially, and an
/// enclosing worker deterministically folds a nested collection's used count
/// back into its own budget after the nested collection joins.
///
/// A forced-sequential collection installs a zero-limit budget on the calling
/// VM, which marks [`CollectionWorkBudget::is_exhausted`] before any chunk is
/// spawned.
pub(crate) struct CollectionWorkBudget {
    used: AtomicUsize,
    limit: usize,
}

impl CollectionWorkBudget {
    pub(crate) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            limit,
        })
    }

    /// Whether the aggregate speculative work cap has been reached.
    pub(crate) fn is_exhausted(&self) -> bool {
        self.used.load(Ordering::Acquire) >= self.limit
    }

    /// How much of this chunk's speculative allowance is still unspent.
    pub(crate) fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used.load(Ordering::Acquire))
    }

    /// Charges one executed worker step, returning `false` once this chunk's
    /// deterministic allowance is exhausted.
    pub(crate) fn charge(&self) -> bool {
        if self.limit == 0 {
            return false;
        }
        loop {
            let used = self.used.load(Ordering::Acquire);
            if used >= self.limit {
                return false;
            }
            if self
                .used
                .compare_exchange_weak(used, used + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    /// Charges `amount` deterministic steps to this chunk's allowance, clamped
    /// at its limit. Used when a nested collection joins: the enclosing worker
    /// owns this budget alone, so the post-join fold cannot race with a chunk.
    pub(crate) fn consume(&self, amount: usize) {
        if amount == 0 {
            return;
        }
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            let next = used.saturating_add(amount).min(self.limit);
            if next == used {
                return;
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(observed) => used = observed,
            }
        }
    }
}

impl CollectionWorkBudget {
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

#[cfg(test)]
impl CollectionWorkBudget {
    pub(crate) fn limit(&self) -> usize {
        self.limit
    }
}

/// The deterministic speculative step allowance for chunk `chunk_index` of
/// `chunk_count`.
///
/// The allowances partition `remaining_steps`, so the sum of all chunks'
/// speculative allowances is never more than the program's remaining step
/// budget. The split depends only on the chunk count and remaining budget,
/// never on scheduling. An item that needs more than its chunk's share is
/// replayed deterministically in item order at the ordered merge with the
/// remaining program budget, so a single heavy item can still use the full
/// budget without every chunk executing a full budget at once.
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
/// `max_steps - allowance` and its items advance through that window. The sum
/// of all chunk allowances is at most the remaining budget, so speculative
/// in-flight work cannot exceed the program budget.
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
    buffered.saturating_add(output_bytes_of(lines)).min(limit)
}

/// Total bytes of a list of output lines, counting the newline byte per line.
pub(crate) fn output_bytes_of(lines: &[String]) -> usize {
    lines.iter().fold(0usize, |total, line| {
        total.saturating_add(line.len().saturating_add(1))
    })
}

/// The step-budget refusal message shared by both engines.
pub(crate) fn step_budget_message(max_steps: usize) -> String {
    format!("Step budget of {max_steps} reached before the program finished")
}

/// The runtime purity-barrier refusal shared by both engines when a parallel
/// collection worker reaches an effectful standard-library builtin through a
/// value the analyzer could not name statically.
pub(crate) fn collection_effect_message(name: &str) -> String {
    format!(
        "parallel for each cannot call effectful function '{}'; keep the loop pure",
        name.replace('_', ".")
    )
}

/// Whether `error` is the program's step-budget refusal.
pub(crate) fn is_step_budget_error(error: &Error) -> bool {
    matches!(error, Error::Limit(LimitKind::StepBudget, _, _))
}

/// Charges `amount` bytes to one VM's output budget, returning `false`
/// and marking the budget full once `limit` would be exceeded.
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
pub(crate) fn is_output_limit_error(error: &Error) -> bool {
    matches!(error, Error::Limit(LimitKind::OutputLimit, _, _))
}

/// A real program-wide cap on the bytes buffered by parallel collection
/// workers while a collection call is in flight.
///
/// Admission is ordered by chunk index: chunk `i` may charge output only after
/// every earlier chunk has finished and been committed at the ordered merge.
/// The bytes retained by finished chunks stay counted until the collection
/// finishes, so the aggregate retained output of all chunks plus the parent's
/// already-committed output can never exceed the program output limit,
/// regardless of how many chunks run concurrently.
///
/// A nested collection inside an outer chunk creates a child gate that orders
/// its own chunks and forwards every accepted charge to the enclosing chunk's
/// gate, so nested loops share the same program-wide byte budget instead of
/// each getting a fresh one.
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
    aborted: bool,
    parent: Option<(Arc<ChunkOutputGate>, usize)>,
}

/// The slot an ordered merge or final reduce fold uses after every chunk has
/// finished. A root gate admits merge bytes directly; a child gate forwards
/// them to the enclosing chunk's still-active parent slot.
pub(crate) const MERGE_SLOT: usize = usize::MAX;

/// Where a VM's `say` output is charged: a gate and the chunk slot it owns.
#[derive(Clone)]
pub(crate) struct OutputGateHandle {
    pub(crate) gate: Arc<ChunkOutputGate>,
    pub(crate) slot: usize,
}

impl ChunkOutputGate {
    /// A root gate that enforces the program-wide `limit` against bytes the
    /// parent already committed (`base_bytes`, `base_full`).
    pub(crate) fn root(
        base_bytes: usize,
        base_full: bool,
        chunk_count: usize,
        limit: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ChunkOutputState {
                limit,
                used: base_bytes.min(limit),
                base_full,
                next_chunk: 0,
                done: vec![false; chunk_count],
                aborted: false,
                parent: None,
            }),
            ready: Condvar::new(),
        })
    }

    /// A nested gate whose accepted bytes are forwarded to `parent` at
    /// `parent_slot`, while ordering this collection's own chunks.
    pub(crate) fn child(
        parent: Arc<ChunkOutputGate>,
        parent_slot: usize,
        chunk_count: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ChunkOutputState {
                limit: usize::MAX,
                used: 0,
                base_full: false,
                next_chunk: 0,
                done: vec![false; chunk_count],
                aborted: false,
                parent: Some((parent, parent_slot)),
            }),
            ready: Condvar::new(),
        })
    }

    /// Charges `amount` output bytes for `chunk_index`, waiting until every
    /// earlier chunk has finished. Returns false without changing the count
    /// when the program output limit would be exceeded.
    pub(crate) fn charge(&self, chunk_index: usize, amount: usize) -> bool {
        if chunk_index == MERGE_SLOT {
            return self.merge_charge(amount);
        }
        let parent_target;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.aborted || chunk_index >= state.done.len() {
                return false;
            }
            while chunk_index > state.next_chunk {
                state = self
                    .ready
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.aborted {
                    return false;
                }
            }
            if state.aborted || chunk_index != state.next_chunk || state.done[chunk_index] {
                return false;
            }
            if state.base_full {
                return false;
            }
            match &state.parent {
                Some((parent, slot)) => {
                    parent_target = Some((Arc::clone(parent), *slot));
                }
                None => {
                    let Some(next) = state.used.checked_add(amount) else {
                        return false;
                    };
                    if next > state.limit {
                        return false;
                    }
                    state.used = next;
                    return true;
                }
            }
        }
        if let Some((parent, slot)) = parent_target {
            return parent.charge(slot, amount);
        }
        false
    }

    /// Charges bytes emitted by the ordered merge after all chunks finished.
    ///
    /// A root gate checks the aggregate cap directly; a child gate forwards
    /// the charge to the enclosing chunk slot, which is still active until its
    /// callback returns.
    pub(crate) fn merge_charge(&self, amount: usize) -> bool {
        let parent_target = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.aborted {
                return false;
            }
            match &state.parent {
                Some((parent, slot)) => Some((Arc::clone(parent), *slot)),
                None => {
                    if state.base_full {
                        return false;
                    }
                    let Some(next) = state.used.checked_add(amount) else {
                        return false;
                    };
                    if next > state.limit {
                        return false;
                    }
                    state.used = next;
                    return true;
                }
            }
        };
        if let Some((parent, slot)) = parent_target {
            return parent.charge(slot, amount);
        }
        false
    }

    /// Refunds bytes charged for an in-flight chunk whose speculative output
    /// is discarded and deterministically replayed.
    ///
    /// `MERGE_SLOT` refunds bytes charged through [`Self::merge_charge`], such
    /// as a nested collection running inside a reduce fold worker: a root gate
    /// subtracts from its aggregate count and a child gate forwards the refund
    /// to its enclosing parent slot, which may itself be a merge slot.
    pub(crate) fn release(&self, chunk_index: usize, amount: usize) {
        if amount == 0 {
            return;
        }
        if chunk_index == MERGE_SLOT {
            let parent_target;
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.aborted {
                    return;
                }
                match &state.parent {
                    Some((parent, slot)) => {
                        parent_target = Some((Arc::clone(parent), *slot));
                    }
                    None => {
                        state.used = state.used.saturating_sub(amount);
                        return;
                    }
                }
            }
            if let Some((parent, slot)) = parent_target {
                parent.release(slot, amount);
            }
            return;
        }
        let parent_target;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.aborted
                || chunk_index >= state.done.len()
                || state.done[chunk_index]
                || chunk_index != state.next_chunk
            {
                return;
            }
            match &state.parent {
                Some((parent, slot)) => {
                    parent_target = Some((Arc::clone(parent), *slot));
                }
                None => {
                    state.used = state.used.saturating_sub(amount);
                    return;
                }
            }
        }
        if let Some((parent, slot)) = parent_target {
            parent.release(slot, amount);
        }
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

    /// Cancels the gate so workers blocked waiting for an earlier chunk turn
    /// wake and fail cleanly instead of hanging when the merge returns early.
    pub(crate) fn abort(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.aborted = true;
        drop(state);
        self.ready.notify_all();
    }

    /// Whether the gate has been cancelled.
    #[cfg(test)]
    pub(crate) fn is_aborted(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .aborted
    }

    /// Bytes currently accounted against the aggregate output cap (root gate).
    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .used
    }

    /// Whether the parent's output budget was already full when this gate was
    /// created.
    #[cfg(test)]
    pub(crate) fn base_is_full(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .base_full
    }
}

/// Reads the child functions of a `parallel.run` call.
pub(crate) fn parse_tasks(args: &[Value]) -> Result<Vec<FunctionValue>, ParallelFailure> {
    let values: Vec<&Value> = if args.len() == 1 {
        match args[0].kind_ref() {
            Some(ValueKind::List(items)) => items.iter().collect(),
            Some(ValueKind::Function(_)) => vec![&args[0]],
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
        match value.kind_ref() {
            Some(ValueKind::Function(function)) => {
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
    // The parallel worker spawn is a Send boundary: promote every input value
    // graph only after all validation and capacity checks passed, so a rejected
    // call leaves the caller's values on their local fast path (matching the
    // channel send policy).
    for value in args {
        value.promote_for_send();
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
        ValueKind::Function(function) => (*function).clone(),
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
    // Parallel collection is a Send boundary: promote every input value graph
    // after validation succeeded so a rejected call leaves the caller's values
    // on their local fast path (matching the channel send policy).
    for value in args {
        value.promote_for_send();
    }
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
/// calling thread without spawning, so it reserves no worker thread. For a
/// multi-chunk collection the reservation covers both the dedicated chunk-0
/// thread and the scheduler pool workers, so the returned `workers` value is
/// the scheduler pool size after subtracting that dedicated thread. When only
/// one slot is available the collection falls back to running in submission
/// order on the calling thread with no spawned workers and no reservation.
/// The returned reservation releases its slots on drop.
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
    if chunks.len() <= 1 {
        let reservation = program.reserve_collection_workers(0)?;
        return Ok((chunks, 0, reservation));
    }
    let rest_len = chunks.len().saturating_sub(1);
    let desired_pool = planned_workers(len)
        .clamp(1, rest_len)
        .min(crate::scheduler::MAX_WORKERS);
    let requested_threads = desired_pool.saturating_add(1);
    let reservation = program.reserve_planned_collection_workers(requested_threads)?;
    let granted = reservation.workers();
    if granted < 2 {
        debug_assert_eq!(
            granted, 0,
            "a capped collection plan must fall back to a zero-slot reservation"
        );
        return Ok((chunks, 0, reservation));
    }
    let pool_workers = (granted.saturating_sub(1))
        .min(rest_len)
        .min(crate::scheduler::MAX_WORKERS);
    Ok((chunks, pool_workers, reservation))
}

/// Plans a collection that will run deterministically in item order on the
/// calling VM without spawning any worker thread (for example an exhausted
/// step budget or a live fiber). The chunk layout still comes from
/// [`planned_chunks`] so replay and output-gate slots are deterministic, but
/// no live-worker slot is reserved and no worker can be scheduled.
pub(crate) fn plan_collection_sequential(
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
    let reservation = program.reserve_collection_workers(0)?;
    Ok((chunks, 0, reservation))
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

/// The result of one collection chunk before the ordered merge.
pub(crate) struct ChunkOutcome {
    pub outcomes: Vec<ItemOutcome>,
    /// Whether the chunk exhausted its speculative step allowance and must be
    /// deterministically replayed in item order at the merge.
    pub incomplete: bool,
    /// Output bytes this chunk charged to the output gate, for refunding if an
    /// incomplete chunk is replayed.
    pub output_bytes: usize,
}

/// Why an ordered work-stealing run stopped with an error.
#[derive(Debug)]
pub(crate) enum OrderedRunError {
    /// A worker task panicked or the scheduler pool failed.
    Worker(String),
    /// The ordered merge callback returned an error.
    Callback(Error),
}

/// Whether the ordered merge should accept further chunks or stop delivering.
///
/// `Stop` is a deliberate early exit by the callback (for example after a
/// cancelled item): unlike an error it is not a scope failure of its own, so
/// the caller reports whatever state made the merge stop after every worker has
/// joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderedMergeControl {
    Continue,
    Stop,
}

/// Runs chunk tasks on the phase-169 Chase-Lev work-stealing scheduler and
/// delivers their results to `on_result` in deterministic submission order.
///
/// Delivery is streamed: the caller receives chunk `i` and finishes its output
/// gate slot before chunk `i+1` may charge output, so later chunks cannot
/// buffer output past the program limit and no worker can deadlock waiting for
/// an earlier chunk whose result has not been consumed. The first task runs on
/// its own dedicated thread while the rest run on a scheduler pool of
/// `workers` threads supervised by the calling thread, so a multi-chunk run
/// spawns exactly `workers + 1` OS threads. `workers == 0` runs the chunks in
/// submission order on the calling thread without spawning.
pub(crate) fn run_work_stealing_ordered<R, F>(
    mut tasks: Vec<Box<dyn FnOnce() -> R + Send + 'static>>,
    workers: usize,
    gate: &Arc<ChunkOutputGate>,
    mut on_result: F,
) -> Result<(), OrderedRunError>
where
    R: Send + 'static,
    F: FnMut(usize, R) -> Result<OrderedMergeControl, Error>,
{
    let count = tasks.len();
    if count == 0 {
        return Ok(());
    }
    if count == 1 {
        let task = tasks.remove(0);
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)) {
            Ok(value) => value,
            Err(_) => {
                gate.abort();
                return Err(OrderedRunError::Worker(
                    "parallel loop worker failed: task panicked".to_string(),
                ));
            }
        };
        return match on_result(0, result) {
            Ok(OrderedMergeControl::Continue) => {
                gate.finish(0);
                Ok(())
            }
            Ok(OrderedMergeControl::Stop) => {
                gate.abort();
                Ok(())
            }
            Err(error) => {
                gate.abort();
                Err(OrderedRunError::Callback(error))
            }
        };
    }
    if workers == 0 {
        for (index, task) in tasks.into_iter().enumerate() {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)) {
                Ok(value) => value,
                Err(_) => {
                    gate.abort();
                    return Err(OrderedRunError::Worker(
                        "parallel loop worker failed: task panicked".to_string(),
                    ));
                }
            };
            match on_result(index, result) {
                Ok(OrderedMergeControl::Continue) => gate.finish(index),
                Ok(OrderedMergeControl::Stop) => {
                    gate.abort();
                    return Ok(());
                }
                Err(error) => {
                    gate.abort();
                    return Err(OrderedRunError::Callback(error));
                }
            }
        }
        return Ok(());
    }

    let first = tasks.remove(0);
    // Queue the remaining chunks in ascending index order and let every
    // scheduler task pop the next chunk from the shared front of this queue
    // only when that task begins running. A worker blocked charging chunk `i`
    // in the ordered output gate can therefore only be waiting for chunk
    // `i - 1`, which has already been popped by another worker (or has already
    // finished); the dependency chain always reaches chunk 0 on its dedicated
    // thread, so the ordered gate can never deadlock. This also makes
    // single-worker execution process chunks 1, 2, ... in ascending order
    // instead of newest-first, regardless of how the scheduler refills its
    // local deque or how many workers it was granted.
    let rest_len = tasks.len();
    let pending: std::collections::VecDeque<(usize, Box<dyn FnOnce() -> R + Send + 'static>)> =
        tasks
            .into_iter()
            .enumerate()
            .map(|(offset, task)| (offset + 1, task))
            .collect();
    let queue = Arc::new(Mutex::new(pending));

    let mut callback_error: Option<OrderedRunError> = None;
    let mut scheduler_error: Option<String> = None;
    let mut unreceived_worker_error: Option<String> = None;
    let mut stopped_by_callback = false;
    let mut receiver_disconnected = false;
    let stop = Arc::new(AtomicBool::new(false));

    let worker_count = workers
        .clamp(1, rest_len)
        .min(crate::scheduler::MAX_WORKERS);

    std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel::<(usize, Result<R, String>)>();
        let first_sender = sender.clone();
        #[cfg(test)]
        let injected_chunk_spawn_failure = take_ordered_chunk_spawn_failure();
        #[cfg(not(test))]
        let injected_chunk_spawn_failure = false;
        let spawn_result = if injected_chunk_spawn_failure {
            Err(std::io::Error::other(
                "injected parallel chunk-0 spawn failure",
            ))
        } else {
            std::thread::Builder::new()
                .name("rb-parallel-chunk-0".to_string())
                .spawn_scoped(scope, move || {
                    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(first))
                    {
                        Ok(value) => Ok(value),
                        Err(_) => Err("parallel loop worker failed: task panicked".to_string()),
                    };
                    let _ = first_sender.send((0, result));
                })
        };
        let first_handle = match spawn_result {
            Ok(handle) => Some(handle),
            Err(error) => {
                stop.store(true, Ordering::Release);
                gate.abort();
                scheduler_error = Some(format!(
                    "parallel loop could not start the first chunk worker: {error}"
                ));
                None
            }
        };
        #[cfg(test)]
        if first_handle.is_some() {
            note_ordered_dedicated_thread_spawn();
        }

        // Start the scheduler pool only after the dedicated chunk-0 thread has
        // spawned, so a thread-creation failure aborts before paying for any
        // pool threads.
        let scheduler = if first_handle.is_some() {
            match crate::scheduler::Scheduler::new(crate::scheduler::SchedulerConfig::new(
                worker_count,
                256,
            )) {
                Ok(scheduler) => Some(scheduler),
                Err(error) => {
                    stop.store(true, Ordering::Release);
                    gate.abort();
                    scheduler_error = Some(format!(
                        "parallel loop could not start its worker pool: {error}"
                    ));
                    None
                }
            }
        } else {
            None
        };

        let mut submit_error: Option<String> = None;
        if let Some(scheduler) = scheduler.as_ref() {
            for _ in 0..rest_len {
                let sender = sender.clone();
                let queue = Arc::clone(&queue);
                let worker_stop = Arc::clone(&stop);
                let job: crate::scheduler::Job = Box::new(move || {
                    if worker_stop.load(Ordering::Acquire) {
                        return;
                    }
                    let next = queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pop_front();
                    let Some((index, task)) = next else {
                        let _ = sender.send((
                            usize::MAX,
                            Err("parallel loop task queue was unexpectedly empty".to_string()),
                        ));
                        return;
                    };
                    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(task))
                    {
                        Ok(value) => Ok(value),
                        Err(_) => Err("parallel loop worker failed: task panicked".to_string()),
                    };
                    let _ = sender.send((index, result));
                });
                if let Err(error) = scheduler.submit(job) {
                    submit_error = Some(format!(
                        "parallel loop could not submit a chunk to the worker pool: {error}"
                    ));
                    break;
                }
            }
        }
        drop(sender);
        let mut slots: Vec<Option<Result<R, String>>> = (0..count).map(|_| None).collect();
        if let Some(error) = submit_error {
            stop.store(true, Ordering::Release);
            gate.abort();
            scheduler_error = Some(error);
        } else if scheduler_error.is_none() {
            let mut next = 0usize;
            let mut failed = false;
            while next < count && !failed {
                match receiver.recv() {
                    Ok((index, result)) => {
                        if index < count {
                            slots[index] = Some(result);
                        } else {
                            // A worker-side protocol failure (for example the
                            // empty task queue sentinel at `usize::MAX`) must
                            // not vanish just because it carries no valid slot.
                            stop.store(true, Ordering::Release);
                            gate.abort();
                            let message = match result {
                                Err(message) => message,
                                Ok(_) => format!(
                                    "parallel loop reported a result for unexpected chunk index {index}"
                                ),
                            };
                            callback_error = Some(OrderedRunError::Worker(message));
                            break;
                        }
                    }
                    Err(_) => {
                        stop.store(true, Ordering::Release);
                        gate.abort();
                        receiver_disconnected = true;
                        callback_error = Some(OrderedRunError::Worker(
                            "parallel loop worker pool stopped before completing every chunk"
                                .to_string(),
                        ));
                        break;
                    }
                }
                while next < count && !failed {
                    let Some(result) = slots[next].take() else {
                        break;
                    };
                    match result {
                        Ok(value) => match on_result(next, value) {
                            Ok(OrderedMergeControl::Continue) => {
                                gate.finish(next);
                                next += 1;
                            }
                            Ok(OrderedMergeControl::Stop) => {
                                stop.store(true, Ordering::Release);
                                gate.abort();
                                stopped_by_callback = true;
                                failed = true;
                            }
                            Err(error) => {
                                stop.store(true, Ordering::Release);
                                gate.abort();
                                callback_error = Some(OrderedRunError::Callback(error));
                                failed = true;
                            }
                        },
                        Err(message) => {
                            stop.store(true, Ordering::Release);
                            gate.abort();
                            callback_error = Some(OrderedRunError::Worker(message));
                            failed = true;
                        }
                    }
                }
            }
        }

        if let Some(handle) = first_handle {
            let _ = handle.join();
        }
        if let Some(scheduler) = scheduler.as_ref() {
            let shutdown_result = scheduler.shutdown();
            #[cfg(test)]
            note_ordered_scheduler_teardown(
                shutdown_result.is_ok(),
                scheduler.test_worker_teardown_complete(),
            );
            if let Err(error) = shutdown_result {
                if scheduler_error.is_none() {
                    scheduler_error = Some(format!(
                        "parallel loop worker pool failed to shut down: {error}"
                    ));
                }
            }
        }
        if stopped_by_callback && callback_error.is_none() && scheduler_error.is_none() {
            // A stop ends delivery, not failure reporting: preserve any worker
            // error already received into a later slot or still queued in the
            // channel so a broken or panicked worker is not masked by the stop.
            for result in slots.iter_mut().filter_map(Option::take) {
                if let Err(message) = result {
                    unreceived_worker_error = Some(message);
                    break;
                }
            }
            if unreceived_worker_error.is_none() {
                while let Ok((_, result)) = receiver.try_recv() {
                    if let Err(message) = result {
                        unreceived_worker_error = Some(message);
                        break;
                    }
                }
            }
        }
    });

    if let Some(error) = callback_error {
        if receiver_disconnected {
            if let Some(message) = scheduler_error {
                return Err(OrderedRunError::Worker(message));
            }
        }
        return Err(error);
    }
    if let Some(message) = scheduler_error {
        return Err(OrderedRunError::Worker(message));
    }
    if let Some(message) = unreceived_worker_error {
        return Err(OrderedRunError::Worker(message));
    }
    Ok(())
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
    static ORDERED_DEDICATED_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INJECT_ORDERED_CHUNK_SPAWN_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ORDERED_SCHEDULER_TEARDOWN: std::cell::Cell<Option<(bool, bool)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn reset_ordered_dedicated_threads() {
    ORDERED_DEDICATED_THREADS.with(|slot| slot.set(0));
}

#[cfg(test)]
fn note_ordered_dedicated_thread_spawn() {
    ORDERED_DEDICATED_THREADS.with(|slot| slot.set(slot.get() + 1));
}

#[cfg(test)]
fn ordered_dedicated_threads() -> usize {
    ORDERED_DEDICATED_THREADS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn inject_ordered_chunk_spawn_failure() {
    INJECT_ORDERED_CHUNK_SPAWN_FAILURE.with(|slot| slot.set(true));
}

#[cfg(test)]
fn take_ordered_chunk_spawn_failure() -> bool {
    INJECT_ORDERED_CHUNK_SPAWN_FAILURE.with(|slot| slot.replace(false))
}

#[cfg(test)]
fn reset_ordered_scheduler_teardown() {
    ORDERED_SCHEDULER_TEARDOWN.with(|slot| slot.set(None));
}

#[cfg(test)]
fn note_ordered_scheduler_teardown(shutdown_ok: bool, teardown_complete: bool) {
    ORDERED_SCHEDULER_TEARDOWN.with(|slot| slot.set(Some((shutdown_ok, teardown_complete))));
}

#[cfg(test)]
fn ordered_scheduler_teardown() -> Option<(bool, bool)> {
    ORDERED_SCHEDULER_TEARDOWN.with(std::cell::Cell::get)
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
    fn edge_collection_work_budget_caps_aggregate_speculation_across_threads() {
        // Each chunk gets its own deterministic share of the remaining budget,
        // derived from the same partition as the per-chunk step window. The
        // aggregate speculative work across threads is therefore the sum of
        // fixed per-chunk limits, independent of thread interleaving.
        let allowances: Vec<usize> = (0..8)
            .map(|index| planned_chunk_step_allowance(200, index, 8))
            .collect();
        assert_eq!(
            allowances,
            vec![25, 25, 25, 25, 25, 25, 25, 25],
            "the partition must be deterministic"
        );
        assert_eq!(
            allowances.iter().sum::<usize>(),
            200,
            "the per-chunk allowances must partition the remaining budget"
        );
        let budgets: Vec<_> = allowances
            .iter()
            .map(|allowance| CollectionWorkBudget::new(*allowance))
            .collect();
        let mut handles = Vec::new();
        for budget in &budgets {
            let budget = Arc::clone(budget);
            handles.push(std::thread::spawn(move || {
                let mut charged = 0;
                while budget.charge() {
                    charged += 1;
                }
                charged
            }));
        }
        let charged: Vec<usize> = handles
            .into_iter()
            .map(|handle| handle.join().expect("charging thread finishes"))
            .collect();
        assert_eq!(
            charged, allowances,
            "each chunk must exhaust exactly its own deterministic allowance"
        );
        for (budget, allowance) in budgets.iter().zip(&allowances) {
            assert_eq!(budget.used(), *allowance);
            assert_eq!(budget.limit(), *allowance);
            assert_eq!(budget.remaining(), 0);
            assert!(!budget.charge());
        }
        assert_eq!(
            budgets.iter().map(|budget| budget.used()).sum::<usize>(),
            200,
            "aggregate speculation is bounded by the partitioned remaining budget"
        );
        // A non-divisible partition still sums to the remaining budget and
        // keeps each chunk's private cap deterministic.
        let tiny: Vec<usize> = (0..4)
            .map(|index| planned_chunk_step_allowance(3, index, 4))
            .collect();
        assert_eq!(tiny, vec![1, 1, 1, 0]);
        assert_eq!(tiny.iter().sum::<usize>(), 3);
        let zero = CollectionWorkBudget::new(0);
        assert!(zero.is_exhausted());
        assert!(!zero.charge());
        zero.consume(5);
        assert_eq!(
            zero.used(),
            0,
            "a zero-limit budget never consumes speculative work"
        );
        // Deterministic post-join fold for a nested collection clamps at the
        // enclosing chunk's limit rather than overspending it.
        let nested = CollectionWorkBudget::new(4);
        nested.consume(3);
        assert_eq!(nested.used(), 3);
        nested.consume(5);
        assert_eq!(nested.used(), 4);
        assert_eq!(nested.remaining(), 0);
    }

    #[test]
    fn edge_rejected_parallel_calls_leave_inputs_on_local_fast_path() {
        let record = Value::record(crate::value::Fields::from([(
            "value".to_string(),
            Value::Number(1.0),
        )]));
        assert!(!record.is_promoted_for_test());
        assert!(parse_tasks(std::slice::from_ref(&record)).is_err());
        assert!(
            !record.is_promoted_for_test(),
            "a rejected parallel.run must not promote its rejected input"
        );

        let non_function_list = Value::list(vec![Value::Number(1.0)]);
        assert!(!non_function_list.is_promoted_for_test());
        let list_args = [non_function_list.clone()];
        assert!(parse_tasks(&list_args).is_err());
        assert!(
            !non_function_list.is_promoted_for_test(),
            "a parallel.run list with a non-function must stay local"
        );

        let list = Value::list(vec![Value::Number(1.0)]);
        assert!(!list.is_promoted_for_test());
        let bad_callback = [list.clone(), Value::Number(42.0)];
        assert!(parse_collection_call("map", &bad_callback).is_err());
        assert!(
            !list.is_promoted_for_test(),
            "a rejected parallel.map must not promote its list argument"
        );

        let not_a_list = [record.clone(), Value::Number(42.0)];
        assert!(parse_collection_call("map", &not_a_list).is_err());
        assert!(
            !record.is_promoted_for_test(),
            "a parallel.map non-list first argument must stay local"
        );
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
    fn edge_chunk_output_gate_caps_aggregate_bytes_in_chunk_order() {
        let gate = ChunkOutputGate::root(0, false, 3, 10);
        assert!(gate.charge(0, 6));
        assert_eq!(gate.used(), 6);
        // A later chunk cannot charge until the earlier chunk has finished.
        let later = Arc::clone(&gate);
        let handle = std::thread::spawn(move || later.charge(1, 4));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(
            gate.used(),
            6,
            "a later chunk must wait for the earlier chunk's turn"
        );
        gate.finish(0);
        assert!(
            handle.join().expect("waiting chunk finishes"),
            "chunk 1 fits the remaining aggregate budget"
        );
        assert_eq!(gate.used(), 10);
        gate.finish(1);
        assert!(
            !gate.charge(2, 1),
            "a charge past the program cap must be refused"
        );
        assert_eq!(gate.used(), 10);
        assert!(!gate.charge(0, 1), "a finished chunk must not charge again");
        assert!(!gate.charge(9, 1), "an out-of-range slot is refused");
    }

    #[test]
    fn edge_chunk_output_gate_release_refunds_only_the_active_chunk() {
        let gate = ChunkOutputGate::root(2, false, 2, 10);
        assert!(gate.charge(0, 6));
        assert_eq!(gate.used(), 8);
        gate.release(0, 4);
        assert_eq!(gate.used(), 4, "refund must subtract speculative bytes");
        gate.release(1, 5);
        assert_eq!(
            gate.used(),
            4,
            "a later chunk cannot release bytes while not active"
        );
        assert!(gate.charge(0, 6));
        assert_eq!(gate.used(), 10);
        assert!(!gate.charge(0, 1));
        gate.finish(0);
        gate.release(0, 10);
        assert_eq!(
            gate.used(),
            10,
            "a finished chunk cannot be refunded after its turn"
        );
        let full = ChunkOutputGate::root(10, true, 1, 10);
        assert!(!full.charge(0, 0));
        assert!(full.base_is_full());
    }

    #[test]
    fn edge_chunk_output_gate_child_forwards_to_the_enclosing_budget() {
        let parent = ChunkOutputGate::root(1, false, 2, 10);
        assert!(parent.charge(0, 4));
        let child = ChunkOutputGate::child(Arc::clone(&parent), 0, 2);
        assert!(child.charge(0, 3));
        assert_eq!(
            parent.used(),
            8,
            "nested chunk output must charge the enclosing program total"
        );
        let blocked = Arc::clone(&child);
        let handle = std::thread::spawn(move || blocked.charge(1, 2));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(parent.used(), 8);
        child.finish(0);
        assert!(
            handle.join().expect("nested chunk finishes"),
            "nested chunk 1 fits the remaining aggregate budget"
        );
        assert_eq!(parent.used(), 10);
        child.finish(1);
        let child2 = ChunkOutputGate::child(Arc::clone(&parent), 0, 1);
        assert!(
            !child2.charge(0, 1),
            "nested output cannot exceed the enclosing program cap"
        );
    }

    #[test]
    fn edge_chunk_output_gate_release_refunds_merge_slot() {
        let root = ChunkOutputGate::root(2, false, 1, 10);
        assert!(root.merge_charge(4));
        assert_eq!(root.used(), 6);
        root.release(MERGE_SLOT, 4);
        assert_eq!(
            root.used(),
            2,
            "a root gate must refund bytes charged through the merge slot"
        );

        assert!(root.merge_charge(3));
        assert_eq!(root.used(), 5);
        let child = ChunkOutputGate::child(Arc::clone(&root), MERGE_SLOT, 1);
        assert!(child.charge(0, 2));
        assert_eq!(root.used(), 7);
        child.release(0, 2);
        assert_eq!(
            root.used(),
            5,
            "a child gate must forward a merge-slot refund to its parent"
        );
    }

    #[test]
    fn edge_work_stealing_ordered_single_worker_runs_chunks_in_order() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4)
            .map(|index| {
                let gate = Arc::clone(&gate);
                Box::new(move || {
                    assert!(
                        gate.charge(index, 1),
                        "chunk {index} should be able to charge its output"
                    );
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        let mut delivered = Vec::new();
        run_work_stealing_ordered(tasks, 1, &gate, |index, result| {
            delivered.push((index, result));
            Ok(OrderedMergeControl::Continue)
        })
        .expect("single-worker ordered execution must finish without deadlocking");
        assert_eq!(
            delivered,
            vec![(0, 0), (1, 1), (2, 2), (3, 3)],
            "single-worker chunks must run and deliver in ascending index order"
        );
    }

    #[test]
    fn edge_collection_reservation_matches_actual_spawned_os_threads() {
        let program = crate::channel::ChannelProgram::new_owner();
        let (chunks, workers, reservation) =
            plan_collection(12, &program).expect("a collection reservation must succeed");
        assert!(
            chunks.len() > 1,
            "this test requires a multi-chunk collection"
        );
        assert_eq!(
            workers + 1,
            reservation.workers(),
            "the reservation must cover the dedicated chunk-0 thread plus the scheduler pool"
        );

        let gate = ChunkOutputGate::root(0, false, chunks.len(), 100);
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..chunks.len())
            .map(|index| {
                let gate = Arc::clone(&gate);
                Box::new(move || {
                    assert!(gate.charge(index, 1));
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        crate::scheduler::reset_test_spawned_workers();
        reset_ordered_dedicated_threads();
        let mut delivered = Vec::new();
        run_work_stealing_ordered(tasks, workers, &gate, |index, result| {
            delivered.push((index, result));
            Ok(OrderedMergeControl::Continue)
        })
        .expect("the ordered run must finish cleanly");
        let spawned = ordered_dedicated_threads() + crate::scheduler::test_spawned_workers();
        assert_eq!(
            spawned,
            reservation.workers(),
            "the reservation must equal the actual OS worker threads spawned"
        );
        assert_eq!(
            delivered,
            (0..chunks.len())
                .map(|index| (index, index))
                .collect::<Vec<_>>()
        );
        drop(reservation);
        assert_eq!(program.debug_counts().2, 0);

        let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
        let held = program
            .reserve_collection_workers(cap - 1)
            .expect("holding all but one slot must succeed");
        let (chunks, workers, reservation) =
            plan_collection(12, &program).expect("a single free slot falls back cleanly");
        assert_eq!(workers, 0, "one free slot cannot fund a thread and pool");
        assert_eq!(reservation.workers(), 0);
        assert_eq!(
            program.debug_counts().2,
            cap - 1,
            "a zero-slot fallback plan must leave the last free slot untouched"
        );
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..chunks.len())
            .map(|index| Box::new(move || index) as Box<dyn FnOnce() -> usize + Send>)
            .collect();
        let gate = ChunkOutputGate::root(0, false, chunks.len(), 100);
        crate::scheduler::reset_test_spawned_workers();
        reset_ordered_dedicated_threads();
        run_work_stealing_ordered(tasks, workers, &gate, |_, _| {
            Ok(OrderedMergeControl::Continue)
        })
        .expect("the sequential fallback must finish cleanly");
        assert_eq!(
            ordered_dedicated_threads() + crate::scheduler::test_spawned_workers(),
            0,
            "a zero reservation must spawn zero worker threads"
        );
        drop(reservation);
        drop(held);
        assert_eq!(program.debug_counts().2, 0);
    }

    #[test]
    fn edge_collection_plan_failure_refuses_exhausted_worker_budget() {
        let program = crate::channel::ChannelProgram::new_owner();
        let cap = MAX_LIVE_PARALLEL_WORKERS;
        let held = program
            .reserve_collection_workers(cap)
            .expect("filling the live-worker budget must succeed");
        let result = plan_collection(12, &program);
        assert!(
            result.is_err(),
            "a multi-chunk collection must refuse when no live-worker slot is free"
        );
        let error = result
            .err()
            .expect("the refused collection carries an error message");
        assert!(
            error.contains("parallel workers may be live"),
            "the refusal must explain the live-worker bound, got: {error}"
        );
        assert!(
            error.contains("requested ") && error.contains("worker(s)"),
            "the refusal must report the requested worker count, got: {error}"
        );
        assert!(
            error.contains(&format!("0 of {cap} slots free ({cap} live)")),
            "the refusal must report the remaining capacity and live count, got: {error}"
        );
        assert_eq!(
            program.debug_counts().2,
            cap,
            "a refused collection must not consume extra live-worker slots"
        );
        let single = plan_collection(1, &program);
        assert!(
            single.is_ok(),
            "a single-chunk collection spawns nothing and needs no worker slot"
        );
        let (chunks, workers, reservation) = single.expect("single chunk plan succeeds");
        assert_eq!(chunks.len(), 1);
        assert_eq!(workers, 0);
        assert_eq!(reservation.workers(), 0);
        drop(held);
        assert_eq!(program.debug_counts().2, 0);
    }

    #[test]
    fn edge_concurrent_planned_collection_fallbacks_never_exhaust_the_budget() {
        let program = crate::channel::ChannelProgram::new_owner();
        let cap = MAX_LIVE_PARALLEL_WORKERS;
        let held = program
            .reserve_collection_workers(cap - 1)
            .expect("holding all but one slot must succeed");
        let threads = 4usize;
        let barrier = Arc::new(std::sync::Barrier::new(threads));
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            for _ in 0..threads {
                let program = Arc::clone(&program);
                let barrier = Arc::clone(&barrier);
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..500 {
                        let (chunks, workers, reservation) = plan_collection(12, &program)
                            .expect("a concurrent planner must always see the one free slot");
                        assert_eq!(chunks.len(), 12);
                        assert_eq!(workers, 0);
                        assert_eq!(reservation.workers(), 0);
                    }
                }));
            }
            for handle in handles {
                handle.join().expect("planning thread finishes");
            }
        });
        assert_eq!(
            program.debug_counts().2,
            cap - 1,
            "concurrent fallback planners must leave the last free slot untouched"
        );
        drop(held);
        assert_eq!(program.debug_counts().2, 0);
    }

    #[test]
    fn edge_plan_collection_sequential_reserves_no_worker_slots() {
        let program = crate::channel::ChannelProgram::new_owner();
        let cap = MAX_LIVE_PARALLEL_WORKERS;
        let held = program
            .reserve_collection_workers(cap)
            .expect("filling the live-worker budget must succeed");
        let (chunks, workers, reservation) = plan_collection_sequential(12, &program)
            .expect("a sequential collection must not need any live-worker slot");
        assert_eq!(
            chunks.len(),
            12,
            "the sequential chunk layout stays planned"
        );
        assert_eq!(workers, 0, "a sequential collection spawns no pool workers");
        assert_eq!(
            reservation.workers(),
            0,
            "a sequential collection reserves zero worker slots"
        );
        assert_eq!(
            program.debug_counts().2,
            cap,
            "a sequential collection must not consume live-worker budget"
        );
        drop(reservation);
        drop(held);
        assert_eq!(program.debug_counts().2, 0);
    }

    #[test]
    fn edge_ordered_merge_zero_workers_spawns_nothing_and_respects_stop() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let executed = Arc::new(Mutex::new(Vec::new()));
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4usize)
            .map(|index| {
                let executed = Arc::clone(&executed);
                Box::new(move || {
                    executed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(index);
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        let mut delivered = Vec::new();
        crate::scheduler::reset_test_spawned_workers();
        reset_ordered_dedicated_threads();
        run_work_stealing_ordered(tasks, 0, &gate, |index, result| {
            delivered.push((index, result));
            if index == 1 {
                Ok(OrderedMergeControl::Stop)
            } else {
                Ok(OrderedMergeControl::Continue)
            }
        })
        .expect("the sequential zero-worker run must finish cleanly");
        assert_eq!(
            ordered_dedicated_threads() + crate::scheduler::test_spawned_workers(),
            0,
            "zero pool workers must spawn no dedicated or pool threads"
        );
        assert_eq!(delivered, vec![(0, 0), (1, 1)]);
        assert_eq!(
            *executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![0, 1],
            "a sequential stop must not execute later chunks"
        );
    }

    #[test]
    fn edge_ordered_merge_zero_workers_reports_task_panic() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let executed = Arc::new(Mutex::new(Vec::new()));
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4usize)
            .map(|index| {
                let executed = Arc::clone(&executed);
                Box::new(move || {
                    executed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(index);
                    if index == 1 {
                        panic!("injected zero-worker task panic");
                    }
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        let mut delivered = Vec::new();
        let error = run_work_stealing_ordered(tasks, 0, &gate, |index, result| {
            delivered.push((index, result));
            Ok(OrderedMergeControl::Continue)
        })
        .expect_err("a task panic in the sequential zero-worker run must be reported");
        let message = match error {
            OrderedRunError::Worker(message) => message,
            other => panic!("expected a worker failure, got {other:?}"),
        };
        assert!(
            message.contains("task panicked"),
            "unexpected zero-worker failure message: {message}"
        );
        assert_eq!(
            delivered,
            vec![(0, 0)],
            "a panic must stop delivery before the failing chunk"
        );
        assert_eq!(
            *executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![0, 1],
            "a sequential panic must not execute later chunks"
        );
        assert!(
            gate.is_aborted(),
            "a sequential task panic must abort the output gate"
        );
    }

    #[test]
    fn edge_ordered_merge_chunk0_spawn_failure_aborts_gate_without_starting_pool() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let executed = Arc::new(Mutex::new(Vec::new()));
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4usize)
            .map(|index| {
                let executed = Arc::clone(&executed);
                Box::new(move || {
                    executed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(index);
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        crate::scheduler::reset_test_spawned_workers();
        reset_ordered_dedicated_threads();
        reset_ordered_scheduler_teardown();
        inject_ordered_chunk_spawn_failure();
        let error = run_work_stealing_ordered(tasks, 2, &gate, |index, result| {
            panic!("no chunk may be delivered when chunk 0 fails to spawn: {index} {result}");
        })
        .expect_err("an injected chunk-0 spawn failure must be reported");
        let message = match error {
            OrderedRunError::Worker(message) => message,
            other => panic!("expected a worker failure, got {other:?}"),
        };
        assert!(
            message.contains("could not start the first chunk worker"),
            "the spawn failure must identify the first chunk worker, got: {message}"
        );
        assert!(
            message.contains("injected parallel chunk-0 spawn failure"),
            "the spawn failure must preserve its underlying cause, got: {message}"
        );
        assert!(
            gate.is_aborted(),
            "a chunk-0 spawn failure must abort the output gate"
        );
        assert!(
            executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "no chunk task, including chunk 0, may run after the spawn failure"
        );
        assert_eq!(
            ordered_dedicated_threads(),
            0,
            "the dedicated chunk-0 thread must not have spawned"
        );
        assert_eq!(
            crate::scheduler::test_spawned_workers(),
            0,
            "a chunk-0 spawn failure must abort before any scheduler pool thread is spawned"
        );
        assert!(
            ordered_scheduler_teardown().is_none(),
            "no scheduler pool may be created or torn down when chunk 0 fails to spawn"
        );
    }

    #[test]
    fn edge_ordered_merge_zero_workers_propagates_callback_error() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let executed = Arc::new(Mutex::new(Vec::new()));
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4usize)
            .map(|index| {
                let executed = Arc::clone(&executed);
                Box::new(move || {
                    executed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(index);
                    index
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        let mut delivered = Vec::new();
        let error = run_work_stealing_ordered(tasks, 0, &gate, |index, result| {
            delivered.push((index, result));
            if index == 1 {
                return Err(Error::Runtime(
                    "injected zero-worker callback failure".to_string(),
                    Span::unknown(),
                ));
            }
            Ok(OrderedMergeControl::Continue)
        })
        .expect_err("a callback error in the sequential zero-worker run must be reported");
        let message = match error {
            OrderedRunError::Callback(Error::Runtime(message, _)) => message,
            other => panic!("expected a callback failure, got {other:?}"),
        };
        assert!(
            message.contains("injected zero-worker callback failure"),
            "unexpected zero-worker callback failure message: {message}"
        );
        assert_eq!(
            delivered,
            vec![(0, 0), (1, 1)],
            "the callback error must end delivery at the failing chunk"
        );
        assert_eq!(
            *executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![0, 1],
            "a sequential callback error must not execute later chunks"
        );
        assert!(
            gate.is_aborted(),
            "a sequential callback error must abort the output gate"
        );
    }

    #[test]
    fn edge_limit_discriminants_classify_without_matching_the_message() {
        let span = Span::unknown();
        let step = Error::Limit(
            LimitKind::StepBudget,
            "a completely reworded step refusal".to_string(),
            span,
        );
        let output = Error::Limit(LimitKind::OutputLimit, step_budget_message(7), span);
        assert!(
            is_step_budget_error(&step),
            "the step-budget kind must classify a step refusal regardless of wording"
        );
        assert!(
            !is_step_budget_error(&output),
            "an output-limit error whose message merely reads like a step message is not a step error"
        );
        assert!(
            is_output_limit_error(&output),
            "the output-limit kind must classify an output refusal regardless of wording"
        );
        assert!(
            !is_output_limit_error(&step),
            "a step error must not be classified as an output-limit error"
        );
        let other = Error::Limit(LimitKind::IterationLimit, step_budget_message(7), span);
        assert!(
            !is_step_budget_error(&other) && !is_output_limit_error(&other),
            "an unrelated limit kind must not match either parallel classification"
        );
    }

    #[test]
    fn edge_ordered_merge_stop_delivers_no_later_chunks() {
        let gate = ChunkOutputGate::root(0, false, 4, 100);
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..4usize)
            .map(|index| Box::new(move || index) as Box<dyn FnOnce() -> usize + Send>)
            .collect();
        let mut delivered = Vec::new();
        run_work_stealing_ordered(tasks, 2, &gate, |index, result| {
            delivered.push((index, result));
            if index == 1 {
                Ok(OrderedMergeControl::Stop)
            } else {
                Ok(OrderedMergeControl::Continue)
            }
        })
        .expect("a stopped ordered merge must finish without deadlocking");
        assert_eq!(
            delivered,
            vec![(0, 0), (1, 1)],
            "an ordered merge stop must deliver exactly the prefix through the stop"
        );
    }

    #[test]
    fn edge_ordered_merge_stop_preserves_worker_failure() {
        let gate = ChunkOutputGate::root(0, false, 2, 100);
        let panicked = Arc::new(AtomicBool::new(false));
        let worker_panicked = Arc::clone(&panicked);
        let tasks: Vec<Box<dyn FnOnce() -> usize + Send>> = vec![
            Box::new(move || -> usize {
                while !worker_panicked.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                0
            }) as Box<dyn FnOnce() -> usize + Send>,
            Box::new(move || -> usize {
                panicked.store(true, Ordering::Release);
                panic!("injected ordered merge worker panic");
            }) as Box<dyn FnOnce() -> usize + Send>,
        ];
        let error = run_work_stealing_ordered(tasks, 1, &gate, |index, _result| {
            assert_eq!(index, 0, "the stop must end delivery at the first chunk");
            Ok(OrderedMergeControl::Stop)
        })
        .expect_err("a worker panic during a stopped ordered merge must not be discarded");
        let message = match error {
            OrderedRunError::Worker(message) => message,
            other => panic!("expected a worker failure, got {other:?}"),
        };
        assert!(
            message.contains("task panicked"),
            "unexpected worker failure message: {message}"
        );
    }

    #[test]
    fn edge_chunk_output_gate_abort_wakes_waiters() {
        let gate = ChunkOutputGate::root(0, false, 2, 10);
        let waiting = Arc::clone(&gate);
        let handle = std::thread::spawn(move || waiting.charge(1, 1));
        std::thread::sleep(std::time::Duration::from_millis(20));
        gate.abort();
        assert!(
            !handle.join().expect("aborted waiter finishes"),
            "an aborted gate must refuse a blocked later chunk"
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
    fn edge_chunk_step_allowances_partition_the_remaining_budget() {
        for (remaining, chunks) in [(0usize, 1usize), (1, 64), (25, 8), (100, 64)] {
            let allowances: Vec<usize> = (0..chunks)
                .map(|index| planned_chunk_step_allowance(remaining, index, chunks))
                .collect();
            let total: usize = allowances.iter().sum();
            assert_eq!(
                total, remaining,
                "chunk allowances must partition the remaining program budget"
            );
            assert!(
                allowances.iter().all(|allowance| *allowance <= remaining),
                "no chunk may receive more than the remaining program budget"
            );
            assert!(
                allowances.windows(2).all(|pair| pair[0] >= pair[1]),
                "chunk allowances must be deterministic and non-increasing"
            );
        }
        assert_eq!(planned_chunk_step_allowance(25, 0, 0), 0);
        assert_eq!(planned_chunk_step_allowance(25, 8, 8), 0);
    }

    #[test]
    fn edge_chunk_step_allowance_handles_tiny_remaining_budget() {
        let remaining = 3usize;
        let chunks = 64usize;
        let allowances: Vec<usize> = (0..chunks)
            .map(|index| planned_chunk_step_allowance(remaining, index, chunks))
            .collect();
        assert_eq!(
            &allowances[..4],
            &[1, 1, 1, 0],
            "a remaining budget smaller than the chunk count gives one step to the first chunks and zero to the rest"
        );
        assert_eq!(allowances.iter().sum::<usize>(), remaining);
        for index in 0..8 {
            assert_eq!(
                planned_chunk_step_allowance(25, index, 8),
                if index < 1 { 4 } else { 3 },
                "non-divisible budgets distribute the remainder deterministically to leading chunks"
            );
        }
    }

    #[test]
    fn edge_collection_call_rejects_a_non_function_callback() {
        let args = [Value::list(vec![Value::Number(1.0)]), Value::Number(2.0)];
        assert!(
            parse_collection_call("map", &args).is_err(),
            "a non-function callback must be refused with an error"
        );
        let missing = [Value::list(vec![Value::Number(1.0)])];
        assert!(
            parse_collection_call("map", &missing).is_err(),
            "a missing callback argument must be refused with an error"
        );
        let wrong_reduce_arity = [
            Value::list(vec![Value::Number(1.0)]),
            Value::Number(2.0),
            Value::Number(3.0),
            Value::Number(4.0),
        ];
        assert!(
            parse_collection_call("reduce", &wrong_reduce_arity).is_err(),
            "too many reduce arguments must be refused with an error"
        );
    }

    #[test]
    fn edge_chunk_step_allowance_window_inherits_consumption_across_items() {
        let remaining = 100usize;
        let chunks = 4usize;
        let allowance = planned_chunk_step_allowance(remaining, 0, chunks);
        assert_eq!(
            allowance, 25,
            "each chunk receives an equal partition share when the budget divides evenly"
        );
        let max_steps = 100usize;
        let chunk_start = max_steps.saturating_sub(allowance);
        assert_eq!(chunk_start, 75);
        let first = next_chunk_step_start(chunk_start, 0, max_steps);
        let second = next_chunk_step_start(chunk_start, 9, max_steps);
        let third = next_chunk_step_start(chunk_start, 18, max_steps);
        assert_eq!(
            (first, second, third),
            (75, 84, 93),
            "later items start after the steps earlier items in the same chunk consumed"
        );
        let third_used = max_steps - third;
        let consumed = 18 + third_used;
        assert_eq!(
            consumed, allowance,
            "items in one chunk spend at most the chunk's partition allowance"
        );
        assert_eq!(
            next_chunk_step_start(chunk_start, consumed, max_steps),
            100,
            "the next item starts at the program limit and is not run speculatively"
        );
    }

    #[test]
    fn edge_chunk_output_bytes_counts_newline_and_clamps() {
        let first = vec!["abc".to_string(), "de".to_string()];
        assert_eq!(
            output_bytes_of(&first),
            7,
            "each line counts its length plus one newline byte"
        );
        assert_eq!(output_bytes_of(&[]), 0, "empty output has zero bytes");
        assert_eq!(
            accumulate_output_bytes(4, &first, 12),
            11,
            "buffered bytes accumulate across lines including newlines"
        );
        assert_eq!(
            accumulate_output_bytes(4, &first, 10),
            10,
            "accumulated bytes clamp at the limit"
        );
        assert_eq!(accumulate_output_bytes(0, &[], 12), 0);
    }

    #[test]
    fn edge_output_bytes_of_counts_unicode_and_empty_lines() {
        assert_eq!(output_bytes_of(&[]), 0);
        assert_eq!(
            output_bytes_of(&[String::new()]),
            1,
            "an empty line still costs its newline byte"
        );
        let unicode = vec!["世界".to_string(), "🎉".to_string()];
        assert_eq!(
            output_bytes_of(&unicode),
            6 + 1 + 4 + 1,
            "UTF-8 byte lengths plus newlines must be counted exactly"
        );
    }

    #[test]
    fn output_byte_accounting_clamps_every_boundary() {
        let lines = vec!["é".to_string(), "🎉".to_string()];
        assert_eq!(accumulate_output_bytes(0, &lines, 100), 8);
        assert_eq!(
            accumulate_output_bytes(7, &lines, 10),
            10,
            "a partial charge clamps at the program limit"
        );
        assert_eq!(
            accumulate_output_bytes(4, &lines, 0),
            0,
            "a zero limit clamps every charge to zero"
        );
    }
}
