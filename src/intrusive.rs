//! Intrusive reference headers for runtime value containers.
//!
//! A Redblue list or record payload is a heap allocation. This module puts the
//! reference count and the container's type identity in an [`RcHeader`] stored
//! immediately before that payload, so a uniqueness query reads one atomic in
//! the same cache line as the data instead of following a second pointer to an
//! out-of-line control block.
//!
//! [`Shared`] is the owning handle and [`SharedWeak`] the non-owning one. Their
//! semantics mirror `std::sync::Arc` and `std::sync::Weak`, including
//! copy-on-write through [`Shared::make_mut`] and the guarantee that a weak
//! handle can observe liveness without keeping the payload alive. The header
//! additionally records a 16-bit `type_id`, a `flags` byte reserved for engine
//! passes and a `mark` byte for the cycle collector, which is the state Perceus
//! reuse analysis needs before it can rewrite an update in place.

use std::alloc::{self, Layout};
use std::borrow::Borrow;
use std::cell::Cell;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU8, AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

/// The type identity recorded for a record's field storage.
pub const TYPE_RECORD: u16 = 1;
/// The type identity recorded for a heap-backed list's item storage.
pub const TYPE_LIST: u16 = 2;
/// A type identity for a host allocation that does not name a language type.
pub const TYPE_HOST: u16 = 0;
/// The identity recorded for a language heap value (`CycleCell`).
pub const TYPE_CYCLE: u16 = 3;

/// State bits packed into the high bits of the owner word. The remaining low
/// 27 bits hold the token of the thread that biased the allocation to its own
/// non-atomic local counter.
const OWNER_SHARED_BIT: u32 = 1 << 31;
const OWNER_WRITER_BIT: u32 = 1 << 30;
const OWNER_DETACHED_BIT: u32 = 1 << 29;
const OWNER_CLAIMED_BIT: u32 = 1 << 28;
const OWNER_GATE_BIT: u32 = 1 << 27;
const OWNER_PENDING_DESTROY_BIT: u32 = 1 << 26;
const OWNER_STATE_MASK: u32 = OWNER_SHARED_BIT
    | OWNER_WRITER_BIT
    | OWNER_DETACHED_BIT
    | OWNER_CLAIMED_BIT
    | OWNER_GATE_BIT
    | OWNER_PENDING_DESTROY_BIT;
const OWNER_TOKEN_MASK: u32 = !OWNER_STATE_MASK;

/// Upper bound for either half of the biased strong count. Signed shared deltas
/// can cancel local counts of handles whose ownership moved across threads, so
/// the magnitude is kept inside a range that cannot overflow `i64` totals.
const MAX_STRONG: i64 = (1 << 29) - 1;

/// How many tight spin iterations run before a waiting operation yields the
/// CPU. Waiting for promotion or an in-place writer is normally nanoseconds,
/// but a preempted holder must not turn a waiter into an unbounded busy loop.
const SPIN_YIELD_THRESHOLD: u32 = 64;

/// How long a weak upgrade retries a transient exclusive-write bit before
/// reporting `None`. An in-place mutation normally releases the bit within
/// nanoseconds, so a preempted writer still gets a short window to finish
/// without turning a held guard into an unbounded wait.
const WEAK_UPGRADE_RETRY_WINDOW: Duration = Duration::from_millis(50);

/// Outcome of one weak-upgrade attempt.
enum UpgradeAttempt {
    /// The strong count was incremented and the caller owns a new handle.
    Acquired,
    /// An exclusive writer currently holds the header; retrying may succeed.
    Busy,
    /// The target is detached, claimed/destroying, or already has no owner.
    Unavailable,
}

thread_local! {
    /// Zero means this thread has not yet claimed its token; claiming happens on
    /// first use so the TLS initializer stays `const` and the hot path avoids
    /// the lazy-initialization branch.
    static THREAD_TOKEN: Cell<u32> = const { Cell::new(0) };
    /// Number of reference-count fast-path operations performed on this thread
    /// while the allocation was still in local mode.
    static LOCAL_FAST_OPS: Cell<usize> = const { Cell::new(0) };
}

static NEXT_THREAD_TOKEN: AtomicU32 = AtomicU32::new(1);
/// Number of shared-mode reference-count read-modify-write operations observed
/// process-wide. Local-mode count updates do not touch this counter and do not
/// issue a read-modify-write instruction; they are plain relaxed loads/stores on
/// the owner-biased counter.
static SHARED_RMW_OPS: AtomicUsize = AtomicUsize::new(0);
/// Number of local-to-shared promotions performed.
static PROMOTION_OPS: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn current_thread_token() -> u32 {
    THREAD_TOKEN.with(|slot| {
        let token = slot.get();
        if token != 0 {
            return token;
        }
        let assigned = NEXT_THREAD_TOKEN.fetch_add(1, AtomicOrdering::Relaxed);
        if assigned == 0 || assigned > OWNER_TOKEN_MASK {
            // Thread tokens share the owner word with the state bits; no
            // process can create that many live threads in practice, and
            // aborting is safer than aliasing a reserved bit if it ever did.
            std::process::abort();
        }
        slot.set(assigned);
        assigned
    })
}

/// One tight spin or yield step while waiting for another thread's header
/// operation to finish.
#[inline]
fn spin_wait(spins: &mut u32) {
    if *spins < SPIN_YIELD_THRESHOLD {
        *spins += 1;
        std::hint::spin_loop();
    } else {
        std::thread::yield_now();
    }
}

/// Local-mode reference-count operations observed on this thread.
pub fn local_rc_fast_path_operations() -> usize {
    LOCAL_FAST_OPS.with(Cell::get)
}

/// Resets this thread's local fast-path operation counter.
pub fn reset_local_rc_fast_path_operations() {
    LOCAL_FAST_OPS.with(|ops| ops.set(0));
}

/// Shared-mode reference-count atomic read-modify-write operations observed
/// process-wide.
pub fn shared_rc_atomic_operations() -> usize {
    SHARED_RMW_OPS.load(AtomicOrdering::Relaxed)
}

/// Local-to-shared promotions observed process-wide.
pub fn rc_promotion_operations() -> usize {
    PROMOTION_OPS.load(AtomicOrdering::Relaxed)
}

#[inline]
fn record_local_op() {
    LOCAL_FAST_OPS.with(|ops| ops.set(ops.get() + 1));
}

#[inline]
fn record_shared_op() {
    SHARED_RMW_OPS.fetch_add(1, AtomicOrdering::Relaxed);
}

/// What a strong-handle release requires the owning handle's `Drop` to do.
enum StrongRelease {
    /// Another strong handle remains.
    None,
    /// Drop the payload, then release the implicit weak handle (and the
    /// temporary weak pin taken by the shared release protocol when asked).
    DropPayload { temp_pin: bool },
    /// A temporary weak pin was the last weak count; free the header now.
    FreeHeader,
}

/// The intrusive header stored immediately before every shared payload.
///
/// The strong count is biased to the creating thread: `local_count` is only
/// written by that thread with plain relaxed load/store instructions (no
/// read-modify-write), while `shared_delta` is a signed atomic counter used by
/// every other thread (and by the owner once the header is promoted). Both
/// halves are signed: a handle counted by another thread can later be dropped
/// by the owner (and vice versa), so one half may pass through zero while the
/// other compensates. The signed sum of the two counters is always the real
/// number of strong owners, even when a handle moves across threads, which is
/// what makes the biased fast path sound without a per-operation handshake.
///
/// The layout is C-compatible and 16-byte aligned so the payload that follows
/// it keeps ordinary alignment. The `type_id`, `flags` and `mark` bytes are the
/// engine's own metadata; they are never read by ordinary value operations.
#[repr(C, align(16))]
pub struct RcHeader {
    local_count: AtomicI32,
    shared_delta: AtomicI32,
    weak_count: AtomicU32,
    owner: AtomicU32,
    /// Token of the thread currently holding the exclusive write lock, valid
    /// while the owner word carries `OWNER_WRITER_BIT`. It lets the locking
    /// thread clone/drop handles without deadlocking while a weak upgrade from
    /// any thread still observes the write bit and returns `None`.
    writer_token: AtomicU32,
    type_id: u16,
    flags: AtomicU8,
    mark: AtomicU8,
    /// One-bit epoch marker: set once when the cycle collector registers this
    /// allocation so repeated in-place writes do not push duplicate weak
    /// handles into the thread cycle registry. Cleared automatically when the
    /// header is freed and a fresh allocation reuses the bytes.
    cycle_registered: AtomicU8,
}

/// RAII marker for a local-owner section. Local owner-biased count updates use
/// plain relaxed loads/stores and no in-flight handshake word, so dropping the
/// marker has no state to clear; it still models unwind safety for callers that
/// explicitly pin a local section.
#[cfg(test)]
struct LocalSection {
    _private: (),
}

/// Guard that clears the exclusive write bit on every exit path, including a
/// panic while an in-place payload mutation runs. Without it a panicking
/// mutation would leave the write bit set forever and make every weak upgrade
/// or shared count operation spin indefinitely.
pub struct ExclusiveWriteGuard<'a> {
    header: &'a RcHeader,
    finish_pending: fn(&RcHeader),
}

impl Drop for ExclusiveWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.header.unlock_exclusive();
        (self.finish_pending)(self.header);
    }
}

impl RcHeader {
    /// A header for one owner and the implicit weak handle that owner holds.
    pub const fn new(type_id: u16) -> Self {
        Self {
            local_count: AtomicI32::new(1),
            shared_delta: AtomicI32::new(0),
            weak_count: AtomicU32::new(1),
            owner: AtomicU32::new(0),
            writer_token: AtomicU32::new(0),
            type_id,
            flags: AtomicU8::new(0),
            mark: AtomicU8::new(0),
            cycle_registered: AtomicU8::new(0),
        }
    }

    /// Binds a freshly created header to the current thread's biased fast path.
    #[inline]
    fn bind_current_thread(&self) {
        self.owner
            .store(current_thread_token(), AtomicOrdering::Relaxed);
    }

    /// Whether the creating thread may use the non-atomic biased counter for a
    /// header in the given owner state.
    #[inline]
    fn owner_is_biased(owner_word: u32, token: u32) -> bool {
        owner_word & OWNER_STATE_MASK == 0 && owner_word == token
    }

    /// Marks an allocation as promoted to shared counting. Promotion only sets
    /// the shared state bit; it never needs to move counts between the biased
    /// and shared halves because their signed sum is the authoritative count.
    #[inline]
    pub fn promote(&self) {
        let previous = self
            .owner
            .fetch_or(OWNER_SHARED_BIT, AtomicOrdering::SeqCst);
        if previous & OWNER_SHARED_BIT == 0 {
            PROMOTION_OPS.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// Enters the local fast path when this thread still biases the header and
    /// no exclusive/detach state is active. Used by tests and diagnostic paths;
    /// ordinary fast operations inline the same check directly.
    #[cfg(test)]
    #[inline]
    fn enter_local(&self) -> Option<LocalSection> {
        let token = current_thread_token();
        let w = self.owner.load(AtomicOrdering::Relaxed);
        if Self::owner_is_biased(w, token) {
            Some(LocalSection { _private: () })
        } else {
            None
        }
    }

    /// Total number of strong owners, the sum of the owner-biased counter and
    /// the signed shared delta. The sum is clamped at zero only for a transient
    /// torn observation across counters; a quiescent header is never negative.
    #[inline]
    fn total_strong(&self) -> i64 {
        let local = i64::from(self.local_count.load(AtomicOrdering::Acquire));
        let shared = i64::from(self.shared_delta.load(AtomicOrdering::Acquire));
        local + shared
    }

    /// Reads both counter halves with atomic read-modify-write barriers so a
    /// slow-path decision observes every concurrent update in modification
    /// order. Only the shared/promoted/slow paths call this; the owner-biased
    /// clone/drop fast path never does.
    #[inline]
    fn total_strong_ordered(&self) -> i64 {
        let local = i64::from(self.local_count.fetch_add(0, AtomicOrdering::SeqCst));
        let shared = i64::from(self.shared_delta.fetch_add(0, AtomicOrdering::SeqCst));
        local + shared
    }

    #[inline]
    fn check_strong_bound(total: i64) {
        if !(0..=MAX_STRONG).contains(&total) {
            std::process::abort();
        }
    }

    /// Overflow guard for a single signed counter half. One half may be
    /// negative while the other compensates, so only the upper bound is an
    /// overflow error.
    #[inline]
    fn check_strong_half_overflow(next: i64) {
        if next > MAX_STRONG {
            std::process::abort();
        }
    }

    /// Acquires the short-lived header gate that serialises weak upgrades,
    /// destruction claims and unique takes. A writer bit or an already claimed
    /// header makes the gate unavailable; a detached shell is still allowed to
    /// enter so dropping an unclosed transform can reclaim it.
    #[inline]
    fn enter_gate(&self) -> bool {
        let mut spins = 0u32;
        loop {
            let w = self.owner.load(AtomicOrdering::Acquire);
            if w & (OWNER_WRITER_BIT | OWNER_CLAIMED_BIT) != 0 {
                return false;
            }
            if w & OWNER_GATE_BIT != 0 {
                spin_wait(&mut spins);
                continue;
            }
            if self
                .owner
                .compare_exchange_weak(
                    w,
                    w | OWNER_GATE_BIT,
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Acquire,
                )
                .is_ok()
            {
                return true;
            }
            spin_wait(&mut spins);
        }
    }

    #[inline]
    fn leave_gate(&self) {
        loop {
            let w = self.owner.load(AtomicOrdering::Acquire);
            if w & OWNER_GATE_BIT == 0 {
                return;
            }
            if self
                .owner
                .compare_exchange_weak(
                    w,
                    w & !OWNER_GATE_BIT,
                    AtomicOrdering::Release,
                    AtomicOrdering::Acquire,
                )
                .is_ok()
            {
                return;
            }
        }
    }

    /// Sets the claimed bit while the gate is held. Exactly one caller can win.
    #[inline]
    fn claim_under_gate(&self) -> bool {
        loop {
            let w = self.owner.load(AtomicOrdering::Acquire);
            if w & OWNER_CLAIMED_BIT != 0 {
                return false;
            }
            if self
                .owner
                .compare_exchange_weak(
                    w,
                    w | OWNER_CLAIMED_BIT,
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Acquire,
                )
                .is_ok()
            {
                return true;
            }
        }
    }

    #[inline]
    fn add_ref(&self) {
        let token = current_thread_token();
        let w = self.owner.load(AtomicOrdering::Relaxed);
        if Self::owner_is_biased(w, token) {
            // Biased fast path: only this thread writes `local_count`, so a
            // plain relaxed load/store pair is a data-race-free non-RMW update.
            let value = i64::from(self.local_count.load(AtomicOrdering::Relaxed));
            let next = value + 1;
            Self::check_strong_half_overflow(next);
            self.local_count.store(next as i32, AtomicOrdering::Relaxed);
            record_local_op();
            return;
        }
        if w & OWNER_WRITER_BIT != 0 && self.writer_token.load(AtomicOrdering::Relaxed) == token {
            // The same thread holds the exclusive write guard. Cloning its
            // handle must not spin on the write bit forever; update the same
            // counter the lock's owner state uses and return.
            if w & OWNER_TOKEN_MASK == token && w & OWNER_SHARED_BIT == 0 {
                let value = i64::from(self.local_count.load(AtomicOrdering::Relaxed));
                let next = value + 1;
                Self::check_strong_half_overflow(next);
                self.local_count.store(next as i32, AtomicOrdering::Relaxed);
                record_local_op();
            } else if w & OWNER_TOKEN_MASK == token {
                self.local_count.fetch_add(1, AtomicOrdering::AcqRel);
                record_shared_op();
            } else {
                self.shared_delta.fetch_add(1, AtomicOrdering::AcqRel);
                record_shared_op();
            }
            return;
        }
        // Shared/promoted or non-owner path. Promotion marks the header shared
        // once; the short gate serialises this increment against an exclusive
        // lock or a destruction claim so a concurrent writer cannot acquire a
        // "unique" lock while this add_ref is in flight.
        self.promote();
        let mut spins = 0u32;
        loop {
            if self.enter_gate() {
                let state = self.owner.load(AtomicOrdering::Acquire);
                if state & OWNER_CLAIMED_BIT != 0 {
                    self.leave_gate();
                    std::process::abort();
                }
                if state & OWNER_DETACHED_BIT != 0 {
                    self.leave_gate();
                    spin_wait(&mut spins);
                    continue;
                }
                if state & OWNER_TOKEN_MASK == token {
                    self.local_count.fetch_add(1, AtomicOrdering::AcqRel);
                } else {
                    self.shared_delta.fetch_add(1, AtomicOrdering::AcqRel);
                }
                record_shared_op();
                let total = self.total_strong();
                Self::check_strong_bound(total.max(0));
                self.leave_gate();
                return;
            }
            let current = self.owner.load(AtomicOrdering::Acquire);
            if current & OWNER_CLAIMED_BIT != 0 {
                std::process::abort();
            }
            spin_wait(&mut spins);
        }
    }

    #[inline]
    fn pin_weak(&self) {
        let previous = self.weak_count.fetch_add(1, AtomicOrdering::Relaxed);
        if previous >= u32::MAX / 2 {
            std::process::abort();
        }
    }

    /// Releases one strong reference; returns the work the caller's `Drop` must
    /// perform. While another local handle remains (`next > 0`) the owner-biased
    /// fast path consists of a plain relaxed load/store on the single-writer
    /// `local_count` word: no fence, no atomic read-modify-write, and no state
    /// reads, because dropping one of several local handles can never destroy
    /// the payload. Only the last local handle takes the gate, whose
    /// Acquire/Release CAS publishes the decrement and serialises the
    /// destruction decision against promotion, shared releases and weak
    /// upgrades. The shared/gate path handles promotion, moved handles, and
    /// destruction claims.
    #[inline]
    fn release_ref(&self) -> StrongRelease {
        let token = current_thread_token();
        let w = self.owner.load(AtomicOrdering::Relaxed);
        if Self::owner_is_biased(w, token) {
            let raw = i64::from(self.local_count.load(AtomicOrdering::Relaxed));
            let next = raw - 1;
            self.local_count.store(next as i32, AtomicOrdering::Release);
            record_local_op();
            if next > 0 {
                // Another local strong handle remains, so this drop can never
                // destroy the payload. Concurrent promotion/shared updates
                // touch disjoint count words (`shared_delta`) and the gate, and
                // this thread is the only writer of `local_count`.
                return StrongRelease::None;
            }
            // Last local handle: pin the header and let the gate serialise this
            // destruction decision with concurrent promotion, shared releases
            // and weak upgrades. The gate CAS's Release ordering publishes the
            // local decrement above to every other gate user.
            self.pin_weak();
            return self.finish_release_pinned();
        }
        if w & OWNER_WRITER_BIT != 0 && self.writer_token.load(AtomicOrdering::Relaxed) == token {
            // Dropping a clone while the same thread holds the exclusive guard
            // must not spin or tear down the payload the guard is mutating.
            if w & OWNER_TOKEN_MASK == token && w & OWNER_SHARED_BIT == 0 {
                let raw = i64::from(self.local_count.load(AtomicOrdering::Relaxed));
                let next = raw - 1;
                self.local_count.store(next as i32, AtomicOrdering::Release);
                record_local_op();
            } else if w & OWNER_TOKEN_MASK == token {
                self.local_count.fetch_sub(1, AtomicOrdering::AcqRel);
                record_shared_op();
            } else {
                self.shared_delta.fetch_sub(1, AtomicOrdering::AcqRel);
                record_shared_op();
            }
            // The exclusive write bit blocks weak upgrades and other threads'
            // count updates, but the guard does not itself own a strong handle.
            // If this release consumed the last owner, defer the payload drop
            // until the guard clears WRITER_BIT so the guard holder never sees
            // its payload destroyed underneath a live mutable borrow.
            if self.total_strong_ordered() <= 0 {
                self.owner.fetch_or(
                    OWNER_PENDING_DESTROY_BIT | OWNER_CLAIMED_BIT,
                    AtomicOrdering::AcqRel,
                );
            }
            return StrongRelease::None;
        }
        // Shared/promoted or non-owner path: pin the header with a temporary
        // weak handle before decrementing, so concurrent last-owner contenders
        // cannot free the header while this release is deciding.
        self.pin_weak();
        self.promote();
        let mut spins = 0u32;
        loop {
            if self.enter_gate() {
                let state = self.owner.load(AtomicOrdering::Acquire);
                if state & OWNER_CLAIMED_BIT != 0 {
                    self.leave_gate();
                    return if self.release_weak_atomic() {
                        StrongRelease::FreeHeader
                    } else {
                        StrongRelease::None
                    };
                }
                if state & OWNER_TOKEN_MASK == token {
                    self.local_count.fetch_sub(1, AtomicOrdering::AcqRel);
                } else {
                    self.shared_delta.fetch_sub(1, AtomicOrdering::AcqRel);
                }
                record_shared_op();
                let total = self.total_strong_ordered();
                if total > 0 {
                    self.leave_gate();
                    return if self.release_weak_atomic() {
                        StrongRelease::FreeHeader
                    } else {
                        StrongRelease::None
                    };
                }
                let won = self.claim_under_gate();
                self.leave_gate();
                if !won {
                    return if self.release_weak_atomic() {
                        StrongRelease::FreeHeader
                    } else {
                        StrongRelease::None
                    };
                }
                return StrongRelease::DropPayload { temp_pin: true };
            }
            let current = self.owner.load(AtomicOrdering::Acquire);
            if current & OWNER_CLAIMED_BIT != 0 {
                return if self.release_weak_atomic() {
                    StrongRelease::FreeHeader
                } else {
                    StrongRelease::None
                };
            }
            spin_wait(&mut spins);
        }
    }

    /// Completes a strong release that has already decremented its counter and
    /// holds a temporary weak pin. The gate and ordered counter reads elect one
    /// destroyer and serialize it with weak upgrades so no upgrade can observe
    /// a payload being dismantled.
    fn finish_release_pinned(&self) -> StrongRelease {
        let mut spins = 0u32;
        loop {
            if self.enter_gate() {
                let total = self.total_strong_ordered();
                if total > 0 {
                    self.leave_gate();
                    return if self.release_weak_atomic() {
                        StrongRelease::FreeHeader
                    } else {
                        StrongRelease::None
                    };
                }
                let won = self.claim_under_gate();
                self.leave_gate();
                if !won {
                    return if self.release_weak_atomic() {
                        StrongRelease::FreeHeader
                    } else {
                        StrongRelease::None
                    };
                }
                return StrongRelease::DropPayload { temp_pin: true };
            }
            let current = self.owner.load(AtomicOrdering::Acquire);
            if current & OWNER_CLAIMED_BIT != 0 {
                return if self.release_weak_atomic() {
                    StrongRelease::FreeHeader
                } else {
                    StrongRelease::None
                };
            }
            if current & OWNER_WRITER_BIT != 0
                && self.writer_token.load(AtomicOrdering::Relaxed) == current_thread_token()
            {
                // A same-thread guard still owns the payload; the guard's own
                // handle means this pinned release cannot be the last strong
                // owner, so there is nothing to dismantle yet.
                return if self.release_weak_atomic() {
                    StrongRelease::FreeHeader
                } else {
                    StrongRelease::None
                };
            }
            spin_wait(&mut spins);
        }
    }

    /// Claims the payload for `into_inner` when exactly one strong owner exists.
    #[inline]
    fn take_unique(&self) -> bool {
        if !self.enter_gate() {
            return false;
        }
        let state = self.owner.load(AtomicOrdering::Acquire);
        if state & OWNER_DETACHED_BIT != 0 {
            self.leave_gate();
            return false;
        }
        if self.total_strong_ordered() != 1 {
            self.leave_gate();
            return false;
        }
        self.local_count.store(0, AtomicOrdering::Release);
        self.shared_delta.store(0, AtomicOrdering::Release);
        let won = self.claim_under_gate();
        self.leave_gate();
        won
    }

    #[inline]
    fn add_weak(&self) {
        // Weak handles can outlive the creating thread or be cloned from a
        // second thread, so the weak count is always updated atomically. This
        // is off the strong clone/drop fast path and cannot race a promotion.
        self.pin_weak();
    }

    /// Releases one weak reference; returns true when the header should free.
    #[inline]
    fn release_weak(&self) -> bool {
        self.release_weak_atomic()
    }

    /// Atomic weak release used once a header is shared or pinned. Saturates at
    /// zero instead of underflowing, matching the local path's contract.
    fn release_weak_atomic(&self) -> bool {
        loop {
            let current = self.weak_count.load(AtomicOrdering::Acquire);
            if current == 0 {
                return true;
            }
            if self
                .weak_count
                .compare_exchange_weak(
                    current,
                    current - 1,
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Acquire,
                )
                .is_ok()
            {
                return current == 1;
            }
        }
    }

    /// Takes the exclusive in-place write bit when this header has exactly one
    /// strong owner and is not already detached or claimed.
    #[inline]
    fn try_lock_exclusive(&self) -> bool {
        self.try_lock_exclusive_inner(false)
    }

    fn try_lock_exclusive_inner(&self, allow_detached: bool) -> bool {
        let mut spins = 0u32;
        loop {
            let w = self.owner.load(AtomicOrdering::Acquire);
            if w & (OWNER_WRITER_BIT | OWNER_CLAIMED_BIT) != 0 {
                return false;
            }
            if !allow_detached && w & OWNER_DETACHED_BIT != 0 {
                return false;
            }
            if w & OWNER_GATE_BIT != 0 {
                spin_wait(&mut spins);
                continue;
            }
            let next = w | OWNER_WRITER_BIT;
            if self
                .owner
                .compare_exchange_weak(w, next, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
                .is_err()
            {
                continue;
            }
            self.writer_token
                .store(current_thread_token(), AtomicOrdering::Relaxed);
            // The write bit now excludes weak upgrades and new count updates;
            // establish uniqueness before handing out the mutable borrow.
            if self.total_strong_ordered() == 1 {
                return true;
            }
            self.unlock_exclusive();
            return false;
        }
    }

    /// Takes the exclusive write bit and returns a guard that releases it on
    /// drop, including during unwinding.
    #[inline]
    fn lock_exclusive_guard<T>(&self) -> Option<ExclusiveWriteGuard<'_>> {
        if self.try_lock_exclusive() {
            Some(ExclusiveWriteGuard {
                header: self,
                finish_pending: Self::finish_pending_destroy::<T>,
            })
        } else {
            None
        }
    }

    /// Locks a header that may carry the detached-bit placeholder for a list
    /// transform's put-back phase.
    #[inline]
    pub(crate) fn lock_detached_guard<T>(&self) -> Option<ExclusiveWriteGuard<'_>> {
        if self.try_lock_exclusive_inner(true) {
            Some(ExclusiveWriteGuard {
                header: self,
                finish_pending: Self::finish_pending_destroy::<T>,
            })
        } else {
            None
        }
    }

    /// Completes a payload destruction deferred by a strong release that
    /// happened while this header's exclusive write guard was held.
    fn finish_pending_destroy<T>(&self) {
        if self.owner.load(AtomicOrdering::Acquire) & OWNER_PENDING_DESTROY_BIT == 0 {
            return;
        }
        let previous = self
            .owner
            .fetch_and(!OWNER_PENDING_DESTROY_BIT, AtomicOrdering::AcqRel);
        if previous & OWNER_PENDING_DESTROY_BIT == 0 {
            return;
        }
        let header = self as *const RcHeader as *mut RcHeader;
        // SAFETY: the last strong release recorded the pending destroy while
        // holding WRITER_BIT, so no strong handle remains, no weak upgrade can
        // succeed (CLAIMED_BIT is set), and the payload is still initialized at
        // its allocation offset. The implicit weak handle is still held until
        // it is released below, so the header is alive here.
        unsafe {
            std::ptr::drop_in_place(value_of::<T>(header));
            let free = self.release_weak_atomic();
            if free {
                let (layout, _) = allocation_layout::<T>();
                alloc::dealloc(header as *mut u8, layout);
            }
        }
    }

    /// Marks this header as detached for an in-place list transform. Called
    /// while the exclusive write bit is held.
    #[inline]
    pub(crate) fn set_detached(&self, detached: bool) {
        if detached {
            self.owner
                .fetch_or(OWNER_DETACHED_BIT, AtomicOrdering::AcqRel);
        } else {
            self.owner
                .fetch_and(!OWNER_DETACHED_BIT, AtomicOrdering::AcqRel);
        }
    }

    /// Releases the exclusive write bit taken by [`RcHeader::try_lock_exclusive`].
    ///
    /// The writer token is cleared before the write bit is released so a stale
    /// token from a previous holder can never be mistaken for the current
    /// writer by a same-thread fast path.
    #[inline]
    fn unlock_exclusive(&self) {
        self.writer_token.store(0, AtomicOrdering::Relaxed);
        loop {
            let w = self.owner.load(AtomicOrdering::Acquire);
            if w & OWNER_WRITER_BIT == 0 {
                return;
            }
            if self
                .owner
                .compare_exchange_weak(
                    w,
                    w & !OWNER_WRITER_BIT,
                    AtomicOrdering::Release,
                    AtomicOrdering::Acquire,
                )
                .is_ok()
            {
                return;
            }
        }
    }

    /// The number of [`Shared`] handles keeping the payload alive.
    pub fn ref_count(&self) -> u32 {
        let total = self.total_strong();
        if total <= 0 {
            0
        } else {
            total as u32
        }
    }

    /// The number of weak handles, including the implicit weak owned by the
    /// strong handles.
    pub fn weak_ref_count(&self) -> u32 {
        self.weak_count.load(AtomicOrdering::Acquire)
    }

    /// Whether exactly one [`Shared`] handle owns the payload.
    ///
    /// In the unbiased local case this is one relaxed load from the header
    /// already in cache beside the data; the biased counter never issues an RMW.
    pub fn is_unique(&self) -> bool {
        self.ref_count() == 1
    }

    /// The container type identity this allocation was created with.
    pub fn type_id(&self) -> u16 {
        self.type_id
    }

    /// Whether this header has switched to shared atomic counting.
    #[cfg(test)]
    pub(crate) fn is_promoted_for_test(&self) -> bool {
        self.owner.load(AtomicOrdering::Relaxed) & OWNER_SHARED_BIT != 0
    }

    /// Whether the cycle collector has already registered this allocation.
    pub(crate) fn is_cycle_registered(&self) -> bool {
        self.cycle_registered.load(AtomicOrdering::Acquire) != 0
    }

    /// Claims the one-time cycle-collector registration marker. Returns true
    /// for exactly one caller per allocation lifetime.
    pub(crate) fn mark_cycle_registered(&self) -> bool {
        self.cycle_registered
            .compare_exchange(0, 1, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
            .is_ok()
    }

    /// Attempts one weak upgrade without waiting.
    ///
    /// A writer bit is reported as [`UpgradeAttempt::Busy`] so the caller can
    /// retry a transient in-place mutation; a detached transform, a destruction
    /// claim, or a zero strong count is [`UpgradeAttempt::Unavailable`].
    fn try_upgrade_strong_once(&self) -> UpgradeAttempt {
        let token = current_thread_token();
        let w = self.owner.load(AtomicOrdering::Acquire);
        if w & (OWNER_CLAIMED_BIT | OWNER_DETACHED_BIT) != 0 {
            return UpgradeAttempt::Unavailable;
        }
        if w & OWNER_WRITER_BIT != 0 {
            return UpgradeAttempt::Busy;
        }
        if !self.enter_gate() {
            let after = self.owner.load(AtomicOrdering::Acquire);
            if after & (OWNER_CLAIMED_BIT | OWNER_DETACHED_BIT) != 0 {
                return UpgradeAttempt::Unavailable;
            }
            return UpgradeAttempt::Busy;
        }
        let state = self.owner.load(AtomicOrdering::Acquire);
        if state & (OWNER_CLAIMED_BIT | OWNER_DETACHED_BIT) != 0 {
            self.leave_gate();
            return UpgradeAttempt::Unavailable;
        }
        if state & OWNER_WRITER_BIT != 0 {
            self.leave_gate();
            return UpgradeAttempt::Busy;
        }
        let base = state & !OWNER_GATE_BIT;
        if Self::owner_is_biased(base, token) {
            let total = self.total_strong_ordered();
            if total <= 0 {
                self.leave_gate();
                return UpgradeAttempt::Unavailable;
            }
            Self::check_strong_bound(total + 1);
            let previous = i64::from(self.local_count.load(AtomicOrdering::Relaxed));
            let next = previous + 1;
            Self::check_strong_half_overflow(next);
            self.local_count.store(next as i32, AtomicOrdering::Release);
            record_local_op();
            self.leave_gate();
            return UpgradeAttempt::Acquired;
        }
        self.promote();
        let total = self.total_strong_ordered();
        if total <= 0 {
            self.leave_gate();
            return UpgradeAttempt::Unavailable;
        }
        Self::check_strong_bound(total + 1);
        if base & OWNER_TOKEN_MASK == token {
            self.local_count.fetch_add(1, AtomicOrdering::AcqRel);
        } else {
            self.shared_delta.fetch_add(1, AtomicOrdering::AcqRel);
        }
        record_shared_op();
        self.leave_gate();
        UpgradeAttempt::Acquired
    }

    /// Attempts to upgrade a weak handle, retrying a transient exclusive-write
    /// bit for a bounded window. Detached transforms, destruction claims and a
    /// zero strong count fail immediately.
    fn try_upgrade_strong(&self) -> bool {
        let deadline = Instant::now() + WEAK_UPGRADE_RETRY_WINDOW;
        let mut spins = 0u32;
        loop {
            match self.try_upgrade_strong_once() {
                UpgradeAttempt::Acquired => return true,
                UpgradeAttempt::Unavailable => return false,
                UpgradeAttempt::Busy => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    spin_wait(&mut spins);
                }
            }
        }
    }

    /// The engine's per-allocation flag byte.
    pub fn flags(&self) -> u8 {
        self.flags.load(AtomicOrdering::Relaxed)
    }

    /// Sets one engine flag bit.
    pub fn set_flag(&self, bit: u8, enabled: bool) {
        // A single atomic word per bit group keeps two concurrent engine-flag
        // writes from tearing adjacent bits without locking the payload.
        let mask = 1u8 << bit;
        if enabled {
            self.flags.fetch_or(mask, AtomicOrdering::Relaxed);
        } else {
            self.flags.fetch_and(!mask, AtomicOrdering::Relaxed);
        }
    }

    /// Whether one engine flag bit is set.
    pub fn has_flag(&self, bit: u8) -> bool {
        self.flags.load(AtomicOrdering::Relaxed) & (1 << bit) != 0
    }

    /// The cycle collector's mark byte.
    pub fn mark(&self) -> u8 {
        self.mark.load(AtomicOrdering::Relaxed)
    }

    /// Sets the cycle collector's mark byte.
    pub fn set_mark(&self, mark: u8) {
        self.mark.store(mark, AtomicOrdering::Relaxed);
    }
}

/// The layout of a header followed by a `T`, and the offset of `T`.
fn allocation_layout<T>() -> (Layout, usize) {
    let header = Layout::new::<RcHeader>();
    let value = Layout::new::<T>();
    header
        .extend(value)
        .expect("a header plus a value cannot exceed the address space")
}

#[inline]
fn header_of<T>(pointer: *const T) -> *mut RcHeader {
    let (_, offset) = allocation_layout::<T>();
    // SAFETY: `pointer` was produced by `Shared::new_typed`, which placed the
    // header exactly `offset` bytes before it.
    unsafe { (pointer as *mut u8).sub(offset) as *mut RcHeader }
}

#[inline]
fn value_of<T>(header: *mut RcHeader) -> *mut T {
    let (_, offset) = allocation_layout::<T>();
    // SAFETY: the allocation was laid out by `allocation_layout::<T>()`.
    unsafe { (header as *mut u8).add(offset) as *mut T }
}

/// The error a mutable borrow of a shared allocation reports.
///
/// This is the failure channel of the uniqueness check: a reuse pass that asks
/// to write in place must be told, not silently given a copy, that another
/// owner exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedBorrowError;

impl fmt::Display for SharedBorrowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the allocation is shared and cannot be borrowed mutably")
    }
}

impl std::error::Error for SharedBorrowError {}

/// An owning handle to a payload with an intrusive reference header.
///
/// The header lives in the same allocation as the payload, so `is_unique` is a
/// single atomic load and there is no second pointer hop. Dropping the last
/// handle drops the payload immediately; weak handles keep only the header
/// allocation alive.
pub struct Shared<T> {
    pointer: NonNull<T>,
    _owns: PhantomData<RcHeader>,
}

// SAFETY: the header's counts are atomic, so sharing the handle across threads
// is as sound as `Arc` when the payload is `Send + Sync`.
unsafe impl<T: Send + Sync> Send for Shared<T> {}
unsafe impl<T: Send + Sync> Sync for Shared<T> {}

impl<T> Shared<T> {
    /// A new allocation owned by this handle, with [`TYPE_HOST`] identity.
    pub fn new(value: T) -> Self {
        Self::new_typed(value, TYPE_HOST)
    }

    /// A new allocation with an explicit container type identity.
    pub fn new_typed(value: T, type_id: u16) -> Self {
        let (layout, offset) = allocation_layout::<T>();
        // SAFETY: `layout` has non-zero size because the header is non-zero.
        let raw = unsafe { alloc::alloc(layout) };
        if raw.is_null() {
            alloc::handle_alloc_error(layout);
        }
        let header = raw as *mut RcHeader;
        // SAFETY: `raw` is a fresh allocation of the right layout. The header is
        // initialised first, then the payload at the computed offset.
        unsafe {
            header.write(RcHeader::new(type_id));
            (*header).bind_current_thread();
            let pointer = raw.add(offset) as *mut T;
            pointer.write(value);
            Self {
                pointer: NonNull::new_unchecked(pointer),
                _owns: PhantomData,
            }
        }
    }

    /// The header immediately before this payload.
    pub fn header(&self) -> &RcHeader {
        // SAFETY: every `Shared` was built by `new_typed`, which placed a
        // header before the payload, and the header outlives the payload.
        unsafe { &*header_of(self.pointer.as_ptr()) }
    }

    /// The payload address, as a raw pointer.
    pub fn as_ptr(this: &Self) -> *const T {
        this.pointer.as_ptr()
    }

    /// The number of owning handles to this allocation.
    pub fn strong_count(&self) -> usize {
        self.header().ref_count() as usize
    }

    /// Whether this is the only owning handle to the allocation.
    pub fn is_unique(&self) -> bool {
        self.header().is_unique()
    }

    /// Promotes this allocation's header to shared atomic counting.
    pub fn promote(&self) {
        self.header().promote();
    }

    /// A mutable borrow, if this is the only owner and no external weak exists.
    pub fn try_get_mut(this: &mut Self) -> Result<&mut T, SharedBorrowError> {
        let header = this.header();
        let Some(guard) = header.lock_exclusive_guard::<T>() else {
            return Err(SharedBorrowError);
        };
        // The exclusive write bit atomically established uniqueness and blocks
        // weak upgrades while the weak count is inspected.
        let borrowable = header.weak_ref_count() == 1;
        drop(guard);
        if borrowable {
            // SAFETY: the lock verified exactly one strong handle, and no
            // external weak handle exists, while `&mut this` prevents a new
            // strong or weak handle from being created for this borrow.
            Ok(unsafe { &mut *this.pointer.as_ptr() })
        } else {
            Err(SharedBorrowError)
        }
    }

    /// A mutable borrow, if this is the only owner and no external weak exists.
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        Self::try_get_mut(this).ok()
    }

    /// A mutable borrow, cloning the payload first when it is shared.
    pub fn make_mut(this: &mut Self) -> &mut T
    where
        T: Clone,
    {
        // A weak handle can still upgrade while the payload is live, so a lone
        // strong handle is not enough to hand out `&mut T`: an external weak
        // must force the copy just as `Arc::make_mut` documents.
        let header = this.header();
        let borrowable = if let Some(guard) = header.lock_exclusive_guard::<T>() {
            let unique_and_unwatched = header.weak_ref_count() == 1;
            drop(guard);
            unique_and_unwatched
        } else {
            false
        };
        if !borrowable {
            let type_id = this.header().type_id();
            *this = Self::new_typed((**this).clone(), type_id);
        }
        // SAFETY: the handle is now unique (or was already unique), and the
        // returned borrow is tied to `this`.
        unsafe { &mut *this.pointer.as_ptr() }
    }

    /// A non-owning handle that can later observe whether the payload is live.
    pub fn downgrade(this: &Self) -> SharedWeak<T> {
        let header = header_of(this.pointer.as_ptr());
        // SAFETY: `header` is valid for as long as `this` lives, and the weak
        // count keeps it valid after the payload is dropped.
        unsafe {
            (*header).add_weak();
        }
        SharedWeak {
            header: unsafe { NonNull::new_unchecked(header) },
            _marker: PhantomData,
        }
    }

    /// Whether two handles name the same allocation.
    pub fn ptr_eq(left: &Self, right: &Self) -> bool {
        std::ptr::eq(left.pointer.as_ptr(), right.pointer.as_ptr())
    }

    /// Moves the payload out when this is the only owning handle.
    ///
    /// Returns `Err(self)` when another owner remains, leaving the handle
    /// untouched. Claiming the last strong count with a compare-exchange means
    /// a [`SharedWeak::upgrade`] racing with the take either wins (and this
    /// call reports `Err`) or observes zero (and its upgrade fails), so the
    /// payload can be moved out only when no other owner can reach it.
    ///
    /// This is what lets a value's `Drop` dismantle a deep chain iteratively
    /// instead of recursing through the payload's own child handles.
    pub fn into_inner(this: Self) -> std::result::Result<T, Self> {
        let header = header_of(this.pointer.as_ptr());
        // SAFETY: the header belongs to this allocation and stays valid until
        // the last weak handle is released below.
        unsafe {
            if !(*header).take_unique() {
                return Err(this);
            }
            let value = std::ptr::read(this.pointer.as_ptr());
            // The payload has moved out; release the implicit weak handle the
            // strong owner held. If no weak handle remains, free the header.
            if (*header).release_weak() {
                let (layout, _) = allocation_layout::<T>();
                alloc::dealloc(header as *mut u8, layout);
            }
            std::mem::forget(this);
            Ok(value)
        }
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        let header = header_of(self.pointer.as_ptr());
        // SAFETY: `header` is valid while this handle is alive. Overflow is
        // refused the same way `Arc` refuses it.
        unsafe {
            (*header).add_ref();
        }
        Self {
            pointer: self.pointer,
            _owns: PhantomData,
        }
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        let header = header_of(self.pointer.as_ptr());
        // SAFETY: the header is valid and owned by this strong handle.
        unsafe {
            match (*header).release_ref() {
                StrongRelease::None => {}
                StrongRelease::FreeHeader => {
                    let (layout, _) = allocation_layout::<T>();
                    alloc::dealloc(header as *mut u8, layout);
                }
                StrongRelease::DropPayload { temp_pin } => {
                    std::ptr::drop_in_place(self.pointer.as_ptr());
                    // Release the implicit weak handle the strong owner held,
                    // plus the temporary pin taken by the shared release
                    // protocol when present.
                    let mut free = (*header).release_weak_atomic();
                    if temp_pin {
                        free |= (*header).release_weak_atomic();
                    }
                    if free {
                        let (layout, _) = allocation_layout::<T>();
                        alloc::dealloc(header as *mut u8, layout);
                    }
                }
            }
        }
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the strong handle guarantees the payload is live.
        unsafe { &*self.pointer.as_ptr() }
    }
}

impl<T> AsRef<T> for Shared<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T> Borrow<T> for Shared<T> {
    fn borrow(&self) -> &T {
        self
    }
}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq> Eq for Shared<T> {}

impl<T: PartialOrd> PartialOrd for Shared<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: Ord> Ord for Shared<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: Hash> Hash for Shared<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

/// A non-owning handle to an allocation with an intrusive header.
pub struct SharedWeak<T> {
    header: NonNull<RcHeader>,
    _marker: PhantomData<T>,
}

// SAFETY: the only shared state is the atomic header, exactly as for `Shared`.
unsafe impl<T: Send + Sync> Send for SharedWeak<T> {}
unsafe impl<T: Send + Sync> Sync for SharedWeak<T> {}

impl<T> SharedWeak<T> {
    /// The live owning handle, or `None` once the last owner has dropped.
    ///
    /// A transient exclusive in-place writer is retried for a bounded window,
    /// so a short mutation does not make a live allocation look unavailable. A
    /// detached list transform, destruction claim or zero strong count still
    /// answers `None` immediately.
    pub fn upgrade(&self) -> Option<Shared<T>> {
        let header = self.header.as_ptr();
        // SAFETY: the weak handle keeps the header alive.
        if unsafe { (*header).try_upgrade_strong() } {
            Some(Shared {
                pointer: unsafe { NonNull::new_unchecked(value_of::<T>(header)) },
                _owns: PhantomData,
            })
        } else {
            None
        }
    }

    /// The number of owning handles, without upgrading.
    pub fn strong_count(&self) -> usize {
        // SAFETY: the weak count keeps the header allocation alive.
        unsafe { (*self.header.as_ptr()).ref_count() as usize }
    }

    /// The payload address, without upgrading.
    pub fn as_ptr(&self) -> *const T {
        value_of::<T>(self.header.as_ptr())
    }

    /// The type identity of the allocation.
    pub fn type_id(&self) -> u16 {
        // SAFETY: the header outlives every weak handle.
        unsafe { (*self.header.as_ptr()).type_id() }
    }
}

impl<T> Clone for SharedWeak<T> {
    fn clone(&self) -> Self {
        // SAFETY: the header is valid while this weak handle exists.
        unsafe {
            (*self.header.as_ptr()).add_weak();
        }
        Self {
            header: self.header,
            _marker: PhantomData,
        }
    }
}

impl<T> Drop for SharedWeak<T> {
    fn drop(&mut self) {
        // SAFETY: this handle holds one weak count. Reaching zero proves the
        // strong count already reached zero, so the payload was dropped.
        unsafe {
            if (*self.header.as_ptr()).release_weak() {
                let (layout, _) = allocation_layout::<T>();
                alloc::dealloc(self.header.as_ptr() as *mut u8, layout);
            }
        }
    }
}

/// A thread-local friendly owning handle with an intrusive reference header.
///
/// This is the reference-counted handle used by `Value`'s heap nodes. An
/// allocation starts in local mode: clone, drop and uniqueness queries update
/// its counts with plain loads and stores instead of atomic read-modify-write
/// instructions. When the value crosses a Send boundary (`channel` or
/// `parallel`) the graph is promoted explicitly, and any handle touched from a
/// different thread promotes itself before touching the counts.
pub struct HeapRc<T> {
    pointer: NonNull<T>,
    _owns: PhantomData<RcHeader>,
}

// SAFETY: promotion makes counts atomic before another thread observes them;
// the payload is Send + Sync, matching the `Sync` contract of the header.
unsafe impl<T: Send + Sync> Send for HeapRc<T> {}
unsafe impl<T: Send + Sync> Sync for HeapRc<T> {}

impl<T> HeapRc<T> {
    /// A new allocation with [`TYPE_HOST`] identity.
    pub fn new(value: T) -> Self {
        Self::new_typed(value, TYPE_HOST)
    }

    /// A new allocation with an explicit container type identity.
    pub fn new_typed(value: T, type_id: u16) -> Self {
        let (layout, offset) = allocation_layout::<T>();
        // SAFETY: `layout` has non-zero size because the header is non-zero.
        let raw = unsafe { alloc::alloc(layout) };
        if raw.is_null() {
            alloc::handle_alloc_error(layout);
        }
        let header = raw as *mut RcHeader;
        // SAFETY: `raw` is a fresh allocation of the right layout. The header is
        // initialised first, then the payload at the computed offset.
        unsafe {
            header.write(RcHeader::new(type_id));
            (*header).bind_current_thread();
            let pointer = raw.add(offset) as *mut T;
            pointer.write(value);
            Self {
                pointer: NonNull::new_unchecked(pointer),
                _owns: PhantomData,
            }
        }
    }

    /// The header immediately before this payload.
    pub fn header(&self) -> &RcHeader {
        // SAFETY: every `HeapRc` was built by `new_typed`, which placed a
        // header before the payload, and the header outlives the payload.
        unsafe { &*header_of(self.pointer.as_ptr()) }
    }

    /// The payload address, as a raw pointer.
    pub fn as_ptr(this: &Self) -> *const T {
        this.pointer.as_ptr()
    }

    /// Consumes the handle without releasing it, returning its raw pointer.
    ///
    /// Reconstruct the handle with [`HeapRc::from_raw`].
    pub fn into_raw(this: Self) -> *const T {
        let pointer = this.pointer.as_ptr();
        std::mem::forget(this);
        pointer
    }

    /// Reconstructs a handle from a raw pointer produced by
    /// [`HeapRc::into_raw`].
    ///
    /// # Safety
    ///
    /// The pointer must come from one live `HeapRc` handle that has not already
    /// been reconstructed, and the ownership is transferred to the result.
    pub unsafe fn from_raw(pointer: *const T) -> Self {
        Self {
            pointer: NonNull::new_unchecked(pointer as *mut T),
            _owns: PhantomData,
        }
    }

    /// Adds one strong count without constructing a handle first.
    ///
    /// # Safety
    ///
    /// The pointer must refer to a live allocation whose strong count is at
    /// least one and which was created by [`HeapRc::into_raw`] or retained via
    /// [`std::mem::ManuallyDrop`].
    pub unsafe fn increment_strong_count(pointer: *const T) {
        let header = header_of(pointer);
        (*header).add_ref();
    }

    /// The number of owning handles to this allocation.
    pub fn strong_count(&self) -> usize {
        self.header().ref_count() as usize
    }

    /// Whether this is the only owning handle to the allocation.
    pub fn is_unique(&self) -> bool {
        self.header().is_unique()
    }

    /// Promotes the underlying allocation to shared atomic counting.
    pub fn promote(&self) {
        self.header().promote();
    }

    /// Takes an exclusive in-place write lock when this is the only strong
    /// handle. The caller must call [`HeapRc::unlock_exclusive`] after the
    /// payload mutation completes.
    pub fn try_lock_exclusive(&self) -> bool {
        self.header().try_lock_exclusive()
    }

    /// Releases an exclusive write lock taken by
    /// [`HeapRc::try_lock_exclusive`].
    pub fn unlock_exclusive(&self) {
        let header = self.header();
        header.unlock_exclusive();
        header.finish_pending_destroy::<T>();
    }

    /// Takes the exclusive write lock and returns a guard that releases it on
    /// drop, including while unwinding a panic from an in-place mutation.
    pub fn try_lock_exclusive_guard(&self) -> Option<ExclusiveWriteGuard<'_>> {
        self.header().lock_exclusive_guard::<T>()
    }

    /// Locks a detached list-transform shell header for its put-back phase.
    pub(crate) fn lock_detached_guard(&self) -> Option<ExclusiveWriteGuard<'_>> {
        self.header().lock_detached_guard::<T>()
    }

    /// A non-owning handle that can later observe whether the payload is live.
    pub fn downgrade(this: &Self) -> HeapWeak<T> {
        let header = header_of(this.pointer.as_ptr());
        // SAFETY: `header` is valid for as long as `this` lives, and the weak
        // count keeps it valid after the payload is dropped. A weak handle may
        // later be used from another thread; its first operation promotes the
        // header through the synchronized local-inflight handshake.
        unsafe {
            (*header).add_weak();
        }
        HeapWeak {
            header: unsafe { NonNull::new_unchecked(header) },
            _marker: PhantomData,
        }
    }

    /// Whether two handles name the same allocation.
    pub fn ptr_eq(left: &Self, right: &Self) -> bool {
        std::ptr::eq(left.pointer.as_ptr(), right.pointer.as_ptr())
    }

    /// Moves the payload out when this is the only owning handle.
    pub fn into_inner(this: Self) -> std::result::Result<T, Self> {
        let header = header_of(this.pointer.as_ptr());
        // SAFETY: the header belongs to this allocation and stays valid until
        // the last weak handle is released below.
        unsafe {
            if !(*header).take_unique() {
                return Err(this);
            }
            let value = std::ptr::read(this.pointer.as_ptr());
            if (*header).release_weak() {
                let (layout, _) = allocation_layout::<T>();
                alloc::dealloc(header as *mut u8, layout);
            }
            std::mem::forget(this);
            Ok(value)
        }
    }

    /// Alias of [`HeapRc::into_inner`] matching `Arc::try_unwrap`.
    pub fn try_unwrap(this: Self) -> std::result::Result<T, Self> {
        Self::into_inner(this)
    }
}

impl<T> Clone for HeapRc<T> {
    fn clone(&self) -> Self {
        let header = header_of(self.pointer.as_ptr());
        // SAFETY: `header` is valid while this handle is alive.
        unsafe {
            (*header).add_ref();
        }
        Self {
            pointer: self.pointer,
            _owns: PhantomData,
        }
    }
}

impl<T> Drop for HeapRc<T> {
    fn drop(&mut self) {
        let header = header_of(self.pointer.as_ptr());
        // SAFETY: the header is valid and owned by this handle.
        unsafe {
            match (*header).release_ref() {
                StrongRelease::None => {}
                StrongRelease::FreeHeader => {
                    let (layout, _) = allocation_layout::<T>();
                    alloc::dealloc(header as *mut u8, layout);
                }
                StrongRelease::DropPayload { temp_pin } => {
                    std::ptr::drop_in_place(self.pointer.as_ptr());
                    let mut free = (*header).release_weak_atomic();
                    if temp_pin {
                        free |= (*header).release_weak_atomic();
                    }
                    if free {
                        let (layout, _) = allocation_layout::<T>();
                        alloc::dealloc(header as *mut u8, layout);
                    }
                }
            }
        }
    }
}

impl<T> Deref for HeapRc<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the strong handle guarantees the payload is live.
        unsafe { &*self.pointer.as_ptr() }
    }
}

impl<T> AsRef<T> for HeapRc<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T> fmt::Debug for HeapRc<T>
where
    T: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// A non-owning handle corresponding to [`HeapRc`].
pub struct HeapWeak<T> {
    header: NonNull<RcHeader>,
    _marker: PhantomData<T>,
}

// SAFETY: the only shared state is the atomic header after promotion.
unsafe impl<T: Send + Sync> Send for HeapWeak<T> {}
unsafe impl<T: Send + Sync> Sync for HeapWeak<T> {}

impl<T> HeapWeak<T> {
    /// The live owning handle, or `None` once the last owner has dropped.
    ///
    /// A transient exclusive writer (same-thread or cross-thread) is retried
    /// for a bounded window by `RcHeader::try_upgrade_strong`, so a short
    /// in-place mutation does not collapse into a dead-target `None`. A
    /// detached list transform, destruction claim or zero strong count returns
    /// `None` immediately.
    pub fn upgrade(&self) -> Option<HeapRc<T>> {
        let header = self.header.as_ptr();
        // SAFETY: the weak handle keeps the header alive.
        if unsafe { (*header).try_upgrade_strong() } {
            Some(HeapRc {
                pointer: unsafe { NonNull::new_unchecked(value_of::<T>(header)) },
                _owns: PhantomData,
            })
        } else {
            None
        }
    }

    /// The number of owning handles, without upgrading.
    pub fn strong_count(&self) -> usize {
        // SAFETY: the weak count keeps the header allocation alive.
        unsafe { (*self.header.as_ptr()).ref_count() as usize }
    }

    /// The payload address, without upgrading.
    pub fn as_ptr(&self) -> *const T {
        value_of::<T>(self.header.as_ptr())
    }

    /// The type identity of the allocation.
    pub fn type_id(&self) -> u16 {
        // SAFETY: the header outlives every weak handle.
        unsafe { (*self.header.as_ptr()).type_id() }
    }

    /// Promotes the underlying allocation to shared atomic counting.
    pub fn promote(&self) {
        // SAFETY: the header outlives every weak handle.
        unsafe { (*self.header.as_ptr()).promote() }
    }
}

impl<T> fmt::Debug for HeapWeak<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeapWeak")
            .field("pointer", &self.header)
            .finish()
    }
}

impl<T> Clone for HeapWeak<T> {
    fn clone(&self) -> Self {
        // SAFETY: the header is valid while this weak handle exists.
        unsafe {
            (*self.header.as_ptr()).add_weak();
        }
        Self {
            header: self.header,
            _marker: PhantomData,
        }
    }
}

impl<T> Drop for HeapWeak<T> {
    fn drop(&mut self) {
        // SAFETY: this handle holds one weak count.
        unsafe {
            if (*self.header.as_ptr()).release_weak() {
                let (layout, _) = allocation_layout::<T>();
                alloc::dealloc(self.header.as_ptr() as *mut u8, layout);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_empty_payload_still_has_a_header() {
        let empty: Shared<Vec<u8>> = Shared::new_typed(Vec::new(), TYPE_LIST);
        assert!(empty.is_unique());
        assert!(empty.is_empty());
        assert_eq!(empty.header().type_id(), TYPE_LIST);
    }

    #[test]
    fn edge_weak_handle_does_not_keep_the_payload_alive() {
        let shared = Shared::new(42_u32);
        let weak = Shared::downgrade(&shared);
        drop(shared);
        assert_eq!(weak.strong_count(), 0);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn edge_make_mut_copies_when_an_external_weak_handle_exists() {
        let mut shared = Shared::new_typed(vec![1_u32], TYPE_LIST);
        let before = Shared::as_ptr(&shared);
        let weak = Shared::downgrade(&shared);

        Shared::make_mut(&mut shared).push(2);

        assert_ne!(
            Shared::as_ptr(&shared),
            before,
            "an external weak handle must force a copy so no aliased `&mut` escapes"
        );
        assert_eq!(*shared, vec![1, 2]);
        assert!(
            weak.upgrade().is_none(),
            "the old allocation is no longer strongly owned"
        );
        drop(weak);
    }

    #[test]
    fn edge_local_section_unwind_clears_inflight_flag() {
        let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
        let header = shared.header();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _local = header
                .enter_local()
                .expect("the creating thread enters its own local section");
            panic!("simulated panic inside a local count update");
        }))
        .is_err();
        assert!(panicked, "the simulated local operation should unwind");
        assert_eq!(
            header.owner.load(AtomicOrdering::SeqCst) & OWNER_STATE_MASK,
            0,
            "an unwinding local section must leave no state bit set"
        );

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                header.promote();
                let _ = done_tx.send(());
            });
            done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("promotion must not block on a stale inflight flag");
        });
        assert_eq!(shared.strong_count(), 1);
    }

    #[test]
    fn edge_promotion_races_local_count_updates_without_losing_references() {
        for _ in 0..64 {
            let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
            let header = shared.header();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    header.promote();
                });
                barrier.wait();
                for _ in 0..128 {
                    header.add_ref();
                    assert!(
                        !matches!(
                            header.release_ref(),
                            StrongRelease::DropPayload { .. } | StrongRelease::FreeHeader
                        ),
                        "a racing promotion must never lose a local count update"
                    );
                }
            });
            assert_eq!(
                shared.strong_count(),
                1,
                "promotion must preserve the original owner count exactly"
            );
            assert_eq!(*shared, vec![1, 2, 3]);
        }
    }

    #[test]
    fn edge_local_weak_release_saturates_instead_of_panicking() {
        let header = RcHeader::new(TYPE_HOST);
        header.bind_current_thread();
        assert!(header.release_weak(), "the initial implicit weak releases");
        assert!(
            header.release_weak(),
            "an extra release saturates at zero instead of underflowing"
        );
        assert_eq!(header.weak_ref_count(), 0);
    }

    #[test]
    fn make_mut_copies_when_shared_and_writes_in_place_when_unique() {
        let mut shared = Shared::new_typed(vec![1_u32], TYPE_LIST);
        let before = Shared::as_ptr(&shared);

        let held = shared.clone();
        Shared::make_mut(&mut shared).push(2);
        assert_ne!(Shared::as_ptr(&shared), before, "shared storage is copied");
        assert_eq!(*held, vec![1], "the other owner keeps its value");
        drop(held);

        let unique_before = Shared::as_ptr(&shared);
        Shared::make_mut(&mut shared).push(3);
        assert_eq!(
            Shared::as_ptr(&shared),
            unique_before,
            "unique storage is written in place"
        );
        assert_eq!(*shared, vec![1, 2, 3]);
    }

    #[test]
    fn edge_weak_upgrade_returns_none_while_exclusive_guard_is_held() {
        let handle = HeapRc::new(vec![1_u8, 2, 3]);
        let weak = HeapRc::downgrade(&handle);
        let guard = handle
            .try_lock_exclusive_guard()
            .expect("a unique handle grants the exclusive guard");
        assert!(
            weak.upgrade().is_none(),
            "weak upgrade must give up after its bounded retry while WRITER_BIT stays held"
        );
        assert!(handle.strong_count() == 1);
        // Cloning and dropping another handle on the lock-holding thread must
        // not deadlock on WRITER_BIT either.
        let same_thread_clone = handle.clone();
        assert_eq!(same_thread_clone[0], 1);
        drop(same_thread_clone);
        assert_eq!(handle.strong_count(), 1);
        assert!(weak.upgrade().is_none());
        drop(guard);
        let upgraded = weak
            .upgrade()
            .expect("after the guard drops the allocation is upgradable again");
        assert_eq!(*upgraded, vec![1, 2, 3]);
    }

    #[test]
    fn edge_shared_weak_upgrade_returns_none_while_exclusive_guard_is_held() {
        let handle = Shared::new_typed(vec![4_u8, 5, 6], TYPE_LIST);
        let weak = Shared::downgrade(&handle);
        let guard = handle
            .header()
            .lock_exclusive_guard::<Vec<u8>>()
            .expect("a unique shared handle grants the exclusive guard");
        assert!(
            weak.upgrade().is_none(),
            "SharedWeak::upgrade must give up after its bounded retry while the writer bit stays held"
        );
        let same_thread_clone = handle.clone();
        assert_eq!(handle.strong_count(), 2);
        drop(same_thread_clone);
        assert_eq!(handle.strong_count(), 1);
        assert!(weak.upgrade().is_none());
        drop(guard);
        let upgraded = weak
            .upgrade()
            .expect("SharedWeak upgrade must recover after the guard drops");
        assert_eq!(*upgraded, vec![4, 5, 6]);
    }

    #[test]
    fn edge_cross_thread_weak_upgrade_returns_none_while_guard_is_held() {
        let handle = HeapRc::new(vec![7_u8, 8, 9]);
        let weak = HeapRc::downgrade(&handle);
        let guard = handle
            .try_lock_exclusive_guard()
            .expect("a unique handle grants the exclusive guard");
        std::thread::scope(|scope| {
            let weak = &weak;
            let worker = scope.spawn(move || weak.upgrade().is_some());
            assert!(
                !worker.join().expect("worker joins"),
                "a cross-thread weak upgrade must give up after its bounded retry while WRITER_BIT stays held"
            );
        });
        drop(guard);
        let upgraded = weak
            .upgrade()
            .expect("after the guard drops the allocation is upgradable again");
        assert_eq!(*upgraded, vec![7, 8, 9]);
    }

    #[test]
    fn edge_weak_upgrade_retries_transient_exclusive_writer_until_release() {
        let handle = HeapRc::new(vec![10_u8, 11, 12]);
        let weak = HeapRc::downgrade(&handle);
        let guard = handle
            .try_lock_exclusive_guard()
            .expect("a unique handle grants the exclusive guard");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let weak = &weak;
            let worker = scope.spawn(move || {
                started_tx.send(()).expect("worker signals start");
                let result = weak.upgrade().map(|upgraded| upgraded.len());
                result_tx
                    .send(result)
                    .expect("worker sends its upgrade result");
            });
            started_rx.recv().expect("worker started");
            // The worker enters the bounded retry while the writer is still
            // held; an immediate-None upgrade would already have answered.
            std::thread::sleep(Duration::from_millis(5));
            assert!(
                result_rx.try_recv().is_err(),
                "a live target under a transient writer must be retried, not answered as None"
            );
            drop(guard);
            worker.join().expect("worker joins");
            assert_eq!(
                result_rx.recv().expect("upgrade result"),
                Some(3),
                "the retry must succeed once the exclusive writer releases"
            );
        });

        let handle = Shared::new_typed(vec![13_u8, 14, 15], TYPE_LIST);
        let weak = Shared::downgrade(&handle);
        let guard = handle
            .header()
            .lock_exclusive_guard::<Vec<u8>>()
            .expect("a unique shared handle grants the exclusive guard");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let weak = &weak;
            let worker = scope.spawn(move || {
                started_tx.send(()).expect("worker signals start");
                let result = weak.upgrade().map(|upgraded| upgraded.len());
                result_tx
                    .send(result)
                    .expect("worker sends its upgrade result");
            });
            started_rx.recv().expect("worker started");
            std::thread::sleep(Duration::from_millis(5));
            assert!(
                result_rx.try_recv().is_err(),
                "SharedWeak::upgrade must retry a transient writer instead of returning None"
            );
            drop(guard);
            worker.join().expect("worker joins");
            assert_eq!(
                result_rx.recv().expect("upgrade result"),
                Some(3),
                "SharedWeak retry must succeed once the writer releases"
            );
        });
    }

    #[test]
    fn edge_cross_thread_release_with_signed_shared_delta_preserves_count() {
        for _ in 0..64 {
            let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
            let moved = shared.clone();
            std::thread::scope(|scope| {
                let worker = scope.spawn(move || {
                    let copy = moved.clone();
                    drop(moved);
                    copy
                });
                for _ in 0..64 {
                    header_add_drop(&shared);
                }
                let returned = worker.join().expect("worker joins");
                assert_eq!(shared.strong_count(), 2);
                drop(returned);
                assert_eq!(shared.strong_count(), 1);
            });
            assert_eq!(shared.strong_count(), 1);
            assert_eq!(*shared, vec![1, 2, 3]);
        }
    }

    #[test]
    fn edge_owner_drop_of_cross_thread_clone_preserves_counts() {
        for _ in 0..64 {
            let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
            let weak = Shared::downgrade(&shared);
            let holder = std::sync::Arc::new(shared);
            let producer = std::sync::Arc::clone(&holder);
            let from_worker = std::thread::spawn(move || (*producer).clone())
                .join()
                .expect("worker joins");
            assert_eq!(
                holder.strong_count(),
                2,
                "the worker clone must be visible to the owner"
            );
            let original = std::sync::Arc::try_unwrap(holder)
                .map_err(|_| ())
                .expect("the owner is the only Arc holder");
            // Dropping the owner's local handle while the worker's shared
            // count is live zeroes `local_count`; dropping the worker's handle
            // on the owner thread then takes the signed local count negative
            // while the total stays exact.
            drop(original);
            assert_eq!(from_worker.strong_count(), 1);
            assert_eq!(*from_worker, vec![1, 2, 3]);
            drop(from_worker);
            assert_eq!(weak.strong_count(), 0);
            assert!(weak.upgrade().is_none());
        }
    }

    struct DropCounter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn edge_negative_local_count_still_tracks_exact_strong_owners() {
        for _ in 0..32 {
            let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let shared = Shared::new_typed(DropCounter(std::sync::Arc::clone(&dropped)), TYPE_LIST);
            let weak = Shared::downgrade(&shared);
            let holder = std::sync::Arc::new(shared);
            let producer = std::sync::Arc::clone(&holder);
            let (first, second) = std::thread::spawn(move || {
                let one = (*producer).clone();
                let two = (*producer).clone();
                (one, two)
            })
            .join()
            .expect("worker joins");
            let original = std::sync::Arc::try_unwrap(holder)
                .map_err(|_| ())
                .expect("the owner is the only Arc holder");
            drop(original);
            assert_eq!(first.strong_count(), 2);
            drop(first);
            assert_eq!(
                second.strong_count(),
                1,
                "a negative local half plus a live shared half must sum to one"
            );
            assert_eq!(
                dropped.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "the payload must stay alive while one signed-sum owner remains"
            );
            let same_thread_clone = second.clone();
            assert_eq!(second.strong_count(), 2);
            drop(same_thread_clone);
            assert_eq!(second.strong_count(), 1);
            assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 0);
            drop(second);
            assert_eq!(
                dropped.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the payload drops exactly once when the signed sum reaches zero"
            );
            assert_eq!(weak.strong_count(), 0);
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn edge_biased_weak_upgrade_observes_live_signed_shared_delta() {
        for (extra_drops, expected_total) in [(0usize, 3usize), (1, 2), (2, 1)] {
            let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let shared = Shared::new_typed(DropCounter(std::sync::Arc::clone(&dropped)), TYPE_LIST);
            let weak = Shared::downgrade(&shared);
            let (owner_handle, worker_handles) = std::thread::spawn(move || {
                let guard = shared
                    .header()
                    .lock_exclusive_guard::<DropCounter>()
                    .expect("a unique handle grants the exclusive guard");
                let mut handles = Vec::new();
                for _ in 0..3 {
                    handles.push(shared.clone());
                }
                assert!(
                    !shared.header().is_promoted_for_test(),
                    "cross-thread clones under the write guard must update shared_delta without promotion"
                );
                assert_eq!(shared.strong_count(), 4);
                drop(guard);
                (shared, handles)
            })
            .join()
            .expect("worker joins");

            assert!(!owner_handle.header().is_promoted_for_test());
            assert_eq!(weak.strong_count(), 4);
            // Drop the owner's local handle: local_count reaches zero while
            // the shared_delta clones keep the payload live.
            drop(owner_handle);
            assert_eq!(weak.strong_count(), 3);
            let mut handles = worker_handles;
            for _ in 0..extra_drops {
                drop(handles.pop().expect("a worker clone handle remains"));
            }
            assert!(
                !handles[0].header().is_promoted_for_test(),
                "the header must stay owner-biased with a live shared_delta"
            );
            assert_eq!(weak.strong_count(), expected_total);
            assert_eq!(
                dropped.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "the payload stays alive while the signed total is positive"
            );

            // Owner-biased clone must accept a negative local half while the
            // signed total is positive (only overflow is an abort condition).
            let probe = handles[0].clone();
            assert_eq!(weak.strong_count(), expected_total + 1);
            drop(probe);
            assert_eq!(weak.strong_count(), expected_total);

            let upgraded = weak
                .upgrade()
                .expect("owner-biased weak upgrade must see the live shared_delta total");
            assert_eq!(weak.strong_count(), expected_total + 1);
            assert_eq!(upgraded.strong_count(), expected_total + 1);
            assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 0);
            drop(upgraded);
            assert_eq!(weak.strong_count(), expected_total);

            drop(handles);
            assert_eq!(weak.strong_count(), 0);
            assert_eq!(
                dropped.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the payload drops exactly once when the signed total reaches zero"
            );
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn failure_owner_borrow_is_rejected_while_cross_thread_alias_lives() {
        let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
        let holder = std::sync::Arc::new(shared);
        let producer = std::sync::Arc::clone(&holder);
        let alias = std::thread::spawn(move || (*producer).clone())
            .join()
            .expect("worker joins");
        let mut original = std::sync::Arc::try_unwrap(holder)
            .map_err(|_| ())
            .expect("the owner is the only Arc holder");
        let borrow = Shared::try_get_mut(&mut original);
        assert!(
            borrow.is_err(),
            "an owner-thread borrow must be rejected while a cross-thread alias lives"
        );
        assert_eq!(borrow.err(), Some(SharedBorrowError));
        drop(original);
        assert_eq!(alias.strong_count(), 1);
        drop(alias);
    }

    #[test]
    fn edge_cross_thread_alias_release_after_owner_drop_reclaims_payload_once() {
        for _ in 0..32 {
            let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let weak = {
                let shared =
                    Shared::new_typed(DropCounter(std::sync::Arc::clone(&dropped)), TYPE_HOST);
                let weak = Shared::downgrade(&shared);
                let holder = std::sync::Arc::new(shared);
                let producer = std::sync::Arc::clone(&holder);
                let alias = std::thread::spawn(move || (*producer).clone())
                    .join()
                    .expect("worker joins");
                let original = std::sync::Arc::try_unwrap(holder)
                    .map_err(|_| ())
                    .expect("the owner is the only Arc holder");
                drop(original);
                assert_eq!(alias.strong_count(), 1);
                std::thread::spawn(move || drop(alias))
                    .join()
                    .expect("releaser joins");
                weak
            };
            assert_eq!(
                dropped.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "cross-thread release after the owner dropped reclaims the payload once"
            );
            assert_eq!(weak.strong_count(), 0);
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn edge_dropping_last_handle_under_exclusive_guard_defers_payload_drop() {
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let shared = Shared::new_typed(DropCounter(std::sync::Arc::clone(&dropped)), TYPE_HOST);
        let weak = Shared::downgrade(&shared);
        // SAFETY: the weak handle keeps the header alive while the guard is
        // held, and the guard's generic parameter matches the allocation.
        let guard = unsafe {
            (*weak.header.as_ptr())
                .lock_exclusive_guard::<DropCounter>()
                .expect("the sole strong handle grants the exclusive guard")
        };
        drop(shared);
        assert_eq!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the payload must stay intact until the guard releases WRITER_BIT"
        );
        assert_eq!(weak.strong_count(), 0);
        drop(guard);
        assert_eq!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the deferred destroy must drop the payload exactly once"
        );
        assert_eq!(weak.strong_count(), 0);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn edge_dropping_foreign_token_handle_under_exclusive_guard_defers_payload_drop() {
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let shared = Shared::new_typed(DropCounter(std::sync::Arc::clone(&dropped)), TYPE_HOST);
        let weak = Shared::downgrade(&shared);
        let owner_dropped = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let holder = std::sync::Arc::new(shared);
            let producer = std::sync::Arc::clone(&holder);
            let from_worker = std::thread::spawn(move || (*producer).clone())
                .join()
                .expect("worker joins");
            let original = std::sync::Arc::try_unwrap(holder)
                .map_err(|_| ())
                .expect("the owner is the only Arc holder");
            drop(original);
            owner_dropped.store(1, std::sync::atomic::Ordering::SeqCst);
            // The worker holds the sole strong handle, created by the owner's
            // thread, so its guarded drop decrements shared_delta rather than
            // local_count and still reaches a zero signed total.
            std::thread::scope(|scope| {
                let weak_ref = &weak;
                let dropped_ref = &dropped;
                scope.spawn(move || {
                    // SAFETY: the weak handle keeps the header alive and the
                    // guard generic matches the allocation.
                    let guard = unsafe {
                        (*weak_ref.header.as_ptr())
                            .lock_exclusive_guard::<DropCounter>()
                            .expect("the sole strong handle grants the exclusive guard")
                    };
                    drop(from_worker);
                    assert_eq!(
                        dropped_ref.load(std::sync::atomic::Ordering::SeqCst),
                        0,
                        "the guarded foreign-token drop must defer the payload destroy"
                    );
                    drop(guard);
                });
            });
        }
        assert_eq!(owner_dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the deferred destroy drops the payload exactly once"
        );
        assert_eq!(weak.strong_count(), 0);
        assert!(weak.upgrade().is_none());
    }

    fn header_add_drop<T>(shared: &Shared<T>) {
        let header = shared.header();
        header.add_ref();
        assert!(!matches!(
            header.release_ref(),
            StrongRelease::DropPayload { .. } | StrongRelease::FreeHeader
        ));
    }
}
