//! Thread-safe message channels for structured concurrency.
//!
//! `channel.send`, `channel.receive` and `channel.close` are runtime primitives
//! shared by both engines. A channel handle is a record whose hidden field holds
//! an opaque marker object; the marker resolves through the owning program's
//! side table, so a forged record or a handle from another program cannot reach
//! a channel. The channel state itself is locked so every message and close is
//! atomic with respect to concurrent senders, receivers and parallel children.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::error::{Error, LimitKind, Span};
use crate::value::{Fields, Value, ValueKind};

/// The module name that spells the channel primitives.
pub(crate) const MODULE: &str = "channel";

/// Receiver name the compiler uses for the native `new channel`, `send` and
/// `receive from` syntax. It cannot be written as an identifier, so a
/// program-declared `channel` module cannot shadow the language primitives
/// through the ordinary dotted-call path.
pub(crate) const NATIVE_SYNTAX_RECEIVER: &str = "$channel";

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

/// The byte budget every channel in one program shares together. The per-channel
/// cap alone would let 256 channels retain two gigabytes; charging the aggregate
/// keeps the whole program's buffered channel payloads bounded by one
/// runner-safe value.
pub(crate) const MAX_PROGRAM_CHANNEL_BYTES: usize = 8 * 1024 * 1024;

/// The process-wide registry of live minted channel markers, keyed by the
/// marker value's unique allocation identity. Display and inspection use this
/// registry to authenticate a handle without access to the owning
/// [`ChannelProgram`], so a user-built record that merely spells a marker name
/// keeps its own fields.
fn minted_markers() -> &'static Mutex<HashSet<usize>> {
    static MARKERS: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    MARKERS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn register_marker(identity: usize) {
    minted_markers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(identity);
}

fn unregister_marker(identity: usize) {
    minted_markers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&identity);
}

/// Whether `value` is a marker object this process actually minted for a
/// channel handle. A forged object with a matching marker-shaped name has a
/// different allocation identity and is not authenticated.
pub(crate) fn is_channel_marker_value(value: &Value) -> bool {
    let Some(ValueKind::Object(marker)) = value.kind_ref() else {
        return false;
    };
    if !marker.fields.is_empty() || !is_handle_marker_name(&marker.name) {
        return false;
    }
    let identity = crate::value::value_identity(value);
    minted_markers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&identity)
}

const CANCELLATION_MARKER: &str = "cancelled because another task failed";

static NEXT_MARKER: AtomicUsize = AtomicUsize::new(1);

fn next_marker_name() -> String {
    let serial = NEXT_MARKER.fetch_add(1, Ordering::Relaxed);
    format!("{HANDLE_MARKER_PREFIX}{serial:016x}")
}

/// Whether a record's fields are the authenticated shape of a channel handle:
/// exactly one hidden field whose value is a marker object minted by this
/// process.
///
/// The check authenticates the marker's allocation identity against the minted
/// marker registry, not just its name or the field name, so an ordinary user
/// record that happens to spell a marker-shaped name is not hidden or
/// rewritten when displayed.
pub(crate) fn is_channel_handle_fields(fields: &Fields) -> bool {
    if fields.len() != 1 {
        return false;
    }
    let Some(value) = fields.get(HANDLE_FIELD) else {
        return false;
    };
    is_channel_marker_value(value)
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

thread_local! {
    /// Cancellation failures converted to public `Runtime` errors on this
    /// worker thread. A `parallel.run` child consumes this at the worker
    /// boundary so it can still prefer a sibling's original failure without
    /// adding a variant to the public [`Error`] enum.
    static PENDING_CANCELLATIONS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

impl ChannelFailure {
    pub(crate) fn into_error(self, span: Span) -> Error {
        match self {
            ChannelFailure::Runtime(message) => Error::Runtime(message, span),
            ChannelFailure::Limit(message) => Error::Limit(LimitKind::Channel, message, span),
            ChannelFailure::Cancelled(message) => {
                PENDING_CANCELLATIONS.with(|pending| pending.borrow_mut().push(message.clone()));
                Error::Runtime(message, span)
            }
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

/// Records that `error` is a cancellation-induced runtime failure on this
/// thread. A nested scope calls this before returning a cancellation error so
/// the enclosing worker boundary can still classify it after the inner
/// thread-local state has been consumed.
pub(crate) fn record_cancellation(error: &Error) {
    if let Error::Runtime(message, _) = error {
        PENDING_CANCELLATIONS.with(|pending| pending.borrow_mut().push(message.clone()));
    }
}

/// Consumes the cancellation state recorded on this worker thread by
/// [`ChannelFailure::into_error`]. A structured scope reports the original
/// failure rather than the induced cancellation error; the public error surface
/// remains an ordinary `Runtime` error.
pub(crate) fn take_cancellation(outcome: &Result<Value, Error>) -> bool {
    PENDING_CANCELLATIONS.with(|pending| {
        let mut pending = pending.borrow_mut();
        let cancelled = match outcome {
            Err(Error::Runtime(message, _)) => pending.iter().any(|entry| entry == message),
            _ => false,
        };
        pending.clear();
        cancelled
    })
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

    /// Whether this token is `scope` itself or a nested descendant of it.
    /// Used to wake waiters parked anywhere inside an exiting scope, including
    /// in nested `parallel.run` scopes, without waking unrelated siblings or
    /// outer ancestors.
    pub(crate) fn is_within(&self, scope: &Arc<CancelToken>) -> bool {
        let mut current = Some(self);
        while let Some(token) = current {
            if std::ptr::eq(token, scope.as_ref()) {
                return true;
            }
            current = token.parent.as_deref();
        }
        false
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
    /// The parallel scope token of the task parked on this slot, if any.
    scope: Option<Arc<CancelToken>>,
}

impl WaiterSlot {
    fn new(scope: Option<Arc<CancelToken>>) -> Self {
        Self {
            ready: Mutex::new(false),
            condvar: Condvar::new(),
            scope,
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
    cancel: Option<&'a Arc<CancelToken>>,
    holds_slot: bool,
}

impl<'a> WaitControl<'a> {
    fn cancellation(&self, op: &str) -> Option<ChannelFailure> {
        if self.cancel.is_some_and(|token| token.is_cancelled()) {
            Some(cancelled(op))
        } else {
            None
        }
    }

    fn scope(&self) -> Option<Arc<CancelToken>> {
        self.cancel.cloned()
    }

    fn can_hold_slot(&self) -> bool {
        self.program.is_some() && self.holds_slot
    }

    fn try_block(&self) -> bool {
        self.program.is_some_and(ChannelProgram::try_block_runnable)
    }
}

struct BufferedItem {
    value: Value,
    bytes: usize,
}

/// A program-wide aggregate byte counter shared by every channel it owns.
struct ChannelBudget {
    used: AtomicUsize,
}

impl ChannelBudget {
    fn new() -> Self {
        Self {
            used: AtomicUsize::new(0),
        }
    }

    /// Charges `bytes` if the program's aggregate stays within
    /// [`MAX_PROGRAM_CHANNEL_BYTES`].
    fn try_charge(&self, bytes: usize) -> bool {
        if bytes > MAX_PROGRAM_CHANNEL_BYTES {
            return false;
        }
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            let Some(next) = used.checked_add(bytes) else {
                return false;
            };
            if next > MAX_PROGRAM_CHANNEL_BYTES {
                return false;
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(current) => used = current,
            }
        }
    }

    fn release(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            let next = used.saturating_sub(bytes);
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(current) => used = current,
            }
        }
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

/// One channel's synchronised buffer and closed flag.
pub(crate) struct ChannelState {
    inner: Mutex<ChannelInner>,
    budget: Option<Arc<ChannelBudget>>,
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
    #[cfg(test)]
    pub(crate) fn new(capacity: Option<usize>) -> Arc<Self> {
        Self::new_with_budget(capacity, None)
    }

    fn new_with_budget(capacity: Option<usize>, budget: Option<Arc<ChannelBudget>>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ChannelInner {
                buffer: VecDeque::new(),
                buffer_bytes: 0,
                capacity,
                closed: false,
                senders: VecDeque::new(),
                receivers: VecDeque::new(),
            }),
            budget,
        })
    }

    fn push_buffered(
        &self,
        inner: &mut ChannelInner,
        value: Value,
        bytes: usize,
    ) -> Result<(), ChannelFailure> {
        if let Some(budget) = &self.budget {
            if !budget.try_charge(bytes) {
                return Err(limit(format!(
                    "channel.send: program channel buffer byte limit of \
                     {MAX_PROGRAM_CHANNEL_BYTES} bytes reached"
                )));
            }
        }
        inner.buffer.push_back(BufferedItem { value, bytes });
        inner.buffer_bytes = inner.buffer_bytes.saturating_add(bytes);
        Ok(())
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
        // The channel is a Send boundary: promote the entire value graph to
        // shared atomic counting before another thread can observe it. This is
        // a no-op for an already-promoted graph, and it runs only once a send
        // has passed every validation check below so a rejected send leaves the
        // sender's value on its local fast path.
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
                    value.promote_for_send();
                    self.push_buffered(&mut inner, value, payload_bytes)?;
                    if let Some(waiter) = inner.receivers.pop_front() {
                        wake_waiter(&waiter, program);
                    }
                    return Ok(());
                }
                None if inner.buffer.len() < MAX_UNBOUNDED_CHANNEL_ITEMS => {
                    value.promote_for_send();
                    self.push_buffered(&mut inner, value, payload_bytes)?;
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
            let scope = if let Some(control) = wait {
                if let Some(failure) = control.cancellation("channel.send") {
                    return Err(failure);
                }
                if !control.can_hold_slot() || !control.try_block() {
                    return Err(no_other_runnable("channel.send"));
                }
                control.scope()
            } else {
                None
            };
            let waiter = Arc::new(WaiterSlot::new(scope));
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
                if let Some(budget) = &self.budget {
                    budget.release(item.bytes);
                }
                if let Some(waiter) = inner.senders.pop_front() {
                    wake_waiter(&waiter, program);
                }
                return Ok(item.value);
            }
            if inner.closed {
                return Err(runtime("channel.receive: channel is closed"));
            }
            let scope = if let Some(control) = wait {
                if let Some(failure) = control.cancellation("channel.receive") {
                    return Err(failure);
                }
                if !control.can_hold_slot() || !control.try_block() {
                    return Err(no_other_runnable("channel.receive"));
                }
                control.scope()
            } else {
                None
            };
            let waiter = Arc::new(WaiterSlot::new(scope));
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
        let mut waiters: Vec<Arc<WaiterSlot>> = inner.senders.drain(..).collect();
        waiters.extend(inner.receivers.drain(..));
        drop(inner);
        for waiter in waiters {
            wake_waiter(&waiter, program);
        }
        Ok(())
    }

    /// Wakes only the parked senders and receivers matching `predicate`, leaving
    /// waiters in unrelated scopes parked. A matched waiter is removed from the
    /// queue and its program slot is transferred back to runnable before it is
    /// signalled.
    fn wake_matching(&self, program: &ChannelProgram, predicate: impl Fn(&WaiterSlot) -> bool) {
        let waiters: Vec<Arc<WaiterSlot>> = {
            let mut inner = self.lock();
            let mut waiters = Vec::new();
            let mut senders = VecDeque::new();
            for waiter in inner.senders.drain(..) {
                if predicate(&waiter) {
                    waiters.push(waiter);
                } else {
                    senders.push_back(waiter);
                }
            }
            inner.senders = senders;
            let mut receivers = VecDeque::new();
            for waiter in inner.receivers.drain(..) {
                if predicate(&waiter) {
                    waiters.push(waiter);
                } else {
                    receivers.push_back(waiter);
                }
            }
            inner.receivers = receivers;
            waiters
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

impl Drop for ChannelState {
    fn drop(&mut self) {
        if let Some(budget) = &self.budget {
            let remaining = self.lock().buffer_bytes;
            budget.release(remaining);
        }
    }
}

/// The memory an allocation-backed [`Value`] node itself occupies: the shared
/// pointer slot plus the `Arc` control block and inline [`ValueKind`].
const VALUE_NODE_BYTES: usize = std::mem::size_of::<ValueKind>() + 2 * std::mem::size_of::<usize>();

/// One stored [`Value`] handle slot inside a list, record, object or closure
/// scope.
const VALUE_SLOT_BYTES: usize = std::mem::size_of::<Value>();

/// One entry of a field map: its key string header, value slot, and index/hash
/// bookkeeping.
const FIELD_ENTRY_OVERHEAD: usize =
    std::mem::size_of::<String>() + VALUE_SLOT_BYTES + std::mem::size_of::<usize>();

/// An approximation of the memory one buffered payload retains, used to keep a
/// channel's total buffered bytes under [`MAX_CHANNEL_BUFFER_BYTES`] and a
/// program's aggregate under [`MAX_PROGRAM_CHANNEL_BYTES`].
///
/// Every [`Value`] is an `Arc` allocation behind an eight-byte handle, so each
/// visited node is charged its real node size rather than only a bare slot. The
/// walk is iterative and records container identities so a shared or cyclic
/// value cannot loop or overflow the host stack.
fn value_bytes(value: &Value) -> usize {
    let mut total = 0usize;
    let mut seen = HashSet::new();
    let mut pending = vec![value.clone()];
    while let Some(current) = pending.pop() {
        if let Some(identity) = crate::value::value_node_identity(&current) {
            if !seen.insert(identity) {
                continue;
            }
        }
        total = total.saturating_add(VALUE_NODE_BYTES);
        current.with_kind(|kind| match kind {
            ValueKind::Nothing | ValueKind::Number(_) | ValueKind::YesNo(_) => {}
            ValueKind::Date(_)
            | ValueKind::Duration(_)
            | ValueKind::Decimal(_)
            | ValueKind::BigInt(_) => {
                total = total.saturating_add(32);
            }
            ValueKind::Weak(_) => {
                total = total.saturating_add(16);
            }
            ValueKind::Text(text) => {
                total = total.saturating_add(text.len());
            }
            ValueKind::List(items) => {
                total = total
                    .saturating_add(24)
                    .saturating_add(items.len().saturating_mul(VALUE_SLOT_BYTES));
                for item in items.iter() {
                    pending.push(item.clone());
                }
            }
            ValueKind::Record(fields) => {
                total = total
                    .saturating_add(std::mem::size_of::<Fields>())
                    .saturating_add(fields.len().saturating_mul(FIELD_ENTRY_OVERHEAD));
                for (key, value) in fields.iter() {
                    total = total.saturating_add(key.len());
                    pending.push(value.clone());
                }
            }
            ValueKind::Object(object) => {
                total = total
                    .saturating_add(std::mem::size_of::<crate::value::ObjectValue>())
                    .saturating_add(object.name.len())
                    .saturating_add(std::mem::size_of::<Fields>())
                    .saturating_add(object.fields.len().saturating_mul(FIELD_ENTRY_OVERHEAD));
                for (key, value) in object.fields.iter() {
                    total = total.saturating_add(key.len());
                    pending.push(value.clone());
                }
            }
            ValueKind::Function(function) => {
                total = total
                    .saturating_add(std::mem::size_of::<crate::value::FunctionValue>())
                    .saturating_add(function.name.len());
                for param in &function.params {
                    total = total.saturating_add(std::mem::size_of::<String>());
                    total = total.saturating_add(param.len());
                }
                for scope in function.captured.iter() {
                    total = total
                        .saturating_add(std::mem::size_of::<crate::value::CapturedScope>())
                        .saturating_add(scope.len().saturating_mul(FIELD_ENTRY_OVERHEAD));
                    for (name, captured) in scope.iter() {
                        total = total.saturating_add(name.len());
                        pending.push(captured.clone());
                    }
                }
                if let Some(scope) = function.module_scope() {
                    let address = std::sync::Arc::as_ptr(scope) as *const () as usize;
                    if seen.insert(address) {
                        total = total
                            .saturating_add(std::mem::size_of::<crate::value::CapturedScope>())
                            .saturating_add(scope.len().saturating_mul(FIELD_ENTRY_OVERHEAD));
                        for (name, captured) in scope.iter() {
                            total = total.saturating_add(name.len());
                            pending.push(captured.clone());
                        }
                    }
                }
            }
            ValueKind::Builtin(name) => {
                total = total.saturating_add(name.len());
            }
        });
        if total > MAX_CHANNEL_BUFFER_BYTES {
            return total;
        }
    }
    total
}

/// One live channel in a program's side table. The minted marker value is
/// retained here so its allocation identity stays unique for as long as the
/// channel lives.
struct ChannelEntry {
    marker: Value,
    state: Arc<ChannelState>,
}

impl Drop for ChannelEntry {
    fn drop(&mut self) {
        unregister_marker(crate::value::value_identity(&self.marker));
    }
}

/// The channel handles one program owns.
///
/// A handle's marker object is opaque; the side table maps the minted marker's
/// unique value identity to the live channel state, never a spellable name.
/// Root VMs own this through an `Arc`, and forks share the same table so a
/// handle passed to a parallel child or fiber reaches the same channel.
pub(crate) struct ChannelProgram {
    channels: Mutex<HashMap<usize, ChannelEntry>>,
    budget: Arc<ChannelBudget>,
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

impl ChannelProgram {
    pub(crate) fn new_owner() -> Arc<Self> {
        Arc::new(Self {
            channels: Mutex::new(HashMap::new()),
            budget: Arc::new(ChannelBudget::new()),
            state: Mutex::new(ProgramState::default()),
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ProgramState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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

    /// Starts a nested-capable parallel scope whose last exiting child hands its
    /// runnable slot to the joining parent, so the parent is accounted for
    /// continuously while it finishes the join and runs post-join work.
    pub(crate) fn begin_parallel_scope(
        self: &Arc<Self>,
        children: usize,
        parent_held_slot: bool,
        cancel: Arc<CancelToken>,
    ) -> Result<Arc<ParallelScope>, String> {
        self.enter_parallel_scope(children, parent_held_slot)?;
        Ok(Arc::new(ParallelScope {
            program: Arc::clone(self),
            token: cancel,
            retain_parent_slot: parent_held_slot,
            inner: Mutex::new(ParallelScopeInner {
                remaining_children: children,
                parent_slot_restored: false,
            }),
        }))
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

    /// Releases a live-worker reservation while leaving its runnable slot in
    /// place for the parent that takes over the scope.
    fn hand_worker_slot_to_parent(&self) {
        let mut state = self.lock_state();
        if state.live_workers > 0 {
            state.live_workers -= 1;
        }
    }

    /// Restores a slot when a joining parent resumes without a transferred slot.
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

    fn wake_waiters_matching(&self, predicate: impl Fn(&WaiterSlot) -> bool) {
        let states: Vec<Arc<ChannelState>> = {
            let channels = self
                .channels
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            channels
                .values()
                .map(|entry| Arc::clone(&entry.state))
                .collect()
        };
        for state in states {
            state.wake_matching(self, &predicate);
        }
    }

    /// Wakes channel waiters belonging to `scope` or a nested scope beneath it,
    /// so they can re-check the runnable-task count after a sibling in the
    /// enclosing scope exits. Waiters in unrelated sibling or outer scopes stay
    /// parked.
    pub(crate) fn wake_scope_waiters(&self, scope: &Arc<CancelToken>) {
        self.wake_waiters_matching(|waiter| {
            waiter
                .scope
                .as_ref()
                .is_some_and(|token| token.is_within(scope))
        });
    }

    /// Wakes channel waiters whose scope token (or an ancestor token) has been
    /// cancelled so they return the cancellation failure promptly.
    pub(crate) fn wake_cancelled_waiters(&self) {
        self.wake_waiters_matching(|waiter| {
            waiter
                .scope
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
        });
    }

    fn insert(&self, state: Arc<ChannelState>) -> Result<Value, ChannelFailure> {
        let name = next_marker_name();
        let marker = Value::object(name, Fields::new());
        let identity = crate::value::value_identity(&marker);
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if channels.len() >= MAX_CHANNELS {
            return Err(limit(format!(
                "channel.create: at most {MAX_CHANNELS} channels may exist in one program"
            )));
        }
        register_marker(identity);
        channels.insert(
            identity,
            ChannelEntry {
                marker: marker.clone(),
                state,
            },
        );
        let mut fields = Fields::new();
        fields.insert(HANDLE_FIELD.to_string(), marker);
        Ok(Value::record(fields))
    }

    /// The live channel a handle value names in this program, or `None` for an
    /// ordinary record, a forged marker or a handle from another program. The
    /// marker is authenticated by its allocation identity, not by its name.
    pub(crate) fn handle_state(&self, value: &Value) -> Option<Arc<ChannelState>> {
        let Some(ValueKind::Record(fields)) = value.kind_ref() else {
            return None;
        };
        if !is_channel_handle_fields(fields) {
            return None;
        }
        let marker = fields.get(HANDLE_FIELD)?;
        let identity = crate::value::value_identity(marker);
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels
            .get(&identity)
            .map(|entry| Arc::clone(&entry.state))
    }

    #[cfg(test)]
    pub(crate) fn debug_counts(&self) -> (usize, usize, usize) {
        let state = self.lock_state();
        (state.runnable, state.waiting, state.live_workers)
    }

    #[cfg(test)]
    pub(crate) fn debug_buffered_bytes(&self) -> usize {
        self.budget.used()
    }

    /// Reserves up to `requested` live parallel worker slots for a collection
    /// pipeline, intersecting the request with the program-wide live-worker
    /// budget. Refuses with a message once the budget is exhausted so nested
    /// collections cannot multiply worker threads without bound.
    pub(crate) fn reserve_collection_workers(
        self: &Arc<Self>,
        requested: usize,
    ) -> Result<CollectionWorkerReservation, String> {
        if requested == 0 {
            return Ok(CollectionWorkerReservation {
                program: Arc::clone(self),
                workers: 0,
            });
        }
        let mut state = self.lock_state();
        let remaining =
            crate::parallel::MAX_LIVE_PARALLEL_WORKERS.saturating_sub(state.live_workers);
        if remaining == 0 {
            return Err(collection_worker_cap_error(state.live_workers, requested));
        }
        let workers = requested.min(remaining);
        state.live_workers = state.live_workers.saturating_add(workers);
        Ok(CollectionWorkerReservation {
            program: Arc::clone(self),
            workers,
        })
    }

    /// Atomically reserves live parallel worker slots for a multi-chunk
    /// collection plan against the program-wide cap. When only one slot remains
    /// free the plan cannot fund both a dedicated chunk-0 thread and a scheduler
    /// pool worker, so it returns a zero-slot reservation without ever taking
    /// that last slot; a concurrent planner therefore never observes a
    /// transiently exhausted budget and spuriously refuses. Refuses only when
    /// no slot is free at all.
    pub(crate) fn reserve_planned_collection_workers(
        self: &Arc<Self>,
        requested: usize,
    ) -> Result<CollectionWorkerReservation, String> {
        if requested == 0 {
            return Ok(CollectionWorkerReservation {
                program: Arc::clone(self),
                workers: 0,
            });
        }
        let mut state = self.lock_state();
        let remaining =
            crate::parallel::MAX_LIVE_PARALLEL_WORKERS.saturating_sub(state.live_workers);
        if remaining == 0 {
            return Err(collection_worker_cap_error(state.live_workers, requested));
        }
        if remaining == 1 {
            return Ok(CollectionWorkerReservation {
                program: Arc::clone(self),
                workers: 0,
            });
        }
        let workers = requested.min(remaining);
        state.live_workers = state.live_workers.saturating_add(workers);
        Ok(CollectionWorkerReservation {
            program: Arc::clone(self),
            workers,
        })
    }
}

/// Actionable refusal for a collection worker plan that found no free slot in
/// the program-wide live-worker budget.
fn collection_worker_cap_error(live_workers: usize, requested: usize) -> String {
    let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
    let remaining = cap.saturating_sub(live_workers);
    format!(
        "parallel: at most {cap} parallel workers may be live at once in one program: requested {requested} worker(s), {remaining} of {cap} slots free ({live_workers} live)"
    )
}

/// Releases a collection pipeline's reserved live-worker slots when dropped,
/// including when the scheduler refuses to start or a task panics.
pub(crate) struct CollectionWorkerReservation {
    program: Arc<ChannelProgram>,
    workers: usize,
}

impl CollectionWorkerReservation {
    pub(crate) fn workers(&self) -> usize {
        self.workers
    }
}

impl Drop for CollectionWorkerReservation {
    fn drop(&mut self) {
        if self.workers == 0 {
            return;
        }
        let mut state = self.program.lock_state();
        state.live_workers = state.live_workers.saturating_sub(self.workers);
    }
}

struct ParallelScopeInner {
    remaining_children: usize,
    parent_slot_restored: bool,
}

/// One live `parallel.run` scope. Every child guard holds an `Arc` to it so the
/// last child to exit can transfer its runnable slot to the joining parent
/// before any waiter is woken, eliminating the false-zero-runnable window in
/// nested scopes.
pub(crate) struct ParallelScope {
    program: Arc<ChannelProgram>,
    token: Arc<CancelToken>,
    retain_parent_slot: bool,
    inner: Mutex<ParallelScopeInner>,
}

impl ParallelScope {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, ParallelScopeInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Cancels this scope and wakes only waiters whose scope is cancelled.
    pub(crate) fn cancel(&self) {
        self.token.cancel();
        self.program.wake_cancelled_waiters();
    }

    /// Releases one child when it exits normally or fails (including a spawn
    /// failure). The last child in a scope retains the runnable slot for the
    /// joining parent when the parent itself holds one; every child releases its
    /// live-worker slot. Waiters in the exiting child's scope are woken only for
    /// runnable-count rechecks, while a failure wakes only cancelled waiters.
    pub(crate) fn finish_child(&self, failed: bool) {
        if failed {
            self.token.cancel();
        }
        let transfer = {
            let mut inner = self.lock_inner();
            inner.remaining_children = inner.remaining_children.saturating_sub(1);
            if inner.remaining_children == 0
                && self.retain_parent_slot
                && !inner.parent_slot_restored
            {
                inner.parent_slot_restored = true;
                true
            } else {
                false
            }
        };
        if transfer {
            self.program.hand_worker_slot_to_parent();
        } else {
            self.program.release_worker();
        }
        if failed {
            self.program.wake_cancelled_waiters();
        } else {
            self.program.wake_scope_waiters(&self.token);
        }
    }

    pub(crate) fn parent_slot_restored(&self) -> bool {
        self.lock_inner().parent_slot_restored
    }
}

/// Releases a parallel child's runnable slot when its thread ends, including on
/// a panic, and cancels its scope when the child failed so blocked siblings wake.
pub(crate) struct ParallelChildGuard {
    scope: Arc<ParallelScope>,
    failed: bool,
}

impl ParallelChildGuard {
    pub(crate) fn new(scope: Arc<ParallelScope>) -> Self {
        Self {
            scope,
            failed: true,
        }
    }

    pub(crate) fn mark_succeeded(&mut self) {
        self.failed = false;
    }
}

impl Drop for ParallelChildGuard {
    fn drop(&mut self) {
        self.scope.finish_child(self.failed);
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
        Some(value) => match value.as_number() {
            Some(number) => {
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
            None => {
                return Err(runtime(format!(
                    "channel.create expects a whole capacity, got {value}"
                )))
            }
        },
    };
    let state = ChannelState::new_with_budget(capacity, Some(Arc::clone(&program.budget)));
    program.insert(state)
}

/// Runs one `channel.send` call from a VM that holds a runnable slot and may
/// belong to a cancellable parallel scope.
pub(crate) fn send(
    program: &ChannelProgram,
    args: &[Value],
    holds_slot: bool,
    cancel: Option<&Arc<CancelToken>>,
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
    cancel: Option<&Arc<CancelToken>>,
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
        match value.as_text() {
            Some(text) => text.to_string(),
            None => panic!("expected text, got {value:?}"),
        }
    }

    #[test]
    fn edge_rejected_channel_send_leaves_local_value_unpromoted() {
        let channel = ChannelState::new(Some(1));
        channel.close().expect("closing an empty channel succeeds");
        let local = Value::list(vec![
            Value::Text("rejected local text".to_string()),
            Value::Number(1.0),
            Value::Number(2.0),
        ]);
        let before_promotions = crate::intrusive::rc_promotion_operations();
        let failure = channel
            .send(local.clone())
            .expect_err("a closed channel must reject the send");
        assert!(
            matches!(&failure, ChannelFailure::Runtime(message) if message.contains("closed")),
            "the rejection should name the closed channel: {failure:?}"
        );
        assert_eq!(
            crate::intrusive::rc_promotion_operations(),
            before_promotions,
            "a rejected send must not promote the sender's local value graph"
        );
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
        let _serial = crate::value::cycle_test_lock();
        {
            let first = ChannelProgram::new_owner();
            let second = ChannelProgram::new_owner();
            let handle = create(&first, &[number(2.0)]).expect("channel creates");
            assert!(first.handle_state(&handle).is_some());
            assert!(
                first.handle_state(&handle.clone()).is_some(),
                "a copied handle keeps the minted marker identity"
            );
            assert!(
                second.handle_state(&handle).is_none(),
                "a channel handle must not resolve in another program"
            );

            let mut numeric = Fields::new();
            numeric.insert(HANDLE_FIELD.to_string(), Value::Number(0.0));
            assert!(first.handle_state(&Value::record(numeric)).is_none());

            let real_marker_name = match handle.kind_ref() {
                Some(ValueKind::Record(fields)) => {
                    match fields.get(HANDLE_FIELD).expect("marker").kind_ref() {
                        Some(ValueKind::Object(marker)) => marker.name.clone(),
                        _ => panic!("expected marker object"),
                    }
                }
                _ => panic!("expected handle record"),
            };
            let mut forged = Fields::new();
            forged.insert(
                HANDLE_FIELD.to_string(),
                Value::object(real_marker_name.clone(), Fields::new()),
            );
            assert!(
                first.handle_state(&Value::record(forged)).is_none(),
                "a forged marker with a live minted-looking name must be refused"
            );

            let mut unminted = Fields::new();
            unminted.insert(
                HANDLE_FIELD.to_string(),
                Value::object(format!("{HANDLE_MARKER_PREFIX}{:016x}", 1), Fields::new()),
            );
            assert!(
                first.handle_state(&Value::record(unminted)).is_none(),
                "a marker this program never minted is not a channel handle"
            );
        }
        crate::value::collect_cycles();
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
            !is_channel_handle_fields(match record.kind_ref() {
                Some(ValueKind::Record(fields)) => fields,
                _ => unreachable!(),
            }),
            "a bare hidden field name must not authenticate a channel handle"
        );
    }

    #[test]
    fn edge_channel_capacity_bounds_are_enforced() {
        let _serial = crate::value::cycle_test_lock();
        {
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
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_channel_program_caps_the_number_of_live_channels() {
        let _serial = crate::value::cycle_test_lock();
        {
            let program = ChannelProgram::new_owner();
            for _ in 0..MAX_CHANNELS {
                create(&program, &[]).expect("within the channel cap");
            }
            assert!(
                matches!(create(&program, &[]), Err(ChannelFailure::Limit(_))),
                "creating past the channel cap must fail with a resource limit"
            );
        }
        crate::value::collect_cycles();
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
    fn edge_cancelled_wait_is_distinct_from_an_ordinary_runtime_failure() {
        let parent = CancelToken::child_of(None);
        let child = CancelToken::child_of(Some(Arc::clone(&parent)));
        assert!(
            !child.is_cancelled(),
            "a fresh child scope is not cancelled"
        );
        parent.cancel();
        assert!(
            child.is_cancelled(),
            "cancelling a parent scope must cancel nested scopes"
        );
        let error = cancelled("channel.receive").into_error(Span::new(1, 1));
        assert!(
            matches!(error, Error::Runtime(_, _)),
            "cancellation keeps the public Runtime error surface"
        );
        assert!(
            take_cancellation(&Err(error.clone())),
            "an interrupted wait must stay identifiable to the parallel scope"
        );
        let ordinary = Error::Runtime("boom".to_string(), Span::new(1, 1));
        assert!(
            !take_cancellation(&Err(ordinary.clone())),
            "an ordinary runtime failure is not a cancellation"
        );
        assert_eq!(error.label(), "RuntimeError");
        assert_eq!(ordinary.label(), "RuntimeError");
    }

    #[test]
    fn edge_collection_worker_reservation_intersects_the_live_worker_budget() {
        let program = ChannelProgram::new_owner();
        let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
        let first = program
            .reserve_collection_workers(cap - 2)
            .expect("a reservation below the cap must be accepted");
        assert_eq!(first.workers(), cap - 2);
        let second = program
            .reserve_collection_workers(10)
            .expect("the remaining budget must be granted up to the cap");
        assert_eq!(second.workers(), 2);
        assert!(
            program.reserve_collection_workers(1).is_err(),
            "a reservation past the program-wide cap must be refused"
        );
        drop(first);
        drop(second);
        assert_eq!(
            program.debug_counts(),
            (0, 0, 0),
            "dropping the reservations must release every reserved worker"
        );
        assert!(program.reserve_collection_workers(4).is_ok());
    }

    #[test]
    fn edge_planned_collection_reservation_leaves_last_slot_untouched() {
        let program = ChannelProgram::new_owner();
        let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
        let held = program
            .reserve_collection_workers(cap - 1)
            .expect("holding all but one slot must succeed");
        let fallback = program
            .reserve_planned_collection_workers(10)
            .expect("a plan with one free slot must fall back to zero slots");
        assert_eq!(
            fallback.workers(),
            0,
            "a single free slot cannot fund a dedicated thread and a pool worker"
        );
        assert_eq!(
            program.debug_counts().2,
            cap - 1,
            "the zero-slot fallback must not take the last free slot"
        );
        let last = program
            .reserve_collection_workers(1)
            .expect("the last free slot must remain available to a concurrent planner");
        assert_eq!(last.workers(), 1);
        assert_eq!(program.debug_counts().2, cap);
        let error = match program.reserve_planned_collection_workers(10) {
            Ok(_) => panic!("a fully exhausted budget must refuse the plan"),
            Err(error) => error,
        };
        assert!(
            error.contains("requested 10 worker(s)"),
            "the refusal must report the requested count, got: {error}"
        );
        assert!(
            error.contains(&format!("0 of {cap} slots free ({cap} live)")),
            "the refusal must report the remaining capacity and live count, got: {error}"
        );
        drop(last);
        drop(fallback);
        drop(held);
        assert_eq!(program.debug_counts().2, 0);
    }

    #[test]
    fn edge_parallel_scope_enforces_live_worker_cap_and_releases_slots() {
        let program = ChannelProgram::new_owner();
        let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
        assert_eq!(program.debug_counts(), (0, 0, 0));
        assert!(
            program.enter_parallel_scope(cap, false).is_ok(),
            "exactly the live-worker cap must be accepted"
        );
        assert_eq!(program.debug_counts(), (cap, 0, cap));
        assert!(
            program.enter_parallel_scope(1, false).is_err(),
            "one worker past the live-worker cap must be refused"
        );
        for _ in 0..cap {
            program.release_worker();
        }
        assert_eq!(
            program.debug_counts(),
            (0, 0, 0),
            "releasing every worker must restore all slots"
        );
        assert!(program.enter_parallel_scope(1, false).is_ok());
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

    #[test]
    fn edge_channel_byte_budget_refuses_oversized_single_payload_and_honors_exact_boundary() {
        let oversized = Value::Text("x".repeat(MAX_CHANNEL_BUFFER_BYTES));
        assert!(
            value_bytes(&oversized) > MAX_CHANNEL_BUFFER_BYTES,
            "the oversized payload must exceed the budget on its own"
        );
        for capacity in [None, Some(1)] {
            let channel = ChannelState::new(capacity);
            assert!(
                matches!(
                    channel.send(oversized.clone()),
                    Err(ChannelFailure::Limit(_))
                ),
                "a single payload over the byte cap must fail with Limit"
            );
            channel
                .send(Value::Text("small".to_string()))
                .expect("a refused payload must not occupy the channel");
            assert_eq!(
                text(&channel.receive().expect("small payload arrives")),
                "small"
            );
        }

        let text_overhead = value_bytes(&Value::Text(String::new()));
        let exact = Value::Text("x".repeat(MAX_CHANNEL_BUFFER_BYTES - text_overhead));
        assert_eq!(value_bytes(&exact), MAX_CHANNEL_BUFFER_BYTES);
        for capacity in [None, Some(4)] {
            let channel = ChannelState::new(capacity);
            channel
                .send(exact.clone())
                .expect("a payload exactly at the byte cap must be accepted");
            assert!(
                matches!(
                    channel.send(Value::Number(1.0)),
                    Err(ChannelFailure::Limit(_))
                ),
                "one more payload past the exact cap must fail with Limit"
            );
            let received = channel.receive().expect("the exact payload drains");
            assert_eq!(
                text(&received).len(),
                MAX_CHANNEL_BUFFER_BYTES - text_overhead
            );
            channel
                .send(Value::Number(1.0))
                .expect("receiving frees buffered bytes");
        }
    }

    #[test]
    fn edge_channel_byte_budget_accounts_for_closure_captured_scopes() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut scope = crate::value::CapturedScope::new();
            scope.insert(
                "captured_list".to_string(),
                Value::list(vec![Value::Text("x".repeat(MAX_CHANNEL_BUFFER_BYTES))]),
            );
            let closure = Value::Function(Box::new(crate::value::FunctionValue::new(
                "captures_large_value".to_string(),
                Vec::new(),
                crate::value::FunctionBody::Statements(std::sync::Arc::new(Vec::new())),
                std::sync::Arc::new(vec![scope]),
            )));
            assert!(
                value_bytes(&closure) > MAX_CHANNEL_BUFFER_BYTES,
                "closure byte accounting must traverse captured scopes"
            );
            let channel = ChannelState::new(None);
            assert!(
                matches!(channel.send(closure), Err(ChannelFailure::Limit(_))),
                "sending a closure over a large captured value must fail with Limit"
            );
        }
        crate::value::collect_cycles();
    }

    fn module_scope(
        entries: impl IntoIterator<Item = (String, Value)>,
    ) -> std::sync::Arc<crate::value::CapturedScope> {
        std::sync::Arc::new(entries.into_iter().collect())
    }

    fn module_function(
        name: &str,
        scope: Option<std::sync::Arc<crate::value::CapturedScope>>,
    ) -> Value {
        let mut function = crate::value::FunctionValue::new(
            name.to_string(),
            Vec::new(),
            crate::value::FunctionBody::Statements(std::sync::Arc::new(Vec::new())),
            std::sync::Arc::new(Vec::new()),
        );
        if let Some(scope) = scope {
            function = function.with_module_scope(scope);
        }
        Value::Function(Box::new(function))
    }

    fn insert_raw_field(record: &Value, name: &str, value: Value) {
        let fields = match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected record, got {:?}", record.kind()),
        };
        let pointer = crate::value::Shared::as_ptr(fields) as *mut Fields;
        // SAFETY: the test is the only thread touching the record and the map
        // is not borrowed across the call.
        unsafe {
            (*pointer).insert(name.to_string(), value);
        }
    }

    #[test]
    fn edge_channel_byte_budget_accounts_for_module_scope_once_and_traverses_values() {
        let _serial = crate::value::cycle_test_lock();
        {
            let payload = 4096usize;
            let scope =
                module_scope([("module_value".to_string(), Value::Text("x".repeat(payload)))]);
            let with_scope = module_function("f", Some(Arc::clone(&scope)));
            let bare = module_function("f", None);
            let single_cost = value_bytes(&with_scope) - value_bytes(&bare);
            assert!(
            single_cost >= payload,
            "channel byte accounting must traverse module scope values: {single_cost} < {payload}"
        );
            let shared_pair = Value::list(vec![
                module_function("f", Some(Arc::clone(&scope))),
                module_function("f", Some(Arc::clone(&scope))),
            ]);
            let bare_pair =
                Value::list(vec![module_function("f", None), module_function("f", None)]);
            assert_eq!(
                value_bytes(&shared_pair) - value_bytes(&bare_pair),
                single_cost,
                "two functions sharing one module scope must count that scope once"
            );
            let channel = ChannelState::new(None);
            channel
                .send(module_function("f", Some(scope)))
                .expect("a module function within budget is sendable");
            let huge_scope = module_scope([(
                "payload".to_string(),
                Value::Text("x".repeat(MAX_CHANNEL_BUFFER_BYTES)),
            )]);
            let huge = module_function("f", Some(huge_scope));
            assert!(
                matches!(channel.send(huge), Err(ChannelFailure::Limit(_))),
                "sending a module function over the byte budget must fail with Limit"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_channel_byte_budget_terminates_on_cyclic_module_scope() {
        let _serial = crate::value::cycle_test_lock();
        {
            let payload = 4096usize;
            let record = Value::record(Fields::new());
            let scope = module_scope([
                ("record".to_string(), record.clone()),
                ("payload".to_string(), Value::Text("x".repeat(payload))),
            ]);
            let function = module_function("f", Some(Arc::clone(&scope)));
            insert_raw_field(&record, "loop", function.clone());
            let bytes = value_bytes(&function);
            assert!(
                bytes >= payload,
                "cyclic module scope must still count its payload: {bytes} < {payload}"
            );
            assert!(
                bytes < payload * 2,
                "cyclic module scope must be walked once, not repeated: {bytes}"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_program_channel_byte_budget_is_aggregate_and_frees_on_receive() {
        let _serial = crate::value::cycle_test_lock();
        {
            let program = ChannelProgram::new_owner();
            let chunk = Value::Text("x".repeat(512 * 1024 - 64));
            let bytes = value_bytes(&chunk);
            let fits = MAX_PROGRAM_CHANNEL_BYTES / bytes;
            assert!(fits >= 4, "test chunk must fit several times in the budget");
            let first = create(&program, &[number(MAX_CHANNEL_CAPACITY as f64)]).expect("first");
            let second = create(&program, &[number(MAX_CHANNEL_CAPACITY as f64)]).expect("second");
            let half = fits / 2;
            for _ in 0..half {
                send(&program, &[first.clone(), chunk.clone()], true, None)
                    .expect("within the aggregate budget on the first channel");
            }
            for _ in 0..(fits - half) {
                send(&program, &[second.clone(), chunk.clone()], true, None)
                    .expect("within the aggregate budget on the second channel");
            }
            assert_eq!(
                program.debug_buffered_bytes(),
                fits * bytes,
                "the program must account every channel's buffered payload bytes"
            );
            assert!(
                matches!(
                    send(&program, &[second.clone(), chunk.clone()], true, None),
                    Err(ChannelFailure::Limit(_))
                ),
                "a second channel must not bypass the program-wide byte budget"
            );
            assert!(
                receive(&program, std::slice::from_ref(&first), true, None).is_ok(),
                "receiving from either channel frees its payload bytes"
            );
            assert_eq!(program.debug_buffered_bytes(), (fits - 1) * bytes);
            send(&program, &[second.clone(), chunk.clone()], true, None)
                .expect("freed program bytes admit another payload on any channel");
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_channel_state_drop_releases_program_budget() {
        let budget = Arc::new(ChannelBudget::new());
        let state = ChannelState::new_with_budget(Some(4), Some(Arc::clone(&budget)));
        let chunk = Value::Text("x".repeat(1024));
        let bytes = value_bytes(&chunk);
        state.send(chunk).expect("payload fits");
        assert_eq!(budget.used(), bytes);
        drop(state);
        assert_eq!(
            budget.used(),
            0,
            "dropping a channel must release its retained payload bytes"
        );
    }

    #[test]
    fn edge_user_crafted_marker_name_record_displays_its_fields() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut fields = Fields::new();
            fields.insert(
                HANDLE_FIELD.to_string(),
                Value::object(format!("{HANDLE_MARKER_PREFIX}{:016x}", 1), Fields::new()),
            );
            let forged = Value::record(fields);
            assert_eq!(
                forged.to_string(),
                "{__channel_handle: <object>}",
                "a user-built record spelling a marker name must keep its field on display"
            );
            let Some(ValueKind::Record(fields)) = forged.kind_ref() else {
                panic!("expected record");
            };
            assert!(
                !is_channel_handle_fields(fields),
                "a marker name alone must not authenticate a handle for display"
            );
            let program = ChannelProgram::new_owner();
            let handle = create(&program, &[]).expect("channel creates");
            assert_eq!(
                handle.to_string(),
                "{}",
                "a genuinely minted handle still displays opaquely"
            );
        }
        crate::value::collect_cycles();
    }
}
