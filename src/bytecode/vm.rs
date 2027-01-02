//! The bytecode virtual machine: what `rb vm file.rbc` executes.
//!
//! This is bootstrap stage **S1b**. The tree-walking VM in [`crate::Vm`] is what
//! `rb run` uses and is the specification of what a Redblue program *does*;
//! this runs the compiled form and has to answer the same way, down to the
//! wording of a failure. Where the two have to agree on an operation — the
//! arithmetic operators, indexing, the builtin library — neither writes it: both
//! read `crate::runtime`, so there is one implementation and it cannot drift.
//!
//! # How it runs
//!
//! A program is a tree of blocks. Running one means running `main`; running a
//! block means stepping through its instructions with an operand stack, a scope
//! stack, a stack of active loops and a stack of installed `try` handlers. A
//! call pushes a *frame* — the same stacks, with their bases remembered — rather
//! than calling back into Rust.
//!
//! That is what makes deep recursion safe here: `BytecodeVm::call_depth`
//! counts frames in a `Vec`, so a call chain as deep as
//! [`DEFAULT_MAX_CALL_DEPTH`](crate::interpreter::MAX_CALL_DEPTH) costs heap rather than
//! machine stack. There is no path from a `.rbc` to a native stack overflow.
//!
//! # What the file has to say
//!
//! Names are stored rather than resolved to slots, which means two opcodes have
//! to carry two names in one operand: `CALL_METHOD` and `SET_PROPERTY` carry
//! `receiver.method` and `object.property`. A call is resolved against the
//! receiver's *name* — `files.read` is the builtin `files_read`, and
//! `Counter.bump` is a method on a declared type — so a file that held only the
//! method name could not say which one it meant.
//!
//! Loops are the one place where a block's *shape* matters. A loop is a backward
//! `JUMP`, and the instruction it jumps to is the loop's `top`: the `STORE` that
//! binds the loop variable for `for each` and `repeat`, and the first
//! instruction of the condition for a `while`. `loop_sites` finds those once
//! per block; everything else about a loop follows from them.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use crate::bytecode::format::{loop_sites, Block, Chunk, Constant, Instruction, LoopSite};
use crate::bytecode::ir::lower_block;
use crate::bytecode::jit::{
    compile_block, DeoptReason, JitError, NativeProgram, OsrEntry, OsrOutcome, OsrTrackedRun,
    TrapKind,
};
use crate::bytecode::opcode::Opcode;
use crate::bytecode::sra::{self, SraAction, SraCandidate, SraPlan, DISCARD_FIELD};
use crate::bytecode::{
    END_TRY_MARKER, MIGHT_FAIL_END_MARKER, MODULE_PROPERTY_RECEIVER_LOAD, NO_BLOCK, NO_CONST,
    SET_PROPERTY_RECEIVER_LOAD, STATEMENT_MARKER,
};
use crate::error::{Error, LimitKind, Result, Span};
use crate::failure::{value_of as failure_value, FailureKind};
use crate::interpreter::{
    module_namespace_value, qualified_member, CallContext, DeclaredModule,
    ObjectType as WalkerObjectType, MODULE_NAMESPACE_PREFIX,
};
use crate::interpreter::{
    resolve_max_call_depth, resolve_max_iterations, resolve_max_iterations_from, resolve_max_steps,
    resolve_max_steps_from, MAX_CALL_DEPTH, MAX_ITERATIONS, MAX_STEPS,
};
use crate::lexer::Lexer;
use crate::parser::{self, BinaryOp, Program, Statement, UnaryOp};
use crate::runtime;
use crate::stdlib;
use crate::value::{
    expect_for_each_list, expect_range_number, expect_repeat_count, finite_number, range_has_next,
    reset_caches, Captured, CapturedScope, Fields, FunctionBody, FunctionValue, SmallList, Value,
    ValueKind, WeakCapturedScope,
};

thread_local! {
    static PROF_DATA: std::cell::RefCell<Vec<(&'static str, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
fn prof_now() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe { std::arch::x86_64::_rdtsc() }
    #[cfg(not(target_arch = "x86_64"))]
    { 0 }
}
fn prof_record(name: &'static str, cycles: u64) {
    PROF_DATA.with(|data| {
        let mut data = data.borrow_mut();
        if let Some(entry) = data.iter_mut().find(|entry| entry.0 == name) {
            entry.1 += cycles;
            entry.2 += 1;
        } else {
            data.push((name, cycles, 1));
        }
    });
}
fn prof_dump() {
    if std::env::var_os("RB_PROF346").is_none() {
        return;
    }
    PROF_DATA.with(|data| {
        let mut data = data.borrow_mut();
        data.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        for (name, cycles, count) in data.iter() {
            eprintln!("PROF {name:<24} cycles={cycles:>12} count={count:>10} avg={:.1}", *cycles as f64 / (*count as f64));
        }
        data.clear();
    });
}
macro_rules! prof {
    ($name:expr, $e:expr) => {{
        let __start = prof_now();
        let __result = $e;
        prof_record($name, prof_now().wrapping_sub(__start));
        __result
    }};
}

/// The block at `path` of `chunk`, or `None` when a name a file wrote points past
/// the end of a block's own list.
///
/// The path is checked rather than trusted: it came out of an operand, and a file
/// that names a block which is not there is a file that cannot be run.
fn block_at<'a>(chunk: &'a Chunk, path: &[u32]) -> Option<&'a Block> {
    let mut block = &chunk.main;
    for index in path {
        block = block.blocks.get(*index as usize)?;
    }
    Some(block)
}

/// One active loop.
///
/// The four kinds of loop this VM runs differ only in where they get their next
/// value from and in what the iteration limit calls them, so they share one
/// counter, one exit and one operand-stack base.
struct Loop {
    /// What the per-loop iteration limit calls this loop in its failure: `for
    /// each`, `for each from`, `repeat` or `while`.
    kind: &'static str,
    /// Where this loop's next value comes from, or `None` for a `while`, which
    /// re-runs its condition rather than drawing from a sequence.
    iterator: Option<Sequence>,
    /// The instruction this loop jumps back to: the `STORE` that binds its
    /// variable, or the first instruction of a `while`'s condition.
    top: u32,
    /// The instruction that jumps back to `top`. It is the last instruction of
    /// the loop body, so it is also the last one `break` is inside.
    back_edge: u32,
    /// Where the loop is left when the body is finished or `break` runs.
    exit: u32,
    /// Turns run so far, against [`BytecodeVm::max_iterations`].
    iterations: usize,
    /// The frame running this loop, so that a loop is looked up by the block it
    /// is in rather than by its offsets alone.
    frame: usize,
    /// The operand stack height before this loop pushed anything, which is what
    /// leaving the loop truncates back to.
    stack_base: usize,
    /// The binding this loop's variable shadowed when the loop started, put back
    /// when the loop is left, or `None` for a loop that binds no variable.
    ///
    /// A `repeat` compiles its synthetic counter inline and so has one binding
    /// for the whole loop; recording what it displaced is what makes leaving the
    /// loop restore the outer name.
    variable: Option<LoopVariable>,
    /// Where the scope of this turn's loop variable begins in
    /// [`BytecodeVm::locals`], or `None` before the first turn.
    ///
    /// A `for each` and a `for ... from` bind their variable in a fresh scope
    /// each turn, the way the tree-walking VM does, so a closure declared in one
    /// turn captures *that* turn's value. The scope is cleared at the top of the
    /// next turn, and removed when the loop is left.
    iteration_scope: Option<usize>,
    /// How many local scopes were open when the loop was entered.
    ///
    /// A `break` or `skip` out of a `when` arm written inside the loop leaves
    /// the arm as well as the turn, so the arm's scope is truncated back to
    /// this height (above any per-turn loop scope the loop itself owns). For a
    /// loop with no per-turn scope, that is exactly this height.
    locals_base: usize,
}

/// Whether a loop binds its variable in a fresh scope each turn.
///
/// The two forms that name a variable do, so a closure that escapes a turn keeps
/// that turn's value. A `repeat` binds only its synthetic counter and a `while`
/// binds nothing, so neither has a per-turn scope to drop.
fn binds_iteration_scope(kind: &str) -> bool {
    matches!(kind, "for each" | "for each from")
}

/// Active per-turn scopes visible to a frame, innermost first.
///
/// Borrows the loop stack instead of collecting indices into a `Vec`, because
/// [`BytecodeVm::store_target`] asks for this on every plain `STORE`. The
/// `owner` pair is the block's enclosing loop frame and instruction offset when
/// the frame is a child block (`catch`, `finally`, `test`, `object`) lexically
/// inside a loop; only those entries matching that loop's range are included.
struct VisibleIterationScopes<'a> {
    loops: std::iter::Rev<std::slice::Iter<'a, Loop>>,
    frame: usize,
    owner: Option<(usize, u32)>,
}

impl Iterator for VisibleIterationScopes<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        for entry in self.loops.by_ref() {
            let Some(index) = entry.iteration_scope else {
                continue;
            };
            if entry.frame == self.frame {
                return Some(index);
            }
            if let Some((owner_frame, owner_top)) = self.owner {
                if entry.frame == owner_frame
                    && entry.top <= owner_top
                    && owner_top <= entry.back_edge
                {
                    return Some(index);
                }
            }
        }
        None
    }
}

/// The name a loop binds, and what it was bound to before.
struct LoopVariable {
    /// The name the loop's `STORE` writes.
    name: String,
    /// What the name was bound to when the loop started.
    shadowed: Shadowed,
}

/// The value a name was bound to before a loop started, and where.
#[derive(Default)]
enum Shadowed {
    /// The name was bound nowhere, so leaving the loop unbinds it.
    #[default]
    Unbound,
    /// The name was bound in the local scope at this index, to this value.
    Local(usize, Value),
    /// The name was bound as a global, to this value.
    Global(Value),
}

/// The sequence a loop draws its values from.
enum Sequence {
    /// `for each x in items`. A list is its own sequence; anything else has none
    /// at all, which is what makes `for each x in 5` run no times rather than
    /// fail — the behaviour the tree-walking VM has.
    Each { items: SmallList, index: usize },
    /// `for each x from start to end by step`.
    Range { current: f64, end: f64, step: f64 },
    /// `repeat n times`. The count arrives already turned into a whole number of
    /// turns by `expect_repeat_count`, which is what the tree-walking VM does
    /// with it; a count that is not a number runs no times.
    Repeat { remaining: i64 },
}

/// Whether `sequence` has a value left, and what it is.
fn peek(sequence: &Sequence) -> Option<Value> {
    match sequence {
        Sequence::Each { items, index } => items.value_at(*index),
        Sequence::Range {
            current, end, step, ..
        } => {
            if range_has_next(*current, *end, *step) {
                Some(Value::Number(*current))
            } else {
                None
            }
        }
        Sequence::Repeat { remaining } => {
            if *remaining > 0 {
                Some(Value::Nothing())
            } else {
                None
            }
        }
    }
}

/// Draws the next value from `sequence`.
///
/// A range's counter is checked against the step here rather than after the
/// body, because a step that overflows it is the same failure as one that would
/// put an infinity in the loop variable, and the tree-walking VM raises it at the
/// same point.
fn take(sequence: &mut Sequence, span: Span) -> Result<Option<Value>> {
    match sequence {
        Sequence::Each { items, index } => {
            let Some(value) = items.value_at(*index) else {
                return Ok(None);
            };
            *index += 1;
            Ok(Some(value))
        }
        Sequence::Range { current, end, step } => {
            if !range_has_next(*current, *end, *step) {
                return Ok(None);
            }
            let value = *current;
            *current = finite_number(*current + *step, span)?;
            Ok(Some(Value::Number(value)))
        }
        Sequence::Repeat { remaining } => {
            if *remaining <= 0 {
                return Ok(None);
            }
            *remaining -= 1;
            Ok(Some(Value::Nothing()))
        }
    }
}

/// The failure reported when a loop's `STORE` binds its variable with no sequence
/// to take values from.
///
/// A loop draws its values from the `GET_ITER` or `GET_RANGE` immediately above
/// the `STORE` that binds its variable, so a `STORE` reached with no sequence is
/// one a jump landed on directly. No file this compiler writes can produce it —
/// see [`BytecodeVm::store`] — and it is an error rather than a silently
/// exhausted loop because a decoder's rule is to refuse a file it does not
/// understand, not to guess what it meant.
fn no_sequence(kind: &str, span: Span) -> Error {
    Error::Runtime(
        format!(
            "a '{kind}' loop bound its variable with no sequence to take values from: the \
             instruction that draws the loop's values did not run"
        ),
        span,
    )
}

/// A `catch` body paired with the name its handler binds.
type CatchHandler = ((Arc<Chunk>, Vec<u32>), String);

/// The loop a `break` or a `skip` acts on: which frame's block the loop is in,
/// and where in that block it is.
///
/// A loop does not have to be in the frame the instruction runs in. A `test`,
/// `catch`, `finally` or `object` body compiles to a block of its own and so runs
/// in a child frame, and a `break` written in one of those bodies is written
/// inside the loop the enclosing frame is running — which is what the
/// tree-walking VM answers, since it counts the loops a statement is lexically
/// inside and only resets that count for a function call. Naming the owning frame
/// alongside the loop is what lets an abrupt exit leave the loop and the frames
/// between it and the instruction.
#[derive(Clone, Copy)]
struct LoopOwner {
    /// The frame whose block the loop is in. It is an ancestor of the frame the
    /// instruction runs in whenever the instruction is not in the loop's own
    /// body, and the frame itself when it is.
    frame: usize,
    site: LoopSite,
}

/// Why [`BytecodeVm::drive`] stopped running the frames it was given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// The frames ran out of instructions.
    Finished,
    /// A `break` or a `skip` in the body left a loop the body was written
    /// inside, so the frame that owns the loop has been told where to go next and
    /// the frames between them have been finished. The region that body belongs
    /// to has been left with it, so a caller that would carry on past that region
    /// does not.
    Left,
    /// A `give back` or `return` is unwinding to a call frame the driver that
    /// stopped does not own. The value is still in
    /// [`BytecodeVm::pending_return`], and the caller stops rather than carrying
    /// on past the region the return left.
    Returned,
}

impl Exit {
    fn is_left(self) -> bool {
        self == Exit::Left
    }
}

/// One `try` whose protected code is still running.
///
/// `TRY` names its handlers rather than jumping to them, and the protected code
/// is compiled inline, so a handler covers the instructions up to the marked
/// `NOP` that closes the region — which is what `docs/BYTECODE.md` specifies and
/// what this VM implements; a `try` that is the last statement of its block —
/// which is what every program in `examples/` and `tests/` writes — covers
/// exactly the statements the tree-walking VM protects.
#[derive(Clone)]
struct Handler {
    /// The `catch` body together with the name it binds, or `None` for a `try`
    /// with no `catch`.
    catch: Option<CatchHandler>,
    /// The name a `catch` binds, empty when there is no `catch` to bind it.
    catch_var: String,
    /// The kind a typed `catch` matches: the outer `Option` is `None` for an
    /// untyped handler and for a `try` with no `catch`, and the inner one is the
    /// kind — or `None` for a catch block naming a kind this build does not know.
    ///
    /// Read off the catch block's parameter list where `TRY` installs the
    /// handler, and asked once per failure. The outer `Option` rather than a
    /// kind that matches everything, because `Error` is a kind a program writes
    /// and means every failure: a typed handler that catches everything still
    /// binds the failure, where an untyped one binds the word `error`, and one
    /// flag cannot say which of the two a handler is.
    ///
    /// The inner `Option` rather than a single kind, because the two absences
    /// are opposites. A kind this build does not know is a `.rbc` written by a
    /// build that had one, and its handler matches *no* failure: reading it as
    /// no kind at all would widen a handler the writer narrowed into one that
    /// catches everything, which is the opposite of what it says. It cannot be
    /// written by the frontend today — the parser refuses a name outside the
    /// closed list — so it is a `.rbc` from elsewhere, and a handler that does
    /// nothing is the honest reading of it.
    catch_kind: Option<Option<FailureKind>>,
    /// The `finally` body, or `None` for a `try` with no `finally`.
    finally: Option<(Arc<Chunk>, Vec<u32>)>,
    /// The operand stack height the protected code started at, which is what the
    /// handlers start from.
    stack_base: usize,
    /// How many loops were running when the protected code started, so a handler
    /// does not inherit a sequence the failed code left half drawn.
    loop_base: usize,
    /// The frame whose block this `try` was written in, and the offset of its
    /// `TRY` in that block.
    ///
    /// Together they say which instructions this handler protects, which is what
    /// tells a `break` leaving a loop whether it has left this region too. A
    /// `try` the loop is written *inside* is protected code the jump lands back
    /// in, so its handler stays installed; a `try` written inside the loop body
    /// is protected code the jump goes past, so its handler does not.
    frame: usize,
    start: u32,
    /// How many local scopes were open when `TRY` ran.
    ///
    /// An arm's pattern scope belongs to the arm, not to a `catch` or `finally`
    /// written outside it: truncating back to this height closes any scope the
    /// protected code opened (a `when` arm in progress) while keeping one that
    /// was already open when the `try` was entered.
    locals_base: usize,
}

/// One `might fail` whose guarded code is still running.
///
/// A guard is the bytecode of `might fail <call>`: a failure inside the region
/// is discarded and the value `nothing` is produced at the recovery offset
/// instead of leaving the program. It is a stack of its own rather than a
/// [`Handler`] because it has no `catch` and no `finally` to run — the only
/// thing a failure does here is stop, and the compiler emits the recovery code
/// as ordinary instructions the instruction pointer is moved to.
#[derive(Clone, Copy)]
struct Guard {
    /// The frame the guarded code runs in, and the offset of the guard itself,
    /// so a guard is only reachable while its own frame is still on the stack.
    frame: usize,
    start: u32,
    /// The operand stack height before the guarded expression's own operands
    /// were pushed, which the partial values of a failure are dropped back to.
    stack_base: usize,
    /// How many loops were running when the guard was installed, so a failure
    /// does not inherit a sequence the guarded code left half drawn.
    loop_base: usize,
    /// How many handlers were installed, so a failure is handed to a `try`
    /// written outside the guard rather than to one it has already left.
    handler_base: usize,
    /// The offset the instruction pointer continues at when the guarded code
    /// fails: the recovery code, which leaves `nothing` on the stack.
    target: u32,
    /// How many test assertions had failed when the guard was installed.
    ///
    /// A count rather than a yes/no, because the question the guard has to answer
    /// is whether the failure in hand is a test result *this guard's expression
    /// recorded* — and a boolean cannot say that once one has been recorded
    /// already. With a boolean, a second failing `expect` inside a guard that was
    /// installed after a first one failed compared equal to "already asserted",
    /// so the guard took the failure and reported a red test green. Comparing
    /// counts tells the two apart: a count that has gone up is a new result.
    /// See [`BytecodeVm::handle_guard`].
    assertions_before: usize,
}

/// One `object` declaration being assembled. Its body declares the fields and
/// the methods, and the type is registered when the body finishes.
struct ObjectPending {
    name: String,
    parent: Option<String>,
    fields: Fields,
    methods: Fields,
}

/// How many record shapes one `LOAD_PROPERTY` site remembers.
///
/// One way is enough for a monomorphic site; a site inside a loop that reads two
/// record types in turn is polymorphic and needs one entry per shape before it
/// starts evicting. Four covers the common cases without letting a site that
/// sees many shapes grow without bound.
const INLINE_CACHE_WAYS: usize = 4;

/// How many property sites the direct-mapped cache table holds.
///
/// A power of two so the slot is a mask, not a division. Two sites that hash to
/// one slot evict each other and simply miss; the lookup is still correct
/// because the site key and the cached offset are both checked.
const INLINE_CACHE_SLOTS: usize = 256;

/// One cached field offset for one record shape at one property site.
#[derive(Clone, Copy)]
struct PropertyCacheEntry {
    /// The interned shape id of the record's layout. A record whose layout
    /// changes answers a different shape and misses; a copied storage with the
    /// same key order keeps the shape and hits.
    shape: usize,
    /// The index the field occupies in that storage at the time it was cached.
    index: usize,
}

/// The shapes one `LOAD_PROPERTY` site has seen, and where its field was.
#[derive(Clone)]
struct PropertyCache {
    /// The chunk and constant that name this site's field. A different pair in
    /// the same slot is a collision and is replaced rather than merged.
    site: (usize, u32),
    entries: [PropertyCacheEntry; INLINE_CACHE_WAYS],
    /// How many of `entries` are live.
    len: usize,
    /// The entry a fifth shape replaces.
    next: usize,
}

impl PropertyCache {
    fn new(site: (usize, u32)) -> Self {
        Self {
            site,
            entries: [PropertyCacheEntry { shape: 0, index: 0 }; INLINE_CACHE_WAYS],
            len: 0,
            next: 0,
        }
    }

    fn position(&self, shape: usize) -> Option<usize> {
        self.entries[..self.len]
            .iter()
            .position(|entry| entry.shape == shape)
    }

    fn insert(&mut self, shape: usize, index: usize) {
        if let Some(position) = self.position(shape) {
            self.entries[position].index = index;
        } else if self.len < INLINE_CACHE_WAYS {
            self.entries[self.len] = PropertyCacheEntry { shape, index };
            self.len += 1;
        } else {
            let slot = self.next % INLINE_CACHE_WAYS;
            self.entries[slot] = PropertyCacheEntry { shape, index };
            self.next = (self.next + 1) % INLINE_CACHE_WAYS;
        }
    }

    fn remove(&mut self, shape: usize) {
        if let Some(position) = self.position(shape) {
            self.entries[position] = self.entries[self.len - 1];
            self.len -= 1;
        }
    }
}

/// The direct-mapped slot for one property site.
fn property_cache_slot(site: (usize, u32)) -> usize {
    let (chunk, arg) = site;
    ((chunk >> 4)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add((arg as usize).wrapping_mul(0x85EB_CA6B)))
        & (INLINE_CACHE_SLOTS - 1)
}

/// One `object` declaration, after its parent has been merged into it.
#[derive(Clone)]
struct ObjectType {
    /// The object this one extends, kept so that a child can be resolved
    /// against its own parent after a later declaration changes nothing.
    parent: Option<String>,
    fields: Fields,
    methods: Fields,
}

/// One active call: a block being run.
struct Frame {
    /// The compiled program the block belongs to. A frame may be running a
    /// module's chunk rather than the program's own.
    chunk: Arc<Chunk>,
    /// Child-block indexes from that program's `main`, to the block being run.
    path: Vec<u32>,
    /// The next instruction to run. `usize::MAX` once the frame has returned.
    ip: usize,
    /// The operand stack height this frame started at.
    stack_base: usize,
    /// How many loops and handlers were active when it started.
    loop_base: usize,
    handler_base: usize,
    /// The scope stack height when it started.
    locals_base: usize,
    /// Whether this frame is running an `object` body.
    object_body: bool,
    /// How many `object` declarations were being assembled when this frame
    /// started. A frame that opened a declaration holds one more than its
    /// caller did, and a frame that is *discarded* by a `catch` gives its
    /// declarations back — see [`BytecodeVm::pending_objects`].
    pending_base: usize,
    /// The `module ... end` declaration this frame is running the body of, or
    /// `None` for every other frame.
    ///
    /// The frame is what carries the declaration's name, because a module body
    /// is published when the frame finishes — and a frame that a failure
    /// discards rather than finishes has to unregister the module rather than
    /// leave it half-declared, which needs the name here too.
    module_body: Option<String>,
    /// The names the module declaration in `module_body` publishes, read out of
    /// the body block's leading `EXPORT` run when the declaration began. Empty
    /// for every other frame, and for a module that publishes nothing — which is
    /// what a body with no `export` at all says.
    module_exports: Vec<String>,
    /// The package capability scope a declared module body runs under, when its
    /// manifest declared one. Dropped with the frame, so the scope ends when
    /// the module body leaves the stack through any path.
    package_guard: Option<crate::capability::PackageGuard>,
    /// Whether this frame is a user call, which is what the call-depth limit
    /// counts.
    is_call: bool,
    /// The loop this block was written inside, when it was inside one.
    ///
    /// Recorded when the frame is pushed, from the instruction that entered it —
    /// the `TEST` or `DEF_OBJECT` for a block, the `TRY` for a `catch` or a
    /// `finally` — so that a `break` in the body names the loop enclosing that
    /// instruction rather than refusing. `None` for a frame that is not written
    /// inside a loop, and for a call: a function body is not lexically inside the
    /// loop that called it, so a `break` there is refused rather than reaching out
    /// and ending the caller's turn. See [`LoopOwner`].
    loop_owner: Option<LoopOwner>,
    /// Whether a `STORE` here writes a global rather than a local — a module's
    /// bindings are the importing program's globals, exactly as they are for the
    /// tree-walking VM.
    globals_only: bool,
    /// The local scope a fresh `set` inside a module body belongs to: the
    /// module's own scope for the frame running that body, or a call's own
    /// scope for a function frame entered from it. A handler or pattern scope
    /// opened inside that body is transient and inherits the enclosing durable
    /// scope, matching the tree-walking VM's `durable_scope`.
    durable_scope: Option<usize>,
    /// The loops in this block, found once when the frame was pushed.
    sites: Vec<LoopSite>,
    /// The block's slot in [`BytecodeVm::numeric_blocks`], resolved on the
    /// first loop `ADD`. Shared by every frame that runs the same block, so
    /// repeated calls keep what the loop has learned.
    numeric_block: Option<usize>,
    /// Whether this frame has been charged to the hot-block invocation
    /// counters yet. A frame is counted when it first executes an instruction,
    /// so creating and discarding an empty block does not inflate invocations.
    entered: bool,
    /// The block's slot in [`BytecodeVm::block_profiles`], resolved on the
    /// first entered instruction. Shared by every frame running the same block.
    hot_block: Option<usize>,
    /// The decorated function this frame's eventual value belongs to, and the
    /// arguments it was called with. `None` for a call that is not decorated.
    cache: Option<(FunctionValue, Vec<Value>)>,
    /// A higher-order list call this frame started and has not finished.
    ///
    /// The call's callee is always the frame directly above this one, because
    /// the frame is blocked at the `CALL` until every element has been handled
    /// — so "is this frame running one?" needs no index and no counter. A frame
    /// that started a call and is then abandoned by a failure gives it up with
    /// itself; see [`BytecodeVm::start_list_call`].
    pending_list_call: Option<PendingListCall>,
    /// Scalar replacement for non-escaping temporary records in this frame's
    /// block, when the block has at least one eligible binding.
    sra: Option<SraFrame>,
}

/// The scalar slots for one frame's scalar-replaced temporary records.
struct SraFrame {
    plan: Arc<SraPlan>,
    states: Vec<SraState>,
}

/// A block's cached scalar-replacement plan. The chunk is held so its address
/// cannot be reused by a different chunk while this cache entry is alive.
struct CachedSraPlan {
    chunk: Arc<Chunk>,
    plan: Option<Arc<SraPlan>>,
}

/// One compiled OSR block, cached for the current run.
///
/// The chunk is held so its address cannot be reused by a different chunk
/// while this cache entry is alive. A block that fails to compile is cached as
/// `None`, and a loop header the compiled program rejects is recorded in
/// `rejected_sites`, so a backedge never repeats the compile/verify cost.
struct OsrBlockCache {
    _chunk: Arc<Chunk>,
    program: Option<NativeProgram>,
    rejected_sites: HashSet<(u32, u32)>,
}

/// One candidate record's scalar state inside a frame.
struct SraState {
    /// Whether a literal has run and the scalar slots currently stand for the
    /// binding. Before that, any read uses the ordinary dynamic lookup.
    active: bool,
    /// Where the active binding lives, resolved when its `STORE` ran. A
    /// candidate is only activated when that target is a global; this records
    /// the resolved target so materialisation writes back to the same table.
    target: StoreTarget,
    /// The field values in the candidate's literal insertion order.
    slots: Vec<Option<Value>>,
}

/// Which higher-order list call is in progress.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingListKind {
    Map,
    Filter,
    Reduce,
}

/// A higher-order list call in progress: what is left to apply the function
/// to, what it has answered so far, and the function itself.
///
/// Held by the frame that wrote the `CALL` rather than by the callee, so the
/// element that just finished hands over to the next one from where the call
/// was started. See [`BytecodeVm::start_list_call`] for why that is not a Rust
/// stack.
struct PendingListCall {
    items: SmallList,
    next: usize,
    results: Vec<Value>,
    function: FunctionValue,
    kind: PendingListKind,
    accumulator: Option<Value>,
    current: Option<Value>,
    /// The consumed receiver node kept as an empty list shell so a unique
    /// `map`/`filter` can restore the transformed items into the same node and
    /// reuse its buffer. `None` means the receiver was shared and the call must
    /// build a fresh result list without mutating the alias.
    reuse_receiver: Option<Value>,
    /// Number of items a unique in-place `filter` has compacted so far.
    write: usize,
}

/// How many times a loop's `ADD` site must see the same numeric kind before
/// the VM switches it to a specialized opcode.
const NUMERIC_SPECIALIZATION_THRESHOLD: u32 = 8;

/// The numeric representation a specialized `ADD` fast path was chosen for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NumericKind {
    /// Both operands are exact whole numbers that fit an `i64`.
    Int,
    /// Both operands are numbers, at least one of them not an `i64` integer.
    Float,
}

/// What the VM has learned about one `ADD` site inside a loop.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum NumericSpec {
    /// Not enough evidence yet, or a guard failed and the site deoptimized.
    #[default]
    Unseen,
    /// The site has seen `count` consecutive operations of one kind.
    Monomorphic { kind: NumericKind, count: u32 },
    /// The site runs the fast path for `kind` and guards every execution.
    Specialized(NumericKind),
}

/// Numeric feedback for one code block's `ADD` sites, shared by every frame
/// running that block.
#[derive(Default)]
struct NumericFeedback {
    /// The `(ip, spec)` pairs actually seen, sorted by instruction offset.
    /// Only touched sites are stored, so a block with no loop addition costs
    /// nothing and a loop site costs one entry regardless of block length.
    sites: Vec<(usize, NumericSpec)>,
}

impl NumericFeedback {
    /// The feedback for the instruction at `ip`, `Unseen` when untouched.
    fn get(&self, ip: usize) -> NumericSpec {
        match self.sites.binary_search_by_key(&ip, |&(at, _)| at) {
            Ok(index) => self.sites[index].1,
            Err(_) => NumericSpec::Unseen,
        }
    }

    /// Records `spec` for the instruction at `ip`, removing the entry again
    /// when a guard reset returns it to `Unseen`.
    fn set(&mut self, ip: usize, spec: NumericSpec) {
        match self.sites.binary_search_by_key(&ip, |&(at, _)| at) {
            Ok(index) => {
                if spec == NumericSpec::Unseen {
                    self.sites.remove(index);
                } else {
                    self.sites[index].1 = spec;
                }
            }
            Err(index) => {
                if spec != NumericSpec::Unseen {
                    self.sites.insert(index, (ip, spec));
                }
            }
        }
    }
}

/// The key naming one block for shared per-block feedback and counters: the
/// chunk's address plus a hash of the block's path within it.
///
/// A collision can only make two blocks share feedback or counters, and every
/// fast path guards its own operands, so it cannot change a result or failure.
fn block_key(chunk: &Arc<Chunk>, path: &[u32]) -> (usize, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash ^= path.len() as u64;
    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    for segment in path {
        hash ^= u64::from(*segment);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (Arc::as_ptr(chunk) as usize, hash)
}

/// The `Span` a failure at `line:column` is reported against. A `0` line or
/// column is a synthetic instruction the compiler inserted, and has no source
/// position to name.
fn instruction_span(line: u32, column: u32) -> Span {
    Span::new(line as usize, column as usize)
}

/// The `BinaryOp` an arithmetic opcode stands for.
///
/// The operators are the parser's own enum rather than a second copy, which is
/// what makes a bytecode `ADD` and a tree-walked `+` the same operation instead
/// of two that agree today.
fn binary_operator(opcode: Opcode) -> &'static BinaryOp {
    static ADD: BinaryOp = BinaryOp::Add;
    static SUB: BinaryOp = BinaryOp::Sub;
    static MUL: BinaryOp = BinaryOp::Mul;
    static DIV: BinaryOp = BinaryOp::Div;
    static MOD: BinaryOp = BinaryOp::Mod;
    static EQUAL: BinaryOp = BinaryOp::Equal;
    static NOT_EQUAL: BinaryOp = BinaryOp::NotEqual;
    static LESS: BinaryOp = BinaryOp::Less;
    static LESS_EQUAL: BinaryOp = BinaryOp::LessEqual;
    static GREATER: BinaryOp = BinaryOp::Greater;
    static GREATER_EQUAL: BinaryOp = BinaryOp::GreaterEqual;
    static AND: BinaryOp = BinaryOp::And;
    static OR: BinaryOp = BinaryOp::Or;
    static IN: BinaryOp = BinaryOp::In;
    match opcode {
        Opcode::Add => &ADD,
        Opcode::Sub => &SUB,
        Opcode::Mul => &MUL,
        Opcode::Div => &DIV,
        Opcode::Mod => &MOD,
        Opcode::Equal => &EQUAL,
        Opcode::NotEqual => &NOT_EQUAL,
        Opcode::Less => &LESS,
        Opcode::LessEqual => &LESS_EQUAL,
        Opcode::Greater => &GREATER,
        Opcode::GreaterEqual => &GREATER_EQUAL,
        Opcode::And => &AND,
        Opcode::Or => &OR,
        _ => &IN,
    }
}

/// The exact `i64` a `number` holds, when it is a whole number in range.
///
/// Redblue numbers are `f64`, so only whole numbers inside `i64`'s range can
/// take the integer fast path. Negative zero is excluded because adding it
/// through `i64` would lose the sign bit that IEEE-754 addition preserves.
fn exact_i64(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    if !number.is_finite() || number.fract() != 0.0 {
        return None;
    }
    if number == 0.0 && number.is_sign_negative() {
        return None;
    }
    // -2^63 is exactly representable and is `i64::MIN`; 2^63 is one past
    // `i64::MAX`, so the upper bound is exclusive.
    if number < -9_223_372_036_854_775_808.0 || number >= 9_223_372_036_854_775_808.0 {
        return None;
    }
    Some(number as i64)
}

/// The numeric kind an `ADD` site's operands are worth specializing for.
fn numeric_kind(left: &Value, right: &Value) -> Option<NumericKind> {
    if left.as_number().is_some() && right.as_number().is_some() {
        if exact_i64(left).is_some() && exact_i64(right).is_some() {
            Some(NumericKind::Int)
        } else {
            Some(NumericKind::Float)
        }
    } else {
        None
    }
}

/// The result of `ADD_INT`, or `None` when the operands need the generic path.
fn add_int_fast(left: &Value, right: &Value) -> Option<Value> {
    let left = exact_i64(left)?;
    let right = exact_i64(right)?;
    let sum = left.checked_add(right)?;
    Some(Value::Number(sum as f64))
}

/// The result of `ADD_NUM`, or `None` when the operands need the generic path.
fn add_num_fast(left: &Value, right: &Value) -> Option<Value> {
    let (Some(left), Some(right)) = (left.as_number(), right.as_number()) else {
        return None;
    };
    let sum = left + right;
    if sum.is_finite() {
        Some(Value::Number(sum))
    } else {
        None
    }
}

/// The `UnaryOp` a unary opcode stands for.
fn unary_operator(opcode: Opcode) -> &'static UnaryOp {
    static NEG: UnaryOp = UnaryOp::Neg;
    static NOT: UnaryOp = UnaryOp::Not;
    match opcode {
        Opcode::Neg => &NEG,
        _ => &NOT,
    }
}

/// The paths an `import` of `name` is looked for under `root`, in order — the
/// version the manifest there pins it to first, then the same candidates, in the
/// same order, as the tree-walking VM uses. That includes the package's own
/// `src/` directory: it is where a package's `main` module lives, and a test
/// run from the package root imports it by name.
///
/// `pinned` is handed in rather than looked up. A program is answered from one
/// manifest, so this VM resolves it once — [`BytecodeVm::pins`] — and every
/// `IMPORT` it runs is answered from that one resolution, as the analyzer's are
/// and as the tree-walking VM's are. Asked per import, this was a manifest read
/// and a `modules/*/*` directory scan per `IMPORT` instruction, against the same
/// answer each time.
///
/// The paths it returns are **rooted** — already joined to `root` — because that
/// is the text a filesystem is asked about. On `wasm32-unknown-unknown` the
/// filesystem is a map from path text to bytes, so a `std::fs` probe here would
/// compile, pass every native test, and find no module there at all.
fn module_paths(root: &std::path::Path, pinned: Option<&str>, name: &str) -> Vec<String> {
    crate::runtime::module_search_candidates(pinned, name)
        .into_iter()
        .map(|path| crate::vfs::rooted(root, &path))
        .collect()
}

/// Where the `try` name a file wrote splits into the two names it carries.
///
/// `CALL_METHOD` carries `receiver.method` and `SET_PROPERTY` carries
/// `object.property`. A name with no dot in it is the one shape the language
/// does not have: a method call whose receiver was an expression rather than a
/// name.
fn split_dotted(name: &str) -> Option<(&str, &str)> {
    name.find('.').map(|dot| (&name[..dot], &name[dot + 1..]))
}

/// The names [`stdlib::builtins_for`] binds for `profile`, cached because each
/// profile's set never changes.
///
/// `user_bindings` asks this question every time a session switches back from
/// the bytecode VM, and building the whole builtin table to answer it would
/// allocate the same owned names on every switch. The cache is per profile:
/// under `core`, a name that only `full` binds is the program's own binding and
/// must cross engines rather than be filtered out as if it were a builtin.
fn builtin_names(profile: stdlib::StdlibProfile) -> &'static HashSet<String> {
    static CORE: OnceLock<HashSet<String>> = OnceLock::new();
    static FULL: OnceLock<HashSet<String>> = OnceLock::new();
    let names = match profile {
        stdlib::StdlibProfile::Core => &CORE,
        stdlib::StdlibProfile::Full => &FULL,
    };
    names.get_or_init(|| stdlib::builtins_for(profile).into_keys().collect())
}

/// Where a plain `STORE` lands, so a rolled-back multiple assignment can put
/// the previous binding back where it came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreTarget {
    Global,
    Local(usize),
    None,
}

/// One plain `STORE` a multiple assignment has already written successfully.
///
/// The compiler emits a multiple assignment as a run of consecutive `STORE`s.
/// The run is one statement, so a constant among its names must refuse the
/// whole statement rather than leave the names stored before it bound. Keeping
/// the previous value of each write lets the VM undo the run if a later
/// `STORE` refuses.
struct PendingStore {
    target: StoreTarget,
    name: String,
    previous: Option<Value>,
    previous_explicit_nothing: bool,
}

/// The most store-name strings kept for reuse. The pool stays small no matter
/// how many names a wide multiple assignment or a long session has released.
const MAX_RECYCLED_STORE_NAMES: usize = 16;

/// One table write an `import` made, with what the table held before it.
///
/// Restoring an import replays these in reverse. That records only the keys the
/// module actually wrote, rather than copying every table on every import.
enum ImportUndo {
    Global {
        name: String,
        previous: Option<Value>,
    },
    ExplicitNothing {
        name: String,
        was_explicit: bool,
    },
    Constant {
        name: String,
        was_bound: bool,
    },
    PublishedMember {
        name: String,
        was_published: bool,
    },
    Object {
        name: String,
        previous: Option<ObjectType>,
    },
    Module {
        name: String,
        previous: Option<Arc<Program>>,
    },
    ModuleAlias {
        name: String,
        previous: Option<String>,
    },
    DeclaredModule {
        name: String,
        previous: Option<DeclaredModule>,
    },
}

/// Number of loop backedges a loop must execute before the IR lowering pass
/// runs for its block. A threshold of `0` disables lowering while still
/// counting invocations and backedges.
pub const DEFAULT_HOT_LOOP_THRESHOLD: u32 = 1_000;

/// The outcome of the hot-loop IR lowering pass for one loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopLowering {
    /// The loop has not reached the threshold yet, or lowering is disabled.
    Pending,
    /// The verified SSA/IR lowering pass succeeded.
    Lowered {
        blocks: usize,
        instructions: usize,
        values: usize,
    },
    /// The lowering pass refused this block; the VM keeps interpreting its
    /// bytecode unchanged.
    Fallback { reason: String },
}

/// Execution counters for one loop inside a compiled block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopHotness {
    /// The loop's header instruction offset.
    pub top: u32,
    /// The backward jump instruction offset that ends each turn.
    pub back_edge: u32,
    /// How many times the backward edge executed during this run.
    pub backedges: u64,
    /// Whether the hot-loop lowering pass has run for this loop.
    pub lowering: LoopLowering,
}

/// Execution counters for one compiled block, shared across all frames that
/// run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockHotness {
    /// The chunk ordinal this block belongs to.
    pub chunk: usize,
    /// Child-block indexes from the chunk's `main`; empty for `main`.
    pub path: Vec<u32>,
    /// The block's declaration name.
    pub name: String,
    /// How many times a frame of this block has been entered.
    pub invocations: u64,
    /// One counter per loop in the block, in source-offset order.
    pub loops: Vec<LoopHotness>,
}

/// Invocation count for one compiled chunk in the current run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkInvocation {
    /// The chunk's ordinal in first-seen order within this run.
    pub chunk: usize,
    /// How many times the chunk was entered during this run.
    pub invocations: u64,
}

/// Runs a compiled Redblue program.
pub struct BytecodeVm {
    /// The standard library this VM binds and resolves calls into. `Full` unless
    /// a caller selected `Core`; see [`crate::stdlib::StdlibProfile`].
    profile: crate::stdlib::StdlibProfile,
    /// The directory modules are resolved from: where the `redblue.manifest`
    /// that pins them is, and what every path an `import` returns is read
    /// against.
    ///
    /// Data rather than process state, which is what makes a program testable
    /// away from the working directory. `BytecodeVm::new_in` sets it to the
    /// directory the program was found beside, so this VM and
    /// [`crate::analyzer::analyze_in`] read one manifest between them; `new`
    /// sets it to `.`, which is what a program run as itself resolves from.
    root: std::path::PathBuf,
    /// The pins of the manifest in `root`, resolved once for this run and
    /// answered to every `IMPORT` it runs.
    ///
    /// Not a global cache: it is held by the VM running *this* program, so two
    /// programs in one process — and two roots — keep their own pins.
    pins: crate::manifest::Pins,
    globals: HashMap<String, Value>,
    /// The qualified member names this VM published, so a REPL switching back
    /// to the tree-walker can hand over the session's own bindings without also
    /// handing over the qualified spellings the user never wrote.
    published_members: HashSet<String>,
    /// The names bound by a `constant` declaration. The value lives in
    /// [`BytecodeVm::globals`] so a read resolves through one name-resolution
    /// path; what this table adds is the refusal to rebind the name.
    constants: HashSet<String>,
    /// The live local scopes, outermost first. A call's parameters are the
    /// innermost scope, and a closure pushes the scopes it captured above its
    /// caller's frames — see [`BytecodeVm::call_function`].
    locals: Vec<CapturedScope>,
    /// Expanded module runtime views, keyed by the raw module scope address and
    /// holding weak handles to both the raw scope and the expanded view.
    ///
    /// The raw scope holds raw module functions so it cannot form a reference
    /// cycle; expanding it attaches the scope to each sibling function, so the
    /// expanded view holds the raw scope strongly. Keeping the cached view
    /// weakly means the cache itself cannot pin the raw scope after the last
    /// program-reachable function using it is gone, and dead entries are pruned
    /// on the next miss. The raw weak handle proves a cache hit still belongs
    /// to the live scope at that address, so a freed scope whose address was
    /// reused cannot serve a stale expansion; the map is cleared at each run
    /// boundary.
    module_runtime_scopes: HashMap<usize, (std::sync::Weak<CapturedScope>, WeakCapturedScope)>,
    /// The lines `say` has produced. Printed when the program finishes, which is
    /// where the tree-walking VM prints them too, so a program that mixes `say`
    /// and `print` writes its lines in the same order either way.
    ///
    /// Bounded by [`BytecodeVm::output_bytes`] and [`BytecodeVm::output_full`];
    /// see [`BytecodeVm::charge_output`].
    output: Vec<String>,
    /// How many bytes [`BytecodeVm::output`] holds, the newline
    /// [`BytecodeVm::run`] will append to each line included. The tree-walking
    /// VM keeps the same counter under the same name for the same reason.
    output_bytes: usize,
    /// Whether [`BytecodeVm::charge_output`] has already stopped a `say` in this
    /// run, and stops every later one with it. See
    /// [`crate::interpreter::Vm::output_full`], which this mirrors so the two
    /// engines stop at the same point in the same program.
    output_full: bool,
    /// Ordered output admission for the parallel collection chunk this VM is
    /// executing, when it is a collection worker.
    output_gate: Option<crate::parallel::OutputGateHandle>,
    /// Shared speculative step budget of the collection hierarchy this VM
    /// belongs to, so nested collection loops reuse one aggregate work cap.
    collection_work: Option<Arc<crate::parallel::CollectionWorkBudget>>,
    /// The aggregate speculative work cap this VM's own statements charge when
    /// it is a speculative collection chunk worker.
    speculative_work: Option<Arc<crate::parallel::CollectionWorkBudget>>,
    /// Whether this VM executes a worker of a `parallel` collection pipeline.
    /// A collection worker cannot use channels even through an outer helper.
    parallel_collection_worker: bool,
    /// Every `object` declaration, by type name. See [`ObjectType`].
    objects: HashMap<String, ObjectType>,
    /// The modules an `import` has already run, by the name the program wrote,
    /// with the parsed program each one was read from.
    ///
    /// A module is run once, because running it twice declares its names twice:
    /// a `constant` cannot be declared twice at all, so a second `import` of the
    /// same module would fail on the module's own first declaration. The
    /// tree-walking VM keeps the parsed program here for the same reason — see
    /// [`crate::interpreter::Vm::load_module`], which answers the second import with a
    /// no-op. Keeping the program, not only the name, is what lets a REPL hand
    /// the language context built here to the tree-walker when the session
    /// switches back.
    modules: HashMap<String, Arc<Program>>,
    /// The name each imported module is called by, to the module it names.
    ///
    /// An `import X as Y` binds `Y`, and a call written `Y.member` has to reach
    /// the same function `X.member` does — which is a function named
    /// `X_member`, not `Y_member`. The tree-walking VM keeps the same table; see
    /// [`crate::interpreter::Vm`]'s `module_aliases`.
    module_aliases: HashMap<String, String>,
    /// Names a program assignment explicitly bound to `nothing` at global
    /// scope. An import installs a module name as `nothing` as a placeholder,
    /// but an explicit `set Module to nothing` shadows that placeholder, so a
    /// module property read on the name behaves as a read on `nothing` instead
    /// of resolving the module namespace.
    explicit_nothing_bindings: HashSet<String>,
    /// The alias an `IMPORT` is about to bind through the following `STORE`, so
    /// that import placeholder binding is not mistaken for an explicit `set` to
    /// `nothing`.
    pending_import_placeholder: Option<String>,
    /// Every `module` declaration that has run, by module name.
    ///
    /// An entry is what a second declaration of the same name is refused
    /// against, what `is_module_name` counts, and what an `import` of the name
    /// finds in place of a file. The tree-walking VM keeps the same table; see
    /// [`crate::interpreter::Vm`].
    declared_modules: HashMap<String, DeclaredModule>,
    /// How many `module` bodies are running. Above zero a `set` binds in the
    /// module's own scope rather than becoming a global, which is what makes a
    /// module declaration a boundary rather than a run of top-level statements.
    module_depth: usize,
    /// The chain of modules currently being loaded, outermost first.
    ///
    /// A module that reaches one already in the chain is a cycle. See
    /// [`BytecodeVm::import`].
    importing: Vec<String>,
    expectation_failure: Option<crate::testing::assertions::TestAssertionError>,
    /// How many test assertions have failed on this run.
    ///
    /// The *count* of failures rather than whether one is recorded, because a
    /// guard has to tell a failure of its own expression from a test result that
    /// expression recorded — and once a first result exists, "is one recorded?"
    /// answers yes for every later failure too, including ones with nothing to do
    /// with it. The count goes up once per failed `expect`, so a guard can tell
    /// whether *this* region recorded a new one. See [`Guard::assertions_before`].
    assertions_failed: usize,
    current_span: Span,
    /// The operand stack. Every block is entered with an empty one; the bases
    /// live in [`Frame`].
    stack: Vec<Value>,
    /// The active call frames, the program's own at the bottom.
    frames: Vec<Frame>,
    /// The loops currently running, innermost last.
    loops: Vec<Loop>,
    /// The `try` handlers currently installed, innermost last.
    handlers: Vec<Handler>,
    /// The `might fail` guards currently installed, innermost last.
    guards: Vec<Guard>,
    /// The `object` declarations the open object bodies are assembling,
    /// outermost first.
    ///
    /// A **stack**, not a slot. Two things nest: an `object` declared inside
    /// another `object`'s body is a second declaration being assembled while the
    /// first is still open, and a `has` field's `default` is compiled as an
    /// ordinary expression, so it may call a function that declares an object of
    /// its own while the enclosing one declares its next field. One slot let the
    /// inner declaration take the outer one's place, so the outer body's
    /// `DefField` wrote into the inner type and the outer body then finished a
    /// declaration that was gone. See [`BytecodeVm::finish_object`].
    pending_objects: Vec<ObjectPending>,
    /// What the last frame to finish produced.
    outcome: Value,
    /// How many `BREAK` instructions have been dispatched, including one that
    /// was then refused for having no loop around it. See
    /// [`BytecodeVm::loop_control_counts`].
    break_instructions: usize,
    /// How many `SKIP` instructions have been dispatched, on the same terms as
    /// [`BytecodeVm::break_instructions`].
    skip_instructions: usize,
    call_depth: usize,
    max_call_depth: usize,
    steps: usize,
    /// A countdown to the next mid-run cycle-collection check. A long-running
    /// loop that builds and drops a cycle each turn must not pin every dropped
    /// cycle until the run returns; see
    /// [`crate::value::CYCLE_COLLECTION_INTERVAL`].
    cycle_countdown: usize,
    max_steps: usize,
    max_iterations: usize,
    /// Whether [`BytecodeVm::run`] prints what the program said.
    ///
    /// On by default, because `rb vm` is the only way most callers run a `.rbc`
    /// and a program that printed nothing is indistinguishable from one that was
    /// never run. A caller that runs a program as a *library* — a differential
    /// harness comparing two engines — turns it off, because the lines it wants
    /// are the ones [`BytecodeVm::take_output`] hands back and a test run that
    /// interleaved a program's own output with the failure report is a test run
    /// nobody can read.
    echo: bool,
    /// Whether a `break` or a `skip` has moved a frame that is not the one the
    /// instruction ran in — the sign that an abrupt exit has crossed a frame
    /// boundary.
    ///
    /// Read by [`BytecodeVm::drive`] when it stops, which is the body that was
    /// running when the exit happened, and nowhere else: a `catch` or `finally`
    /// body is driven by its caller, and that caller has to know whether the
    /// region it was going to resume is one the program has already gone past.
    /// See [`Exit::Left`].
    abrupt_exit: bool,
    /// The value a `give back` or `return` is unwinding with, and the call frame
    /// it belongs to. `None` for an ordinary run.
    ///
    /// Held here rather than handed straight to the target frame so a block
    /// body — a `catch`, `finally`, `test` or `object` — can stop one frame at a
    /// time, run the `finally` bodies it passes through, and let the driver that
    /// owns the target deliver the value. See [`Exit::Returned`].
    pending_return: Option<Value>,
    /// The index of the call frame [`BytecodeVm::pending_return`] belongs to.
    return_target: Option<usize>,
    /// The frames running `finally` bodies right now, outermost first.
    ///
    /// A failure that a handler *below* a cleanup takes discards the cleanup's
    /// frame without finishing it. The return the cleanup was holding must then
    /// be abandoned with it rather than restored afterwards, or it resumes and
    /// skips the code after the `catch`. See [`BytecodeVm::run_finally`].
    active_cleanups: Vec<usize>,
    /// The cleanup frames a handled failure has discarded, so the `run_finally`
    /// that pushed one knows its cleanup did not complete.
    aborted_cleanups: Vec<usize>,
    /// Whether a failure is between [`BytecodeVm::handle_failure`] and the `catch`
    /// or `finally` body it is running.
    ///
    /// The `finally` a `break` in a `catch` body is owed runs inside this window,
    /// and it reads the loop's variable as the tree-walking VM reads it — still
    /// bound, because the turn the `break` stopped has not ended yet. See
    /// [`BytecodeVm::put_back_binding`].
    handling_failure: bool,
    /// The handler stack depth below which an enclosing `try` must not take a
    /// failure while a `catch` or `finally` body is running.
    ///
    /// The body's own `finally` is owed before the failure reaches a handler
    /// outside this `try`, so the search starts at this floor. A `try` written
    /// inside the body pushes above it and still handles its own failures.
    handler_floor: usize,
    /// The guard stack depth below which an enclosing `might fail` must not take
    /// a failure while a handler body is running, for the same reason.
    guard_floor: usize,
    /// Loop-variable bindings waiting for the failure handling that owes them —
    /// see [`BytecodeVm::put_back_binding`].
    deferred_bindings: Vec<LoopVariable>,
    /// Per-turn loop scopes waiting for the failure handling that owes them, for
    /// the same reason and by the same rule as [`BytecodeVm::deferred_bindings`].
    deferred_scopes: Vec<usize>,
    /// The plain stores of the multiple assignment being executed, oldest
    /// first. Cleared when the run ends or rolled back when a later store in
    /// the run refuses. See [`PendingStore`].
    pending_stores: Vec<PendingStore>,
    /// Names released when a multiple-assignment run ended, kept so the next
    /// single `STORE` does not allocate a fresh key string on every loop turn.
    recycled_store_names: Vec<String>,
    /// The writes an import in progress has made, oldest first. See
    /// [`ImportUndo`].
    import_undo_log: Vec<ImportUndo>,
    /// Where each running import began in [`BytecodeVm::import_undo_log`],
    /// outermost first.
    import_marks: Vec<usize>,
    /// The inline caches for `LOAD_PROPERTY`, keyed by the chunk and constant
    /// that name the field. A record's field offset is learned on the first read
    /// and reused until the record's storage identity changes.
    property_caches: Vec<Option<PropertyCache>>,
    /// How many property reads a cache served, for the phase's tests and any
    /// caller that wants to see the cache working.
    inline_cache_hits: usize,
    /// How many property reads fell back to the dynamic lookup.
    inline_cache_misses: usize,
    /// Feedback for each block that has run a loop `ADD`, indexed by the
    /// block's slot so frames of one block share what the loop has learned.
    numeric_blocks: Vec<NumericFeedback>,
    /// Each block's slot in `numeric_blocks`, by chunk address and path hash.
    numeric_block_ids: HashMap<(usize, u64), usize>,
    /// How many specialized numeric additions completed on a fast path.
    numeric_fast_path_hits: usize,
    /// How many specialized numeric additions fell back to the generic path.
    numeric_fast_path_fallbacks: usize,
    /// How many `set xs to push(xs, item)` calls the in-place store fast path
    /// completed during the last run.
    fast_push_stores: usize,
    /// Scalar-replacement plans already analysed this run, cached by chunk
    /// address and block path. A `None` plan is cached too, so a called block
    /// without an eligible record literal is not rescanned on every call.
    sra_plans: HashMap<usize, HashMap<Vec<u32>, CachedSraPlan>>,
    /// Compiled OSR blocks for the current run, keyed by chunk address and
    /// block path. A rejected loop header is remembered per site.
    osr_blocks: HashMap<(usize, u64), OsrBlockCache>,
    /// Backedge count at which a hot loop triggers the IR lowering pass.
    /// `0` disables lowering without disabling the counters.
    hot_loop_threshold: u32,
    /// Whether hot-loop invocation and backedge counters are collected at all.
    /// Off skips the profiling work on the interpreter's hot path.
    hot_loop_profiling: bool,
    /// Per-chunk invocation counters for this run, in first-seen order.
    chunk_profiles: Vec<ChunkInvocation>,
    /// Each chunk's slot in `chunk_profiles`, by chunk address.
    chunk_profile_ids: HashMap<usize, usize>,
    /// Per-block invocation and loop-backedge counters for this run.
    block_profiles: Vec<BlockHotness>,
    /// Each block's slot in `block_profiles`, by chunk address and path hash.
    block_profile_ids: HashMap<(usize, u64), usize>,
    /// How many hot-loop IR lowering passes succeeded.
    hot_loops_lowered: usize,
    /// How many hot-loop IR lowering passes fell back to the interpreter.
    hot_loop_lowering_fallbacks: usize,
    /// Whether hot loops may enter compiled native code through OSR.
    osr_enabled: bool,
    /// How many times a hot loop entered native OSR code.
    osr_entries: usize,
    /// How many native OSR runs bailed out to the bytecode VM.
    osr_bailouts: usize,
    /// How many native OSR runs completed without a bailout.
    osr_completions: usize,
    /// Bytecode offsets and reasons of every OSR bailout in this run.
    osr_deopts: Vec<(u32, DeoptReason)>,
    /// How many hot loops were rejected by the OSR entry checks and stayed in
    /// the bytecode VM.
    osr_rejections: usize,
    /// The shared fiber namespace this VM belongs to.
    ///
    /// A root VM owns the program; a fiber's VM inherits a weak reference to
    /// the same one, so nested spawns share the live-fiber budget, handle table
    /// and task table without a task in that table keeping the program alive.
    fiber_program: crate::fiber::FiberProgramRef<FiberTask>,
    /// Fibers spawned in this speculative collection chunk, rolled back if the
    /// chunk is discarded instead of merged. `None` outside a speculative
    /// chunk; a fiber VM inherits its spawner's journal so nested spawns are
    /// rolled back with the chunk that created them.
    fiber_spawn_log: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
    /// The shared channel namespace this VM belongs to. A forked VM shares the
    /// same table so handles created in any task resolve across the program.
    channel_program: std::sync::Arc<crate::channel::ChannelProgram>,
    /// The shared step counter when this VM is a parallel child or runs inside
    /// one. `None` on a root VM, which charges its own `steps` directly.
    shared_steps: Option<crate::parallel::SharedStepBudget>,
    /// The cancellation flag of the parallel scope this VM belongs to, if any.
    cancel_token: Option<Arc<crate::channel::CancelToken>>,
    /// Whether this execution context owns one of the channel subsystem's
    /// runnable slots. Root and parallel-child VMs hold one, and a fiber fork
    /// inherits the resumer's logical slot while it runs inline on that thread.
    holds_runnable_slot: bool,
    /// Whether this VM is the worker side of a fiber.
    in_fiber: bool,
    /// The value a fiber is yielding with, while its worker is suspended at
    /// `fiber.yield`. `None` while the fiber is running or between resumes.
    fiber_yielded: Option<Value>,
    /// The frame whose `CALL_METHOD` is `fiber.yield`, so resuming can deliver
    /// the resume value and step past the call.
    fiber_yield_frame: Option<usize>,
    /// How many nested instruction drivers are active. A top-level run or a
    /// resume enters `drive` once; `run_catch`, `run_finally` and imported
    /// module execution enter it again. `fiber.yield` is refused below depth 1
    /// so a nested driver cannot keep executing past the suspension point.
    drive_depth: usize,
}

/// One spawned fiber and its suspended bytecode VM. The whole VM clone is
/// dropped as soon as the fiber finishes; only a lightweight id tombstone is
/// kept for the next "finished" refusal.
struct FiberTask {
    vm: BytecodeVm,
    started: bool,
    function: FunctionValue,
    args: Vec<Value>,
}

/// The shared program state a fiber synchronises with its joiner at every
/// resume, yield and completion.
struct FiberSnapshot {
    globals: HashMap<String, Value>,
    constants: HashSet<String>,
    modules: HashMap<String, Arc<Program>>,
    module_aliases: HashMap<String, String>,
    explicit_nothing_bindings: HashSet<String>,
    declared_modules: HashMap<String, DeclaredModule>,
    published_members: HashSet<String>,
    objects: HashMap<String, ObjectType>,
    output: Vec<String>,
    /// Total statements spent by the joiner and its fibers when this handoff
    /// was made, so every fiber stays inside the program's shared `max_steps`
    /// budget instead of receiving a fresh one.
    steps: usize,
    /// The shared step budget of the joiner at this handoff. A collection
    /// worker runs with a private deterministic step counter (`None`), so a
    /// fiber it resumes must stop charging an outer shared budget until the
    /// ordered merge accounts for its steps.
    shared_steps: Option<crate::parallel::SharedStepBudget>,
}

impl Default for BytecodeVm {
    fn default() -> Self {
        Self::new()
    }
}

/// Ordered merge accounting for one bytecode parallel collection call.
struct BytecodeCollectionMergeState {
    span: Span,
    max_steps: usize,
    limit: usize,
    start_steps: usize,
    accepted_steps: usize,
    remaining_steps: usize,
    first_cancelled_error: Option<Error>,
    /// Set once a cancelled item is admitted: the ordered merge stops
    /// delivering further chunks and admits no later output, result or steps.
    stop_merge: bool,
}

impl BytecodeCollectionMergeState {
    /// Records the first cancellation-induced item error and stops the ordered
    /// merge after this callback returns, matching the sequential path's
    /// `break` so both paths expose the same admitted prefix.
    fn record_cancellation(&mut self, error: Error) -> crate::parallel::OrderedMergeControl {
        if self.first_cancelled_error.is_none() {
            self.first_cancelled_error = Some(error);
        }
        self.stop_merge = true;
        crate::parallel::OrderedMergeControl::Stop
    }
}

/// Shared context for deterministic replay of an incomplete bytecode chunk.
struct BytecodeCollectionReplayContext {
    max_steps: usize,
    child_depth: usize,
    gate: Arc<crate::parallel::ChunkOutputGate>,
    work_budget: Arc<crate::parallel::CollectionWorkBudget>,
    scope_cancel: Arc<crate::channel::CancelToken>,
}

/// One speculative bytecode map/for-each chunk and the journal of fibers it
/// spawned.
struct BytecodeCollectionChunkOutcome {
    chunk: crate::parallel::ChunkOutcome,
    journal: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
}

/// One reduce chunk's ordered outcomes, folded partial and fiber journal.
struct BytecodeReduceChunkOutcome {
    chunk: crate::parallel::ChunkOutcome,
    partial: Option<Value>,
    journal: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
}

impl BytecodeVm {
    /// Builds a program VM rooted at the working directory.
    ///
    /// It starts with an empty streaming reader table: readers a previous
    /// program on this thread leaked are released before this program's first
    /// statement. This is not the constructor for a session: the REPL builds a
    /// session VM per line with `new_session_in` and its handles live across
    /// lines, so the REPL owns the reset (`Repl::reset_session`).
    ///
    /// Its imports still resolve from `.`, but the `redblue.manifest` there may
    /// belong to an unrelated project, so its language range is not inherited by
    /// the line. A program found in a directory uses [`BytecodeVm::new_in`].
    pub fn new() -> Self {
        // A program VM starts with an empty reader table: readers a previous
        // program on this thread leaked are released before this program's
        // first statement. `new_session_in` is deliberately not this: the REPL
        // builds a session VM per line and its handles live across lines, so
        // the REPL owns the reset (`Repl::reset_session`).
        crate::stream::reset();
        crate::window::reset();
        Self::new_session_in(std::path::Path::new("."))
    }

    /// Builds a session VM that resolves its imports against `root` without
    /// inheriting that directory's program language range.
    pub(crate) fn new_session_in(root: &std::path::Path) -> Self {
        let mut vm = Self::in_dir(root);
        vm.pins = crate::manifest::Pins::for_session(root);
        vm
    }

    /// Builds a VM that resolves its imports against `root`.
    ///
    /// The manifest in `root` is the one that decides which version of a module
    /// an `import` binds, and it is the manifest the analyzer was given when it
    /// was asked about the same program — [`crate::analyzer::analyze_in`]. A VM
    /// that resolved against `.` instead would import a different file than the
    /// analyzer checked, for every program not run from its own directory, and
    /// only one of the two would be wrong in a way a test could see.
    pub fn new_in(root: &std::path::Path) -> Self {
        // A program VM starts from an empty reader table — see `BytecodeVm::new`.
        crate::stream::reset();
        crate::window::reset();
        Self::in_dir(root)
    }

    /// Builds a VM that resolves its imports against `root` and binds `profile`.
    pub fn new_in_with_profile(
        root: &std::path::Path,
        profile: crate::stdlib::StdlibProfile,
    ) -> Self {
        // A program VM starts from an empty reader table — see `BytecodeVm::new`.
        crate::stream::reset();
        crate::window::reset();
        let mut vm = Self::in_dir(root);
        vm.profile = profile;
        vm.globals = stdlib::builtins_for(profile);
        vm
    }

    /// Builds a CLI program VM with OSR/JIT tiering enabled.
    ///
    /// This is the default engine for `rb run`: the chunk is compiled to
    /// bytecode and hot loops tier into native code through OSR. The tree-walker
    /// remains available through `--interpreter` for differential checks.
    pub fn new_tiered_in(root: &std::path::Path) -> Self {
        let mut vm = Self::new_in(root);
        vm.set_osr_enabled(true);
        vm
    }

    /// Builds a CLI program VM with OSR/JIT tiering and `profile`'s standard
    /// library.
    pub fn new_tiered_in_with_profile(
        root: &std::path::Path,
        profile: crate::stdlib::StdlibProfile,
    ) -> Self {
        let mut vm = Self::new_in_with_profile(root, profile);
        vm.set_osr_enabled(true);
        vm
    }

    /// Builds a test-suite VM rooted at `root` with `features` selected.
    ///
    /// Test runs resolve dev-dependencies and validate the production lock
    /// without writing a lockfile for the test-only graph, matching
    /// [`crate::manifest::Pins::for_test_with_features`]. OSR is enabled by the
    /// caller when the test suite uses the tiered engine.
    pub fn new_test_in_with_features(root: &std::path::Path, features: &[String]) -> Self {
        // A test body is a program boundary, so the reader and window handle
        // tables start empty just as they do for `new_in`.
        crate::stream::reset();
        crate::window::reset();
        let mut vm = Self::in_dir(root);
        vm.pins = crate::manifest::Pins::for_test_with_features(root, features);
        vm
    }

    fn in_dir(root: &std::path::Path) -> Self {
        Self::in_dir_with_program(root, crate::fiber::FiberProgramRef::new_owner())
    }

    fn in_dir_with_program(
        root: &std::path::Path,
        fiber_program: crate::fiber::FiberProgramRef<FiberTask>,
    ) -> Self {
        Self {
            profile: stdlib::StdlibProfile::Full,
            root: root.to_path_buf(),
            pins: crate::manifest::Pins::for_running(root),
            globals: stdlib::builtins(),
            published_members: HashSet::new(),
            constants: HashSet::new(),
            locals: vec![CapturedScope::new()],
            module_runtime_scopes: HashMap::new(),
            output: Vec::new(),
            output_bytes: 0,
            output_full: false,
            output_gate: None,
            collection_work: None,
            speculative_work: None,
            parallel_collection_worker: false,
            objects: HashMap::new(),
            modules: HashMap::new(),
            module_aliases: HashMap::new(),
            explicit_nothing_bindings: HashSet::new(),
            pending_import_placeholder: None,
            declared_modules: HashMap::new(),
            module_depth: 0,
            importing: Vec::new(),
            expectation_failure: None,
            assertions_failed: 0,
            current_span: Span::unknown(),
            stack: Vec::new(),
            frames: Vec::new(),
            loops: Vec::new(),
            handlers: Vec::new(),
            guards: Vec::new(),
            pending_objects: Vec::new(),
            outcome: Value::Nothing(),
            call_depth: 0,
            break_instructions: 0,
            skip_instructions: 0,
            max_call_depth: resolve_max_call_depth(),
            steps: 0,
            cycle_countdown: crate::value::CYCLE_COLLECTION_INTERVAL,
            max_steps: resolve_max_steps(),
            max_iterations: resolve_max_iterations(),
            echo: true,
            abrupt_exit: false,
            pending_return: None,
            return_target: None,
            active_cleanups: Vec::new(),
            aborted_cleanups: Vec::new(),
            handling_failure: false,
            handler_floor: 0,
            guard_floor: 0,
            deferred_bindings: Vec::new(),
            deferred_scopes: Vec::new(),
            pending_stores: Vec::new(),
            recycled_store_names: Vec::new(),
            import_undo_log: Vec::new(),
            import_marks: Vec::new(),
            property_caches: vec![None; INLINE_CACHE_SLOTS],
            inline_cache_hits: 0,
            inline_cache_misses: 0,
            numeric_blocks: Vec::new(),
            numeric_block_ids: HashMap::new(),
            numeric_fast_path_hits: 0,
            numeric_fast_path_fallbacks: 0,
            fast_push_stores: 0,
            sra_plans: HashMap::new(),
            osr_blocks: HashMap::new(),
            hot_loop_threshold: DEFAULT_HOT_LOOP_THRESHOLD,
            hot_loop_profiling: true,
            chunk_profiles: Vec::new(),
            chunk_profile_ids: HashMap::new(),
            block_profiles: Vec::new(),
            block_profile_ids: HashMap::new(),
            hot_loops_lowered: 0,
            hot_loop_lowering_fallbacks: 0,
            osr_enabled: false,
            osr_entries: 0,
            osr_bailouts: 0,
            osr_completions: 0,
            osr_deopts: Vec::new(),
            osr_rejections: 0,
            fiber_program,
            fiber_spawn_log: None,
            channel_program: crate::channel::ChannelProgram::new_owner(),
            shared_steps: None,
            cancel_token: None,
            holds_runnable_slot: true,
            in_fiber: false,
            fiber_yielded: None,
            fiber_yield_frame: None,
            drive_depth: 0,
        }
    }

    /// Builds a VM with an explicit call-depth limit, ignoring the environment.
    pub fn with_max_call_depth(max_call_depth: usize) -> Self {
        let mut vm = Self::new();
        if max_call_depth > 0 {
            vm.max_call_depth = max_call_depth;
        }
        vm
    }

    /// Builds a VM with an explicit step budget, ignoring the environment. A
    /// budget of zero is ignored, as it is for the tree-walking VM.
    pub fn with_max_steps(max_steps: usize) -> Self {
        let mut vm = Self::new();
        vm.max_steps = resolve_max_steps_from(Some(max_steps));
        vm
    }

    /// Builds a VM with an explicit per-loop iteration cap, ignoring the
    /// environment. A cap of zero is ignored, for the same reason.
    pub fn with_max_iterations(max_iterations: usize) -> Self {
        let mut vm = Self::new();
        vm.max_iterations = resolve_max_iterations_from(Some(max_iterations));
        vm
    }

    /// Builds a VM with both limits set at once, ignoring the environment.
    ///
    /// Neither [`BytecodeVm::with_max_iterations`] nor
    /// [`BytecodeVm::with_max_steps`] can be followed by the other — each builds
    /// a VM from the defaults — and a caller that wants to know *which* of the
    /// two stops a program has to set both. A zero is ignored, as it is for
    /// either of them.
    pub fn with_limits(max_iterations: usize, max_steps: usize) -> Self {
        let mut vm = Self::new();
        vm.max_iterations = resolve_max_iterations_from(Some(max_iterations));
        vm.max_steps = resolve_max_steps_from(Some(max_steps));
        vm
    }

    /// Builds a VM with explicit call-depth, iteration and step limits,
    /// ignoring the environment.
    ///
    /// A zero call depth selects [`MAX_CALL_DEPTH`]; the other two follow
    /// [`BytecodeVm::with_limits`].
    pub fn with_limits_and_depth(
        max_call_depth: usize,
        max_iterations: usize,
        max_steps: usize,
    ) -> Self {
        let mut vm = Self::with_limits(max_iterations, max_steps);
        vm.max_call_depth = if max_call_depth == 0 {
            MAX_CALL_DEPTH
        } else {
            max_call_depth
        };
        vm
    }

    /// Builds a VM with an explicit hot-loop lowering threshold.
    ///
    /// `0` disables the lowering pass while keeping the invocations and
    /// backedge counters observable.
    pub fn with_hot_loop_threshold(threshold: u32) -> Self {
        let mut vm = Self::new();
        vm.hot_loop_threshold = threshold;
        vm
    }

    /// Sets the backedge count at which a hot loop runs the IR lowering pass.
    /// `0` disables lowering without disabling the counters.
    pub fn set_hot_loop_threshold(&mut self, threshold: u32) {
        self.hot_loop_threshold = threshold;
    }

    /// The current hot-loop lowering threshold.
    pub fn hot_loop_threshold(&self) -> u32 {
        self.hot_loop_threshold
    }

    /// Enables or disables on-stack replacement of hot loops into native code.
    pub fn set_osr_enabled(&mut self, enabled: bool) {
        self.osr_enabled = enabled;
    }

    /// How many hot loops entered native OSR code during the last run.
    pub fn osr_entries(&self) -> usize {
        self.osr_entries
    }

    /// How many native OSR runs bailed out to the bytecode VM.
    pub fn osr_bailouts(&self) -> usize {
        self.osr_bailouts
    }

    /// How many native OSR runs completed the block normally.
    pub fn osr_completions(&self) -> usize {
        self.osr_completions
    }

    /// Every OSR bailout offset and reason recorded during the last run.
    pub fn osr_deopts(&self) -> &[(u32, DeoptReason)] {
        &self.osr_deopts
    }

    /// How many hot loops were rejected by the OSR entry checks during the
    /// last run and stayed in the bytecode VM.
    pub fn osr_rejections(&self) -> usize {
        self.osr_rejections
    }

    /// Builds a VM with hot-loop profiling either enabled or disabled.
    ///
    /// Disabling profiling skips the per-invocation and per-backedge counter
    /// work on the interpreter's hot path, so no loop can reach the lowering
    /// threshold during the run.
    pub fn with_hot_loop_profiling(enabled: bool) -> Self {
        let mut vm = Self::new();
        vm.hot_loop_profiling = enabled;
        vm
    }

    /// Enables or disables hot-loop profiling for subsequent runs.
    ///
    /// Disabling skips the per-invocation and per-backedge counter work on the
    /// interpreter's hot path; any existing counters remain observable until
    /// the next run clears them.
    pub fn set_hot_loop_profiling(&mut self, enabled: bool) {
        self.hot_loop_profiling = enabled;
    }

    /// Whether hot-loop profiling counters are collected for runs.
    pub fn hot_loop_profiling(&self) -> bool {
        self.hot_loop_profiling
    }

    /// Per-chunk invocation counters for the most recent run, in first-seen
    /// order. Cleared when [`BytecodeVm::run`] starts.
    pub fn chunk_invocations(&self) -> &[ChunkInvocation] {
        &self.chunk_profiles
    }

    /// Per-block invocation and loop-backedge counters for the most recent run,
    /// in first-seen order. Cleared when [`BytecodeVm::run`] starts.
    pub fn hot_loop_profiles(&self) -> &[BlockHotness] {
        &self.block_profiles
    }

    /// How many hot-loop lowering passes produced verified IR in this run.
    pub fn hot_loops_lowered(&self) -> usize {
        self.hot_loops_lowered
    }

    /// How many hot-loop lowering passes fell back to the bytecode interpreter.
    pub fn hot_loop_lowering_fallbacks(&self) -> usize {
        self.hot_loop_lowering_fallbacks
    }

    /// Whether [`BytecodeVm::run`] prints what the program said. On by default.
    pub fn set_echo(&mut self, echo: bool) {
        self.echo = echo;
    }

    /// Seeds a binding the program may read without running anything first.
    ///
    /// A REPL session's names live in its tree-walking VM, and `.compare` has to
    /// let the bytecode side read the same expression. This copies one of them
    /// in, so neither VM reads the other's table: the seed is a value, and a
    /// program that assigns to it writes its own copy.
    pub(crate) fn seed_binding(&mut self, name: &str, value: Value) {
        self.globals.insert(name.to_string(), value);
    }

    /// The session's own bindings, without the language's builtins and without
    /// the qualified member names this VM published.
    ///
    /// Used when a REPL switches from the bytecode VM back to the tree-walker:
    /// what crosses engines is the names the user can write, not the builtin
    /// table every VM builds for itself or the mangled spellings that are only
    /// how a call through a module resolves.
    pub(crate) fn user_bindings(&self) -> Vec<(String, Value)> {
        let builtins = builtin_names(self.profile);
        let mut bindings: Vec<(String, Value)> = self
            .globals
            .iter()
            .filter(|(name, _)| {
                !builtins.contains(*name) && !self.published_members.contains(*name)
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        bindings.sort_by(|left, right| left.0.cmp(&right.0));
        bindings
    }

    /// The names the session can write, including the qualified member names a
    /// call through a module resolves to.
    ///
    /// Unlike [`BytecodeVm::user_bindings`], the member names cross with the
    /// bindings here because they are what makes `M.circle_area(..)` reachable
    /// after an import: they are the VM's interior name for that call, and a
    /// session that hands only the user's spelling to the other engine leaves
    /// the call with nothing to resolve to.
    pub(crate) fn transfer_bindings(&self) -> Vec<(String, Value)> {
        let mut bindings = self.user_bindings();
        for name in &self.published_members {
            if let Some(value) = self.globals.get(name) {
                bindings.push((name.clone(), value.clone()));
            }
        }
        bindings.sort_by(|left, right| left.0.cmp(&right.0));
        bindings
    }

    /// The language context this VM built: the modules it imported, the aliases
    /// they are named by, the modules it declared, the members they published
    /// and the objects it declared.
    ///
    /// The tree-walking VM's [`CallContext`] is the shape a session keeps, so a
    /// REPL switching engines hands this over rather than a copy of only the
    /// bindings. Module programs are shared rather than copied: the values are
    /// `Arc`s, so the hand-off does not re-read or re-parse a module.
    pub(crate) fn session_context(&self) -> CallContext {
        CallContext {
            modules: self.modules.clone(),
            module_aliases: self.module_aliases.clone(),
            explicit_nothing_bindings: self.explicit_nothing_bindings.clone(),
            declared_modules: self.declared_modules.clone(),
            qualified_members: self.published_members.clone(),
            objects: self
                .objects
                .iter()
                .map(|(name, object)| {
                    (
                        name.clone(),
                        WalkerObjectType {
                            parent: object.parent.clone(),
                            fields: object.fields.clone(),
                            methods: object.methods.clone(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Re-points this VM at a session's language context, so a REPL run on this
    /// engine can see the modules, aliases, declared members and objects the
    /// session already built on either engine.
    pub(crate) fn observe_context(&mut self, context: &CallContext) {
        self.modules = context.modules.clone();
        self.module_aliases = context.module_aliases.clone();
        self.explicit_nothing_bindings = context.explicit_nothing_bindings.clone();
        self.declared_modules = context.declared_modules.clone();
        self.published_members = context.qualified_members.clone();
        self.objects = context
            .objects
            .iter()
            .map(|(name, object)| {
                (
                    name.clone(),
                    ObjectType {
                        parent: object.parent.clone(),
                        fields: object.fields.clone(),
                        methods: object.methods.clone(),
                    },
                )
            })
            .collect();
    }

    /// Takes the structured failure from the most recent failed `expect`, so a
    /// caller can report expected and actual values rather than only a message.
    pub fn take_expectation_failure(
        &mut self,
    ) -> Option<crate::testing::assertions::TestAssertionError> {
        self.expectation_failure.take()
    }

    /// Runs `chunk` and returns what `main` left as its value.
    ///
    /// The `say` output is printed when the program finishes rather than as it
    /// happens, which is where the tree-walking VM prints it too, so a program
    /// that mixes `say` and `print` writes its lines in the same order either
    /// way.
    ///
    /// A run that failed part-way through leaves the frames, loops and handlers
    /// it had open, and the declarations its open `object` bodies were
    /// assembling with them, so a second run on the same VM starts from a clean
    /// state rather than from a body that is still half-declared.
    pub fn run(&mut self, chunk: &Chunk) -> Result<Value> {
        self.frames.clear();
        self.loops.clear();
        self.handlers.clear();
        self.guards.clear();
        self.stack.clear();
        self.pending_objects.clear();
        // A cache entry names a chunk by its address, and the chunk a previous
        // run used may be gone by now. Nothing learnt from another program is
        // valid here, so the caches start empty and the counters with them.
        self.module_runtime_scopes.clear();
        self.pending_import_placeholder = None;
        self.property_caches.fill(None);
        self.sra_plans.clear();
        self.osr_blocks.clear();
        self.inline_cache_hits = 0;
        self.inline_cache_misses = 0;
        self.numeric_blocks.clear();
        self.numeric_block_ids.clear();
        self.numeric_fast_path_hits = 0;
        self.numeric_fast_path_fallbacks = 0;
        self.fast_push_stores = 0;
        self.chunk_profiles.clear();
        self.chunk_profile_ids.clear();
        self.block_profiles.clear();
        self.block_profile_ids.clear();
        self.hot_loops_lowered = 0;
        self.hot_loop_lowering_fallbacks = 0;
        self.osr_entries = 0;
        self.osr_bailouts = 0;
        self.osr_completions = 0;
        self.osr_deopts.clear();
        self.osr_rejections = 0;
        self.truncate_locals(1);
        for value in self.globals.values() {
            reset_caches(value);
        }
        for scope in &self.locals {
            for value in scope.values() {
                reset_caches(value);
            }
        }
        for module in self.declared_modules.values() {
            for (_, _, value) in &module.members {
                reset_caches(value);
            }
        }
        for object in self.objects.values() {
            for method in object.methods.values() {
                reset_caches(method);
            }
        }
        self.outcome = Value::Nothing();
        self.abrupt_exit = false;
        self.pending_return = None;
        self.return_target = None;
        self.handler_floor = 0;
        self.guard_floor = 0;
        self.active_cleanups.clear();
        self.aborted_cleanups.clear();

        // The program's own manifest is checked before it runs, whatever its
        // instructions are: an `import` in a branch that is never taken, or a
        // failure that comes first, must not let an out-of-range program
        // execute and only be refused afterwards. A module's own range stays
        // deferred to the `import` that loads it, where a `try` can catch it.
        // An import-bearing program leaves a malformed manifest to the import
        // that can report it; a zero-import program reports it here.
        self.pins.check_program_language_for(chunk.has_import())?;
        let program_package = self.pins.program_package()?;
        let _program_package_guard = program_package
            .map(|package| crate::capability::enter_package(package.package, package.allowed));

        let chunk = Arc::new(chunk.clone());
        self.record_chunk_invocation(&chunk);
        let frame = self.frame_for(&chunk, Vec::new());
        self.frames.push(frame);
        // `Exit` is not read here: a `break` in the program's outermost block is
        // refused, so no loop is left for this body to have been written inside.
        let __run_start = prof_now();
        let result = self.drive(0).map(|_| ());
        prof_record("run.drive", prof_now().wrapping_sub(__run_start));
        prof_dump();
        if self.echo {
            for line in &self.output {
                crate::wasm::emit(&format!("{}\n", line));
            }
        }
        crate::value::collect_then(result.map(|()| self.outcome.clone()))
    }

    /// Takes the lines `say` produced, for a caller that wants them rather than
    /// the printing.
    pub fn take_output(&mut self) -> Vec<String> {
        self.output_bytes = 0;
        self.output_full = false;
        std::mem::take(&mut self.output)
    }

    /// How many `LOAD_PROPERTY` executions the inline caches served since the
    /// last [`BytecodeVm::run`] began, for a caller that wants to see a
    /// repeated field read hit. Scalar-replaced property reads come from scalar
    /// slots rather than the inline cache and are not counted.
    pub fn inline_cache_hits(&self) -> usize {
        self.inline_cache_hits
    }

    /// How many `LOAD_PROPERTY` executions fell back to the dynamic field
    /// lookup since the last [`BytecodeVm::run`] began. Scalar-replaced
    /// property reads are not counted.
    pub fn inline_cache_misses(&self) -> usize {
        self.inline_cache_misses
    }

    /// How many numeric additions a specialized `ADD_INT` or `ADD_NUM` fast path
    /// completed since the last [`BytecodeVm::run`] began.
    pub fn numeric_fast_path_hits(&self) -> usize {
        self.numeric_fast_path_hits
    }

    /// How many specialized numeric additions fell back to the generic `ADD`
    /// operation since the last [`BytecodeVm::run`] began.
    pub fn numeric_fast_path_fallbacks(&self) -> usize {
        self.numeric_fast_path_fallbacks
    }

    /// How many `set xs to push(xs, item)` calls took the in-place store fast
    /// path during the last [`BytecodeVm::run`].
    pub fn fast_push_stores(&self) -> usize {
        self.fast_push_stores
    }

    /// Charges `bytes` to the buffered `say` output, failing once one program's
    /// lines would need more than [`crate::wasm::MAX_OUTPUT_BYTES`].
    ///
    /// The same bound [`crate::wasm::emit`] enforces, charged here rather than
    /// there, and on the same `Error::Limit` channel — so the limit is the
    /// interpreter's own, a Redblue program can `catch` it, and the two engines
    /// stop at the same number because they read the same constant. The charge
    /// sticks; see [`crate::interpreter::Vm::charge_output`], which this mirrors.
    fn charge_output(&mut self, line: &str) -> Result<()> {
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let needed = line.len().saturating_add(1);
        if let Some(handle) = self.output_gate.as_ref() {
            if self.output_full || !handle.gate.charge(handle.slot, needed) {
                self.output_full = true;
                return Err(self.output_limit_error());
            }
            self.output_bytes = self.output_bytes.saturating_add(needed);
            return Ok(());
        }
        if !crate::parallel::charge_output_budget(
            &mut self.output_bytes,
            &mut self.output_full,
            needed,
            limit,
        ) {
            return Err(self.output_limit_error());
        }
        Ok(())
    }

    fn check_collection_channel_barrier(&self) -> Result<()> {
        if self.parallel_collection_worker {
            return Err(Error::Runtime(
                "parallel for each cannot send to a channel or use channel operations inside a worker; keep the loop pure"
                    .to_string(),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Refuses an effectful standard-library call attempted by a parallel
    /// collection worker, closing the callable-value bypass left by the
    /// analyzer's syntactic purity barrier.
    fn check_collection_effect_barrier(&self, name: &str) -> Result<()> {
        if self.parallel_collection_worker && crate::stdlib::is_effectful(name) {
            return Err(Error::Runtime(
                crate::parallel::collection_effect_message(name),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Returns the enclosing/replay speculative collection work budget,
    /// creating it lazily with the remaining program step budget when absent.
    /// Each collection chunk gets its own deterministic private budget derived
    /// from [`crate::parallel::planned_chunk_step_allowance`]; this value marks
    /// forced-sequential execution and lets a nested collection cap its
    /// partition by what the enclosing chunk still allows.
    fn ensure_collection_work(
        &mut self,
        remaining_steps: usize,
    ) -> Arc<crate::parallel::CollectionWorkBudget> {
        if let Some(budget) = &self.collection_work {
            return Arc::clone(budget);
        }
        let budget = crate::parallel::CollectionWorkBudget::new(remaining_steps);
        self.collection_work = Some(Arc::clone(&budget));
        budget
    }

    /// The deterministic speculative budget a nested collection may partition
    /// among its chunks: the remaining program step budget, capped by what the
    /// enclosing chunk's private work budget still allows.
    fn collection_partition_budget(&self, remaining_steps: usize) -> usize {
        match &self.speculative_work {
            Some(parent) => remaining_steps.min(parent.remaining()),
            None => remaining_steps,
        }
    }

    /// Folds a joined nested collection's deterministic speculative usage back
    /// into the enclosing chunk's private work budget.
    fn consume_speculative_work(&self, amount: usize) {
        if let Some(parent) = &self.speculative_work {
            parent.consume(amount);
        }
    }

    fn output_limit_error(&self) -> Error {
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        Error::Limit(
            LimitKind::OutputLimit,
            crate::fiber::output_limit_message(limit),
            self.span(),
        )
    }

    /// Checks that every line captured by native OSR output can be charged to
    /// the VM's buffered output under the same per-line limit as
    /// [`BytecodeVm::charge_output`], without mutating any VM state yet.
    fn validate_osr_output(&self, lines: &[String]) -> Result<usize> {
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let mut total = 0usize;
        let mut projected = self.output_bytes;
        for line in lines {
            let needed = line.len().saturating_add(1);
            if self.output_full || projected.saturating_add(needed) > limit {
                return Err(self.output_limit_error());
            }
            projected = projected.saturating_add(needed);
            total = total.saturating_add(needed);
        }
        Ok(total)
    }

    /// Commits lines already validated by [`BytecodeVm::validate_osr_output`].
    fn commit_osr_output(&mut self, lines: Vec<String>, bytes: usize, output_full: bool) {
        self.output_bytes = self.output_bytes.saturating_add(bytes);
        self.output_full = output_full;
        self.output.extend(lines);
    }

    /// Applies constant names declared before or during a native OSR run.
    fn merge_osr_constants(&mut self, constants: Vec<String>) {
        for name in constants {
            if !self.constants.contains(&name) {
                self.set_constant(name);
            }
        }
    }

    /// How many `BREAK` and `SKIP` instructions this VM has dispatched, as
    /// `(breaks, skips)`.
    ///
    /// Counted when the opcode is decoded and dispatched, so an instruction that
    /// is then refused for having no loop around it is counted too: the refusal
    /// is the handler having run. What a program printed says what a `break` did;
    /// this says whether one was ever reached, which is the half the output
    /// cannot distinguish. The tree-walking VM counts the same two things over
    /// its statements, through [`crate::interpreter::Vm::loop_control_counts`].
    pub fn loop_control_counts(&self) -> (usize, usize) {
        (self.break_instructions, self.skip_instructions)
    }

    // -- the block tree -----------------------------------------------------

    /// A frame for `path` of `chunk`, with this VM's current stack heights as
    /// its bases.
    fn frame_for(&mut self, chunk: &Arc<Chunk>, path: Vec<u32>) -> Frame {
        let sites = block_at(chunk, &path).map(loop_sites).unwrap_or_default();
        let sra = self.frame_sra(chunk, &path);
        Frame {
            chunk: chunk.clone(),
            path,
            ip: 0,
            stack_base: self.stack.len(),
            loop_base: self.loops.len(),
            handler_base: self.handlers.len(),
            locals_base: self.locals.len(),
            object_body: false,
            pending_base: self.pending_objects.len(),
            module_body: None,
            module_exports: Vec::new(),
            package_guard: None,
            is_call: false,
            loop_owner: None,
            globals_only: false,
            durable_scope: None,
            sites,
            numeric_block: None,
            entered: false,
            hot_block: None,
            cache: None,
            pending_list_call: None,
            sra,
        }
    }

    /// Builds the scalar-replacement plan and slots for a new frame.
    fn frame_sra(&mut self, chunk: &Arc<Chunk>, path: &[u32]) -> Option<SraFrame> {
        if self.module_depth > 0 {
            return None;
        }
        let plan = self.sra_plan(chunk, path)?;
        for candidate in &plan.candidates {
            if self.constants.contains(&candidate.name)
                || self
                    .locals
                    .iter()
                    .any(|scope| scope.contains_key(&candidate.name))
            {
                return None;
            }
        }
        let states = plan
            .candidates
            .iter()
            .map(|candidate| SraState {
                active: false,
                target: StoreTarget::None,
                slots: vec![None; candidate.fields.len()],
            })
            .collect();
        Some(SraFrame { plan, states })
    }

    /// The scalar-replacement plan for a block, analysed once per run and
    /// shared by every frame that runs the block.
    fn sra_plan(&mut self, chunk: &Arc<Chunk>, path: &[u32]) -> Option<Arc<SraPlan>> {
        let chunk_id = Arc::as_ptr(chunk) as usize;
        if let Some(cached) = self
            .sra_plans
            .get(&chunk_id)
            .and_then(|plans| plans.get(path))
        {
            if Arc::ptr_eq(&cached.chunk, chunk) {
                return cached.plan.clone();
            }
        }
        let plan = sra::analyze(chunk, path);
        self.sra_plans.entry(chunk_id).or_default().insert(
            path.to_vec(),
            CachedSraPlan {
                chunk: chunk.clone(),
                plan: plan.clone(),
            },
        );
        plan
    }

    /// `arg` as a chunk-and-path into the block the frame is running.
    fn child_path(&self, frame: usize, arg: u32) -> Result<(Arc<Chunk>, Vec<u32>)> {
        if arg == NO_BLOCK {
            return Err(Error::Runtime(
                "bytecode names a block where there is none".to_string(),
                self.span(),
            ));
        }
        let mut path = self.frames[frame].path.clone();
        path.push(arg);
        Ok((self.frames[frame].chunk.clone(), path))
    }

    /// The name of the block `arg` names inside the frame's own block, or a
    /// failure naming the path — a block index is an operand a file wrote, so it
    /// is checked rather than trusted.
    ///
    /// The name is taken out by value because the chunk it comes from is a clone
    /// that dies with this call, so a borrow of it could not outlive the frame
    /// that named the block.
    fn child_block_name(&self, frame: usize, arg: u32) -> Result<String> {
        let (chunk, path) = self.child_path(frame, arg)?;
        Ok(self.block_of(&chunk, &path)?.name.clone())
    }

    /// [`block_at`] with a failure that says which path was not there.
    fn block_of<'a>(&self, chunk: &'a Chunk, path: &[u32]) -> Result<&'a Block> {
        block_at(chunk, path).ok_or_else(|| {
            let mut named = String::from("main");
            for index in path {
                named.push_str(&format!(".blocks[{index}]"));
            }
            Error::Runtime(
                format!("bytecode names a block that is not there: {named}"),
                self.span(),
            )
        })
    }

    /// The frame's chunk, cloned so an instruction can be read without borrowing
    /// the VM for the length of the read.
    fn chunk_of(&self, frame: usize) -> Result<Arc<Chunk>> {
        self.frames
            .get(frame)
            .map(|frame| frame.chunk.clone())
            .ok_or_else(|| {
                Error::Runtime(
                    "bytecode left no frame to run".to_string(),
                    self.current_span,
                )
            })
    }

    fn code_len(&self, frame: usize) -> usize {
        let Ok(chunk) = self.chunk_of(frame) else {
            return 0;
        };
        match block_at(&chunk, &self.frames[frame].path) {
            Some(block) => block.code.len(),
            None => 0,
        }
    }

    /// The instruction at `ip` of the frame's block.
    fn instruction_at(&self, frame: usize, ip: usize) -> Result<Option<Instruction>> {
        let chunk = self.chunk_of(frame)?;
        Ok(block_at(&chunk, &self.frames[frame].path)
            .and_then(|block| block.code.get(ip))
            .copied())
    }

    fn span(&self) -> Span {
        self.current_span
    }

    // -- the limits ---------------------------------------------------------

    /// Charges one statement to the step budget.
    ///
    /// Charged where the compiler's statement marker is — once per statement,
    /// which is the unit [`crate::interpreter::Vm`] charges too. Counting instructions
    /// instead, which is what this VM used to do, made the same program reach
    /// the budget at a different point on each engine: one statement is several
    /// instructions, so the budget ran out inside the same loop's earlier turns
    /// here than there, and the two engines reported different limits for the
    /// same program.
    fn charge_step(&mut self) -> Result<()> {
        if let Some(shared) = self.shared_steps.as_ref() {
            let charged = crate::parallel::charge_shared_step(shared, self.max_steps);
            return match charged {
                Some(total) => {
                    self.steps = self.steps.max(total);
                    Ok(())
                }
                None => {
                    if let Some(token) = self.cancel_token.as_ref() {
                        token.cancel();
                    }
                    self.channel_program.wake_cancelled_waiters();
                    Err(Error::Limit(
                        LimitKind::StepBudget,
                        crate::parallel::step_budget_message(self.max_steps),
                        self.span(),
                    ))
                }
            };
        }
        if self.steps >= self.max_steps {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(self.max_steps),
                self.span(),
            ));
        }
        if let Some(work) = self.speculative_work.as_ref() {
            if !work.charge() {
                return Err(Error::Limit(
                    LimitKind::StepBudget,
                    crate::parallel::step_budget_message(self.max_steps),
                    self.span(),
                ));
            }
        }
        self.steps += 1;
        Ok(())
    }

    /// The `while` loop whose condition this `JUMP_IF_FALSE` is, if it is one.
    ///
    /// A loop's `exit` is the target of the `JUMP_IF_FALSE` that leaves it, so
    /// the two match on the operand alone; the range check picks the innermost of
    /// nested loops, whose `exit` values are distinct because each is one past
    /// its own backward jump. A sequence loop has no such jump — it leaves by
    /// running out of values — and is charged at its `STORE` instead.
    fn condition_site(&self, frame: usize, instruction: Instruction) -> Option<LoopSite> {
        let ip = self.frames[frame].ip as u32;
        self.frames[frame]
            .sites
            .iter()
            .filter(|site| !site.iterator && site.exit == instruction.arg)
            .filter(|site| site.top < ip && ip <= site.back_edge)
            .max_by_key(|site| site.top)
            .copied()
    }

    /// Charges one iteration to `iterations`.
    ///
    /// Called where the loop is about to run its body, which is the same
    /// point the tree-walking VM charges: after a sequence has been found to have
    /// a value left, and after a `while`'s condition has come out true.
    ///
    /// The turn is charged to the step budget as well, and after the iteration
    /// cap, so a loop that is inside its own cap never has the budget stop it
    /// instead: the cap is the limit that says how many turns a loop takes, and
    /// naming it is what both engines then say.
    fn charge_loop(&mut self, index: usize) -> Result<()> {
        let Some(entry) = self.loops.get_mut(index) else {
            return Ok(());
        };
        if entry.iterations >= self.max_iterations {
            return Err(Error::Limit(
                LimitKind::IterationLimit,
                format!(
                    "Maximum of {} iterations reached in a '{}' loop",
                    self.max_iterations, entry.kind
                ),
                self.span(),
            ));
        }
        entry.iterations += 1;
        // The borrow of the loop entry ends here, so the step charge below can
        // reach the VM.
        self.charge_step()
    }

    /// The loop whose `top` is the filler about to run, and charges its turn.
    ///
    /// A `repeat ... until` has no instruction of its own at the top of a turn —
    /// the condition is at the bottom — so the compiler puts a filler there and
    /// this is where that filler is charged. It is the same point in a turn the
    /// other three loops charge: before the body runs, and once per turn whatever
    /// ends it, so a cap of N is N turns here as it is everywhere else. A filler
    /// no loop was written at does nothing, which is every other `NOP` in a file.
    fn charge_loop_top(&mut self, frame: usize) -> Result<()> {
        let ip = self.frames[frame].ip as u32;
        let Some(site) = self.frames[frame]
            .sites
            .iter()
            .find(|site| site.top == ip)
            .copied()
        else {
            return Ok(());
        };
        let index = self.loop_entry(frame, site);
        self.charge_loop(index)
    }

    /// Gives back the entry of the post-test loop this backward `JUMP_IF_FALSE`
    /// ends, and sends the frame on past the loop.
    ///
    /// A loop that ends by falling out of its own loop is given back here for the
    /// same reason a `while` that ends on its condition is: keeping its entry
    /// would let a later turn of an enclosing loop find a loop that has already
    /// finished and charge it again. `leave_loop` leaves the frame at the loop's
    /// `exit`, which is the instruction after this one, so a caller that has been
    /// given `true` has nothing left to advance.
    ///
    /// `false` means there was no entry to give back, and the caller is the one
    /// that moves the frame on.
    fn leave_post_test_loop(&mut self, frame: usize, instruction: Instruction) -> bool {
        let ip = self.frames[frame].ip as u32;
        let Some(site) = self.frames[frame]
            .sites
            .iter()
            .find(|site| site.top == instruction.arg && site.back_edge == ip)
            .copied()
        else {
            return false;
        };
        let Some(index) = self.loop_index(frame, site) else {
            return false;
        };
        self.leave_loop(frame, index);
        true
    }

    // -- the operand stack --------------------------------------------------

    fn push(&mut self, value: Value) {
        self.stack.push(value);
    }

    fn pop(&mut self) -> Result<Value> {
        self.stack.pop().ok_or_else(|| {
            Error::Runtime(
                "bytecode left the operand stack empty where a value was needed".to_string(),
                self.span(),
            )
        })
    }

    /// Pops `count` values, oldest first.
    ///
    /// A frame may only take what it pushed: anything below `stack_base` belongs
    /// to its caller, so asking for more than the frame pushed is malformed
    /// bytecode and is reported rather than reaching into the caller's values.
    fn pop_n(&mut self, count: u32) -> Result<Vec<Value>> {
        let count = count as usize;
        let floor = self.frames.last().map_or(0, |frame| frame.stack_base);
        let available = self.stack.len().saturating_sub(floor);
        if count > available {
            return Err(Error::Runtime(
                format!("bytecode asked for {count} values its frame never pushed"),
                self.span(),
            ));
        }
        let base = self.stack.len() - count;
        Ok(self.stack.split_off(base))
    }

    // -- rolling an import back ------------------------------------------------

    fn begin_import(&mut self) {
        self.import_marks.push(self.import_undo_log.len());
    }

    fn commit_import(&mut self) {
        let Some(mark) = self.import_marks.pop() else {
            return;
        };
        if self.import_marks.is_empty() {
            self.import_undo_log.truncate(mark);
        }
    }

    fn rollback_import(&mut self) {
        let Some(mark) = self.import_marks.pop() else {
            return;
        };
        while self.import_undo_log.len() > mark {
            let Some(undo) = self.import_undo_log.pop() else {
                break;
            };
            match undo {
                ImportUndo::Global { name, previous } => match previous {
                    Some(value) => {
                        self.globals.insert(name, value);
                    }
                    None => {
                        self.globals.remove(&name);
                    }
                },
                ImportUndo::ExplicitNothing { name, was_explicit } => {
                    if was_explicit {
                        self.explicit_nothing_bindings.insert(name);
                    } else {
                        self.explicit_nothing_bindings.remove(&name);
                    }
                }
                ImportUndo::Constant { name, was_bound } => {
                    if was_bound {
                        self.constants.insert(name);
                    } else {
                        self.constants.remove(&name);
                    }
                }
                ImportUndo::PublishedMember {
                    name,
                    was_published,
                } => {
                    if was_published {
                        self.published_members.insert(name);
                    } else {
                        self.published_members.remove(&name);
                    }
                }
                ImportUndo::Object { name, previous } => match previous {
                    Some(object) => {
                        self.objects.insert(name, object);
                    }
                    None => {
                        self.objects.remove(&name);
                    }
                },
                ImportUndo::Module { name, previous } => match previous {
                    Some(program) => {
                        self.modules.insert(name, program);
                    }
                    None => {
                        self.modules.remove(&name);
                    }
                },
                ImportUndo::ModuleAlias { name, previous } => match previous {
                    Some(alias) => {
                        self.module_aliases.insert(name, alias);
                    }
                    None => {
                        self.module_aliases.remove(&name);
                    }
                },
                ImportUndo::DeclaredModule { name, previous } => match previous {
                    Some(module) => {
                        self.declared_modules.insert(name, module);
                    }
                    None => {
                        self.declared_modules.remove(&name);
                    }
                },
            }
        }
    }

    fn record_global(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Global {
            name: name.to_string(),
            previous: self.globals.get(name).cloned(),
        });
    }

    fn set_global(&mut self, name: String, value: Value) {
        self.record_global(&name);
        if let Some(slot) = self.globals.get_mut(&name) {
            crate::value::note_released_optional(Some(std::mem::replace(slot, value)));
        } else {
            crate::value::note_released_optional(self.globals.insert(name, value));
        }
    }

    /// Updates an existing global in place without allocating a new key string,
    /// which is the hot path of a loop that assigns a top-level name each turn.
    fn set_global_str(&mut self, name: &str, value: Value) {
        self.record_global(name);
        if let Some(slot) = self.globals.get_mut(name) {
            crate::value::note_released_optional(Some(std::mem::replace(slot, value)));
        } else {
            crate::value::note_released_optional(self.globals.insert(name.to_string(), value));
        }
    }

    fn record_constant(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Constant {
            name: name.to_string(),
            was_bound: self.constants.contains(name),
        });
    }

    fn set_constant(&mut self, name: String) {
        self.record_constant(&name);
        self.constants.insert(name);
    }

    fn record_published_member(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::PublishedMember {
            name: name.to_string(),
            was_published: self.published_members.contains(name),
        });
    }

    fn publish_name(&mut self, name: String) {
        self.record_published_member(&name);
        self.published_members.insert(name);
    }

    fn record_object(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Object {
            name: name.to_string(),
            previous: self.objects.get(name).cloned(),
        });
    }

    fn record_module(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Module {
            name: name.to_string(),
            previous: self.modules.get(name).cloned(),
        });
    }

    fn record_module_alias(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::ModuleAlias {
            name: name.to_string(),
            previous: self.module_aliases.get(name).cloned(),
        });
    }

    fn set_module_alias(&mut self, name: String, alias: String) {
        self.record_module_alias(&name);
        self.module_aliases.insert(name, alias);
    }

    fn record_declared_module(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::DeclaredModule {
            name: name.to_string(),
            previous: self.declared_modules.get(name).cloned(),
        });
    }

    // -- names --------------------------------------------------------------

    fn get_var(&self, name: &str) -> Option<Value> {
        for scope in self.locals.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    /// The function a live scope binds `name` to, if it binds one.
    ///
    /// Scopes only, never `globals`: a builtin lives in `globals`, and the
    /// question is whether the program itself declared the name. Reads resolve
    /// that way already — see [`BytecodeVm::get_var`] — and a call must agree,
    /// or a module function named after a builtin would run the standard
    /// library's function on the module's own arguments. `math_matrix` declares
    /// `matrix_multiply` and calls it from its `multiply` alias; the builtin of
    /// that name answered `Expected a matrix, got list` for a list of rows.
    fn local_function(&self, name: &str) -> Option<FunctionValue> {
        for scope in self.locals.iter().rev() {
            if let Some(value) = scope.get(name) {
                if let Some(ValueKind::Function(function)) = value.kind_ref() {
                    return Some(function.as_ref().clone());
                }
            }
        }
        None
    }

    /// A function the program declared in `globals`, if `name` holds one.
    ///
    /// Builtins live in `globals` too, but as [`ValueKind::Builtin`]
    /// placeholders, so a [`ValueKind::Function`] under a builtin's spelling is
    /// a declaration that replaced it. A file module's functions are stored
    /// this way: its body runs in a `globals_only` frame, which binds functions
    /// to `globals` rather than to a scope `local_function` can see — see the
    /// `lru_cache` branch below.
    fn global_function(&self, name: &str) -> Option<FunctionValue> {
        if let Some(value) = self.globals.get(name) {
            if let Some(ValueKind::Function(function)) = value.kind_ref() {
                return Some(function.as_ref().clone());
            }
        }
        None
    }

    /// The binding a read of `name` resolves to, mutably.
    ///
    /// The same rule [`BytecodeVm::get_var`] reads by, and for the same reason
    /// the tree-walking VM has one: a value taken out of a scope by value carries
    /// a second handle on a list's storage, and the copy-on-write in
    /// [`crate::value::Shared`] answers a second handle with a copy. `append` is
    /// the only caller, and it is why growing a list through its own name is a
    /// step rather than a copy of everything appended so far.
    fn get_var_mut(&mut self, name: &str) -> Option<&mut Value> {
        for scope in self.locals.iter_mut().rev() {
            if scope.contains_key(name) {
                return scope.get_mut(name);
            }
        }
        self.globals.get_mut(name)
    }

    /// Binds `name` in the innermost live scope that already has it, and in a
    /// global when no local scope does. This resolves a name exactly as
    /// [`BytecodeVm::get_var`] does, so a read and a write of one name agree.
    ///
    /// Inside a `module` body a name no scope holds binds in the module's own
    /// scope rather than becoming a global, which is the boundary the
    /// declaration draws — the same rule the tree-walking VM writes. A name an
    /// enclosing scope already holds is still that scope's, which the loop above
    /// has already answered.
    /// Drops the innermost local scope, noting every value it held.
    ///
    /// A frame's slots are the only handle to values a call or loop turn built,
    /// so dropping them is where a cycle can become garbage. Without the note
    /// the end-of-run pass sees no candidate and skips that graph.
    fn pop_local_scope(&mut self) {
        if let Some(scope) = self.locals.pop() {
            crate::value::note_released_scope(scope);
        }
    }

    /// Drops local scopes down to `base`, noting what each one released.
    fn truncate_locals(&mut self, base: usize) {
        while self.locals.len() > base {
            self.pop_local_scope();
        }
    }

    /// Clears one local scope in place, noting every value it held.
    ///
    /// Reusing a loop turn's scope is the same release as dropping it: the turn
    /// that just ended no longer has those bindings, so a cycle reachable only
    /// through them must mark a candidate before the map is emptied.
    fn clear_local_scope(&mut self, index: usize) {
        if let Some(scope) = self.locals.get_mut(index) {
            if !scope.clear_for_reuse() {
                let released = std::mem::take(scope);
                crate::value::note_released_scope(released);
            }
        }
    }

    /// Releases the innermost local binding named `name`.
    ///
    /// A `DROP` is emitted only for a binding the compiler knows is local and
    /// has reached its last use, so a name no local scope holds — a global — is
    /// left where it is. Removing the binding notes the released value for the
    /// cycle collector exactly as popping a whole scope does.
    fn drop_binding(&mut self, name: &str) {
        for scope in self.locals.iter_mut().rev() {
            if let Some(value) = scope.remove_reusing(name) {
                crate::value::note_released_optional(Some(value));
                return;
            }
        }
    }

    /// Tracks whether a global write that reached the program's own bindings
    /// put an explicit `nothing` there (as opposed to an import placeholder).
    fn note_explicit_global_value(&mut self, name: &str, value: &Value) {
        let explicit = value.is_nothing();
        let was_explicit = self.explicit_nothing_bindings.contains(name);
        if explicit == was_explicit {
            return;
        }
        if !self.import_marks.is_empty() {
            self.import_undo_log.push(ImportUndo::ExplicitNothing {
                name: name.to_string(),
                was_explicit,
            });
        }
        if explicit {
            self.explicit_nothing_bindings.insert(name.to_string());
        } else {
            self.explicit_nothing_bindings.remove(name);
        }
    }

    /// Clears the explicit-`nothing` mark for `name`, recording the change for
    /// an import rollback if one is in progress.
    fn clear_explicit_nothing(&mut self, name: &str) {
        if self.explicit_nothing_bindings.remove(name) && !self.import_marks.is_empty() {
            self.import_undo_log.push(ImportUndo::ExplicitNothing {
                name: name.to_string(),
                was_explicit: true,
            });
        }
    }

    /// Binds `name` as a constant, refusing a second declaration of a name that
    /// already holds one.
    ///
    /// The refusal is the tree-walking VM's, down to the wording, because a
    /// `constant` that declared twice silently kept its first value in one VM
    /// and its second in the other would not be the same language.
    fn declare_const(&mut self, name: &str, value: Value) -> Result<()> {
        if self.constants.contains(name) {
            return Err(Error::Runtime(
                format!("Constant '{name}' is already declared"),
                self.span(),
            ));
        }
        self.set_constant(name.to_string());
        self.note_explicit_global_value(name, &value);
        self.set_global(name.to_string(), value);
        Ok(())
    }

    /// The refusal every write onto a constant shares: `Cannot assign to
    /// constant 'NAME'`.
    fn refuse_constant_rebind(&self, name: &str) -> Result<()> {
        if self.constants.contains(name) {
            return Err(Error::Runtime(
                format!("Cannot assign to constant '{name}'"),
                self.span(),
            ));
        }
        Ok(())
    }

    // -- the constant pool --------------------------------------------------

    fn constant(&self, index: u32) -> Result<Constant> {
        let chunk = self.frames[self.frames.len() - 1].chunk.clone();
        chunk.constants.get(index as usize).cloned().ok_or_else(|| {
            Error::Runtime(
                format!(
                    "bytecode names constant {index}, and the pool holds {}",
                    chunk.constants.len()
                ),
                self.span(),
            )
        })
    }

    /// The text constant at `index`, which is a name or a string literal.
    fn constant_text(&self, index: u32) -> Result<String> {
        match self.constant(index)? {
            Constant::Text(text) => Ok(text.clone()),
            other => Err(Error::Runtime(
                format!("bytecode expects a name at constant {index}, found {other}"),
                self.span(),
            )),
        }
    }

    /// Runs `f` with the text constant at `index` borrowed straight from the
    /// frame's chunk instead of cloning a `String` for every instruction that
    /// names a variable. The chunk is an `Arc` handle, so the borrow belongs to
    /// the local handle and `f` can still mutate the VM freely.
    fn with_constant_text<R>(
        &mut self,
        frame: usize,
        index: u32,
        f: impl FnOnce(&mut Self, &str) -> Result<R>,
    ) -> Result<R> {
        let chunk = self
            .frames
            .get(frame)
            .map(|entry| entry.chunk.clone())
            .ok_or_else(|| {
                Error::Runtime("bytecode left no frame to run".to_string(), self.span())
            })?;
        match chunk.constants.get(index as usize) {
            Some(Constant::Text(text)) => f(self, text),
            Some(other) => Err(Error::Runtime(
                format!("bytecode expects a name at constant {index}, found {other}"),
                self.span(),
            )),
            None => Err(Error::Runtime(
                format!(
                    "bytecode names constant {index}, and the pool holds {}",
                    chunk.constants.len()
                ),
                self.span(),
            )),
        }
    }

    /// The constant at `index` as a value.
    fn constant_value(&self, index: u32) -> Result<Value> {
        match self.constant(index)? {
            Constant::Nothing => Ok(Value::Nothing()),
            Constant::YesNo(b) => Ok(Value::YesNo(b)),
            Constant::Text(text) => Ok(Value::Text(text.as_str())),
            // Checked here rather than at decode, so that a number a file
            // carries as `NaN` is refused when a program uses it rather than
            // making an otherwise sound file unreadable.
            Constant::Number(n) => Value::number(n, self.span()),
            // A pattern is not a value: `MATCH` reads one by index and no other
            // instruction may. A file that pushes one is refused where that
            // instruction runs.
            Constant::Pattern(pattern) => Err(Error::Runtime(
                format!("constant {index} is the pattern {pattern}, which is not a value"),
                self.span(),
            )),
        }
    }

    /// The pattern constant at `index`, for [`Opcode::Match`].
    fn constant_pattern(&self, index: u32) -> Result<crate::parser::Pattern> {
        match self.constant(index)? {
            Constant::Pattern(pattern) => Ok(pattern.clone()),
            other => Err(Error::Runtime(
                format!("bytecode expects a pattern at constant {index}, found {other}"),
                self.span(),
            )),
        }
    }

    // -- the interpreter loop -----------------------------------------------

    /// Runs instructions until the frame stack is down to `base`, and reports why
    /// it stopped.
    ///
    /// An abrupt exit that crossed a frame boundary pops every frame above the
    /// one that owns the loop, so a chain of nested drivers stops along with them
    /// and each has to report it: the flag is *read* here rather than taken, and
    /// the driver that carries on clears it (see [`Self::step_frames`]). That way
    /// the caller that owns the region the exit left — a `catch` or `finally`
    /// body, or the program itself — is the one told, rather than whichever
    /// driver happened to stop first. See [`Exit::Left`].
    fn drive(&mut self, base: usize) -> Result<Exit> {
        self.drive_depth += 1;
        let stepped = self.step_frames(base);
        self.drive_depth -= 1;
        stepped.map(|ran_out| {
            if ran_out && self.pending_return.is_some() {
                // A return that has reached a driver below its own target is
                // the target's to deliver, so this driver reports the exit
                // rather than carrying on past the region.
                Exit::Returned
            } else if ran_out && self.abrupt_exit {
                Exit::Left
            } else {
                Exit::Finished
            }
        })
    }

    /// The instruction loop of [`BytecodeVm::drive`], reporting whether it stopped
    /// because the frames ran out rather than because of a failure.
    fn step_frames(&mut self, base: usize) -> Result<bool> {
        loop {
            // A `give back` or `return` finishes one frame per turn so that the
            // `finally` bodies between the statement and the call it leaves run
            // in nesting order. A driver that does not own the target stops and
            // hands the pending value to the driver that does.
            if self.pending_return.is_some() {
                if self.frames.len() <= base {
                    return Ok(true);
                }
                match self.finish_top_for_return() {
                    Ok(()) => continue,
                    Err(error) => {
                        if !self.handle_failure(&error)? {
                            return Err(error);
                        }
                        continue;
                    }
                }
            }
            // Unwinding is a place a failure can come from as much as stepping
            // is: an `object` body registers its type on the way out, so a
            // self-extending declaration faults here rather than at its
            // `DEF_OBJECT`. Both go through the handlers, or a `catch` around
            // such a declaration would not catch it.
            if self.frames.len() > base && prof!("step.top_finished", self.top_finished()) {
                match self.unwind_frame() {
                    Ok(()) => continue,
                    Err(error) => {
                        if !self.handle_failure(&error)? {
                            return Err(error);
                        }
                        continue;
                    }
                }
            }
            if self.frames.len() <= base {
                return Ok(true);
            }
            // Every frame an abrupt exit popped has already stopped, so a driver
            // that is still stepping has delivered the exit it was carrying and
            // the flag is cleared here. See [`Self::drive`].
            self.abrupt_exit = false;
            if let Err(error) = self.step() {
                if !self.handle_failure(&error)? {
                    return Err(error);
                }
            }
            if self.fiber_yielded.is_some() {
                return Ok(true);
            }
        }
    }

    fn top_finished(&self) -> bool {
        match self.frames.last() {
            None => true,
            Some(frame) => frame.ip >= self.code_len(self.frames.len() - 1),
        }
    }

    /// Finishes the top frame, leaving its value for whoever was waiting on it.
    ///
    /// Only a *call* leaves a value behind. A frame entered as a block — a
    /// `test` body, a `try` handler, an `object` body, a module — is a
    /// statement, and a statement consumes what it produced, so those frames
    /// discard the stack rather than pushing onto their caller's. Pushing for
    /// them too would leak one operand-stack slot per block run, which a
    /// program with many `test` blocks notices as a stack that is deeper than its
    /// frames can account for.
    fn unwind_frame(&mut self) -> Result<()> {
        let Some(mut frame) = self.frames.pop() else {
            return Ok(());
        };
        self.materialize_sra(&mut frame);
        // A guard is installed and dropped inside one expression, so the frame
        // that installed one is its innermost frame: a guard left pointing at a
        // frame that has finished is unreachable and is dropped here rather than
        // being searched for later.
        //
        // `finished` is the length *after* the pop, so the frame that just
        // finished is at index `finished` and a guard it owns is at `finished`
        // too. The bound is therefore `>=`: `>` kept the guard the finished frame
        // had installed, and because a guard's frame is only ever the innermost
        // one, that stale entry sat above every live guard where
        // [`Self::pop_guard`] — which checks only the top — could no longer pop it.
        // The region it guarded was gone, so it went on swallowing failures raised
        // long afterwards, in whatever frame was entered next.
        let finished = self.frames.len();
        while self
            .guards
            .last()
            .is_some_and(|guard| guard.frame >= finished)
        {
            self.guards.pop();
        }
        if frame.module_body.is_some() {
            // Published before the module's own scope is taken away, because a
            // member is what the module's scope holds. See
            // `BytecodeVm::finish_module`.
            self.finish_module(&frame);
            self.module_depth = self.module_depth.saturating_sub(1);
            self.importing.pop();
        }
        self.unwind_loops(frame.loop_base);
        self.handlers.truncate(frame.handler_base);
        self.truncate_locals(frame.locals_base);
        if frame.is_call {
            self.call_depth = self.call_depth.saturating_sub(1);
        }
        if frame.object_body {
            // An `object` body does not return a value: it registers the type and
            // leaves the record the type resolved to, which the `STORE` the file
            // writes next binds to the type's name.
            let name = self
                .block_of(&frame.chunk, &frame.path)
                .map(|block| block.name.clone())
                .unwrap_or_default();
            let fields = self.finish_object(&name)?;
            // Whatever the declaration did or did not take with it, a body that
            // has finished leaves the stack of declarations where its caller
            // found it.
            self.pending_objects.truncate(frame.pending_base);
            if !self.frames.is_empty() {
                self.stack.push(Value::record(fields));
            }
            return Ok(());
        }
        let mut value = Value::Nothing();
        if self.stack.len() > frame.stack_base {
            value = self.stack.pop().expect("the stack holds a value");
        }
        self.stack.truncate(frame.stack_base);
        // A body that reaches its end without a final `RETURN` still produced
        // this value, and a decorated call records it exactly as `RETURN` does.
        // Without this a cache filled only when the answer was spelled with
        // `give back`, so a body ending in an ordinary expression memoised on
        // one engine and not the other.
        if let Some((function, args)) = frame.cache.clone() {
            function.remember(&args, value.clone());
        }
        if !frame.is_call {
            // The outermost frame *is* the program, and a program's value is the
            // value of its last statement: `1 + 2` is worth 3. Every other
            // non-call frame is a block entered as a statement — a `test` body, a
            // `try` handler, an `object` body, a module — and those consume what
            // they produced, which is what `is_call` says.
            if self.frames.is_empty() {
                self.outcome = value;
            }
            return Ok(());
        }
        if self.frames.is_empty() {
            self.outcome = value;
        } else if self.frames[self.frames.len() - 1]
            .pending_list_call
            .is_some()
        {
            // The value is one element's answer to a `map` the caller started,
            // and the caller is waiting for the whole list rather than for this
            // one call: `advance_list_call` has either called the next element or
            // pushed the mapped list. See [`Self::start_list_call`].
            self.advance_list_call(self.frames.len() - 1, value)?;
        } else {
            self.stack.push(value);
        }
        Ok(())
    }

    /// Registers the object type the finished body declared, and returns the
    /// record it resolved to.
    ///
    /// Lookup order, and the whole of it: the declaration's own `has` fields and
    /// `to can` methods first, then the nearest parent's, then the
    /// grandparent's, and so on. The first declaration of a name in that walk
    /// wins and the further ones are not copied in, so a child field shadows its
    /// parent's field rather than merging with it.
    ///
    /// The chain is walked once, here, with every name it visits collected, so
    /// `object A extends A` and a two-object cycle are reported instead of being
    /// walked again. A parent that is not declared is the same failure.
    ///
    /// The declaration being finished is the innermost one, and it is **taken**
    /// off [`Self::pending_objects`], so a body nested inside another `object`
    /// body's takes its own and leaves the outer one to the frame that finishes
    /// it. That is the whole reason `pending_objects` is a stack: with one slot
    /// the inner declaration overwrites the outer one, and the outer body's
    /// finish finds nothing left to register.
    ///
    /// A body that finishes with nothing of its own left on the stack is a
    /// program this VM cannot make sense of — the declaration it opened is gone —
    /// and that is a failure naming the object, not a panic: a `panic!` here is
    /// reachable from Redblue source, and a reachable panic is a crash rather
    /// than a diagnostic.
    ///
    /// A parent that is not among [`BytecodeVm::objects`] is looked for among
    /// the declarations still being assembled. The tree-walking VM registers a
    /// type before it runs the statements after its declarations, so a nested
    /// `object B extends A` written inside `object A` finds `A` there; this VM
    /// runs the nested declaration first, so `A` is still a pending declaration
    /// rather than a registered type, and refusing it would be a disagreement
    /// about a program the other VM runs. The declaration that is found
    /// contributes the fields and methods it has declared so far, which are all
    /// of them in a body whose declarations come before its other statements —
    /// the order the tree-walking VM collects them in.
    fn finish_object(&mut self, name: &str) -> Result<Fields> {
        let Some(pending) = self.pending_objects.pop() else {
            return Err(Error::Runtime(
                format!("Object '{name}' lost its declaration before its body finished"),
                self.span(),
            ));
        };
        let pending_parent = pending.parent.clone();
        let mut fields = pending.fields;
        let mut methods = pending.methods;

        let mut chain = Vec::new();
        let mut seen = vec![pending.name.clone()];
        let mut parent = pending.parent.clone();
        while let Some(current) = parent {
            if seen.contains(&current) {
                return Err(Error::Runtime(
                    format!(
                        "Object '{}' extends '{current}', which is already in its own parent chain",
                        pending.name
                    ),
                    self.span(),
                ));
            }
            let Some(object) = self.resolve_object(&current) else {
                return Err(Error::Runtime(
                    format!(
                        "Object '{}' extends '{current}', which is not declared",
                        pending.name
                    ),
                    self.span(),
                ));
            };
            seen.push(current.clone());
            parent = object.parent.clone();
            chain.push((current, object));
        }

        // `chain` is nearest parent first, and the first declaration of a name in
        // that walk wins: the child's own entries stay ahead of every inherited
        // one. Walking it backwards gave the *most distant* ancestor the name,
        // which is the opposite of what this function's own documentation says
        // and of what `declare_object` does.
        for (_, object) in chain.iter() {
            for (field, value) in &object.fields {
                fields.entry(field.clone()).or_insert_with(|| value.clone());
            }
            for (method, function) in &object.methods {
                methods
                    .entry(method.clone())
                    .or_insert_with(|| function.clone());
            }
        }

        self.record_object(&pending.name);
        self.objects.insert(
            pending.name,
            ObjectType {
                parent: pending_parent,
                methods,
                fields: fields.clone(),
            },
        );
        Ok(fields)
    }

    /// The type `name` denotes for a parent chain to walk: a registered type
    /// first, then — innermost first — a declaration still being assembled by an
    /// open `object` body.
    ///
    /// A pending declaration is a type whose fields and methods are the ones its
    /// body has declared so far, which is all of them when the body declares
    /// before it does anything else. See [`BytecodeVm::finish_object`] for why a
    /// chain walk needs to see one.
    fn resolve_object(&self, name: &str) -> Option<ObjectType> {
        if let Some(object) = self.objects.get(name) {
            return Some(object.clone());
        }
        self.pending_objects.iter().rev().find_map(|pending| {
            if pending.name != name {
                return None;
            }
            Some(ObjectType {
                parent: pending.parent.clone(),
                fields: pending.fields.clone(),
                methods: pending.methods.clone(),
            })
        })
    }

    /// Whether `name` is already declared, or is a declaration an open `object`
    /// body is still assembling.
    ///
    /// The tree-walking VM reports `Object 'A' is already declared` for
    /// `object A` written inside `object A`'s own body, because it registers the
    /// outer type before it runs the nested declaration. This VM runs the nested
    /// declaration first, so it has to ask about the pending stack as well to
    /// report the same failure.
    fn object_is_declared(&self, name: &str) -> bool {
        self.objects.contains_key(name)
            || self
                .pending_objects
                .iter()
                .any(|pending| pending.name == name)
    }

    fn step(&mut self) -> Result<()> {
        let frame = self.frames.len() - 1;
        if !self.frames[frame].entered {
            self.frames[frame].entered = true;
            if self.hot_loop_profiling {
                self.record_block_invocation(frame);
            }
        }
        let ip = self.frames[frame].ip;
        let Some(instruction) = prof!("step.fetch", self.instruction_at(frame, ip))? else {
            self.frames[frame].ip = usize::MAX;
            return Ok(());
        };
        let previous_span = std::mem::replace(
            &mut self.current_span,
            instruction_span(instruction.line, instruction.column),
        );
        let outcome = prof!("execute.total", self.execute(instruction, frame));
        self.current_span = previous_span;
        // A loop can build and drop a cycle on every turn, so waiting for the
        // run to return would keep each dropped cycle alive for the whole run.
        // Check on a cadence instead; `collect_then_step` consumes the
        // candidate flag and runs one bounded purple sweep step, doing nothing
        // when the work since the last check made no candidate.
        self.cycle_countdown -= 1;
        if self.cycle_countdown == 0 {
            self.cycle_countdown = crate::value::CYCLE_COLLECTION_INTERVAL;
            crate::value::collect_then_step(());
        }
        outcome
    }

    /// The scalar-replacement action at the current instruction, if any.
    fn sra_action(&self, frame: usize) -> Option<SraAction> {
        let current = self.frames.get(frame)?;
        let held = current.sra.as_ref()?;
        held.plan.actions.get(current.ip).copied().flatten()
    }

    fn sra_is_active(&self, frame: usize, candidate: u32) -> bool {
        self.frames
            .get(frame)
            .and_then(|current| current.sra.as_ref())
            .and_then(|held| held.states.get(candidate as usize))
            .is_some_and(|state| state.active)
    }

    fn sra_slot(&self, frame: usize, candidate: u32, field: u32) -> Result<Value> {
        let slot = self
            .frames
            .get(frame)
            .and_then(|current| current.sra.as_ref())
            .and_then(|held| held.states.get(candidate as usize))
            .and_then(|state| state.slots.get(field as usize));
        match slot {
            Some(Some(value)) => Ok(value.clone()),
            Some(None) | None => Err(Error::Runtime(
                "bytecode names a scalar-replaced field that does not exist".to_string(),
                self.span(),
            )),
        }
    }

    /// Whether `name` resolves to a module namespace rather than an ordinary
    /// value for a `Module.member` property receiver. A local binding always
    /// shadows the module; a global `nothing` is a module placeholder only when
    /// it was installed by an import rather than by an explicit `set` or
    /// `constant` assigning `nothing`, and a missing global only qualifies when
    /// the name is an actual registered import alias or declared module. An
    /// unbound name that merely appears in the compiler's conservative
    /// `module_receivers` superset must still fall through to `Unknown variable`.
    fn is_module_placeholder_receiver(&self, name: &str) -> bool {
        if self
            .locals
            .iter()
            .rev()
            .any(|scope| scope.contains_key(name))
        {
            return false;
        }
        let module = match self.module_aliases.get(name) {
            Some(module) => module.as_str(),
            None if self.declared_modules.contains_key(name) => name,
            None => return false,
        };
        if !self.is_declared_module(module) {
            return false;
        }
        match self.globals.get(name) {
            None => true,
            Some(value) => value.is_nothing() && !self.explicit_nothing_bindings.contains(name),
        }
    }

    fn load_variable(&mut self, name: &str, frame: usize, aux: u32) -> Result<()> {
        if aux == MODULE_PROPERTY_RECEIVER_LOAD && self.is_module_placeholder_receiver(name) {
            let module = self
                .module_aliases
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_string());
            if self.is_declared_module(&module) {
                // Keep the receiver spelling (the alias, when the import was
                // aliased) so `module_member_property` can also consult the
                // alias-qualified member binding, matching the tree-walker.
                self.push(module_namespace_value(name));
                self.advance(frame);
                return Ok(());
            }
        }
        let set_property_receiver = aux == SET_PROPERTY_RECEIVER_LOAD;
        let Some(value) = self.get_var(name) else {
            // The tree-walking VM treats `set Missing.field to value` as a
            // no-op when `Missing` is unbound: it evaluates the value, finds
            // no binding to write back to, and leaves the program running.
            // The compiler marks that receiver `LOAD` with
            // `SET_PROPERTY_RECEIVER_LOAD`, so only a flagged receiver pushes
            // `nothing` here and lets the following `SET_PROPERTY` find the
            // binding absent. Every ordinary `LOAD` still fails as before.
            if set_property_receiver {
                self.push(Value::Nothing());
                self.advance(frame);
                return Ok(());
            }
            return Err(if name == "$_" {
                Error::Runtime(
                    "no last result yet; '$_' names the last successful value and no line has produced one.".to_string(),
                    self.span(),
                )
            } else {
                Error::Runtime(format!("Unknown variable '{}'", name), self.span())
            });
        };
        self.push(value);
        self.advance(frame);
        Ok(())
    }

    /// The value `module.member` reads when `module` is a module namespace.
    ///
    /// `receiver` is the spelling the program used (an import alias, or the
    /// module's own name), while `module` is the canonical module it names.
    /// A declared module imported under an alias also binds its members under
    /// the alias-qualified name, so fall back to that spelling when the
    /// canonical member is absent, matching the tree-walking VM.
    fn module_member_property(&self, receiver: &str, module: &str, member: &str) -> Result<Value> {
        if self.member_is_private(module, member) {
            return Err(Error::Runtime(
                format!("Module '{module}' member '{member}' is private"),
                self.span(),
            ));
        }
        let qualified = qualified_member(module, member);
        if let Some(value) = self.get_var(&qualified) {
            return Ok(value);
        }
        let alias_qualified = qualified_member(receiver, member);
        if alias_qualified != qualified {
            if let Some(value) = self.get_var(&alias_qualified) {
                return Ok(value);
            }
        }
        Ok(Value::Nothing())
    }

    /// Runs one instruction a scalar-replacement plan intercepts.
    ///
    /// A read or write before the literal has run falls back to the ordinary
    /// dynamic operation, so a candidate whose literal sits in a branch that
    /// has not been taken still reads or writes the real binding. Once the
    /// literal has run its fields live in scalar slots until the frame ends,
    /// at which point [`BytecodeVm::materialize_sra`] builds the one record the
    /// final global binding holds.
    fn execute_sra(
        &mut self,
        action: SraAction,
        instruction: Instruction,
        frame: usize,
    ) -> Result<()> {
        match action {
            SraAction::SkipKey => {
                self.advance(frame);
                Ok(())
            }
            SraAction::SkipStore { candidate } => {
                let span = self.span();
                let plan = match self
                    .frames
                    .get(frame)
                    .and_then(|current| current.sra.as_ref())
                {
                    Some(held) => held.plan.clone(),
                    None => {
                        return Err(Error::Runtime(
                            "bytecode lost the scalar replacement for a record binding".to_string(),
                            span,
                        ))
                    }
                };
                let Some(candidate_plan) = plan.candidates.get(candidate as usize) else {
                    return Err(Error::Runtime(
                        "bytecode names a scalar replacement that does not exist".to_string(),
                        span,
                    ));
                };
                let name = candidate_plan.name.as_str();
                let target = self.store_target(frame, name);
                if matches!(target, StoreTarget::Global) {
                    let state = self
                        .frames
                        .get_mut(frame)
                        .and_then(|current| current.sra.as_mut())
                        .and_then(|held| held.states.get_mut(candidate as usize))
                        .ok_or_else(|| {
                            Error::Runtime(
                                "bytecode lost the scalar replacement for a record binding"
                                    .to_string(),
                                span,
                            )
                        })?;
                    state.active = true;
                    state.target = target;
                    self.advance(frame);
                    Ok(())
                } else {
                    // A local binding created after frame entry (a `for each`
                    // turn variable), or a non-global binding reached while a
                    // module scope is active, shadows the name this candidate
                    // planned to publish to globals. Materialise this literal
                    // into the resolved target and keep the candidate inactive
                    // so later reads and writes follow the ordinary heap path.
                    let record = {
                        let state = self
                            .frames
                            .get_mut(frame)
                            .and_then(|current| current.sra.as_mut())
                            .and_then(|held| held.states.get_mut(candidate as usize))
                            .ok_or_else(|| {
                                Error::Runtime(
                                    "bytecode lost the scalar replacement for a record binding"
                                        .to_string(),
                                    span,
                                )
                            })?;
                        Self::take_sra_record(candidate_plan, state)
                    };
                    self.bind(frame, name, record);
                    self.advance(frame);
                    Ok(())
                }
            }
            SraAction::ReadLoad { candidate } => {
                if self.sra_is_active(frame, candidate) {
                    self.advance(frame);
                    Ok(())
                } else {
                    let name = self.constant_text(instruction.arg)?;
                    self.load_variable(&name, frame, instruction.aux)
                }
            }
            SraAction::ReadProperty { candidate, field } => {
                if self.sra_is_active(frame, candidate) {
                    let value = self.sra_slot(frame, candidate, field)?;
                    self.push(value);
                    self.advance(frame);
                    Ok(())
                } else {
                    self.load_property(instruction, frame)
                }
            }
            SraAction::WriteLoad { candidate } => {
                if self.sra_is_active(frame, candidate) {
                    self.advance(frame);
                    Ok(())
                } else {
                    let name = self.constant_text(instruction.arg)?;
                    self.load_variable(&name, frame, instruction.aux)
                }
            }
            SraAction::WriteProperty { candidate, field } => {
                if self.sra_is_active(frame, candidate) {
                    let value = self.pop()?;
                    let span = self.span();
                    let state = self
                        .frames
                        .get_mut(frame)
                        .and_then(|current| current.sra.as_mut())
                        .and_then(|held| held.states.get_mut(candidate as usize))
                        .ok_or_else(|| {
                            Error::Runtime(
                                "bytecode lost the scalar replacement for a record binding"
                                    .to_string(),
                                span,
                            )
                        })?;
                    let slot = state.slots.get_mut(field as usize).ok_or_else(|| {
                        Error::Runtime(
                            "bytecode names a scalar-replaced field that does not exist"
                                .to_string(),
                            span,
                        )
                    })?;
                    crate::value::note_released_optional(slot.replace(value));
                    self.advance(frame);
                    Ok(())
                } else {
                    self.set_property(instruction, frame)
                }
            }
            SraAction::BuildRecord { candidate } => {
                let span = self.span();
                let plan = match self
                    .frames
                    .get(frame)
                    .and_then(|current| current.sra.as_ref())
                {
                    Some(held) => held.plan.clone(),
                    None => {
                        return Err(Error::Runtime(
                            "bytecode lost the scalar replacement for a record literal".to_string(),
                            span,
                        ))
                    }
                };
                let Some(candidate_plan) = plan.candidates.get(candidate as usize) else {
                    return Err(Error::Runtime(
                        "bytecode names a scalar replacement that does not exist".to_string(),
                        span,
                    ));
                };
                let name = candidate_plan.name.as_str();
                let target = self.store_target(frame, name);
                if self.module_depth == 0
                    && matches!(&target, StoreTarget::Global)
                    && !self.is_active_loop_variable(frame, name)
                {
                    self.refuse_constant_rebind(name)?;
                }
                // Activation only happens in the `SkipStore` branch when the
                // resolved target is `Global`, so an active candidate's target
                // is always `Global`; a literal that runs under a local
                // iteration-scope shadow is materialised into that local and
                // stays inactive. There is therefore no stale active binding to
                // publish before the slots are overwritten.
                for index in (0..candidate_plan.literal_slots.len()).rev() {
                    let value = self.pop()?;
                    let slot = candidate_plan.literal_slots[index];
                    if slot == DISCARD_FIELD {
                        continue;
                    }
                    let state = self
                        .frames
                        .get_mut(frame)
                        .and_then(|current| current.sra.as_mut())
                        .and_then(|held| held.states.get_mut(candidate as usize))
                        .ok_or_else(|| {
                            Error::Runtime(
                                "bytecode lost the scalar replacement for a record literal"
                                    .to_string(),
                                span,
                            )
                        })?;
                    let target = state.slots.get_mut(slot as usize).ok_or_else(|| {
                        Error::Runtime(
                            "bytecode names a scalar-replaced field that does not exist"
                                .to_string(),
                            span,
                        )
                    })?;
                    crate::value::note_released_optional(target.replace(value));
                }
                self.advance(frame);
                Ok(())
            }
        }
    }

    /// Builds the final record for each active scalar replacement and binds it
    /// to the target resolved when its store ran, before the frame's scalars are
    /// dropped.
    fn materialize_sra(&mut self, frame: &mut Frame) {
        let Some(held) = frame.sra.as_mut() else {
            return;
        };
        let plan = held.plan.clone();
        for (candidate, state) in plan.candidates.iter().zip(held.states.iter_mut()) {
            self.materialize_sra_candidate(candidate, state);
        }
    }

    fn materialize_sra_candidate(&mut self, candidate: &SraCandidate, state: &mut SraState) {
        if !state.active {
            return;
        }
        let target = state.target;
        let record = Self::take_sra_record(candidate, state);
        self.write_sra_record(target, &candidate.name, record);
    }

    /// Builds a record from a candidate's scalar slots and clears the candidate.
    fn take_sra_record(candidate: &SraCandidate, state: &mut SraState) -> Value {
        let mut fields = Fields::new();
        for (field, slot) in candidate.fields.iter().zip(state.slots.iter_mut()) {
            let value = slot.take().unwrap_or_else(Value::Nothing);
            fields.insert(field.clone(), value);
        }
        state.active = false;
        state.target = StoreTarget::None;
        Value::record(fields)
    }

    /// Writes a materialised record back to the binding target resolved for it.
    fn write_sra_record(&mut self, target: StoreTarget, name: &str, record: Value) {
        match target {
            StoreTarget::Global => {
                self.note_explicit_global_value(name, &record);
                self.set_global(name.to_string(), record);
            }
            StoreTarget::Local(index) => {
                if let Some(scope) = self.locals.get_mut(index) {
                    crate::value::note_released_optional(scope.insert_reusing(name, record));
                }
            }
            StoreTarget::None => {}
        }
    }

    fn execute(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let opcode = instruction.opcode;
        // A run of consecutive `STORE`s is one multiple assignment. The first
        // instruction after the run is not a `STORE`, so it ends the run and
        // keeps the bindings it wrote.
        if opcode != Opcode::Store {
            self.clear_pending_stores();
            self.pending_import_placeholder = None;
        }
        if let Some(action) = self.sra_action(frame) {
            return self.execute_sra(action, instruction, frame);
        }
        match opcode {
            Opcode::Nop => {
                // A `NOP` is the filler and does nothing — including inside a
                // protected region, which is what keeps a filler a file happens
                // to contain from running an enclosing `finally` early. Only a
                // marker operand says anything.
                if instruction.arg == STATEMENT_MARKER {
                    // The statement begins here, so this is where the program is
                    // charged for it. Every instruction of a statement shares this
                    // point, so the count is one step per statement however many
                    // instructions the statement compiled to.
                    self.charge_step()?;
                    self.advance(frame);
                    return Ok(());
                }
                if instruction.arg == MIGHT_FAIL_END_MARKER {
                    self.pop_guard(frame);
                    return Ok(());
                }
                if instruction.arg != END_TRY_MARKER {
                    self.charge_loop_top(frame)?;
                    self.advance(frame);
                    return Ok(());
                }
                // The protected region ran to here without failing, so only the
                // `finally` is owed. The handler is popped on this path so that
                // the failure path does not run the `finally` twice; it is
                // resumed *after* this instruction, so the two paths cannot both
                // be reaching this one. A marker with no handler above it is a
                // file the compiler did not write, and does nothing.
                let Some(handler) = self.handlers.last() else {
                    self.advance(frame);
                    return Ok(());
                };
                let handler = handler.clone();
                self.handlers.pop();
                let region_end = self.frames[frame].ip;
                let outcome = self.run_finally(&handler)?;
                if outcome.is_left() {
                    // A `break` or `skip` in the `finally` has already moved
                    // this frame — or unwound it — so the instruction after the
                    // region is not where the program goes next.
                    return Ok(());
                }
                if outcome == Exit::Returned {
                    // A `give back` or `return` in the `finally` is unwinding
                    // out of the function, so the rest of the block does not run
                    // and the instruction loop finishes the frames on the way.
                    return Ok(());
                }
                // The `finally` failed and an enclosing handler took the
                // failure: that handler has already pointed this frame at the
                // instruction after its own region, and advancing again here
                // would skip it. Only step past the marker when this frame is
                // still sitting on it.
                if self
                    .frames
                    .get(frame)
                    .is_some_and(|current| current.ip == region_end)
                {
                    self.advance(frame);
                }
                Ok(())
            }
            Opcode::PushConst => prof!("execute.PushConst", {
                let value = self.constant_value(instruction.arg)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }),
            Opcode::Pop => {
                self.pop()?;
                self.advance(frame);
                Ok(())
            }
            Opcode::Load => prof!("execute.Load", self.with_constant_text(frame, instruction.arg, |vm, name| {
                vm.load_variable(name, frame, instruction.aux)
            })),
            Opcode::Store => prof!("execute.Store", self.store(instruction, frame)),
            Opcode::Drop => prof!("execute.Drop", self.with_constant_text(frame, instruction.arg, |vm, name| {
                vm.drop_binding(name);
                vm.advance(frame);
                Ok(())
            })),
            Opcode::DeclareConst => {
                let name = self.constant_text(instruction.arg)?;
                let value = self.pop()?;
                self.declare_const(&name, value)?;
                self.advance(frame);
                Ok(())
            }
            Opcode::Say => prof!("execute.Say", {
                let value = self.pop()?;
                let line = value.to_string();
                self.charge_output(&line)?;
                self.output.push(line);
                self.advance(frame);
                Ok(())
            }),
            Opcode::Print => {
                let value = self.pop()?;
                crate::wasm::emit(&value.to_string());
                self.advance(frame);
                Ok(())
            }
            Opcode::LoadProperty => self.load_property(instruction, frame),
            Opcode::SetProperty => self.set_property(instruction, frame),
            Opcode::Index => {
                let index_value = self.pop()?;
                let object = self.pop()?;
                let value = runtime::index(self.span(), object, index_value)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            Opcode::BuildList => {
                let count = instruction.arg as usize;
                let floor = self.frames.last().map_or(0, |frame| frame.stack_base);
                let available = self.stack.len().saturating_sub(floor);
                if count > available {
                    return Err(Error::Runtime(
                        format!("bytecode asked for {count} values its frame never pushed"),
                        self.span(),
                    ));
                }
                let base = self.stack.len() - count;
                let items = SmallList::from_values(self.stack.drain(base..));
                self.push(Value::from_kind(ValueKind::List(items)));
                self.advance(frame);
                Ok(())
            }
            Opcode::BuildRecord => {
                let flat = self.pop_n(instruction.arg.saturating_mul(2))?;
                let mut fields = Fields::new();
                for pair in flat.as_chunks::<2>().0 {
                    let Some(key) = pair[0].as_text() else {
                        return Err(Error::Runtime(
                            "a record key must be text".to_string(),
                            self.span(),
                        ));
                    };
                    fields.insert(key.to_string(), pair[1].clone());
                }
                self.push(Value::record(fields));
                self.advance(frame);
                Ok(())
            }
            Opcode::BuildText => {
                let count = instruction.arg as usize;
                let floor = self.frames.last().map_or(0, |frame| frame.stack_base);
                let available = self.stack.len().saturating_sub(floor);
                if count > available {
                    return Err(Error::Runtime(
                        format!("bytecode asked for {count} values its frame never pushed"),
                        self.span(),
                    ));
                }
                let base = self.stack.len() - count;
                let mut text = crate::value::SmallString::new();
                for part in self.stack.drain(base..) {
                    if let Some(text_part) = part.as_text() {
                        text.push_str(text_part);
                    } else {
                        let rendered = part.to_string();
                        text.push_str(&rendered);
                    }
                }
                self.push(Value::from_kind(ValueKind::Text(text)));
                self.advance(frame);
                Ok(())
            }
            Opcode::Add => prof!("execute.Add", self.add(frame)),
            Opcode::AddInt => self.add_specialized(frame, NumericKind::Int),
            Opcode::AddNum => self.add_specialized(frame, NumericKind::Float),
            Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::Equal
            | Opcode::NotEqual
            | Opcode::Less
            | Opcode::LessEqual
            | Opcode::Greater
            | Opcode::GreaterEqual
            | Opcode::And
            | Opcode::Or
            | Opcode::In => prof!("execute.Binary", {
                let right = self.pop()?;
                let left = self.pop()?;
                let value = runtime::binary_op(self.span(), binary_operator(opcode), left, right)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }),
            Opcode::Neg | Opcode::Not => {
                let value = self.pop()?;
                let value = runtime::unary_op(self.span(), unary_operator(opcode), value)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            Opcode::Call => prof!("execute.Call", self.call(instruction, frame)),
            Opcode::CallMethod => self.call_method(instruction, frame),
            Opcode::Return => self.return_value(frame),
            Opcode::Break => {
                self.break_instructions += 1;
                self.break_loop(frame)
            }
            Opcode::Skip => {
                self.skip_instructions += 1;
                self.skip_loop(frame)
            }
            Opcode::Jump => prof!("execute.Jump", self.jump(instruction, frame)),
            Opcode::JumpIfFalse => prof!("execute.JumpIfFalse", {
                let target = instruction.arg as usize;
                let backwards = target <= self.frames[frame].ip;
                let value = self.pop()?;
                if backwards {
                    // A `repeat ... until` reads its condition at the end of a
                    // turn, so this jump runs backwards: false is a turn that
                    // goes round again, true is the turn that ends the loop. The
                    // turn was charged at the filler its `top` is, before its
                    // body ran; a jump that goes backwards spends nothing more.
                    if value.is_truthy() {
                        if !self.leave_post_test_loop(frame, instruction) {
                            self.advance(frame);
                        }
                    } else {
                        let back_edge = self.frames[frame].ip as u32;
                        if self.hot_loop_profiling {
                            self.record_loop_backedge(frame, back_edge);
                        }
                        if self.maybe_enter_osr(frame, back_edge)? {
                            return Ok(());
                        }
                        self.set_ip(frame, target);
                    }
                    return Ok(());
                }
                if value.is_truthy() {
                    // A `while`'s condition is where a turn *begins*, so it is
                    // where a turn is charged — the same point the tree-walking
                    // VM charges, immediately after its condition comes out
                    // truthy and before the body runs. Charging anywhere else
                    // counts turns the program never started: at the backward
                    // `JUMP` the turn is only over, not known to have another
                    // turn after it, so a cap of N refused a `while` of N turns
                    // here that the tree-walking VM ran to its end.
                    if let Some(site) = self.condition_site(frame, instruction) {
                        let index = self.loop_entry(frame, site);
                        self.charge_loop(index)?;
                    }
                    self.advance(frame);
                } else {
                    // A `while` that ends on its condition leaves the loop the way
                    // a sequence loop leaves by running out of values: its entry is
                    // given back. Keeping it let the next turn of an *enclosing*
                    // loop find the same entry and charge a loop that had already
                    // finished, so a nested `while` cost its cap in the sum of its
                    // siblings' turns rather than in its own.
                    if let Some(site) = self.condition_site(frame, instruction) {
                        if let Some(index) = self.loop_index(frame, site) {
                            self.leave_loop(frame, index);
                        }
                    }
                    self.set_ip(frame, target);
                }
                Ok(())
            }),
            Opcode::GetIter => prof!("execute.GetIter", self.start_loop(None, frame)),
            Opcode::GetRange => self.start_range(instruction, frame),
            Opcode::DefFunction => self.def_function(instruction, frame),
            Opcode::DefMethod => self.def_method(instruction, frame),
            Opcode::DefObject => self.def_object(instruction, frame),
            Opcode::DefField => {
                let value = self.pop()?;
                let name = self.constant_text(instruction.arg)?;
                let Some(pending) = self.pending_objects.last_mut() else {
                    return Err(Error::Runtime(
                        format!("'has {name}' is only valid inside an object declaration"),
                        self.span(),
                    ));
                };
                pending.fields.insert(name, value);
                self.advance(frame);
                Ok(())
            }
            Opcode::Try => self.push_handler(instruction, frame),
            Opcode::MightFail => self.push_guard(instruction, frame),
            // One arm of a `when ... matches`: test the subject at the top of
            // the operand stack (leaving it there for the arms after this one),
            // open a scope for the names the pattern binds, and push whether it
            // fit. The scope is opened whatever the answer so the arm's
            // `END_MATCH` on either path closes exactly one — a failure opens an
            // empty one and binds nothing, so a missed arm leaves no name behind.
            Opcode::Match => {
                let pattern = self.constant_pattern(instruction.arg)?;
                let subject = self.stack.last().cloned().ok_or_else(|| {
                    Error::Runtime(
                        "bytecode left the operand stack empty where a value was needed"
                            .to_string(),
                        self.span(),
                    )
                })?;
                self.locals.push(CapturedScope::new());
                let mut bindings = Vec::new();
                let matched = crate::pattern::match_pattern(&pattern, &subject, &mut bindings);
                if matched {
                    if let Some(scope) = self.locals.last_mut() {
                        for (name, value) in bindings {
                            crate::value::note_released_optional(scope.insert(name, value));
                        }
                    }
                }
                self.push(Value::YesNo(matched));
                self.advance(frame);
                Ok(())
            }
            Opcode::EndMatch => {
                self.pop_local_scope();
                self.advance(frame);
                Ok(())
            }
            // Reached only when every arm of a `when` missed and the statement
            // has no `otherwise`. The words are the tree-walking VM's, so a
            // program that fails here reports the same message on both engines.
            Opcode::MatchFail => Err(Error::Runtime(
                "when statement matched no pattern and has no otherwise".to_string(),
                self.span(),
            )),
            Opcode::Import => self.import(instruction, frame),
            Opcode::Module => self.module(instruction, frame),
            // The run of `EXPORT`s at the head of a module body is data the
            // `MODULE` that entered the block read before it started, so running
            // one does nothing. An `EXPORT` anywhere else is a file the compiler
            // did not write, and does nothing for the same reason.
            Opcode::Export => {
                self.advance(frame);
                Ok(())
            }
            Opcode::Test => {
                let (chunk, path) = self.child_path(frame, instruction.arg)?;
                let mut new_frame = self.frame_for(&chunk, path);
                new_frame.stack_base = self.stack.len();
                // Read before the advance below, so it is the `TEST`
                // instruction itself the loop is looked up from.
                new_frame.loop_owner = self.loop_at(frame);
                self.frames.push(new_frame);
                self.advance(frame);
                Ok(())
            }
            Opcode::Expect => {
                let expected = self.pop()?;
                let actual = self.pop()?;
                match crate::testing::assertions::assert_values_equal(&expected, &actual) {
                    Ok(()) => {
                        // `expect` is an expression: a passing comparison
                        // answers `nothing`, exactly as the tree-walking VM
                        // evaluates it. A statement position discards that
                        // value with the `POP` the compiler emits.
                        self.push(Value::Nothing());
                        self.advance(frame);
                        Ok(())
                    }
                    Err(failure) => {
                        self.expectation_failure = Some(failure.clone());
                        self.assertions_failed += 1;
                        Err(Error::Runtime(failure.to_string(), self.span()))
                    }
                }
            }
        }
    }

    fn advance(&mut self, frame: usize) {
        if let Some(frame) = self.frames.get_mut(frame) {
            frame.ip = frame.ip.saturating_add(1);
        }
    }

    fn set_ip(&mut self, frame: usize, target: usize) {
        let limit = self.code_len(frame);
        if let Some(frame) = self.frames.get_mut(frame) {
            frame.ip = target.min(limit);
        }
    }

    /// `JUMP`, which is a `while` loop's turn-over when it goes backwards.
    fn jump(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let ip = self.frames[frame].ip as u32;
        if instruction.arg <= ip {
            if self.hot_loop_profiling {
                self.record_loop_backedge(frame, ip);
            }
            if self.maybe_enter_osr(frame, ip)? {
                return Ok(());
            }
        }
        self.set_ip(frame, instruction.arg as usize);
        Ok(())
    }

    /// Enters compiled native code through OSR when the loop ending at
    /// `back_edge` is hot enough, applying either the completed block or the
    /// deoptimization snapshot back onto the live VM frame.
    ///
    /// Returns `Ok(true)` when execution was handed to native code and has
    /// already been synchronized (and possibly finished the frame). The caller
    /// must not overwrite the frame's instruction pointer in that case.
    ///
    /// OSR is restricted to the program's top-level `main` frame with no local
    /// scope active. The native subset models bindings as flat slots and treats
    /// `DROP` as a no-op, which is only sound when every binding resolves in the
    /// program's single scope and globals, never in call, catch or loop-turn
    /// locals.
    fn maybe_enter_osr(&mut self, frame: usize, back_edge: u32) -> Result<bool> {
        if !self.osr_enabled || !self.hot_loop_profiling || self.output_gate.is_some() {
            return Ok(false);
        }
        if frame != 0
            || self.frames.len() <= frame
            || !self.frames[frame].path.is_empty()
            || self.frames[frame].is_call
            || self.locals.len() != 1
        {
            return Ok(false);
        }
        let Some(block_index) = self.hot_block_index(frame) else {
            return Ok(false);
        };
        let Some(count) = self
            .block_profiles
            .get(block_index)
            .and_then(|block| {
                block
                    .loops
                    .iter()
                    .find(|entry| entry.back_edge == back_edge)
            })
            .map(|entry| entry.backedges)
        else {
            return Ok(false);
        };
        if count < u64::from(self.hot_loop_threshold) {
            return Ok(false);
        }
        let Some(site) = self.frames.get(frame).and_then(|entry| {
            entry
                .sites
                .iter()
                .find(|site| site.back_edge == back_edge && !site.iterator)
                .copied()
        }) else {
            return Ok(false);
        };
        let (chunk, path) = {
            let entry = &self.frames[frame];
            (entry.chunk.clone(), entry.path.clone())
        };
        let key = block_key(&chunk, &path);
        if !self.osr_blocks.contains_key(&key) {
            let program = match self.block_of(&chunk, &path) {
                Ok(block) => match compile_block(block, &chunk.constants) {
                    Ok(mut program) => {
                        program.set_max_iterations(self.max_iterations);
                        program.set_max_steps(self.max_steps);
                        Some(program)
                    }
                    Err(_) => None,
                },
                Err(_) => None,
            };
            self.osr_blocks.insert(
                key,
                OsrBlockCache {
                    _chunk: chunk.clone(),
                    program,
                    rejected_sites: HashSet::new(),
                },
            );
        }
        let site_key = (site.top, back_edge);
        let names = {
            let Some(cache) = self.osr_blocks.get(&key) else {
                return Ok(false);
            };
            if cache.rejected_sites.contains(&site_key) {
                return Ok(false);
            }
            let Some(program) = cache.program.as_ref() else {
                return Ok(false);
            };
            program.variable_names().to_vec()
        };
        let mut bindings = Vec::new();
        for name in &names {
            if let Some(value) = self.get_var(name) {
                bindings.push((name.clone(), value));
            }
        }
        let mut constants: Vec<String> = names
            .iter()
            .filter(|name| self.constants.contains(*name))
            .cloned()
            .collect();
        constants.sort();
        constants.dedup();
        let loop_iterations = self
            .loops
            .iter()
            .filter(|entry| entry.frame == frame)
            .map(|entry| (entry.top, entry.iterations))
            .collect();
        let entry = OsrEntry {
            entry_offset: site.top,
            bindings,
            constants,
            loop_iterations,
            initial_steps: self.steps,
        };
        let OsrTrackedRun {
            outcome: outcome_result,
            steps: steps_used,
            output: error_output,
            output_full: native_output_full,
            entered,
            bindings: error_bindings,
            constants: error_constants,
        } = {
            let Some(cache) = self.osr_blocks.get(&key) else {
                return Ok(false);
            };
            let Some(program) = cache.program.as_ref() else {
                return Ok(false);
            };
            program.run_osr_tracked_with_output(&entry, self.output_bytes, self.output_full)
        };
        let outcome = match outcome_result {
            Ok(outcome) => outcome,
            Err(error) => {
                let error = match error {
                    JitError::OsrUnsupported(_) => {
                        self.osr_rejections += 1;
                        if let Some(cache) = self.osr_blocks.get_mut(&key) {
                            cache.rejected_sites.insert(site_key);
                        }
                        return Ok(false);
                    }
                    JitError::Runtime(error) => error,
                    JitError::Trap(TrapKind::RecursionDepthLimit {
                        limit,
                        called_as,
                        span,
                    }) => Error::Limit(
                        LimitKind::CallDepth,
                        format!(
                            "Maximum call depth of {limit} reached while calling '{called_as}'"
                        ),
                        span.unwrap_or_else(|| self.span()),
                    ),
                    other => {
                        Error::Runtime(format!("native OSR execution failed: {other}"), self.span())
                    }
                };
                if entered {
                    self.osr_entries += 1;
                }
                let output_bytes = self.validate_osr_output(&error_output)?;
                self.commit_osr_output(error_output, output_bytes, native_output_full);
                self.steps = steps_used;
                // A caught runtime error resumes in the bytecode VM after
                // whatever assignments and constant declarations the native
                // run completed before faulting, matching baseline execution.
                for (name, value) in error_bindings {
                    self.bind(frame, &name, value);
                }
                self.merge_osr_constants(error_constants);
                return Err(error);
            }
        };
        match outcome {
            OsrOutcome::Deoptimized(snapshot) => {
                // Validate output charging and restore loop counts before
                // mutating any observable VM state, so a rejected restore
                // leaves counters, steps, output and frame untouched.
                let output_bytes = self.validate_osr_output(&snapshot.output)?;
                self.restore_osr_loop_iterations(frame, snapshot.loop_iterations)?;
                self.osr_entries += 1;
                self.osr_bailouts += 1;
                self.osr_deopts.push((snapshot.offset, snapshot.reason));
                self.steps = snapshot.steps_used;
                self.commit_osr_output(snapshot.output, output_bytes, native_output_full);
                for (name, value) in snapshot.bindings {
                    self.bind(frame, &name, value);
                }
                self.merge_osr_constants(snapshot.constants);
                self.stack.truncate(self.frames[frame].stack_base);
                self.stack.extend(snapshot.stack);
                self.frames[frame].ip = snapshot.offset as usize;
                Ok(true)
            }
            OsrOutcome::Completed {
                output,
                bindings,
                constants,
                steps_used,
            } => {
                let output_bytes = self.validate_osr_output(&output.output)?;
                self.osr_entries += 1;
                self.osr_completions += 1;
                self.steps = steps_used;
                for (name, value) in bindings {
                    self.bind(frame, &name, value);
                }
                self.merge_osr_constants(constants);
                self.commit_osr_output(output.output, output_bytes, native_output_full);
                let stack_base = self.frames[frame].stack_base;
                self.stack.truncate(stack_base);
                self.stack.push(output.value);
                self.frames[frame].ip = self.code_len(frame);
                self.unwind_frame()?;
                Ok(true)
            }
        }
    }

    /// Re-applies the snapshot's per-loop iteration counts on deoptimization.
    ///
    /// The snapshot names every loop in the compiled block. A count for a loop
    /// with no live entry is only meaningful when non-zero: active VM loops
    /// always have an entry, while a loop that already finished was reset to
    /// zero. If a non-zero count arrives with no live entry, recreate the entry
    /// from the frame's own loop site instead of dropping the count; if no such
    /// site exists, reject the restore rather than resuming with a stale cap.
    fn restore_osr_loop_iterations(
        &mut self,
        frame: usize,
        iterations: Vec<(u32, usize)>,
    ) -> Result<()> {
        let mut existing = Vec::new();
        let mut missing = Vec::new();
        for (top, count) in iterations {
            if let Some(index) = self
                .loops
                .iter()
                .rposition(|entry| entry.frame == frame && entry.top == top)
            {
                existing.push((index, count));
                continue;
            }
            if count == 0 {
                continue;
            }
            let site = self.frames.get(frame).and_then(|entry| {
                entry
                    .sites
                    .iter()
                    .find(|site| !site.iterator && site.top == top)
                    .copied()
            });
            let Some(site) = site else {
                return Err(Error::Runtime(
                    format!(
                        "cannot restore OSR loop iterations for loop at offset {top}: no matching loop entry"
                    ),
                    self.span(),
                ));
            };
            missing.push((site, count));
        }
        for (index, count) in existing {
            self.loops[index].iterations = count;
        }
        for (site, count) in missing {
            let index = self.loop_entry(frame, site);
            self.loops[index].iterations = count;
        }
        Ok(())
    }

    // -- hot-loop counters and IR lowering ---------------------------------

    /// Counts one entry of `chunk` for the current run.
    fn record_chunk_invocation(&mut self, chunk: &Arc<Chunk>) {
        if !self.hot_loop_profiling {
            return;
        }
        let key = Arc::as_ptr(chunk) as usize;
        if let Some(slot) = self.chunk_profile_ids.get(&key).copied() {
            if let Some(profile) = self.chunk_profiles.get_mut(slot) {
                profile.invocations += 1;
            }
            return;
        }
        let slot = self.chunk_profiles.len();
        self.chunk_profile_ids.insert(key, slot);
        self.chunk_profiles.push(ChunkInvocation {
            chunk: slot,
            invocations: 1,
        });
    }

    /// The chunk's slot in `chunk_profiles`, creating an entry with zero
    /// invocations when the block counters are first touched.
    fn chunk_profile_slot(&mut self, chunk: &Arc<Chunk>) -> usize {
        let key = Arc::as_ptr(chunk) as usize;
        if let Some(slot) = self.chunk_profile_ids.get(&key).copied() {
            return slot;
        }
        let slot = self.chunk_profiles.len();
        self.chunk_profile_ids.insert(key, slot);
        self.chunk_profiles.push(ChunkInvocation {
            chunk: slot,
            invocations: 0,
        });
        slot
    }

    /// The block's slot in `block_profiles`, resolved on first use and cached
    /// on the frame. Every frame running the same block shares one entry.
    fn hot_block_index(&mut self, frame: usize) -> Option<usize> {
        if let Some(index) = self.frames.get(frame)?.hot_block {
            return Some(index);
        }
        let (chunk, path) = {
            let entry = self.frames.get(frame)?;
            (entry.chunk.clone(), entry.path.clone())
        };
        let chunk_slot = self.chunk_profile_slot(&chunk);
        let key = block_key(&chunk, &path);
        let index = if let Some(index) = self.block_profile_ids.get(&key).copied() {
            index
        } else {
            let (name, loops) = match block_at(&chunk, &path) {
                Some(block) => (
                    block.name.clone(),
                    loop_sites(block)
                        .into_iter()
                        .map(|site| LoopHotness {
                            top: site.top,
                            back_edge: site.back_edge,
                            backedges: 0,
                            lowering: LoopLowering::Pending,
                        })
                        .collect(),
                ),
                None => (String::new(), Vec::new()),
            };
            let index = self.block_profiles.len();
            self.block_profiles.push(BlockHotness {
                chunk: chunk_slot,
                path: path.clone(),
                name,
                invocations: 0,
                loops,
            });
            self.block_profile_ids.insert(key, index);
            index
        };
        if let Some(entry) = self.frames.get_mut(frame) {
            entry.hot_block = Some(index);
        }
        Some(index)
    }

    /// Charges one block entry to its invocation counter.
    fn record_block_invocation(&mut self, frame: usize) {
        if !self.hot_loop_profiling {
            return;
        }
        if let Some(index) = self.hot_block_index(frame) {
            if let Some(profile) = self.block_profiles.get_mut(index) {
                profile.invocations += 1;
            }
        }
    }

    /// Charges one loop backedge and runs the verified IR lowering pass once
    /// the loop reaches the configured threshold.
    ///
    /// Lowering is read-only: it inspects a cloned block and the chunk's
    /// constant pool, stores only the resulting counters/summary, and never
    /// touches the frames, stack or instruction stream. A refused lowering is
    /// recorded as a fallback and the VM continues interpreting unchanged.
    fn record_loop_backedge(&mut self, frame: usize, back_edge: u32) {
        if !self.hot_loop_profiling {
            return;
        }
        let Some(block_index) = self.hot_block_index(frame) else {
            return;
        };
        let Some(loop_index) = self.block_profiles.get(block_index).and_then(|block| {
            block
                .loops
                .iter()
                .position(|entry| entry.back_edge == back_edge)
        }) else {
            return;
        };
        self.block_profiles[block_index].loops[loop_index].backedges += 1;
        let threshold = self.hot_loop_threshold;
        if threshold == 0 {
            return;
        }
        let count = self.block_profiles[block_index].loops[loop_index].backedges;
        if count < u64::from(threshold) {
            return;
        }
        if !matches!(
            self.block_profiles[block_index].loops[loop_index].lowering,
            LoopLowering::Pending
        ) {
            return;
        }
        let Some((chunk, path)) = self
            .frames
            .get(frame)
            .map(|entry| (entry.chunk.clone(), entry.path.clone()))
        else {
            return;
        };
        let Some(block) = block_at(&chunk, &path) else {
            return;
        };
        match lower_block(block, &chunk.constants) {
            Ok(function) => {
                self.hot_loops_lowered += 1;
                self.block_profiles[block_index].loops[loop_index].lowering =
                    LoopLowering::Lowered {
                        blocks: function.blocks.len(),
                        instructions: function.instruction_count(),
                        values: function.value_count as usize,
                    };
            }
            Err(error) => {
                self.hot_loop_lowering_fallbacks += 1;
                self.block_profiles[block_index].loops[loop_index].lowering =
                    LoopLowering::Fallback {
                        reason: error.to_string(),
                    };
            }
        }
    }

    // -- numeric specialization --------------------------------------------

    /// The slot in `numeric_blocks` for the block `frame` is running,
    /// entering it in the block table on first use.
    fn numeric_feedback_index(&mut self, frame: usize) -> Option<usize> {
        if let Some(index) = self.frames.get(frame)?.numeric_block {
            return Some(index);
        }
        let key = {
            let entry = self.frames.get(frame)?;
            block_key(&entry.chunk, &entry.path)
        };
        let index = match self.numeric_block_ids.get(&key) {
            Some(&index) => index,
            None => {
                let index = self.numeric_blocks.len();
                self.numeric_blocks.push(NumericFeedback::default());
                self.numeric_block_ids.insert(key, index);
                index
            }
        };
        if let Some(entry) = self.frames.get_mut(frame) {
            entry.numeric_block = Some(index);
        }
        Some(index)
    }

    /// The feedback recorded for the instruction at `ip` in `frame`,
    /// resolving the frame's shared block slot on first use.
    fn numeric_spec_at(&mut self, frame: usize, ip: usize) -> NumericSpec {
        let Some(index) = self.numeric_feedback_index(frame) else {
            return NumericSpec::Unseen;
        };
        self.numeric_blocks
            .get(index)
            .map(|block| block.get(ip))
            .unwrap_or_default()
    }

    /// Records `spec` for the instruction at `ip` in `frame`.
    fn set_numeric_spec(&mut self, frame: usize, ip: usize, spec: NumericSpec) {
        let Some(index) = self.numeric_feedback_index(frame) else {
            return;
        };
        if let Some(block) = self.numeric_blocks.get_mut(index) {
            block.set(ip, spec);
        }
    }

    /// `ADD`: the generic operation, with a monomorphic loop site promoted to a
    /// specialized fast path once it has seen enough same-kind numeric operands.
    ///
    /// Outside a loop there is no site to learn, so the generic operation runs
    /// directly. Inside one the operands are observed before the generic call
    /// consumes them; once the threshold is reached the next execution runs the
    /// specialized fast path, and a guard failure there falls back to the
    /// generic operation and resets the site to learn again.
    fn add(&mut self, frame: usize) -> Result<()> {
        let ip = self.frames[frame].ip;
        let in_loop = self.loop_written_at(frame, ip as u32).is_some();
        let right = self.pop()?;
        let left = self.pop()?;
        if !in_loop {
            let value = runtime::binary_op(self.span(), binary_operator(Opcode::Add), left, right)?;
            self.push(value);
            self.advance(frame);
            return Ok(());
        }
        match self.numeric_spec_at(frame, ip) {
            NumericSpec::Specialized(kind) => {
                let fast = match kind {
                    NumericKind::Int => add_int_fast(&left, &right),
                    NumericKind::Float => add_num_fast(&left, &right),
                };
                if let Some(value) = fast {
                    self.numeric_fast_path_hits += 1;
                    self.push(value);
                    self.advance(frame);
                    return Ok(());
                }
                self.numeric_fast_path_fallbacks += 1;
                self.set_numeric_spec(frame, ip, NumericSpec::Unseen);
            }
            spec => {
                let next = match (spec, numeric_kind(&left, &right)) {
                    (_, None) => NumericSpec::Unseen,
                    (NumericSpec::Monomorphic { kind, count }, Some(observed))
                        if kind == observed =>
                    {
                        if count.saturating_add(1) >= NUMERIC_SPECIALIZATION_THRESHOLD {
                            NumericSpec::Specialized(kind)
                        } else {
                            NumericSpec::Monomorphic {
                                kind,
                                count: count + 1,
                            }
                        }
                    }
                    (_, Some(kind)) => NumericSpec::Monomorphic { kind, count: 1 },
                };
                self.set_numeric_spec(frame, ip, next);
            }
        }
        let value = runtime::binary_op(self.span(), binary_operator(Opcode::Add), left, right)?;
        self.push(value);
        self.advance(frame);
        Ok(())
    }

    /// `ADD_INT` / `ADD_NUM`: runs the specialized fast path and guards its
    /// operands, falling back to the generic `ADD` operation when the guard does
    /// not hold.
    fn add_specialized(&mut self, frame: usize, kind: NumericKind) -> Result<()> {
        let right = self.pop()?;
        let left = self.pop()?;
        let fast = match kind {
            NumericKind::Int => add_int_fast(&left, &right),
            NumericKind::Float => add_num_fast(&left, &right),
        };
        if let Some(value) = fast {
            self.numeric_fast_path_hits += 1;
            self.push(value);
            self.advance(frame);
            return Ok(());
        }
        self.numeric_fast_path_fallbacks += 1;
        let value = runtime::binary_op(self.span(), binary_operator(Opcode::Add), left, right)?;
        self.push(value);
        self.advance(frame);
        Ok(())
    }

    // -- loops --------------------------------------------------------------

    /// `GET_ITER`, and `GET_RANGE` after it has built its sequence.
    ///
    /// Both pop the sequence they were given and keep it in the loop entry, so
    /// the loop body runs at the operand-stack height that was left behind and
    /// the `STORE` at the loop's `top` draws from the entry rather than the stack.
    fn start_loop(&mut self, sequence: Option<Sequence>, frame: usize) -> Result<()> {
        let value = self.pop()?;
        let sequence = match sequence {
            Some(sequence) => Some(sequence),
            None => {
                // A `for each` draws from a list and nothing else. The tree-walker
                // refuses every other type through the same helper, so the two
                // engines report the same Runtime error instead of zero turns.
                let items = expect_for_each_list(value, self.span())?;
                Some(Sequence::Each { items, index: 0 })
            }
        };
        self.push_loop(sequence, frame);
        Ok(())
    }

    /// `GET_RANGE`: builds a loop's sequence from its operands.
    ///
    /// `aux` counts them: one for `repeat n times`, two for `for each x from a to
    /// b`, three when a step is given.
    fn start_range(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let operands = self.pop_n(instruction.aux)?;
        let span = self.span();
        let sequence = match instruction.aux {
            1 => Sequence::Repeat {
                // The same helper the tree-walking VM reads the count through,
                // so a count one VM refuses is a count both refuse and a
                // fractional one truncates the same way in both.
                remaining: expect_repeat_count(
                    operands.first().unwrap_or(&Value::Nothing()),
                    span,
                )?,
            },
            _ => {
                let start = expect_range_number(
                    operands.first().unwrap_or(&Value::Nothing()),
                    "from",
                    span,
                )?;
                let end =
                    expect_range_number(operands.get(1).unwrap_or(&Value::Nothing()), "to", span)?;
                let step = expect_range_number(
                    operands.get(2).unwrap_or(&Value::Number(1.0)),
                    "by",
                    span,
                )?;
                Sequence::Range {
                    current: start,
                    end,
                    step,
                }
            }
        };
        self.push_loop(Some(sequence), frame);
        Ok(())
    }

    /// Records the loop the instruction at `frame`'s current position starts.
    fn push_loop(&mut self, sequence: Option<Sequence>, frame: usize) {
        let top = self.frames[frame].ip as u32 + 1;
        let Some(site) = self.frames[frame]
            .sites
            .iter()
            .find(|site| site.top == top)
            .copied()
        else {
            // Nothing jumps back to the next instruction, so this is not a loop
            // the file wrote a loop shape for. The body runs once, which is all a
            // file that says this can mean.
            self.advance(frame);
            return;
        };
        // The height to put the operand stack back to when this loop ends, which
        // is the height the loop body runs at: `GET_ITER`/`GET_RANGE` have
        // already popped the sequence they were given, so there is no
        // placeholder left on the stack for the loop to keep. Recording one
        // lower made leaving the loop truncate a value the enclosing frame had
        // pushed before the loop — a call's own argument — which the callee
        // then never received.
        let stack_base = self.stack.len();
        self.loops.push(Loop {
            kind: site.kind,
            iterator: sequence,
            top: site.top,
            back_edge: site.back_edge,
            exit: site.exit,
            iterations: 0,
            frame,
            stack_base,
            variable: None,
            iteration_scope: None,
            locals_base: self.locals.len(),
        });
        self.advance(frame);
    }

    /// The active per-turn scopes visible to `frame`, innermost first.
    ///
    /// A `catch`, `finally`, `test` or `object` body runs in a child frame of
    /// the block that entered it, so its instructions are lexically inside the
    /// loops of the parent frame. Follow [`Frame::loop_owner`] to the loops
    /// around that entry point, skipping loops without a per-turn scope
    /// (`while`, `repeat`). A function call frame and a declared `module ... end`
    /// body are boundaries and never inherit an enclosing loop's turn scope.
    fn visible_iteration_scopes(&self, frame: usize) -> VisibleIterationScopes<'_> {
        let owner = if self.loops.is_empty() {
            None
        } else {
            self.iteration_scope_owner(frame)
        };
        VisibleIterationScopes {
            loops: self.loops.iter().rev(),
            frame,
            owner,
        }
    }

    /// The loop-owning frame and instruction offset whose turn scopes a child
    /// block inherits, or `None` when `frame` is a module/call boundary or not
    /// lexically inside a loop.
    fn iteration_scope_owner(&self, frame: usize) -> Option<(usize, u32)> {
        let current = self.frames.get(frame)?;
        if current.module_body.is_some() || current.is_call {
            return None;
        }
        let owner = current.loop_owner?;
        if self.frames.iter().enumerate().any(|(index, entry)| {
            index > owner.frame && index <= frame && (entry.module_body.is_some() || entry.is_call)
        }) {
            return None;
        }
        Some((owner.frame, owner.site.top))
    }

    /// The local scope a fresh `set` in a module body belongs to while `frame`
    /// runs, taken from the innermost live module or call frame that owns one.
    ///
    /// A `catch`, `finally`, `test` or `object` frame is a child block of the
    /// scope that entered it and carries no durable scope of its own, so a
    /// fresh binding it makes goes to that enclosing module or call scope
    /// rather than to the transient handler scope about to be truncated —
    /// matching the tree-walking VM's `max(module_scope_base, frame_scope_base)`.
    fn module_durable_scope(&self, frame: usize) -> Option<usize> {
        self.frames
            .iter()
            .take(frame + 1)
            .rev()
            .find_map(|entry| entry.durable_scope)
            .filter(|index| *index < self.locals.len())
    }

    /// The index in [`BytecodeVm::locals`] of the live per-turn scope of a loop
    /// visible to `frame` that binds `name`, innermost first.
    ///
    /// A file module runs in a `globals_only` frame, where a plain write reaches
    /// the globals — except for a `for each` / `for each from` variable, which
    /// each turn binds in a local scope. Reads resolve locals first, so a write
    /// to that variable has to land in the same scope or a `set` would change a
    /// global the loop's own reads never see.
    fn iteration_scope_holding(&self, frame: usize, name: &str) -> Option<usize> {
        self.visible_iteration_scopes(frame).find(|index| {
            self.locals
                .get(*index)
                .is_some_and(|scope| scope.contains_key(name))
        })
    }

    /// The innermost active per-turn scope visible to `frame`, whether or not it
    /// already binds a particular name.
    fn active_iteration_scope(&self, frame: usize) -> Option<usize> {
        self.visible_iteration_scopes(frame).next()
    }

    /// Where a plain `STORE` will write, resolved exactly as [`BytecodeVm::bind`]
    /// resolves it, so a rollback puts the previous value back in the same
    /// table the write landed in.
    fn store_target(&self, frame: usize, name: &str) -> StoreTarget {
        if self.frames[frame].globals_only {
            if self.loops.is_empty() {
                return StoreTarget::Global;
            }
            if let Some(index) = self.iteration_scope_holding(frame, name) {
                return StoreTarget::Local(index);
            }
            if self.globals.contains_key(name) {
                return StoreTarget::Global;
            }
            if let Some(index) = self.active_iteration_scope(frame) {
                return StoreTarget::Local(index);
            }
            return StoreTarget::Global;
        }
        for (index, scope) in self.locals.iter().enumerate().rev() {
            if scope.contains_key(name) {
                return StoreTarget::Local(index);
            }
        }
        if self.module_depth > 0 {
            // A loop opened inside the module body keeps its turn scope above
            // the module's own scope, so its first-bound names land there.
            if let Some(index) = self.active_iteration_scope(frame) {
                return StoreTarget::Local(index);
            }
            return match self.module_durable_scope(frame) {
                Some(index) => StoreTarget::Local(index),
                None => match self.locals.len().checked_sub(1) {
                    Some(index) => StoreTarget::Local(index),
                    None => StoreTarget::None,
                },
            };
        }
        if self.globals.contains_key(name) {
            return StoreTarget::Global;
        }
        // A name first bound inside a `for each` / `for ... from` body belongs
        // to that turn's scope, so a closure declared in the turn captures it.
        if let Some(index) = self.active_iteration_scope(frame) {
            return StoreTarget::Local(index);
        }
        StoreTarget::Global
    }

    fn binding_at(&self, target: &StoreTarget, name: &str) -> Option<Value> {
        match target {
            StoreTarget::Global => self.globals.get(name).cloned(),
            StoreTarget::Local(index) => self
                .locals
                .get(*index)
                .and_then(|scope| scope.get(name))
                .cloned(),
            StoreTarget::None => None,
        }
    }

    /// Undoes the stores of the multiple assignment being executed, newest
    /// first. Called when a later store in the same run refuses.
    fn rollback_pending_stores(&mut self) {
        while let Some(pending) = self.pending_stores.pop() {
            let PendingStore {
                target,
                name,
                previous,
                previous_explicit_nothing,
            } = pending;
            match target {
                StoreTarget::Global => {
                    match previous {
                        Some(value) => {
                            crate::value::note_released_optional(
                                self.globals.insert(name.clone(), value),
                            );
                        }
                        None => {
                            crate::value::note_released_optional(self.globals.remove(&name));
                        }
                    }
                    if previous_explicit_nothing {
                        self.explicit_nothing_bindings.insert(name.clone());
                    } else {
                        self.explicit_nothing_bindings.remove(&name);
                    }
                }
                StoreTarget::Local(index) => {
                    if let Some(scope) = self.locals.get_mut(index) {
                        match previous {
                            Some(value) => {
                                crate::value::note_released_optional(
                                    scope.insert_reusing(&name, value),
                                );
                            }
                            None => {
                                crate::value::note_released_optional(scope.shift_remove(&name));
                            }
                        }
                    }
                }
                StoreTarget::None => {}
            }
            self.recycle_store_name(name);
        }
    }

    /// Keeps a released store name for reuse when the pool still has room.
    fn recycle_store_name(&mut self, name: String) {
        if self.recycled_store_names.len() < MAX_RECYCLED_STORE_NAMES {
            self.recycled_store_names.push(name);
        }
    }

    /// Whether `name` is the variable of an active loop in `frame`'s body.
    ///
    /// The bytecode VM shadows a loop's variable by writing the name it
    /// displaced, not by adding a local scope, so the name is not in `locals`.
    /// The tree-walking VM gives each turn its own scope, where a constant is
    /// shadowed; this is the same answer for the store refusal.
    fn is_active_loop_variable(&self, frame: usize, name: &str) -> bool {
        self.loops.iter().rev().any(|entry| {
            entry.frame == frame
                && entry
                    .variable
                    .as_ref()
                    .is_some_and(|variable| variable.name == name)
        })
    }

    /// Whether `name` is bound in the per-turn iteration scope of an active
    /// `for each` or `for ... from` loop visible to `frame`.
    fn is_iteration_loop_variable(&self, frame: usize, name: &str) -> bool {
        self.visible_iteration_scopes(frame).any(|index| {
            self.locals
                .get(index)
                .is_some_and(|scope| scope.contains_key(name))
        })
    }

    /// A plain `STORE`: binds the top of the stack and remembers the binding it
    /// displaced until the run of stores ends.
    fn store_plain(&mut self, name: &str, frame: usize) -> Result<()> {
        // A write that lands in a scope is not a write to a constant: the
        // tree-walking VM writes a local of the same name rather than refusing
        // it, so this refuses only a write that reaches the globals above the
        // module boundary (a declared module's own scope is a local shadow,
        // pinned by `edge_a_set_inside_a_module_does_not_rebind_a_constant_of_the_program`).
        // A loop's variable is that kind of shadow even though it is stored
        // over the name it displaced rather than in a local scope.
        let target = self.store_target(frame, name);
        if self.module_depth == 0
            && matches!(&target, StoreTarget::Global)
            && !self.is_active_loop_variable(frame, name)
        {
            self.refuse_constant_rebind(name)?;
        }
        let previous = self.binding_at(&target, name);
        let previous_explicit_nothing = self.explicit_nothing_bindings.contains(name);
        let value = self.pop()?;
        let pending_import_placeholder = self.pending_import_placeholder.take();
        let is_import_placeholder =
            pending_import_placeholder.as_deref() == Some(name) && value.is_nothing();
        self.bind(frame, name, value);
        if is_import_placeholder {
            self.clear_explicit_nothing(name);
        }
        let store_name = match self.recycled_store_names.pop() {
            Some(mut recycled) => {
                recycled.clear();
                recycled.push_str(name);
                recycled
            }
            None => name.to_string(),
        };
        self.pending_stores.push(PendingStore {
            target,
            name: store_name,
            previous,
            previous_explicit_nothing,
        });
        self.advance(frame);
        Ok(())
    }

    /// Ends a run of consecutive `STORE`s, keeping the recorded names for reuse.
    fn clear_pending_stores(&mut self) {
        while let Some(pending) = self.pending_stores.pop() {
            self.recycle_store_name(pending.name);
        }
    }

    /// `STORE`, which is either a plain binding or a loop's variable.
    ///
    /// A loop's variable is the one `STORE` that sits on its loop's `top`: the
    /// loop keeps its sequence in its own entry, and the instruction at `top` is
    /// where the next value is drawn from it. Every other `STORE` binds what the
    /// statement pushed.
    ///
    /// Only the plain binding refuses a write onto a constant. The loop-variable
    /// path is the loop's own per-turn binding of its iterator's element rather
    /// than a write the program wrote, and it shadows: the tree-walking VM gives
    /// each turn of a `for each` its own scope, so `constant X to 1` followed by
    /// `for each X in [1, 2]` reads 1 and 2 inside the loop and 1 after it.
    fn store(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let ip = self.frames[frame].ip as u32;
        self.with_constant_text(frame, instruction.arg, |vm, name| {
            vm.store_named(frame, ip, name)
        })
    }

    /// [`BytecodeVm::store`] with the bound name already borrowed.
    fn store_named(&mut self, frame: usize, ip: u32, name: &str) -> Result<()> {
        let Some(site) = self.frames[frame]
            .sites
            .iter()
            .find(|site| site.iterator && site.top == ip)
            .copied()
        else {
            let result = prof!("store.plain", self.store_plain(name, frame));
            if result.is_err() {
                self.rollback_pending_stores();
            }
            return result;
        };

        // A loop variable is not part of a multiple assignment's run, even if a
        // malformed file placed it next to one.
        self.clear_pending_stores();
        self.pending_import_placeholder = None;
        let index = self.loop_entry(frame, site);
        // The value for this turn is taken before the turn is charged, so a loop
        // that has run out does not spend an iteration on the fact.
        //
        // An entry with no sequence is a file the compiler did not write. The
        // loop's own `GET_ITER` or `GET_RANGE` draws the sequence and sits
        // immediately above this `STORE`, so reaching the `STORE` without one
        // means a jump landed on the `STORE` itself — the entry was created here
        // rather than by the loop's opening instruction. Reported like every
        // other malformed bytecode (`pop`, `constant`, `child_path`): a hostile
        // file is a diagnostic, never a reason to abort the process.
        let span = self.span();
        let kind = self.loops[index].kind;
        let Some(sequence) = self.loops[index].iterator.as_ref() else {
            return Err(no_sequence(kind, span));
        };
        if peek(sequence).is_none() {
            self.leave_loop(frame, index);
            return Ok(());
        }
        self.charge_loop(index)?;
        // The sequence is still there: the budget was charged against the entry,
        // and `leave_loop` — the only thing that removes one — was not reached.
        let Some(sequence) = self.loops[index].iterator.as_mut() else {
            return Err(no_sequence(kind, span));
        };
        let value = take(sequence, span)?.unwrap_or(Value::Nothing());
        if binds_iteration_scope(kind) {
            // The turn that just ended keeps its variable only in the closures it
            // handed one to, because those captured a copy of the scope. This
            // turn reuses the scope, clearing what the last turn bound, so a
            // closure declared in it captures this value rather than the one the
            // next turn will write — and a turn that captures nothing costs no
            // new map.
            match self.loops[index].iteration_scope {
                Some(base) if base < self.locals.len() => {
                    self.truncate_locals(base + 1);
                    self.clear_local_scope(base);
                    let scope = &mut self.locals[base];
                    scope.insert_reusing(name, value);
                }
                _ => {
                    let base = self.locals.len();
                    self.locals.push(CapturedScope::new());
                    self.locals[base].insert_reusing(name, value);
                    self.loops[index].iteration_scope = Some(base);
                }
            }
        } else {
            self.bind(frame, name, value);
        }
        self.advance(frame);
        Ok(())
    }

    fn bind(&mut self, frame: usize, name: &str, value: Value) {
        match self.store_target(frame, name) {
            StoreTarget::Global => {
                self.note_explicit_global_value(name, &value);
                self.set_global_str(name, value);
            }
            StoreTarget::Local(index) => {
                if let Some(scope) = self.locals.get_mut(index) {
                    crate::value::note_released_optional(scope.insert_reusing(name, value));
                }
            }
            StoreTarget::None => {}
        }
    }

    /// The index in [`BytecodeVm::loops`] of the loop at `site`, creating it the
    /// first time that loop is reached.
    ///
    /// Matched on the frame as well as the offsets. Offsets alone are not
    /// enough: two blocks in one file — a second `test`, say — have the same
    /// instruction offsets for their first loop, so a lookup that ignored the
    /// frame would find the *other* block's loop, and its stack base would be
    /// truncated to on the way out.
    fn loop_entry(&mut self, frame: usize, site: LoopSite) -> usize {
        if let Some(index) = self.loop_index(frame, site) {
            // The entry was made by the loop's own opening instruction, which runs
            // before the loop's `STORE` — and so before the loop has displaced
            // anything. Recording the shadow here, on the first turn, is what puts
            // back the binding that was there *before* the loop rather than the
            // one the loop itself wrote.
            if self.loops[index].variable.is_none() && !binds_iteration_scope(site.kind) {
                let shadowed = self.shadow_of(site, frame);
                self.loops[index].variable = shadowed;
            }
            return index;
        }
        self.loops.push(Loop {
            kind: site.kind,
            iterator: None,
            top: site.top,
            back_edge: site.back_edge,
            exit: site.exit,
            // Both loop forms are charged where the tree-walking VM charges: at
            // the instruction that begins a turn — a sequence loop's `STORE` at
            // its `top`, which runs once per turn, and a `while`'s condition,
            // which comes out true once per turn. A turn that runs to its end, a
            // `break` that leaves the loop and a `skip` that starts the next one
            // all reach one of those between them, so a cap of three is three
            // turns on both engines whatever way the loop left them.
            //
            // A sequence loop's `GET_ITER` and `GET_RANGE` draw its entry before
            // the first turn; a `while`'s entry is drawn by the charge for that
            // first turn, since the condition is the first instruction it has.
            // Both are reached through `loop_entry`, so a loop an abrupt exit
            // leaves before its first charge has an entry to leave.
            iterations: 0,
            frame,
            stack_base: self.frames[frame].stack_base,
            variable: if binds_iteration_scope(site.kind) {
                None
            } else {
                self.shadow_of(site, frame)
            },
            iteration_scope: None,
            locals_base: self.locals.len(),
        });
        self.loops.len() - 1
    }

    /// The index in [`BytecodeVm::loops`] of the loop at `site`, or `None` when
    /// that loop has no entry — because it has not been reached yet, or because
    /// something already dropped it.
    fn loop_index(&self, frame: usize, site: LoopSite) -> Option<usize> {
        self.loops.iter().position(|entry| {
            entry.frame == frame && entry.top == site.top && entry.back_edge == site.back_edge
        })
    }

    /// What the name at `site`'s `STORE` is bound to right now, or `None` when the
    /// site is not an iterator's variable or the name is bound nowhere.
    ///
    /// Recorded once, when the loop entry is created, so every turn of the loop
    /// displaces the same binding — the one that was there before the loop, not
    /// the one a previous turn wrote.
    fn shadow_of(&self, site: LoopSite, frame: usize) -> Option<LoopVariable> {
        if !site.iterator {
            return None;
        }
        let instruction = self.instruction_at(frame, site.top as usize).ok()??;
        let name = self.constant_text(instruction.arg).ok()?;
        let shadowed = match self
            .locals
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, scope)| scope.get(&name).map(|value| (index, value.clone())))
        {
            Some((index, value)) => Shadowed::Local(index, value),
            None => match self.globals.get(&name) {
                Some(value) => Shadowed::Global(value.clone()),
                None => Shadowed::Unbound,
            },
        };
        Some(LoopVariable { name, shadowed })
    }

    /// Leaves the loop at `index`: its sequence is released and execution
    /// continues after it.
    fn leave_loop(&mut self, frame: usize, index: usize) {
        let loop_entry = self.loops.remove(index);
        let exit = loop_entry.exit;
        let base = loop_entry.stack_base;
        self.stack.truncate(base);
        if let Some(scope) = loop_entry.iteration_scope {
            if self.handling_failure {
                self.deferred_scopes.push(scope);
            } else {
                self.truncate_locals(scope);
            }
        } else {
            // A `while` or `repeat` has no per-turn scope of its own; any scope
            // opened inside its body (a `when` arm's pattern scope) still ends
            // when a `break` leaves the loop.
            self.truncate_locals(loop_entry.locals_base);
        }
        if let Some(variable) = loop_entry.variable {
            self.put_back_binding(variable);
        }
        self.set_ip(frame, exit as usize);
    }

    /// Puts back the binding a loop's variable displaced, holding it back while a
    /// failure is still being handled.
    ///
    /// A `break` written in a `catch` body leaves the loop the body is inside,
    /// and the `finally` of the `try` that body belongs to is still owed: the
    /// tree-walking VM runs it before the turn ends, and the turn is what puts the
    /// loop's variable back. So while that `finally` is outstanding the binding is
    /// held rather than restored, and [`Self::handle_failure`] restores it once
    /// both bodies have run. Everywhere else — a `break` in the loop's own body,
    /// where the `finally` bodies the jump passes through have already run — it is
    /// put back at once.
    fn put_back_binding(&mut self, variable: LoopVariable) {
        if self.handling_failure {
            self.deferred_bindings.push(variable);
        } else {
            self.restore_shadowed(variable);
        }
    }

    /// Puts back every binding [`Self::put_back_binding`] held, outermost first.
    fn restore_deferred_bindings(&mut self) {
        for variable in std::mem::take(&mut self.deferred_bindings) {
            self.restore_shadowed(variable);
        }
        for scope in std::mem::take(&mut self.deferred_scopes) {
            self.truncate_locals(scope);
        }
    }

    /// Drops the loops above `base`, innermost first, putting back the bindings
    /// their variables displaced.
    ///
    /// A failure that leaves a loop abandons it rather than finishing it, so the
    /// truncation the handler does on its way out has to do what
    /// [`Self::leave_loop`] does on a `break`: a loop that is gone must not leave
    /// its variable bound. Without this the name read after the `try` would be
    /// the loop's last value, which is not what the tree-walking VM reads — each
    /// of its turns runs in a scope that is popped however the turn ends.
    fn unwind_loops(&mut self, base: usize) {
        while self.loops.len() > base {
            let Some(loop_entry) = self.loops.pop() else {
                break;
            };
            if let Some(scope) = loop_entry.iteration_scope {
                self.truncate_locals(scope);
            }
            if let Some(variable) = loop_entry.variable {
                self.restore_shadowed(variable);
            }
        }
    }

    /// Puts back the binding a loop's variable displaced, as the tree-walking VM
    /// does when it pops the scope each turn of the loop ran in.
    fn restore_shadowed(&mut self, variable: LoopVariable) {
        let LoopVariable { name, shadowed } = variable;
        match shadowed {
            Shadowed::Unbound => {
                for scope in self.locals.iter_mut().rev() {
                    if let Some(value) = scope.shift_remove(&name) {
                        crate::value::note_released_optional(Some(value));
                        return;
                    }
                }
                crate::value::note_released_optional(self.globals.remove(&name));
            }
            Shadowed::Local(index, value) => {
                if let Some(scope) = self.locals.get_mut(index) {
                    crate::value::note_released_optional(scope.insert(name, value));
                }
            }
            Shadowed::Global(value) => {
                crate::value::note_released_optional(self.globals.insert(name, value));
            }
        }
    }

    /// `BREAK`: leaves the innermost loop the instruction sits in.
    ///
    /// The loop is found from the offset of the instruction being executed, not
    /// from the top of [`BytecodeVm::loops`]: a `while` draws its loop entry
    /// when it turns over, so on its first turn there is no entry for it yet and
    /// the innermost entry on the stack belongs to some *outer* loop. Leaving
    /// that one would be the worst available answer — the wrong loop, silently
    /// shortened — so the offset decides, and no loop at the offset is a refusal
    /// rather than a jump.
    fn break_loop(&mut self, frame: usize) -> Result<()> {
        let Some(owner) = self.loop_at(frame) else {
            return Err(Error::Runtime(
                "'break' is only valid inside a loop".to_string(),
                self.span(),
            ));
        };
        self.leave_owned_loop(frame, owner)
    }

    /// `SKIP`: goes on to the next turn of the innermost loop the instruction
    /// sits in, abandoning the rest of this turn's body.
    ///
    /// Going to the loop's `top` rather than past it is what makes a skipped turn
    /// cost exactly what an ordinary one costs: a sequence loop draws and
    /// charges its next value there, and a `while` evaluates its condition, so
    /// neither spends an iteration the body never asked for.
    fn skip_loop(&mut self, frame: usize) -> Result<()> {
        let Some(owner) = self.loop_at(frame) else {
            return Err(Error::Runtime(
                "'skip' is only valid inside a loop".to_string(),
                self.span(),
            ));
        };
        self.turn_over_to(frame, owner)
    }

    /// Ends the loop `owner` names, from an instruction running in `frame`.
    ///
    /// Shared by `break` and `skip`, because everything the two have to do before
    /// the jump is the same: create the entry if the loop has not drawn one yet,
    /// run the `finally` of every `try` written inside the body being left, and
    /// finish the frames between the instruction and the loop — a `catch`,
    /// `finally`, `test` or `object` body the abrupt exit passes through on its
    /// way out. What differs is only where the owning frame goes afterwards.
    fn leave_owned_loop(&mut self, frame: usize, owner: LoopOwner) -> Result<()> {
        self.prepare_exit(frame, owner)?;
        // A `finally` that fails and is handled drops the loops its `try` was
        // written inside, so the entry this jump was leaving can be gone by the
        // time it gets here — and the handler that handled the failure has
        // already put the frame where it belongs. Reaching for the entry anyway
        // would be a removal from an empty stack.
        if let Some(index) = self.loop_index(owner.frame, owner.site) {
            self.leave_loop(owner.frame, index);
        }
        Ok(())
    }

    /// [`Self::leave_owned_loop`] for a `skip`: the loop is left by turning over
    /// to its `top`, with its entry kept.
    fn turn_over_to(&mut self, frame: usize, owner: LoopOwner) -> Result<()> {
        self.prepare_exit(frame, owner)?;
        // The same dropped entry as in [`Self::leave_owned_loop`]: a `finally`
        // that failed and was handled has already turned the frame over, so
        // there is no turn left to go on to.
        let Some(index) = self.loop_index(owner.frame, owner.site) else {
            return Ok(());
        };
        let (top, base, locals_base, iteration_scope) = {
            let entry = &self.loops[index];
            (
                entry.top,
                entry.stack_base,
                entry.locals_base,
                entry.iteration_scope,
            )
        };
        // A `skip` leaves the rest of the turn, including any `when` arm that
        // was running, so its pattern scope goes before the next turn starts.
        // The loop's own per-turn scope stays, because the next turn reuses it.
        match iteration_scope {
            Some(scope) => self.truncate_locals(scope + 1),
            None => self.truncate_locals(locals_base),
        }
        // The turn this is starting is charged by the instruction it lands on —
        // the `STORE` of a sequence loop, and a `while`'s condition — so a
        // `while` that skips every turn is charged exactly as one that runs every
        // turn. Nothing is charged here: charging it as well is what made a
        // `skip` cost two turns, and stopped a `while` of N turns at a cap of N.

        // The operand stack goes back to the height this loop began at, which
        // is `base` for both loop shapes: `GET_ITER`/`GET_RANGE` popped the
        // sequence, so a sequence loop keeps nothing on the stack either. A
        // `skip` that kept `base + 1` here would leave a stray value behind
        // that the next turn pushed on top of.
        self.stack.truncate(base);
        self.set_ip(owner.frame, top as usize);
        Ok(())
    }

    /// Everything a `break` or a `skip` does before it jumps, and the record that
    /// it did.
    ///
    /// An exit from a frame that is not the loop's own frame has left the block it
    /// was written in — a `catch` or `finally` body, a `test` or an `object` body
    /// — and that block's caller is waiting to be told whether the region it owns
    /// is one the program has gone past. The flag says so, and is read by
    /// [`BytecodeVm::drive`], which is where the block being left comes to an end.
    ///
    /// A failure on the way out clears it again: a `finally` that could not run
    /// leaves the region by the failing path, and the handler that catches it
    /// carries on after its own region as it was written to.
    ///
    /// The loop the exit was leaving keeps whatever entry it had, and no new one
    /// is made here. Every loop draws its entry before its body can run — a
    /// sequence loop at its `GET_ITER` or `GET_RANGE`, a `while` at the condition
    /// that let the turn begin — so the only way to reach this with no entry is a
    /// `finally` on the way out that failed and was handled: handling it unwound
    /// the loops its `try` was written inside, which is this one, and put the
    /// frame where the program goes next. The tree-walking VM abandons a loop
    /// whose turn fails the same way, and resumes after the `try`.
    ///
    /// Making an entry here regardless resurrected the abandoned loop with no
    /// sequence to draw from, so `leave_owned_loop` found something to leave and
    /// sent the frame to that loop's exit — over the position the handler had
    /// just chosen. It landed back on the right instruction by accident, through
    /// a second abandoned loop's exit, and said so only because
    /// [`BytecodeVm::store`] refuses a loop with no sequence rather than
    /// inventing one. [`Self::leave_owned_loop`] and [`Self::turn_over_to`] both
    /// end at nothing when there is no entry, which is the answer here.
    fn prepare_exit(&mut self, frame: usize, owner: LoopOwner) -> Result<()> {
        let crossed = owner.frame != frame;
        let outcome = self
            .abandon_handlers(owner)
            .and_then(|()| self.unwind_frames_above(owner.frame));
        if let Err(error) = outcome {
            self.abrupt_exit = false;
            return Err(error);
        }
        self.abrupt_exit = crossed;
        Ok(())
    }

    /// The innermost loop the instruction running in `frame` acts on, and the
    /// frame that owns it. `None` when that instruction is in no loop at all.
    ///
    /// A block with its own frame carries the loop it was written inside in
    /// [`Frame::loop_owner`], so a `break` in a `catch`, `finally`, `test` or
    /// `object` body names the loop enclosing the `TRY`, `TEST` or `DEF_OBJECT`
    /// that entered it — which is what the tree-walking VM answers, and which
    /// leaves a call frame out of it: a function body records none, so a `break`
    /// there is still a `break` in no loop.
    ///
    /// It is also what a block being entered records, before its own frame
    /// exists: the loop a frame is written inside is the one at the instruction
    /// that entered it.
    fn loop_at(&self, frame: usize) -> Option<LoopOwner> {
        self.loop_written_at(frame, self.frames[frame].ip as u32)
    }

    /// [`Self::loop_at`] at `at` in `frame`'s own block rather than at its current
    /// instruction, for the frame a `catch` or a `finally` body is entered from:
    /// that body was written where its `TRY` is, and the `TRY` is where the
    /// handler records it.
    fn loop_written_at(&self, frame: usize, at: u32) -> Option<LoopOwner> {
        self.loop_around(frame, at)
            .or(self.frames[frame].loop_owner)
    }

    /// The innermost loop of `frame`'s own block whose body `at` sits in.
    ///
    /// A loop's body is the inclusive instruction range from its `top` to its
    /// backward jump, which no two loops in one block share — an inner loop's
    /// range is nested inside the outer's and a sibling's is beside it — so the
    /// highest `top` among the matches is the innermost loop.
    fn loop_around(&self, frame: usize, at: u32) -> Option<LoopOwner> {
        self.frames[frame]
            .sites
            .iter()
            .filter(|site| site.top <= at && at <= site.back_edge)
            .max_by_key(|site| site.top)
            .map(|site| LoopOwner { frame, site: *site })
    }

    /// Finishes the frames above `keep`, so that an abrupt exit takes the blocks
    /// it passes through with it.
    ///
    /// Each frame is finished as [`BytecodeVm::unwind_frame`] finishes one: its
    /// loops are dropped, its handlers and scopes released and its operand-stack
    /// slots given back. Two things are different, and both follow from there
    /// being no caller left to receive what a finished frame leaves: no value is
    /// pushed for one, and no call depth is given back — a `break` in a function
    /// body is refused, so the frame running one belongs to the block the loop
    /// was written in and never to a call above it.
    ///
    /// A module body among them publishes nothing and declares nothing, which is
    /// the rollback [`BytecodeVm::discard_frames_above`] does for a failure and
    /// the one the tree-walking VM does for a body an exit left early: leaving
    /// the name registered would answer a later `module` of the same name with
    /// `is already declared` and a later `import` of it with a module that
    /// published nothing.
    fn unwind_frames_above(&mut self, keep: usize) -> Result<()> {
        while self.frames.len() > keep + 1 {
            self.finish_top_frame()?;
        }
        // A `map` the surviving frame started is given up for the same reason
        // `discard_frames_above` gives one up: the frame's `CALL` was waiting for
        // the callee that has just gone, and a `break` out of a loop the map was
        // called from is the third way to take a frame away.
        if let Some(surviving) = self.frames.get_mut(keep) {
            surviving.pending_list_call = None;
        }
        Ok(())
    }

    /// Finishes the topmost frame, which is one step of
    /// [`BytecodeVm::unwind_frames_above`] — split out because
    /// [`BytecodeVm::abandon_handlers`] stops between frames.
    fn finish_top_frame(&mut self) -> Result<()> {
        let Some(mut frame) = self.frames.pop() else {
            return Ok(());
        };
        self.materialize_sra(&mut frame);
        if let Some(name) = frame.module_body.as_deref() {
            self.record_declared_module(name);
            self.declared_modules.remove(name);
            self.module_depth = self.module_depth.saturating_sub(1);
            self.importing.pop();
        }
        self.unwind_loops(frame.loop_base);
        self.handlers.truncate(frame.handler_base);
        self.truncate_locals(frame.locals_base);
        self.stack.truncate(frame.stack_base);
        // An `object` body registers its type however it is left, as it does
        // when it runs to the end: the tree-walking VM registers the type
        // before it runs the statements after the declarations, so a `break`
        // in one of those leaves the type declared.
        if frame.object_body {
            let name = self
                .block_of(&frame.chunk, &frame.path)
                .map(|block| block.name.clone())
                .unwrap_or_default();
            self.finish_object(&name)?;
        }
        Ok(())
    }

    /// Runs and drops the `finally` of every `try` whose protected region an exit
    /// out of the loop `owner` names is passing through, so none is left
    /// installed over code the program has gone past.
    ///
    /// The instruction that pops a handler is the `NOP` closing its protected
    /// region, and a jump out of the loop never reaches it. An abandoned handler
    /// would go on catching failures raised long after the region that could have
    /// caught them, so they are run and dropped here. The `finally` runs because
    /// the tree-walking VM runs it too: a `break` leaving a `try` body is an
    /// abrupt exit from the region, not a failure.
    ///
    /// Two kinds of region are passed through. One is a `try` written inside the
    /// body being left, in the frame that owns the loop. The other is a `try` in a
    /// frame the exit crosses — inside the `catch`, `finally`, `test` or `object`
    /// body the instruction is written in — and the tree-walking VM runs those
    /// `finally` bodies too: the signal passes out through the `try` statement
    /// whose protected code it stopped, wherever that statement was written.
    ///
    /// A `try` the loop is written inside is not among them. It is still
    /// protecting the code the jump lands back in, so its handler stays installed
    /// and its `finally` is owed at the end of its own region rather than here —
    /// dropping it would take the `catch` with it, so a failure in code the `try`
    /// was written to handle would stop being handled, which is exactly what the
    /// tree-walking VM does not do.
    ///
    /// The frames the exit crosses are finished *between* the `finally` bodies,
    /// not after all of them, and that ordering is what the tree-walking VM's is:
    /// the signal passes out through one block at a time, so a `finally` written
    /// inside a block that is still on the stack runs while that block's scope is
    /// live, and a `finally` written outside every crossed block runs once they
    /// are all gone. The difference is observable — a module body crossed by the
    /// exit has given back its `module_depth` and its scope by the time the
    /// `finally` of a `try` written around the declaration runs, so a `set` in
    /// that `finally` is a name of the program rather than one of the module the
    /// exit just left.
    fn abandon_handlers(&mut self, owner: LoopOwner) -> Result<()> {
        // Handlers are pushed in the order the regions nest and popped in the
        // reverse, so the ones being passed through are a suffix of the stack and
        // the first of them is the base to pop down to. A body with no `try` in it
        // has none, and nothing is dropped.
        let base = self
            .handlers
            .iter()
            .position(|handler| self.passed_through_by(handler, owner))
            .unwrap_or(self.handlers.len());
        while self.handlers.len() > base {
            let Some(handler) = self.handlers.pop() else {
                break;
            };
            // The frames above the one this handler was written in, and only
            // those: a `finally` in a frame further down the stack is a `try`
            // that encloses the crossed blocks, so its own turn comes later.
            self.unwind_frames_above(handler.frame)?;
            // A pattern scope opened inside the region the exit leaves is closed
            // before the `finally` outside its arm runs.
            self.truncate_locals(handler.locals_base);
            self.run_finally(&handler)?;
        }
        Ok(())
    }

    /// Whether the region `handler` protects is one an exit out of the loop
    /// `owner` names passes through: either the handler is in a frame the exit
    /// crosses, or it is in the loop's own frame with its `TRY` inside the body
    /// being left.
    fn passed_through_by(&self, handler: &Handler, owner: LoopOwner) -> bool {
        handler.frame > owner.frame || self.protects_body_of(handler, owner)
    }

    /// Whether `handler` is a `try` written inside the body of the loop `owner`
    /// names, both in the frame that owns the loop.
    fn protects_body_of(&self, handler: &Handler, owner: LoopOwner) -> bool {
        let LoopOwner { frame, site } = owner;
        handler.frame == frame && site.top <= handler.start && handler.start <= site.back_edge
    }

    // -- properties ---------------------------------------------------------

    /// `LOAD_PROPERTY`: reads a field through the site's inline cache.
    ///
    /// The uncached path hashed the field name against the record's `IndexMap`
    /// on every execution. Here a record's storage identity and the field's
    /// offset are remembered per site, and a hit is one index lookup plus a key
    /// check. The check is what makes a stale offset harmless: if the field at
    /// the remembered index is no longer the one the site names, the read falls
    /// back to the dynamic lookup and re-learns the offset.
    fn load_property(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let object = self.pop()?;
        let field = self.constant_text(instruction.arg)?;
        if let Some(ValueKind::Builtin(name)) = object.kind_ref() {
            if let Some(receiver) = name.strip_prefix(MODULE_NAMESPACE_PREFIX) {
                let receiver = receiver.to_string();
                let module = self
                    .module_aliases
                    .get(&receiver)
                    .cloned()
                    .unwrap_or_else(|| receiver.clone());
                let value = self.module_member_property(&receiver, &module, &field)?;
                self.push(value);
                self.advance(frame);
                return Ok(());
            }
        }
        let chunk = Arc::as_ptr(&self.frames[frame].chunk) as usize;
        let value = self.cached_property((chunk, instruction.arg), object, &field)?;
        self.push(value);
        self.advance(frame);
        Ok(())
    }

    /// The field `field` of `object`, through the cache at `site`.
    ///
    /// Only records and the path-like objects [`runtime::property`] treats as
    /// records are cacheable. Every other receiver goes through the uncached
    /// function, which is what keeps its exact `Cannot access property on
    /// non-object` failure and the date/duration property set unchanged.
    fn cached_property(&mut self, site: (usize, u32), object: Value, field: &str) -> Result<Value> {
        let (fields, shape) = match object.kind_ref() {
            Some(ValueKind::Record(fields)) => {
                let fields = fields.clone();
                let shape = fields.shape_id().get() as usize;
                (fields, shape)
            }
            Some(ValueKind::Object(object_value)) => {
                if crate::path::object_text(&object_value.name, &object_value.fields).is_none() {
                    return runtime::property(self.span(), object, field);
                }
                let fields = object_value.fields.clone();
                let shape = fields.shape_id().get() as usize;
                (fields, shape)
            }
            _ => return runtime::property(self.span(), object, field),
        };

        let slot = property_cache_slot(site);
        let hit = match self.property_caches[slot].as_ref() {
            Some(cache) if cache.site == site => cache.position(shape).and_then(|position| {
                let entry = cache.entries[position];
                fields.get_index(entry.index).and_then(|(key, value)| {
                    if key == field {
                        Some(value.clone())
                    } else {
                        None
                    }
                })
            }),
            _ => None,
        };
        if let Some(value) = hit {
            self.inline_cache_hits += 1;
            return Ok(value);
        }

        self.inline_cache_misses += 1;
        let value = fields.get(field).cloned().unwrap_or(Value::Nothing());
        match fields.get_index_of(field) {
            Some(index) => {
                let cache =
                    self.property_caches[slot].get_or_insert_with(|| PropertyCache::new(site));
                if cache.site != site {
                    *cache = PropertyCache::new(site);
                }
                cache.insert(shape, index);
            }
            // A missing field has no offset to remember. Drop any entry for
            // this shape that was learnt before the field went away, so the
            // next read does not keep trying a stale index.
            None => {
                if let Some(cache) = self.property_caches[slot].as_mut() {
                    if cache.site == site {
                        cache.remove(shape);
                    }
                }
            }
        }
        Ok(value)
    }

    /// `SET_PROPERTY`: writes a field back to the binding its name denotes.
    fn set_property(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let value = self.pop()?;
        let target = self.constant_text(instruction.arg)?;
        let Some((object, field)) = split_dotted(&target) else {
            return Err(Error::Runtime(
                format!("bytecode names the field '{target}' without an object"),
                self.span(),
            ));
        };
        // Records and objects both carry writable fields, and both go through
        // `Value::set_field` so the two engines share the copy-on-write rule. A
        // kind without fields is left alone rather than reported.
        //
        // Mutate the binding's own handle when the store target already holds
        // the name. Taking a copy out first would raise the strong count, make
        // `set_field` copy and rebind, and detach a live weak reference from
        // the node it names. A target scope that does not hold the name yet
        // (import rollback, module/loop shadowing) keeps the copy-and-bind path
        // so its resolution and rollback rules stay unchanged.
        let store_target = self.store_target(frame, object);
        // The receiver the `LOAD` before it pushed is consumed too:
        // `docs/BYTECODE.md:182` specifies `SET_PROPERTY` as popping "a value and
        // an object". Pop it before mutating so the binding's own handle is the
        // only strong one while `set_field` runs, and the node a live weak
        // reference names stays in place.
        self.pop()?;
        // Refuse a write that would mutate a constant binding before either
        // mutation path runs, so the decision does not depend on which path the
        // target shape happens to take. A module body's plain `set` may shadow
        // a constant, but a field write is a mutation of the constant's value,
        // so it is refused unless a live local scope shadows the name.
        let target_is_local = self
            .locals
            .iter()
            .rev()
            .any(|scope| scope.contains_key(object));
        if !target_is_local && self.constants.contains(object) {
            self.refuse_constant_rebind(object)?;
        }
        let direct_target = match store_target {
            StoreTarget::Global => {
                self.import_marks.is_empty() && self.globals.contains_key(object)
            }
            StoreTarget::Local(index) => {
                self.import_marks.is_empty()
                    && self
                        .locals
                        .get(index)
                        .is_some_and(|scope| scope.contains_key(object))
            }
            StoreTarget::None => false,
        };
        if direct_target {
            match store_target {
                StoreTarget::Global => {
                    if let Some(target) = self.globals.get_mut(object) {
                        target.set_field(field, value);
                    }
                }
                StoreTarget::Local(index) => {
                    if let Some(target) = self
                        .locals
                        .get_mut(index)
                        .and_then(|scope| scope.get_mut(object))
                    {
                        target.set_field(field, value);
                    }
                }
                StoreTarget::None => {}
            }
        } else if let Some(mut target) = self.get_var(object) {
            if target.set_field(field, value) {
                self.bind(frame, object, target);
            }
        }
        self.advance(frame);
        Ok(())
    }

    // -- returns ------------------------------------------------------------

    /// `RETURN`.
    ///
    /// A `give back` or `return` leaves the function from any block it is
    /// written in, so the value is held in [`BytecodeVm::pending_return`] and
    /// the frame that executed it stops. The instruction loop finishes one frame
    /// at a time from there, running the `finally` bodies on the way, and the
    /// call frame named by [`BytecodeVm::return_target`] delivers the value.
    ///
    /// A return in the program's outermost block has no call to leave, so it
    /// keeps its original meaning: the value is the block's last statement's
    /// value, and a return in the middle is an ordinary statement.
    fn return_value(&mut self, frame: usize) -> Result<()> {
        let value = self.pop()?;
        let target = (0..=frame).rev().find(|index| self.frames[*index].is_call);
        let Some(target) = target else {
            let last = self.frames[frame].ip + 1 >= self.code_len(frame);
            self.stack.truncate(self.frames[frame].stack_base);
            if last {
                if let Some((function, args)) = self.frames[frame].cache.clone() {
                    function.remember(&args, value.clone());
                }
                self.stack.push(value);
                self.frames[frame].ip = usize::MAX;
            } else {
                self.advance(frame);
            }
            return Ok(());
        };
        // A return written in a `finally` replaces the one it was unwinding:
        // the nearest statement to it asked for that, exactly as the
        // tree-walking VM's held signal does.
        self.pending_return = Some(value);
        self.return_target = Some(target);
        self.frames[frame].ip = usize::MAX;
        Ok(())
    }

    /// Finishes the top frame while a `give back` or `return` is unwinding.
    ///
    /// Every `finally` installed in the frame runs first, innermost first,
    /// because the return is leaving the regions they protect. A frame above the
    /// target is then finished without a value; the target call frame is given
    /// the pending value and finished normally, which hands it to the caller.
    fn finish_top_for_return(&mut self) -> Result<()> {
        let Some(target) = self.return_target else {
            // A pending value with no target is a state the VM cannot reach,
            // but leaving it set would spin this loop forever.
            self.pending_return = None;
            return Ok(());
        };
        if target >= self.frames.len() {
            self.pending_return = None;
            self.return_target = None;
            return Ok(());
        }
        let top = self.frames.len() - 1;
        while self
            .handlers
            .last()
            .is_some_and(|handler| handler.frame == top)
        {
            let Some(handler) = self.handlers.pop() else {
                break;
            };
            self.unwind_loops(handler.loop_base);
            // A `when` arm scope opened inside the protected region ends before
            // the `finally` written outside that arm runs, matching the
            // tree-walking VM, where the arm's body has returned before the
            // enclosing `try` cleans up.
            self.truncate_locals(handler.locals_base);
            self.stack.truncate(handler.stack_base);
            let outcome = self.run_finally(&handler)?;
            if outcome.is_left() {
                // A `break` or `skip` in the finally has already moved the
                // program, and its driver knows where it goes next.
                return Ok(());
            }
            // A return in the finally has replaced the pending value, and the
            // outer regions are still owed their cleanup.
        }
        if self.pending_return.is_none() {
            // A cleanup that failed and was handled below this frame abandoned
            // the return it was holding, and the handler has already put the
            // frame where execution carries on. Forcing the target to finish
            // here would discard that position and answer `nothing` instead.
            return Ok(());
        }
        if top == target {
            let value = self.pending_return.take().unwrap_or(Value::Nothing());
            self.return_target = None;
            self.stack.truncate(self.frames[top].stack_base);
            self.stack.push(value);
            self.frames[top].ip = usize::MAX;
            self.unwind_frame()?;
        } else {
            self.finish_top_frame()?;
        }
        Ok(())
    }

    // -- calls --------------------------------------------------------------

    /// `CALL`: a builtin, or a function the program declared.
    fn call(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let name = prof!("call.constant_text", self.constant_text(instruction.arg))?;
        let args = prof!("call.pop_n", self.pop_n(instruction.aux))?;
        prof!("call.owned", self.call_owned(&name, args, frame, false))
    }

    /// Dispatches the three `fiber.*` primitives on the bytecode side.
    fn call_fiber_module(&mut self, method: &str, args: Vec<Value>, frame: usize) -> Result<()> {
        match method {
            "spawn" => {
                let value = self.spawn_fiber(args)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            "yield" => {
                let value = match args.len() {
                    0 => Value::Nothing(),
                    1 => args[0].clone(),
                    count => {
                        return Err(Error::Runtime(
                            crate::fiber::wrong_arity("yield", "at most one value", count),
                            self.span(),
                        ))
                    }
                };
                if !self.in_fiber {
                    return Err(Error::Runtime(
                        crate::fiber::yield_outside_fiber(),
                        self.span(),
                    ));
                }
                if self.drive_depth > 1 {
                    return Err(Error::Runtime(
                        crate::fiber::yield_inside_driver(),
                        self.span(),
                    ));
                }
                self.fiber_yielded = Some(value);
                self.fiber_yield_frame = Some(frame);
                Ok(())
            }
            "resume" => {
                let value = self.resume_fiber(args)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            _ => Err(Error::Runtime(
                format!("Module 'fiber' has no function '{method}'"),
                self.span(),
            )),
        }
    }

    /// Dispatches `channel.*` on the bytecode side.
    fn call_channel_module(&mut self, method: &str, args: Vec<Value>, frame: usize) -> Result<()> {
        self.check_collection_channel_barrier()?;
        let holds_slot = self.holds_runnable_slot;
        let outcome = match method {
            "create" => crate::channel::create(&self.channel_program, &args),
            "send" => crate::channel::send(
                &self.channel_program,
                &args,
                holds_slot,
                self.cancel_token.as_ref(),
            ),
            "receive" => crate::channel::receive(
                &self.channel_program,
                &args,
                holds_slot,
                self.cancel_token.as_ref(),
            ),
            "close" => crate::channel::close(&self.channel_program, &args),
            _ => {
                return Err(Error::Runtime(
                    format!("Module 'channel' has no function '{method}'"),
                    self.span(),
                ))
            }
        };
        let value = outcome.map_err(|failure| failure.into_error(self.span()))?;
        self.push(value);
        self.advance(frame);
        Ok(())
    }

    /// Dispatches `parallel.run` on the bytecode side.
    fn call_parallel_module(&mut self, method: &str, args: Vec<Value>, frame: usize) -> Result<()> {
        match method {
            "run" => {
                let value = self.run_parallel(args)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            "for_each" | "map" | "reduce" => {
                let value = self.run_parallel_collection(method, args)?;
                self.push(value);
                self.advance(frame);
                Ok(())
            }
            _ => Err(Error::Runtime(
                format!("Module 'parallel' has no function '{method}'"),
                self.span(),
            )),
        }
    }

    /// Calls one function on a forked bytecode worker VM and returns its answer
    /// plus the lines it printed.
    fn call_bytecode_worker(
        worker: &mut BytecodeVm,
        function: &FunctionValue,
        args: &[Value],
    ) -> (Result<Value>, Vec<String>) {
        let outcome = (|| -> Result<Value> {
            worker.call_or_spawn_function(&function.name, function, args, None)?;
            if worker.frames.is_empty() {
                return Ok(worker.stack.pop().unwrap_or(Value::Nothing()));
            }
            worker.drive(0)?;
            Ok(std::mem::replace(&mut worker.outcome, Value::Nothing()))
        })();
        let output = worker.take_output();
        (outcome, output)
    }

    /// Charges one ordered bytecode item outcome's steps and output in
    /// deterministic item order, returning a step-budget or output-limit
    /// refusal when that outcome cannot be admitted.
    fn admit_collection_result_bytecode(
        &mut self,
        state: &mut BytecodeCollectionMergeState,
        output: Vec<String>,
        result: &std::result::Result<Value, Error>,
        used_steps: usize,
    ) -> Result<()> {
        let step_failed = used_steps > state.remaining_steps
            || result
                .as_ref()
                .err()
                .is_some_and(crate::parallel::is_step_budget_error);
        if step_failed {
            let unused = state.remaining_steps;
            state.remaining_steps = 0;
            self.steps = self.steps.max(state.max_steps);
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, unused, state.max_steps);
            }
        } else {
            state.remaining_steps -= used_steps;
            state.accepted_steps = state.accepted_steps.saturating_add(used_steps);
            self.steps = self.steps.max(
                state
                    .start_steps
                    .saturating_add(state.accepted_steps)
                    .min(state.max_steps),
            );
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, used_steps, state.max_steps);
            }
        }
        for line in output {
            let needed = line.len().saturating_add(1);
            if self.output_full || self.output_bytes.saturating_add(needed) > state.limit {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(state.limit),
                    state.span,
                ));
            }
            self.output_bytes += needed;
            self.output.push(line);
        }
        if step_failed {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(state.max_steps),
                state.span,
            ));
        }
        if let Err(error) = result {
            if crate::parallel::is_output_limit_error(error) {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(state.limit),
                    state.span,
                ));
            }
        }
        Ok(())
    }

    /// Replays one bytecode item deterministically at the ordered merge,
    /// charging its output through the chunk's ordered gate slot.
    ///
    /// The replay runs in its own fiber spawn journal so fibers spawned by a
    /// failed or cancelled item are rolled back instead of leaking into the
    /// shared task table and live-fiber cap. A successful item's journal is
    /// retained until the collection commits or rolls back as a whole.
    fn replay_collection_item_bytecode(
        &self,
        ctx: &BytecodeCollectionReplayContext,
        state: &BytecodeCollectionMergeState,
        slot: usize,
        function: &FunctionValue,
        args: &[Value],
        journals: &mut crate::fiber::FiberSpawnTracker<FiberTask>,
    ) -> (std::result::Result<Value, Error>, bool, usize, Vec<String>) {
        let deterministic_steps = state
            .start_steps
            .saturating_add(state.accepted_steps)
            .min(state.max_steps);
        let mut worker = self.fork_for_parallel_worker();
        worker.max_call_depth = ctx.child_depth;
        worker.max_steps = ctx.max_steps;
        worker.steps = deterministic_steps;
        worker.shared_steps = None;
        worker.cancel_token = Some(Arc::clone(&ctx.scope_cancel));
        worker.output_gate = Some(crate::parallel::OutputGateHandle {
            gate: Arc::clone(&ctx.gate),
            slot,
        });
        // A replay at the top level is deterministic work charged to the
        // program's accepted step budget. A nested collection's replay runs
        // inside an enclosing speculative chunk, so it still charges that
        // chunk's private allowance rather than bypassing the cap.
        worker.speculative_work = self.speculative_work.clone();
        worker.collection_work = Some(Arc::clone(&ctx.work_budget));
        worker.parallel_collection_worker = true;
        let spawn_log = journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
        worker.fiber_spawn_log = spawn_log.clone();
        let spawn_guard = spawn_log.map(crate::fiber::FiberSpawnGuard::new);
        let (outcome, output) = BytecodeVm::call_bytecode_worker(&mut worker, function, args);
        let used_steps = worker.steps.saturating_sub(deterministic_steps);
        let cancelled = crate::channel::take_cancellation(&outcome);
        if outcome.is_ok() {
            if let Some(guard) = spawn_guard {
                journals.retain(guard);
            }
        } else if let Some(guard) = spawn_guard {
            guard.rollback();
        }
        (outcome, cancelled, used_steps, output)
    }

    fn run_parallel_collection(&mut self, method: &str, args: Vec<Value>) -> Result<Value> {
        let span = self.span();
        let call = crate::parallel::parse_collection_call(method, &args)
            .map_err(|failure| failure.into_error(span))?;
        if call.items.len() > self.max_iterations {
            return Err(Error::Limit(
                LimitKind::IterationLimit,
                format!(
                    "Maximum of {} iterations reached in parallel.{method}",
                    self.max_iterations
                ),
                span,
            ));
        }
        if method == "reduce" {
            return self.run_parallel_reduce_bytecode(call, span);
        }
        let len = call.items.len();
        if len == 0 {
            return Ok(if method == "map" {
                Value::list(Vec::new())
            } else {
                Value::Nothing()
            });
        }
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let max_steps = self.max_steps;
        let (_, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let remaining_step_budget = max_steps.saturating_sub(start_steps);
        let work_budget = self.ensure_collection_work(remaining_step_budget);
        let chunk_partition_budget = self.collection_partition_budget(remaining_step_budget);
        // A live fiber is shared mutable state across the whole program. Two
        // speculative chunks resuming the same fiber would race on the task
        // table and advance it outside item order, so run the collection
        // deterministically in item order instead of speculating against it.
        // Decide this before planning workers so a sequential run reserves
        // zero worker slots.
        let fiber_active = self
            .fiber_program
            .upgrade()
            .is_some_and(|program| program.has_live_fibers());
        let sequential = work_budget.is_exhausted() || fiber_active;
        let (chunks, workers, reservation) = if sequential {
            crate::parallel::plan_collection_sequential(len, &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        } else {
            crate::parallel::plan_collection(len, &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        };
        let chunk_ranges = chunks.clone();
        let chunk_count = chunk_ranges.len();
        let gate = match &self.output_gate {
            Some(parent) => crate::parallel::ChunkOutputGate::child(
                Arc::clone(&parent.gate),
                parent.slot,
                chunk_count,
            ),
            None => crate::parallel::ChunkOutputGate::root(
                self.output_bytes,
                self.output_full,
                chunk_count,
                limit,
            ),
        };
        let function = call.function;
        let items = call.items;
        let mut state = BytecodeCollectionMergeState {
            span,
            max_steps,
            limit,
            start_steps,
            accepted_steps: 0,
            remaining_steps: remaining_step_budget,
            first_cancelled_error: None,
            stop_merge: false,
        };
        let replay = BytecodeCollectionReplayContext {
            max_steps,
            child_depth,
            gate: Arc::clone(&gate),
            work_budget: Arc::clone(&work_budget),
            scope_cancel: Arc::clone(&scope_cancel),
        };
        let mut fiber_journals = crate::fiber::FiberSpawnTracker::new();
        if sequential {
            let mut values = Vec::with_capacity(len);
            'sequential: for (chunk_index, range) in chunk_ranges.iter().enumerate() {
                for item_index in range.clone() {
                    let item = items[item_index].clone();
                    let (outcome, cancelled, used_steps, output) = self
                        .replay_collection_item_bytecode(
                            &replay,
                            &state,
                            chunk_index,
                            &function,
                            &[item],
                            &mut fiber_journals,
                        );
                    self.admit_collection_result_bytecode(
                        &mut state, output, &outcome, used_steps,
                    )?;
                    match outcome {
                        Ok(value) => values.push(value),
                        Err(error) if cancelled => {
                            state.record_cancellation(error);
                            break 'sequential;
                        }
                        Err(error) => return Err(error),
                    }
                }
                gate.finish(chunk_index);
            }
            drop(reservation);
            if let Some(error) = state.first_cancelled_error {
                crate::channel::record_cancellation(&error);
                return Err(error);
            }
            fiber_journals.commit_all();
            return Ok(if method == "map" {
                Value::list(values)
            } else {
                Value::Nothing()
            });
        }
        let mut tasks: Vec<Box<dyn FnOnce() -> BytecodeCollectionChunkOutcome + Send>> =
            Vec::with_capacity(chunk_count);
        let mut chunk_work_budgets = Vec::with_capacity(chunk_count);
        for (chunk_index, range) in chunk_ranges.iter().enumerate() {
            let chunk_allowance = crate::parallel::planned_chunk_step_allowance(
                chunk_partition_budget,
                chunk_index,
                chunk_count,
            );
            let chunk_step_start = max_steps.saturating_sub(chunk_allowance);
            let chunk_budget = crate::parallel::CollectionWorkBudget::new(chunk_allowance);
            chunk_work_budgets.push(Arc::clone(&chunk_budget));
            let mut base = self.fork_for_parallel_worker();
            base.max_call_depth = child_depth;
            base.max_steps = max_steps;
            base.shared_steps = None;
            base.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&gate),
                slot: chunk_index,
            });
            base.collection_work = Some(Arc::clone(&chunk_budget));
            base.speculative_work = None;
            base.parallel_collection_worker = true;
            let spawn_log =
                fiber_journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            base.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.clone().map(crate::fiber::FiberSpawnGuard::new);
            let function = function.clone();
            let chunk_items: Vec<Value> = items[range.clone()].to_vec();
            let scope_cancel = Arc::clone(&scope_cancel);
            let chunk_budget = Arc::clone(&chunk_budget);
            let gate = Arc::clone(&gate);
            tasks.push(Box::new(move || {
                let mut outcomes = Vec::with_capacity(chunk_items.len());
                let mut chunk_output_bytes = 0usize;
                let mut chunk_consumed = 0usize;
                for item in chunk_items {
                    let item_start = crate::parallel::next_chunk_step_start(
                        chunk_step_start,
                        chunk_consumed,
                        max_steps,
                    );
                    if item_start >= max_steps {
                        return BytecodeCollectionChunkOutcome {
                            chunk: crate::parallel::ChunkOutcome {
                                outcomes: Vec::new(),
                                incomplete: true,
                                output_bytes: chunk_output_bytes,
                            },
                            journal: None,
                        };
                    }
                    let mut worker = base.fork_for_parallel_worker();
                    worker.max_call_depth = child_depth;
                    worker.steps = item_start;
                    worker.max_steps = max_steps;
                    worker.shared_steps = None;
                    worker.cancel_token = Some(Arc::clone(&scope_cancel));
                    worker.output_gate = Some(crate::parallel::OutputGateHandle {
                        gate: Arc::clone(&gate),
                        slot: chunk_index,
                    });
                    worker.speculative_work = Some(Arc::clone(&chunk_budget));
                    worker.collection_work = Some(Arc::clone(&chunk_budget));
                    worker.parallel_collection_worker = true;
                    let (outcome, output) =
                        BytecodeVm::call_bytecode_worker(&mut worker, &function, &[item]);
                    let used_steps = worker.steps.saturating_sub(item_start);
                    chunk_consumed = chunk_consumed.saturating_add(used_steps);
                    let cancelled = crate::channel::take_cancellation(&outcome);
                    chunk_output_bytes = crate::parallel::accumulate_output_bytes(
                        chunk_output_bytes,
                        &output,
                        limit,
                    );
                    if outcome
                        .as_ref()
                        .err()
                        .is_some_and(crate::parallel::is_step_budget_error)
                    {
                        return BytecodeCollectionChunkOutcome {
                            chunk: crate::parallel::ChunkOutcome {
                                outcomes: Vec::new(),
                                incomplete: true,
                                output_bytes: chunk_output_bytes,
                            },
                            journal: None,
                        };
                    }
                    let failed = outcome.is_err();
                    outcomes.push(crate::parallel::ItemOutcome {
                        output,
                        result: outcome,
                        cancelled,
                        steps: used_steps,
                    });
                    if failed {
                        break;
                    }
                }
                BytecodeCollectionChunkOutcome {
                    chunk: crate::parallel::ChunkOutcome {
                        outcomes,
                        incomplete: false,
                        output_bytes: chunk_output_bytes,
                    },
                    journal: spawn_guard.map(crate::fiber::FiberSpawnGuard::disarm),
                }
            }));
        }
        let mut values = Vec::with_capacity(len);
        let run_result = crate::parallel::run_work_stealing_ordered(
            tasks,
            workers,
            &gate,
            |chunk_index, chunk| {
                let BytecodeCollectionChunkOutcome { chunk, journal } = chunk;
                let mut journal_guard = journal.map(crate::fiber::FiberSpawnGuard::new);
                let crate::parallel::ChunkOutcome {
                    outcomes,
                    incomplete,
                    output_bytes,
                } = chunk;
                if state.stop_merge {
                    return Ok(crate::parallel::OrderedMergeControl::Stop);
                }
                if incomplete {
                    if let Some(guard) = journal_guard.take() {
                        guard.rollback();
                    }
                    gate.release(chunk_index, output_bytes);
                    for item_index in chunk_ranges[chunk_index].clone() {
                        let item = items[item_index].clone();
                        let (outcome, cancelled, used_steps, output) = self
                            .replay_collection_item_bytecode(
                                &replay,
                                &state,
                                chunk_index,
                                &function,
                                &[item],
                                &mut fiber_journals,
                            );
                        self.admit_collection_result_bytecode(
                            &mut state, output, &outcome, used_steps,
                        )?;
                        match outcome {
                            Ok(value) => values.push(value),
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                } else {
                    for outcome in outcomes {
                        let crate::parallel::ItemOutcome {
                            output,
                            result,
                            cancelled,
                            steps,
                        } = outcome;
                        self.admit_collection_result_bytecode(&mut state, output, &result, steps)?;
                        match result {
                            Ok(value) => values.push(value),
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if let Some(guard) = journal_guard.take() {
                        fiber_journals.retain(guard);
                    }
                }
                Ok(crate::parallel::OrderedMergeControl::Continue)
            },
        );
        drop(reservation);
        let nested_used: usize = chunk_work_budgets.iter().map(|budget| budget.used()).sum();
        self.consume_speculative_work(nested_used);
        match run_result {
            Ok(()) => {}
            Err(crate::parallel::OrderedRunError::Callback(error)) => {
                fiber_journals.rollback_retained();
                return Err(error);
            }
            Err(crate::parallel::OrderedRunError::Worker(message)) => {
                fiber_journals.rollback_retained();
                return Err(Error::Runtime(message, span));
            }
        }
        if let Some(error) = state.first_cancelled_error {
            fiber_journals.rollback_retained();
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        fiber_journals.commit_all();
        Ok(if method == "map" {
            Value::list(values)
        } else {
            Value::Nothing()
        })
    }

    fn run_parallel_reduce_bytecode(
        &mut self,
        call: crate::parallel::CollectionCall,
        span: Span,
    ) -> Result<Value> {
        let crate::parallel::CollectionCall {
            items,
            function,
            start,
        } = call;
        if items.is_empty() {
            return match start {
                Some(start) => Ok(start),
                None => Err(Error::Runtime(
                    "parallel.reduce requires a non-empty list when no start value is given"
                        .to_string(),
                    span,
                )),
            };
        }
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let max_steps = self.max_steps;
        let (_, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let remaining_step_budget = max_steps.saturating_sub(start_steps);
        let work_budget = self.ensure_collection_work(remaining_step_budget);
        let chunk_partition_budget = self.collection_partition_budget(remaining_step_budget);
        let fiber_active = self
            .fiber_program
            .upgrade()
            .is_some_and(|program| program.has_live_fibers());
        let sequential = work_budget.is_exhausted() || fiber_active;
        let (chunks, workers, reservation) = if sequential {
            crate::parallel::plan_collection_sequential(items.len(), &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        } else {
            crate::parallel::plan_collection(items.len(), &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        };
        let chunk_ranges = chunks.clone();
        let chunk_count = chunk_ranges.len();
        let gate = match &self.output_gate {
            Some(parent) => crate::parallel::ChunkOutputGate::child(
                Arc::clone(&parent.gate),
                parent.slot,
                chunk_count,
            ),
            None => crate::parallel::ChunkOutputGate::root(
                self.output_bytes,
                self.output_full,
                chunk_count,
                limit,
            ),
        };
        let overall_start = start.clone();
        let mut state = BytecodeCollectionMergeState {
            span,
            max_steps,
            limit,
            start_steps,
            accepted_steps: 0,
            remaining_steps: remaining_step_budget,
            first_cancelled_error: None,
            stop_merge: false,
        };
        let replay = BytecodeCollectionReplayContext {
            max_steps,
            child_depth,
            gate: Arc::clone(&gate),
            work_budget: Arc::clone(&work_budget),
            scope_cancel: Arc::clone(&scope_cancel),
        };
        let mut partials = Vec::with_capacity(chunk_count);
        let mut fiber_journals = crate::fiber::FiberSpawnTracker::new();
        if sequential {
            'sequential: for (chunk_index, range) in chunk_ranges.iter().enumerate() {
                let mut current = if range.start == 0 {
                    overall_start.clone()
                } else {
                    None
                };
                for item_index in range.clone() {
                    let item = items[item_index].clone();
                    if let Some(acc) = current.take() {
                        let (outcome, cancelled, used_steps, output) = self
                            .replay_collection_item_bytecode(
                                &replay,
                                &state,
                                chunk_index,
                                &function,
                                &[acc, item],
                                &mut fiber_journals,
                            );
                        self.admit_collection_result_bytecode(
                            &mut state, output, &outcome, used_steps,
                        )?;
                        match outcome {
                            Ok(next) => current = Some(next),
                            Err(error) if cancelled => {
                                state.record_cancellation(error);
                                break 'sequential;
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        current = Some(item);
                    }
                }
                if let Some(partial) = current {
                    partials.push(partial);
                }
                gate.finish(chunk_index);
            }
            drop(reservation);
            if let Some(error) = state.first_cancelled_error {
                crate::channel::record_cancellation(&error);
                return Err(error);
            }
            let folded = self.fold_reduce_partials_bytecode(
                partials,
                &function,
                &replay,
                span,
                limit,
                &mut fiber_journals,
            );
            return match folded {
                Ok(value) => {
                    fiber_journals.commit_all();
                    Ok(value)
                }
                Err(error) => {
                    fiber_journals.rollback_retained();
                    Err(error)
                }
            };
        }
        let mut tasks: Vec<Box<dyn FnOnce() -> BytecodeReduceChunkOutcome + Send>> =
            Vec::with_capacity(chunk_count);
        let mut chunk_work_budgets = Vec::with_capacity(chunk_count);
        for (chunk_index, range) in chunk_ranges.iter().enumerate() {
            let chunk_allowance = crate::parallel::planned_chunk_step_allowance(
                chunk_partition_budget,
                chunk_index,
                chunk_count,
            );
            let chunk_step_start = max_steps.saturating_sub(chunk_allowance);
            let chunk_budget = crate::parallel::CollectionWorkBudget::new(chunk_allowance);
            chunk_work_budgets.push(Arc::clone(&chunk_budget));
            let mut base = self.fork_for_parallel_worker();
            base.max_call_depth = child_depth;
            base.max_steps = max_steps;
            base.shared_steps = None;
            base.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&gate),
                slot: chunk_index,
            });
            base.collection_work = Some(Arc::clone(&chunk_budget));
            base.speculative_work = None;
            base.parallel_collection_worker = true;
            let spawn_log =
                fiber_journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            base.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.clone().map(crate::fiber::FiberSpawnGuard::new);
            let function = function.clone();
            let chunk_items: Vec<Value> = items[range.clone()].to_vec();
            let chunk_start = if range.start == 0 {
                overall_start.clone()
            } else {
                None
            };
            let scope_cancel = Arc::clone(&scope_cancel);
            let chunk_budget = Arc::clone(&chunk_budget);
            let gate = Arc::clone(&gate);
            tasks.push(Box::new(move || {
                let mut outcomes = Vec::with_capacity(chunk_items.len());
                let mut acc = chunk_start;
                let mut failed = false;
                let mut chunk_output_bytes = 0usize;
                let mut chunk_consumed = 0usize;
                for item in chunk_items {
                    if let Some(current) = acc.take() {
                        let item_start = crate::parallel::next_chunk_step_start(
                            chunk_step_start,
                            chunk_consumed,
                            max_steps,
                        );
                        if item_start >= max_steps {
                            return BytecodeReduceChunkOutcome {
                                chunk: crate::parallel::ChunkOutcome {
                                    outcomes: Vec::new(),
                                    incomplete: true,
                                    output_bytes: chunk_output_bytes,
                                },
                                partial: None,
                                journal: None,
                            };
                        }
                        let mut worker = base.fork_for_parallel_worker();
                        worker.max_call_depth = child_depth;
                        worker.steps = item_start;
                        worker.max_steps = max_steps;
                        worker.shared_steps = None;
                        worker.cancel_token = Some(Arc::clone(&scope_cancel));
                        worker.output_gate = Some(crate::parallel::OutputGateHandle {
                            gate: Arc::clone(&gate),
                            slot: chunk_index,
                        });
                        worker.speculative_work = Some(Arc::clone(&chunk_budget));
                        worker.collection_work = Some(Arc::clone(&chunk_budget));
                        worker.parallel_collection_worker = true;
                        let (outcome, output) = BytecodeVm::call_bytecode_worker(
                            &mut worker,
                            &function,
                            &[current, item],
                        );
                        let used_steps = worker.steps.saturating_sub(item_start);
                        chunk_consumed = chunk_consumed.saturating_add(used_steps);
                        let cancelled = crate::channel::take_cancellation(&outcome);
                        chunk_output_bytes = crate::parallel::accumulate_output_bytes(
                            chunk_output_bytes,
                            &output,
                            limit,
                        );
                        if outcome
                            .as_ref()
                            .err()
                            .is_some_and(crate::parallel::is_step_budget_error)
                        {
                            return BytecodeReduceChunkOutcome {
                                chunk: crate::parallel::ChunkOutcome {
                                    outcomes: Vec::new(),
                                    incomplete: true,
                                    output_bytes: chunk_output_bytes,
                                },
                                partial: None,
                                journal: None,
                            };
                        }
                        match outcome {
                            Ok(next) => {
                                outcomes.push(crate::parallel::ItemOutcome {
                                    output,
                                    result: Ok(Value::Nothing()),
                                    cancelled: false,
                                    steps: used_steps,
                                });
                                acc = Some(next);
                            }
                            Err(error) => {
                                outcomes.push(crate::parallel::ItemOutcome {
                                    output,
                                    result: Err(error),
                                    cancelled,
                                    steps: used_steps,
                                });
                                failed = true;
                                break;
                            }
                        }
                    } else {
                        acc = Some(item);
                        outcomes.push(crate::parallel::ItemOutcome {
                            output: Vec::new(),
                            result: Ok(Value::Nothing()),
                            cancelled: false,
                            steps: 0,
                        });
                    }
                }
                BytecodeReduceChunkOutcome {
                    chunk: crate::parallel::ChunkOutcome {
                        outcomes,
                        incomplete: false,
                        output_bytes: chunk_output_bytes,
                    },
                    partial: if failed { None } else { acc },
                    journal: spawn_guard.map(crate::fiber::FiberSpawnGuard::disarm),
                }
            }));
        }
        let run_result = crate::parallel::run_work_stealing_ordered(
            tasks,
            workers,
            &gate,
            |chunk_index, chunk_result| {
                let BytecodeReduceChunkOutcome {
                    chunk,
                    partial,
                    journal,
                } = chunk_result;
                let mut journal_guard = journal.map(crate::fiber::FiberSpawnGuard::new);
                let crate::parallel::ChunkOutcome {
                    outcomes,
                    incomplete,
                    output_bytes,
                } = chunk;
                if state.stop_merge {
                    return Ok(crate::parallel::OrderedMergeControl::Stop);
                }
                if incomplete {
                    if let Some(guard) = journal_guard.take() {
                        guard.rollback();
                    }
                    gate.release(chunk_index, output_bytes);
                    let mut current = if chunk_ranges[chunk_index].start == 0 {
                        overall_start.clone()
                    } else {
                        None
                    };
                    for item_index in chunk_ranges[chunk_index].clone() {
                        let item = items[item_index].clone();
                        if let Some(acc) = current.take() {
                            let (outcome, cancelled, used_steps, output) = self
                                .replay_collection_item_bytecode(
                                    &replay,
                                    &state,
                                    chunk_index,
                                    &function,
                                    &[acc, item],
                                    &mut fiber_journals,
                                );
                            self.admit_collection_result_bytecode(
                                &mut state, output, &outcome, used_steps,
                            )?;
                            match outcome {
                                Ok(next) => current = Some(next),
                                Err(error) if cancelled => {
                                    return Ok(state.record_cancellation(error));
                                }
                                Err(error) => return Err(error),
                            }
                        } else {
                            current = Some(item);
                        }
                    }
                    if let Some(partial) = current {
                        partials.push(partial);
                    }
                } else {
                    for outcome in outcomes {
                        let crate::parallel::ItemOutcome {
                            output,
                            result,
                            cancelled,
                            steps,
                        } = outcome;
                        self.admit_collection_result_bytecode(&mut state, output, &result, steps)?;
                        match result {
                            Ok(_) => {}
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if let Some(partial) = partial {
                        partials.push(partial);
                    }
                    if let Some(guard) = journal_guard.take() {
                        fiber_journals.retain(guard);
                    }
                }
                Ok(crate::parallel::OrderedMergeControl::Continue)
            },
        );
        drop(reservation);
        let nested_used: usize = chunk_work_budgets.iter().map(|budget| budget.used()).sum();
        self.consume_speculative_work(nested_used);
        match run_result {
            Ok(()) => {}
            Err(crate::parallel::OrderedRunError::Callback(error)) => {
                fiber_journals.rollback_retained();
                return Err(error);
            }
            Err(crate::parallel::OrderedRunError::Worker(message)) => {
                fiber_journals.rollback_retained();
                return Err(Error::Runtime(message, span));
            }
        }
        if let Some(error) = state.first_cancelled_error {
            fiber_journals.rollback_retained();
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        let folded = self.fold_reduce_partials_bytecode(
            partials,
            &function,
            &replay,
            span,
            limit,
            &mut fiber_journals,
        );
        match folded {
            Ok(value) => {
                fiber_journals.commit_all();
                Ok(value)
            }
            Err(error) => {
                fiber_journals.rollback_retained();
                Err(error)
            }
        }
    }

    /// Folds the deterministic left-to-right chunk partials of a bytecode
    /// reduce call in the parent VM, charging the ordered output and step
    /// budgets through the collection's merge gate slot.
    fn fold_reduce_partials_bytecode(
        &mut self,
        partials: Vec<Value>,
        function: &FunctionValue,
        replay: &BytecodeCollectionReplayContext,
        span: Span,
        limit: usize,
        journals: &mut crate::fiber::FiberSpawnTracker<FiberTask>,
    ) -> Result<Value> {
        let mut partials = partials.into_iter();
        let mut acc = partials.next().unwrap_or(Value::Nothing());
        for partial in partials {
            let mut worker = self.fork_for_parallel_worker();
            worker.max_call_depth = replay.child_depth;
            worker.steps = self.steps;
            worker.max_steps = replay.max_steps;
            worker.shared_steps = None;
            worker.cancel_token = Some(Arc::clone(&replay.scope_cancel));
            worker.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&replay.gate),
                slot: crate::parallel::MERGE_SLOT,
            });
            worker.speculative_work = self.speculative_work.clone();
            worker.collection_work = Some(Arc::clone(&replay.work_budget));
            worker.parallel_collection_worker = true;
            let spawn_log =
                journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            worker.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.map(crate::fiber::FiberSpawnGuard::new);
            let before_steps = worker.steps;
            let (outcome, output) =
                BytecodeVm::call_bytecode_worker(&mut worker, function, &[acc, partial]);
            let used_steps = worker.steps.saturating_sub(before_steps);
            self.steps = self.steps.max(worker.steps.min(replay.max_steps));
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, used_steps, replay.max_steps);
            }
            let cancelled = crate::channel::take_cancellation(&outcome);
            for line in output {
                let needed = line.len().saturating_add(1);
                if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                    self.output_full = true;
                    return Err(Error::Limit(
                        LimitKind::OutputLimit,
                        crate::fiber::output_limit_message(limit),
                        span,
                    ));
                }
                self.output_bytes += needed;
                self.output.push(line);
            }
            acc = match outcome {
                Ok(value) => {
                    if let Some(guard) = spawn_guard {
                        journals.retain(guard);
                    }
                    value
                }
                Err(error) if crate::parallel::is_output_limit_error(&error) => {
                    self.output_full = true;
                    return Err(Error::Limit(
                        LimitKind::OutputLimit,
                        crate::fiber::output_limit_message(limit),
                        span,
                    ));
                }
                Err(error) if cancelled => {
                    crate::channel::record_cancellation(&error);
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
        }
        Ok(acc)
    }

    /// Runs each zero-argument child on its own bytecode VM clone, joins all
    /// of them, and merges their output in argument order. The first failing
    /// child's error is returned only after every child has completed.
    fn run_parallel(&mut self, args: Vec<Value>) -> Result<Value> {
        let functions = crate::parallel::parse_tasks(&args)
            .map_err(|failure| failure.into_error(self.span()))?;
        if functions.is_empty() {
            return Ok(Value::list(Vec::new()));
        }
        let span = self.span();
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let _collection_work =
            self.ensure_collection_work(self.max_steps.saturating_sub(start_steps));
        let program = Arc::clone(&self.channel_program);
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let shared_steps = match &self.shared_steps {
            Some(shared) => Arc::clone(shared),
            None => Arc::new(std::sync::atomic::AtomicUsize::new(self.steps)),
        };
        let (stack_size, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let child_count = functions.len();
        let parent_held_slot = self.holds_runnable_slot;
        let scope = program
            .begin_parallel_scope(child_count, parent_held_slot, Arc::clone(&scope_cancel))
            .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?;
        if parent_held_slot {
            self.holds_runnable_slot = false;
        }
        let mut handles = Vec::with_capacity(child_count);
        for (index, function) in functions.into_iter().enumerate() {
            let name = function.name.clone();
            let mut worker = self.fork_for_parallel_worker();
            worker.steps = shared_steps.load(Ordering::Acquire);
            worker.max_steps = self.max_steps;
            worker.max_call_depth = child_depth;
            worker.shared_steps = Some(Arc::clone(&shared_steps));
            worker.cancel_token = Some(Arc::clone(&scope_cancel));
            worker.holds_runnable_slot = true;
            let child_scope = Arc::clone(&scope);
            #[cfg(test)]
            let child_fault = crate::parallel::take_child_fault();
            #[cfg(test)]
            let inject_spawn_failure =
                matches!(child_fault, crate::parallel::ChildFault::FailSpawn);
            #[cfg(not(test))]
            let inject_spawn_failure = false;
            let spawned = if inject_spawn_failure {
                Err(std::io::Error::other(
                    "injected parallel child spawn failure",
                ))
            } else {
                crate::parallel::spawn_worker(
                    format!("redblue-parallel-{index}"),
                    stack_size,
                    move || {
                        let mut guard = crate::channel::ParallelChildGuard::new(child_scope);
                        #[cfg(test)]
                        crate::parallel::panic_after_guard_if_injected(child_fault);
                        let outcome = (|| -> Result<Value> {
                            worker.call_or_spawn_function(&function.name, &function, &[], None)?;
                            if worker.frames.is_empty() {
                                return Ok(worker.stack.pop().unwrap_or(Value::Nothing()));
                            }
                            worker.drive(0)?;
                            Ok(std::mem::replace(&mut worker.outcome, Value::Nothing()))
                        })();
                        if outcome.is_ok() {
                            guard.mark_succeeded();
                        }
                        let cancelled = crate::channel::take_cancellation(&outcome);
                        let output = worker.take_output();
                        drop(guard);
                        (outcome, cancelled, output)
                    },
                )
            };
            let entry = match spawned {
                Ok(handle) => Ok(handle),
                Err(error) => {
                    scope.finish_child(true);
                    Err(format!(
                        "parallel.run could not start child '{name}': {error}"
                    ))
                }
            };
            handles.push((name, entry));
        }
        let mut joined = Vec::with_capacity(handles.len());
        for (name, handle) in handles {
            match handle {
                Ok(handle) => match handle.join() {
                    Ok(outcome) => joined.push(outcome),
                    Err(_) => {
                        scope.cancel();
                        joined.push((
                            Err(Error::Runtime(
                                format!("parallel child '{name}' panicked before finishing"),
                                span,
                            )),
                            false,
                            Vec::new(),
                        ));
                    }
                },
                Err(message) => {
                    joined.push((Err(Error::Runtime(message, span)), false, Vec::new()))
                }
            }
        }
        if parent_held_slot {
            if !scope.parent_slot_restored() {
                program.acquire_slot();
            }
            self.holds_runnable_slot = true;
        }
        self.steps = self.steps.max(shared_steps.load(Ordering::Acquire));
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let mut values = Vec::with_capacity(joined.len());
        let mut first_error = None;
        let mut first_cancelled_error = None;
        let mut output_limit_hit = false;
        for (outcome, cancelled, output) in joined {
            if !output_limit_hit {
                for line in output {
                    let needed = line.len().saturating_add(1);
                    if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                        self.output_full = true;
                        output_limit_hit = true;
                        break;
                    }
                    self.output_bytes += needed;
                    self.output.push(line);
                }
            }
            match outcome {
                Ok(value) => values.push(value),
                Err(error) if crate::parallel::is_output_limit_error(&error) => {
                    self.output_full = true;
                    output_limit_hit = true;
                    values.push(Value::Nothing());
                }
                Err(error) => {
                    let error = crate::fiber::with_span(error, span);
                    if cancelled {
                        if first_cancelled_error.is_none() {
                            first_cancelled_error = Some(error);
                        }
                    } else if first_error.is_none() {
                        first_error = Some(error);
                    }
                    values.push(Value::Nothing());
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        if output_limit_hit {
            self.output_full = true;
            return Err(Error::Limit(
                LimitKind::OutputLimit,
                crate::fiber::output_limit_message(limit),
                span,
            ));
        }
        if let Some(error) = first_cancelled_error {
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        Ok(Value::list(values))
    }

    fn fork_for_fiber(&self) -> BytecodeVm {
        let mut vm = BytecodeVm::in_dir_with_program(&self.root, self.fiber_program.inherit());
        vm.fiber_spawn_log = self.fiber_spawn_log.clone();
        vm.channel_program = std::sync::Arc::clone(&self.channel_program);
        vm.profile = self.profile;
        vm.pins = self.pins.rebased(&self.root);
        vm.globals = self.globals.clone();
        vm.constants = self.constants.clone();
        vm.modules = self.modules.clone();
        vm.module_aliases = self.module_aliases.clone();
        vm.explicit_nothing_bindings = self.explicit_nothing_bindings.clone();
        vm.declared_modules = self.declared_modules.clone();
        vm.published_members = self.published_members.clone();
        vm.objects = self.objects.clone();
        vm.max_call_depth = crate::fiber::fiber_stack_and_depth(self.max_call_depth).1;
        vm.steps = self.steps;
        vm.max_steps = self.max_steps;
        vm.max_iterations = self.max_iterations;
        vm.hot_loop_threshold = self.hot_loop_threshold;
        vm.hot_loop_profiling = self.hot_loop_profiling;
        vm.shared_steps = self.shared_steps.clone();
        vm.cancel_token = self.cancel_token.clone();
        vm.output_gate = self.output_gate.clone();
        vm.collection_work = self.collection_work.clone();
        vm.speculative_work = self.speculative_work.clone();
        vm.parallel_collection_worker = self.parallel_collection_worker;
        vm.holds_runnable_slot = self.holds_runnable_slot;
        vm.echo = false;
        vm.drive_depth = 0;
        // Mirror the tree-walking engine: keep a copy of the caller's scopes
        // inside the worker so a spawned async function can still resolve its
        // own binding (which its declaration-time capture predates). Writes
        // stay confined to the copy.
        vm.locals = self.locals.clone();
        vm.module_runtime_scopes = self.module_runtime_scopes.clone();
        vm
    }

    /// Builds a VM for a parallel worker that keeps a copy of the enclosing
    /// lexical scopes as well as the bindings a fiber fork starts from, so a
    /// body can read a parameter or local of the function that started it while
    /// writes stay confined to the worker's cloned scopes.
    fn fork_for_parallel_worker(&self) -> BytecodeVm {
        let mut vm = self.fork_for_fiber();
        vm.locals = self.locals.clone();
        // Without a collection output gate the worker gets the parent's
        // private output budget as its starting point; collection workers
        // override it with an ordered gate handle whose admission is
        // schedule-independent and charged before a line is retained.
        vm.output_bytes = self.output_bytes;
        vm.output_full = self.output_full;
        vm
    }

    fn fiber_snapshot(&self) -> FiberSnapshot {
        FiberSnapshot {
            globals: self.globals.clone(),
            constants: self.constants.clone(),
            modules: self.modules.clone(),
            module_aliases: self.module_aliases.clone(),
            explicit_nothing_bindings: self.explicit_nothing_bindings.clone(),
            declared_modules: self.declared_modules.clone(),
            published_members: self.published_members.clone(),
            objects: self.objects.clone(),
            output: Vec::new(),
            steps: self.steps,
            shared_steps: self.shared_steps.clone(),
        }
    }

    fn fiber_event_snapshot(&mut self) -> FiberSnapshot {
        let output = std::mem::take(&mut self.output);
        FiberSnapshot {
            globals: self.globals.clone(),
            constants: self.constants.clone(),
            modules: self.modules.clone(),
            module_aliases: self.module_aliases.clone(),
            explicit_nothing_bindings: self.explicit_nothing_bindings.clone(),
            declared_modules: self.declared_modules.clone(),
            published_members: self.published_members.clone(),
            objects: self.objects.clone(),
            output,
            steps: self.steps,
            shared_steps: self.shared_steps.clone(),
        }
    }

    fn apply_fiber_snapshot(&mut self, snapshot: FiberSnapshot) {
        self.globals = snapshot.globals;
        self.constants = snapshot.constants;
        self.modules = snapshot.modules;
        self.module_aliases = snapshot.module_aliases;
        self.explicit_nothing_bindings = snapshot.explicit_nothing_bindings;
        self.declared_modules = snapshot.declared_modules;
        self.published_members = snapshot.published_members;
        self.objects = snapshot.objects;
        self.shared_steps = snapshot.shared_steps;
        // Re-enter the joiner's step frame. A fiber that ran inside a
        // collection worker inherited that chunk's window-anchored base (near
        // `max_steps`); carrying that base back out would shrink the enclosing
        // program's real budget even though the ordered merge already charged
        // the fiber's work once. The joiner's snapshot is the authority for
        // the counter on every resume; a step line spent by the fiber is
        // reported back in its yield/finish snapshot and merged there.
        self.steps = snapshot.steps;
    }

    /// Merges the worker's yielded output and spent steps into the joiner,
    /// charging the joiner's running totals rather than starting a fresh budget
    /// per yield or per fiber.
    fn merge_fiber_snapshot(&mut self, snapshot: FiberSnapshot) -> Result<()> {
        let FiberSnapshot {
            globals,
            constants,
            modules,
            module_aliases,
            explicit_nothing_bindings,
            declared_modules,
            published_members,
            objects,
            output,
            steps,
            shared_steps: _shared_steps,
        } = snapshot;
        if steps > self.max_steps {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(self.max_steps),
                self.span(),
            ));
        }
        self.steps = self.steps.max(steps);
        self.globals = globals;
        self.constants = constants;
        self.modules = modules;
        self.module_aliases = module_aliases;
        self.explicit_nothing_bindings = explicit_nothing_bindings;
        self.declared_modules = declared_modules;
        self.published_members = published_members;
        self.objects = objects;
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        for line in output {
            let needed = line.len().saturating_add(1);
            if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                self.output_full = true;
                return Err(self.output_limit_error());
            }
            self.output_bytes += needed;
            self.output.push(line);
        }
        Ok(())
    }

    fn spawn_fiber(&mut self, args: Vec<Value>) -> Result<Value> {
        let Some(first) = args.first() else {
            return Err(Error::Runtime(
                crate::fiber::spawn_requires_function(None),
                self.span(),
            ));
        };
        let function = match first.kind_ref() {
            Some(ValueKind::Function(function)) => function.as_ref().clone(),
            _ => {
                return Err(Error::Runtime(
                    crate::fiber::spawn_requires_function(Some(first)),
                    self.span(),
                ))
            }
        };
        self.spawn_function_task(function, args[1..].to_vec())
    }

    /// Spawns one task for `function` with `call_args`, answering its handle.
    fn spawn_function_task(
        &mut self,
        function: FunctionValue,
        call_args: Vec<Value>,
    ) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let Some(charge) = program.charge_live() else {
            return Err(Error::Limit(
                LimitKind::Fiber,
                crate::fiber::too_many_fibers(),
                self.span(),
            ));
        };
        let Some(id) = program.next_id() else {
            return Err(Error::Limit(
                LimitKind::Fiber,
                crate::fiber::fiber_id_exhausted(),
                self.span(),
            ));
        };
        let vm = self.fork_for_fiber();
        program.insert(
            id,
            FiberTask {
                vm,
                started: false,
                function,
                args: call_args,
            },
            charge,
        );
        if let Some(log) = &self.fiber_spawn_log {
            log.record(id);
        }
        Ok(program.make_handle(id))
    }

    /// Waits for a task handle to finish and answers its result.
    fn await_task(&mut self, task: Value) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let Some(id) = program.handle_id(&task) else {
            return Err(Error::Runtime(
                crate::fiber::await_requires_handle(Some(&task)),
                self.span(),
            ));
        };
        if program.is_finished(id) {
            return Err(Error::Runtime(crate::fiber::await_finished(), self.span()));
        }
        let mut resumes = 0usize;
        loop {
            let value = self.resume_fiber(vec![task.clone()])?;
            if program.is_finished(id) {
                return Ok(value);
            }
            resumes += 1;
            if resumes > crate::fiber::MAX_AWAIT_RESUMES {
                drop(program.take(id));
                program.remember_finished(id);
                return Err(Error::Limit(
                    LimitKind::Fiber,
                    crate::fiber::too_many_await_resumes(),
                    self.span(),
                ));
            }
        }
    }

    fn resume_fiber(&mut self, args: Vec<Value>) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let handle_value = args.first();
        let id = handle_value
            .and_then(|value| program.handle_id(value))
            .ok_or_else(|| {
                Error::Runtime(
                    crate::fiber::resume_requires_handle(handle_value),
                    self.span(),
                )
            })?;
        if args.len() > 2 {
            return Err(Error::Runtime(
                crate::fiber::wrong_arity("resume", "a handle and an optional value", args.len()),
                self.span(),
            ));
        }
        let resume_value = args.get(1).cloned().unwrap_or(Value::Nothing());
        let Some(mut slot) = program.take(id) else {
            if program.is_finished(id) {
                return Err(Error::Runtime(crate::fiber::finished(), self.span()));
            }
            return Err(Error::Runtime(
                crate::fiber::resume_requires_handle(handle_value),
                self.span(),
            ));
        };
        let snapshot = self.fiber_snapshot();
        slot.task.vm.apply_fiber_snapshot(snapshot);
        slot.task.vm.holds_runnable_slot = self.holds_runnable_slot;
        slot.task.vm.in_fiber = true;
        let mut immediate = None;
        if !slot.task.started {
            slot.task.started = true;
            if let Err(error) = slot.task.vm.call_function(
                &slot.task.function.name,
                &slot.task.function,
                &slot.task.args,
                None,
            ) {
                let snapshot = slot.task.vm.fiber_event_snapshot();
                let merged = self.merge_fiber_snapshot(snapshot);
                program.remember_finished(id);
                merged?;
                return Err(crate::fiber::with_span(error, self.span()));
            }
            if slot.task.vm.frames.is_empty() {
                immediate = Some(slot.task.vm.stack.pop().unwrap_or(Value::Nothing()));
            }
        } else if let Some(frame) = slot.task.vm.fiber_yield_frame.take() {
            slot.task.vm.fiber_yielded = None;
            slot.task.vm.push(resume_value);
            slot.task.vm.advance(frame);
        }
        let outcome = match immediate {
            Some(value) => Ok(value),
            None => match slot.task.vm.drive(0) {
                Ok(_) => {
                    if let Some(value) = slot.task.vm.fiber_yielded.take() {
                        let snapshot = slot.task.vm.fiber_event_snapshot();
                        match self.merge_fiber_snapshot(snapshot) {
                            Ok(()) => {
                                program.put(id, slot);
                                return Ok(value);
                            }
                            Err(error) => {
                                program.remember_finished(id);
                                return Err(error);
                            }
                        }
                    }
                    Ok(std::mem::replace(
                        &mut slot.task.vm.outcome,
                        Value::Nothing(),
                    ))
                }
                Err(error) => Err(error),
            },
        };
        let snapshot = slot.task.vm.fiber_event_snapshot();
        let merged = self.merge_fiber_snapshot(snapshot);
        program.remember_finished(id);
        merged?;
        outcome.map_err(|error| crate::fiber::with_span(error, self.span()))
    }

    /// Calls `name`, which is either a builtin or a declared function.
    ///
    /// The arguments are owned: a `CALL` popped them off the stack, so no
    /// caller keeps a handle to them. A list transformation can therefore take
    /// the handle it was given and rewrite the buffer in place when it is the
    /// only owner. See [`crate::stdlib::builtin_for_owned`] for the entry
    /// point that does it.
    fn call_owned(
        &mut self,
        name: &str,
        args: Vec<Value>,
        frame: usize,
        from_module: bool,
    ) -> Result<()> {
        let __t = prof_now();
        let __r = self.call_owned_inner(name, args, frame, from_module);
        prof_record("call_owned.total", prof_now().wrapping_sub(__t));
        __r
    }

    fn call_owned_inner(
        &mut self,
        name: &str,
        mut args: Vec<Value>,
        frame: usize,
        from_module: bool,
    ) -> Result<()> {
        let __p = prof_now();
        // A function the program declared in a live scope is the meaning of
        // this name, as it is for a read of it — see
        // [`BytecodeVm::local_function`].
        if let Some(function) = self
            .local_function(name)
            .or_else(|| self.global_function(name))
        {
            if function.is_async() {
                let handle = self.spawn_function_task(function, args)?;
                self.push(handle);
                self.advance(frame);
                return Ok(());
            }
            self.call_function(name, &function, &args, None)?;
            self.advance(frame);
            return Ok(());
        }
        if name == crate::stdlib::ASYNC_DECLARE {
            let kinds = Value::kinds(&args);
            let [ValueKind::Text(declared)] = kinds.as_slice() else {
                return Err(Error::Runtime(
                    "async declaration requires a function name".to_string(),
                    self.span(),
                ));
            };
            let declared_function = if self.frames[frame].globals_only {
                self.globals.get(declared.as_str()).cloned()
            } else {
                self.get_var(declared)
            };
            let Some(function) =
                declared_function
                    .as_ref()
                    .and_then(|value| match value.kind_ref() {
                        Some(ValueKind::Function(function)) => Some(function.as_ref()),
                        _ => None,
                    })
            else {
                return Err(Error::Runtime(
                    format!("async declaration '{declared}' is not a function"),
                    self.span(),
                ));
            };
            function.mark_async();
            self.push(Value::Nothing());
            self.advance(frame);
            return Ok(());
        }
        if name == crate::stdlib::SPAWN_CALL {
            let Some(target) = args.pop() else {
                return Err(Error::Runtime(
                    crate::fiber::spawn_syntax_requires_function(None),
                    self.span(),
                ));
            };
            let Some(target_name) = target.as_text() else {
                return Err(Error::Runtime(
                    crate::fiber::spawn_syntax_requires_function(Some(&target)),
                    self.span(),
                ));
            };
            let target_name = target_name.to_string();
            let bound = self.get_var(&target_name);
            let function = self
                .local_function(&target_name)
                .or_else(|| self.global_function(&target_name))
                .or_else(|| {
                    bound.as_ref().and_then(|value| match value.kind_ref() {
                        Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                        _ => None,
                    })
                });
            let Some(function) = function else {
                let message = match &bound {
                    Some(value) => crate::fiber::spawn_syntax_requires_function(Some(value)),
                    None => {
                        format!("spawn requires a function, but '{target_name}' is not declared")
                    }
                };
                return Err(Error::Runtime(message, self.span()));
            };
            let handle = self.spawn_function_task(function, args)?;
            self.push(handle);
            self.advance(frame);
            return Ok(());
        }
        if name == crate::stdlib::SPAWN_METHOD_CALL {
            let Some(method) = args.pop() else {
                return Err(Error::Runtime(
                    "spawn requires a function call".to_string(),
                    self.span(),
                ));
            };
            let Some(receiver) = args.pop() else {
                return Err(Error::Runtime(
                    "spawn requires a function call".to_string(),
                    self.span(),
                ));
            };
            let (Some(receiver), Some(method)) = (receiver.as_text(), method.as_text()) else {
                return Err(Error::Runtime(
                    "spawn requires a named function call".to_string(),
                    self.span(),
                ));
            };
            let receiver = receiver.to_string();
            let method = method.to_string();
            let module = self
                .module_aliases
                .get(receiver.as_str())
                .cloned()
                .unwrap_or_else(|| receiver.to_string());
            let qualified = qualified_member(&module, method.as_str());
            let bound = self.get_var(&qualified);
            let function = self
                .local_function(&qualified)
                .or_else(|| self.global_function(&qualified))
                .or_else(|| {
                    bound.as_ref().and_then(|value| match value.kind_ref() {
                        Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                        _ => None,
                    })
                });
            let Some(function) = function else {
                let message = match &bound {
                    Some(value) => crate::fiber::spawn_syntax_requires_function(Some(value)),
                    None => {
                        format!("spawn requires a function, but '{qualified}' is not declared")
                    }
                };
                return Err(Error::Runtime(message, self.span()));
            };
            let handle = self.spawn_function_task(function, args)?;
            self.push(handle);
            self.advance(frame);
            return Ok(());
        }
        if name == crate::stdlib::AWAIT_TASK {
            let [task] = args.as_slice() else {
                return Err(Error::Runtime(
                    "await requires a task handle".to_string(),
                    self.span(),
                ));
            };
            let value = self.await_task(task.clone())?;
            self.push(value);
            self.advance(frame);
            return Ok(());
        }
        // The internal call a compiled `using` block makes to run its
        // resource's zero-argument `close` function. The check and wording
        // live in `runtime::resource_close`, so the tree-walking VM reports the
        // same failure for a resource with no callable `close`.
        if name == crate::stdlib::USING_CLOSE {
            let [resource] = args.as_slice() else {
                return Err(Error::Runtime(
                    "using close requires one resource".to_string(),
                    self.span(),
                ));
            };
            let close = crate::runtime::resource_close(self.span(), resource)?;
            match close.kind_ref() {
                Some(ValueKind::Function(function)) => {
                    let function = function.as_ref().clone();
                    self.call_or_spawn_function("close", &function, &[], None)?;
                    self.advance(frame);
                    return Ok(());
                }
                Some(ValueKind::Builtin(builtin)) => {
                    let builtin = builtin.clone();
                    return self.call_owned(&builtin, Vec::new(), frame, false);
                }
                _ => {
                    return Err(Error::Runtime(
                        "Resource has no 'close' function".to_string(),
                        self.span(),
                    ))
                }
            }
        }
        if !from_module && crate::stdlib::is_module_only_builtin(name) {
            // The internal module-only name is not part of the flat surface, but
            // a program may still declare a function or binding of that exact
            // spelling — these are ordinary identifiers. The declaration wins,
            // as it did before the utilities were stored under this name; only a
            // call with nothing declared behind it is refused.
            let bound = self.get_var(name);
            let function = bound.as_ref().and_then(|value| match value.kind_ref() {
                Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                _ => None,
            });
            if let Some(function) = function {
                self.call_or_spawn_function(name, &function, &args, None)?;
                self.advance(frame);
                return Ok(());
            }
            return Err(Error::Runtime(
                format!("Unknown function '{name}'"),
                self.span(),
            ));
        }
        // A parallel collection worker is speculatively executed and replayed
        // at the ordered merge, so no effectful standard-library call may run
        // inside it. The analyzer rejects the syntactic cases; this runtime
        // check closes the path where a callable is carried in a value (a
        // record field, a list element, or a function return).
        self.check_collection_effect_barrier(name)?;
        // `append` writes through a binding, so it is answered here where the
        // frame is and not by the free `runtime::builtin`, which has none. The
        // write is the one a `STORE` would do, so a name that is a constant is
        // refused the same way and in the same place.
        if name == "append" {
            let span = self.span();
            let target = runtime::append_target(span, &args)?;
            if self.module_depth == 0 {
                self.refuse_constant_rebind(target)?;
            }
            runtime::append_through(span, target, self.get_var_mut(target), args[1].clone())?;
            self.push(Value::Nothing());
            self.advance(frame);
            return Ok(());
        }
        // The internal calls a compiled `lru_cache(n) to ...` emits. They are
        // not language names, so they are answered here rather than registered
        // as builtins a program could call.
        if name == crate::stdlib::LRU_CACHE_DECLARE {
            let kinds = Value::kinds(&args);
            let [ValueKind::Text(declared), ValueKind::Number(capacity)] = kinds.as_slice() else {
                return Err(Error::Runtime(
                    "lru_cache declaration requires a name and a capacity".to_string(),
                    self.span(),
                ));
            };
            if !capacity.is_finite() || *capacity < 1.0 || capacity.fract() != 0.0 {
                return Err(Error::Runtime(
                    format!(
                        "lru_cache capacity must be a whole number of at least 1, got {capacity}"
                    ),
                    self.span(),
                ));
            }
            // The function the `STORE` just bound carries its own identity, so
            // this cache belongs to that value and not to every declaration
            // that happens to share its name.
            //
            // A file module runs in a `globals_only` frame, whose `DEF_FUNCTION`
            // and `STORE` bind only globals. Reading through `get_var` there
            // would find a same-named local or parameter of the importing
            // program first, attach the cache to that function instead, and
            // leave the module's own function uncached — or refuse the import
            // outright when the local is not a function.
            let declared_function = if self.frames[frame].globals_only {
                self.globals.get(declared.as_str()).cloned()
            } else {
                self.get_var(declared)
            };
            let Some(function) =
                declared_function
                    .as_ref()
                    .and_then(|value| match value.kind_ref() {
                        Some(ValueKind::Function(function)) => Some(function.as_ref()),
                        _ => None,
                    })
            else {
                return Err(Error::Runtime(
                    format!("lru_cache declaration '{declared}' is not a function"),
                    self.span(),
                ));
            };
            function.attach_cache(*capacity as usize);
            self.push(Value::Nothing());
            self.advance(frame);
            return Ok(());
        }
        // The internal call a compiled `lru_cache(n) to can ...` emits after the
        // object that owns the method is registered. A method is stored on its
        // type rather than bound to a name, so this carries the object and the
        // method as well as the capacity.
        if name == crate::stdlib::LRU_CACHE_DECLARE_METHOD {
            let kinds = Value::kinds(&args);
            let [ValueKind::Text(object), ValueKind::Text(method), ValueKind::Number(capacity)] =
                kinds.as_slice()
            else {
                return Err(Error::Runtime(
                    "lru_cache method declaration requires an object, a method and a capacity"
                        .to_string(),
                    self.span(),
                ));
            };
            if !capacity.is_finite() || *capacity < 1.0 || capacity.fract() != 0.0 {
                return Err(Error::Runtime(
                    format!(
                        "lru_cache capacity must be a whole number of at least 1, got {capacity}"
                    ),
                    self.span(),
                ));
            }
            let Some(object_type) = self.objects.get(object.as_str()) else {
                return Err(Error::Runtime(
                    format!("lru_cache declaration names unknown object '{object}'"),
                    self.span(),
                ));
            };
            let Some(method_value) = object_type.methods.get(method.as_str()) else {
                return Err(Error::Runtime(
                    format!("lru_cache declaration '{method}' is not a method"),
                    self.span(),
                ));
            };
            // A shared borrow, not `get_mut`: attaching the cache only needs
            // `&self` on the function, and reading through `Option<&mut Value>`
            // would `Arc::make_mut` the shared handle, cloning the variant just
            // to observe it.
            let Some(ValueKind::Function(function)) = method_value.kind_ref() else {
                return Err(Error::Runtime(
                    format!("lru_cache declaration '{method}' is not a method"),
                    self.span(),
                ));
            };
            function.attach_cache(*capacity as usize);
            self.push(Value::Nothing());
            self.advance(frame);
            return Ok(());
        }
        // The higher-order list calls have to *call* a Redblue function, which
        // the shared resolver cannot do, so they are answered here and started
        // on the frame — asked for before the resolver, which would otherwise
        // claim the name and refuse it as one it cannot use. The tree-walking
        // VM asks the same `stdlib::list_operation` before its own call into
        // `stdlib::builtin`; see [`crate::interpreter::Vm::call`].
        if let Some(operation) = crate::stdlib::list_operation(name) {
            if args.is_empty() || args[0].as_list().is_none() {
                return Err(Error::Runtime(
                    format!("{operation} requires a list and a function"),
                    self.span(),
                ));
            }
            // The arguments were popped off the stack for this call, so the
            // receiver can be moved into the transform and rewrite its buffer
            // in place when the program holds no other handle to it.
            let receiver = std::mem::replace(&mut args[0], Value::Nothing());
            match operation {
                "map" => {
                    let function = crate::stdlib::map_function(&args[1..])
                        .map_err(|message| Error::Runtime(message, self.span()))?
                        .clone();
                    self.start_map(frame, receiver, function)?;
                }
                "filter" => {
                    let function = crate::stdlib::list_function("filter", &args[1..])
                        .map_err(|message| Error::Runtime(message, self.span()))?
                        .clone();
                    self.start_filter(frame, receiver, function)?;
                }
                "reduce" => {
                    let (function, initial) = crate::stdlib::reduce_parts(&args[1..])
                        .map_err(|message| Error::Runtime(message, self.span()))?;
                    let function = function.clone();
                    let initial = initial.cloned();
                    let items = receiver.into_list().ok_or_else(|| {
                        Error::Runtime(
                            "reduce requires a list and a function".to_string(),
                            self.span(),
                        )
                    })?;
                    self.start_reduce(frame, items, function, initial)?;
                }
                _ => {
                    return Err(Error::Runtime(
                        format!("Unknown function '{name}'"),
                        self.span(),
                    ))
                }
            }
            self.advance(frame);
            return Ok(());
        }
        // `set xs to push(xs, item)` is the bytecode spelling of the same
        // growing-list fast path the tree-walker takes before evaluating a
        // `push` call. Detaching the target binding first leaves the stack's
        // argument as the list's only handle, so `into_pushed` grows its buffer
        // in place instead of copying every element on every iteration; the
        // following `STORE` puts the grown handle straight back.
        prof_record("call_owned.preamble", prof_now().wrapping_sub(__p));
        if prof!("fast_push.total", self.try_fast_push_store(frame, name, &mut args))? {
            return Ok(());
        }
        // The same single resolver the tree-walker uses, so the two engines
        // cannot disagree about which names exist. See `stdlib::builtin`.
        //
        // Its owning form is asked first: a `CALL` handed over the arguments it
        // popped, so a list transformation can reuse the buffer when this call
        // holds the only handle to it instead of copying it for a borrowed
        // argument that the caller still owns. Every other name falls through to
        // the resolver unchanged.
        if let Some(value) = crate::stdlib::builtin_for_owned(
            self.profile,
            self.span(),
            name,
            &mut args,
            self.get_var(name).is_some(),
        )? {
            self.push(value);
            self.advance(frame);
            return Ok(());
        }
        if let Some(value) = crate::stdlib::builtin_for_with_user_binding(
            self.profile,
            self.span(),
            name,
            &args,
            self.get_var(name).is_some(),
        )? {
            self.push(value);
            self.advance(frame);
            return Ok(());
        }
        let bound = self.get_var(name);
        let function = bound.as_ref().and_then(|value| match value.kind_ref() {
            Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
            _ => None,
        });
        match function {
            Some(function) => {
                if function.is_async() {
                    let handle = self.spawn_function_task(function, args)?;
                    self.push(handle);
                    self.advance(frame);
                    return Ok(());
                }
                self.call_function(name, &function, &args, None)?;
                self.advance(frame);
                Ok(())
            }
            None => Err(Error::Runtime(
                format!("Unknown function '{}'", name),
                self.span(),
            )),
        }
    }

    /// Grows a list through its own binding for the bytecode shape
    /// `set xs to push(xs, item)`, avoiding the copy-on-write clone of every
    /// element on each turn of a list-building loop.
    ///
    /// The fast path is only taken when the next instruction is a single plain
    /// `STORE` of the same target and the first argument is that binding's
    /// current handle. It appends through the binding in place and skips both
    /// instructions. It is declined for modules, loop-variable stores,
    /// shadowed `push` bindings and multiple assignments, so those keep the
    /// ordinary call/store semantics.
    fn try_fast_push_store(
        &mut self,
        frame: usize,
        name: &str,
        args: &mut Vec<Value>,
    ) -> Result<bool> {
        if name != "push" || args.len() != 2 || args[0].as_list().is_none() {
            return Ok(false);
        }
        if self.frames[frame].globals_only || self.module_depth != 0 {
            return Ok(false);
        }
        let next_ip = self.frames[frame].ip.saturating_add(1);
        let (chunk, path) = prof!("fast_push.clone", (
            self.frames[frame].chunk.clone(),
            self.frames[frame].path.clone(),
        ));
        let Some(next) = prof!("fast_push.fetch", block_at(&chunk, &path)
            .and_then(|block| block.code.get(next_ip))
            .copied()) else {
            return Ok(false);
        };
        if next.opcode != Opcode::Store {
            return Ok(false);
        }
        let Some(Constant::Text(target)) = chunk.constants.get(next.arg as usize) else {
            return Ok(false);
        };
        let target = target.as_str();
        if prof!("fast_push.sites", self.frames[frame]
            .sites
            .iter()
            .any(|site| site.iterator && site.top == next_ip as u32))
        {
            return Ok(false);
        }
        if prof!("fast_push.loopvars", self.is_active_loop_variable(frame, target)
            || self.is_iteration_loop_variable(frame, target))
        {
            return Ok(false);
        }
        if prof!("fast_push.after", block_at(&chunk, &path).and_then(|block| block.code.get(next_ip + 1))).is_some_and(|after| after.opcode == Opcode::Store) {
            return Ok(false);
        }
        // `push` is a flat builtin bound by every `StdlibProfile`
        // (`stdlib::builtins_for` keeps every name with no owning module for
        // both profiles), so there is no profile module refusal to apply here.
        // Requiring the builtin placeholder rather than accepting a missing
        // binding keeps the fast path honest if a profile ever stops binding
        // `push`: it declines to the ordinary `CALL` path, which resolves the
        // same binding through `builtin_for_owned` and reports the refusal.
        match prof!("fast_push.getpush", self
            .get_var(name)
            .as_ref()
            .and_then(|bound| bound.kind_ref().map(|kind| {
                matches!(kind, ValueKind::Builtin(builtin) if builtin.as_str() == "push")
            })).unwrap_or(false)) {
            true => {}
            false => return Ok(false),
        }
        let (store_target, matches_target) = prof!("fast_push.targetmatch", {
        let store_target = self.store_target(frame, target);
        let matches_target = match store_target {
            StoreTarget::Global => {
                // A `constant` always binds a global (`declare_const` calls
                // `set_global` whatever scope it is written in), so the
                // immutability refusal belongs to the global target and is
                // applied by the ordinary `STORE` this declines to.
                if self.constants.contains(target) {
                    return Ok(false);
                }
                self.globals
                    .get(target)
                    .is_some_and(|bound| bound.ptr_eq(&args[0]))
            }
            // No constant binding can live in a local scope: `declare_const`
            // only ever writes globals, and `self.constants` only ever gates a
            // store whose target is `Global` (`store_plain`). A local with the
            // same name shadows the constant and is writable, so refusing it
            // here would diverge from the ordinary `STORE` path.
            StoreTarget::Local(index) => self
                .locals
                .get(index)
                .and_then(|scope| scope.get(target))
                .is_some_and(|bound| bound.ptr_eq(&args[0])),
            StoreTarget::None => false,
        };
        (store_target, matches_target)
        });
        if !matches_target {
            return Ok(false);
        }
        prof!("fast_push.capguard", crate::capability::guard(name, args.as_slice(), self.span()))?;
        if matches!(store_target, StoreTarget::Global) {
            self.record_global(target);
        }
        // Drop the stack's extra handle before growing the binding so the
        // list's storage is uniquely owned and `append_through` can mutate it
        // in place instead of copying every element on every iteration.
        prof!("fast_push.argsremove", {
            args.remove(0);
        });
        let value = prof!("fast_push.argsremove2", args.remove(0));
        let span = self.span();
        prof!("fast_push.append", {
            let slot = self.get_var_mut(target);
            crate::runtime::append_through(span, target, slot, value)
        })?;
        if let Some(current) = self.frames.get_mut(frame) {
            current.ip = current.ip.saturating_add(2);
        }
        self.fast_push_stores = self.fast_push_stores.saturating_add(1);
        Ok(true)
    }

    /// `receiver.method(args)`.
    ///
    /// Resolved against the receiver's *name*, as the tree-walking VM resolves
    /// it: a name that is a declared `object` is a method on that type, and
    /// anything else is the `receiver_method` spelling a module function is
    /// written with.
    fn call_method(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let dotted = self.constant_text(instruction.arg)?;
        let args = self.pop_n(instruction.aux)?;

        let Some((spelled_object_name, method)) = split_dotted(&dotted) else {
            // A receiver that was an expression rather than a name pushed its
            // value, and the file says so by carrying the bare method name.
            // `[1, 2, 3].map(f)` is the one such call the language answers: a
            // list is not an object and is not a module, but the higher-order
            // builtin has a spelling that takes its receiver literally. It is
            // the same answer the tree-walking VM gives its own expression
            // receiver; see [`crate::interpreter::Vm::call_method`].
            let receiver = self.pop()?;
            return match dotted.as_str() {
                "map" => {
                    if receiver.as_list().is_none() {
                        return Err(Error::Runtime(
                            format!(
                                "Cannot call method '{dotted}' on {receiver}, which is not an object"
                            ),
                            self.span(),
                        ));
                    }
                    let function = crate::stdlib::map_function(&args)
                        .map_err(|message| Error::Runtime(message, self.span()))?
                        .clone();
                    self.start_map(frame, receiver, function)?;
                    self.advance(frame);
                    Ok(())
                }
                _ => Err(Error::Runtime(
                    format!(
                        "Cannot call method '{}' on {}, which is not an object",
                        dotted, receiver
                    ),
                    self.span(),
                )),
            };
        };
        // Native parallel loop syntax carries a receiver that cannot be spelled
        // as an identifier, so it reaches the parallel primitives directly even
        // when the program bound or declared a module named `parallel`.
        if spelled_object_name == crate::parallel::NATIVE_SYNTAX_RECEIVER {
            return self.call_parallel_module(method, args, frame);
        }
        // Native channel syntax carries a receiver that cannot be spelled as
        // an identifier, so it reaches the channel primitives directly even
        // when the program declared a `channel` module of its own.
        if spelled_object_name == crate::channel::NATIVE_SYNTAX_RECEIVER {
            if let Some(message) =
                crate::stdlib::profile_module_error(self.profile, crate::channel::MODULE)
            {
                return Err(Error::Runtime(message, self.span()));
            }
            // Native `send <value> to <channel>` compiles its operands in
            // source order, so `args` is value-then-channel; the runtime
            // primitive takes channel-then-value.
            let mut args = args;
            if method == "send" && args.len() == 2 {
                args.swap(0, 1);
            }
            return self.call_channel_module(method, args, frame);
        }
        // `this.method()` resolves on the receiver the enclosing method was
        // given, not on a module or object named `this`. The hidden binding a
        // method call puts beside `this` names that receiver's object type, so
        // the walk below is the same one a direct `Type.method()` takes.
        let object_name = if spelled_object_name == "this" {
            self.get_var(crate::value::THIS_TYPE_NAME)
                .as_ref()
                .and_then(Value::as_text)
                .map(str::to_string)
                .unwrap_or_else(|| spelled_object_name.to_string())
        } else {
            spelled_object_name.to_string()
        };
        // A receiver that was a name pushed nothing: the name is the whole of
        // what a call resolves against. An object method still needs a `this`,
        // which is the *binding* the name holds rather than the type's declared
        // fields — `set Greeter.name to "Ada"` writes that binding, and the
        // method has to see it, which is why the tree-walking VM evaluates its
        // receiver as a variable.
        let receiver_name = if spelled_object_name == "this" {
            "this"
        } else {
            object_name.as_str()
        };
        let receiver = if self.objects.contains_key(&object_name) {
            Some(self.get_var(receiver_name).unwrap_or(Value::Nothing()))
        } else {
            None
        };

        let Some(object) = self.objects.get(&object_name).cloned() else {
            // A `this` receiver is always a type in `self.objects`, since the
            // call can only come from a method of that type, so this branch is
            // reached only by a name that is a module or holds a list. Both
            // resolve through `receiver_name` — the spelling the call was made
            // with, `"this"` for a self-call and the type name otherwise — so
            // the remapping above stays in one place.
            //
            // A module function, which a builtin namespace member is too. An
            // alias is resolved to the module it names first, so `import json
            // as J` then `J.stringify(..)` reaches the same function
            // `json.stringify(..)` does — the tree-walking VM resolves the same
            // way; see [`crate::interpreter::Vm::call_method`].
            let module = self
                .module_aliases
                .get(receiver_name)
                .cloned()
                .unwrap_or_else(|| receiver_name.to_string());
            let qualified = qualified_member(&module, method);
            // A member the module marked `private` is not published, and the
            // refusal names the boundary rather than pretending the member does
            // not exist; the tree-walking VM asks the same question of the same
            // loaded module. See [`crate::interpreter::Vm::call_method`].
            if self.member_is_private(&module, method) {
                return Err(Error::Runtime(
                    format!("Module '{module}' member '{method}' is private"),
                    self.span(),
                ));
            }
            // A profile that omits this module refuses the call by name before
            // the dotted-call rule or the internal fiber dispatch, which would
            // otherwise report the member as missing from a module the language
            // does have or run a primitive the profile withheld. A module the
            // program declared itself is left to that rule.
            if !self.is_declared_module(&module) {
                if let Some(message) = crate::stdlib::profile_module_error(self.profile, &module) {
                    return Err(Error::Runtime(message, self.span()));
                }
            }
            if module == crate::fiber::MODULE && !self.is_declared_module(&module) {
                return self.call_fiber_module(method, args, frame);
            }
            if module == crate::channel::MODULE && !self.is_declared_module(&module) {
                return self.call_channel_module(method, args, frame);
            }
            if module == crate::parallel::MODULE && !self.is_declared_module(&module) {
                return self.call_parallel_module(method, args, frame);
            }
            // The whole rule for a receiver that is not an object lives in
            // `stdlib::dotted_call_reaches`, which the tree-walking VM asks
            // through the same function; see
            // [`crate::interpreter::Vm::call_method`].
            //
            // Three things it decides, and each of them was a way for a dotted
            // call to answer something the language does not have: the receiver
            // has to name a module at all (`random.seed(1)` used to answer
            // through `random_seed`), a module the program declared or imported
            // owns the name rather than `stdlib::MODULE_MEMBERS`, and a stdlib
            // module answers only for a pair that table holds.
            if !crate::stdlib::dotted_call_reaches(
                &module,
                method,
                self.is_declared_module(&module),
                self.get_var(&qualified).is_some(),
                crate::stdlib::module_member_name(&qualified).is_some(),
            ) {
                // Nothing the module path can reach answers this, and `map` is
                // the one member that is also a method on a list, so a name
                // holding a list is asked here rather than refused. `xs.map(f)`
                // is the program SPEC.md's "First-Class Functions" section uses
                // to introduce function values, and before this it died as
                // `xs_map`, a name nothing registers.
                //
                // It is asked *after* the module path, never before it, so a
                // module function of the same spelling still wins: `list` bound
                // to a list and called as `list.map(f)` is `list_map` with one
                // argument, and stays the refusal that says so. The tree-walking
                // VM asks it in the same place; see
                // [`crate::interpreter::Vm::call_method`].
                if method == "map" {
                    let receiver = self
                        .get_var(receiver_name)
                        .filter(|value| value.as_list().is_some());
                    if let Some(receiver) = receiver {
                        let function = crate::stdlib::map_function(&args)
                            .map_err(|message| Error::Runtime(message, self.span()))?
                            .clone();
                        self.start_map(frame, receiver, function)?;
                        self.advance(frame);
                        return Ok(());
                    }
                }
                return Err(Error::Runtime(
                    format!("Module '{module}' has no function '{method}'"),
                    self.span(),
                ));
            }
            return self.call_owned(&qualified, args, frame, true);
        };
        let Some(function) = object
            .methods
            .get(method)
            .and_then(|value| match value.kind_ref() {
                Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                _ => None,
            })
        else {
            return Err(Error::Runtime(
                format!("Object '{object_name}' has no method '{method}'"),
                self.span(),
            ));
        };
        // `this` is bound below the callee's captured scopes and its parameters,
        // so a parameter named `this` shadows the receiver the way it shadows a
        // captured binding in the tree-walking VM.
        self.call_or_spawn_function(
            method,
            &function,
            &args,
            receiver.map(|value| (value, object_name.clone())),
        )?;
        self.advance(frame);
        Ok(())
    }

    /// Starts a higher-order list call in `frame`, the frame whose `CALL` is
    /// the call and which is therefore blocked until every element is handled.
    ///
    /// The call is carried **by the frame that started it** rather than by a
    /// Rust stack of nested runs. That is what keeps the two engines agreeing
    /// about how deep a program may go: the tree-walking VM recurses per element
    /// and is bounded by [`crate::MAX_CALL_DEPTH`], so a `map` that nests inside
    /// a function that `map` calls reaches that limit as an ordinary
    /// [`Error::Limit`]. A VM that drove each element with a nested
    /// [`Self::drive`] would put one Rust stack frame on the host per nesting
    /// level and overflow the thread long before the limit was reached — a
    /// crash rather than a diagnostic, on a program the other engine runs.
    ///
    /// Each element is one [`Self::call_function`], so the call-depth budget is
    /// charged and released exactly as it is for a call a program writes, and
    /// [`Self::unwind_frame`] is what hands the next element its turn.
    fn start_map(&mut self, frame: usize, receiver: Value, function: FunctionValue) -> Result<()> {
        self.start_transforming_list_call(frame, receiver, function, PendingListKind::Map)
    }

    /// Starts `filter(list, predicate)`, reusing the receiver node and buffer
    /// when this call holds the only handle to it.
    fn start_filter(
        &mut self,
        frame: usize,
        receiver: Value,
        function: FunctionValue,
    ) -> Result<()> {
        self.start_transforming_list_call(frame, receiver, function, PendingListKind::Filter)
    }

    /// Starts a consuming `map`/`filter` transform.
    ///
    /// When the receiver is uniquely owned, its list storage is taken out of
    /// the node into the pending call and restored at completion, so answers
    /// overwrite or compact the existing buffer rather than allocating a new
    /// result list. A shared receiver is consumed into a copied handle and the
    /// result is a fresh list, preserving copy-on-write for other bindings.
    fn start_transforming_list_call(
        &mut self,
        frame: usize,
        mut receiver: Value,
        function: FunctionValue,
        kind: PendingListKind,
    ) -> Result<()> {
        let operation = match kind {
            PendingListKind::Map => "map",
            PendingListKind::Filter => "filter",
            PendingListKind::Reduce => "reduce",
        };
        let (items, reuse_receiver) = match receiver.take_unique_list_items() {
            Some(items) => (items, Some(receiver)),
            None => {
                let items = receiver.into_list().ok_or_else(|| {
                    Error::Runtime(
                        format!("{operation} requires a list and a function"),
                        self.span(),
                    )
                })?;
                (items, None)
            }
        };
        if items.is_empty() {
            let value = match reuse_receiver {
                Some(mut shell) => match shell.put_unique_list_items(items) {
                    Ok(()) => shell,
                    Err(items) => Value::list(items.to_vec()),
                },
                None => Value::list(Vec::new()),
            };
            self.push(value);
            return Ok(());
        }
        self.frames[frame].pending_list_call = Some(PendingListCall {
            items,
            next: 0,
            results: Vec::new(),
            function,
            kind,
            accumulator: None,
            current: None,
            reuse_receiver,
            write: 0,
        });
        self.run_list_call(frame)
    }

    /// Starts `reduce(list, function)`, `reduce(list, function, start)` or
    /// `reduce(list, start, function)`. Without a start value the first item is
    /// the accumulator and the fold begins at the second; an empty list has no
    /// first item and is refused. When the start value is itself a function the
    /// two orders have the same shape, so the documented reducer-first order
    /// wins: the first function is the reducer and the second is the start.
    fn start_reduce(
        &mut self,
        frame: usize,
        items: SmallList,
        function: FunctionValue,
        initial: Option<Value>,
    ) -> Result<()> {
        match initial {
            Some(accumulator) => self.start_list_call(
                frame,
                items,
                function,
                PendingListKind::Reduce,
                Some(accumulator),
                0,
            ),
            None => {
                let Some(first) = items.first().cloned() else {
                    return Err(Error::Runtime(
                        "reduce requires a non-empty list when no start value is given".to_string(),
                        self.span(),
                    ));
                };
                self.start_list_call(
                    frame,
                    items,
                    function,
                    PendingListKind::Reduce,
                    Some(first),
                    1,
                )
            }
        }
    }

    fn start_list_call(
        &mut self,
        frame: usize,
        items: SmallList,
        function: FunctionValue,
        kind: PendingListKind,
        accumulator: Option<Value>,
        start: usize,
    ) -> Result<()> {
        match kind {
            PendingListKind::Map | PendingListKind::Filter if items.is_empty() => {
                self.push(Value::list(Vec::new()));
                return Ok(());
            }
            PendingListKind::Reduce if start >= items.len() => {
                let Some(accumulator) = accumulator else {
                    return Err(Error::Runtime(
                        "reduce requires a non-empty list when no start value is given".to_string(),
                        self.span(),
                    ));
                };
                self.push(accumulator);
                return Ok(());
            }
            _ => {}
        }
        // Every element is read from the list the caller handed over rather
        // than copied out of it: a higher-order call reads its receiver, it
        // does not take it, so the handle is shared for as long as the call
        // lasts and each element is cloned on its own turn. See
        // [`crate::value::Shared`].
        self.frames[frame].pending_list_call = Some(PendingListCall {
            items,
            next: start,
            results: Vec::new(),
            function,
            kind,
            accumulator,
            current: None,
            reuse_receiver: None,
            write: 0,
        });
        self.run_list_call(frame)
    }

    /// Carries the finished callee's `value` on to the call `frame` started.
    fn advance_list_call(&mut self, frame: usize, value: Value) -> Result<()> {
        self.record_list_answer(frame, value)?;
        self.run_list_call(frame)
    }

    /// Folds one answer into the call's own state.
    ///
    /// A filter keeps the item it asked about rather than the predicate's
    /// answer, so the current item is remembered beside the call. A reduce
    /// replaces its accumulator; a map appends the answer.
    fn record_list_answer(&mut self, frame: usize, value: Value) -> Result<()> {
        let span = self.span();
        let Some(call) = self.frames[frame].pending_list_call.as_mut() else {
            return Ok(());
        };
        let current = call.current.take();
        match call.kind {
            PendingListKind::Map => {
                if call.reuse_receiver.is_some() {
                    let index = call.next.checked_sub(1).ok_or_else(|| {
                        Error::Runtime(
                            "map recorded an answer before any item was requested".to_string(),
                            span,
                        )
                    })?;
                    if call.items.set_index(index, value).is_none() {
                        return Err(Error::Runtime(
                            format!(
                                "map result index {index} is out of bounds for list length {}",
                                call.items.len()
                            ),
                            span,
                        ));
                    }
                } else {
                    call.results.push(value);
                }
            }
            PendingListKind::Filter => {
                if value.is_truthy() {
                    if call.reuse_receiver.is_some() {
                        let index = call.next.checked_sub(1).ok_or_else(|| {
                            Error::Runtime(
                                "filter recorded an answer before any item was requested"
                                    .to_string(),
                                span,
                            )
                        })?;
                        let item = current.ok_or_else(|| {
                            Error::Runtime(
                                "filter recorded an answer without a current item".to_string(),
                                span,
                            )
                        })?;
                        if call.write != index && call.items.set_index(call.write, item).is_none() {
                            return Err(Error::Runtime(
                                format!(
                                    "filter compaction index {} is out of bounds for list length {}",
                                    call.write,
                                    call.items.len()
                                ),
                                span,
                            ));
                        }
                        call.write += 1;
                    } else {
                        let item = current.ok_or_else(|| {
                            Error::Runtime(
                                "filter recorded an answer without a current item".to_string(),
                                span,
                            )
                        })?;
                        call.results.push(item);
                    }
                }
            }
            PendingListKind::Reduce => call.accumulator = Some(value),
        }
        Ok(())
    }

    /// Runs the next element of `frame`'s higher-order call, looping over cache
    /// hits.
    ///
    /// A hit does not enter a body, so it must not become a Rust stack frame.
    /// Recursing through [`Self::call_function`] for each consecutive hit made a
    /// large `map` of one repeated value overflow the host stack before the
    /// call-depth guard could report a limit. The driver loops over the hits
    /// itself and only calls into a body on a miss.
    fn run_list_call(&mut self, frame: usize) -> Result<()> {
        loop {
            let (function, args) = {
                let Some(call) = self.frames[frame].pending_list_call.as_mut() else {
                    return Ok(());
                };
                if call.next >= call.items.len() {
                    let kind = call.kind;
                    let results = std::mem::take(&mut call.results);
                    let accumulator = call.accumulator.take();
                    let reuse_receiver = call.reuse_receiver.take();
                    let items = std::mem::replace(
                        &mut call.items,
                        SmallList::from_values(std::iter::empty()),
                    );
                    let write = call.write;
                    self.frames[frame].pending_list_call = None;
                    let value = match kind {
                        PendingListKind::Map => match reuse_receiver {
                            Some(mut shell) => match shell.put_unique_list_items(items) {
                                Ok(()) => shell,
                                Err(items) => Value::list(items.to_vec()),
                            },
                            None => Value::list(results),
                        },
                        PendingListKind::Filter => match reuse_receiver {
                            Some(mut shell) => {
                                let kept = items.into_taken(write);
                                match shell.put_unique_list_items(kept) {
                                    Ok(()) => shell,
                                    Err(kept) => Value::list(kept.to_vec()),
                                }
                            }
                            None => Value::list(results),
                        },
                        PendingListKind::Reduce => accumulator.unwrap_or(Value::Nothing()),
                    };
                    self.push(value);
                    return Ok(());
                }
                let item = call.items[call.next].clone();
                call.next += 1;
                call.current = Some(item.clone());
                let function = call.function.clone();
                let args = match call.kind {
                    PendingListKind::Reduce => {
                        vec![call.accumulator.clone().unwrap_or(Value::Nothing()), item]
                    }
                    PendingListKind::Map | PendingListKind::Filter => vec![item],
                };
                (function, args)
            };
            if function.is_async() {
                let handle = self.spawn_function_task(function, args)?;
                self.record_list_answer(frame, handle)?;
                continue;
            }
            if let Some(answer) = function.cached(&args) {
                self.record_list_answer(frame, answer)?;
                continue;
            }
            return self.call_function(&function.name, &function, &args, None);
        }
    }

    /// Invokes a function value from a callback or internal call site, starting
    /// a task when the function is `async to` — the bytecode counterpart of
    /// `Vm::call_user_function`. A synchronous call pushes a frame; an async
    /// call pushes the task handle and returns without entering the body.
    fn call_or_spawn_function(
        &mut self,
        called_as: &str,
        function: &FunctionValue,
        args: &[Value],
        this: Option<(Value, String)>,
    ) -> Result<()> {
        if function.is_async() {
            let handle = self.spawn_function_task(function.clone(), args.to_vec())?;
            self.push(handle);
            return Ok(());
        }
        self.call_function(called_as, function, args, this)
    }

    /// The expanded runtime view of a module's scope, reused while a live view
    /// of the same raw scope is already held on the call stack.
    fn module_runtime_scope(&mut self, scope: &Arc<CapturedScope>) -> CapturedScope {
        let key = Arc::as_ptr(scope) as *const () as usize;
        let hit = self
            .module_runtime_scopes
            .get(&key)
            .and_then(|(weak_raw, weak_expanded)| {
                weak_raw
                    .upgrade()
                    .filter(|held| Arc::ptr_eq(held, scope))
                    .and_then(|_| weak_expanded.upgrade())
            });
        if let Some(expanded) = hit {
            return expanded;
        }
        self.module_runtime_scopes
            .retain(|_, (weak_raw, weak_expanded)| {
                weak_raw.strong_count() > 0 && weak_expanded.is_live()
            });
        let expanded = crate::value::module_runtime_scope(scope);
        self.module_runtime_scopes
            .insert(key, (Arc::downgrade(scope), expanded.downgrade()));
        expanded
    }

    /// Runs a closure's block, binding `args` to its parameters.
    ///
    /// `called_as` is the name the call site spelled, and it is what a call-depth
    /// failure reports rather than `function.name`. The two are the same for
    /// every named declaration, and differ for exactly one shape: a function
    /// *literal*, whose declaration name is [`crate::interpreter::ANONYMOUS_FUNCTION`]
    /// whichever name it is bound to. `set loop to to (n) … end` then recursing
    /// on `loop` is the tree-walking VM's `Vm::call_user_function`, which is
    /// given the call-site name; naming the declaration here would have the
    /// compiled engine say `anonymous function` for a program the other engine
    /// reports under `loop`.
    fn call_function(
        &mut self,
        called_as: &str,
        function: &FunctionValue,
        args: &[Value],
        this: Option<(Value, String)>,
    ) -> Result<()> {
        let package = function.package().cloned();
        // A decorated function answers from memory wherever it is called from:
        // a direct `CALL`, a method call, or one element of a `map`. Keeping
        // the lookup here rather than only on the direct-call path is what
        // makes a cache a property of the declaration instead of one spelling
        // of calling it, and the tree-walking VM looks it up in the same place
        // for the same reason.
        //
        // A hit does not enter the body, so it costs no frame and no call
        // depth. A `map` checks the cache itself before reaching here, so a hit
        // leaves the answer on the stack for the caller to advance over. See
        // [`Self::run_list_call`] for why the map driver must not route hits through
        // this function one Rust frame at a time.
        if let Some(value) = function.cached(args) {
            self.stack.push(value);
            return Ok(());
        }
        let Some((chunk, path)) = function.body.block() else {
            return Err(Error::Runtime(
                format!(
                    "'{}' has no compiled body, which only `rb vm` can run",
                    function.name
                ),
                self.span(),
            ));
        };
        if self.call_depth >= self.max_call_depth {
            return Err(Error::Limit(
                LimitKind::CallDepth,
                format!(
                    "Maximum call depth of {} reached while calling '{}'",
                    self.max_call_depth, called_as
                ),
                self.span(),
            ));
        }
        let (chunk, path) = (chunk.clone(), path.to_vec());
        let block = self.block_of(&chunk, &path)?.clone();
        // The captured scopes go on the stack *above* the caller's frames, and
        // the parameters above those, so the body reads its own environment
        // rather than a same-named binding of whoever called it, and a parameter
        // shadows what it captured.
        // Taken before `this` is pushed, so the binding lives exactly as long as
        // the frame and is gone when the call returns.
        let locals_base = self.locals.len();
        if let Some((receiver, type_name)) = this {
            let mut scope = CapturedScope::new();
            scope.insert("this".to_string(), receiver);
            scope.insert(
                crate::value::THIS_TYPE_NAME.to_string(),
                Value::Text(type_name),
            );
            self.locals.push(scope);
        }
        let captured: Captured = (*function.captured).clone();
        for scope in captured {
            self.locals.push(scope);
        }
        if let Some(scope) = function.module_scope().cloned() {
            let expanded = self.module_runtime_scope(&scope);
            self.locals.push(expanded);
        }
        self.locals.push(CapturedScope::new());
        for (index, param) in block.params.iter().enumerate() {
            let value = args.get(index).cloned().unwrap_or(Value::Nothing());
            self.locals
                .last_mut()
                .expect("a scope to bind into")
                .insert(param.clone(), value);
        }
        let mut new_frame = self.frame_for(&chunk, path.to_vec());
        new_frame.locals_base = locals_base;
        new_frame.stack_base = self.stack.len();
        new_frame.is_call = true;
        new_frame.durable_scope = Some(self.locals.len() - 1);
        // The package scope travels with the frame: a call only pushes a frame
        // here and the body runs later in `drive`, so a guard held in a local
        // would be dropped before the first instruction of the body.
        new_frame.package_guard = crate::capability::enter_function_package(package.as_ref());
        if function.has_cache() {
            new_frame.cache = Some((function.clone(), args.to_vec()));
        }
        self.call_depth += 1;
        self.frames.push(new_frame);
        Ok(())
    }

    /// The closure for a declared function, closing over every local scope live
    /// where the declaration is executed.
    fn make_function(&self, chunk: &Arc<Chunk>, path: &[u32], block: &Block) -> Value {
        let captured: Captured = self.locals.clone();
        Value::Function(Box::new(FunctionValue::new(
            block.name.clone(),
            block.params.clone(),
            FunctionBody::Block {
                chunk: chunk.clone(),
                path: path.to_vec(),
            },
            Arc::new(captured),
        )))
    }

    /// `DEF_FUNCTION`: the closure whose body is `arg`'s block. The `STORE` the
    /// file writes next binds it.
    fn def_function(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let (chunk, path) = self.child_path(frame, instruction.arg)?;
        let block = self.block_of(&chunk, &path)?.clone();
        // A cache belongs to the function value that declared it, so defining
        // the name again drops the memory of the value currently bound there
        // with that value. A closure that escaped keeps its own memory, because
        // the clone it escaped as shares the same cache.
        let closure = self.make_function(&chunk, &path, &block);
        // Bind the name in the current scope before the `STORE`, exactly as the
        // tree-walker's `declare` does. Without this a declaration inside a call
        // fell through to the global scope, where a sibling call's same-named
        // declaration replaced it and took the earlier closure's cache with it.
        // A module's `globals_only` frame still binds globally, because that is
        // how its members are published.
        if !self.frames[frame].globals_only {
            if let Some(scope) = self.locals.last_mut() {
                crate::value::note_released_optional(
                    scope.insert(block.name.clone(), Value::Nothing()),
                );
            }
        }
        self.push(closure);
        self.advance(frame);
        Ok(())
    }

    /// `DEF_METHOD`: adds a method to the object being declared, or binds it as
    /// a value when it appears outside one — which is what the tree-walking VM
    /// does with a top-level `to can`.
    fn def_method(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let (chunk, path) = self.child_path(frame, instruction.arg)?;
        let block = self.block_of(&chunk, &path)?.clone();
        let method = self.make_function(&chunk, &path, &block);
        let name = block.name.clone();
        if let Some(pending) = self.pending_objects.last_mut() {
            pending.methods.insert(name, method);
        } else {
            // Outside an object body a method declaration binds like any other
            // fresh `set`, through the same target resolution `STORE` uses, so
            // a handler or loop turn inside a declared module writes the
            // module's durable scope rather than a transient scope that is
            // truncated when the block ends.
            self.bind(frame, &name, method);
        }
        self.advance(frame);
        Ok(())
    }

    /// `DEF_OBJECT`: starts an object body, whose instructions declare the fields
    /// and methods and then register the type.
    fn def_object(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let name = self.object_name(frame, instruction)?;
        if self.object_is_declared(&name) {
            return Err(Error::Runtime(
                format!("Object '{name}' is already declared"),
                self.span(),
            ));
        }
        let parent = if instruction.aux == NO_CONST {
            None
        } else {
            Some(self.constant_text(instruction.aux)?)
        };
        let (chunk, path) = self.child_path(frame, instruction.arg)?;
        let mut new_frame = self.frame_for(&chunk, path);
        new_frame.object_body = true;
        new_frame.pending_base = self.pending_objects.len();
        new_frame.stack_base = self.stack.len();
        // Read before the advance below, so it is the `DEF_OBJECT` instruction
        // itself the loop is looked up from.
        new_frame.loop_owner = self.loop_at(frame);
        self.pending_objects.push(ObjectPending {
            name,
            parent,
            fields: Fields::new(),
            methods: Fields::new(),
        });
        self.frames.push(new_frame);
        self.advance(frame);
        Ok(())
    }

    /// The name the object instruction declares: the one the `STORE` right after
    /// it binds.
    fn object_name(&self, frame: usize, instruction: Instruction) -> Result<String> {
        let next = self.frames[frame].ip + 1;
        if next < self.code_len(frame) {
            let chunk = self.frames[frame].chunk.clone();
            let path = self.frames[frame].path.clone();
            let block = self.block_of(&chunk, &path)?;
            let following = &block.code[next];
            if following.opcode == Opcode::Store {
                return self.constant_text(following.arg);
            }
        }
        self.child_block_name(frame, instruction.arg)
    }

    // -- might fail ---------------------------------------------------------

    /// `MIGHT_FAIL`: guards the instructions that follow it against failure.
    ///
    /// The operand names the recovery code, which the compiler emits after the
    /// region and patches into this instruction once the guarded expression has
    /// been compiled — so the target is known only here at run time, and a file
    /// naming an offset outside its own block is refused rather than trusted.
    fn push_guard(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        // A recovery offset names an instruction, and the last instruction of a
        // block is at `len - 1`, so an offset of `len` is already outside it. The
        // bound is `>=` rather than `>` because accepting `len` here would only
        // move the refusal to [`BytecodeVm::set_ip`], which clamps the target to
        // `len` and runs the guard's region to its end instead of reporting the
        // malformed file.
        if instruction.arg as usize >= self.code_len(frame) {
            return Err(Error::Runtime(
                format!(
                    "a `might fail` names recovery at {} which is outside its block's {} \
                     instructions",
                    instruction.arg,
                    self.code_len(frame)
                ),
                self.span(),
            ));
        }
        self.guards.push(Guard {
            frame,
            start: self.frames[frame].ip as u32,
            stack_base: self.stack.len(),
            loop_base: self.loops.len(),
            handler_base: self.handlers.len(),
            target: instruction.arg,
            assertions_before: self.assertions_failed,
        });
        self.advance(frame);
        Ok(())
    }

    /// A `NOP` whose operand is [`MIGHT_FAIL_END_MARKER`]: the guarded code ran
    /// to here without failing, so the guard is taken away again.
    ///
    /// The guard is popped rather than left for the next failure to meet, which
    /// is the whole point of the marker: without it a guard would outlive the
    /// expression it guarded and swallow the program's next failure too. A
    /// marker with no guard above it is a file the compiler did not write and
    /// does nothing.
    fn pop_guard(&mut self, frame: usize) {
        if self.guards.last().is_some_and(|guard| guard.frame == frame) {
            self.guards.pop();
        }
        self.advance(frame);
    }

    /// The innermost guard whose frame is still on the stack, if there is one.
    fn inner_most_guard(&self) -> Option<usize> {
        self.guards
            .iter()
            .enumerate()
            .skip(self.guard_floor)
            .rfind(|(_, guard)| guard.frame < self.frames.len())
            .map(|(index, _)| index)
    }

    /// Whether the guard at `index` is written inside the innermost handler, and
    /// so is reached before it.
    ///
    /// Both stacks are ordered innermost-last, so only their tops can be inner,
    /// and a guard is inner when it is in a deeper frame or in the same frame
    /// after the handler's `TRY`. Two regions at the same offset cannot both be
    /// innermost, so the handler wins that tie: it is the one that was there
    /// first.
    fn guard_is_inner(&self, index: usize) -> bool {
        let Some(guard) = self.guards.get(index) else {
            return false;
        };
        if self.handlers.len() <= self.handler_floor {
            return true;
        }
        match self.handlers.last() {
            Some(handler) => (guard.frame, guard.start) > (handler.frame, handler.start),
            None => true,
        }
    }

    /// Runs the innermost guard's recovery, discarding the failure.
    ///
    /// The partial operands the failing expression had pushed are dropped rather
    /// than handed to the recovery, and the guard is popped before the
    /// instruction pointer moves, so the recovery code — which is the rest of the
    /// expression, and may itself be guarded — is not charged to a guard that has
    /// already been satisfied.
    ///
    /// The value is produced by the recovery code the instruction pointer is moved
    /// to, which is a `PushConst Nothing` the compiler emitted: pushing one here
    /// as well would leave two values where the guarded expression leaves one, and
    /// the extra would be consumed by whoever reads the expression's result rather
    /// than by the expression — growing the operand stack without bound in a loop
    /// of failing guarded calls.
    fn handle_guard(&mut self, index: usize, error: &Error) -> Result<bool> {
        let Some(guard) = self.guards.get(index).copied() else {
            return Ok(false);
        };
        // A failed `expect` is a test result, not an error: the harness reads it
        // off this VM rather than off the failure a run returns, so discarding it
        // here would report a red test green. The guard does not take it, and the
        // failure is offered to a `try` outside the guard or leaves the program —
        // which is what the tree-walking VM's `might fail` does.
        //
        // Asked as a count, not as "is a result recorded?": a result recorded
        // *before* this guard was installed says nothing about the failure in
        // hand, and once one exists the yes/no form answers yes for a failure that
        // is not a test result at all — taking it would report a red test green
        // the moment a program failed an `expect` and then guarded something else.
        // Only a count that has gone up names a result this region recorded.
        if self.assertions_failed > guard.assertions_before {
            return Ok(false);
        }
        // A resource limit is the host refusing to keep going, not the guarded
        // expression going wrong: a program stopped at its step budget or its call
        // depth has not "carried on", it has been stopped, and yielding `nothing`
        // for it would report a resource error as a successful value. The guard
        // passes these on exactly as it passes a failed `expect` on, and the
        // tree-walking VM's `might fail` does the same.
        //
        // Asked as a count rather than of the failure, because the failure does
        // not say: a `RuntimeError` from the budget and a `RuntimeError` from the
        // expression are the same variant carrying a string, and telling them
        // apart by the wording made the guard's behaviour a property of how the
        // three limit messages happen to be spelled.
        if error.is_resource_limit() {
            return Ok(false);
        }
        // Every guard above this one was installed by code that has now failed,
        // so none of them is still protecting anything.
        self.guards.truncate(index);
        self.discard_frames_above(guard.frame);
        self.unwind_loops(guard.loop_base);
        self.stack.truncate(guard.stack_base);
        // A `try` written inside the guarded expression has been left along with
        // it, so its handlers go too: the region is over.
        self.handlers.truncate(guard.handler_base);
        if self.frames.is_empty() {
            return Ok(true);
        }
        self.set_ip(guard.frame, guard.target as usize);
        Ok(true)
    }

    // -- try ----------------------------------------------------------------

    /// `TRY`: installs the handlers the rest of this block runs under.
    fn push_handler(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let mut catch_kind = None;
        let catch = if instruction.arg == NO_BLOCK {
            None
        } else {
            let (chunk, path) = self.child_path(frame, instruction.arg)?;
            let catch_block = self.block_of(&chunk, &path)?;
            let catch_var = catch_block.name.clone();
            // The kind a typed handler matches is the catch block's first
            // parameter. Three answers, and the middle one is not the same as
            // the first: no parameter at all is an untyped handler, which
            // matches every failure and binds the word `error`; a parameter
            // this build does not recognise is a `.rbc` written by a build that
            // had that kind, and it matches no failure rather than every one.
            // A file that named a kind no longer in the list is a file whose
            // handler does nothing, and catching everything instead would be
            // the opposite of what it says.
            catch_kind = catch_block
                .params
                .first()
                .map(|name| FailureKind::from_name(name));
            Some(((chunk, path), catch_var))
        };
        let finally = if instruction.aux == NO_BLOCK {
            None
        } else {
            Some(self.child_path(frame, instruction.aux)?)
        };
        self.handlers.push(Handler {
            catch: catch.clone(),
            catch_var: catch
                .as_ref()
                .map(|(_, var)| var.clone())
                .unwrap_or_default(),
            catch_kind,
            finally,
            stack_base: self.frames[frame].stack_base,
            loop_base: self.loops.len(),
            frame,
            start: self.frames[frame].ip as u32,
            locals_base: self.locals.len(),
        });
        self.advance(frame);
        Ok(())
    }

    /// Runs the handlers of the innermost installed `try`, if the failure is one
    /// of them to handle, and then of the next one out, and so on.
    ///
    /// Answers whether the failure was handled. A `try` with no `catch` cannot
    /// handle one: it runs the `finally` it is owed and passes the failure on, and
    /// the search carries on from what is left — which is the tree-walking VM's
    /// `?` reaching an enclosing `try`. Only a search that runs out of handlers
    /// answers `false`, and that is the failure leaving the program.
    ///
    /// A handler body that fails itself leaves that failure in place, which is what
    /// the tree-walking VM does — the second `?` — so an error in a `catch` is not
    /// swallowed by the `try` that caught it.
    fn handle_failure(&mut self, error: &Error) -> Result<bool> {
        // Looped, because neither a handler nor a guard is obliged to handle
        // anything: a `try` with no `catch` runs its `finally` and passes the
        // failure on, so the search continues from what is left rather than the
        // failure leaving the region and the program at once. Each turn pops a
        // handler, so the search cannot run for ever — it ends when nothing is
        // left to ask.
        loop {
            // The guard is asked at the top of every turn rather than once before
            // the loop: a handler below may be asked first and pass the failure on
            // without handling it, and a guard written inside that handler is then
            // the innermost region and the one that takes it. Asking per turn is
            // also what makes the ordering right — a guard is inner exactly when it
            // is in a deeper frame, or in the same frame at a later offset than the
            // innermost handler's `TRY`, and a turn that has popped a handler has
            // changed which of those it is.
            if let Some(index) = self.inner_most_guard() {
                if self.guard_is_inner(index) && self.handle_guard(index, error)? {
                    return Ok(true);
                }
                // A guard that declined leaves the failure where it was, and the
                // search carries on from what is left rather than the failure
                // leaving the region and the program at once. Declining is not
                // the same as not being asked: a resource limit and a failed
                // `expect` are both passed on by a guard rather than taken, and
                // both belong to whatever is written *around* it — an enclosing
                // guard, a `try`, or the program. Returning here instead would
                // report a failure the enclosing `catch` was written to handle as
                // the program failing, which is what the tree-walking VM's `?`
                // does not do.
                //
                // Asking the same guard again on a later turn is harmless: a turn
                // is only reached by a handler having been popped, so the search
                // still makes progress towards its answer.
            }
            // A handler below the floor is outside the `try` whose `catch` or
            // `finally` body is running, so it must not take the body's failure
            // before that body's own cleanup finishes. Guards are not excluded
            // here: they carry their own floor, and a `might fail` written
            // around a call is the only thing that takes a failure when no
            // `try` is installed at all.
            if self.handlers.len() <= self.handler_floor {
                return Ok(false);
            }
            // The handler is the innermost frame's only when the failure happened in
            // the frame that installed it. A failure inside a call made by the
            // protected code is caught by the caller's `try` instead, which is what
            // the tree-walking VM does when `?` propagates out of a call — so the
            // frames in between are dropped first, and the call depth they charged
            // is given back so a caught failure leaves the counter balanced.
            let frame = match (0..self.frames.len())
                .rev()
                .find(|index| self.handlers.len() > self.frames[*index].handler_base)
            {
                Some(frame) => frame,
                None => return Ok(false),
            };
            self.discard_frames_above(frame);

            let handler = self.handlers.pop().expect("a handler");
            // Unwound to where the protected code started rather than to the frame
            // that raised the failure: a loop the failing statement opened is half
            // drawn and cannot be resumed, but a loop the `try` is *inside* is still
            // the one that turns next.
            self.unwind_loops(handler.loop_base);
            // Scopes the protected code opened — a `when` arm's pattern bindings
            // above all — go with the failure; a scope already open when the
            // `try` was entered is kept for the `catch`/`finally` to read.
            self.truncate_locals(handler.locals_base);
            self.stack.truncate(handler.stack_base);
            // How many handlers enclose this one, counted once it has been popped.
            // A body that raises a failure of its own and has one of *those* take
            // it is a different failure leaving the region, and that is what tells
            // the `try` with no `catch` below from stopping when it has.
            let enclosing_handlers = self.handlers.len();
            let catch_kind = handler.catch_kind;
            // The two bodies run inside this window, and what it changes is what they
            // read: a `break` in the `catch` leaves the loop the body is inside, but
            // the turn it stops has not ended until this `finally` has run, so the
            // loop's variable is still the turn's own. The enclosing value is put
            // back below, once both bodies are done. Saved and restored rather than
            // set, because a failure inside either body is handled in its own right.
            //
            // A failure in the body is not offered to a handler or guard outside
            // this `try` until both bodies finish: the `finally` is owed first,
            // and only then does the failure (or the cleanup's own) leave. Inner
            // handlers and guards written in the body sit above these floors.
            let enclosing = std::mem::replace(&mut self.handling_failure, true);
            let enclosing_handler_floor = self.handler_floor;
            let enclosing_guard_floor = self.guard_floor;
            self.handler_floor = enclosing_handlers;
            self.guard_floor = self.guards.len();
            // A typed handler that does not match is not a handler: its body
            // does not run at all, and the failure belongs to whatever is
            // written around it — the same road a `try` with no `catch` hands
            // it down, and the same road the tree-walking VM's `?` walks when a
            // typed handler declines. A kind this build does not know declines
            // every failure and not just the ones it would have matched, so the
            // name is asked whether it resolves rather than only whether it
            // matches.
            let declined = match catch_kind {
                Some(kind) => !kind.is_some_and(|kind| kind.matches(error)),
                None => false,
            };
            let bodies = if declined {
                self.run_finally(&handler)
            } else {
                match self.run_catch(&handler, error) {
                    Ok(Exit::Finished) => self.run_finally(&handler),
                    // A return out of the `catch` still owes the `finally`, and
                    // a return out of the `finally` is the one leaving. Either
                    // way the region is left with the return pending. A cleanup
                    // that leaves abruptly — `break`, `skip` or `return` — is
                    // the exit that leaves now, replacing the one the `catch`
                    // raised.
                    Ok(caught) => match self.run_finally(&handler) {
                        Ok(Exit::Finished) => Ok(caught),
                        Ok(left) => Ok(left),
                        Err(cleanup) => Err(cleanup),
                    },
                    // A failure inside the `catch` body still owes the sibling
                    // `finally`. Its own failure replaces the handler's, and an
                    // abrupt exit from it drops the handler's failure; a cleanup
                    // that finishes normally leaves the handler's failure to the
                    // enclosing handlers.
                    //
                    // The failing body leaves its frame and any `might fail`
                    // guards it installed behind on the stacks. They belonged to
                    // the `catch` body, not to the sibling `finally`, so unwind
                    // them before cleanup runs: a guard that declined the body's
                    // failure would otherwise still be above the floor and could
                    // take a failure raised by `finally`, swallowing it instead
                    // of letting it replace the catch body's failure.
                    Err(catch_failure) => {
                        self.discard_frames_above(frame);
                        self.guards.truncate(self.guard_floor);
                        self.stack.truncate(handler.stack_base);
                        match self.run_finally(&handler) {
                            Ok(Exit::Finished) => Err(catch_failure),
                            Ok(left) => Ok(left),
                            Err(cleanup) => Err(cleanup),
                        }
                    }
                }
            };
            self.handling_failure = enclosing;
            self.handler_floor = enclosing_handler_floor;
            self.guard_floor = enclosing_guard_floor;
            self.restore_deferred_bindings();
            // A failure from the `catch` or `finally` body replaces the one this
            // handler was handling, and is now offered to the enclosing handlers
            // (whose floors are back in place). Returning it here would make it
            // leave the program instead of reaching a `try` written around this
            // one.
            let bodies = match bodies {
                Ok(exit) => exit,
                Err(new_error) => {
                    return if self.handle_failure(&new_error)? {
                        Ok(true)
                    } else {
                        Err(new_error)
                    };
                }
            };
            // The `finally` is owed whether the `catch` handled the failure or not,
            // and whether or not the `catch` left the region: an abrupt exit out of a
            // `catch` body is not a failure either, and the cleanup is still owed.
            if bodies != Exit::Finished {
                // A `break`, `skip`, `give back` or `return` in the `catch` or the
                // `finally` has already told the program where to go — or taken the
                // target frame away — so the instruction pointer is not put back
                // where the region would have carried on from. See [`Exit::Left`]
                // and [`Exit::Returned`].
                return Ok(true);
            }

            // A `try` with no `catch` is not a handler. The `finally` above is owed
            // and has run, and the failure is the program's own rather than this
            // region's — an enclosing `try` written around this one catches it, which
            // is what the tree-walking VM's `?` does. Answering `true` here instead
            // would swallow it: this `try` had no `catch` to handle it, the marked
            // `NOP` that execution would carry on past is never reached, and a
            // program that had failed would run to its end reporting success.
            //
            // A body that failed and was taken by a handler *outside* this `try` is
            // the one case where the failure this region was handling is not the one
            // left over: the original is spent — the tree-walking VM drops it the
            // same way, where the failing `finally` replaces it — and the `try` that
            // took the body's is what has already said where the program goes next.
            if handler.catch.is_none() || declined {
                if self.handlers.len() < enclosing_handlers {
                    return Ok(true);
                }
                continue;
            }

            // The protected region is the instructions between `TRY` and the marked
            // `NOP` that closes it, and both handlers have run above, so execution
            // carries on *after* that `NOP` rather than at it. Resuming at it would
            // be wrong twice over: the instruction pops whatever handler is on top,
            // which for an inner `try` is the *enclosing* one — its `finally` would
            // run before the rest of its protected code and it would lose its
            // protection — and the `finally` owed here has already run. A `try` with
            // no marker to go to — a file the compiler did not write — ends the
            // block instead of resuming into whatever follows.
            if self.frames.is_empty() {
                return Ok(true);
            }
            match self.end_try_after(frame, handler.start) {
                Some(target) => self.set_ip(frame, target + 1),
                None => self.set_ip(frame, self.code_len(frame)),
            }
            return Ok(true);
        }
    }

    /// Drops every frame above `keep`, releasing the call depth they charged.
    ///
    /// Nothing is left on the operand stack for them: the failure is being
    /// handled, so the partial values a frame had built are gone rather than
    /// handed to whoever catches it — the tree-walking VM drops them with the
    /// frames when `?` leaves a call.
    fn discard_frames_above(&mut self, keep: usize) {
        // A cleanup frame this failure deletes did not finish, so the return it
        // was holding is abandoned rather than restored when its `run_finally`
        // unwinds. See [`BytecodeVm::run_finally`].
        for index in self.active_cleanups.iter().copied() {
            if index > keep && !self.aborted_cleanups.contains(&index) {
                self.aborted_cleanups.push(index);
            }
        }
        // A guard lives inside the expression it guards, so it cannot outlive the
        // frame it was installed in: everything above `keep` is going, and a
        // guard pointing into it is not a guard any more.
        if let Some(base) = self.guards.iter().position(|guard| guard.frame > keep) {
            self.guards.truncate(base);
        }
        while self.frames.len() > keep + 1 {
            let Some(mut frame) = self.frames.pop() else {
                break;
            };
            self.materialize_sra(&mut frame);
            if let Some(name) = frame.module_body.as_deref() {
                // A module body that failed publishes nothing, so the module is
                // not declared either: leaving it registered would answer a later
                // `module` of the same name with `is already declared` and a
                // later `import` of it with a module that published nothing. The
                // tree-walking VM removes it for the same reason.
                self.record_declared_module(name);
                self.declared_modules.remove(name);
                self.module_depth = self.module_depth.saturating_sub(1);
                self.importing.pop();
            }
            self.unwind_loops(frame.loop_base);
            self.handlers.truncate(frame.handler_base);
            self.truncate_locals(frame.locals_base);
            // An abandoned `object` body does not register its type — the
            // tree-walking VM registers one only after its declarations have been
            // collected, and a body dropped with its declarations half-evaluated
            // has none worth registering — so its declaration stops being
            // assembled. `truncate` to the height this frame recorded when it
            // pushed its own entry does exactly that and nothing more: the
            // declaration being dropped is the one at that index, and every entry
            // above it belongs to a frame this loop has already finished.
            //
            // Popping as well was wrong for any frame whose entry was not at index
            // zero. An `object` body reached from a `has` default — a declaration
            // inside a call the default makes, while another body is still being
            // assembled — records `pending_base` above zero, and the extra pop took
            // the *enclosing* body's declaration with it: the outer body then found
            // nothing left to register and reported
            // `Object 'A' lost its declaration before its body finished` for a
            // program the tree-walking VM runs. `truncate` needs no second pop: an
            // `object` frame on the stack always has its own entry at its base, or
            // the frame that pushed it has already been finished.
            self.pending_objects.truncate(frame.pending_base);
            if frame.is_call {
                self.call_depth = self.call_depth.saturating_sub(1);
            }
        }
        // A `map` the surviving frame started has just lost its callee, so it is
        // given up: the frame's `CALL` is no longer waiting for a list, and a
        // `try` or a `might fail` around it is about to take the failure as the
        // answer rather than as one element of a list. See [`Self::start_list_call`].
        if let Some(surviving) = self.frames.get_mut(keep) {
            surviving.pending_list_call = None;
        }
    }

    /// The `catch` body of `handler`, if it has one.
    ///
    /// A `catch` binds the failure's message to its name; the tree-walking VM
    /// binds the word `error`, so this does too rather than inventing a message
    /// the language does not produce.
    ///
    /// The scope pushed above is *the frame's*: `locals_base` points at it, so
    /// finishing the catch frame truncates it away however the body ended — it ran
    /// to the end, it failed and an outer handler took over, or a `break` left it
    /// early. Nothing pops it as well. Every path that pops a frame already
    /// truncates `locals` to that frame's base (`unwind_frame`, `finish_top_frame`,
    /// `discard_frames_above`), and a second removal took the **enclosing**
    /// frame's own scope with it: a `catch` inside a function body dropped the
    /// function's parameter scope, so every name it declared afterwards was
    /// unknown. Top-level programs did not show it, because a program's names live
    /// in globals rather than in a scope a `catch` could take.
    fn run_catch(&mut self, handler: &Handler, failure: &Error) -> Result<Exit> {
        let Some(((chunk, path), _)) = &handler.catch else {
            return Ok(Exit::Finished);
        };
        self.locals.push(CapturedScope::new());
        if !handler.catch_var.is_empty() {
            // A typed handler binds the failure itself — the record of its kind,
            // its message and where it happened — and an untyped one binds the
            // word `error`, which is what it bound before either of them existed.
            let bound = match handler.catch_kind {
                Some(_) => failure_value(failure),
                None => Value::Text("error".to_string()),
            };
            self.locals
                .last_mut()
                .expect("a scope to bind into")
                .insert(handler.catch_var.clone(), bound);
        }
        let mut catch_frame = self.frame_for(chunk, path.clone());
        catch_frame.locals_base = self.locals.len() - 1;
        catch_frame.stack_base = handler.stack_base;
        catch_frame.loop_owner = self.handler_body_loop(handler);
        self.frames.push(catch_frame);
        self.drive(self.frames.len() - 1)
    }

    /// The `finally` body of `handler`, if it has one.
    ///
    /// It runs whether or not the protected code failed: the success path runs
    /// it at the marked `NOP` that closes the region, and the failure path runs
    /// it here. Both reach the same code, by the same handler.
    fn run_finally(&mut self, handler: &Handler) -> Result<Exit> {
        let Some((chunk, path)) = &handler.finally else {
            return Ok(Exit::Finished);
        };
        // A pending return is *held* across the cleanup rather than left in
        // place while it runs: the cleanup is owed, so every statement of it
        // runs, and a return written in the cleanup itself replaces the value
        // being carried rather than being mistaken for the outer one.
        let pending_return = self.pending_return.take();
        let return_target = self.return_target.take();
        let locals_base = self.locals.len();
        let mut finally_frame = self.frame_for(chunk, path.clone());
        finally_frame.locals_base = locals_base;
        finally_frame.stack_base = handler.stack_base;
        finally_frame.loop_owner = self.handler_body_loop(handler);
        self.frames.push(finally_frame);
        let cleanup_frame = self.frames.len() - 1;
        self.active_cleanups.push(cleanup_frame);
        self.aborted_cleanups
            .retain(|index| *index != cleanup_frame);
        let outcome = self.drive(cleanup_frame);
        self.active_cleanups.retain(|index| *index != cleanup_frame);
        let aborted = match self
            .aborted_cleanups
            .iter()
            .position(|index| *index == cleanup_frame)
        {
            Some(position) => {
                self.aborted_cleanups.remove(position);
                true
            }
            None => false,
        };
        // A cleanup that fails replaces whatever was unwinding: the return that
        // sent the program through the `finally` never completed, so it must not
        // resume after an enclosing `catch` takes the failure. A cleanup that
        // leaves abruptly replaces it too, and that includes a `break`/`skip`:
        // the exit out of the loop finishes the region, so the return it
        // interrupted does not resume after the loop ends. Restoring is only
        // right when the cleanup itself finished normally and nothing newer — a
        // return written in the cleanup or in the `catch` that took its failure
        // — has already claimed the unwind.
        if matches!(outcome, Ok(Exit::Finished)) && !aborted && self.pending_return.is_none() {
            self.pending_return = pending_return;
            self.return_target = return_target;
        }
        outcome
    }

    /// The loop a `catch` or a `finally` body was written inside, looked up in the
    /// frame that installed its `try` at the `TRY` itself.
    ///
    /// The `TRY` is where the handler records the position it protects, and it is
    /// the position that answers it: a `try` written inside a loop has its
    /// handlers in a body the loop is leaving, and one written outside a loop has
    /// them in none — and where the frame holding the `try` has no loop of its own
    /// at that offset, the frame's own owner answers, so a `try` inside a `test`
    /// inside a loop still finds the loop.
    fn handler_body_loop(&self, handler: &Handler) -> Option<LoopOwner> {
        self.loop_written_at(handler.frame, handler.start)
    }

    /// The offset of the marked `NOP` that closes the `try` running in `frame`,
    /// or `None` when the block has none.
    ///
    /// Scanned forward from the `TRY` that installed `handler`, which is where
    /// the region begins: a failure inside the protected code is in the middle of
    /// the region it has to skip, and the instructions *before* the failure are
    /// part of it. Only the marked `NOP` closes a region — a filler `NOP` inside
    /// protected code is not an end, so it cannot truncate the region — while a
    /// *nested* `try` ends at its own marked `NOP` first, which is what the
    /// nesting count is for: it steps over those and finds the end of this one.
    ///
    /// Scanning from the `TRY` rather than from the current instruction is what
    /// makes a `try` that has already been passed through resolvable: a handler
    /// this search reached by skipping a `try` with no `catch` — the failure went
    /// through an inner region whose `TRY` is *behind* the instruction that
    /// failed — would otherwise stop at that region's `NOP` and resume inside
    /// the protected code of the `try` it is supposed to have left.
    fn end_try_after(&self, frame: usize, start: u32) -> Option<usize> {
        let code = block_at(&self.frames[frame].chunk, &self.frames[frame].path)?;
        let mut depth = 0usize;
        for (offset, instruction) in code.code.iter().enumerate().skip(start as usize + 1) {
            match (instruction.opcode, instruction.arg) {
                (Opcode::Try, _) => depth += 1,
                (Opcode::Nop, END_TRY_MARKER) if depth == 0 => return Some(offset),
                (Opcode::Nop, END_TRY_MARKER) => depth -= 1,
                // A filler `NOP` closes nothing, so it is stepped over like any
                // other instruction.
                _ => {}
            }
        }
        None
    }

    // -- imports ------------------------------------------------------------

    /// `IMPORT`: loads a module's declarations into the globals, then the
    /// `STORE` the file writes next binds the name.
    ///
    /// A module already loaded is not loaded again — see
    /// [`BytecodeVm::modules`] — but the name is still bound, so a second
    /// `import` of the same module says the same thing to the program as the first
    /// did. A module the program *declared* has nothing to load: what it published
    /// was bound when the declaration ran, and is copied here onto the alias's own
    /// `alias_member` names.
    ///
    /// The declarations are compiled and run here rather than evaluated from the
    /// module's syntax tree, because this VM has no evaluator — but the selection
    /// is the tree-walking VM's, so the bindings that appear are the same ones.
    fn import(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let name = self.constant_text(instruction.arg)?;
        let alias = self.constant_text(instruction.aux)?;

        // A module reaching itself through the import chain is a cycle, and
        // saying so is the difference between a clean error and a load that
        // never ends. Scanned over the chain being loaded, which is as deep as
        // the chain of module files.
        if self.importing.iter().any(|loading| loading == &name) {
            return Err(Error::Runtime(
                format!("Circular import of module '{name}'"),
                self.span(),
            ));
        }

        // A builtin namespace has no file behind it, and refusing the import
        // because of that was the whole difference between this VM and the
        // tree-walking one for `import json`.
        // A pin nothing publishes must not resolve to whichever file
        // is at `modules/<name>.rb`, so the manifest's own failure is passed on
        // rather than folded into the "cannot find" below. The resolution behind
        // it was made once for this run — see `BytecodeVm::pins`.
        let pinned = self.pins.module(&name)?;
        // A module the program declares owns its name: an import uses the
        // declaration rather than a same-named file, which is what makes a
        // bundle run the code it embedded even when a sibling `modules/`
        // directory is still present.
        let path = if self.declared_modules.contains_key(&name) {
            None
        } else {
            module_paths(&self.root, pinned.as_deref(), &name)
                .into_iter()
                // A directory is not a module: `modules/Fixture/` is where the
                // versions of `Fixture` are published, so it is skipped rather
                // than opened. The tree-walking VM skips it for the same reason
                // — see `crate::interpreter::module_file_in`.
                .find(|path| crate::vfs::is_file(path))
        };
        if path.is_none() && !stdlib::is_module(&name) && !self.declared_modules.contains_key(&name)
        {
            return Err(Error::Runtime(
                format!("Cannot find module '{name}'"),
                self.span(),
            ));
        }

        if let Some(path) = path {
            // Skipped when the module is already loaded: running it twice
            // declares its names twice, and a `constant` cannot be declared at
            // all a second time. The chain in `self.importing` is what refuses a
            // module reaching *itself*, so the re-entrance the set used to
            // prevent is already a cycle by the time it could happen.
            if !self.modules.contains_key(&name) {
                let module_package = self.pins.module_package(&name)?;
                let allowed = module_package
                    .as_ref()
                    .map(|package| package.allowed.as_slice())
                    .unwrap_or(crate::capability::Capability::ALL);
                // Reading and compiling the module's own file happens before
                // its package capability scope is entered, matching the
                // tree-walking VM: the module's declaration governs the code
                // it runs, not the loader's access to the file itself.
                let (compiled, functions, program) =
                    self.compile_module(&path, &name, self.span())?;
                let package_name = module_package
                    .as_ref()
                    .map(|package| package.package.clone())
                    .unwrap_or_else(|| name.clone());
                let _module_package_guard = crate::capability::enter_package(package_name, allowed);
                let chunk = Arc::new(compiled);
                self.record_chunk_invocation(&chunk);
                let body = crate::runtime::module_body_for(&program, &name);
                let published = parser::module_file_published_names(body);
                // A variable the export list leaves out stays inside the
                // module: its value is captured for the module's functions and
                // whatever the importer held under that name is put back.
                let mut private_variables: Vec<(String, Option<Value>, bool, bool)> = Vec::new();
                for member in parser::module_variable_names(body) {
                    if published.iter().any(|exported| exported == &member)
                        || private_variables
                            .iter()
                            .any(|(saved, _, _, _)| saved == &member)
                    {
                        continue;
                    }
                    private_variables.push((
                        member.clone(),
                        self.globals.get(&member).cloned(),
                        self.constants.contains(&member),
                        self.explicit_nothing_bindings.contains(&member),
                    ));
                }
                // Read before the module runs, because the module's own `STORE`
                // is what overwrites them. The third field is whether the
                // declaration was marked `private`, which decides whether the
                // module publishes it or only its own functions may call it.
                let saved: Vec<(String, Option<Value>, bool)> = functions
                    .iter()
                    .map(|(member, is_private)| {
                        (
                            member.clone(),
                            self.globals.get(member).cloned(),
                            *is_private,
                        )
                    })
                    .collect();
                // An import is one unit: a module that fails part way through
                // must not leave the declarations it already bound behind.
                // Every write the module makes records only the key it touched,
                // so the failing path below replays exactly those writes in
                // reverse instead of copying every table the program owns.
                self.begin_import();
                self.importing.push(name.clone());
                // A hidden variable is the module's own: remove any importer
                // binding (and constant) of that name while the module runs so
                // it cannot see or collide with it, then put it back after.
                for (member, _, was_constant, _) in &private_variables {
                    self.record_global(member);
                    crate::value::note_released_optional(self.globals.remove(member));
                    self.clear_explicit_nothing(member);
                    if *was_constant {
                        self.record_constant(member);
                        self.constants.remove(member);
                    }
                }
                // The handlers around the `import` belong to the importing
                // frame. Taking them away while the module runs makes a failure
                // inside the module reach the `import`, so it can roll back as a
                // unit; the outer handlers are put back before the failure is
                // returned and the caller's `try` catches it then.
                let handlers_before = std::mem::take(&mut self.handlers);
                let mut module_frame = self.frame_for(&chunk, Vec::new());
                module_frame.globals_only = true;
                module_frame.sra = None;
                module_frame.stack_base = self.stack.len();
                module_frame.locals_base = self.locals.len();
                self.frames.push(module_frame);
                let failure = self.drive(self.frames.len() - 1).err();
                self.importing.pop();
                if let Some(error) = failure {
                    // The module failed, so it is not loaded: leaving it in the
                    // set would answer a later import of the same name with a
                    // module that was never successfully bound. The module's
                    // frame is dropped while the outer handlers are still out of
                    // the way, then they are put back so the caller's `try` is
                    // the one that catches the failure.
                    self.discard_frames_above(frame);
                    self.handlers = handlers_before;
                    self.rollback_import();
                    return Err(error);
                }
                self.handlers = handlers_before;
                self.commit_import();
                let mut hidden = CapturedScope::new();
                for (member, previous, was_constant, was_explicit) in private_variables {
                    if let Some(value) = self.globals.get(&member).cloned() {
                        hidden.insert(member.clone(), value);
                    }
                    match previous {
                        Some(value) => {
                            crate::value::note_released_optional(
                                self.globals.insert(member.clone(), value),
                            );
                        }
                        None => {
                            crate::value::note_released_optional(self.globals.remove(&member));
                        }
                    }
                    if was_explicit {
                        self.explicit_nothing_bindings.insert(member.clone());
                    } else {
                        self.explicit_nothing_bindings.remove(&member);
                    }
                    if was_constant {
                        self.constants.insert(member);
                    } else {
                        self.constants.remove(&member);
                    }
                }
                let mut published_variables: Vec<(String, Value)> = Vec::new();
                for member in
                    parser::module_variable_names(crate::runtime::module_body_for(&program, &name))
                {
                    if !published.iter().any(|exported| exported == &member)
                        || functions.iter().any(|(declared, _)| declared == &member)
                        || published_variables
                            .iter()
                            .any(|(saved, _)| saved == &member)
                    {
                        continue;
                    }
                    if let Some(value) = self.globals.get(&member).cloned() {
                        published_variables.push((member, value));
                    }
                }
                self.publish_module_functions(
                    &name,
                    saved,
                    &published,
                    hidden,
                    published_variables,
                );
                // Recorded only once the module has compiled *and* run, so a
                // module that failed either way is not in the set: a name left
                // there by a compile failure would answer a later import of the
                // same name with a module that was never bound, binding the alias
                // to nothing rather than reporting the failure again.
                self.record_module(&name);
                self.modules.insert(name.clone(), program);
            }
        }

        // A module this program declared has no file behind it, so what it
        // published is copied here onto the `alias_member` names a call through
        // the alias resolves to — the tree-walking VM's own copy.
        if let Some(declared) = self.declared_modules.get(&name) {
            let members = declared.members.clone();
            for (member, _, value) in members {
                let qualified = qualified_member(&alias, &member);
                self.publish_name(qualified.clone());
                self.set_global(qualified, value);
            }
        }

        // The alias is a name for the module, so a call written through it
        // reaches the same function the unaliased name does. The module's own
        // name names it too, which is what leaves `json.stringify` working after
        // `import json as J`.
        self.set_module_alias(alias.clone(), name.clone());
        if !self.module_aliases.contains_key(&name) {
            self.set_module_alias(name.clone(), name.clone());
        }

        // The module's *own* name is a name of the program as well, so an
        // unbound one is bound to `nothing` — which is what makes `say MathUtils`
        // read a module rather than fail on an unknown variable. The tree-walking
        // VM binds it under the same guard.
        if self.get_var(&name).is_none() {
            self.set_global(name.clone(), Value::Nothing());
        }

        self.advance(frame);
        // `IMPORT` is followed by a `STORE` that binds the name the import
        // resolved, and an import does not take over a name the program already
        // holds: a name the program bound is the program's. So a name that is
        // already bound is left alone and the `STORE` is stepped over rather than
        // run — writing it back would work for a `set`, but a `constant` refuses
        // the write, so `constant M to 5` then `import MathUtils as M` would
        // fault here and not on the tree-walking VM. An unbound name is pushed as
        // `nothing`, which is what the `STORE` binds.
        let follows = matches!(
            self.instruction_at(frame, self.frames[frame].ip).ok().flatten(),
            Some(next) if next.opcode == Opcode::Store
        );
        if self.get_var(&alias).is_none() {
            if follows {
                self.pending_import_placeholder = Some(alias.clone());
            }
            self.push(Value::Nothing());
        } else if follows {
            self.advance(frame);
        }
        Ok(())
    }

    /// Whether `module` marked `member` a `private` declaration.
    ///
    /// An imported module file keeps the declaration it was parsed from in
    /// `modules`, so the visibility a member was written with is read back
    /// from there; the tree-walking VM reads the same record.
    fn member_is_private(&self, module: &str, member: &str) -> bool {
        let Some(program) = self.modules.get(module) else {
            return false;
        };
        crate::parser::module_private_names(crate::runtime::module_body_for(program, module))
            .iter()
            .any(|private| private == member)
    }

    /// Whether `name` names a module this program built: a module file it
    /// imported, or a `module … end` it declared.
    ///
    /// The half of "is this a namespace" the program's own declarations answer,
    /// and what tells a module the program wrote apart from one
    /// [`crate::stdlib::is_module`] lists. The two are kept apart so the stdlib's
    /// member table does not refuse members a program just published; where they
    /// meet is [`crate::stdlib::dotted_call_reaches`].
    fn is_declared_module(&self, name: &str) -> bool {
        self.modules.contains_key(name) || self.declared_modules.contains_key(name)
    }

    /// `MODULE`: runs a `module NAME ... end` declaration's body block.
    ///
    /// The body runs in a scope and a frame of its own, so a `set` inside a
    /// module binds in the module's scope rather than becoming a global of the
    /// program that declared it — the boundary `module ... end` exists to draw.
    /// What the module publishes is bound back as `Name.member` when the body
    /// finishes; see [`BytecodeVm::finish_module`].
    ///
    /// Everything refused here is refused before the body runs, which is where
    /// the tree-walking VM refuses it: a second declaration of the same name, and
    /// an `export` of a name the declaration does not define.
    fn module(&mut self, instruction: Instruction, frame: usize) -> Result<()> {
        let (chunk, path) = self.child_path(frame, instruction.arg)?;
        // The block's own name is the module's, as a test block's name is the
        // test's — so a `MODULE` needs one operand, and a file that names a
        // block which is not there is reported rather than read.
        let name = self.block_of(&chunk, &path)?.name.clone();
        if self.declared_modules.contains_key(&name) {
            return Err(Error::Runtime(
                format!("Module '{name}' is already declared"),
                self.span(),
            ));
        }

        let exports = self.module_exports(&chunk, &path, &name)?;
        let module_package = self.pins.declared_module_package(&name)?;

        // Registered before the body runs, so an `import` of this module from
        // inside its own body is a circular import rather than a second
        // declaration or a miss.
        self.declared_modules
            .insert(name.clone(), DeclaredModule::default());
        self.importing.push(name.clone());

        self.locals.push(CapturedScope::new());
        self.module_depth += 1;
        let mut module_frame = self.frame_for(&chunk, path);
        module_frame.stack_base = self.stack.len();
        // The scope pushed above is the frame's, so leaving it is what taking the
        // module's scope away is — the same arrangement a `catch` body's bound
        // name uses.
        module_frame.locals_base -= 1;
        module_frame.durable_scope = Some(self.locals.len() - 1);
        module_frame.module_body = Some(name.clone());
        module_frame.module_exports = exports;
        if let Some(package) = module_package {
            module_frame.package_guard = Some(crate::capability::enter_package(
                package.package,
                package.allowed,
            ));
        }
        // The loop the declaration is written inside, read before the advance
        // below so it is the `MODULE` instruction itself the loop is looked up
        // from. A module body runs where it is written, so it is inside that
        // loop exactly as an `object` body is, and a `break` or a `skip` in it
        // names it — the same shape as [`Self::def_object`]. A call frame
        // records no loop, which is what leaves a module declared inside a
        // function body a `break` in no loop, as the tree-walking VM has it.
        module_frame.loop_owner = self.loop_at(frame);
        self.frames.push(module_frame);
        self.advance(frame);
        Ok(())
    }

    /// The names the declaration whose body is `path` publishes, read from the
    /// run of `EXPORT`s the body block opens with.
    ///
    /// An `EXPORT` naming a name the declaration does not define carries the
    /// reserved `NO_CONST` in its second operand, and is refused here rather than
    /// published: the tree-walking VM reports the same fault, with the same
    /// wording, before the body runs.
    fn module_exports(&self, chunk: &Chunk, path: &[u32], name: &str) -> Result<Vec<String>> {
        let block = self.block_of(chunk, path)?;
        let mut exports = Vec::new();
        for instruction in &block.code {
            if instruction.opcode != Opcode::Export {
                break;
            }
            if instruction.aux == NO_CONST {
                let published = self.constant_of(chunk, instruction.arg)?;
                return Err(Error::Runtime(
                    format!("Module '{name}' exports '{published}', which it does not define"),
                    self.span(),
                ));
            }
            exports.push(self.constant_of(chunk, instruction.arg)?);
        }
        Ok(exports)
    }

    /// The text constant at `index` of `chunk`, which a caller already holds the
    /// chunk for.
    fn constant_of(&self, chunk: &Chunk, index: u32) -> Result<String> {
        match chunk.constants.get(index as usize) {
            Some(Constant::Text(text)) => Ok(text.clone()),
            Some(other) => Err(Error::Runtime(
                format!("bytecode expects a name at constant {index}, found {other}"),
                self.span(),
            )),
            None => Err(Error::Runtime(
                format!(
                    "bytecode names constant {index}, and the pool holds {}",
                    chunk.constants.len()
                ),
                self.span(),
            )),
        }
    }

    /// Publishes what a finished module body bound.
    ///
    /// Read while the module's own scope is still live, so a member that is not
    /// bound is not published — which is what stops a module offering a function
    /// whose declaration failed. The tree-walking VM reads the same scope at the
    /// same point; see [`crate::interpreter::Vm::declare_module`].
    fn finish_module(&mut self, frame: &Frame) {
        let Some(name) = frame.module_body.clone() else {
            return;
        };
        // Every binding the module body made, functions and hidden variables
        // alike: a member calling a sibling by its bare name has to find it,
        // and a member reading a variable declared later must see it exactly
        // as the tree-walking VM and a module file function do. A private
        // helper is captured here and never published, so it stays the
        // module's own.
        let module_scope = Arc::new(self.locals.last().cloned().unwrap_or_default());
        let mut members = Vec::new();
        for member in &frame.module_exports {
            let Some(value) = self.declare_member(member) else {
                continue;
            };
            let value = crate::value::attach_module_scope(value, &module_scope);
            let qualified = qualified_member(&name, member);
            self.publish_name(qualified.clone());
            self.set_global(qualified.clone(), value.clone());
            members.push((member.clone(), qualified, value));
        }
        self.record_declared_module(&name);
        self.declared_modules
            .insert(name.clone(), DeclaredModule { members });
        if !self.module_aliases.contains_key(&name) {
            self.set_module_alias(name.clone(), name.clone());
        }
    }

    /// The value a name a module body declares is bound to, or `None` when it
    /// declares nothing of that name — an `export` of a name the module does not
    /// define is what notices the absence, not this.
    fn declare_member(&mut self, name: &str) -> Option<Value> {
        let index = self
            .locals
            .iter()
            .rposition(|scope| scope.contains_key(name))?;
        self.locals[index].get(name).cloned()
    }

    /// Moves a module file's functions onto the `module_function` names a call
    /// through the module resolves to.
    ///
    /// A module declares `to circle_area`, and a `globals_only` frame binds that
    /// under the bare name `circle_area` — a name the importing program would
    /// then read as its own. The tree-walking VM publishes those under
    /// `MathUtils_circle_area` from inside a scope of the module's own; here the
    /// same move is made afterwards, and whatever the program held under the bare
    /// name is put back, because an import does not take over a name the program
    /// already holds.
    ///
    /// Only functions are moved. A module's `set` and `constant` are bound under
    /// their own names on purpose: that is how an importing program reads a
    /// module's `PI`.
    ///
    /// `saved` is each member's value in the importing program from before the
    /// module ran, taken by the caller because this is the point where what the
    /// module bound is still readable.
    fn publish_module_functions(
        &mut self,
        name: &str,
        saved: Vec<(String, Option<Value>, bool)>,
        published: &[String],
        private_variables: CapturedScope,
        published_variables: Vec<(String, Value)>,
    ) {
        // Every function the module bound is taken out of the importing
        // program's globals, and whatever it held under that bare name is put
        // back: a `to` inside a module is never a name of the program that
        // imported it.
        let mut functions: Vec<(String, Value, bool)> = Vec::new();
        for (member, previous, is_private) in saved {
            self.record_global(&member);
            let Some(value) = self.globals.remove(&member) else {
                continue;
            };
            if let Some(previous) = previous {
                self.set_global(member.clone(), previous);
            }
            functions.push((member, value, is_private));
        }
        if functions.is_empty() && published_variables.is_empty() {
            return;
        }
        // The module's hidden variables, exported variables and every function
        // it declared form the module scope each function and container
        // carries. The map holds raw values and is shared through an Arc, so a
        // sibling returned from a function or passed as a callback keeps its
        // module environment without forming a reference cycle.
        let mut module_scope = private_variables;
        for (member, value, _) in &functions {
            if value
                .kind_ref()
                .is_some_and(|kind| matches!(kind, ValueKind::Function(_)))
            {
                module_scope.insert(member.clone(), value.clone());
            }
        }
        for (member, value) in &published_variables {
            module_scope.insert(member.clone(), value.clone());
        }
        let module_scope = Arc::new(module_scope);
        for (member, value) in published_variables {
            let value = crate::value::attach_module_scope(value, &module_scope);
            self.set_global(member, value);
        }
        for (member, value, is_private) in functions {
            let value = crate::value::attach_module_scope(value, &module_scope);
            // A `private` declaration stays in the module: it is not published
            // under a qualified name, so no importer reaches it. A public one
            // left out of an explicit `export` list stays inside as well.
            if is_private || !published.iter().any(|exported| exported == &member) {
                continue;
            }
            let qualified = qualified_member(name, &member);
            self.publish_name(qualified.clone());
            self.set_global(qualified.clone(), value);
        }
    }

    /// Compiles a module down to the declarations its top level holds, and the
    /// names of the functions among them.
    ///
    /// The `set` and `constant` statements are compiled because both are bindings
    /// the importing program reads: a module that declares `constant PI` and one
    /// that declares `set PI` bind the same name, and dropping the first leaves
    /// the name resolving to whatever else was already bound — for `PI` that is
    /// the builtin's, so `import` followed by `say PI` printed the builtin's
    /// value on this VM and the module's on the tree-walking one.
    ///
    /// The `to` functions are compiled for the same reason: a call written
    /// `MathUtils.circle_area(5)` resolves to `MathUtils_circle_area`, which
    /// exists on the tree-walking VM and did not here.
    ///
    /// `path` arrives rooted — joined to [`BytecodeVm::root`] by
    /// [`module_paths`] — and is read through [`crate::vfs`] rather than
    /// `std::fs`, for the reason [`crate::runtime::module_program`] gives: on
    /// `wasm32-unknown-unknown` a module is a file in the same in-memory
    /// filesystem `files.write` writes to, so a program that writes a module and
    /// then imports it has to work here too. A `std::fs` read compiled, passed
    /// every native test, and failed on that target with an `Io` error naming a
    /// file the program could plainly see.
    fn compile_module(
        &self,
        path: &str,
        name: &str,
        span: crate::Span,
    ) -> Result<(Chunk, Vec<ModuleFunction>, Arc<Program>)> {
        // An `import` reads a file on the program's behalf, so it needs the
        // read capability here exactly as it does on the tree-walking VM.
        crate::capability::check_read(path, span)?;
        let source = crate::vfs::read_to_string(path)
            .map_err(|e| Error::Io(format!("Cannot load module '{path}': {e}")))?;
        let tokens = Lexer::tokenize(&source)?;
        let ast = parser::parse(tokens)?;
        if let Some(message) = crate::runtime::module_declaration_error(&ast, name) {
            return Err(Error::Runtime(message, span));
        }
        let body = crate::runtime::module_body_for(&ast, name);
        if let Some(message) = parser::module_export_error(name, body) {
            return Err(Error::Runtime(message, span));
        }
        let functions: Vec<ModuleFunction> = body
            .iter()
            .filter_map(|stmt| match &stmt.statement {
                Statement::Function {
                    name, visibility, ..
                }
                | Statement::AsyncFunction {
                    name, visibility, ..
                } => Some((name.clone(), !visibility.is_public())),
                _ => None,
            })
            .collect();
        let program = Program {
            annotations: Vec::new(),
            statements: body
                .iter()
                .filter(|stmt| {
                    matches!(
                        stmt.statement,
                        Statement::Set { .. }
                            | Statement::SetMultiple { .. }
                            | Statement::Constant { .. }
                            | Statement::Function { .. }
                            | Statement::AsyncFunction { .. }
                    )
                })
                .cloned()
                .collect(),
        };
        let compiled = crate::bytecode::compile_program(&program)?;
        Ok((compiled, functions, Arc::new(ast)))
    }
}

/// One `to` declaration a module file made: its name, and whether it was
/// marked `private`.
///
/// The visibility travels beside the name because the loader has to take the
/// declaration out of the importing program's globals either way, and only a
/// public one is put back under its qualified name.
type ModuleFunction = (String, bool);

/// The three limits a program runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_steps: usize,
    pub max_iterations: usize,
    pub max_call_depth: usize,
}

/// The limits this build enforces, which are the tree-walking VM's: one program
/// runs under one budget whichever VM executes it.
pub fn limits() -> Limits {
    Limits {
        max_steps: resolve_max_steps(),
        max_iterations: crate::interpreter::resolve_max_iterations(),
        max_call_depth: resolve_max_call_depth(),
    }
}

impl Default for Limits {
    fn default() -> Self {
        limits()
    }
}

/// Runs `chunk` and returns what `main` produced.
///
/// This is the one-shot entry point, like [`crate::run_source`], so it starts
/// from the documented logging defaults. The configuration is thread-local and
/// would otherwise survive from an earlier `rb vm` run in the same thread: a
/// program would inherit the previous program's threshold, destination and
/// timestamp mode. [`BytecodeVm::run`] does not reset, because the REPL reuses
/// one VM across inputs and a logging call in one line must be visible to the
/// next.
pub fn run(chunk: &Chunk) -> Result<Value> {
    crate::logging::reset();
    BytecodeVm::new().run(chunk)
}

/// Whether buffered `say` lines fit the program output limit enforced by
/// [`BytecodeVm::charge_output`].
///
/// The whole-program native path produces its output without a VM instance, so
/// it checks the same [`crate::parallel::charge_output_budget`] budget before
/// replaying those lines through [`crate::wasm::emit`]. A run that does not fit
/// falls back to the tiered bytecode VM, which reports the exact output-limit
/// diagnostic with its source span.
pub(crate) fn buffered_output_within_limit(lines: &[String]) -> bool {
    let limit = crate::wasm::MAX_OUTPUT_BYTES;
    let mut output_bytes = 0usize;
    let mut output_full = false;
    lines.iter().all(|line| {
        crate::parallel::charge_output_budget(
            &mut output_bytes,
            &mut output_full,
            line.len().saturating_add(1),
            limit,
        )
    })
}

/// The limits, re-exported from the tree-walking VM so a caller does not have to
/// know which VM declares them.
pub const DEFAULT_MAX_CALL_DEPTH: usize = MAX_CALL_DEPTH;
/// See [`DEFAULT_MAX_CALL_DEPTH`].
pub const DEFAULT_MAX_ITERATIONS: usize = MAX_ITERATIONS;
/// See [`DEFAULT_MAX_CALL_DEPTH`].
pub const DEFAULT_MAX_STEPS: usize = MAX_STEPS;

#[cfg(test)]
mod buffered_output_limit_tests {
    use super::*;

    #[test]
    fn edge_buffered_output_limit_accepts_exact_fit_and_refuses_overflow() {
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let exact = "x".repeat(limit - 1);
        assert!(
            buffered_output_within_limit(std::slice::from_ref(&exact)),
            "one line of limit - 1 bytes plus its newline must fit"
        );
        assert!(
            !buffered_output_within_limit(&[exact.clone(), String::from("y")]),
            "a second line after an exact fit must overflow the output budget"
        );
        assert!(
            !buffered_output_within_limit(&["x".repeat(limit)]),
            "a line whose bytes plus newline exceed the limit must be refused"
        );
    }
}

#[cfg(test)]
mod globals_only_loop_tests {
    use super::*;

    /// A file module runs in a `globals_only` frame. Its loop variable is still
    /// per-turn, so a `set` of that variable must land in the turn's scope
    /// rather than in the globals the loop's own reads look past.
    #[test]
    fn a_globals_only_loop_variable_write_stays_in_the_turn_scope() {
        let chunk = crate::bytecode::compile_source(
            "set seen to nothing\nfor each i in [1, 2]\n    set i to i + 10\n    set seen to i\nend\n",
        )
        .expect("source should compile");
        let chunk = Arc::new(chunk);
        let mut vm = BytecodeVm::new();
        let mut frame = vm.frame_for(&chunk, Vec::new());
        frame.globals_only = true;
        vm.frames.push(frame);
        vm.drive(0).expect("the program should run");

        assert_eq!(
            vm.globals.get("seen"),
            Some(&Value::Number(12.0)),
            "the last turn must add 10 to its own loop variable"
        );
        assert!(
            !vm.globals.contains_key("i"),
            "the loop variable must not leak into the globals"
        );
    }

    /// A closure declared in a `globals_only` loop captures that turn's loop
    /// variable, so the closures from two different turns keep their own values.
    /// This is the module-file branch of the capture path, where the turn scope
    /// is a local even though the frame writes through to the globals.
    #[test]
    fn a_globals_only_loop_closure_captures_the_turn() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source(
            "set first to nothing\nset second to nothing\nfor each i in [1, 2]\n    if i is 1 then\n        set first to to () give back i end\n    else\n        set second to to () give back i end\n    end\nend\nset out to [first(), second()]\n",
        )
        .expect("source should compile");
            let chunk = Arc::new(chunk);
            let mut vm = BytecodeVm::new();
            let mut frame = vm.frame_for(&chunk, Vec::new());
            frame.globals_only = true;
            vm.frames.push(frame);
            vm.drive(0).expect("the program should run");

            assert_eq!(
                vm.globals.get("out"),
                Some(&Value::list(vec![Value::Number(1.0), Value::Number(2.0)])),
                "each turn's closure must keep its own loop variable"
            );
        }
        crate::value::collect_cycles();
    }

    /// A body-local `set` in a `globals_only` loop stays in that turn's scope:
    /// a closure declared in the turn captures it, and it never leaks into the
    /// globals the module file writes through to.
    #[test]
    fn a_globals_only_body_local_set_stays_in_the_turn_scope() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source(
                "set fs to []\n\
             for each i in [1, 2]\n\
                 set x to i * 10\n\
                 set fs to push(fs, to () give back x end)\n\
             end\n\
             set out to []\n\
             for each f in fs\n\
                 set out to push(out, f())\n\
             end\n",
            )
            .expect("source should compile");
            let chunk = Arc::new(chunk);
            let mut vm = BytecodeVm::new();
            let mut frame = vm.frame_for(&chunk, Vec::new());
            frame.globals_only = true;
            vm.frames.push(frame);
            vm.drive(0).expect("the program should run");

            assert_eq!(
                vm.globals.get("out"),
                Some(&Value::list(vec![Value::Number(10.0), Value::Number(20.0)])),
                "each turn's closure must capture that turn's body-local set"
            );
            assert!(
                !vm.globals.contains_key("x"),
                "a body-local set must not leak into the module's globals"
            );
        }
        crate::value::collect_cycles();
    }

    /// A failed multiple assignment in a `globals_only` loop rolls its first,
    /// successful body-local store back out of the turn scope: the later
    /// constant target refuses the statement as a whole.
    #[test]
    fn a_globals_only_multiple_assignment_rolls_back_a_body_local_target() {
        let chunk = crate::bytecode::compile_source(
            "constant LIMIT to 1\n\
             set outcome to \"\"\n\
             for each i in [1]\n\
                 try\n\
                     set LIMIT, x to 2, i * 10\n\
                 catch error\n\
                     set outcome to outcome + \"refused;\"\n\
                 end\n\
                 try\n\
                     set peek to x\n\
                     set outcome to outcome + \"leaked\"\n\
                 catch error\n\
                     set outcome to outcome + \"absent\"\n\
                 end\n\
             end\n",
        )
        .expect("source should compile");
        let chunk = Arc::new(chunk);
        let mut vm = BytecodeVm::new();
        let mut frame = vm.frame_for(&chunk, Vec::new());
        frame.globals_only = true;
        vm.frames.push(frame);
        vm.drive(0).expect("the program should run");

        assert_eq!(
            vm.globals.get("outcome"),
            Some(&Value::Text("refused;absent".to_string())),
            "a failed multiple assignment must roll back its body-local target"
        );
        assert!(
            !vm.globals.contains_key("x"),
            "the rolled-back body-local must not leak into the module's globals"
        );
    }

    /// A `core` VM may define a name that only `full` binds as a builtin, such
    /// as `csv_parse`. That name belongs to the program, so handing session
    /// bindings to the other engine must not filter it out as if it were a
    /// builtin the VM had installed itself.
    #[test]
    fn core_user_bindings_keep_a_name_that_full_treats_as_a_builtin() {
        let chunk = crate::bytecode::compile_source("set csv_parse to \"user\"\n")
            .expect("the program should compile");
        let mut vm = BytecodeVm::new_in_with_profile(
            std::path::Path::new("."),
            crate::stdlib::StdlibProfile::Core,
        );
        vm.run(&chunk)
            .expect("a program may bind a name that only full treats as a builtin");

        let bindings = vm.user_bindings();
        assert!(
            bindings.iter().any(|(name, _)| name == "csv_parse"),
            "core must hand the program's own csv_parse to the other engine: {bindings:?}"
        );
    }
}

#[cfg(test)]
mod cycle_collector_tests {
    use super::*;
    use crate::intrusive::Shared;

    /// A record whose `self` field holds a closure that captures the record
    /// again: the same leak the tree-walker test builds, in bytecode's terms.
    fn self_cycle_record() -> (Value, crate::intrusive::SharedWeak<Fields>) {
        let record = Value::record(Fields::new());
        let watch = Shared::downgrade(match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        });

        let mut captured = CapturedScope::new();
        captured.insert("record".to_string(), record.clone());
        let body = Arc::new(Vec::<parser::Stmt>::new());
        let closure = Value::Function(Box::new(FunctionValue::new(
            "self_cycle".to_string(),
            Vec::new(),
            FunctionBody::Statements(body),
            Arc::new(vec![captured]),
        )));
        let fields = match record.kind_ref() {
            Some(ValueKind::Record(fields)) => Shared::as_ptr(fields) as *mut Fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        };
        // SAFETY: the test is single-threaded and the map is not borrowed across
        // the call. Writing through the owned map closes the cycle on the node
        // the closure captured; `set_field` would copy the map and leave the
        // closure pointing at the pre-copy node.
        unsafe {
            (*fields).insert("self".to_string(), closure);
        }

        (record, watch)
    }

    #[test]
    fn edge_a_cycle_released_by_a_frame_slot_is_collected_at_run_end() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = BytecodeVm::new();

        // A frame slot above the base is the only outside handle. `run` drops
        // the stale slot before it executes anything; that release must mark a
        // candidate so the end-of-run pass reclaims the cycle.
        vm.locals.push(CapturedScope::new());
        vm.locals
            .last_mut()
            .expect("a slot to bind into")
            .insert("local".to_string(), record);

        let chunk =
            crate::bytecode::compile_source("say \"done\"\n").expect("source should compile");
        vm.run(&chunk).expect("the program should run");

        assert!(
            watch.upgrade().is_none(),
            "the bytecode end-of-run pass must reclaim a cycle whose last handle was a frame slot"
        );
    }

    #[test]
    fn a_run_reclaims_a_cycle_after_its_binding_is_reassigned() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = BytecodeVm::new();
        vm.seed_binding("leaked", record);

        // The `say` is a non-store instruction, so the previous binding the
        // store kept for rollback is released before collection runs.
        let chunk = crate::bytecode::compile_source("set leaked to nothing\nsay \"done\"\n")
            .expect("source should compile");
        vm.run(&chunk).expect("the program should run");

        assert!(
            watch.upgrade().is_none(),
            "the bytecode VM's end-of-run collection must free a cycle whose only binding was reassigned"
        );
    }

    #[test]
    fn edge_a_dropped_cycle_is_collected_mid_run_by_the_instruction_cadence() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = BytecodeVm::new();
        vm.seed_binding("box", record);

        // The first statement drops the cycle's only outside binding; the rest
        // are trivial statements that carry the run past the mid-run cadence.
        // Stepping the instruction loop by hand keeps control between
        // instructions, so a collection observed here happens *during* the run,
        // not in the end-of-run pass that wraps it.
        let mut source = String::from("set box to nothing\nset n to 0\n");
        for _ in 0..crate::value::CYCLE_COLLECTION_INTERVAL {
            source.push_str("set n to n + 1\n");
        }
        let chunk = crate::bytecode::compile_source(&source).expect("source should compile");
        let chunk = Arc::new(chunk);

        let mut collected_mid_run = false;
        let mut rounds = 0;
        // A concurrent pass on another test thread may have taken the shared
        // candidate flag and still be collecting; continue stepping fresh
        // frames of the same program (still never entering the end-of-run pass)
        // until the collection is observable.
        while !collected_mid_run && rounds < 16 {
            rounds += 1;
            let frame = vm.frame_for(&chunk, Vec::new());
            vm.frames.push(frame);
            while !vm.frames.is_empty() {
                if vm.top_finished() {
                    vm.unwind_frame().expect("the frame should unwind");
                    continue;
                }
                vm.step().expect("the instruction should run");
                if watch.strong_count() == 0 {
                    collected_mid_run = true;
                    break;
                }
            }
        }

        assert!(
            collected_mid_run,
            "a cycle dropped inside a run must be reclaimed by the mid-run cadence, not only at return"
        );
    }
}

#[cfg(test)]
mod sra_store_target_tests {
    use super::*;

    /// A scalar-replaced candidate is only activated when its skipped `STORE`
    /// resolves to a global. When runtime `store_target` resolves to a local
    /// (here a module scope is live, so a non-`globals_only` frame binds into
    /// the innermost module scope instead of the globals), the literal must be
    /// materialized into that local and stay inactive rather than leaking a
    /// record into globals at frame end.
    #[test]
    fn edge_sra_materializes_into_a_local_store_target_and_stays_inactive() {
        let chunk =
            crate::bytecode::compile_source("set p to {x: 1}\nsay p.x\n").expect("source compiles");
        let chunk = Arc::new(chunk);
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let mut frame = vm.frame_for(&chunk, Vec::new());
        assert!(
            frame.sra.is_some(),
            "the main block must start with a scalar replacement plan"
        );
        // Enter a module scope after the frame was created, so its `STORE`
        // resolves to the module-local scope at runtime.
        vm.module_depth = 1;
        vm.locals.push(CapturedScope::new());
        frame.locals_base = vm.locals.len();
        vm.frames.push(frame);
        vm.drive(0).expect("the program should run");

        assert_eq!(vm.take_output(), vec!["1".to_string()]);
        assert!(
            !vm.globals.contains_key("p"),
            "a skipped STORE that resolves to a local must not publish to globals"
        );
        let local = vm
            .locals
            .last()
            .and_then(|scope| scope.get("p"))
            .expect("the record must materialize into its resolved local target");
        assert!(
            matches!(local.kind(), ValueKind::Record(_)),
            "the local target must hold the materialized record, got {:?}",
            local.kind()
        );
    }
}

#[cfg(test)]
mod failing_handler_stack_tests {
    use super::*;

    /// A failing `catch` body leaves the operand it was building behind. The
    /// sibling `finally` runs with the handler's own base, so those operands
    /// must be gone before it starts: they belong to the body that failed, not
    /// to the cleanup, and a cleanup that fails must not carry them out of the
    /// region as if they were its own.
    #[test]
    fn edge_a_failing_catch_body_leaves_no_operand_for_the_finally() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source(
                "to boom()\n    give back 1 / 0\nend\n\
             try\n    set bad to 1 + \"one\"\n\
             catch error\n    set also to 1 + boom()\n\
             finally\n    set boom to 1 / 0\nend\n",
            )
            .expect("source should compile");
            let mut vm = BytecodeVm::new();
            vm.set_echo(false);
            vm.run(&chunk)
                .expect_err("the cleanup fails and nothing catches it");
            assert!(
                vm.stack.is_empty(),
                "the failing catch body's operand must not survive into the finally: {:?}",
                vm.stack
            );
        }
        crate::value::collect_cycles();
    }
}

#[cfg(test)]
mod set_property_stack_tests {
    use super::*;

    #[test]
    fn edge_set_property_balances_operand_stack() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = Arc::new(
                crate::bytecode::compile_source(
                    "set r to {f: 0}\n\
                 set n to 0\n\
                 while n is less than 200\n\
                     set r.f to n\n\
                     set n to n + 1\n\
                 end\n\
                 say r.f\n",
                )
                .expect("source should compile"),
            );
            let mut vm = BytecodeVm::new();
            vm.set_echo(false);
            let frame = vm.frame_for(&chunk, Vec::new());
            vm.frames.push(frame);
            let mut max_depth = 0usize;
            while !vm.frames.is_empty() {
                if vm.top_finished() {
                    vm.unwind_frame().expect("the frame should unwind");
                    continue;
                }
                vm.step().expect("the instruction should run");
                max_depth = max_depth.max(vm.stack.len());
            }
            assert!(
                max_depth <= 8,
                "a loop of field writes must not grow the operand stack; peaked at {max_depth}"
            );
            assert!(
                vm.stack.is_empty(),
                "a balanced field write must leave no operand behind: {:?}",
                vm.stack
            );
            assert_eq!(
                vm.take_output(),
                vec!["199".to_string()],
                "the loop must have performed every field write"
            );
        }
        crate::value::collect_cycles();
    }
}

#[cfg(test)]
mod osr_restore_tests {
    use super::*;

    #[test]
    fn edge_restore_osr_loop_iterations_recreates_missing_entry() {
        let chunk = Arc::new(
            crate::bytecode::compile_source(
                "set n to 0\nwhile n is less than 1\n    set n to n + 1\nend\nsay n\n",
            )
            .expect("source should compile"),
        );
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let frame = vm.frame_for(&chunk, Vec::new());
        vm.frames.push(frame);
        let site = vm.frames[0]
            .sites
            .iter()
            .find(|site| !site.iterator)
            .copied()
            .expect("the while loop must have a loop site");
        assert!(vm.loops.is_empty());
        vm.restore_osr_loop_iterations(0, vec![(site.top, 3)])
            .expect("a missing nested loop entry with a non-zero count must be recreated");
        assert_eq!(vm.loops.len(), 1);
        assert_eq!(vm.loops[0].frame, 0);
        assert_eq!(vm.loops[0].top, site.top);
        assert_eq!(vm.loops[0].iterations, 3);

        let error = vm
            .restore_osr_loop_iterations(0, vec![(9999, 2)])
            .expect_err("an unmatched non-zero count must be rejected");
        assert!(matches!(error, Error::Runtime(_, _)), "{error:?}");

        let error = vm
            .restore_osr_loop_iterations(0, vec![(site.top, 9), (9999, 2)])
            .expect_err("any unmatched non-zero count must reject the whole restore");
        assert!(matches!(error, Error::Runtime(_, _)), "{error:?}");
        assert_eq!(
            vm.loops[0].iterations, 3,
            "a rejected restore must not partially apply earlier iteration counts"
        );
    }

    #[test]
    fn edge_osr_error_preserves_native_bindings_and_constants() {
        let chunk = Arc::new(
            crate::bytecode::compile_source(
                "set i to 0\n\
                 set total to 0\n\
                 constant LIMIT to 20\n\
                 while i is less than LIMIT\n\
                     set i to i + 1\n\
                     set total to total + 1\n\
                     if i is equal to 2 then\n\
                         constant FIXED to 7\n\
                     end\n\
                     if i is equal to 4 then\n\
                         set LIMIT to 99\n\
                     end\n\
                 end\n",
            )
            .expect("source should compile"),
        );
        let mut vm = BytecodeVm::with_hot_loop_threshold(1);
        vm.set_echo(false);
        vm.set_osr_enabled(true);
        let error = vm
            .run(&chunk)
            .expect_err("the native constant assignment must fail");
        assert!(
            error
                .to_string()
                .contains("Cannot assign to constant 'LIMIT'"),
            "the native runtime error must keep its baseline message: {error}"
        );
        assert!(
            vm.osr_entries() >= 1,
            "the hot loop must enter native OSR before the runtime error"
        );
        assert_eq!(
            vm.osr_bailouts(),
            0,
            "a native runtime error must not be recorded as a deopt bailout"
        );
        assert_eq!(
            vm.get_var("i"),
            Some(Value::Number(4.0)),
            "the increment mutated natively before the error must survive"
        );
        assert_eq!(
            vm.get_var("total"),
            Some(Value::Number(4.0)),
            "the total mutated natively before the error must survive"
        );
        assert_eq!(
            vm.get_var("FIXED"),
            Some(Value::Number(7.0)),
            "a constant declared natively before the error must survive"
        );
        assert!(
            vm.constants.contains("FIXED"),
            "a constant declared natively before the error must remain constant"
        );
    }
}

#[cfg(test)]
mod explicit_limits_tests {
    use super::*;

    #[test]
    fn edge_with_limits_and_depth_normalizes_zero_call_depth() {
        let vm = BytecodeVm::with_limits_and_depth(0, 0, 0);
        assert_eq!(
            vm.max_call_depth, MAX_CALL_DEPTH,
            "a zero call depth must select MAX_CALL_DEPTH, not an environment default"
        );
        assert_eq!(vm.max_iterations, MAX_ITERATIONS);
        assert_eq!(vm.max_steps, MAX_STEPS);

        let vm = BytecodeVm::with_limits_and_depth(7, 11, 13);
        assert_eq!(vm.max_call_depth, 7);
        assert_eq!(vm.max_iterations, 11);
        assert_eq!(vm.max_steps, 13);
    }

    #[test]
    fn edge_a_fiber_handle_from_another_vm_is_refused() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source("to worker()\n    give back 1\nend\n")
                .expect("source should compile");
            let mut first = BytecodeVm::new();
            first.set_echo(false);
            first.run(&chunk).expect("the program declares worker");
            let worker = first
                .get_var("worker")
                .expect("worker is bound after its declaration runs");
            let handle = first
                .spawn_fiber(vec![worker])
                .expect("spawning worker yields a handle");
            drop(first);

            let mut second = BytecodeVm::new();
            let error = second
                .resume_fiber(vec![handle])
                .expect_err("a handle from another VM must be refused");
            assert!(
                error
                    .to_string()
                    .contains("fiber.resume requires a fiber handle"),
                "a foreign VM's handle must not resolve in this VM, got: {error}"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_spawn_failure_is_clean_in_the_bytecode_engine() {
        let _serial = crate::value::cycle_test_lock();
        let chunk = crate::bytecode::compile_source(
            "set first to to () give back 1 end\n\
             set sibling to to ()\n\
                 say \"sibling ran\"\n\
                 give back 2\n\
             end\n\
             parallel.run([first, sibling])\n",
        )
        .expect("source should compile");
        crate::parallel::inject_child_fault(crate::parallel::ChildFault::FailSpawn);
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let error = vm
            .run(&chunk)
            .expect_err("an injected spawn failure must surface as a clean error");
        let message = error.to_string();
        assert!(
            message.contains("could not start child"),
            "a spawn failure must name the child that could not start, got: {message}"
        );
        assert!(
            message.contains("injected parallel child spawn failure"),
            "a spawn failure must preserve its underlying cause, got: {message}"
        );
        assert!(
            vm.take_output().iter().any(|line| line == "sibling ran"),
            "the scope must still join its surviving sibling before returning"
        );
        assert_eq!(
            vm.channel_program.debug_counts().2,
            0,
            "a failed spawn must release its reserved live-worker slot"
        );
    }

    #[test]
    fn edge_parallel_child_panic_is_clean_in_the_bytecode_engine() {
        let _serial = crate::value::cycle_test_lock();
        let chunk = crate::bytecode::compile_source(
            "set first to to () give back 1 end\n\
             set sibling to to ()\n\
                 say \"sibling ran\"\n\
                 give back 2\n\
             end\n\
             parallel.run([first, sibling])\n",
        )
        .expect("source should compile");
        crate::parallel::inject_child_fault(crate::parallel::ChildFault::PanicAfterGuard);
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let error = vm
            .run(&chunk)
            .expect_err("an injected child panic must surface as a clean error");
        let message = error.to_string();
        assert!(
            message.contains("panicked before finishing"),
            "a child panic must become a Runtime error, got: {message}"
        );
        assert!(
            vm.take_output().iter().any(|line| line == "sibling ran"),
            "the scope must still join its surviving sibling before returning"
        );
        assert_eq!(
            vm.channel_program.debug_counts().2,
            0,
            "a panicking child's guard must release its live-worker slot"
        );
    }

    #[test]
    fn edge_parallel_map_workers_charge_the_enclosing_step_budget_in_flight() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source(
                "set c to channel.create()\n\
             set work to to (x)\n\
                 channel.send(c, x)\n\
                 give back x\n\
             end\n",
            )
            .expect("source should compile");
            let mut vm = BytecodeVm::new();
            vm.set_echo(false);
            vm.run(&chunk).expect("definitions run");
            let work = vm.get_var("work").expect("work is defined");
            let used = vm.steps;
            vm.max_steps = used;
            vm.shared_steps = Some(Arc::new(std::sync::atomic::AtomicUsize::new(used)));
            let error = vm
                .run_parallel_collection(
                    "map",
                    vec![
                        Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
                        work,
                    ],
                )
                .expect_err("workers must observe the enclosing shared step budget");
            assert!(
                error.to_string().contains("Step budget"),
                "unexpected budget error: {error}"
            );
            assert!(
                matches!(error, Error::Limit(..)),
                "step budget exhaustion must be a Limit error"
            );
            assert_eq!(
                vm.channel_program.debug_buffered_bytes(),
                0,
                "no bytecode worker may execute its body after the enclosing budget is exhausted"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_single_granted_worker_prints_multi_chunk_output_in_order_in_bytecode() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"
parallel for each x in [1, 2, 3]
    say to_text(x)
end
"#;
            let chunk = crate::bytecode::compile_source(source).expect("source should compile");
            let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
            let mut vm = BytecodeVm::new();
            vm.set_echo(false);
            let reservation = vm
                .channel_program
                .reserve_collection_workers(cap - 1)
                .expect("reserving all but one live worker slot succeeds");
            let outcome = vm.run(&chunk);
            let output = vm.take_output();
            drop(reservation);
            assert!(
                outcome.is_ok(),
                "single-worker multi-chunk bytecode output must not deadlock or fail: {outcome:?}"
            );
            assert_eq!(
                output,
                vec!["1", "2", "3"],
                "the one granted worker must run bytecode chunks in ascending index order"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_live_worker_cap_is_enforced_through_the_bytecode_engine() {
        let _serial = crate::value::cycle_test_lock();
        {
            let chunk = crate::bytecode::compile_source("parallel.run([to () give back 1 end])\n")
                .expect("source should compile");
            let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
            let mut vm = BytecodeVm::new();
            vm.set_echo(false);
            vm.channel_program
                .enter_parallel_scope(cap, false)
                .expect("the program can reserve exactly the live-worker cap");
            let error = vm
                .run(&chunk)
                .expect_err("a new scope past the live-worker cap must be refused");
            let message = error.to_string();
            assert!(
                message.contains("parallel workers may be live"),
                "the live-worker cap must be a clean Limit error, got: {message}"
            );
            assert!(
                matches!(error, Error::Limit(..)),
                "the live-worker cap must use the Limit failure kind"
            );
            assert_eq!(
                vm.channel_program.debug_counts().2,
                cap,
                "a refused scope must not consume live-worker slots"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_cancelled_merge_steps_match_sequential_and_parallel_paths_bytecode() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  set out to parallel.map([1, 2, 3, 4], to (x)
    say "item " + to_text(x)
    give back fiber.resume(f)
  end)
  say "after map"
  give back "done"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error
  say "caught"
end
"#;
            let chunk = crate::bytecode::compile_source(source).expect("source compiles");

            let mut parallel = BytecodeVm::new();
            parallel.set_echo(false);
            let parallel_outcome = parallel.run(&chunk);
            let parallel_output = parallel.take_output();

            let mut sequential = BytecodeVm::new();
            sequential.set_echo(false);
            sequential.collection_work = Some(crate::parallel::CollectionWorkBudget::new(0));
            let sequential_outcome = sequential.run(&chunk);
            let sequential_output = sequential.take_output();

            assert_eq!(
                parallel_outcome.is_ok(),
                sequential_outcome.is_ok(),
                "both bytecode collection paths must finish the same way"
            );
            assert_eq!(
                parallel_output, sequential_output,
                "both bytecode merge paths must admit the same output prefix before stopping"
            );
            assert_eq!(
                sequential_output,
                vec!["item 1".to_string(), "caught".to_string()]
            );
            assert_eq!(
                parallel.steps, sequential.steps,
                "both bytecode merge paths must charge the same steps through the cancelled item"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_module_runtime_scope_cache_does_not_retain_dead_raw_scope() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut vm = BytecodeVm::new();
            let mut scope = CapturedScope::new();
            let sibling = FunctionValue::new(
                "sibling".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            );
            scope.insert("sibling".to_string(), Value::Function(Box::new(sibling)));
            let raw = Arc::new(scope);
            let weak_raw = Arc::downgrade(&raw);

            let expanded = vm.module_runtime_scope(&raw);
            assert_eq!(
                vm.module_runtime_scopes.len(),
                1,
                "expanding a module scope should populate the cache"
            );
            match expanded
                .get("sibling")
                .expect("the expanded scope should hold the module function")
                .kind()
            {
                ValueKind::Function(function) => assert!(
                    function
                        .module_scope()
                        .is_some_and(|scope| Arc::ptr_eq(scope, &raw)),
                    "the expanded sibling should carry the raw module scope"
                ),
                other => panic!("expected a function sibling, got {other:?}"),
            }
            drop(expanded);
            drop(raw);
            assert!(
            weak_raw.upgrade().is_none(),
            "the module runtime scope cache must not keep the raw module scope alive through a cached expanded view"
        );

            let fresh = Arc::new(CapturedScope::new());
            let fresh_expanded = vm.module_runtime_scope(&fresh);
            assert_eq!(
                vm.module_runtime_scopes.len(),
                1,
                "a cache miss must prune dead entries instead of retaining them"
            );
            drop(fresh_expanded);
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_cancelled_reduce_stops_ordered_merge_bytecode() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  set out to parallel.reduce([1, 2, 3, 4], to (acc, x)
    say "item " + to_text(x)
    give back fiber.resume(f) + acc
  end, 0)
  say "after reduce"
  give back "done"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error
  say "caught"
end
"#;
            let chunk = crate::bytecode::compile_source(source).expect("source compiles");

            let mut parallel = BytecodeVm::new();
            parallel.set_echo(false);
            let parallel_outcome = parallel.run(&chunk);
            let parallel_output = parallel.take_output();

            let mut sequential = BytecodeVm::new();
            sequential.set_echo(false);
            sequential.collection_work = Some(crate::parallel::CollectionWorkBudget::new(0));
            let sequential_outcome = sequential.run(&chunk);
            let sequential_output = sequential.take_output();

            assert_eq!(
                parallel_outcome.is_ok(),
                sequential_outcome.is_ok(),
                "both bytecode reduce paths must finish the same way"
            );
            assert_eq!(
            parallel_output, sequential_output,
            "both bytecode reduce merge paths must admit the same output prefix before stopping"
        );
            assert_eq!(
                sequential_output,
                vec!["item 1".to_string(), "caught".to_string()]
            );
            assert_eq!(
            parallel.steps, sequential.steps,
            "both bytecode reduce merge paths must charge the same steps through the cancelled item"
        );
        }
        crate::value::collect_cycles();
    }
}

#[cfg(test)]
mod scope_reuse_tests {
    use super::*;

    #[test]
    fn edge_clearing_local_scope_with_live_weak_cache_handle_detaches_instead() {
        let mut vm = BytecodeVm::new();
        let mut scope = CapturedScope::new();
        scope.insert("secret".to_string(), Value::Number(9.0));
        let raw = Arc::new(scope);
        let key = Arc::as_ptr(&raw) as *const () as usize;
        let expanded = vm.module_runtime_scope(&raw);
        let index = vm.locals.len();
        vm.locals.push(expanded);
        vm.clear_local_scope(index);
        let (_, weak_expanded) = vm
            .module_runtime_scopes
            .get(&key)
            .expect("the expanded module scope should be cached");
        assert!(
            !weak_expanded.is_live(),
            "clearing a scope named by a cached weak handle must drop its map, not clear it in place"
        );
        assert!(
            !vm.locals[index].contains_key("secret"),
            "the cleared local slot must hold a fresh empty scope"
        );
    }

    #[test]
    fn edge_rollback_pending_stores_recycles_names_and_bounds_pool() {
        let mut vm = BytecodeVm::new();
        vm.locals.push(CapturedScope::new());
        vm.locals[0].insert("x".to_string(), Value::Number(2.0));
        vm.pending_stores.push(PendingStore {
            target: StoreTarget::Local(0),
            name: "x".to_string(),
            previous: Some(Value::Number(1.0)),
            previous_explicit_nothing: false,
        });
        vm.pending_stores.push(PendingStore {
            target: StoreTarget::None,
            name: "rolled_back".to_string(),
            previous: None,
            previous_explicit_nothing: false,
        });
        vm.rollback_pending_stores();
        assert_eq!(
            vm.locals[0].get("x"),
            Some(&Value::Number(1.0)),
            "rollback must restore the previous local binding"
        );
        assert_eq!(
            vm.recycled_store_names,
            vec!["rolled_back".to_string(), "x".to_string()],
            "rollback must return each pending store name to the recycled pool"
        );

        vm.pending_stores.clear();
        for index in 0..(MAX_RECYCLED_STORE_NAMES + 32) {
            vm.pending_stores.push(PendingStore {
                target: StoreTarget::None,
                name: format!("name{index}"),
                previous: None,
                previous_explicit_nothing: false,
            });
        }
        vm.clear_pending_stores();
        assert!(vm.pending_stores.is_empty());
        assert_eq!(
            vm.recycled_store_names.len(),
            MAX_RECYCLED_STORE_NAMES,
            "the recycled store-name pool must stay capped"
        );
    }
}
