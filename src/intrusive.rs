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
use std::sync::atomic::{fence, AtomicU32, AtomicU8, AtomicUsize, Ordering as AtomicOrdering};

/// The type identity recorded for a record's field storage.
pub const TYPE_RECORD: u16 = 1;
/// The type identity recorded for a heap-backed list's item storage.
pub const TYPE_LIST: u16 = 2;
/// A type identity for a host allocation that does not name a language type.
pub const TYPE_HOST: u16 = 0;
/// The identity recorded for a language heap value (`CycleCell`).
pub const TYPE_CYCLE: u16 = 3;

/// The high bit of the owner word marks a promoted (shared) header. The next
/// bit marks that the owning thread is currently performing a local count
/// update; promotion waits for that bit to clear before doing atomic counts.
/// The remaining 30 bits hold the token of the thread that created the
/// allocation while it is still in local mode. Folding mode, handshake and
/// owner into one 32-bit word keeps the header at 16 bytes.
const OWNER_SHARED_BIT: u32 = 1 << 31;
const OWNER_INFLIGHT_BIT: u32 = 1 << 30;

/// Set in the strong count while one thread holds an exclusive in-place write
/// borrow of the payload. The low 31 bits are the reference count.
const WRITER_BIT: u32 = 1 << 31;
const COUNT_MASK: u32 = !WRITER_BIT;

/// How many tight spin iterations run before a waiting operation yields the
/// CPU. Waiting for promotion or an in-place writer is normally nanoseconds,
/// but a preempted holder must not turn a waiter into an unbounded busy loop.
const SPIN_YIELD_THRESHOLD: u32 = 64;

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
/// process-wide. Local-mode count updates do not touch this counter; the local
/// fast path still claims its in-flight handshake bit with one atomic swap,
/// which is a separate cost from a shared-mode count RMW.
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
        if assigned == 0 || assigned >= OWNER_INFLIGHT_BIT {
            // Thread tokens share the owner word with the mode/handshake bits;
            // no process can create a billion live threads in practice, and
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
///
/// This counter only records the count updates taken by promoted headers (the
/// shared branch). The local fast path avoids those shared count RMWs, though
/// it still claims its in-flight handshake bit with one atomic swap; see
/// `RcHeader::enter_local`.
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

/// The intrusive header stored immediately before every shared payload.
///
/// The layout is C-compatible and 16-byte aligned so the payload that follows
/// it keeps ordinary alignment. The `type_id`, `flags` and `mark` bytes are the
/// engine's own metadata; they are never read by ordinary value operations.
#[repr(C, align(16))]
pub struct RcHeader {
    ref_count: AtomicU32,
    weak_count: AtomicU32,
    type_id: u16,
    flags: AtomicU8,
    mark: AtomicU8,
    /// The owning thread token while local, with [`OWNER_SHARED_BIT`] marking
    /// promotion to shared atomic counting and [`OWNER_INFLIGHT_BIT`] marking a
    /// local in-progress count update. Packing mode, handshake and owner into
    /// one word lets the local fast path enter with a single swap.
    owner: AtomicU32,
}

/// Guard that clears the local in-flight bit on every exit path, including a
/// panic while a count is being updated. Without it a panicking local
/// operation would leave the bit set forever and wedge any promoter.
struct LocalSection<'a> {
    header: &'a RcHeader,
    token: u32,
}

impl Drop for LocalSection<'_> {
    #[inline]
    fn drop(&mut self) {
        // Only the owning thread writes the token while the in-flight bit is
        // set; promotion never modifies the word until the bit clears.
        self.header.owner.store(self.token, AtomicOrdering::Release);
    }
}

/// Guard that clears `WRITER_BIT` on every exit path, including a panic while
/// an in-place payload mutation runs. Without it a panicking mutation would
/// leave the write bit set forever and make every weak upgrade or shared count
/// operation spin indefinitely.
pub struct ExclusiveWriteGuard<'a> {
    header: &'a RcHeader,
}

impl Drop for ExclusiveWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.header.unlock_exclusive();
    }
}

impl RcHeader {
    /// A header for one owner and the implicit weak handle that owner holds.
    pub const fn new(type_id: u16) -> Self {
        Self {
            ref_count: AtomicU32::new(1),
            weak_count: AtomicU32::new(1),
            type_id,
            flags: AtomicU8::new(0),
            mark: AtomicU8::new(0),
            owner: AtomicU32::new(0),
        }
    }

    /// Binds a freshly created header to the current thread's local fast path.
    #[inline]
    fn bind_current_thread(&self) {
        self.owner
            .store(current_thread_token(), AtomicOrdering::Relaxed);
    }

    /// Promotes a local header to shared atomic counting.
    ///
    /// Promotion is idempotent and is performed at explicit Send boundaries
    /// (channel and parallel transfer) or the first time another thread touches
    /// the handle. After promotion every count operation is an atomic RMW.
    ///
    /// Promotion and the local fast path contend on the same owner word: the
    /// local path claims the in-flight bit with a swap, and promotion can only
    /// claim the shared bit while that bit is clear. That single-word handshake
    /// is the whole protocol, so neither side needs sequentially-consistent
    /// ordering or a second flag word. Waiting yields after a short spin so a
    /// descheduled holder cannot pin a core.
    #[inline]
    pub fn promote(&self) {
        let mut spins = 0u32;
        loop {
            let current = self.owner.load(AtomicOrdering::Acquire);
            if current & OWNER_SHARED_BIT != 0 {
                return;
            }
            if current & OWNER_INFLIGHT_BIT == 0
                && self
                    .owner
                    .compare_exchange_weak(
                        current,
                        current | OWNER_SHARED_BIT,
                        AtomicOrdering::AcqRel,
                        AtomicOrdering::Relaxed,
                    )
                    .is_ok()
            {
                PROMOTION_OPS.fetch_add(1, AtomicOrdering::Relaxed);
                return;
            }
            spin_wait(&mut spins);
        }
    }

    /// Enters the local fast path when this thread owns a still-local header.
    ///
    /// The relaxed probe keeps promoted or foreign-owned headers off the
    /// atomic swap entirely. When the probe sees this thread's token, an
    /// `Acquire` swap claims the in-flight bit. A concurrent promotion may win
    /// the owner word between probe and swap; the swap then sees the promoted
    /// state, restores it, and this operation falls back to the atomic path
    /// without touching a count. Otherwise promotion observes the in-flight bit
    /// and waits for the exit `Release` store that publishes the finished count
    /// update.
    #[inline]
    fn enter_local(&self) -> Option<LocalSection<'_>> {
        let token = current_thread_token();
        if self.owner.load(AtomicOrdering::Relaxed) != token {
            return None;
        }
        let previous = self
            .owner
            .swap(token | OWNER_INFLIGHT_BIT, AtomicOrdering::Acquire);
        if previous == token {
            return Some(LocalSection {
                header: self,
                token,
            });
        }
        // A concurrent promoter promoted the header first. Restore its state;
        // its acquire/release handshake is unaffected because this branch never
        // touched the reference counts.
        self.owner.store(previous, AtomicOrdering::Release);
        None
    }

    /// Promotes if needed and waits for an in-place writer to finish.
    #[inline]
    fn wait_shared_count(&self) -> u32 {
        self.promote();
        let mut spins = 0u32;
        loop {
            let raw = self.ref_count.load(AtomicOrdering::Acquire);
            if raw & WRITER_BIT == 0 {
                return raw;
            }
            spin_wait(&mut spins);
        }
    }

    #[inline]
    fn add_ref(&self) {
        if let Some(_local) = self.enter_local() {
            record_local_op();
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            let next = (raw & COUNT_MASK) + 1;
            if next > u32::MAX / 2 {
                std::process::abort();
            }
            self.ref_count
                .store((raw & WRITER_BIT) | next, AtomicOrdering::Relaxed);
        } else {
            self.promote();
            let mut spins = 0u32;
            loop {
                let raw = self.ref_count.load(AtomicOrdering::Acquire);
                if raw & WRITER_BIT != 0 {
                    spin_wait(&mut spins);
                    continue;
                }
                if raw > u32::MAX / 2 {
                    std::process::abort();
                }
                if self
                    .ref_count
                    .compare_exchange_weak(
                        raw,
                        raw + 1,
                        AtomicOrdering::Relaxed,
                        AtomicOrdering::Relaxed,
                    )
                    .is_ok()
                {
                    record_shared_op();
                    break;
                }
            }
        }
    }

    /// Releases one strong reference; returns true when the last owner went.
    #[inline]
    fn release_ref(&self) -> bool {
        if let Some(_local) = self.enter_local() {
            record_local_op();
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            let count = raw & COUNT_MASK;
            let next = count.saturating_sub(1);
            self.ref_count
                .store((raw & WRITER_BIT) | next, AtomicOrdering::Release);
            next == 0
        } else {
            self.promote();
            let mut spins = 0u32;
            loop {
                let raw = self.ref_count.load(AtomicOrdering::Acquire);
                if raw & WRITER_BIT != 0 {
                    spin_wait(&mut spins);
                    continue;
                }
                let count = raw & COUNT_MASK;
                let next = count.saturating_sub(1);
                if self
                    .ref_count
                    .compare_exchange_weak(
                        raw,
                        next,
                        AtomicOrdering::Release,
                        AtomicOrdering::Acquire,
                    )
                    .is_ok()
                {
                    record_shared_op();
                    if next == 0 {
                        fence(AtomicOrdering::Acquire);
                        return true;
                    }
                    return false;
                }
            }
        }
    }

    /// Claims the last strong count for `into_inner`, leaving zero on success.
    #[inline]
    fn take_unique(&self) -> bool {
        if let Some(_local) = self.enter_local() {
            record_local_op();
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            let unique = (raw & WRITER_BIT) == 0 && (raw & COUNT_MASK) == 1;
            if unique {
                self.ref_count.store(0, AtomicOrdering::Release);
            }
            unique
        } else {
            self.promote();
            let mut spins = 0u32;
            loop {
                let raw = self.ref_count.load(AtomicOrdering::Acquire);
                if raw != 1 {
                    return false;
                }
                if self
                    .ref_count
                    .compare_exchange(1, 0, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
                    .is_ok()
                {
                    record_shared_op();
                    return true;
                }
                spin_wait(&mut spins);
            }
        }
    }

    #[inline]
    fn add_weak(&self) {
        if let Some(_local) = self.enter_local() {
            record_local_op();
            let next = self.weak_count.load(AtomicOrdering::Relaxed) + 1;
            if next > u32::MAX / 2 {
                std::process::abort();
            }
            self.weak_count.store(next, AtomicOrdering::Relaxed);
        } else {
            self.promote();
            record_shared_op();
            self.weak_count.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// Releases one weak reference; returns true when the header should free.
    #[inline]
    fn release_weak(&self) -> bool {
        if let Some(_local) = self.enter_local() {
            record_local_op();
            let previous = self.weak_count.load(AtomicOrdering::Relaxed);
            let next = previous.saturating_sub(1);
            self.weak_count.store(next, AtomicOrdering::Release);
            next == 0
        } else {
            self.promote();
            record_shared_op();
            if self.weak_count.fetch_sub(1, AtomicOrdering::Release) == 1 {
                fence(AtomicOrdering::Acquire);
                true
            } else {
                false
            }
        }
    }

    /// Takes the exclusive in-place write bit when this header has exactly one
    /// strong owner and no external weak observers are mid-upgrade.
    #[inline]
    fn try_lock_exclusive(&self) -> bool {
        if let Some(_local) = self.enter_local() {
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            let unique = (raw & WRITER_BIT) == 0 && (raw & COUNT_MASK) == 1;
            if unique {
                self.ref_count
                    .store(1 | WRITER_BIT, AtomicOrdering::Relaxed);
                record_local_op();
            }
            return unique;
        }
        self.promote();
        let raw = self.ref_count.load(AtomicOrdering::Acquire);
        if raw != 1 {
            return false;
        }
        if self
            .ref_count
            .compare_exchange(
                1,
                1 | WRITER_BIT,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
        {
            record_shared_op();
            true
        } else {
            false
        }
    }

    /// Takes the exclusive write bit and returns a guard that releases it on
    /// drop, including during unwinding.
    #[inline]
    fn lock_exclusive_guard(&self) -> Option<ExclusiveWriteGuard<'_>> {
        if self.try_lock_exclusive() {
            Some(ExclusiveWriteGuard { header: self })
        } else {
            None
        }
    }

    /// Releases the exclusive write bit taken by [`RcHeader::try_lock_exclusive`].
    #[inline]
    fn unlock_exclusive(&self) {
        if let Some(_local) = self.enter_local() {
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            if raw & WRITER_BIT != 0 {
                self.ref_count
                    .store(raw & COUNT_MASK, AtomicOrdering::Release);
                record_local_op();
            }
            return;
        }
        self.promote();
        let mut spins = 0u32;
        loop {
            let raw = self.ref_count.load(AtomicOrdering::Acquire);
            if raw & WRITER_BIT == 0 {
                return;
            }
            if self
                .ref_count
                .compare_exchange(
                    raw,
                    raw & COUNT_MASK,
                    AtomicOrdering::Release,
                    AtomicOrdering::Relaxed,
                )
                .is_ok()
            {
                record_shared_op();
                return;
            }
            spin_wait(&mut spins);
        }
    }

    /// The number of [`Shared`] handles keeping the payload alive.
    pub fn ref_count(&self) -> u32 {
        if let Some(_local) = self.enter_local() {
            let raw = self.ref_count.load(AtomicOrdering::Relaxed);
            raw & COUNT_MASK
        } else {
            let raw = self.wait_shared_count();
            raw & COUNT_MASK
        }
    }

    /// The number of weak handles, including the implicit weak owned by the
    /// strong handles.
    pub fn weak_ref_count(&self) -> u32 {
        if let Some(_local) = self.enter_local() {
            self.weak_count.load(AtomicOrdering::Relaxed)
        } else {
            self.promote();
            self.weak_count.load(AtomicOrdering::Acquire)
        }
    }

    /// Whether exactly one [`Shared`] handle owns the payload.
    ///
    /// This is the zero-overhead reuse query: one atomic load from the header
    /// already in cache beside the data.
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
        if header.ref_count() == 1 && header.weak_ref_count() == 1 {
            // SAFETY: one strong handle and only its implicit weak handle, so
            // no other reference can observe the payload while this borrow
            // lives.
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
        let borrowable = header.ref_count() == 1 && header.weak_ref_count() == 1;
        if !borrowable {
            *this = Self::new_typed((**this).clone(), this.header().type_id());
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
        // SAFETY: the header is valid and owned by the last strong handle.
        unsafe {
            if (*header).release_ref() {
                std::ptr::drop_in_place(self.pointer.as_ptr());
                // Release the implicit weak handle the strong owner held. If no
                // external weak remains, this frees the whole allocation.
                if (*header).release_weak() {
                    let (layout, _) = allocation_layout::<T>();
                    alloc::dealloc(header as *mut u8, layout);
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
    pub fn upgrade(&self) -> Option<Shared<T>> {
        let header = self.header.as_ptr();
        // SAFETY: the weak handle keeps the header alive.
        let mut spins = 0u32;
        loop {
            if let Some(_local) = unsafe { (*header).enter_local() } {
                let raw = unsafe { (*header).ref_count.load(AtomicOrdering::Relaxed) };
                if raw & WRITER_BIT != 0 {
                    spin_wait(&mut spins);
                    continue;
                }
                let count = raw & COUNT_MASK;
                if count == 0 {
                    return None;
                }
                if count > u32::MAX / 2 {
                    std::process::abort();
                }
                record_local_op();
                unsafe {
                    (*header)
                        .ref_count
                        .store(count + 1, AtomicOrdering::Relaxed);
                    return Some(Shared {
                        pointer: NonNull::new_unchecked(value_of::<T>(header)),
                        _owns: PhantomData,
                    });
                }
            }
            break;
        }
        unsafe {
            (*header).promote();
        }
        spins = 0;
        loop {
            let raw = unsafe { (*header).ref_count.load(AtomicOrdering::Acquire) };
            if raw & WRITER_BIT != 0 {
                spin_wait(&mut spins);
                continue;
            }
            let count = raw & COUNT_MASK;
            if count == 0 {
                return None;
            }
            if count > u32::MAX / 2 {
                std::process::abort();
            }
            match unsafe {
                (*header).ref_count.compare_exchange_weak(
                    raw,
                    raw + 1,
                    AtomicOrdering::Acquire,
                    AtomicOrdering::Acquire,
                )
            } {
                Ok(_) => {
                    record_shared_op();
                    return Some(Shared {
                        pointer: unsafe { NonNull::new_unchecked(value_of::<T>(header)) },
                        _owns: PhantomData,
                    });
                }
                Err(_) => continue,
            }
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
        self.header().unlock_exclusive();
    }

    /// Takes the exclusive write lock and returns a guard that releases it on
    /// drop, including while unwinding a panic from an in-place mutation.
    pub fn try_lock_exclusive_guard(&self) -> Option<ExclusiveWriteGuard<'_>> {
        self.header().lock_exclusive_guard()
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
            if (*header).release_ref() {
                std::ptr::drop_in_place(self.pointer.as_ptr());
                if (*header).release_weak() {
                    let (layout, _) = allocation_layout::<T>();
                    alloc::dealloc(header as *mut u8, layout);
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
    pub fn upgrade(&self) -> Option<HeapRc<T>> {
        let header = self.header.as_ptr();
        // SAFETY: the weak handle keeps the header alive.
        let mut spins = 0u32;
        loop {
            if let Some(_local) = unsafe { (*header).enter_local() } {
                let raw = unsafe { (*header).ref_count.load(AtomicOrdering::Relaxed) };
                if raw & WRITER_BIT != 0 {
                    spin_wait(&mut spins);
                    continue;
                }
                let count = raw & COUNT_MASK;
                if count == 0 {
                    return None;
                }
                if count > u32::MAX / 2 {
                    std::process::abort();
                }
                record_local_op();
                unsafe {
                    (*header)
                        .ref_count
                        .store(count + 1, AtomicOrdering::Relaxed);
                    return Some(HeapRc {
                        pointer: NonNull::new_unchecked(value_of::<T>(header)),
                        _owns: PhantomData,
                    });
                }
            }
            break;
        }
        unsafe {
            (*header).promote();
        }
        spins = 0;
        loop {
            let raw = unsafe { (*header).ref_count.load(AtomicOrdering::Acquire) };
            if raw & WRITER_BIT != 0 {
                spin_wait(&mut spins);
                continue;
            }
            let count = raw & COUNT_MASK;
            if count == 0 {
                return None;
            }
            if count > u32::MAX / 2 {
                std::process::abort();
            }
            match unsafe {
                (*header).ref_count.compare_exchange_weak(
                    raw,
                    raw + 1,
                    AtomicOrdering::Acquire,
                    AtomicOrdering::Acquire,
                )
            } {
                Ok(_) => {
                    record_shared_op();
                    return Some(HeapRc {
                        pointer: unsafe { NonNull::new_unchecked(value_of::<T>(header)) },
                        _owns: PhantomData,
                    });
                }
                Err(_) => continue,
            }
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
            header.owner.load(AtomicOrdering::SeqCst) & OWNER_INFLIGHT_BIT,
            0,
            "an unwinding local section must release the inflight flag"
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
                        !header.release_ref(),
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
}
