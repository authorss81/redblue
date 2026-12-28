//! Thread-safe message channels for structured concurrency.
//!
//! `channel.send`, `channel.receive` and `channel.close` are runtime primitives
//! shared by both engines. A channel handle is a record whose hidden field holds
//! an opaque marker object; the marker resolves through the owning program's
//! side table, so a forged record or a handle from another program cannot reach
//! a channel. The channel state itself is locked so every message and close is
//! atomic with respect to concurrent senders, receivers and parallel children.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::error::{Error, Span};
use crate::value::{Fields, Value, ValueKind};

/// The module name that spells the channel primitives.
pub(crate) const MODULE: &str = "channel";

/// The hidden field a channel handle carries.
pub(crate) const HANDLE_FIELD: &str = "__channel_handle";

const HANDLE_MARKER_PREFIX: &str = "__channel_handle_marker:";

/// The most channels one program may create. Keeping the side table bounded
/// stops a loop from allocating channel state without limit.
pub(crate) const MAX_CHANNELS: usize = 256;

/// The largest bounded channel capacity a program may request.
pub(crate) const MAX_CHANNEL_CAPACITY: usize = 1024 * 1024;

/// The most items a channel created without an explicit capacity retains before
/// refusing a send with a `Limit` failure. An "unbounded" channel is still
/// bounded by the runtime so a producer loop cannot exhaust memory.
pub(crate) const MAX_UNBOUNDED_CHANNEL_ITEMS: usize = 16 * 1024;

/// The byte budget one channel's buffered payloads may occupy. Both bounded and
/// unbounded channels enforce it, so a producer cannot fill a channel with a
/// small number of very large values.
pub(crate) const MAX_CHANNEL_BUFFER_BYTES: usize = 8 * 1024 * 1024;

const CANCELLATION_MARKER: &str = "cancelled because another task failed";

static NEXT_MARKER: AtomicUsize = AtomicUsize::new(1);

fn next_marker_name() -> String {
    let serial = NEXT_MARKER.fetch_add(1, Ordering::Relaxed);
    format!("{HANDLE_MARKER_PREFIX}{serial:016x}")
}

/// Whether a record's fields are the authenticated shape of a channel handle:
/// exactly one hidden field whose value is an opaque channel marker object.
///
/// The check is on the marker object itself, not on the field name alone, so an
/// ordinary user record that happens to have a `__channel_handle` field is not
/// hidden or rewritten when displayed.
pub(crate) fn is_channel_handle_fields(fields: &Fields) -> bool {
    if fields.len() != 1 {
        return false;
    }
    let Some(value) = fields.get(HANDLE_FIELD) else {
        return false;
    };
    matches!(
        value.kind(),
        ValueKind::Object(marker)
            if marker.fields.len() == 0 && is_handle_marker_name(&marker.name)
    )
}

/// Whether `name` is an internal channel-handle marker object name.
pub(crate) fn is_handle_marker_name(name: &str) -> bool {
    name.strip_prefix(HANDLE_MARKER_PREFIX)
        .is_some_and(|tag| tag.len() == 16 && tag.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A failure from one of the channel primitives.
#[derive(Debug)]
pub(crate) enum ChannelFailure {
    Runtime(String),
    Limit(String),
    /// A wait interrupted because another task in the same parallel scope
    /// failed. Carried as a distinct failure kind rather than a message the
    /// scope has to search for, so the scope reports the original error.
    Cancelled(String),
}

impl ChannelFailure {
    pub(crate) fn into_error(self, span: Span) -> Error {
        match self {
            ChannelFailure::Runtime(message) => Error::Runtime(message, span),
            ChannelFailure::Limit(message) => Error::Limit(message, span),
            ChannelFailure::Cancelled(message) => Error::Cancelled(message, span),
        }
    }
}

fn runtime(message: impl Into<String>) -> ChannelFailure {
    ChannelFailure::Runtime(message.into())
}

fn limit(message: impl Into<String>) -> ChannelFailure {
    ChannelFailure::Limit(message.into())
}

fn cancelled(op: &str) -> ChannelFailure {
    ChannelFailure::Cancelled(format!("{op}: {CANCELLATION_MARKER}"))
}

fn no_other_runnable(op: &str) -> ChannelFailure {
    runtime(format!(
        "{op}: cannot wait because no other task is runnable"
    ))
}

/// Whether `error` is a channel wait that was interrupted because another task
/// in its parallel scope failed. A structured scope reports the original failure
/// rather than the induced cancellation error.
pub(crate) fn is_cancellation_error(error: &Error) -> bool {
    matches!(error, Error::Cancelled(_, _))
}

/// A cancellation flag for one parallel scope. A nested scope's token also
/// observes its parent, so cancelling an outer scope stops waits anywhere below
/// it without permanently cancelling a later independent scope.
pub(crate) struct CancelToken {
    cancelled: AtomicBool,
    parent: Option<Arc<CancelToken>>,
}

impl CancelToken {
    pub(crate) fn child_of(parent: Option<Arc<CancelToken>>) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            parent,
        })
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.is_cancelled())
    }
}

/// One parked channel waiter's wakeup slot.
///
/// The slot is marked ready by the task that changes the channel state (or by
/// a scope cancel/release wakeup). The same waker also transfers the waiter's
/// program slot from waiting back to runnable before waking it, so the runnable
/// count never has a false zero between a notify and the woken thread running.
struct WaiterSlot {
    ready: Mutex<bool>,
    condvar: Condvar,
}

impl WaiterSlot {
    fn new() -> Self {
        Self {
            ready: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn mark_ready(&self) {
        let mut ready = self
            .ready
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *ready = true;
        self.condvar.notify_all();
    }

    fn wait(&self) {
        let mut ready = self
            .ready
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*ready {
            ready = self
                .condvar
                .wait(ready)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

fn wake_waiter(slot: &WaiterSlot, program: Option<&ChannelProgram>) {
    if let Some(program) = program {
        program.wake_waiter();
    }
    slot.mark_ready();
}

struct WaitControl<'a> {
    program: Option<&'a ChannelProgram>,
    cancel: Option<&'a CancelToken>,
    holds_slot: bool,
}

impl<'a> WaitControl<'a> {
    fn cancellation(&self, op: &str) -> Option<ChannelFailure> {
        if self.cancel.is_some_and(CancelToken::is_cancelled) {
            Some(cancelled(op))
        } else {
            None
        }
    }

    fn can_hold_slot(&self) -> bool {
        self.program.is_some() && self.holds_slot
    }

    fn try_block(&self) -> bool {
        self.program
            .is_some_and(ChannelProgram::try_block_runnable)
    }
}

struct BufferedItem {
    value: Value,
    bytes: usize,
}

/// One channel's synchronised buffer and closed flag.
pub(crate) struct ChannelState {
    inner: Mutex<ChannelInner>,
}

struct ChannelInner {
    buffer: VecDeque<BufferedItem>,
    buffer_bytes: usize,
    capacity: Option<usize>,
    closed: bool,
    senders: VecDeque<Arc<WaiterSlot>>,
    receivers: VecDeque<Arc<WaiterSlot>>,
}

impl ChannelState {
    /// A channel with an optional bounded capacity. `None` is unbounded.
    pub(crate) fn new(capacity: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ChannelInner {
                buffer: VecDeque::new(),
                buffer_bytes: 0,
                capacity,
                closed: false,
                senders: VecDeque::new(),
                receivers: VecDeque::new(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ChannelInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sends `value`, waiting for capacity on a bounded full channel. Sending
    /// on a closed channel is refused with a runtime failure. Direct callers
    /// (the unit tests) wait without a scope cancellation context.
    #[cfg(test)]
    pub(crate) fn send(&self, value: Value) -> Result<(), ChannelFailure> {
        self.send_with(value, None, None)
    }

    fn send_with(
        &self,
        value: Value,
        wait: Option<&WaitControl<'_>>,
        program: Option<&ChannelProgram>,
    ) -> Result<(), ChannelFailure> {
        let payload_bytes = value_bytes(&value);
        if payload_bytes > MAX_CHANNEL_BUFFER_BYTES {
            return Err(limit(format!(
                "channel.send: channel buffer byte limit of \
                 {MAX_CHANNEL_BUFFER_BYTES} bytes reached"
            )));
        }
        let mut inner = self.lock();
        loop {
            if inner.closed {
                return Err(runtime("channel.send: channel is closed"));
            }
            if inner.buffer_bytes.saturating_add(payload_bytes) > MAX_CHANNEL_BUFFER_BYTES {
                return Err(limit(format!(
                    "channel.send: channel buffer byte limit of \
                     {MAX_CHANNEL_BUFFER_BYTES} bytes reached"
                )));
            }
            match inner.capacity {
                Some(capacity) if inner.buffer.len() < capacity => {
                    inner.buffer.push_back(BufferedItem {
                        value,
                        bytes: payload_bytes,
                    });
                    inner.buffer_bytes = inner.buffer_bytes.saturating_add(payload_bytes);
                    if let Some(waiter) = inner.receivers.pop_front() {
                        wake_waiter(&waiter, program);
                    }
                    return Ok(());
                }
                None if inner.buffer.len() < MAX_UNBOUNDED_CHANNEL_ITEMS => {
                    inner.buffer.push_back(BufferedItem {
                        value,
                        bytes: payload_bytes,
                    });
                    inner.buffer_bytes = inner.buffer_bytes.saturating_add(payload_bytes);
                    if let Some(waiter) = inner.receivers.pop_front() {
                        wake_waiter(&waiter, program);
                    }
                    return Ok(());
                }
                None => {
                    return Err(limit(format!(
                        "channel.send: unbounded channel buffer limit of \
                         {MAX_UNBOUNDED_CHANNEL_ITEMS} items reached"
                    )));
                }
                Some(_) => {}
            }
            if let Some(control) = wait {
                if let Some(failure) = control.cancellation("channel.send") {
                    return Err(failure);
                }
                if !control.can_hold_slot() || !control.try_block() {
                    return Err(no_other_runnable("channel.send"));
                }
            }
            let waiter = Arc::new(WaiterSlot::new());
            inner.senders.push_back(Arc::clone(&waiter));
            drop(inner);
            waiter.wait();
            inner = self.lock();
        }
    }

    /// Receives the next buffered item, waiting for one if the channel is open.
    /// Buffered items drain first; an empty closed channel is a runtime failure.
    #[cfg(test)]
    pub(crate) fn receive(&self) -> Result<Value, ChannelFailure> {
        self.receive_with(None, None)
    }

    fn receive_with(
        &self,
        wait: Option<&WaitControl<'_>>,
        program: Option<&ChannelProgram>,
    ) -> Result<Value, ChannelFailure> {
        let mut inner = self.lock();
        loop {
            if let Some(item) = inner.buffer.pop_front() {
                inner.buffer_bytes = inner.buffer_bytes.saturating_sub(item.bytes);
                if let Some(waiter) = inner.senders.pop_front() {
                    wake_waiter(&waiter, program);
                }
                return Ok(item.value);
            }
            if inner.closed {
                return Err(runtime("channel.receive: channel is closed"));
            }
            if let Some(control) = wait {
                if let Some(failure) = control.cancellation("channel.receive") {
                    return Err(failure);
                }
                if !control.can_hold_slot() || !control.try_block() {
                    return Err(no_other_runnable("channel.receive"));
                }
            }
            let waiter = Arc::new(WaiterSlot::new());
            inner.receivers.push_back(Arc::clone(&waiter));
            drop(inner);
            waiter.wait();
            inner = self.lock();
        }
    }

    /// Closes the channel, waking every parked sender and receiver. Closing is
    /// idempotent.
    #[cfg(test)]
    pub(crate) fn close(&self) -> Result<(), ChannelFailure> {
        self.close_with(None)
    }

    fn close_with(&self, program: Option<&ChannelProgram>) -> Result<(), ChannelFailure> {
        let mut inner = self.lock();
        inner.closed = true;
        let waiters: Vec<Arc<WaiterSlot>> = inner
            .senders
            .drain(..)
            .chain(inner.receivers.drain(..))
            .collect();
        drop(inner);
        for waiter in waiters {
            wake_waiter(&waiter, program);
        }
        Ok(())
    }

    /// Wakes every parked sender and receiver so it can re-check its scope's
    /// cancellation flag or the program's runnable-task count.
    fn wake_all(&self, program: &ChannelProgram) {
        let waiters: Vec<Arc<WaiterSlot>> = {
            let mut inner = self.lock();
            inner
                .senders
                .drain(..)
                .chain(inner.receivers.drain(..))
                .collect()
        };
        for waiter in waiters {
            wake_waiter(&waiter, Some(program));
        }
    }

    #[cfg(test)]
    pub(crate) fn waiting_senders(&self) -> usize {
        self.lock().senders.len()
    }
}

/// An approximation of the memory one buffered payload retains, used to keep a
/// channel's total buffered bytes under [`MAX_CHANNEL_BUFFER_BYTES`].
///
/// The walk is iterative and records container identities so a shared or cyclic
/// value cannot loop or overflow the host stack.
fn value_bytes(value: &Value) -> usize {
    let mut total = 0usize;
    let mut seen = HashSet::new();
    let mut pending = vec![value.clone()];
    while let Some(current) = pending.pop() {
        let kind = current.kind();
        if let Some(identity) = crate::value::node_identity(kind) {
            if !seen.insert(identity) {
                continue;
            }
        }
        match kind {
            ValueKind::Nothing | ValueKind::Number(_) | ValueKind::Date(_) => {
                total = total.saturating_add(16);
            }
            ValueKind::YesNo(_) => total = total.saturating_add(8),
            ValueKind::Text(text) => total = total.saturating_add(16).saturating_add(text.len()),
            ValueKind::List(items) => {
                total = total
                    .saturating_add(24)
                    .saturating_add(items.len().saturating_mul(16));
                for item in items.iter() {
                    pending.push(item.clone());
                }
            }
            ValueKind::Record(fields) => {
                total = total
                    .saturating_add(24)
                    .saturating_add(fields.len().saturating_mul(16));
                for (key, value) in fields.iter() {
                    total = total.saturating_add(key.len());
                    pending.push(value.clone());
                }
            }
            ValueKind::Object(object) => {
                total = total
                    .saturating_add(24)
                    .saturating_add(object.name.len())
                    .saturating_add(object.fields.len().saturating_mul(16));
                for (key, value) in object.fields.iter() {
                    total = total.saturating_add(key.len());
                    pending.push(value.clone());
                }
            }
            ValueKind::Function(function) => {
                total = total
                    .saturating_add(64)
                    .saturating_add(function.name.len());
                for param in &function.params {
                    total = total.saturating_add(param.len());
                }
            }
            ValueKind::Builtin(name) => {
                total = total.saturating_add(16).saturating_add(name.len());
            }
            ValueKind::Duration(_) | ValueKind::Decimal(_) | ValueKind::BigInt(_) => {
                total = total.saturating_add(32);
            }
        }
        if total > MAX_CHANNEL_BUFFER_BYTES {
            return total;
        }
    }
    total
}

/// The channel handles one program owns.
///
/// A handle's marker object is opaque; the side table maps it to the live
/// channel state. Root VMs own this through an `Arc`, and forks share the same
/// table so a handle passed to a parallel child or fiber reaches the same
/// channel.
pub(crate) struct ChannelProgram {
    channels: Mutex<HashMap<String, Arc<ChannelState>>>,
    state: Mutex<ProgramState>,
}

#[derive(Default)]
struct ProgramState {
    /// Active execution contexts that can currently make progress: top-level
    /// runs, forked VMs running concurrently, and live parallel children.
    runnable: usize,
    /// Registered execution contexts currently parked in a channel wait.
    waiting: usize,
    /// Live parallel worker slots, including reserved slots not yet spawned.
    live_workers: usize,
}

/// Keeps one top-level VM run registered with its channel program for as long
/// as it executes, so a concurrently forked VM sees its runnable slot.
pub(crate) struct ActiveTaskGuard {
    program: Arc<ChannelProgram>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        self.program.release_active_task();
    }
}

impl ChannelProgram {
    pub(crate) fn new_owner() -> Arc<Self> {
        Arc::new(Self {
            channels: Mutex::new(HashMap::new()),
            state: Mutex::new(ProgramState::default()),
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ProgramState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers one active top-level execution context as runnable.
    pub(crate) fn register_task(self: &Arc<Self>) -> ActiveTaskGuard {
        let mut state = self.lock_state();
        state.runnable = state.runnable.saturating_add(1);
        drop(state);
        ActiveTaskGuard {
            program: Arc::clone(self),
        }
    }

    fn release_active_task(&self) {
        let mut state = self.lock_state();
        if state.runnable > 0 {
            state.runnable -= 1;
        }
        drop(state);
        self.wake_all_waiters();
    }

    /// Reserves one runnable slot per child and releases the parent's slot while
    /// it joins. Done under one lock so no waiter observes a false zero-runnable
    /// window between reserving children and parking the parent. Also enforces
    /// the program-wide live parallel-worker cap so nested scopes cannot
    /// multiply threads past the bound.
    pub(crate) fn enter_parallel_scope(
        &self,
        children: usize,
        release_parent: bool,
    ) -> Result<(), String> {
        let mut state = self.lock_state();
        let total_workers = state.live_workers.saturating_add(children);
        if total_workers > crate::parallel::MAX_LIVE_PARALLEL_WORKERS {
            return Err(format!(
                "parallel.run: at most {} parallel workers may be live at once \
                 in one program, got {total_workers}",
                crate::parallel::MAX_LIVE_PARALLEL_WORKERS
            ));
        }
        if release_parent && state.runnable > 0 {
            state.runnable -= 1;
        }
        state.runnable = state.runnable.saturating_add(children);
        state.live_workers = total_workers;
        Ok(())
    }

    /// Releases one worker slot as it finishes or a spawn fails.
    pub(crate) fn release_worker(&self) {
        let mut state = self.lock_state();
        if state.runnable > 0 {
            state.runnable -= 1;
        }
        if state.live_workers > 0 {
            state.live_workers -= 1;
        }
    }

    /// Restores a slot when a joining parent resumes.
    pub(crate) fn acquire_slot(&self) {
        let mut state = self.lock_state();
        state.runnable = state.runnable.saturating_add(1);
    }

    fn try_block_runnable(&self) -> bool {
        let mut state = self.lock_state();
        if state.runnable <= 1 {
            return false;
        }
        state.runnable -= 1;
        state.waiting = state.waiting.saturating_add(1);
        true
    }

    fn wake_waiter(&self) {
        let mut state = self.lock_state();
        state.waiting = state.waiting.saturating_sub(1);
        state.runnable = state.runnable.saturating_add(1);
    }

    /// Wakes every channel waiter so it can notice cancellation or a runnable
    /// count change without polling.
    pub(crate) fn wake_all_waiters(&self) {
        let states: Vec<Arc<ChannelState>> = {
            let channels = self
                .channels
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            channels.values().cloned().collect()
        };
        for state in states {
            state.wake_all(self);
        }
    }

    fn insert(&self, state: Arc<ChannelState>) -> Result<Value, ChannelFailure> {
        let name = next_marker_name();
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if channels.len() >= MAX_CHANNELS {
            return Err(limit(format!(
                "channel.create: at most {MAX_CHANNELS} channels may exist in one program"
            )));
        }
        channels.insert(name.clone(), state);
        let mut fields = Fields::new();
        fields.insert(HANDLE_FIELD.to_string(), Value::object(name, Fields::new()));
        Ok(Value::record(fields))
    }

    /// The live channel a handle value names in this program, or `None` for an
    /// ordinary record, a forged marker or a handle from another program.
    pub(crate) fn handle_state(&self, value: &Value) -> Option<Arc<ChannelState>> {
        let ValueKind::Record(fields) = value.kind() else {
            return None;
        };
        if !is_channel_handle_fields(fields) {
            return None;
        }
        let ValueKind::Object(marker) = fields.get(HANDLE_FIELD)?.kind() else {
            return None;
        };
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels.get(&marker.name).cloned()
    }

    #[cfg(test)]
    pub(crate) fn debug_counts(&self) -> (usize, usize, usize) {
        let state = self.lock_state();
        (state.runnable, state.waiting, state.live_workers)
    }
}

/// Releases a parallel child's runnable slot when its thread ends, including on
/// a panic, and cancels its scope when the child failed so blocked siblings wake.
pub(crate) struct ParallelChildGuard {
    program: Arc<ChannelProgram>,
    cancel: Arc<CancelToken>,
    failed: bool,
}

impl ParallelChildGuard {
    pub(crate) fn new(program: Arc<ChannelProgram>, cancel: Arc<CancelToken>) -> Self {
        Self {
            program,
            cancel,
            failed: true,
        }
    }

    pub(crate) fn mark_succeeded(&mut self) {
        self.failed = false;
    }
}

impl Drop for ParallelChildGuard {
    fn drop(&mut self) {
        if self.failed {
            self.cancel.cancel();
        }
        self.program.release_worker();
        self.program.wake_all_waiters();
    }
}

pub(crate) fn create(program: &ChannelProgram, args: &[Value]) -> Result<Value, ChannelFailure> {
    if args.len() > 1 {
        return Err(runtime(format!(
            "channel.create expects at most one capacity argument, got {} arguments",
            args.len()
        )));
    }
    let capacity = match args.first() {
        None => None,
        Some(value) => match value.kind() {
            ValueKind::Number(number) => {
                let number = *number;
                if !number.is_finite()
                    || number < 1.0
                    || number.fract() != 0.0
                    || number > MAX_CHANNEL_CAPACITY as f64
                {
                    return Err(runtime(format!(
                        "channel.create expects a whole capacity from 1 to {MAX_CHANNEL_CAPACITY}, got {number}"
                    )));
                }
                Some(number as usize)
            }
            _ => {
                return Err(runtime(format!(
                    "channel.create expects a whole capacity, got {value}"
                )))
            }
        },
    };
    let state = ChannelState::new(capacity);
    program.insert(state)
}

/// Runs one `channel.send` call from a VM that holds a runnable slot and may
/// belong to a cancellable parallel scope.
pub(crate) fn send(
    program: &ChannelProgram,
    args: &[Value],
    holds_slot: bool,
    cancel: Option<&CancelToken>,
) -> Result<Value, ChannelFailure> {
    if args.len() != 2 {
        return Err(runtime(format!(
            "channel.send expects a channel handle and a value, got {} arguments",
            args.len()
        )));
    }
    let state = program.handle_state(&args[0]).ok_or_else(|| {
        runtime(format!(
            "channel.send requires a channel handle, got {}",
            args[0]
        ))
    })?;
    let control = WaitControl {
        program: Some(program),
        cancel,
        holds_slot,
    };
    state.send_with(args[1].clone(), Some(&control), Some(program))?;
    Ok(Value::Nothing())
}

pub(crate) fn receive(
    program: &ChannelProgram,
    args: &[Value],
    holds_slot: bool,
    cancel: Option<&CancelToken>,
) -> Result<Value, ChannelFailure> {
    if args.len() != 1 {
        return Err(runtime(format!(
            "channel.receive expects a channel handle, got {} arguments",
            args.len()
        )));
    }
    let state = program.handle_state(&args[0]).ok_or_else(|| {
        runtime(format!(
            "channel.receive requires a channel handle, got {}",
            args[0]
        ))
    })?;
    let control = WaitControl {
        program: Some(program),
        cancel,
        holds_slot,
    };
    state.receive_with(Some(&control), Some(program))
}

pub(crate) fn close(program: &ChannelProgram, args: &[Value]) -> Result<Value, ChannelFailure> {
    if args.len() != 1 {
        return Err(runtime(format!(
            "channel.close expects a channel handle, got {} arguments",
            args.len()
        )));
    }
    let state = program.handle_state(&args[0]).ok_or_else(|| {
        runtime(format!(
            "channel.close requires a channel handle, got {}",
            args[0]
        ))
    })?;
    state.close_with(Some(program))?;
    Ok(Value::Nothing())
}

/// Parses a numeric capacity argument for tests and callers that need one.
#[cfg(test)]
fn number(n: f64) -> Value {
    Value::Number(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::{Duration, Instant};

    fn text(value: &Value) -> String {
        match value.kind() {
            ValueKind::Text(text) => text.to_string(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn edge_bounded_channel_blocks_sender_until_receive_frees_a_slot() {
        let channel = ChannelState::new(Some(1));
        channel.send(Value::Text("first")).expect("first fits");
        let sender_state = Arc::clone(&channel);
        let handle = thread::spawn(move || sender_state.send(Value::Text("second")));

        let started = Instant::now();
        while channel.waiting_senders() == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "a sender on a full bounded channel must park for capacity"
            );
            thread::yield_now();
        }

        assert_eq!(text(&channel.receive().expect("first drains")), "first");
        assert_eq!(text(&channel.receive().expect("second arrives")), "second");
        handle
            .join()
            .expect("sender thread completes")
            .expect("second fits after drain");
    }

    #[test]
    fn edge_close_wakes_a_blocked_sender_with_closed_error() {
        let channel = ChannelState::new(Some(1));
        channel.send(Value::Text("full")).expect("fills slot");
        let sender_state = Arc::clone(&channel);
        let handle = thread::spawn(move || sender_state.send(Value::Text("blocked")));

        let started = Instant::now();
        while channel.waiting_senders() == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "sender must park before close"
            );
            thread::yield_now();
        }
        channel.close().expect("close succeeds");
        let error = handle
            .join()
            .expect("sender thread completes")
            .expect_err("a sender woken by close must fail");
        assert!(
            match error {
                ChannelFailure::Runtime(message) => message.contains("closed"),
                ChannelFailure::Limit(_) | ChannelFailure::Cancelled(_) => false,
            },
            "a closed send must report the closed channel"
        );
    }

    #[test]
    fn edge_closed_channel_drains_buffered_items_before_reporting_closed() {
        let channel = ChannelState::new(None);
        channel.send(Value::Text("a")).expect("send a");
        channel.send(Value::Text("b")).expect("send b");
        channel.close().expect("close");
        assert_eq!(text(&channel.receive().expect("a buffers")), "a");
        assert_eq!(text(&channel.receive().expect("b buffers")), "b");
        assert!(channel.receive().is_err(), "drained closed receive refuses");
    }

    #[test]
    fn edge_forged_and_foreign_channel_handles_are_refused() {
        let first = ChannelProgram::new_owner();
        let second = ChannelProgram::new_owner();
        let handle = create(&first, &[number(2.0)]).expect("channel creates");
        assert!(first.handle_state(&handle).is_some());
        assert!(
            second.handle_state(&handle).is_none(),
            "a channel handle must not resolve in another program"
        );

        let mut numeric = Fields::new();
        numeric.insert(HANDLE_FIELD.to_string(), Value::Number(0.0));
        assert!(first.handle_state(&Value::record(numeric)).is_none());

        let mut marker = Fields::new();
        marker.insert(
            HANDLE_FIELD.to_string(),
            Value::object(format!("{HANDLE_MARKER_PREFIX}{:016x}", 1), Fields::new()),
        );
        assert!(
            first.handle_state(&Value::record(marker)).is_none(),
            "a marker this program never minted is not a channel handle"
        );
    }

    #[test]
    fn edge_ordinary_record_with_hidden_looking_field_is_not_a_handle() {
        let mut fields = Fields::new();
        fields.insert(
            HANDLE_FIELD.to_string(),
            Value::Text("ordinary".to_string()),
        );
        let record = Value::record(fields);
        assert!(
            !is_channel_handle_fields(match record.kind() {
                ValueKind::Record(fields) => fields,
                _ => unreachable!(),
            }),
            "a bare hidden field name must not authenticate a channel handle"
        );
    }

    #[test]
    fn edge_channel_capacity_bounds_are_enforced() {
        let program = ChannelProgram::new_owner();
        assert!(
            create(&program, &[]).is_ok(),
            "omitted capacity is unbounded"
        );
        assert!(
            create(&program, &[number(1.0)]).is_ok(),
            "capacity one is valid"
        );
        assert!(
            create(&program, &[number(MAX_CHANNEL_CAPACITY as f64)]).is_ok(),
            "the maximum capacity is valid"
        );
        for bad in [
            0.0,
            -1.0,
            1.5,
            f64::NAN,
            f64::INFINITY,
            (MAX_CHANNEL_CAPACITY + 1) as f64,
        ] {
            assert!(
                matches!(
                    create(&program, &[number(bad)]),
                    Err(ChannelFailure::Runtime(_))
                ),
                "capacity {bad} must be refused"
            );
        }
        assert!(
            matches!(
                create(&program, &[Value::Text("one")]),
                Err(ChannelFailure::Runtime(_))
            ),
            "a non-numeric capacity must be refused"
        );
        assert!(
            matches!(
                create(&program, &[number(1.0), number(2.0)]),
                Err(ChannelFailure::Runtime(_))
            ),
            "too many arguments must be refused"
        );
    }

    #[test]
    fn edge_channel_program_caps_the_number_of_live_channels() {
        let program = ChannelProgram::new_owner();
        for _ in 0..MAX_CHANNELS {
            create(&program, &[]).expect("within the channel cap");
        }
        assert!(
            matches!(create(&program, &[]), Err(ChannelFailure::Limit(_))),
            "creating past the channel cap must fail with a resource limit"
        );
    }

    #[test]
    fn edge_unbounded_channel_buffer_is_capped() {
        let channel = ChannelState::new(None);
        for index in 0..MAX_UNBOUNDED_CHANNEL_ITEMS {
            channel
                .send(Value::Number(index as f64))
                .expect("within the unbounded channel buffer cap");
        }
        assert!(
            matches!(
                channel.send(Value::Text("overflow".to_string())),
                Err(ChannelFailure::Limit(_))
            ),
            "an omitted-capacity channel must refuse a send past its buffer cap"
        );
    }

    #[test]
    fn edge_channel_buffer_byte_budget_refuses_large_payloads_and_frees_on_receive() {
        let chunk = Value::Text("x".repeat(1024 * 1024));
        let payload_bytes = value_bytes(&chunk);
        let fits = MAX_CHANNEL_BUFFER_BYTES / payload_bytes;

        for capacity in [None, Some(64)] {
            let channel = ChannelState::new(capacity);
            for _ in 0..fits {
                channel
                    .send(chunk.clone())
                    .expect("payloads within the byte budget are accepted");
            }
            assert!(
                matches!(channel.send(chunk.clone()), Err(ChannelFailure::Limit(_))),
                "a payload past the channel byte budget must fail with Limit"
            );
            assert!(
                channel.receive().is_ok(),
                "receiving frees buffered payload bytes"
            );
            channel
                .send(chunk.clone())
                .expect("a freed byte slot admits another payload");
        }
    }
}
