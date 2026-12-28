//! Thread-safe message channels for structured concurrency.
//!
//! `channel.send`, `channel.receive` and `channel.close` are runtime primitives
//! shared by both engines. A channel handle is a record whose hidden field holds
//! an opaque marker object; the marker resolves through the owning program's
//! side table, so a forged record or a handle from another program cannot reach
//! a channel. The channel state itself is locked so every message and close is
//! atomic with respect to concurrent senders, receivers and parallel children.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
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

static NEXT_MARKER: AtomicUsize = AtomicUsize::new(1);

fn next_marker_name() -> String {
    let serial = NEXT_MARKER.fetch_add(1, Ordering::Relaxed);
    format!("{HANDLE_MARKER_PREFIX}{serial:016x}")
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
}

impl ChannelFailure {
    pub(crate) fn into_error(self, span: Span) -> Error {
        match self {
            ChannelFailure::Runtime(message) => Error::Runtime(message, span),
            ChannelFailure::Limit(message) => Error::Limit(message, span),
        }
    }
}

fn runtime(message: impl Into<String>) -> ChannelFailure {
    ChannelFailure::Runtime(message.into())
}

fn limit(message: impl Into<String>) -> ChannelFailure {
    ChannelFailure::Limit(message.into())
}

/// One channel's synchronised buffer and closed flag.
pub(crate) struct ChannelState {
    inner: Mutex<ChannelInner>,
    not_empty: Condvar,
    not_full: Condvar,
    waiting_senders: AtomicUsize,
}

struct ChannelInner {
    buffer: VecDeque<Value>,
    capacity: Option<usize>,
    closed: bool,
}

impl ChannelState {
    /// A channel with an optional bounded capacity. `None` is unbounded.
    pub(crate) fn new(capacity: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ChannelInner {
                buffer: VecDeque::new(),
                capacity,
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            waiting_senders: AtomicUsize::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ChannelInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sends `value`, waiting for capacity on a bounded full channel. Sending
    /// on a closed channel is refused with a runtime failure.
    pub(crate) fn send(&self, value: Value) -> Result<(), ChannelFailure> {
        let mut inner = self.lock();
        loop {
            if inner.closed {
                return Err(runtime("channel.send: channel is closed"));
            }
            let has_room = inner
                .capacity
                .is_none_or(|capacity| inner.buffer.len() < capacity);
            if has_room {
                inner.buffer.push_back(value);
                self.not_empty.notify_one();
                return Ok(());
            }
            self.waiting_senders.fetch_add(1, Ordering::AcqRel);
            inner = self
                .not_full
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.waiting_senders.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Receives the next buffered item, waiting for one if the channel is open.
    /// Buffered items drain first; an empty closed channel is a runtime failure.
    pub(crate) fn receive(&self) -> Result<Value, ChannelFailure> {
        let mut inner = self.lock();
        loop {
            if let Some(value) = inner.buffer.pop_front() {
                self.not_full.notify_one();
                return Ok(value);
            }
            if inner.closed {
                return Err(runtime("channel.receive: channel is closed"));
            }
            inner = self
                .not_empty
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Closes the channel, waking every parked sender and receiver. Closing is
    /// idempotent.
    pub(crate) fn close(&self) -> Result<(), ChannelFailure> {
        let mut inner = self.lock();
        inner.closed = true;
        self.not_empty.notify_all();
        self.not_full.notify_all();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn waiting_senders(&self) -> usize {
        self.waiting_senders.load(Ordering::Acquire)
    }
}

/// The channel handles one program owns.
///
/// A handle's marker object is opaque; the side table maps it to the live
/// channel state. Root VMs own this through an `Arc`, and forks share the same
/// table so a handle passed to a parallel child or fiber reaches the same
/// channel.
pub(crate) struct ChannelProgram {
    channels: Mutex<HashMap<String, Arc<ChannelState>>>,
}

impl ChannelProgram {
    pub(crate) fn new_owner() -> Arc<Self> {
        Arc::new(Self {
            channels: Mutex::new(HashMap::new()),
        })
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
        if fields.len() != 1 {
            return None;
        }
        let ValueKind::Object(marker) = fields.get(HANDLE_FIELD)?.kind() else {
            return None;
        };
        if !is_handle_marker_name(&marker.name) {
            return None;
        }
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels.get(&marker.name).cloned()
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

pub(crate) fn send(program: &ChannelProgram, args: &[Value]) -> Result<Value, ChannelFailure> {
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
    state.send(args[1].clone())?;
    Ok(Value::Nothing())
}

pub(crate) fn receive(program: &ChannelProgram, args: &[Value]) -> Result<Value, ChannelFailure> {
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
    state.receive()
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
    state.close()?;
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
                ChannelFailure::Limit(_) => false,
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
}
