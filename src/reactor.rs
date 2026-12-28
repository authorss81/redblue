//! Non-blocking async timer and stream readiness reactor.
//!
//! Phase 170 supplies the runtime primitives a Redblue fiber runtime can build
//! on, and connects the scheduler and stdlib blocking I/O calls to them. A
//! waiter thread (or a scheduler worker thread) registers a monotonic timer, a
//! stream file descriptor, or a manual completion handle with the reactor and
//! parks on the returned [`Token`] until the timer expires, the stream is ready,
//! or another thread signals completion. The reactor itself never spins: Linux
//! and Android wait in `epoll_wait`, macOS/iOS/FreeBSD/DragonFly use `kqueue`,
//! other Unix targets fall back to `poll`, and Windows drives an IOCP
//! completion port for wakeups with `WSAPoll` stream readiness. Per-waiter wake
//! pipes (Windows completion packets) let another thread cancel a handle or
//! wake every parked waiter immediately.
//!
//! **Handles are one-shot capabilities.** Registering a timer, stream, or manual
//! handle mints a fresh [`Token`] that is never reused. Once the handle fires,
//! is cancelled, is signalled, or its outcome is consumed it is closed, and
//! later attempts to cancel or park on it fail with
//! [`ReactorError::ClosedHandle`]. A park timeout does not close the handle, so
//! a caller can retry after a bounded wait.
//!
//! **Cancellation before readiness is prompt.** Cancelling an active handle
//! records a cancellation outcome and wakes every parked waiter, waking the
//! waiter for that token with [`ReactorError::Cancelled`] instead of leaving it
//! blocked until the remote peer acts. A cancellation outcome that no waiter is
//! parked on is reported by [`Reactor::wait_events`] as
//! [`ReactorEvent::Cancelled`] so a scheduler loop also observes it. Handles are
//! bounded by [`MAX_HANDLES`], and completed cancellation/readiness outcomes by
//! [`MAX_COMPLETED_OUTCOMES`], so a program that opens and drops timers in a
//! loop cannot exhaust memory.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The largest number of live (active) handles one reactor accepts.
pub const MAX_HANDLES: usize = 1024;

/// The largest number of unconsumed handle outcomes the reactor remembers.
///
/// Outcomes are consumed by [`Reactor::park`] or [`Reactor::wait_events`]. If a
/// program cancels handles and never parks on them, the oldest outcomes are
/// evicted once this bound is reached instead of growing without limit.
pub const MAX_COMPLETED_OUTCOMES: usize = 1024;

/// A raw operating-system descriptor watched for readiness.
///
/// On Unix this is a file descriptor; on Windows it is a Winsock socket
/// descriptor stored in a signed 32-bit value. Targets with no epoll, kqueue,
/// or Winsock polling support compile the timer and manual-handle side of the
/// reactor but return [`ReactorError::Unsupported`] for stream readiness
/// registrations.
pub type RawDescriptor = i32;

/// A one-shot handle minted by the reactor.
///
/// Tokens are opaque and never reused. Tokens occupy the lower half of the
/// pointer-width tag space; its top bit is reserved for internal wake
/// descriptors, so a forged or stale token can never alias another registration
/// or wake event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Token(u64);

impl Token {
    /// The raw monotonic number, useful for ordering tests and diagnostics.
    pub fn get(self) -> u64 {
        self.0
    }

    fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

/// What a stream registration wants to be woken for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interest {
    Readable,
    Writable,
    ReadWrite,
}

impl Interest {
    fn is_readable(self) -> bool {
        matches!(self, Interest::Readable | Interest::ReadWrite)
    }

    fn is_writable(self) -> bool {
        matches!(self, Interest::Writable | Interest::ReadWrite)
    }
}

/// The readiness flags reported for a stream event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Readiness {
    pub readable: bool,
    pub writable: bool,
}

impl Readiness {
    /// Builds an explicit readiness value.
    pub fn new(readable: bool, writable: bool) -> Self {
        Self { readable, writable }
    }

    /// Whether neither direction is ready.
    pub fn is_empty(self) -> bool {
        !self.readable && !self.writable
    }
}

/// One event produced by the reactor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactorEvent {
    /// A registered timer reached its deadline.
    TimerFired { token: Token },
    /// A registered stream reported readiness.
    Ready { token: Token, readiness: Readiness },
    /// A manual handle registered with [`Reactor::manual`] was signalled.
    Signaled { token: Token },
    /// A handle was cancelled and no parked waiter consumed the cancellation.
    Cancelled { token: Token },
}

impl ReactorEvent {
    /// The handle token this event completes.
    pub fn token(self) -> Token {
        match self {
            ReactorEvent::TimerFired { token }
            | ReactorEvent::Ready { token, .. }
            | ReactorEvent::Signaled { token }
            | ReactorEvent::Cancelled { token } => token,
        }
    }
}

/// Failures reported by the reactor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReactorError {
    /// An operating-system call failed.
    Io {
        operation: &'static str,
        message: String,
    },
    /// The handle was never registered, already fired, was cancelled, or is a
    /// closed descriptor.
    ClosedHandle,
    /// The descriptor is already watched by this reactor.
    AlreadyRegistered,
    /// A park or wait timeout elapsed before the handle completed.
    Timeout,
    /// The handle was cancelled before it became ready.
    Cancelled,
    /// The handle is not a manual completion handle and cannot be signalled.
    NotSignalable,
    /// The live-handle bound was reached.
    TooManyHandles { max: usize },
    /// A timer delay could not be represented on this host's clock.
    TimerOverflow,
    /// The monotonic token space is exhausted.
    HandleSpaceExhausted,
    /// Stream readiness is not implemented on this target.
    Unsupported,
}

impl fmt::Display for ReactorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReactorError::Io { operation, message } => {
                write!(formatter, "reactor {operation} failed: {message}")
            }
            ReactorError::ClosedHandle => {
                write!(formatter, "the reactor handle is closed or unknown")
            }
            ReactorError::AlreadyRegistered => {
                write!(
                    formatter,
                    "the descriptor is already registered with this reactor"
                )
            }
            ReactorError::Timeout => write!(formatter, "the reactor wait timed out"),
            ReactorError::Cancelled => {
                write!(
                    formatter,
                    "the reactor handle was cancelled before readiness"
                )
            }
            ReactorError::NotSignalable => {
                write!(formatter, "only a manual reactor handle can be signalled")
            }
            ReactorError::TooManyHandles { max } => {
                write!(
                    formatter,
                    "the reactor handle limit of {max} has been reached"
                )
            }
            ReactorError::TimerOverflow => {
                write!(
                    formatter,
                    "the timer delay cannot be represented on this clock"
                )
            }
            ReactorError::HandleSpaceExhausted => {
                write!(formatter, "the reactor token space is exhausted")
            }
            ReactorError::Unsupported => {
                write!(
                    formatter,
                    "stream readiness is not supported on this target"
                )
            }
        }
    }
}

impl std::error::Error for ReactorError {}

#[derive(Debug, Clone, Copy)]
enum Handle {
    Timer {
        deadline: Instant,
    },
    Stream {
        fd: RawDescriptor,
        interest: Interest,
    },
    Manual,
}

#[derive(Debug, Clone, Copy)]
enum Outcome {
    Ready(ReactorEvent),
    Cancelled,
    #[cfg(any(not(any(target_os = "linux", target_os = "android")), test))]
    Closed,
}

/// The high bit representable in a pointer-width tag is reserved for internal
/// wake descriptors so wake events can never collide with user-visible tokens.
///
/// The base follows `usize::BITS` because kqueue stores the tag in `udata` and
/// IOCP stores it in a pointer-sized completion key. A hard-coded bit 63 would
/// be truncated on 32-bit targets and decode as an ordinary user token.
const INTERNAL_TAG_BASE: u64 = 1 << (usize::BITS - 1);

/// Builds an internal wake tag that fits in a pointer-sized kernel/user field.
#[cfg(any(unix, windows))]
fn internal_wake_tag(id: u64) -> u64 {
    INTERNAL_TAG_BASE | (id & (INTERNAL_TAG_BASE - 1))
}

/// Converts an internal tag for storage in a pointer-sized backend field,
/// checking in debug builds that no bit is lost in the round-trip.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly"
))]
fn tag_to_pointer(tag: u64) -> *mut libc::c_void {
    let pointer = tag as usize as *mut libc::c_void;
    debug_assert_eq!(
        pointer as usize as u64, tag,
        "the reactor tag must fit in a pointer-width backend field"
    );
    pointer
}

struct State {
    next_token: u64,
    active: HashMap<Token, Handle>,
    streams: HashMap<RawDescriptor, Token>,
    timers: BTreeSet<(Instant, Token)>,
    outcomes: BTreeMap<Token, Outcome>,
    parked: HashMap<Token, usize>,
}

impl State {
    fn new() -> Self {
        Self {
            next_token: 1,
            active: HashMap::new(),
            streams: HashMap::new(),
            timers: BTreeSet::new(),
            outcomes: BTreeMap::new(),
            parked: HashMap::new(),
        }
    }

    fn allocate_token(&mut self) -> Result<Token, ReactorError> {
        let raw = self.next_token;
        if raw >= INTERNAL_TAG_BASE {
            return Err(ReactorError::HandleSpaceExhausted);
        }
        let next = raw
            .checked_add(1)
            .ok_or(ReactorError::HandleSpaceExhausted)?;
        self.next_token = next;
        Ok(Token::from_raw(raw))
    }

    fn is_parked(&self, token: Token) -> bool {
        self.parked.contains_key(&token)
    }

    fn record_outcome(&mut self, token: Token, outcome: Outcome) {
        self.outcomes.insert(token, outcome);
        while self.outcomes.len() > MAX_COMPLETED_OUTCOMES {
            let victim = self
                .outcomes
                .keys()
                .copied()
                .find(|candidate| !self.is_parked(*candidate));
            match victim {
                Some(candidate) => {
                    self.outcomes.remove(&candidate);
                }
                None => break,
            }
        }
    }

    fn collect_due_timers(&mut self, now: Instant) {
        loop {
            let key = match self.timers.iter().next().copied() {
                Some(key) if key.0 <= now => key,
                _ => break,
            };
            self.timers.remove(&key);
            let (deadline, token) = key;
            if let Some(handle) = self.active.remove(&token) {
                match handle {
                    Handle::Timer {
                        deadline: active_deadline,
                    } if active_deadline == deadline => {
                        self.record_outcome(
                            token,
                            Outcome::Ready(ReactorEvent::TimerFired { token }),
                        );
                    }
                    other => {
                        self.active.insert(token, other);
                    }
                }
            }
        }
    }

    fn stream_snapshot(&self) -> Vec<(Token, RawDescriptor, Interest)> {
        let mut snapshot: Vec<_> = self
            .active
            .iter()
            .filter_map(|(token, handle)| match handle {
                Handle::Stream { fd, interest } => Some((*token, *fd, *interest)),
                Handle::Timer { .. } | Handle::Manual => None,
            })
            .collect();
        snapshot.sort_by_key(|(token, _, _)| token.get());
        snapshot
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendEvent {
    Ready {
        token: Token,
        readiness: Readiness,
    },
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    Closed {
        token: Token,
    },
}

impl BackendEvent {
    fn token(self) -> Token {
        match self {
            BackendEvent::Ready { token, .. } => token,
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            BackendEvent::Closed { token } => token,
        }
    }
}

struct Inner {
    backend: backend::Backend,
    state: Mutex<State>,
}

impl Inner {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cancel(&self, token: Token) -> Result<(), ReactorError> {
        {
            let mut state = self.lock_state();
            let handle = state
                .active
                .remove(&token)
                .ok_or(ReactorError::ClosedHandle)?;
            match handle {
                Handle::Timer { deadline } => {
                    state.timers.remove(&(deadline, token));
                }
                Handle::Stream { fd, .. } => {
                    if state.streams.get(&fd) == Some(&token) {
                        state.streams.remove(&fd);
                    }
                    self.backend.deregister(fd);
                }
                Handle::Manual => {}
            }
            state.record_outcome(token, Outcome::Cancelled);
        }
        self.backend.wake();
        Ok(())
    }

    fn signal(&self, token: Token) -> Result<(), ReactorError> {
        {
            let mut state = self.lock_state();
            match state.active.get(&token) {
                Some(Handle::Manual) => {
                    state.active.remove(&token);
                }
                Some(_) => return Err(ReactorError::NotSignalable),
                None => return Err(ReactorError::ClosedHandle),
            }
            state.record_outcome(token, Outcome::Ready(ReactorEvent::Signaled { token }));
        }
        self.backend.wake();
        Ok(())
    }

    fn apply_stream_events(&self, state: &mut State, events: Vec<BackendEvent>) {
        for event in events {
            let token = event.token();
            let (fd, interest) = match state.active.remove(&token) {
                Some(Handle::Stream { fd, interest }) => (fd, interest),
                Some(other) => {
                    // A token identifies one handle kind forever; receiving a
                    // readiness event for a timer or manual token means the
                    // backend reported something stale, so ignore it safely.
                    state.active.insert(token, other);
                    continue;
                }
                None => continue,
            };
            if state.streams.get(&fd) == Some(&token) {
                state.streams.remove(&fd);
            }
            self.backend.deregister(fd);
            match event {
                BackendEvent::Ready {
                    readiness: raw_readiness,
                    ..
                } => {
                    let readiness = Readiness::new(
                        interest.is_readable() && raw_readiness.readable,
                        interest.is_writable() && raw_readiness.writable,
                    );
                    state.record_outcome(
                        token,
                        Outcome::Ready(ReactorEvent::Ready { token, readiness }),
                    );
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                BackendEvent::Closed { .. } => {
                    state.record_outcome(token, Outcome::Closed);
                }
            }
        }
    }
}

struct ParkRegistration {
    inner: Arc<Inner>,
    token: Token,
}

impl Drop for ParkRegistration {
    fn drop(&mut self) {
        let mut state = self.inner.lock_state();
        if let Some(count) = state.parked.get_mut(&self.token) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.parked.remove(&self.token);
            }
        }
    }
}

/// A non-blocking timer and stream readiness reactor.
///
/// Create one with [`Reactor::new`], register timers with [`Reactor::timer`]
/// and stream descriptors with [`Reactor::register_stream`], then park a
/// waiter thread on one handle with [`Reactor::park`] or drive a scheduler
/// loop with [`Reactor::wait_events`]. Cloneable [`ReactorHandle`] values let
/// other threads cancel a registration or wake the reactor.
pub struct Reactor {
    inner: Arc<Inner>,
}

impl Reactor {
    /// Creates a reactor with its OS event backend and self-pipe waker.
    pub fn new() -> Result<Self, ReactorError> {
        let backend = backend::Backend::new()?;
        Ok(Self {
            inner: Arc::new(Inner {
                backend,
                state: Mutex::new(State::new()),
            }),
        })
    }

    /// A cloneable handle that can cancel registrations or wake the reactor.
    pub fn handle(&self) -> ReactorHandle {
        ReactorHandle {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Registers a timer that fires `delay` from now.
    ///
    /// A zero delay is accepted and is due immediately. Timer handles are
    /// one-shot and cap at [`MAX_HANDLES`] live registrations.
    pub fn timer(&self, delay: Duration) -> Result<Token, ReactorError> {
        self.register_timer(delay)
    }

    /// Registers a timer, alias for [`Reactor::timer`].
    pub fn register_timer(&self, delay: Duration) -> Result<Token, ReactorError> {
        let deadline = Instant::now()
            .checked_add(delay)
            .ok_or(ReactorError::TimerOverflow)?;
        let token = {
            let mut state = self.inner.lock_state();
            if state.active.len() >= MAX_HANDLES {
                return Err(ReactorError::TooManyHandles { max: MAX_HANDLES });
            }
            let token = state.allocate_token()?;
            state.active.insert(token, Handle::Timer { deadline });
            state.timers.insert((deadline, token));
            token
        };
        self.inner.backend.wake();
        Ok(token)
    }

    /// Registers a descriptor for readable readiness.
    pub fn readable(&self, fd: RawDescriptor) -> Result<Token, ReactorError> {
        self.register_stream(fd, Interest::Readable)
    }

    /// Registers a descriptor for readable and writable readiness.
    pub fn register_stream(
        &self,
        fd: RawDescriptor,
        interest: Interest,
    ) -> Result<Token, ReactorError> {
        if fd < 0 {
            return Err(ReactorError::ClosedHandle);
        }
        let token = {
            let mut state = self.inner.lock_state();
            if state.active.len() >= MAX_HANDLES {
                return Err(ReactorError::TooManyHandles { max: MAX_HANDLES });
            }
            if state.streams.contains_key(&fd) {
                return Err(ReactorError::AlreadyRegistered);
            }
            let token = state.allocate_token()?;
            self.inner.backend.register(fd, token, interest)?;
            state.active.insert(token, Handle::Stream { fd, interest });
            state.streams.insert(fd, token);
            token
        };
        self.inner.backend.wake();
        Ok(token)
    }

    /// Registers a manual completion handle.
    ///
    /// The handle is completed from any thread with [`Reactor::signal`] or
    /// [`ReactorHandle::signal`], which is how the scheduler and stdlib hand
    /// the result of a blocking I/O operation back to a thread parked on the
    /// reactor without tying that wait to an OS descriptor.
    pub fn manual(&self) -> Result<Token, ReactorError> {
        let token = {
            let mut state = self.inner.lock_state();
            if state.active.len() >= MAX_HANDLES {
                return Err(ReactorError::TooManyHandles { max: MAX_HANDLES });
            }
            let token = state.allocate_token()?;
            state.active.insert(token, Handle::Manual);
            token
        };
        self.inner.backend.wake();
        Ok(token)
    }

    /// Completes a manual handle and wakes any waiter parked on it.
    ///
    /// Signalling a timer or stream handle is refused with
    /// [`ReactorError::NotSignalable`]; an already completed or unknown handle
    /// is [`ReactorError::ClosedHandle`].
    pub fn signal(&self, token: Token) -> Result<(), ReactorError> {
        self.inner.signal(token)
    }

    /// Cancels an active timer, stream, or manual registration.
    ///
    /// Cancelling an already fired, already cancelled, or unknown handle is a
    /// clean [`ReactorError::ClosedHandle`]. Cancellation wakes any parked
    /// waiter so it observes [`ReactorError::Cancelled`] promptly.
    pub fn cancel(&self, token: Token) -> Result<(), ReactorError> {
        self.inner.cancel(token)
    }

    /// Wakes a blocked wait without changing any handle state.
    pub fn wake(&self) {
        self.inner.backend.wake();
    }

    /// Parks the current thread until `token` becomes ready.
    ///
    /// A `timeout` of `Some(limit)` bounds the wait; when the limit elapses the
    /// handle stays live and [`ReactorError::Timeout`] is returned so the
    /// caller can retry or cancel it. `Some(Duration::ZERO)` performs one
    /// non-blocking poll before reporting a timeout. A cancelled handle returns
    /// [`ReactorError::Cancelled`]; a handle that is no longer active returns
    /// [`ReactorError::ClosedHandle`].
    pub fn park(
        &self,
        token: Token,
        timeout: Option<Duration>,
    ) -> Result<ReactorEvent, ReactorError> {
        let registration = {
            let mut state = self.inner.lock_state();
            let count = state.parked.entry(token).or_insert(0);
            *count += 1;
            ParkRegistration {
                inner: Arc::clone(&self.inner),
                token,
            }
        };
        let start = Instant::now();
        let mut polled_zero = false;
        loop {
            let generation = self.inner.backend.generation();
            let snapshot = {
                let mut state = self.inner.lock_state();
                state.collect_due_timers(Instant::now());
                if let Some(outcome) = state.outcomes.remove(&token) {
                    drop(state);
                    drop(registration);
                    return match outcome {
                        Outcome::Ready(event) => Ok(event),
                        Outcome::Cancelled => Err(ReactorError::Cancelled),
                        #[cfg(any(not(any(target_os = "linux", target_os = "android")), test))]
                        Outcome::Closed => Err(ReactorError::ClosedHandle),
                    };
                }
                if !state.active.contains_key(&token) {
                    drop(state);
                    drop(registration);
                    return Err(ReactorError::ClosedHandle);
                }
                let elapsed = start.elapsed();
                let limit_hit = match timeout {
                    Some(limit) if limit.is_zero() => polled_zero,
                    Some(limit) => elapsed >= limit,
                    None => false,
                };
                if limit_hit {
                    drop(state);
                    drop(registration);
                    return Err(ReactorError::Timeout);
                }
                let remaining = timeout.map(|limit| limit.saturating_sub(elapsed));
                if timeout.is_some_and(|limit| limit.is_zero()) {
                    polled_zero = true;
                }
                let now = Instant::now();
                let next_timer = state
                    .timers
                    .iter()
                    .next()
                    .map(|(deadline, _)| deadline.saturating_duration_since(now));
                let wait = min_timeout(remaining, next_timer);
                (wait, state.stream_snapshot())
            };
            let (wait, snapshot) = snapshot;
            let events = self.inner.backend.wait(generation, wait, &snapshot)?;
            let had_events = !events.is_empty();
            {
                let mut state = self.inner.lock_state();
                state.collect_due_timers(Instant::now());
                self.inner.apply_stream_events(&mut state, events);
            }
            if had_events {
                self.inner.backend.wake();
            }
        }
    }

    /// Waits until at least one handle fires, or `timeout` elapses.
    ///
    /// Outcomes are returned in ascending token order and consumed. A ready,
    /// cancelled, or closed outcome whose token already has a thread parked in
    /// [`Reactor::park`] when this call inspects the outcome map is left for
    /// that waiter, so mixed `park` and `wait_events` do not steal an event
    /// from an active waiter. The guarantee applies only while a waiter is
    /// already parked: a handle completed before its owner enters `park` has an
    /// unclaimed outcome that this method may consume, as can a direct caller
    /// using a mix of `wait_events` and `park` without coordinating the two.
    /// Otherwise a cancellation is reported as [`ReactorEvent::Cancelled`] so a
    /// scheduler-driven loop sees it immediately even when no waiter was
    /// parked, and an externally closed descriptor returns
    /// [`ReactorError::ClosedHandle`]. An empty vector means the timeout
    /// elapsed without any event. This is the entry point a scheduler loop can
    /// call to turn reactor readiness into wakeups for the waiters that
    /// registered the handles.
    pub fn wait_events(
        &self,
        timeout: Option<Duration>,
    ) -> Result<Vec<ReactorEvent>, ReactorError> {
        let start = Instant::now();
        let mut polled_zero = false;
        loop {
            let generation = self.inner.backend.generation();
            let wait = {
                let mut state = self.inner.lock_state();
                state.collect_due_timers(Instant::now());
                let ready_tokens: Vec<Token> = state
                    .outcomes
                    .keys()
                    .copied()
                    .filter(|token| !state.is_parked(*token))
                    .collect();
                if !ready_tokens.is_empty() {
                    // Check for a closed outcome before consuming any other
                    // ready outcome. A closed handle reports an error from
                    // this call, and outcomes already removed here would
                    // otherwise be lost to a later `park` or `wait_events`.
                    #[cfg(any(not(any(target_os = "linux", target_os = "android")), test))]
                    if let Some(closed) = ready_tokens
                        .iter()
                        .copied()
                        .find(|token| matches!(state.outcomes.get(token), Some(Outcome::Closed)))
                    {
                        state.outcomes.remove(&closed);
                        return Err(ReactorError::ClosedHandle);
                    }
                    let mut events = Vec::with_capacity(ready_tokens.len());
                    for token in ready_tokens {
                        match state.outcomes.remove(&token) {
                            Some(Outcome::Ready(event)) => events.push(event),
                            Some(Outcome::Cancelled) => {
                                events.push(ReactorEvent::Cancelled { token });
                            }
                            #[cfg(any(not(any(target_os = "linux", target_os = "android")), test))]
                            Some(Outcome::Closed) => {
                                state.outcomes.insert(token, Outcome::Closed);
                                return Err(ReactorError::ClosedHandle);
                            }
                            None => {}
                        }
                    }
                    return Ok(events);
                }
                let elapsed = start.elapsed();
                let limit_hit = match timeout {
                    Some(limit) if limit.is_zero() => polled_zero,
                    Some(limit) => elapsed >= limit,
                    None => false,
                };
                if limit_hit {
                    return Ok(Vec::new());
                }
                let remaining = timeout.map(|limit| limit.saturating_sub(elapsed));
                if timeout.is_some_and(|limit| limit.is_zero()) {
                    polled_zero = true;
                }
                let now = Instant::now();
                let next_timer = state
                    .timers
                    .iter()
                    .next()
                    .map(|(deadline, _)| deadline.saturating_duration_since(now));
                let wait = min_timeout(remaining, next_timer);
                let snapshot = state.stream_snapshot();
                (wait, snapshot)
            };
            let (wait, snapshot) = wait;
            let events = self.inner.backend.wait(generation, wait, &snapshot)?;
            let had_events = !events.is_empty();
            {
                let mut state = self.inner.lock_state();
                state.collect_due_timers(Instant::now());
                self.inner.apply_stream_events(&mut state, events);
            }
            if had_events {
                self.inner.backend.wake();
            }
        }
    }
}

fn min_timeout(left: Option<Duration>, right: Option<Duration>) -> Option<Duration> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

/// A cloneable control handle for a [`Reactor`].
#[derive(Clone)]
pub struct ReactorHandle {
    inner: Arc<Inner>,
}

impl ReactorHandle {
    /// Cancels an active registration, waking any parked waiter.
    pub fn cancel(&self, token: Token) -> Result<(), ReactorError> {
        self.inner.cancel(token)
    }

    /// Completes a manual handle, waking any parked waiter.
    pub fn signal(&self, token: Token) -> Result<(), ReactorError> {
        self.inner.signal(token)
    }

    /// Wakes a blocked wait without changing handle state.
    pub fn wake(&self) {
        self.inner.backend.wake();
    }
}

impl fmt::Debug for Reactor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Reactor").finish_non_exhaustive()
    }
}

impl fmt::Debug for ReactorHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReactorHandle")
            .finish_non_exhaustive()
    }
}

#[cfg(unix)]
mod backend {
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::{
        internal_wake_tag, BackendEvent, Interest, RawDescriptor, ReactorError, Readiness, Token,
        INTERNAL_TAG_BASE,
    };

    #[cfg(any(target_os = "linux", target_os = "android"))]
    type EpollFd = i32;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    type KqueueFd = i32;

    pub(super) struct Backend {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        epoll_fd: EpollFd,
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        ))]
        kqueue_fd: KqueueFd,
        generation: AtomicU64,
        next_waiter: AtomicU64,
        waiters: Mutex<BTreeMap<u64, RawDescriptor>>,
    }

    struct WaitRegistration<'a> {
        backend: &'a Backend,
        tag: u64,
        read_fd: RawDescriptor,
        write_fd: RawDescriptor,
    }

    impl Drop for WaitRegistration<'_> {
        fn drop(&mut self) {
            {
                let mut waiters = self
                    .backend
                    .waiters
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                waiters.remove(&self.tag);
            }
            unsafe {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    let _ = libc::epoll_ctl(
                        self.backend.epoll_fd,
                        libc::EPOLL_CTL_DEL,
                        self.read_fd,
                        std::ptr::null_mut(),
                    );
                }
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "freebsd",
                    target_os = "dragonfly"
                ))]
                {
                    let change =
                        kqueue_change(self.read_fd, libc::EVFILT_READ, libc::EV_DELETE, self.tag);
                    let _ = libc::kevent(
                        self.backend.kqueue_fd,
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    );
                }
                libc::close(self.read_fd);
                libc::close(self.write_fd);
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn set_nonblocking(fd: i32) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if fd_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn create_wake_pipe() -> Result<(i32, i32), ReactorError> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
            return Err(ReactorError::Io {
                operation: "pipe2",
                message: io::Error::last_os_error().to_string(),
            });
        }
        Ok((fds[0], fds[1]))
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn create_wake_pipe() -> Result<(i32, i32), ReactorError> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(ReactorError::Io {
                operation: "pipe",
                message: io::Error::last_os_error().to_string(),
            });
        }
        for fd in fds {
            if let Err(error) = set_nonblocking(fd) {
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(ReactorError::Io {
                    operation: "fcntl",
                    message: error.to_string(),
                });
            }
        }
        Ok((fds[0], fds[1]))
    }

    /// Drains every byte currently readable from a non-blocking wake pipe so a
    /// level-triggered poll/epoll/kqueue wait does not immediately trip over
    /// the same broadcast wake again.
    fn drain_wake_pipe(fd: RawDescriptor) {
        let mut buffer = [0u8; 64];
        loop {
            let read =
                unsafe { libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len()) };
            if read <= 0 {
                break;
            }
        }
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    )))]
    fn timeout_millis(timeout: Option<Duration>) -> i32 {
        match timeout {
            None => -1,
            Some(duration) => {
                if duration.is_zero() {
                    return 0;
                }
                let millis = duration.as_millis();
                if millis >= i32::MAX as u128 {
                    i32::MAX
                } else {
                    let rounded = (duration.as_nanos().saturating_add(999_999)) / 1_000_000;
                    rounded.min(i32::MAX as u128) as i32
                }
            }
        }
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    fn timeout_timespec(timeout: Option<Duration>) -> Option<libc::timespec> {
        timeout.map(|duration| {
            const MAX_SECS: u64 = 365 * 24 * 60 * 60;
            let seconds = duration.as_secs().min(MAX_SECS);
            libc::timespec {
                tv_sec: seconds as libc::time_t,
                tv_nsec: duration.subsec_nanos() as _,
            }
        })
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    pub(super) fn kqueue_change(
        fd: RawDescriptor,
        filter: i16,
        flags: u16,
        tag: u64,
    ) -> libc::kevent {
        libc::kevent {
            ident: fd as _,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: super::tag_to_pointer(tag),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn interest_mask(interest: Interest) -> u32 {
        let mut mask = (libc::EPOLLRDHUP | libc::EPOLLERR | libc::EPOLLHUP) as u32;
        if interest.is_readable() {
            mask |= libc::EPOLLIN as u32;
        }
        if interest.is_writable() {
            mask |= libc::EPOLLOUT as u32;
        }
        mask
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn readiness_from_epoll(flags: u32) -> Readiness {
        let error_mask = (libc::EPOLLERR | libc::EPOLLHUP) as u32;
        let hangup = flags & (error_mask | libc::EPOLLRDHUP as u32) != 0;
        let readable = flags & libc::EPOLLIN as u32 != 0 || hangup;
        let writable = flags & libc::EPOLLOUT as u32 != 0 || flags & error_mask != 0;
        Readiness::new(readable, writable)
    }

    impl Backend {
        pub(super) fn new() -> Result<Self, ReactorError> {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                let epoll_fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
                if epoll_fd < 0 {
                    return Err(ReactorError::Io {
                        operation: "epoll_create1",
                        message: io::Error::last_os_error().to_string(),
                    });
                }
                Ok(Self {
                    epoll_fd,
                    generation: AtomicU64::new(0),
                    next_waiter: AtomicU64::new(1),
                    waiters: Mutex::new(BTreeMap::new()),
                })
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "dragonfly"
            ))]
            {
                let kqueue_fd = unsafe { libc::kqueue() };
                if kqueue_fd < 0 {
                    return Err(ReactorError::Io {
                        operation: "kqueue",
                        message: io::Error::last_os_error().to_string(),
                    });
                }
                if let Err(error) = set_cloexec(kqueue_fd) {
                    unsafe {
                        libc::close(kqueue_fd);
                    }
                    return Err(ReactorError::Io {
                        operation: "fcntl",
                        message: error.to_string(),
                    });
                }
                Ok(Self {
                    kqueue_fd,
                    generation: AtomicU64::new(0),
                    next_waiter: AtomicU64::new(1),
                    waiters: Mutex::new(BTreeMap::new()),
                })
            }
            #[cfg(not(any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "dragonfly"
            )))]
            {
                Ok(Self {
                    generation: AtomicU64::new(0),
                    next_waiter: AtomicU64::new(1),
                    waiters: Mutex::new(BTreeMap::new()),
                })
            }
        }

        pub(super) fn generation(&self) -> u64 {
            self.generation.load(Ordering::Acquire)
        }

        pub(super) fn wake(&self) {
            self.generation.fetch_add(1, Ordering::AcqRel);
            let waiters = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let byte = 1u8;
            for fd in waiters.values() {
                let _ = unsafe { libc::write(*fd, (&byte as *const u8).cast::<libc::c_void>(), 1) };
            }
        }

        fn prepare_waiter(
            &self,
            observed_generation: u64,
        ) -> Result<Option<WaitRegistration<'_>>, ReactorError> {
            if self.generation.load(Ordering::Acquire) != observed_generation {
                return Ok(None);
            }
            let (read_fd, write_fd) = create_wake_pipe()?;
            let id = self.next_waiter.fetch_add(1, Ordering::Relaxed);
            let tag = internal_wake_tag(id);
            let registration = WaitRegistration {
                backend: self,
                tag,
                read_fd,
                write_fd,
            };
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.generation.load(Ordering::Acquire) != observed_generation {
                drop(waiters);
                return Ok(None);
            }
            waiters.insert(tag, write_fd);
            drop(waiters);
            Ok(Some(registration))
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub(super) fn register(
            &self,
            fd: RawDescriptor,
            token: Token,
            interest: Interest,
        ) -> Result<(), ReactorError> {
            let mut event = libc::epoll_event {
                events: interest_mask(interest),
                u64: token.get(),
            };
            let result =
                unsafe { libc::epoll_ctl(self.epoll_fd, libc::EPOLL_CTL_ADD, fd, &mut event) };
            if result < 0 {
                let error = io::Error::last_os_error();
                return Err(match error.raw_os_error() {
                    Some(libc::EBADF) => ReactorError::ClosedHandle,
                    Some(libc::EEXIST) => ReactorError::AlreadyRegistered,
                    _ => ReactorError::Io {
                        operation: "epoll_ctl add",
                        message: error.to_string(),
                    },
                });
            }
            Ok(())
        }

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        ))]
        pub(super) fn register(
            &self,
            fd: RawDescriptor,
            token: Token,
            interest: Interest,
        ) -> Result<(), ReactorError> {
            validate_open_fd(fd)?;
            if interest.is_readable() {
                let change = kqueue_change(fd, libc::EVFILT_READ, libc::EV_ADD, token.get());
                if unsafe {
                    libc::kevent(
                        self.kqueue_fd,
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    )
                } < 0
                {
                    return Err(map_kevent_error("kevent add read"));
                }
            }
            if interest.is_writable() {
                let change = kqueue_change(fd, libc::EVFILT_WRITE, libc::EV_ADD, token.get());
                if unsafe {
                    libc::kevent(
                        self.kqueue_fd,
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    )
                } < 0
                {
                    self.deregister(fd);
                    return Err(map_kevent_error("kevent add write"));
                }
            }
            Ok(())
        }

        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        )))]
        pub(super) fn register(
            &self,
            fd: RawDescriptor,
            _token: Token,
            _interest: Interest,
        ) -> Result<(), ReactorError> {
            validate_open_fd(fd)
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub(super) fn deregister(&self, fd: RawDescriptor) {
            let result = unsafe {
                libc::epoll_ctl(self.epoll_fd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut())
            };
            let _ = result;
        }

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        ))]
        pub(super) fn deregister(&self, fd: RawDescriptor) {
            for filter in [libc::EVFILT_READ, libc::EVFILT_WRITE] {
                let change = kqueue_change(fd, filter, libc::EV_DELETE, 0);
                let _ = unsafe {
                    libc::kevent(
                        self.kqueue_fd,
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    )
                };
            }
        }

        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        )))]
        pub(super) fn deregister(&self, _fd: RawDescriptor) {}

        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub(super) fn wait(
            &self,
            observed_generation: u64,
            timeout: Option<Duration>,
            _streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            let registration = match self.prepare_waiter(observed_generation)? {
                Some(registration) => registration,
                None => return Ok(Vec::new()),
            };
            let mut wake_event = libc::epoll_event {
                events: libc::EPOLLIN as u32,
                u64: registration.tag,
            };
            let added = unsafe {
                libc::epoll_ctl(
                    self.epoll_fd,
                    libc::EPOLL_CTL_ADD,
                    registration.read_fd,
                    &mut wake_event,
                )
            };
            if added < 0 {
                return Err(ReactorError::Io {
                    operation: "epoll_ctl add wake",
                    message: io::Error::last_os_error().to_string(),
                });
            }
            let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
            let ready = unsafe {
                libc::epoll_wait(
                    self.epoll_fd,
                    events.as_mut_ptr(),
                    events.len() as i32,
                    timeout_millis(timeout),
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(Vec::new());
                }
                return Err(ReactorError::Io {
                    operation: "epoll_wait",
                    message: error.to_string(),
                });
            }
            let mut collected = Vec::with_capacity(ready as usize);
            for event in events.iter().take(ready as usize) {
                if event.u64 & INTERNAL_TAG_BASE != 0 {
                    // A broadcast wake (our own or another waiter's pipe) means
                    // shared state may have changed; drain our own pipe and
                    // return promptly so the caller re-checks outcomes before
                    // waiting again. Another waiter's pipe is left for it to
                    // drain so its wake is never stolen.
                    if event.u64 == registration.tag {
                        drain_wake_pipe(registration.read_fd);
                    }
                    continue;
                }
                collected.push(BackendEvent::Ready {
                    token: Token::from_raw(event.u64),
                    readiness: readiness_from_epoll(event.events),
                });
            }
            collected.sort_by_key(|event| event.token().get());
            Ok(collected)
        }

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        ))]
        pub(super) fn wait(
            &self,
            observed_generation: u64,
            timeout: Option<Duration>,
            _streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            let registration = match self.prepare_waiter(observed_generation)? {
                Some(registration) => registration,
                None => return Ok(Vec::new()),
            };
            let change = kqueue_change(
                registration.read_fd,
                libc::EVFILT_READ,
                libc::EV_ADD,
                registration.tag,
            );
            if unsafe {
                libc::kevent(
                    self.kqueue_fd,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            } < 0
            {
                return Err(ReactorError::Io {
                    operation: "kevent add wake",
                    message: io::Error::last_os_error().to_string(),
                });
            }
            let timeout_value = timeout_timespec(timeout);
            let timeout_ptr = match &timeout_value {
                Some(value) => value as *const libc::timespec,
                None => std::ptr::null(),
            };
            let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
            let ready = unsafe {
                libc::kevent(
                    self.kqueue_fd,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as i32,
                    timeout_ptr,
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(Vec::new());
                }
                return Err(ReactorError::Io {
                    operation: "kevent",
                    message: error.to_string(),
                });
            }
            let mut readiness_by_token: BTreeMap<Token, Readiness> = BTreeMap::new();
            let mut closed: Vec<Token> = Vec::new();
            for event in events.iter().take(ready as usize) {
                let raw = event.udata as usize as u64;
                if raw & INTERNAL_TAG_BASE != 0 {
                    if raw == registration.tag {
                        drain_wake_pipe(registration.read_fd);
                    }
                    continue;
                }
                let token = Token::from_raw(raw);
                if event.flags & libc::EV_ERROR != 0 {
                    closed.push(token);
                    continue;
                }
                let entry = readiness_by_token.entry(token).or_default();
                match event.filter {
                    libc::EVFILT_READ => entry.readable = true,
                    libc::EVFILT_WRITE => entry.writable = true,
                    _ => {}
                }
                if event.flags & libc::EV_EOF != 0 {
                    entry.readable = true;
                    entry.writable = true;
                }
            }
            let mut collected = Vec::with_capacity(readiness_by_token.len() + closed.len());
            for (token, readiness) in readiness_by_token {
                if closed.contains(&token) {
                    collected.push(BackendEvent::Closed { token });
                } else {
                    collected.push(BackendEvent::Ready { token, readiness });
                }
            }
            for token in closed {
                if !collected.iter().any(|event| event.token() == token) {
                    collected.push(BackendEvent::Closed { token });
                }
            }
            collected.sort_by_key(|event| event.token().get());
            Ok(collected)
        }

        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "dragonfly"
        )))]
        pub(super) fn wait(
            &self,
            observed_generation: u64,
            timeout: Option<Duration>,
            streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            let registration = match self.prepare_waiter(observed_generation)? {
                Some(registration) => registration,
                None => return Ok(Vec::new()),
            };
            let mut poll_fds = Vec::with_capacity(streams.len() + 1);
            poll_fds.push(libc::pollfd {
                fd: registration.read_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            for (_, fd, interest) in streams {
                let mut events = 0;
                if interest.is_readable() {
                    events |= libc::POLLIN;
                }
                if interest.is_writable() {
                    events |= libc::POLLOUT;
                }
                poll_fds.push(libc::pollfd {
                    fd: *fd,
                    events,
                    revents: 0,
                });
            }
            let ready = unsafe {
                libc::poll(
                    poll_fds.as_mut_ptr(),
                    poll_fds.len() as libc::nfds_t,
                    timeout_millis(timeout),
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(Vec::new());
                }
                return Err(ReactorError::Io {
                    operation: "poll",
                    message: error.to_string(),
                });
            }
            let mut collected = Vec::new();
            if ready > 0 {
                if poll_fds[0].revents & libc::POLLIN != 0 {
                    drain_wake_pipe(registration.read_fd);
                }
                for (index, (token, _, _)) in streams.iter().enumerate() {
                    let revents = poll_fds[index + 1].revents;
                    if revents == 0 {
                        continue;
                    }
                    if revents & libc::POLLNVAL != 0 {
                        collected.push(BackendEvent::Closed { token: *token });
                        continue;
                    }
                    let hangup = revents & (libc::POLLHUP | libc::POLLERR) != 0;
                    let readable = revents & libc::POLLIN != 0 || hangup;
                    let writable = revents & libc::POLLOUT != 0 || hangup;
                    collected.push(BackendEvent::Ready {
                        token: *token,
                        readiness: Readiness::new(readable, writable),
                    });
                }
            }
            collected.sort_by_key(|event| event.token().get());
            Ok(collected)
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn validate_open_fd(fd: RawDescriptor) -> Result<(), ReactorError> {
        let result = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EBADF) {
                return Err(ReactorError::ClosedHandle);
            }
            return Err(ReactorError::Io {
                operation: "fcntl",
                message: error.to_string(),
            });
        }
        Ok(())
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    fn set_cloexec(fd: i32) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    fn map_kevent_error(operation: &'static str) -> ReactorError {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EBADF) => ReactorError::ClosedHandle,
            Some(libc::EEXIST) => ReactorError::AlreadyRegistered,
            _ => ReactorError::Io {
                operation,
                message: error.to_string(),
            },
        }
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            unsafe {
                libc::close(self.epoll_fd);
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "dragonfly"
            ))]
            unsafe {
                libc::close(self.kqueue_fd);
            }
        }
    }
}

#[cfg(windows)]
mod backend {
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::{
        internal_wake_tag, BackendEvent, Interest, RawDescriptor, ReactorError, Readiness, Token,
    };

    type Handle = *mut c_void;
    type Socket = usize;

    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const WAKE_KEY: usize = 1;
    const POLLERR: i16 = 0x0001;
    const POLLHUP: i16 = 0x0002;
    const POLLNVAL: i16 = 0x0004;
    const POLLRDNORM: i16 = 0x0100;
    const POLLRDBAND: i16 = 0x0200;
    const POLLWRNORM: i16 = 0x0010;
    const POLLIN: i16 = POLLRDNORM | POLLRDBAND;
    const POLLOUT: i16 = POLLWRNORM;
    const SOCKET_ERROR: i32 = -1;

    #[repr(C)]
    struct WsaPollFd {
        fd: Socket,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    struct WsaData {
        data: [u16; 257],
    }

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAStartup(version_requested: u16, data: *mut WsaData) -> i32;
        fn WSACleanup() -> i32;
        fn WSAPoll(fd_array: *mut WsaPollFd, fds: u32, timeout: i32) -> i32;
        fn WSAGetLastError() -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateIoCompletionPort(
            file_handle: Handle,
            existing_completion_port: Handle,
            completion_key: usize,
            concurrent_threads: u32,
        ) -> Handle;
        fn GetQueuedCompletionStatus(
            completion_port: Handle,
            bytes_transferred: *mut u32,
            completion_key: *mut usize,
            overlapped: *mut *mut c_void,
            milliseconds: u32,
        ) -> i32;
        fn PostQueuedCompletionStatus(
            completion_port: Handle,
            bytes_transferred: u32,
            completion_key: usize,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    pub(super) struct Backend {
        generation: AtomicU64,
        next_waiter: AtomicU64,
        waiters: Mutex<BTreeMap<u64, usize>>,
    }

    struct WaitRegistration<'a> {
        backend: &'a Backend,
        tag: u64,
        port: Handle,
    }

    impl Drop for WaitRegistration<'_> {
        fn drop(&mut self) {
            {
                let mut waiters = self
                    .backend
                    .waiters
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                waiters.remove(&self.tag);
            }
            unsafe {
                CloseHandle(self.port);
            }
        }
    }

    fn timeout_millis(timeout: Option<Duration>) -> u32 {
        match timeout {
            None => u32::MAX,
            Some(duration) => {
                const MAX_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
                let bounded = duration.min(MAX_WAIT);
                let millis = bounded.as_millis();
                if millis >= u32::MAX as u128 {
                    u32::MAX - 1
                } else {
                    let rounded = (bounded.as_nanos().saturating_add(999_999)) / 1_000_000;
                    rounded.min((u32::MAX - 1) as u128) as u32
                }
            }
        }
    }

    fn new_completion_port() -> Result<Handle, ReactorError> {
        let port =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 0) };
        if port.is_null() {
            return Err(ReactorError::Io {
                operation: "CreateIoCompletionPort",
                message: std::io::Error::last_os_error().to_string(),
            });
        }
        Ok(port)
    }

    impl Backend {
        pub(super) fn new() -> Result<Self, ReactorError> {
            let mut data = WsaData { data: [0u16; 257] };
            let started = unsafe { WSAStartup(0x0202, &mut data) };
            if started != 0 {
                return Err(ReactorError::Io {
                    operation: "WSAStartup",
                    message: format!("Winsock startup failed with error {started}"),
                });
            }
            Ok(Self {
                generation: AtomicU64::new(0),
                next_waiter: AtomicU64::new(1),
                waiters: Mutex::new(BTreeMap::new()),
            })
        }

        pub(super) fn generation(&self) -> u64 {
            self.generation.load(Ordering::Acquire)
        }

        pub(super) fn wake(&self) {
            self.generation.fetch_add(1, Ordering::AcqRel);
            let waiters = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for port in waiters.values() {
                let _ = unsafe {
                    PostQueuedCompletionStatus(*port as Handle, 0, WAKE_KEY, std::ptr::null_mut())
                };
            }
        }

        fn prepare_waiter(
            &self,
            observed_generation: u64,
        ) -> Result<Option<WaitRegistration<'_>>, ReactorError> {
            if self.generation.load(Ordering::Acquire) != observed_generation {
                return Ok(None);
            }
            let port = new_completion_port()?;
            let id = self.next_waiter.fetch_add(1, Ordering::Relaxed);
            let tag = internal_wake_tag(id);
            let registration = WaitRegistration {
                backend: self,
                tag,
                port,
            };
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.generation.load(Ordering::Acquire) != observed_generation {
                drop(waiters);
                return Ok(None);
            }
            waiters.insert(tag, port as usize);
            drop(waiters);
            Ok(Some(registration))
        }

        pub(super) fn register(
            &self,
            fd: RawDescriptor,
            _token: Token,
            interest: Interest,
        ) -> Result<(), ReactorError> {
            if fd < 0 {
                return Err(ReactorError::ClosedHandle);
            }
            let mut events = 0;
            if interest.is_readable() {
                events |= POLLIN;
            }
            if interest.is_writable() {
                events |= POLLOUT;
            }
            let mut descriptor = WsaPollFd {
                fd: fd as usize,
                events,
                revents: 0,
            };
            let ready = unsafe { WSAPoll(&mut descriptor, 1, 0) };
            if ready == SOCKET_ERROR {
                let code = unsafe { WSAGetLastError() };
                return match code {
                    10009 | 10038 => Err(ReactorError::ClosedHandle),
                    10055 => Err(ReactorError::Io {
                        operation: "WSAPoll",
                        message: format!("Winsock buffer error {code}"),
                    }),
                    _ => Err(ReactorError::Io {
                        operation: "WSAPoll",
                        message: format!("Winsock error {code}"),
                    }),
                };
            }
            if ready > 0 && descriptor.revents & POLLNVAL != 0 {
                return Err(ReactorError::ClosedHandle);
            }
            Ok(())
        }

        pub(super) fn deregister(&self, _fd: RawDescriptor) {}

        fn poll_streams(
            streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            if streams.is_empty() {
                return Ok(Vec::new());
            }
            let mut poll_fds = Vec::with_capacity(streams.len());
            for (_, fd, interest) in streams {
                let mut events = 0;
                if interest.is_readable() {
                    events |= POLLIN;
                }
                if interest.is_writable() {
                    events |= POLLOUT;
                }
                poll_fds.push(WsaPollFd {
                    fd: *fd as usize,
                    events,
                    revents: 0,
                });
            }
            let ready = unsafe { WSAPoll(poll_fds.as_mut_ptr(), poll_fds.len() as u32, 0) };
            if ready == SOCKET_ERROR {
                let code = unsafe { WSAGetLastError() };
                return match code {
                    10009 | 10038 => Ok(streams
                        .iter()
                        .map(|(token, _, _)| BackendEvent::Closed { token: *token })
                        .collect()),
                    _ => Err(ReactorError::Io {
                        operation: "WSAPoll",
                        message: format!("Winsock error {code}"),
                    }),
                };
            }
            if ready <= 0 {
                return Ok(Vec::new());
            }
            let mut collected = Vec::new();
            for (index, (token, _, _)) in streams.iter().enumerate() {
                let revents = poll_fds[index].revents;
                if revents == 0 {
                    continue;
                }
                if revents & POLLNVAL != 0 {
                    collected.push(BackendEvent::Closed { token: *token });
                    continue;
                }
                let failed = revents & (POLLERR | POLLHUP) != 0;
                let readable =
                    revents & (POLLIN | POLLRDBAND | POLLRDNORM | POLLHUP | POLLERR) != 0;
                let writable = revents & (POLLOUT | POLLWRNORM | POLLERR) != 0 || failed;
                collected.push(BackendEvent::Ready {
                    token: *token,
                    readiness: Readiness::new(readable, writable),
                });
            }
            collected.sort_by_key(|event| event.token().get());
            Ok(collected)
        }

        pub(super) fn wait(
            &self,
            observed_generation: u64,
            timeout: Option<Duration>,
            streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            let registration = match self.prepare_waiter(observed_generation)? {
                Some(registration) => registration,
                None => return Ok(Vec::new()),
            };
            let start = Instant::now();
            loop {
                if self.generation.load(Ordering::Acquire) != observed_generation {
                    return Ok(Vec::new());
                }
                let remaining = match timeout {
                    Some(limit) => {
                        let elapsed = start.elapsed();
                        if elapsed >= limit {
                            return Ok(Vec::new());
                        }
                        Some(limit.saturating_sub(elapsed))
                    }
                    None => None,
                };
                // Both paths wait in the IOCP so a wake or cancellation is
                // delivered immediately; stream descriptors are then polled
                // without blocking, re-arming after each bounded slice.
                let wait_slice = if streams.is_empty() {
                    remaining
                } else {
                    Some(
                        remaining
                            .map(|duration| duration.min(Duration::from_millis(25)))
                            .unwrap_or(Duration::from_millis(25)),
                    )
                };
                let wait_ms = timeout_millis(wait_slice);
                let mut bytes = 0u32;
                let mut key = 0usize;
                let mut overlapped: *mut c_void = std::ptr::null_mut();
                unsafe {
                    GetQueuedCompletionStatus(
                        registration.port,
                        &mut bytes,
                        &mut key,
                        &mut overlapped,
                        wait_ms,
                    );
                }
                if self.generation.load(Ordering::Acquire) != observed_generation {
                    return Ok(Vec::new());
                }
                if !streams.is_empty() {
                    let collected = Self::poll_streams(streams)?;
                    if !collected.is_empty() {
                        return Ok(collected);
                    }
                }
                if let Some(limit) = timeout {
                    if start.elapsed() >= limit {
                        return Ok(Vec::new());
                    }
                }
            }
        }
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            unsafe {
                WSACleanup();
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod backend {
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    use super::{BackendEvent, Interest, RawDescriptor, ReactorError, Readiness, Token};

    pub(super) struct Backend {
        generation: Mutex<u64>,
        wake: Condvar,
    }

    impl Backend {
        pub(super) fn new() -> Result<Self, ReactorError> {
            Ok(Self {
                generation: Mutex::new(0),
                wake: Condvar::new(),
            })
        }

        pub(super) fn generation(&self) -> u64 {
            let generation = self
                .generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *generation
        }

        pub(super) fn wake(&self) {
            let mut generation = self
                .generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *generation = generation.wrapping_add(1);
            self.wake.notify_all();
        }

        pub(super) fn register(
            &self,
            _fd: RawDescriptor,
            _token: Token,
            _interest: Interest,
        ) -> Result<(), ReactorError> {
            Err(ReactorError::Unsupported)
        }

        pub(super) fn deregister(&self, _fd: RawDescriptor) {}

        pub(super) fn wait(
            &self,
            observed_generation: u64,
            timeout: Option<Duration>,
            _streams: &[(Token, RawDescriptor, Interest)],
        ) -> Result<Vec<BackendEvent>, ReactorError> {
            // Clamp every bounded timeout so a duration that overflows
            // `Instant::checked_add` (such as `Duration::MAX`) still wakes
            // periodically instead of becoming an unbounded condvar wait.
            const MAX_BACKEND_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
            let now = Instant::now();
            let deadline = timeout.map(|duration| {
                let bounded = duration.min(MAX_BACKEND_WAIT);
                now.checked_add(bounded).unwrap_or(now)
            });
            let mut generation = self
                .generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while *generation == observed_generation {
                if let Some(deadline) = deadline {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (next, result) = self
                        .wake
                        .wait_timeout(generation, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    generation = next;
                    if result.timed_out() {
                        break;
                    }
                } else {
                    generation = self
                        .wake
                        .wait(generation)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
            let _ = Readiness::default();
            Ok(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_zero_delay_timer_is_due_immediately() {
        let reactor = Reactor::new().expect("reactor starts");
        let token = reactor.timer(Duration::ZERO).expect("zero timer registers");
        let event = reactor
            .park(token, Some(Duration::from_secs(1)))
            .expect("zero timer fires without waiting");
        assert_eq!(event, ReactorEvent::TimerFired { token });
    }

    #[test]
    fn edge_interest_and_readiness_flags_compose() {
        assert!(Interest::Readable.is_readable());
        assert!(!Interest::Readable.is_writable());
        assert!(Interest::Writable.is_writable());
        assert!(!Interest::Writable.is_readable());
        assert!(Interest::ReadWrite.is_readable());
        assert!(Interest::ReadWrite.is_writable());
        assert!(Readiness::default().is_empty());
        assert!(!Readiness::new(true, false).is_empty());
        assert_eq!(
            ReactorEvent::Ready {
                token: Token::from_raw(7),
                readiness: Readiness::new(true, false),
            }
            .token(),
            Token::from_raw(7)
        );
    }

    #[test]
    fn edge_wait_events_leaves_ready_outcome_for_parked_waiter() {
        let reactor = Reactor::new().expect("reactor starts");
        let token = reactor.timer(Duration::ZERO).expect("timer registers");
        let registration = {
            let mut state = reactor.inner.lock_state();
            *state.parked.entry(token).or_insert(0) += 1;
            ParkRegistration {
                inner: Arc::clone(&reactor.inner),
                token,
            }
        };
        let events = reactor
            .wait_events(Some(Duration::ZERO))
            .expect("wait_events returns");
        assert!(
            events.is_empty(),
            "wait_events must not steal an outcome owned by a parked waiter"
        );
        drop(registration);
        let event = reactor
            .park(token, Some(Duration::from_secs(1)))
            .expect("the parked waiter consumes its ready outcome");
        assert_eq!(event, ReactorEvent::TimerFired { token });
    }

    #[test]
    fn edge_wait_events_closed_outcome_preserves_other_ready_outcomes() {
        let reactor = Reactor::new().expect("reactor starts");
        let ready = Token::from_raw(1);
        let closed = Token::from_raw(2);
        let cancelled = Token::from_raw(3);
        {
            let mut state = reactor.inner.lock_state();
            state.record_outcome(
                ready,
                Outcome::Ready(ReactorEvent::TimerFired { token: ready }),
            );
            state.record_outcome(closed, Outcome::Closed);
            state.record_outcome(cancelled, Outcome::Cancelled);
        }
        assert_eq!(
            reactor.wait_events(Some(Duration::ZERO)),
            Err(ReactorError::ClosedHandle),
            "a closed outcome is still reported as ClosedHandle"
        );
        let events = reactor
            .wait_events(Some(Duration::ZERO))
            .expect("the remaining ready outcomes survive the closed-handle error");
        assert_eq!(
            events,
            vec![
                ReactorEvent::TimerFired { token: ready },
                ReactorEvent::Cancelled { token: cancelled },
            ],
            "outcomes recorded before and after the closed handle must not be lost"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn edge_internal_wake_tag_fits_pointer_width_and_round_trips() {
        assert_eq!(
            INTERNAL_TAG_BASE,
            1u64 << (usize::BITS - 1),
            "the reserved wake-tag bit must be the top bit of a pointer-sized field"
        );
        assert_eq!(
            INTERNAL_TAG_BASE.count_ones(),
            1,
            "exactly one tag bit is reserved for internal wake descriptors"
        );
        for id in [0u64, 1, 7, u64::MAX] {
            let tag = internal_wake_tag(id);
            assert_ne!(
                tag & INTERNAL_TAG_BASE,
                0,
                "an internal wake tag must keep the reserved bit set"
            );
            assert_eq!(
                tag as usize as u64, tag,
                "an internal wake tag must survive storage in a pointer-width backend field"
            );
            assert_eq!(
                (tag as usize as u64) & INTERNAL_TAG_BASE,
                INTERNAL_TAG_BASE,
                "a wake tag read back from a pointer field must still decode as internal"
            );
            assert!(
                tag as usize as u64 & INTERNAL_TAG_BASE != 0,
                "wake read-back classification must not depend on 64-bit pointers"
            );
        }
        for raw_token in [1u64, 2, 1024] {
            assert_eq!(
                raw_token & INTERNAL_TAG_BASE,
                0,
                "ordinary stream tokens must stay below the internal wake-tag bit"
            );
        }
    }

    #[test]
    fn edge_parked_outcome_survives_outcome_bound_eviction() {
        let reactor = Reactor::new().expect("reactor starts");
        let parked = Token::from_raw(1);
        let first_unparked = Token::from_raw(2);
        let last_unparked = Token::from_raw(MAX_COMPLETED_OUTCOMES as u64 + 64);
        let mut state = reactor.inner.lock_state();
        state.parked.insert(parked, 1);
        state.record_outcome(
            parked,
            Outcome::Ready(ReactorEvent::TimerFired { token: parked }),
        );
        for raw in 2..=last_unparked.get() {
            state.record_outcome(Token::from_raw(raw), Outcome::Cancelled);
        }
        assert!(
            state.outcomes.contains_key(&parked),
            "a parked waiter's outcome must never be evicted to satisfy the bound"
        );
        assert!(
            !state.outcomes.contains_key(&first_unparked),
            "the oldest unowned outcome is evicted past the outcome bound"
        );
        assert!(
            state.outcomes.contains_key(&last_unparked),
            "the newest unowned outcome is still remembered"
        );
        assert_eq!(
            state.outcomes.len(),
            MAX_COMPLETED_OUTCOMES,
            "the outcome map stays bounded while pinning parked outcomes"
        );
    }
}
