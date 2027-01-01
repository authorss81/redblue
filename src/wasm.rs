//! The WebAssembly playground boundary.
//!
//! Redblue runs two ways from the same interpreter: as the native `rb` binary,
//! and — since this module existed — compiled to `wasm32-unknown-unknown` and
//! loaded by the page in `wasm/index.html`. Nothing here changes how a program
//! is parsed, analyzed or executed. It is the *output* boundary and the *host
//! call* boundary, and nothing else:
//!
//! - [`emit`] is the single point where a program's bytes leave the
//!   interpreter. Natively it writes to stdout, exactly as `println!` and
//!   `print!` did; with a capture open it appends to a buffer the host reads.
//!   Same bytes, same order, same line-buffering boundaries — the difference is
//!   which sink receives them.
//! - [`run_program`] is the whole pipeline with that capture open, so a caller
//!   gets a program's output and a rendered failure as values.
//! - The `rb_*` functions at the bottom are the exported C ABI. They are plain
//!   `extern "C"` over `wasm32-unknown-unknown`'s linear memory: no bindgen, no
//!   `wasm-bindgen`, no JavaScript toolchain. `wasm/redblue.js` is the glue that
//!   drives them, and `wasm/check-examples.js` is what proves the two pipelines
//!   agree.
//!
//! Everything compiles and is testable on the host. `tests/wasm_test.rs` walks
//! the ABI natively so a mistake in the pointer arithmetic fails in
//! `cargo test`, not in a browser.

use std::cell::Cell;
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::capability::{Capability, PathRefusal, Sandbox};

/// Whether program output is being collected instead of written to stdout.
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// Set when a run tried to [`emit`] past [`MAX_OUTPUT_BYTES`]. A run that
/// overflows is reported as a failure rather than silently losing the tail,
/// because a playground showing the first 4 MiB of an endless loop and calling
/// it a success would be lying about what the program did.
static OVERFLOW: AtomicBool = AtomicBool::new(false);

/// The buffer a capture collects into. A [`Mutex`] rather than a `RefCell`
/// because `say` runs on the interpreter thread, not the thread that opened the
/// capture, and on wasm there is only one thread anyway.
static CAPTURED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

thread_local! {
    /// Whether this thread is part of the run that owns the open capture.
    ///
    /// The capture itself is process-global because the program runs on an
    /// interpreter thread of its own, but *membership* is not: a logging call
    /// on an unrelated host thread must not append into a capture some other
    /// run has open. [`begin_capture`] sets this on the thread that starts the
    /// run, and `run_isolated` carries it into the interpreter thread it
    /// spawns.
    static IN_CAPTURE: Cell<bool> = const { Cell::new(false) };
}

/// The most output one run may produce, in bytes.
///
/// The playground hands its output to a host as an *address*, not a copy, so the
/// bytes behind that address have to stay put — see `HostBuffer`. That buffer
/// is allocated once and reused, which is what makes the address stable, and a
/// reused buffer has to have a size. This is it. A program past it is refused
/// with a message, on the same `Error::Limit` channel [`crate::interpreter::MAX_CALL_DEPTH`]
/// uses, so a Redblue program can `catch` it like any other limit.
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// The most rendered error text one run may leave for a host. An error carries a
/// source line and a caret under it, so this is generous for anything a person
/// wrote and tight enough that one enormous generated line cannot use it up.
///
/// Public because a host has to size its own buffer with it — that is what makes
/// [`rb_run_into`]'s length cells worth anything.
pub const MAX_ERROR_BYTES: usize = 64 * 1024;

/// Appended to text that did not fit its buffer, so a host sees that it is
/// looking at part of a message rather than all of it. The first bytes are the
/// ones that name the failure, so a truncated error is still useful.
const TRUNCATION_MARKER: &str = "\n[truncated: the message does not fit the buffer]";

fn output_buffer() -> MutexGuard<'static, Vec<u8>> {
    CAPTURED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Writes a program's output.
///
/// This is what `say` and `print` call, as a statement and as the builtins of
/// the same names. Natively it is a plain write to stdout with no trailing
/// newline of its own — `say` supplies the newline in the text it hands over —
/// so the byte stream is exactly what `println!`/`print!` were producing,
/// including when stdout flushes, because a [`Write::write_all`] of `"line\n"`
/// reaches a [`LineWriter`](std::io::LineWriter) in the same shape `println!`
/// did.
pub fn emit(text: &str) {
    // `print!` ignores write failures too, and a Redblue program must not be
    // able to abort the host process over a closed pipe.
    let _ = try_emit(text);
}

/// Whether program output is being collected instead of written to a stream.
///
/// The logging module needs this to keep its `stdout` destination inside the
/// capture a host opened, while still writing to the real descriptor when no
/// capture is open. It is scoped to the threads that belong to the run, not to
/// the process: another thread's open capture must not collect this thread's
/// records.
pub fn is_capturing() -> bool {
    capture_member() && CAPTURING.load(Ordering::Relaxed)
}

/// Whether this thread belongs to the run that has the capture open.
pub(crate) fn capture_member() -> bool {
    IN_CAPTURE.with(|member| member.get())
}

/// Carries [`capture_member`] into the interpreter thread a run spawns.
///
/// The program does not run on the thread that called [`begin_capture`], so
/// without this the interpreter thread would write its records and output to
/// the real stream instead of the capture.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn join_capture(member: bool) {
    IN_CAPTURE.with(|flag| flag.set(member));
}

/// Writes a program's output and reports a failed write.
///
/// [`emit`] is this function with the failure discarded, which is what `say`
/// and `print` have always done. A caller that must not lose a record — the
/// logging module — uses this instead, so a closed or unwritable stream reaches
/// the program as a catchable error rather than as output that vanished.
pub fn try_emit(text: &str) -> io::Result<()> {
    if is_capturing() {
        let mut buffer = output_buffer();
        if buffer.len().saturating_add(text.len()) > MAX_OUTPUT_BYTES {
            OVERFLOW.store(true, Ordering::SeqCst);
            return Ok(());
        }
        buffer.extend_from_slice(text.as_bytes());
        return Ok(());
    }
    std::io::stdout().write_all(text.as_bytes())
}

/// Serializes whole runs. There is one capture buffer and one program's output
/// goes in it, so two runs cannot overlap — on wasm there is one host thread
/// and the point is moot, but the module is also compiled natively where
/// `cargo test` runs its tests in parallel, and without this two of them would
/// divide one program's output between them. The lock is held across the run,
/// not around [`begin_capture`] and [`take_capture`] separately.
static RUN_LOCK: Mutex<()> = Mutex::new(());

/// The one lock every run, allocation and read of the ABI takes.
///
/// Not only `rb_run` and `run_program`. The *read* half has to be serialised
/// too, and it always was only half-serialised: `rb_run` held this while it
/// wrote both channels, and the accessors that hand out their addresses and
/// lengths held nothing, so two native tests could have one thread's `rb_run`
/// rewrite the bytes another thread was mid-way through reading. Every entry
/// point into the ABI now takes it, and the ones that copy ([`rb_read_output`],
/// [`rb_read_error`]) take it across the whole copy rather than across the
/// call that starts it.
fn run_lock() -> MutexGuard<'static, ()> {
    RUN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Starts a capture. The buffer is emptied first, so a capture never inherits
/// the previous one's bytes. Callers go through [`run_program`] or [`rb_run`],
/// which hold `RUN_LOCK`; reaching for these directly is only for a caller
/// that has serialised its own runs.
pub fn begin_capture() {
    output_buffer().clear();
    OVERFLOW.store(false, Ordering::SeqCst);
    CAPTURING.store(true, Ordering::SeqCst);
    IN_CAPTURE.with(|flag| flag.set(true));
}

/// Stops a capture and takes everything collected since [`begin_capture`].
fn take_capture() -> String {
    CAPTURING.store(false, Ordering::SeqCst);
    IN_CAPTURE.with(|flag| flag.set(false));
    let bytes = std::mem::take(&mut *output_buffer());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Puts the capture back the way it was found however this run ended — a clean
/// return, a failure, or a panic unwinding out of the interpreter.
///
/// Without it a panic leaves `CAPTURING` set, and every later run in the same
/// process would append to a capture nobody is reading, which is the one way a
/// panic can cost a host more than the run that caused it.
struct CaptureGuard;

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURING.store(false, Ordering::SeqCst);
        OVERFLOW.store(false, Ordering::SeqCst);
        IN_CAPTURE.with(|flag| flag.set(false));
    }
}

/// What one run produced: every byte it wrote, and the rendered failure if it
/// failed. They are independent. A program that printed three lines and then
/// divided by zero has three lines *and* a failure, and a host showing only the
/// message would look like a program that printed nothing at all.
struct RunOutcome {
    printed: String,
    failure: Option<String>,
}

/// Runs `source` through the whole pipeline with program output captured.
///
/// There is no third outcome: a Redblue program cannot panic its way out of
/// here. An unwind out of the interpreter is caught and reported like any other
/// failure, because the panic hook's stderr line is not something a page can
/// show and a module that trapped is a module that cannot run again.
fn run_outcome(source: &str) -> RunOutcome {
    begin_capture();
    let guard = CaptureGuard;

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::run_source_value(source)
    }));

    let printed = take_capture();
    let overflowed = OVERFLOW.load(Ordering::SeqCst);
    drop(guard);

    if overflowed {
        // The output collected so far is discarded rather than shown: a run that
        // passed the limit has no defined output, and showing its prefix would
        // claim the program had finished printing.
        //
        // The same limit, and deliberately the same sentence, as the one
        // `Vm::charge_output` raises for a program whose *buffered* `say` lines
        // passed it — see [`crate::interpreter::Vm::charge_output`]. Both builds
        // have to stop at the same number, and a program that flooded through
        // `print` rather than `say` should not read as a different failure for
        // having spelled it the other way.
        return RunOutcome {
            printed: String::new(),
            failure: Some(format!(
                "Output past the limit of {MAX_OUTPUT_BYTES} bytes: this program printed more \
                 than the interpreter will hold. Nothing is shown, because a program that wrote \
                 past the limit has no output to show."
            )),
        };
    }

    match outcome {
        Ok(Ok(_)) => RunOutcome {
            printed,
            failure: None,
        },
        Ok(Err(error)) => RunOutcome {
            printed,
            failure: Some(error.render(source, None)),
        },
        Err(panic) => RunOutcome {
            printed,
            failure: Some(format!(
                "The interpreter stopped unexpectedly: {}. This is a fault in Redblue itself, not \
                 something the program did.",
                panic_message(&panic)
            )),
        },
    }
}

/// The text of a caught panic, or a stand-in when the payload is not one.
///
/// `panic_any` can carry anything, so this cannot assume a `String`: a payload
/// it cannot read still has to produce a sentence the page can show.
fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = panic.downcast_ref::<String>() {
        return text.clone();
    }
    "no message".to_string()
}

/// Runs `source` through the whole pipeline — lexer, parser, analyzer, VM —
/// with program output captured, and returns the bytes.
///
/// On success the string is byte-for-byte what the native `rb` binary writes
/// for the same program. On failure it is the interpreter's rendered error, the
/// same `kind: message` plus source line and caret that `rb run` prints. The
/// output the program managed to write before failing is not in the string:
/// [`rb_run`] keeps that separately, because a caller asking "did this run
/// work" is not the same caller as a page showing the user what happened.
pub fn run_program(source: &str) -> Result<String, String> {
    let _run = run_lock();
    let outcome = run_outcome(source);
    match outcome.failure {
        Some(message) => Err(message),
        None => Ok(outcome.printed),
    }
}

/// The keyword list, newline-separated, as `rb keywords` prints it. Built once
/// and kept, because the exported accessor hands out a pointer into it.
static KEYWORD_LIST: OnceLock<String> = OnceLock::new();

fn keyword_list() -> &'static String {
    KEYWORD_LIST.get_or_init(|| {
        let mut out = String::new();
        for keyword in crate::lexer::Lexer::keywords() {
            out.push_str(keyword);
            out.push('\n');
        }
        out
    })
}

/// The crate version the playground page shows.
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// The keyword list, newline-separated, as `rb keywords` prints it.
pub fn keywords() -> String {
    keyword_list().clone()
}

// ---------------------------------------------------------------------------
// The exported C ABI
//
// Status codes, so a host never has to read the error buffer to find out
// whether it succeeded:
//
//   0   the program ran; the output channel holds what it wrote
//   1   the program failed; the error channel holds the rendered error
//  -1   the call itself was refused (null pointer, negative length, an
//       allocation past `MAX_SOURCE_BYTES`)
//
// Every accessor takes [`RUN_LOCK`](run_lock), so a read never overlaps the
// write of a run happening on another thread. Two ways to read a channel:
//
//   - `rb_read_output` / `rb_read_error` **copy** the bytes out under that lock
//     and return them. This is the one a host should use, and the one the
//     JavaScript in `wasm/redblue.js` uses, because the copy cannot be raced by
//     anything.
//   - `rb_output_ptr` / `rb_output_len` / `rb_error_ptr` / `rb_error_len` hand
//     out an address. Each channel owns one allocation, made at the first run
//     and reused by every run after, so an address stays valid — but only until
//     the next `rb_run`, and only for a host that is not running two at once.
//     Each call is serialised; the *pair* of calls, and the bytes between them,
//     cannot be.
// ---------------------------------------------------------------------------

/// One channel of host-visible bytes.
///
/// This exists because a pointer cannot be borrowed from a dropped guard. A
/// `Vec` behind a `Mutex` looks like it would do: `guard.as_ptr()` is an
/// address into an allocation the `static` still owns, so the bytes outlive the
/// guard — but nothing promises the allocation is still *there* when the host
/// reads, because the lock is released the moment the accessor returns and the
/// next writer can move or grow it. Handing out a pointer and then dropping the
/// only thing that could keep the memory put is exactly the mistake an FFI
/// boundary exists to prevent.
///
/// So the allocation is made once, at the first run, and never resized: the
/// bytes live in a `Box` behind a `&'static HostBuffer`, and every pointer this
/// channel hands out is derived from that one allocation rather than from any
/// temporary. `set` is the only writer, every caller of it holds the
/// [`run_lock`], and so does every reader — which is what lets this type be
/// `Sync` without an `unsafe impl`.
struct HostBuffer {
    /// The bytes themselves. A `Box`, so the allocation never moves and never
    /// grows — that is what makes [`Self::as_ptr`] a promise rather than a
    /// snapshot. It is reached through `&self` because a host holds `&'static
    /// HostBuffer`; the writes are guarded by the [`run_lock`], which is what
    /// lets this type be `Sync` without an `unsafe impl`.
    bytes: Box<[u8]>,
    used: AtomicUsize,
}

impl HostBuffer {
    /// A channel of `capacity` bytes, allocated on first use.
    fn new(capacity: usize) -> Self {
        // Every capacity below is larger than the truncation marker, so a
        // truncated message still ends with the marker rather than half of one.
        assert!(
            capacity > TRUNCATION_MARKER.len(),
            "a host buffer must have room for its own truncation marker"
        );
        HostBuffer {
            bytes: vec![0u8; capacity].into_boxed_slice(),
            used: AtomicUsize::new(0),
        }
    }

    /// Copies `text` in, replacing whatever was there, and reports whether every
    /// byte fitted.
    ///
    /// Truncation is only ever visible, never silent: what did not fit is
    /// replaced by [`TRUNCATION_MARKER`], so a host showing the text is showing
    /// a message that says it is a fragment. Program *output* cannot get here
    /// truncated — [`emit`] refuses to collect past [`MAX_OUTPUT_BYTES`] and
    /// [`run_outcome`] turns that into a failure — so this matters for a
    /// rendered error, whose source line can be any length a file can hold.
    fn set(&self, text: &str) -> bool {
        let source = text.as_bytes();
        let complete = source.len() <= self.bytes.len();
        let written = if complete {
            source.len()
        } else {
            self.bytes.len() - TRUNCATION_MARKER.len()
        };

        // SAFETY: every caller of `set` holds the `run_lock`, so no other thread
        // is writing or reading these bytes at this moment. `written + marker`
        // is at most `bytes.len()`, because `written` is only the short side
        // when `bytes.len() - TRUNCATION_MARKER.len()`, and the `assert!` in
        // `new` is what makes that subtraction well defined.
        unsafe {
            let target = self.bytes.as_ptr().cast_mut();
            std::ptr::copy_nonoverlapping(source.as_ptr(), target, written);
            if !complete {
                std::ptr::copy_nonoverlapping(
                    TRUNCATION_MARKER.as_ptr(),
                    target.add(written),
                    TRUNCATION_MARKER.len(),
                );
            }
        }
        self.used.store(
            written + usize::from(!complete) * TRUNCATION_MARKER.len(),
            Ordering::SeqCst,
        );

        complete
    }

    /// Where this channel's bytes begin.
    ///
    /// Always the same address for the life of the process, and never null: the
    /// buffer is allocated at its full size on first use, so a host that reads
    /// the pointer before the first run gets a usable address rather than a
    /// dangling one.
    fn as_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }

    /// How many bytes are in it, as the `i32` the ABI speaks.
    fn len_i32(&self) -> i32 {
        // A host reads this many bytes from `as_ptr`, so a value that wrapped
        // negative on the way out of a `usize` would send it off the front of
        // the buffer. The buffers are far below `i32::MAX` and this clamp is
        // what says so rather than trusting it.
        i32::try_from(self.used.load(Ordering::SeqCst)).unwrap_or(i32::MAX)
    }

    /// Copies the live bytes into `dest` and reports how many were copied, as
    /// the `i32` the ABI speaks.
    ///
    /// A `cap` below zero asks only how long the channel is and writes nothing,
    /// which is how a host sizes a read without having to guess at
    /// [`MAX_OUTPUT_BYTES`] — the same way `fstat` answers a size query. Any
    /// other `cap` copies `min(cap, len)` bytes.
    ///
    /// # Safety
    ///
    /// `dest` must point at `cap` writable bytes when `cap` is not negative.
    /// Every caller is a host, and holding the [`run_lock`] across this call is
    /// what makes the copy something other than a read of memory another
    /// thread's `rb_run` is writing.
    unsafe fn copy_out(&self, dest: *mut u8, cap: i32) -> i32 {
        let len = self.len_i32();
        if cap < 0 {
            return len;
        }
        let count = cap.min(len);
        if count > 0 {
            // SAFETY: `dest` has `cap` writable bytes by the contract above, and
            // `count <= cap`; `self.bytes` holds at least `len >= count` live
            // bytes, and no thread is touching them under the lock.
            std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), dest, count as usize);
        }
        count
    }
}

static HOST_OUTPUT: OnceLock<HostBuffer> = OnceLock::new();
static HOST_ERROR: OnceLock<HostBuffer> = OnceLock::new();

fn host_output() -> &'static HostBuffer {
    HOST_OUTPUT.get_or_init(|| HostBuffer::new(MAX_OUTPUT_BYTES))
}

fn host_error() -> &'static HostBuffer {
    HOST_ERROR.get_or_init(|| HostBuffer::new(MAX_ERROR_BYTES))
}

/// The most bytes one `rb_alloc` may reserve: a source program, or the scratch
/// buffer a host copies a channel out into.
///
/// The length crossing the ABI is an `i32`, so a host could ask for close to
/// two gigabytes in a single call — and get them, because there was nothing to
/// refuse it. One call would then have exhausted the module's memory, or the
/// host process's, before the host wrote a byte.
///
/// The size is [`MAX_OUTPUT_BYTES`] for a reason rather than by accident: a host
/// reading a *full* output channel into a buffer it asked the module for needs
/// room for [`MAX_OUTPUT_BYTES`] bytes, and a bound smaller than the channel
/// would make the biggest legal run unreadable through the sanctioned path. It
/// is far past any program a person writes into a page's editor, and what is
/// left is a number a host can print. Exceeding it is a null from [`rb_alloc`]
/// with the reason in the error channel, not an abort.
pub const MAX_SOURCE_BYTES: usize = MAX_OUTPUT_BYTES;

/// The buffers a host writes source into between [`rb_alloc`] and [`rb_run`].
///
/// An arena rather than one reused `Vec`, and the difference is the whole
/// point: one buffer cannot keep a pointer valid, because the next `rb_alloc`
/// that needs more room moves the allocation and the host's first pointer then
/// aims at freed memory. Appending instead leaves every live allocation exactly
/// where it was, so a pointer stays valid until the host releases that
/// allocation itself.
#[derive(Default)]
struct HostInput {
    /// Every allocation ever made, live or released. Nothing is ever removed,
    /// so an index into it always names the same memory.
    arena: Vec<Box<[u8]>>,
    /// Indices of released allocations, reusable by a later [`rb_alloc`].
    free: Vec<usize>,
}

static HOST_INPUT: Mutex<Option<HostInput>> = Mutex::new(None);

fn host_input() -> MutexGuard<'static, Option<HostInput>> {
    HOST_INPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl HostInput {
    /// Reserves `len` zeroed bytes for a host to write into and returns where,
    /// or `None` for a length past [`MAX_SOURCE_BYTES`].
    ///
    /// The bound is checked *before* anything is allocated, which is the whole
    /// of it: a check after `vec![0u8; len]` has already spent the memory the
    /// check exists to refuse.
    fn reserve(&mut self, len: usize) -> Option<*mut u8> {
        if len > MAX_SOURCE_BYTES {
            return None;
        }
        if len == 0 {
            // Nothing to reserve, so nowhere to put it and nothing to release.
            // An arena entry for it would be actively wrong: a `Box<[u8]>` of
            // no bytes has a dangling address, and two of them have the *same*
            // dangling address, so one pointer would name two allocations and
            // `rb_release` could not say which one it was given.
            return Some(std::ptr::NonNull::<u8>::dangling().as_ptr());
        }
        // A released buffer big enough is reused rather than replaced: there is
        // nowhere to give the memory back to, and a host that runs a thousand
        // programs must not grow the arena a thousand times.
        let index = match self
            .free
            .iter()
            .position(|&index| self.arena[index].len() >= len)
        {
            Some(at) => self.free.remove(at),
            None => {
                self.arena.push(vec![0u8; len].into_boxed_slice());
                self.arena.len() - 1
            }
        };

        let buffer = &mut self.arena[index];
        // Zeroed rather than whatever the last program left in it, so a host
        // that writes fewer bytes than it reserved hands over a source it
        // padded rather than one carrying the tail of the previous program.
        buffer[..len].fill(0);
        Some(buffer.as_mut_ptr())
    }

    /// Gives the allocation at `ptr` back for reuse. Reports whether there was
    /// one to release.
    ///
    /// By pointer, not by "the most recent one". A most-recent-only release
    /// cannot free a host's first buffer once it has made a second, and
    /// releasing the same one twice has to be told apart from releasing two —
    /// which a `last` index cannot do once it is overwritten. Matching on the
    /// address the host was handed makes both the second release and the
    /// out-of-order release ordinary.
    fn release(&mut self, ptr: *const u8) -> bool {
        let Some(index) = self
            .arena
            .iter()
            .position(|buffer| std::ptr::eq(buffer.as_ptr(), ptr))
        else {
            return false;
        };
        if self.free.contains(&index) {
            return false;
        }
        self.free.push(index);
        true
    }
}

/// Reserves `len` bytes for the host to write a source program into, and
/// returns where to write them. Returns null for a negative length and for a
/// length past [`MAX_SOURCE_BYTES`], and a refusal leaves the reason in the
/// error channel where the host already knows how to read it.
///
/// The pointer stays valid until the host releases *it*, by passing the same
/// pointer back to [`rb_release`], however many programs it runs and however
/// many other allocations it makes in between: the arena moves nothing, and any
/// allocation is freed on its own terms rather than the most recent one's.
#[no_mangle]
pub extern "C" fn rb_alloc(len: i32) -> *mut u8 {
    if len < 0 {
        return std::ptr::null_mut();
    }
    let _run = run_lock();
    let allocated = host_input()
        .get_or_insert_with(HostInput::default)
        .reserve(len as usize);
    match allocated {
        Some(pointer) => pointer,
        None => {
            host_error().set(&format!(
                "The playground will not hold a source of {len} bytes: its limit is \
                 {MAX_SOURCE_BYTES}. Split the program, or write it to a file and run it with \
                 the native `rb`."
            ));
            std::ptr::null_mut()
        }
    }
}

/// Releases the buffer at `ptr`, which must be one [`rb_alloc`] returned and not
/// already released. Returns `0`, or `-1` for a null pointer and for a pointer
/// that names no live allocation — including one released already, so a double
/// release is told apart from two releases.
///
/// A zero-length reservation holds nothing, is never given an arena slot, and
/// so has nothing to release: `rb_alloc(0)` gives a non-null pointer that
/// `rb_run` reads no bytes from, and `rb_release` on it answers `-1`.
///
/// The length of the allocation is not needed and is not taken: a host has the
/// address, and an address is what has to be matched.
#[no_mangle]
pub extern "C" fn rb_release(ptr: *const u8) -> i32 {
    if ptr.is_null() {
        return -1;
    }
    let _run = run_lock();
    match host_input()
        .as_mut()
        .map(|input| input.release(ptr))
        .unwrap_or(false)
    {
        true => 0,
        false => -1,
    }
}

/// Runs the `len` bytes at `ptr` and returns a status code. See the status
/// table above.
///
/// # Safety
///
/// `ptr` must point at `len` initialised bytes that stay valid for the length
/// of the call — which, from a host, means bytes written through a pointer
/// [`rb_alloc`] returned, since those stay valid until [`rb_release`] them and
/// [`rb_alloc`] never moves one. This is `unsafe` because Rust cannot check
/// it, which is what every FFI entry point is; it is not a hazard to the
/// interpreter, which copies the slice out before running anything.
#[no_mangle]
pub unsafe extern "C" fn rb_run(ptr: *const u8, len: i32) -> i32 {
    if len < 0 {
        return -1;
    }
    if len > 0 && ptr.is_null() {
        return -1;
    }

    let _run = run_lock();
    unsafe { write_channels(ptr, len) }
}

/// Where the last run's output begins. The address is stable for the life of
/// the module; only the bytes behind it change, and the next `rb_run` changes
/// them.
///
/// Serialised against every other entry point by the `run_lock`, so a read
/// never *overlaps* a write — but the address a host holds across its own
/// `rb_output_len` call, and the bytes it reads through them, can still be
/// another run's by the time it gets there. [`rb_read_output`] copies instead
/// and is what a host should reach for; this is the zero-copy path, for a host
/// that is not running two runs at once.
#[no_mangle]
pub extern "C" fn rb_output_ptr() -> *const u8 {
    let _run = run_lock();
    host_output().as_ptr()
}

/// How many bytes of output the last run produced.
#[no_mangle]
pub extern "C" fn rb_output_len() -> i32 {
    let _run = run_lock();
    host_output().len_i32()
}

/// Where the last run's error message begins. The address is stable for the life
/// of the module; only the bytes behind it change. Read it through
/// [`rb_read_error`] rather than here if the host can run two programs at once;
/// see [`rb_output_ptr`].
#[no_mangle]
pub extern "C" fn rb_error_ptr() -> *const u8 {
    let _run = run_lock();
    host_error().as_ptr()
}

/// How many bytes of error message the last run produced.
#[no_mangle]
pub extern "C" fn rb_error_len() -> i32 {
    let _run = run_lock();
    host_error().len_i32()
}

/// Copies the last run's output into `dest` and returns how many bytes went,
/// under a lock held across the whole copy.
///
/// A negative `cap` asks only how many bytes there are and writes nothing, so a
/// host can size a read without guessing at [`MAX_OUTPUT_BYTES`]. Returns `-1`
/// for a null `dest` with a non-negative `cap`, which is the one way the copy
/// cannot be made.
///
/// The copy is whole: what comes out is one run's bytes, never a mixture of
/// two, because no write can happen while the lock is held. What it cannot
/// promise is that it is *this host's* run — the read is a second acquisition of
/// the lock after [`rb_run`] released it, and another host's run can be
/// scheduled in between. A host that runs one program at a time has no such
/// neighbour; one that does not wants [`rb_run_into`], which is the run and the
/// copy under one lock and so has no second moment in it.
///
/// # Safety
///
/// `dest` must point at `cap` writable bytes when `cap` is not negative.
#[no_mangle]
pub unsafe extern "C" fn rb_read_output(dest: *mut u8, cap: i32) -> i32 {
    if cap >= 0 && dest.is_null() {
        return -1;
    }
    let _run = run_lock();
    host_output().copy_out(dest, cap)
}

/// Copies the last run's error message into `dest` and returns how many bytes
/// went, under a lock held across the whole copy. A negative `cap` asks for the
/// length only. See [`rb_read_output`] for what this does and does not promise.
///
/// # Safety
///
/// `dest` must point at `cap` writable bytes when `cap` is not negative.
#[no_mangle]
pub unsafe extern "C" fn rb_read_error(dest: *mut u8, cap: i32) -> i32 {
    if cap >= 0 && dest.is_null() {
        return -1;
    }
    let _run = run_lock();
    host_error().copy_out(dest, cap)
}

/// Runs the program *and* copies both channels out, all under one lock.
///
/// The run-and-read form in one call, and the reason it exists is a schedule:
/// [`rb_run`] then [`rb_read_output`] is two acquisitions of `run_lock`, and
/// another host's run landing between them means the host reads bytes that are
/// not its own. Two native threads doing exactly that was not a theoretical
/// worry — it is what
/// `edge_the_output_is_copied_out_under_the_lock_rather_than_read_through_a_pointer`
/// does, and it failed. Here there is no second moment for anything to land in.
///
/// `output_len` and `error_len` are in/out cells: the capacity in, the number of
/// bytes written out. A cell too small gets a short copy and the full length,
/// so the shortfall is something the host can see rather than something it has
/// to guess at. A null buffer with a capacity of zero is "do not copy this
/// one", which is how a host that only wants the error reads only the error.
///
/// Returns the status [`rb_run`] returns: `0` ran, `1` failed, `-1` refused.
///
/// # Safety
///
/// `ptr` must point at `len` initialised bytes (see [`rb_run`]); `output` and
/// `error` must each point at `*output_len` and `*error_len` writable bytes
/// respectively, or be null with their cell zero.
#[no_mangle]
pub unsafe extern "C" fn rb_run_into(
    ptr: *const u8,
    len: i32,
    output: *mut u8,
    output_len: *mut i32,
    error: *mut u8,
    error_len: *mut i32,
) -> i32 {
    if len < 0 || (len > 0 && ptr.is_null()) {
        return -1;
    }
    if (output.is_null() && !output_len.is_null() && unsafe { *output_len } != 0)
        || (error.is_null() && !error_len.is_null() && unsafe { *error_len } != 0)
    {
        return -1;
    }

    let _run = run_lock();
    let status = unsafe { write_channels(ptr, len) };

    if !output_len.is_null() {
        unsafe { *output_len = host_output().copy_out(output, *output_len) };
    }
    if !error_len.is_null() {
        unsafe { *error_len = host_error().copy_out(error, *error_len) };
    }
    status
}

/// The body of [`rb_run`]: write whatever the program produced into both host
/// channels and report whether it worked. The caller holds [`run_lock`].
///
/// Split out because [`rb_run_into`] does the same thing and then copies, and
/// two copies of this would be two chances to disagree.
unsafe fn write_channels(ptr: *const u8, len: i32) -> i32 {
    let slice = if len == 0 {
        &[][..]
    } else {
        // The host wrote these bytes through `rb_alloc` moments ago, and the
        // arena keeps them where they were. The borrow cannot be checked, which
        // is what `rb_run`'s safety contract is.
        std::slice::from_raw_parts(ptr, len as usize)
    };
    let source = match std::str::from_utf8(slice) {
        Ok(text) => text.to_owned(),
        Err(error) => {
            let message = format!("Source is not valid UTF-8 at byte {}", error.valid_up_to());
            host_error().set(&message);
            host_output().set("");
            return 1;
        }
    };

    let outcome = run_outcome(&source);

    // Both channels are written, always. Whatever the program printed before it
    // failed is still worth showing, and a host that found the output buffer
    // empty beside a message would read that as "this program printed nothing",
    // which is a different claim from "this program printed nothing I kept".
    //
    // `set` cannot report truncation here, and there is nothing for it to
    // report: this channel is allocated at exactly `MAX_OUTPUT_BYTES`, `emit`
    // refuses to collect past that many bytes, and `run_outcome` has already
    // turned an overflowing run into a failure with its bytes discarded. So the
    // two capacities are one number by construction, and a second overflow
    // message here would be a second wording for a case that cannot be reached
    // — a guard nobody can rely on is worse than none. Asserted, so every
    // `cargo test` run checks the invariant that makes it true.
    let complete = host_output().set(&outcome.printed);
    debug_assert!(
        complete,
        "captured output cannot exceed MAX_OUTPUT_BYTES: emit refuses to collect past it"
    );
    let failure = outcome.failure.unwrap_or_default();
    // A rendered error *can* be longer than its buffer — the source line it
    // quotes is any length a file can hold — and `set` says so by ending the
    // text with the truncation marker rather than by failing the run.
    host_error().set(&failure);

    // 0 for a run that worked, 1 for one that did not — and the error buffer
    // carries the difference, so an empty message is the success case.
    i32::from(!failure.is_empty())
}

/// The version string the page displays, by the same pointer-and-length pair as
/// every other byte the host reads. A `&'static str`, so the address is as
/// stable as the ones above.
#[no_mangle]
pub extern "C" fn rb_version_ptr() -> *const u8 {
    env!("CARGO_PKG_VERSION").as_ptr()
}

/// The byte length of [`rb_version_ptr`].
#[no_mangle]
pub extern "C" fn rb_version_len() -> i32 {
    i32::try_from(env!("CARGO_PKG_VERSION").len()).unwrap_or(i32::MAX)
}

/// The keyword list, by the same pair, out of a `OnceLock` that is never
/// replaced — so the address a host holds stays readable.
#[no_mangle]
pub extern "C" fn rb_keywords_ptr() -> *const u8 {
    keyword_list().as_ptr()
}

/// The byte length of [`rb_keywords_ptr`].
#[no_mangle]
pub extern "C" fn rb_keywords_len() -> i32 {
    i32::try_from(keyword_list().len()).unwrap_or(i32::MAX)
}

/// Records the host's wall clock, in seconds since the Unix epoch, so that
/// `time.now()` has something to read. `wasm32-unknown-unknown` has no clock of
/// its own and `SystemTime::now()` panics there, which would abort the module
/// rather than fail one run, so a playground that wants `time` calls this first
/// with `Date.now() / 1000`.
///
/// A negative, non-finite or out-of-range value is recorded as "no clock",
/// which is what `time.now()` then reports — the same answer a host that never
/// called this gets. It is not an error: the clock is not a parameter to a
/// program, and refusing it would give the host a failure mode it cannot cause
/// on purpose.
#[no_mangle]
pub extern "C" fn rb_set_clock(seconds: f64) {
    #[cfg(target_arch = "wasm32")]
    crate::runtime::set_host_clock(seconds);
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Natively `time.now()` reads the system clock and ignores this. The
        // export exists in both builds so one set of bindings drives both.
        let _ = seconds;
    }
}

// ---------------------------------------------------------------------------
// Structured WASI 0.2 host adapters
//
// The playground ABI above is the bare transport: pointers, lengths, and two
// output channels. A host that wants to expose operating-system capabilities
// to a component — stdio, clocks, and the filesystem — needs the same shape
// WASI 0.2 gives those calls: an explicit linear-memory window, a capability
// check, and an error code a host can switch on rather than parse.
//
// These adapters are deliberately not another filesystem or another runtime.
// `HostStdio` moves bytes between host buffers and guest memory; `HostClock`
// converts one host-supplied wall time into the canonical `datetime` record
// and a monotonic counter into a WASI `instant`; `HostFs` sends reads and
// writes through [`crate::vfs`] (so native and wasm agree) after checking the
// explicit [`Sandbox`] it was built with. Every one returns `Result<_, WasmError>`
// with named variants and a `wasi_code` spelling, and none of them panics on a
// guest-supplied offset or length.
//
// The adapters themselves are also a host-side Rust library API: they borrow a
// linear-memory window and carry a capability set. A host that only sees the
// module's wasm exports drives the same adapters through the `rb_wasi_*` shim
// set below — one process-global [`WasiHost`] behind the [`run_lock`], with
// stdio, clock, filesystem and capability calls that take plain pointers and
// lengths. The version handshake ([`rb_wasi_version_ptr`] /
// [`rb_wasi_version_len`]) and the error bridge ([`rb_bridge_error`]) are part
// of the same exported surface.
// ---------------------------------------------------------------------------

/// The WASI version these structured host bindings implement.
pub const WASI_VERSION: &str = "wasi@0.2.0";

/// The largest single slice one structured binding will accept from guest
/// memory. The ABI takes lengths as `u32`, so a host could otherwise ask the
/// module to inspect a range near 4 GiB; the same bound as the playground's
/// captured output keeps every copy inside the limit the module already
/// enforces.
pub const MAX_HOST_SLICE_BYTES: usize = MAX_OUTPUT_BYTES;

/// The canonical ABI byte width of a WASI 0.2 `datetime` record.
///
/// `record datetime { seconds: u64, nanoseconds: u32 }` aligns to 8 bytes, so
/// the layout is `seconds` at 0..8, `nanoseconds` at 8..12, and four zero
/// padding bytes at 12..16.
pub const WALL_CLOCK_BYTES: usize = 16;

/// A structured failure from a WASI 0.2 host binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmError {
    /// A guest length was above [`MAX_HOST_SLICE_BYTES`].
    BufferTooLarge { length: usize, limit: usize },
    /// One stream's captured bytes would have exceeded [`MAX_OUTPUT_BYTES`].
    OutputTooLarge { length: usize, limit: usize },
    /// A host file was larger than [`MAX_HOST_SLICE_BYTES`].
    ///
    /// `length` is at least the limit: the bounded read stops one byte past
    /// the limit so the host never allocates the whole file to find out.
    FileTooLarge { length: usize, limit: usize },
    /// A guest `(offset, length)` range does not lie inside linear memory.
    MemoryOutOfBounds {
        offset: usize,
        length: usize,
        memory_len: usize,
    },
    /// Adding a guest offset and length overflowed `usize`.
    OffsetOverflow { offset: usize, length: usize },
    /// A guest buffer was inside memory but too small for the answer.
    ///
    /// When the answer is a file larger than `capacity`, `needed` is the one
    /// byte past the capacity the bounded read had to see (`capacity + 1`), not
    /// the file's full size — the adapter refuses without ever allocating the
    /// whole file.
    BufferTooSmall { capacity: usize, needed: usize },
    /// The explicit sandbox did not grant the required capability.
    CapabilityDenied {
        capability: Capability,
        call: &'static str,
        path: String,
    },
    /// A scoped grant refused the path's spelling or resolution even though
    /// the capability itself may be held (for example, a `..` segment).
    PathRefused {
        call: &'static str,
        path: String,
        reason: String,
    },
    /// A host-supplied wall clock was not a finite, non-negative instant.
    InvalidClock { reason: &'static str },
    /// No wall clock has been supplied by the host.
    NoClock,
    /// Monotonic clock arithmetic overflowed its `u64` nanosecond counter.
    ClockOverflow,
    /// The underlying host filesystem or stream failed.
    Io(String),
}

impl WasmError {
    /// The WASI 0.2 `error-code` spelling a host can switch on.
    ///
    /// The mapping is total and stable, and every spelling is a real variant of
    /// the `wasi:filesystem/types` `error-code` enum — a host switching on the
    /// standard names recognizes all of them. Address faults and short buffers
    /// are `invalid`, a file past the host limit is `file-too-large`, length and
    /// arithmetic overflows are `overflow`, a denied capability is `access`, and
    /// I/O or a missing clock is `io`.
    pub fn wasi_code(&self) -> &'static str {
        match self {
            WasmError::BufferTooLarge { .. }
            | WasmError::OutputTooLarge { .. }
            | WasmError::OffsetOverflow { .. }
            | WasmError::ClockOverflow => "overflow",
            WasmError::FileTooLarge { .. } => "file-too-large",
            WasmError::MemoryOutOfBounds { .. }
            | WasmError::BufferTooSmall { .. }
            | WasmError::InvalidClock { .. } => "invalid",
            WasmError::CapabilityDenied { .. } | WasmError::PathRefused { .. } => "access",
            WasmError::NoClock | WasmError::Io(_) => "io",
        }
    }
}

impl fmt::Display for WasmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WasmError::BufferTooLarge { length, limit } => write!(
                formatter,
                "buffer length {length} exceeds the WASI host limit of {limit} bytes"
            ),
            WasmError::OutputTooLarge { length, limit } => write!(
                formatter,
                "captured output length {length} exceeds the WASI host limit of {limit} bytes"
            ),
            WasmError::FileTooLarge { length, limit } => write!(
                formatter,
                "host file is larger than the WASI host limit of {limit} bytes (read at least {length})"
            ),
            WasmError::MemoryOutOfBounds {
                offset,
                length,
                memory_len,
            } => {
                let end = offset.saturating_add(*length);
                write!(
                    formatter,
                    "guest memory range {offset}..{end} is outside the {memory_len}-byte linear memory"
                )
            }
            WasmError::OffsetOverflow { offset, length } => write!(
                formatter,
                "guest memory offset {offset} plus length {length} overflows the address space"
            ),
            WasmError::BufferTooSmall { capacity, needed } => write!(
                formatter,
                "guest buffer holds {capacity} bytes but the answer needs at least {needed}"
            ),
            WasmError::CapabilityDenied {
                capability,
                call,
                path,
            } => write!(
                formatter,
                "PermissionError: {call} cannot access '{path}': requires the \"{}\" capability; run with {}",
                capability.name(),
                capability.flag()
            ),
            WasmError::PathRefused { reason, .. } => write!(formatter, "{reason}"),
            WasmError::InvalidClock { reason } => {
                write!(formatter, "wall clock value is not valid: {reason}")
            }
            WasmError::NoClock => {
                write!(formatter, "the host has not supplied a wall clock")
            }
            WasmError::ClockOverflow => {
                write!(formatter, "the host monotonic clock would overflow")
            }
            WasmError::Io(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for WasmError {}

/// A bounds-checked window onto a module's linear memory for one host call.
///
/// Every structured binding takes one of these rather than a raw pointer, so
/// the offset and length checks happen in one place before any byte is read or
/// written. A zero-length slice is legal at any offset up to and including the
/// end of memory, and is refused past the end — the same boundary a Rust slice
/// has.
#[derive(Debug)]
pub struct HostMemory<'a> {
    bytes: &'a mut [u8],
}

impl<'a> HostMemory<'a> {
    /// Wraps the guest's linear memory for the duration of a host call.
    pub fn new(bytes: &'a mut [u8]) -> Self {
        Self { bytes }
    }

    /// How many bytes of linear memory this window covers.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether this window is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn checked_range(&self, offset: u32, length: u32) -> Result<std::ops::Range<usize>, WasmError> {
        let offset = offset as usize;
        let length = length as usize;
        if length > MAX_HOST_SLICE_BYTES {
            return Err(WasmError::BufferTooLarge {
                length,
                limit: MAX_HOST_SLICE_BYTES,
            });
        }
        let end = offset
            .checked_add(length)
            .ok_or(WasmError::OffsetOverflow { offset, length })?;
        if end > self.bytes.len() {
            return Err(WasmError::MemoryOutOfBounds {
                offset,
                length,
                memory_len: self.bytes.len(),
            });
        }
        Ok(offset..end)
    }

    /// The guest slice at `offset` for `length` bytes.
    pub fn slice(&self, offset: u32, length: u32) -> Result<&[u8], WasmError> {
        let range = self.checked_range(offset, length)?;
        Ok(&self.bytes[range])
    }

    /// The writable guest slice at `offset` for `length` bytes.
    pub fn slice_mut(&mut self, offset: u32, length: u32) -> Result<&mut [u8], WasmError> {
        let range = self.checked_range(offset, length)?;
        Ok(&mut self.bytes[range])
    }

    /// Copies `data` into guest memory at `offset`.
    ///
    /// The whole range is validated before the copy, so a refused write leaves
    /// every byte of linear memory unchanged.
    pub fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), WasmError> {
        if data.len() > MAX_HOST_SLICE_BYTES {
            return Err(WasmError::BufferTooLarge {
                length: data.len(),
                limit: MAX_HOST_SLICE_BYTES,
            });
        }
        let length = u32::try_from(data.len()).map_err(|_| WasmError::BufferTooLarge {
            length: data.len(),
            limit: MAX_HOST_SLICE_BYTES,
        })?;
        let destination = self.slice_mut(offset, length)?;
        destination.copy_from_slice(data);
        Ok(())
    }

    /// Reads a little-endian `u32` from `offset`.
    pub fn read_u32(&self, offset: u32) -> Result<u32, WasmError> {
        let bytes = self.slice(offset, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

/// The structured WASI 0.2 stdio host adapter.
///
/// The bytes a component writes to stdout/stderr and reads from stdin live in
/// this host-side adapter rather than in the module's output channel, so a test
/// can assert each stream independently and a host can route each one on its
/// own terms.
#[derive(Clone, Debug, Default)]
pub struct HostStdio {
    stdin: Vec<u8>,
    stdin_offset: usize,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl HostStdio {
    /// An adapter with empty stdin and nothing written yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// An adapter whose stdin will supply `stdin` when the guest reads it.
    pub fn with_stdin(stdin: impl AsRef<[u8]>) -> Self {
        let mut stdio = Self::default();
        stdio.set_stdin(stdin);
        stdio
    }

    /// Replaces stdin with `stdin` and rewinds it to the first byte.
    pub fn set_stdin(&mut self, stdin: impl AsRef<[u8]>) {
        self.stdin = stdin.as_ref().to_vec();
        self.stdin_offset = 0;
    }

    /// Bytes the guest has written to stdout.
    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }

    /// Bytes the guest has written to stderr.
    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }

    /// How many stdin bytes have not been consumed yet.
    pub fn stdin_remaining(&self) -> usize {
        self.stdin.len().saturating_sub(self.stdin_offset)
    }

    /// Appends `bytes` to one stream, refusing to grow it past
    /// [`MAX_OUTPUT_BYTES`].
    ///
    /// A refused append leaves the bytes already captured intact, so a guest
    /// that loops over the limit keeps exactly the output that fitted.
    fn append(stream: &mut Vec<u8>, bytes: &[u8], len: u32) -> Result<u32, WasmError> {
        let length = stream.len().saturating_add(bytes.len());
        if length > MAX_OUTPUT_BYTES {
            return Err(WasmError::OutputTooLarge {
                length,
                limit: MAX_OUTPUT_BYTES,
            });
        }
        stream.extend_from_slice(bytes);
        Ok(len)
    }

    /// Writes the guest slice at `ptr`/`len` to stdout and returns bytes moved.
    ///
    /// The stream as a whole is bounded by [`MAX_OUTPUT_BYTES`]: a refused
    /// write fails before appending and keeps everything captured before it.
    pub fn write_stdout(
        &mut self,
        memory: &HostMemory<'_>,
        ptr: u32,
        len: u32,
    ) -> Result<u32, WasmError> {
        let bytes = memory.slice(ptr, len)?;
        Self::append(&mut self.stdout, bytes, len)
    }

    /// Writes the guest slice at `ptr`/`len` to stderr and returns bytes moved.
    ///
    /// Bounded exactly like [`Self::write_stdout`].
    pub fn write_stderr(
        &mut self,
        memory: &HostMemory<'_>,
        ptr: u32,
        len: u32,
    ) -> Result<u32, WasmError> {
        let bytes = memory.slice(ptr, len)?;
        Self::append(&mut self.stderr, bytes, len)
    }

    /// Copies at most `len` of the remaining stdin into guest memory at `ptr`.
    ///
    /// Returns how many bytes were written: zero at end of input, including a
    /// zero-length request, which must not consume anything.
    pub fn read_stdin(
        &mut self,
        memory: &mut HostMemory<'_>,
        ptr: u32,
        len: u32,
    ) -> Result<u32, WasmError> {
        let destination = memory.slice_mut(ptr, len)?;
        let available = self.stdin.len().saturating_sub(self.stdin_offset);
        let count = available.min(destination.len());
        destination[..count]
            .copy_from_slice(&self.stdin[self.stdin_offset..self.stdin_offset + count]);
        self.stdin_offset += count;
        Ok(count as u32)
    }
}

/// A WASI 0.2 wall-clock instant: seconds and nanoseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallClock {
    seconds: u64,
    nanoseconds: u32,
}

impl WallClock {
    /// Builds an instant from its parts, refusing a fractional part that is a
    /// whole second or more.
    pub fn new(seconds: u64, nanoseconds: u32) -> Result<Self, WasmError> {
        if nanoseconds >= 1_000_000_000 {
            return Err(WasmError::InvalidClock {
                reason: "nanoseconds must be below one second",
            });
        }
        Ok(Self {
            seconds,
            nanoseconds,
        })
    }

    /// Splits a host wall clock in Unix seconds into a WASI `datetime`.
    ///
    /// NaN, infinities, times before 1970 and values past what a `Duration`
    /// can hold are refused cleanly rather than turning into a panic or a
    /// wrapped timestamp.
    pub fn from_unix_seconds(seconds: f64) -> Result<Self, WasmError> {
        if !seconds.is_finite() {
            return Err(WasmError::InvalidClock {
                reason: "time is not finite",
            });
        }
        if seconds < 0.0 {
            return Err(WasmError::InvalidClock {
                reason: "time is before the Unix epoch",
            });
        }
        let duration = std::time::Duration::try_from_secs_f64(seconds).map_err(|_| {
            WasmError::InvalidClock {
                reason: "time is outside the representable range",
            }
        })?;
        Self::new(duration.as_secs(), duration.subsec_nanos())
    }

    /// Whole seconds since the Unix epoch.
    pub fn seconds(self) -> u64 {
        self.seconds
    }

    /// Nanoseconds within the second, always below one billion.
    pub fn nanoseconds(self) -> u32 {
        self.nanoseconds
    }

    /// The canonical WASI 0.2 `datetime` record bytes.
    pub fn to_le_bytes(self) -> [u8; WALL_CLOCK_BYTES] {
        let mut bytes = [0u8; WALL_CLOCK_BYTES];
        bytes[..8].copy_from_slice(&self.seconds.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.nanoseconds.to_le_bytes());
        bytes
    }
}

/// The structured WASI 0.2 clock host adapter.
///
/// It holds one host-supplied wall clock and one monotonic nanosecond counter.
/// Neither reads the machine's clock implicitly: the host sets the wall time
/// (so a test and a deterministic run get the instant they asked for) and
/// advances the monotonic counter by known steps.
#[derive(Clone, Debug, Default)]
pub struct HostClock {
    wall: Option<WallClock>,
    monotonic_nanos: u64,
}

impl HostClock {
    /// A clock with no wall time supplied yet and monotonic time at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs a wall clock from Unix seconds, refusing invalid values.
    pub fn set_wall_clock(&mut self, unix_seconds: f64) -> Result<WallClock, WasmError> {
        let wall = WallClock::from_unix_seconds(unix_seconds)?;
        self.wall = Some(wall);
        Ok(wall)
    }

    /// Removes the wall clock, returning the adapter to "no clock supplied".
    pub fn clear_wall_clock(&mut self) {
        self.wall = None;
    }

    /// The installed wall clock, or [`WasmError::NoClock`].
    pub fn wall_clock(&self) -> Result<WallClock, WasmError> {
        self.wall.ok_or(WasmError::NoClock)
    }

    /// The wall clock as `seconds`/`nanoseconds`, written to guest memory.
    pub fn write_wall_time(
        &self,
        memory: &mut HostMemory<'_>,
        ptr: u32,
    ) -> Result<WallClock, WasmError> {
        let wall = self.wall_clock()?;
        memory.write(ptr, &wall.to_le_bytes())?;
        Ok(wall)
    }

    /// The resolution of the wall clock as a WASI `datetime`: one nanosecond.
    pub fn wall_resolution(&self) -> WallClock {
        WallClock {
            seconds: 0,
            nanoseconds: 1,
        }
    }

    /// Current monotonic time in nanoseconds.
    pub fn monotonic_now(&self) -> u64 {
        self.monotonic_nanos
    }

    /// Advances the monotonic clock and returns the new value.
    pub fn advance_monotonic(&mut self, nanos: u64) -> Result<u64, WasmError> {
        let next = self
            .monotonic_nanos
            .checked_add(nanos)
            .ok_or(WasmError::ClockOverflow)?;
        self.monotonic_nanos = next;
        Ok(next)
    }

    /// Writes the monotonic clock as a little-endian `u64` `instant`.
    pub fn write_monotonic(&self, memory: &mut HostMemory<'_>, ptr: u32) -> Result<u64, WasmError> {
        memory.write(ptr, &self.monotonic_nanos.to_le_bytes())?;
        Ok(self.monotonic_nanos)
    }
}

/// The structured WASI 0.2 filesystem host adapter.
///
/// Every operation checks the explicit [`Sandbox`] the adapter was built with.
/// Unlike the CLI's compatibility mode — no flag means ambient authority — an
/// adapter's default sandbox grants nothing, because a host embedding a
/// component should have to say which paths it lends it.
#[derive(Clone, Debug, Default)]
pub struct HostFs {
    sandbox: Sandbox,
}

impl HostFs {
    /// A filesystem adapter granting exactly what `sandbox` grants.
    pub fn new(sandbox: Sandbox) -> Self {
        Self { sandbox }
    }

    /// The sandbox this adapter enforces.
    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    /// The sandbox this adapter enforces, for granting a capability to a host
    /// that is configured after it was built.
    pub fn sandbox_mut(&mut self) -> &mut Sandbox {
        &mut self.sandbox
    }

    fn check_read(&self, path: &str) -> Result<(), WasmError> {
        match self
            .sandbox
            .check_read_call_refusal("wasi:filesystem/read", path)
        {
            Ok(()) => Ok(()),
            Err(PathRefusal::Denied | PathRefusal::Outside(_)) => {
                Err(WasmError::CapabilityDenied {
                    capability: Capability::Read,
                    call: "wasi:filesystem/read",
                    path: path.to_string(),
                })
            }
            Err(PathRefusal::Rejected(reason)) => Err(WasmError::PathRefused {
                call: "wasi:filesystem/read",
                path: path.to_string(),
                reason,
            }),
        }
    }

    fn check_write(&self, path: &str) -> Result<(), WasmError> {
        match self
            .sandbox
            .check_write_call_refusal("wasi:filesystem/write", path)
        {
            Ok(()) => Ok(()),
            Err(PathRefusal::Denied | PathRefusal::Outside(_)) => {
                Err(WasmError::CapabilityDenied {
                    capability: Capability::Write,
                    call: "wasi:filesystem/write",
                    path: path.to_string(),
                })
            }
            Err(PathRefusal::Rejected(reason)) => Err(WasmError::PathRefused {
                call: "wasi:filesystem/write",
                path: path.to_string(),
                reason,
            }),
        }
    }

    /// Reads the whole file at `path` as bytes, bounded by
    /// [`MAX_HOST_SLICE_BYTES`].
    ///
    /// The read stops one byte past the limit, so a huge file, a FIFO or a
    /// device cannot make the host allocate an unbounded buffer; a file past
    /// the limit is [`WasmError::FileTooLarge`].
    pub fn read(&self, path: &str) -> Result<Vec<u8>, WasmError> {
        self.check_read(path)?;
        let bytes = crate::vfs::read_bytes_bounded(path, MAX_HOST_SLICE_BYTES)
            .map_err(|error| WasmError::Io(format!("{path}: {error}")))?;
        if bytes.len() > MAX_HOST_SLICE_BYTES {
            return Err(WasmError::FileTooLarge {
                length: bytes.len(),
                limit: MAX_HOST_SLICE_BYTES,
            });
        }
        Ok(bytes)
    }

    /// Reads the file at `path` into the guest buffer at `ptr` with `capacity`.
    ///
    /// The capability is checked before the host filesystem is touched, the
    /// declared guest buffer is bounds-checked before the file is read, and the
    /// file is read through a `capacity`-bounded read (at most `capacity + 1`
    /// bytes) so a file larger than the buffer is [`WasmError::BufferTooSmall`]
    /// rather than a silently truncated read — or an allocation as large as the
    /// file before the buffer can refuse it.
    pub fn read_into(
        &self,
        path: &str,
        memory: &mut HostMemory<'_>,
        ptr: u32,
        capacity: u32,
    ) -> Result<u32, WasmError> {
        self.check_read(path)?;
        let _ = memory.slice(ptr, capacity)?;
        let limit = capacity as usize;
        let bytes = crate::vfs::read_bytes_bounded(path, limit)
            .map_err(|error| WasmError::Io(format!("{path}: {error}")))?;
        if bytes.len() > limit {
            return Err(WasmError::BufferTooSmall {
                capacity: limit,
                needed: bytes.len(),
            });
        }
        memory.write(ptr, &bytes)?;
        Ok(bytes.len() as u32)
    }

    /// Writes `contents` to the file at `path` and returns the byte count.
    pub fn write(&self, path: &str, contents: &[u8]) -> Result<u32, WasmError> {
        self.check_write(path)?;
        if contents.len() > MAX_HOST_SLICE_BYTES {
            return Err(WasmError::BufferTooLarge {
                length: contents.len(),
                limit: MAX_HOST_SLICE_BYTES,
            });
        }
        crate::vfs::write_bytes(path, contents)
            .map_err(|error| WasmError::Io(format!("{path}: {error}")))?;
        Ok(contents.len() as u32)
    }

    /// Writes the guest slice at `ptr`/`len` to the file at `path`.
    pub fn write_from(
        &self,
        path: &str,
        memory: &HostMemory<'_>,
        ptr: u32,
        len: u32,
    ) -> Result<u32, WasmError> {
        self.check_write(path)?;
        let bytes = memory.slice(ptr, len)?;
        crate::vfs::write_bytes(path, bytes)
            .map_err(|error| WasmError::Io(format!("{path}: {error}")))?;
        Ok(len)
    }
}

/// The complete structured WASI 0.2 host bridge for one module instance.
///
/// It groups the stdio, clock and filesystem adapters a host drives against
/// one linear-memory window. The default bridge has an empty sandbox and no
/// wall clock: a component gets nothing until its host lends it.
#[derive(Clone, Debug, Default)]
pub struct WasiHost {
    stdio: HostStdio,
    clock: HostClock,
    fs: HostFs,
}

impl WasiHost {
    /// A host bridge whose filesystem grants exactly what `sandbox` grants.
    pub fn new(sandbox: Sandbox) -> Self {
        Self {
            stdio: HostStdio::new(),
            clock: HostClock::new(),
            fs: HostFs::new(sandbox),
        }
    }

    /// The stdio adapter.
    pub fn stdio(&self) -> &HostStdio {
        &self.stdio
    }

    /// The stdio adapter for reading stdin state or supplying guest input.
    pub fn stdio_mut(&mut self) -> &mut HostStdio {
        &mut self.stdio
    }

    /// The clock adapter.
    pub fn clock(&self) -> &HostClock {
        &self.clock
    }

    /// The clock adapter for setting the host wall time or advancing monotonic.
    pub fn clock_mut(&mut self) -> &mut HostClock {
        &mut self.clock
    }

    /// The filesystem adapter.
    pub fn fs(&self) -> &HostFs {
        &self.fs
    }

    /// The filesystem adapter, for granting a capability after the host was
    /// built.
    pub fn fs_mut(&mut self) -> &mut HostFs {
        &mut self.fs
    }
}

/// Writes `rendered` into the exported error channel and returns the refusal
/// status `-1`. The caller holds [`run_lock`].
fn bridge_message(rendered: &str) -> i32 {
    host_error().set(rendered);
    -1
}

/// Bridges a structured host failure onto the module's exported error channel.
///
/// Returns the C ABI's refusal status (`-1`) and leaves the rendered message
/// where a host already reads failures (`rb_read_error`). What the run already
/// wrote to the output channel is left untouched, matching `run_outcome`: a
/// refusal must not look like a run that printed nothing when it printed bytes
/// before failing. This is the one place a [`WasmError`] crosses from the
/// structured adapter back to the `rb_*` transport.
pub fn bridge_error(error: &WasmError) -> i32 {
    let _run = run_lock();
    bridge_message(&error.to_string())
}

/// The WASI version these bindings implement, by the same pointer-and-length
/// pair as [`rb_version_ptr`] / [`rb_version_len`]. A `&'static str`, so the
/// address is stable for the life of the module.
#[no_mangle]
pub extern "C" fn rb_wasi_version_ptr() -> *const u8 {
    WASI_VERSION.as_ptr()
}

/// The byte length of [`rb_wasi_version_ptr`].
#[no_mangle]
pub extern "C" fn rb_wasi_version_len() -> i32 {
    i32::try_from(WASI_VERSION.len()).unwrap_or(i32::MAX)
}

// ---------------------------------------------------------------------------
// The `rb_wasi_*` C ABI shim set
//
// The structured adapters borrow a linear-memory window and carry a `Sandbox`,
// which is a fine Rust library API and not something a C ABI can carry. These
// exports are the same adapters over the transport the rest of the module
// already speaks: plain pointers, `i32`/`u32` lengths, and the error channel
// for a refusal. One process-global [`WasiHost`] sits behind [`run_lock`], so a
// host that only sees the wasm exports can configure a component (grant
// capabilities, supply stdin, set the wall clock) and then drive stdio, the
// clock and the filesystem the same way `rb_run` drives a program.
//
// Every function that takes a host pointer has the same contract the rest of
// the ABI has: the pointer names the number of bytes the matching length says,
// and the bytes stay valid for the call. Every guest offset and length goes
// through [`HostMemory`], so a bad range is a named [`WasmError`] in the error
// channel, never a panic.
// ---------------------------------------------------------------------------

/// The process-global structured host the shim set drives.
///
/// A `Mutex` rather than a `RefCell` for the same reason the capture buffer is
/// one: the module is compiled natively too, and `cargo test` calls these
/// exports from parallel threads. The lock is always taken after [`run_lock`],
/// which is what serialises a shim against a run and against another shim.
///
/// Every host pointer argument to these exports — a string, a linear-memory
/// window, a capture destination, or the bridge message — must be non-null
/// whatever its length or capacity: a null pointer is refused with `-1` before
/// any slice is constructed or any channel is touched. A non-null pointer with
/// length zero is a valid empty region.
static WASI_HOST: OnceLock<Mutex<WasiHost>> = OnceLock::new();

fn wasi_host() -> MutexGuard<'static, WasiHost> {
    WASI_HOST
        .get_or_init(|| Mutex::new(WasiHost::new(Sandbox::new())))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The process-global WASI host's monotonic clock, in nanoseconds.
///
/// This is the single source for `time.monotonic_ns()` in a WebAssembly
/// build: it moves only when the host advances the monotonic clock, so
/// installing, changing or clearing the wall clock cannot move it at all.
#[cfg(target_arch = "wasm32")]
pub(crate) fn host_monotonic_ns() -> u64 {
    wasi_host().clock().monotonic_now()
}

/// A host-supplied byte string, bounded before it is ever read.
///
/// A null pointer of any length, a negative length, or a length past
/// [`MAX_HOST_SLICE_BYTES`] is refused without constructing the slice, so a
/// host cannot ask the module to scan a range near 2 GiB. A non-null pointer
/// with `len == 0` is an empty string.
///
/// # Safety
///
/// `ptr` must be non-null and point at `len` initialised bytes when `len` is
/// positive.
unsafe fn host_bytes<'a>(ptr: *const u8, len: i32) -> Result<&'a [u8], i32> {
    if ptr.is_null() || len < 0 || len as usize > MAX_HOST_SLICE_BYTES {
        return Err(-1);
    }
    Ok(if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    })
}

/// A host-supplied UTF-8 string, copied out so it cannot alias the guest
/// memory window it is passed beside.
///
/// The same null-pointer, negative-length and slice-limit rule as
/// [`host_bytes`] applies.
///
/// # Safety
///
/// `ptr` must be non-null and point at `len` initialised bytes when `len` is
/// positive.
unsafe fn host_text(ptr: *const u8, len: i32) -> Result<String, i32> {
    let bytes = unsafe { host_bytes(ptr, len) }?;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| -1)
}

/// The guest linear-memory window one shim call borrows.
///
/// A null pointer of any length, a negative length, or a length past
/// [`MAX_HOST_SLICE_BYTES`] is refused without constructing the slice, so a
/// host cannot make the module accept a range larger than the host limit. A
/// zero-length window is built from a dangling non-null pointer, so each call
/// gets an independent empty region rather than a shared promoted `&mut []`.
///
/// # Safety
///
/// `memory` must be non-null and point at `memory_len` writable bytes when
/// `memory_len` is positive.
unsafe fn host_window<'a>(memory: *mut u8, memory_len: i32) -> Result<HostMemory<'a>, i32> {
    if memory.is_null() || memory_len < 0 || memory_len as usize > MAX_HOST_SLICE_BYTES {
        return Err(-1);
    }
    let bytes: &'a mut [u8] = if memory_len == 0 {
        unsafe { std::slice::from_raw_parts_mut(std::ptr::NonNull::<u8>::dangling().as_ptr(), 0) }
    } else {
        unsafe { std::slice::from_raw_parts_mut(memory, memory_len as usize) }
    };
    Ok(HostMemory::new(bytes))
}

/// Copies one captured stream out, under the caller's [`run_lock`].
///
/// A null `dest` is refused with `-1` for every `cap`, matching the other host
/// pointer arguments in this shim set. A negative `cap` is the length query
/// and writes nothing; any other `cap` copies `min(cap, len)` bytes.
///
/// # Safety
///
/// `dest` must be non-null and point at `cap` writable bytes when `cap` is not
/// negative.
unsafe fn copy_stream(bytes: &[u8], dest: *mut u8, cap: i32) -> i32 {
    if dest.is_null() {
        return -1;
    }
    if cap < 0 {
        return i32::try_from(bytes.len()).unwrap_or(i32::MAX);
    }
    let count = (cap as usize).min(bytes.len());
    if count > 0 {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, count) };
    }
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// Resets the process-global structured host to an empty sandbox, no wall clock
/// and empty streams, and returns `0`.
///
/// A host calls this before configuring a component, so one module instance can
/// serve one run after another without inheriting the previous run's grants or
/// stdin.
#[no_mangle]
pub extern "C" fn rb_wasi_reset() -> i32 {
    let _run = run_lock();
    *wasi_host() = WasiHost::new(Sandbox::new());
    0
}

/// Grants one capability flag — `--allow-read[=path]`, `--allow-write[=path]`,
/// `--allow-net` or `--allow-env` — to the process-global host's sandbox.
///
/// Returns `0`, or `-1` with the reason in the error channel.
///
/// # Safety
///
/// `flag` must point at `len` initialised bytes when `len` is positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_grant(flag: *const u8, len: i32) -> i32 {
    let _run = run_lock();
    let flag = match unsafe { host_text(flag, len) } {
        Ok(flag) => flag,
        Err(status) => return status,
    };
    match wasi_host().fs_mut().sandbox_mut().grant(&flag) {
        Ok(()) => 0,
        Err(message) => bridge_message(&message),
    }
}

/// Replaces the host's stdin with `bytes` and rewinds it to the first byte.
///
/// Returns `0`, or `-1` for a null pointer, a negative length or a length past
/// [`MAX_HOST_SLICE_BYTES`].
///
/// # Safety
///
/// `bytes` must be non-null and point at `len` initialised bytes when `len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_set_stdin(bytes: *const u8, len: i32) -> i32 {
    let _run = run_lock();
    match unsafe { host_bytes(bytes, len) } {
        Ok(bytes) => {
            wasi_host().stdio_mut().set_stdin(bytes);
            0
        }
        Err(status) => status,
    }
}

/// How many bytes the host's stdout has captured.
#[no_mangle]
pub extern "C" fn rb_wasi_stdout_len() -> i32 {
    let _run = run_lock();
    i32::try_from(wasi_host().stdio().stdout().len()).unwrap_or(i32::MAX)
}

/// How many bytes the host's stderr has captured.
#[no_mangle]
pub extern "C" fn rb_wasi_stderr_len() -> i32 {
    let _run = run_lock();
    i32::try_from(wasi_host().stdio().stderr().len()).unwrap_or(i32::MAX)
}

/// How many stdin bytes the guest has not consumed yet.
#[no_mangle]
pub extern "C" fn rb_wasi_stdin_remaining() -> i32 {
    let _run = run_lock();
    i32::try_from(wasi_host().stdio().stdin_remaining()).unwrap_or(i32::MAX)
}

/// Copies captured stdout into `dest` and returns how many bytes went.
///
/// A negative `cap` asks only for the length and writes nothing; a null `dest`
/// is `-1` for any `cap`, matching the rest of the `rb_wasi_*` exports.
///
/// # Safety
///
/// `dest` must be non-null and point at `cap` writable bytes when `cap` is not
/// negative.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_read_stdout(dest: *mut u8, cap: i32) -> i32 {
    let _run = run_lock();
    unsafe { copy_stream(wasi_host().stdio().stdout(), dest, cap) }
}

/// Copies captured stderr into `dest` and returns how many bytes went.
///
/// See [`rb_wasi_read_stdout`] for the `cap` and null-pointer rules.
///
/// # Safety
///
/// `dest` must point at `cap` writable bytes when `cap` is not negative.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_read_stderr(dest: *mut u8, cap: i32) -> i32 {
    let _run = run_lock();
    unsafe { copy_stream(wasi_host().stdio().stderr(), dest, cap) }
}

/// Writes the guest slice at `ptr`/`len` in `memory`/`memory_len` to stdout.
///
/// Returns the number of bytes moved, or `-1` with a named message in the error
/// channel for a range outside the window, a length past
/// [`MAX_HOST_SLICE_BYTES`], or a stream past [`MAX_OUTPUT_BYTES`].
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_write_stdout(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
    len: u32,
) -> i32 {
    let _run = run_lock();
    let window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().stdio_mut().write_stdout(&window, ptr, len) {
        Ok(moved) => moved as i32,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Writes the guest slice at `ptr`/`len` in `memory`/`memory_len` to stderr.
///
/// Bounded exactly like [`rb_wasi_write_stdout`].
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_write_stderr(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
    len: u32,
) -> i32 {
    let _run = run_lock();
    let window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().stdio_mut().write_stderr(&window, ptr, len) {
        Ok(moved) => moved as i32,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Copies at most `len` of the remaining stdin into guest memory at `ptr`.
///
/// Returns how many bytes were written — zero at end of input, including a
/// zero-length request — or `-1` for a range outside the window.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_read_stdin(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
    len: u32,
) -> i32 {
    let _run = run_lock();
    let mut window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().stdio_mut().read_stdin(&mut window, ptr, len) {
        Ok(read) => read as i32,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Installs the host wall clock, in Unix seconds, in the process-global host.
///
/// Returns `0`, or `-1` for a NaN, infinite, negative or out-of-range instant.
#[no_mangle]
pub extern "C" fn rb_wasi_set_wall_clock(seconds: f64) -> i32 {
    let _run = run_lock();
    match wasi_host().clock_mut().set_wall_clock(seconds) {
        Ok(_) => 0,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Removes the process-global host's wall clock, returning it to
/// "no clock supplied".
#[no_mangle]
pub extern "C" fn rb_wasi_clear_wall_clock() {
    let _run = run_lock();
    wasi_host().clock_mut().clear_wall_clock();
}

/// Writes the host wall clock as a WASI `datetime` record at `ptr`.
///
/// Returns `0`, or `-1` with [`WasmError::NoClock`]'s message in the error
/// channel when no clock is installed or the range is outside the window.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_write_wall_time(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
) -> i32 {
    let _run = run_lock();
    let mut window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().clock().write_wall_time(&mut window, ptr) {
        Ok(_) => 0,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Writes the monotonic clock as a little-endian `u64` `instant` at `ptr`.
///
/// Returns `0`, or `-1` for a range outside the window.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_write_monotonic(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
) -> i32 {
    let _run = run_lock();
    let mut window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().clock().write_monotonic(&mut window, ptr) {
        Ok(_) => 0,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Advances the monotonic clock by `nanos` and writes the new value at `ptr`.
///
/// The destination is validated before the counter moves, so a refused write
/// leaves the clock unchanged. Returns `0`, or `-1` for a range outside the
/// window or a `u64` overflow.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_advance_monotonic(
    memory: *mut u8,
    memory_len: i32,
    ptr: u32,
    nanos: u64,
) -> i32 {
    let _run = run_lock();
    let mut window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    if let Err(error) = window.slice_mut(ptr, 8) {
        return bridge_message(&error.to_string());
    }
    let mut host = wasi_host();
    let next = match host.clock_mut().advance_monotonic(nanos) {
        Ok(next) => next,
        Err(error) => return bridge_message(&error.to_string()),
    };
    match window.write(ptr, &next.to_le_bytes()) {
        Ok(()) => 0,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Reads the file at `path` into the guest buffer at `ptr` with `capacity`.
///
/// The capability check, the bounded read and the "the file did not fit" answer
/// are [`HostFs::read_into`]'s; this only unpacks the C ABI arguments. Returns
/// the number of bytes read, or `-1` with a named message in the error channel.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive; `path` must point at `path_len` initialised bytes when `path_len`
/// is positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_fs_read(
    memory: *mut u8,
    memory_len: i32,
    path: *const u8,
    path_len: i32,
    ptr: u32,
    capacity: u32,
) -> i32 {
    let _run = run_lock();
    let path = match unsafe { host_text(path, path_len) } {
        Ok(path) => path,
        Err(status) => return status,
    };
    let mut window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host()
        .fs()
        .read_into(&path, &mut window, ptr, capacity)
    {
        Ok(read) => read as i32,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// Writes the guest slice at `ptr`/`len` in `memory`/`memory_len` to `path`.
///
/// Returns the number of bytes written, or `-1` with a named message in the
/// error channel for a denied capability or a range outside the window.
///
/// # Safety
///
/// `memory` must point at `memory_len` writable bytes when `memory_len` is
/// positive; `path` must point at `path_len` initialised bytes when `path_len`
/// is positive.
#[no_mangle]
pub unsafe extern "C" fn rb_wasi_fs_write(
    memory: *mut u8,
    memory_len: i32,
    path: *const u8,
    path_len: i32,
    ptr: u32,
    len: u32,
) -> i32 {
    let _run = run_lock();
    let path = match unsafe { host_text(path, path_len) } {
        Ok(path) => path,
        Err(status) => return status,
    };
    let window = match unsafe { host_window(memory, memory_len) } {
        Ok(window) => window,
        Err(status) => return status,
    };
    match wasi_host().fs().write_from(&path, &window, ptr, len) {
        Ok(written) => written as i32,
        Err(error) => bridge_message(&error.to_string()),
    }
}

/// The C ABI form of [`bridge_error`]: writes the host's UTF-8 message to the
/// exported error channel and returns the refusal status `-1`.
///
/// A host that only sees the module's exports cannot construct a Rust
/// [`WasmError`], so it hands over the message it rendered. As with
/// [`bridge_error`], output already written before the refusal is left intact.
/// A negative `len`, a null `message` of any length, or a length past
/// [`MAX_HOST_SLICE_BYTES`] is refused without touching either channel: the
/// slice is never constructed, so a caller cannot make the module scan a range
/// near `i32::MAX` of memory the module does not own. A non-null, zero-length
/// message intentionally writes an empty message, which clears the channel.
/// Bytes that are not UTF-8 become a fixed message because the channel is text.
///
/// # Safety
///
/// `message` must be non-null and point at `len` initialised bytes when `len`
/// is positive.
#[no_mangle]
pub unsafe extern "C" fn rb_bridge_error(message: *const u8, len: i32) -> i32 {
    if message.is_null() || len < 0 || len as usize > MAX_HOST_SLICE_BYTES {
        return -1;
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(message, len as usize) }
    };
    let rendered =
        std::str::from_utf8(bytes).unwrap_or("the host error message is not valid UTF-8");
    let _run = run_lock();
    bridge_message(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A capture belongs to the run that opened it, not to the process.
    ///
    /// The program runs on an interpreter thread of its own, so the capture
    /// itself has to stay process-global; membership is what keeps an unrelated
    /// thread from writing into it.
    #[test]
    fn edge_an_unrelated_thread_is_not_part_of_an_open_capture() {
        let _run = run_lock();
        begin_capture();
        let guard = CaptureGuard;
        assert!(
            is_capturing(),
            "the thread that opened the capture is a member"
        );
        let captured_before = output_buffer().len();

        let (unrelated_member, unrelated_capturing, emitted) = std::thread::spawn(|| {
            (
                capture_member(),
                is_capturing(),
                try_emit("[unrelated thread]\n"),
            )
        })
        .join()
        .expect("the unrelated thread finishes");

        let captured_after = output_buffer().len();
        let captured = take_capture();
        drop(guard);

        assert!(
            !unrelated_member,
            "capture membership leaked into an unrelated thread"
        );
        assert!(
            !unrelated_capturing,
            "an unrelated thread considered itself part of an open capture"
        );
        assert!(
            emitted.is_ok(),
            "the unrelated thread's output should reach the real stream"
        );
        assert_eq!(
            captured_after, captured_before,
            "the unrelated thread's output landed in another run's capture"
        );
        assert!(
            captured.is_empty(),
            "an unrelated thread wrote into the open capture"
        );
    }
}
