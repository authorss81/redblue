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
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{fence, AtomicU32, AtomicU8, Ordering as AtomicOrdering};

/// The type identity recorded for a record's field storage.
pub const TYPE_RECORD: u16 = 1;
/// The type identity recorded for a heap-backed list's item storage.
pub const TYPE_LIST: u16 = 2;
/// A type identity for a host allocation that does not name a language type.
pub const TYPE_HOST: u16 = 0;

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
        }
    }

    /// The number of [`Shared`] handles keeping the payload alive.
    pub fn ref_count(&self) -> u32 {
        self.ref_count.load(AtomicOrdering::Acquire)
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

    /// A mutable borrow, if this is the only owner and no external weak exists.
    pub fn try_get_mut(this: &mut Self) -> Result<&mut T, SharedBorrowError> {
        let header = this.header();
        if header.ref_count() == 1 && header.weak_count.load(AtomicOrdering::Acquire) == 1 {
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
        let borrowable =
            header.ref_count() == 1 && header.weak_count.load(AtomicOrdering::Acquire) == 1;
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
            (*header).weak_count.fetch_add(1, AtomicOrdering::Relaxed);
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
            if (*header)
                .ref_count
                .compare_exchange(1, 0, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
                .is_err()
            {
                return Err(this);
            }
            let value = std::ptr::read(this.pointer.as_ptr());
            // The payload has moved out; release the implicit weak handle the
            // strong owner held. If no weak handle remains, free the header.
            if (*header).weak_count.fetch_sub(1, AtomicOrdering::Release) == 1 {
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
            let previous = (*header).ref_count.fetch_add(1, AtomicOrdering::Relaxed);
            if previous > u32::MAX / 2 {
                std::process::abort();
            }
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
            if (*header).ref_count.fetch_sub(1, AtomicOrdering::Release) == 1 {
                fence(AtomicOrdering::Acquire);
                std::ptr::drop_in_place(self.pointer.as_ptr());
                // Release the implicit weak handle the strong owner held. If no
                // external weak remains, this frees the whole allocation.
                if (*header).weak_count.fetch_sub(1, AtomicOrdering::Release) == 1 {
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
        let mut count = unsafe { (*header).ref_count.load(AtomicOrdering::Acquire) };
        loop {
            if count == 0 {
                return None;
            }
            if count > u32::MAX / 2 {
                std::process::abort();
            }
            match unsafe {
                (*header).ref_count.compare_exchange_weak(
                    count,
                    count + 1,
                    AtomicOrdering::Acquire,
                    AtomicOrdering::Acquire,
                )
            } {
                Ok(_) => {
                    return Some(Shared {
                        pointer: unsafe { NonNull::new_unchecked(value_of::<T>(header)) },
                        _owns: PhantomData,
                    });
                }
                Err(observed) => count = observed,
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
            (*self.header.as_ptr())
                .weak_count
                .fetch_add(1, AtomicOrdering::Relaxed);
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
            if (*self.header.as_ptr())
                .weak_count
                .fetch_sub(1, AtomicOrdering::Release)
                == 1
            {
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
