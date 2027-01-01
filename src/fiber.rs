//! Shared shapes and diagnostics for cooperative fibers.
//!
//! `fiber.spawn`, `fiber.yield` and `fiber.resume` are the same surface in both
//! engines, so the handle representation and the refusal wording live here once
//! rather than being written twice and drifting.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::error::{Error, Span};
use crate::value::{Fields, Value, ValueKind};

/// The module name that spells the fiber primitives.
pub(crate) const MODULE: &str = "fiber";

/// The single field a fiber handle carries.
///
/// A record rather than a new [`Value`] variant: the `Value` variants are the
/// public language shape and adding one would be a language change this phase
/// does not make. A handle is a record whose only field is this hidden name, so
/// an ordinary record such as `{fiber: 1}` is refused by the handle check.
pub(crate) const HANDLE_FIELD: &str = "__fiber_handle";

/// Prefix of the opaque object name that marks a real fiber handle.
///
/// Redblue source cannot construct an `Object` value, so a hand-written record
/// such as `{__fiber_handle: 0}` cannot pass [`FiberProgram::handle_id`]. The
/// identity is in the object's immutable name rather than in its fields: a
/// program can pull the marker out of a handle record with `f.__fiber_handle`
/// and write fields on it with `set marker.id to ...`, but it cannot change the
/// object's name.
///
/// The name is an opaque fixed-width allocation tag with no readable structure.
/// The owning program's side table maps that tag to its per-VM fiber id, so the
/// id is never printed or encoded in a spelling a program can read back. The
/// fixed width also keeps byte-weight reports independent of how many handles a
/// process has minted.
const HANDLE_MARKER_PREFIX: &str = "__fiber_handle_marker:";

/// The most live (spawned but unfinished) fibers one VM may hold at once.
///
/// A bound rather than a guess: without one, a loop that spawns fibers and
/// discards their handles would accumulate one blocked OS thread (tree-walking
/// engine) or one whole VM clone (bytecode engine) per turn with no limit to
/// stop it. Finishing a fiber frees its slot, so a program may spawn any number
/// of fibers one after another; only the live set is capped.
pub(crate) const MAX_LIVE_FIBERS: usize = 16;

/// The most times one `await` re-resumes a task that yielded before giving up.
///
/// A task that calls `fiber.yield` is resumed with `nothing` until it finishes.
/// Without a bound, awaiting a task that yields forever would spin inside one
/// Rust call frame and never surface a limit error or a scheduler hand-back.
pub(crate) const MAX_AWAIT_RESUMES: usize = 1024;

/// The shared diagnostic for contract clauses on an `async to` declaration.
///
/// Engine-neutral because the analyzer, the tree-walking interpreter and the
/// bytecode compiler all refuse the same syntax and must say the same thing.
pub(crate) const ASYNC_CONTRACTS_UNSUPPORTED: &str =
    "contracts are not supported on `async to` declarations yet";

/// The parser's shape refusal for a `spawn` prefix with no call after it.
pub(crate) const SPAWN_CALL_SHAPE_ERROR: &str =
    "`spawn` must be followed by a function call, as in spawn worker(1)";

/// The most finished fiber ids a VM remembers so a stale handle can answer
/// "finished" once before it becomes an unknown handle.
const MAX_FINISHED_FIBERS: usize = 64;

/// The largest stack the tree-walking engine gives one fiber worker thread.
///
/// `MAX_CALL_DEPTH * STACK_BYTES_PER_CALL` is about 256 MiB of address space per
/// thread, which is too much to reserve once per spawn. A fiber stack is capped
/// here and its call-depth limit is scaled down to match, so recursion inside a
/// fiber still hits a catchable `Limit` instead of overflowing the native stack.
pub(crate) const MAX_FIBER_STACK_BYTES: usize = 16 * 1024 * 1024;

/// The stack size and logical call-depth limit one fiber gets on this target.
///
/// Both engines use this one calculation so a program recursing inside a fiber
/// succeeds or fails at the same depth whichever engine runs it:
/// `stack_size` is the parent's stack budget clamped to a fiber-sized stack,
/// and the depth is the number of frames that stack can physically hold,
/// never more than the parent's own limit. On `wasm32` there is no worker
/// thread stack to size, so the logical limit stays the parent's.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fiber_stack_and_depth(max_call_depth: usize) -> (usize, usize) {
    let stack_size = max_call_depth
        .saturating_mul(crate::interpreter::STACK_BYTES_PER_CALL)
        .clamp(1024 * 1024, MAX_FIBER_STACK_BYTES);
    let depth = (stack_size / crate::interpreter::STACK_BYTES_PER_CALL)
        .min(max_call_depth)
        .max(1);
    (stack_size, depth)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn fiber_stack_and_depth(max_call_depth: usize) -> (usize, usize) {
    (1024 * 1024, max_call_depth.max(1))
}

/// Mints the opaque fixed-width tag for one handle marker.
///
/// The serial is an internal allocation tag, not a value a program can read:
/// a handle renders as `{__fiber_handle: <object>}`, and the inspection helpers
/// treat marker objects as opaque. The owning program maps this tag to the
/// fiber id in its side table instead of encoding the id in the name.
fn next_marker_name() -> String {
    static NEXT_MARKER: AtomicUsize = AtomicUsize::new(1);
    let serial = NEXT_MARKER.fetch_add(1, Ordering::Relaxed);
    format!("{HANDLE_MARKER_PREFIX}{serial:016x}")
}

/// Whether `name` is an internal fiber-handle marker object name.
///
/// User-facing inspection paths (`.dir`, `.types`, `type_of`) use this to keep
/// the internal allocation tag out of program-visible output.
pub(crate) fn is_handle_marker_name(name: &str) -> bool {
    name.strip_prefix(HANDLE_MARKER_PREFIX)
        .is_some_and(|tag| tag.len() == 16 && tag.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A live-fiber budget charge held by a task slot while the fiber is alive.
///
/// Kept together with the task rather than with the map entry, so taking a
/// fiber out of the map to resume it does not free its slot in the cap: the
/// fiber is still alive until it finishes or its task is dropped.
pub(crate) struct LiveFiberCharge {
    live: Arc<AtomicUsize>,
}

impl Drop for LiveFiberCharge {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One live fiber and the charge that accounts for it in the program's cap.
pub(crate) struct FiberSlot<T> {
    pub(crate) task: T,
    _charge: LiveFiberCharge,
}

/// State shared by every VM in one fiber tree.
///
/// A `fiber.spawn` inside a fiber belongs to the same program as the spawn that
/// created its parent: it charges the same live-fiber budget, resolves handles
/// through the same side table and stores its task where any VM in the tree can
/// resume it. Root VMs own this through an `Arc`; worker VMs hold only a `Weak`
/// so a task stored in the map cannot keep its own program alive.
pub(crate) struct FiberProgram<T> {
    next_id: AtomicUsize,
    live: Arc<AtomicUsize>,
    tasks: Mutex<HashMap<usize, FiberSlot<T>>>,
    finished: Mutex<FinishedFibers>,
    markers: Mutex<HandleMarkers>,
}

/// The side table that maps opaque marker names to fiber ids for one program.
///
/// Keeping the ids here rather than in the marker's spelling means a program
/// never sees a process-wide counter or the marker layout. Entries are dropped
/// when their fiber's finished tombstone is evicted, so the table stays bounded
/// by the live-fiber cap plus the finished-tombstone cap.
#[derive(Default)]
struct HandleMarkers {
    by_name: HashMap<String, usize>,
    name_by_id: HashMap<usize, String>,
}

impl<T> FiberProgram<T> {
    fn new() -> Self {
        Self {
            next_id: AtomicUsize::new(0),
            live: Arc::new(AtomicUsize::new(0)),
            tasks: Mutex::new(HashMap::new()),
            finished: Mutex::new(FinishedFibers::default()),
            markers: Mutex::new(HandleMarkers::default()),
        }
    }

    /// Builds the record a program holds for fiber `id` and records its opaque
    /// marker in this program's side table.
    pub(crate) fn make_handle(&self, id: usize) -> Value {
        let name = next_marker_name();
        {
            let mut markers = self
                .markers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(previous) = markers.name_by_id.insert(id, name.clone()) {
                markers.by_name.remove(&previous);
            }
            markers.by_name.insert(name.clone(), id);
        }
        let mut fields = Fields::new();
        fields.insert(HANDLE_FIELD.to_string(), Value::object(name, Fields::new()));
        Value::record(fields)
    }

    /// The fiber id a handle value names in this program, or `None` for anything
    /// else: an ordinary record, a forged record, or a handle from another VM.
    pub(crate) fn handle_id(&self, value: &Value) -> Option<usize> {
        let Some(ValueKind::Record(fields)) = value.kind_ref() else {
            return None;
        };
        if fields.len() != 1 {
            return None;
        }
        let marker = fields.get(HANDLE_FIELD)?;
        let Some(ValueKind::Object(marker)) = marker.kind_ref() else {
            return None;
        };
        if !is_handle_marker_name(&marker.name) {
            return None;
        }
        let markers = self
            .markers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        markers.by_name.get(&marker.name).copied()
    }

    /// Reserves the next fiber id in this program's shared namespace.
    ///
    /// Returns `None` when the id space is exhausted rather than reusing
    /// `usize::MAX`, which would let `insert` replace a live task slot and
    /// drop its live-fiber charge.
    pub(crate) fn next_id(&self) -> Option<usize> {
        let mut current = self.next_id.load(Ordering::Relaxed);
        loop {
            if current == usize::MAX {
                return None;
            }
            match self.next_id.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(current),
                Err(actual) => current = actual,
            }
        }
    }

    /// Charges one live-fiber slot, or returns `None` when the program is at
    /// [`MAX_LIVE_FIBERS`].
    pub(crate) fn charge_live(&self) -> Option<LiveFiberCharge> {
        let mut current = self.live.load(Ordering::Acquire);
        loop {
            if current >= MAX_LIVE_FIBERS {
                return None;
            }
            match self.live.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(LiveFiberCharge {
                        live: Arc::clone(&self.live),
                    })
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) fn insert(&self, id: usize, task: T, charge: LiveFiberCharge) {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.insert(
            id,
            FiberSlot {
                task,
                _charge: charge,
            },
        );
    }

    pub(crate) fn take(&self, id: usize) -> Option<FiberSlot<T>> {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.remove(&id)
    }

    pub(crate) fn put(&self, id: usize, slot: FiberSlot<T>) {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.insert(id, slot);
    }

    pub(crate) fn remember_finished(&self, id: usize) {
        let evicted = {
            let mut finished = self
                .finished
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            finished.remember(id)
        };
        if let Some(evicted_id) = evicted {
            let mut markers = self
                .markers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(name) = markers.name_by_id.remove(&evicted_id) {
                markers.by_name.remove(&name);
            }
        }
    }

    pub(crate) fn is_finished(&self, id: usize) -> bool {
        let finished = self
            .finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        finished.contains(id)
    }

    /// Whether the program currently holds any live fiber.
    ///
    /// A live charge is held by a slot from `spawn` until the fiber finishes,
    /// including while the slot is temporarily taken to resume the fiber, so
    /// this count also covers a fiber being resumed on a sibling thread. A
    /// collection call that sees a live fiber must run its items in
    /// deterministic order instead of speculatively: the tree-walking fiber is
    /// an OS thread whose continuation cannot be rewound after a discarded
    /// chunk, and two speculative chunks resuming the same fiber would race on
    /// the task table and advance it out of order.
    pub(crate) fn has_live_fibers(&self) -> bool {
        self.live.load(Ordering::Acquire) > 0
    }

    /// Removes a set of fiber ids created by a discarded speculative chunk,
    /// dropping their tasks (and therefore their live-fiber charges), finished
    /// tombstones and marker mappings.
    ///
    /// Used to roll back fibers spawned during a chunk that will be replayed
    /// deterministically at the ordered merge.
    pub(crate) fn discard_ids(&self, ids: &[usize]) {
        for &id in ids {
            let slot = {
                let mut tasks = self
                    .tasks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                tasks.remove(&id)
            };
            drop(slot);
            {
                let mut finished = self
                    .finished
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                finished.forget(id);
            }
            let mut markers = self
                .markers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(name) = markers.name_by_id.remove(&id) {
                markers.by_name.remove(&name);
            }
        }
    }
}

/// A rollback journal for fibers spawned by one speculative collection chunk.
///
/// A chunk runs on an isolated worker VM, but `fiber.spawn` inserts its task
/// into the program-wide [`FiberProgram`] task table outside that VM. When the
/// chunk is discarded (incomplete due to its step window, cancelled, or
/// panicking) its spawned fibers are removed by the journal so a deterministic
/// replay sees the same task table and the live-fiber cap is not leaked.
///
/// VMs hold only a `Weak` reference so a suspended fiber task stored in the
/// program cannot keep its journal alive, and the journal holds a `Weak`
/// program reference so it cannot keep the program alive either.
pub(crate) struct FiberSpawnLog<T> {
    program: Weak<FiberProgram<T>>,
    parent: Option<Arc<FiberSpawnLog<T>>>,
    ids: Mutex<Vec<usize>>,
    committed: AtomicBool,
}

impl<T> FiberSpawnLog<T> {
    pub(crate) fn with_parent(
        program: Arc<FiberProgram<T>>,
        parent: Option<Arc<FiberSpawnLog<T>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            program: Arc::downgrade(&program),
            parent,
            ids: Mutex::new(Vec::new()),
            committed: AtomicBool::new(false),
        })
    }

    pub(crate) fn record(&self, id: usize) {
        if self.committed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut ids = self
                .ids
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !self.committed.load(Ordering::Acquire) {
                ids.push(id);
            }
        }
        if let Some(parent) = &self.parent {
            parent.record(id);
        }
    }

    pub(crate) fn commit(&self) {
        self.committed.store(true, Ordering::Release);
        let mut ids = self
            .ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ids.clear();
    }

    pub(crate) fn rollback(&self) {
        let ids = {
            let mut ids = self
                .ids
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *ids)
        };
        if ids.is_empty() {
            return;
        }
        if let Some(program) = self.program.upgrade() {
            program.discard_ids(&ids);
        }
    }
}

impl<T> Drop for FiberSpawnLog<T> {
    fn drop(&mut self) {
        if !self.committed.load(Ordering::Acquire) {
            self.rollback();
        }
    }
}

/// A collection-wide rollback guard for every chunk journal created by one
/// speculative collection call.
///
/// Chunk outcomes that were never merged (for example because an earlier
/// ordered merge callback failed) can still own a journal whose `Drop` is
/// delayed by a suspended fiber's worker VM holding an `Arc` to it. Retaining
/// one handle per chunk here guarantees every uncommitted journal is rolled
/// back when the collection exits, on success, error or unwind. Committed
/// journals have already cleared their id list, so rolling them back again is
/// a no-op.
pub(crate) struct FiberSpawnSetGuard<T> {
    logs: Vec<Arc<FiberSpawnLog<T>>>,
}

impl<T> FiberSpawnSetGuard<T> {
    pub(crate) fn new() -> Self {
        Self { logs: Vec::new() }
    }

    pub(crate) fn track(&mut self, log: Arc<FiberSpawnLog<T>>) {
        self.logs.push(log);
    }
}

impl<T> Drop for FiberSpawnSetGuard<T> {
    fn drop(&mut self) {
        for log in &self.logs {
            log.rollback();
        }
    }
}
/// A scope guard that rolls back a speculative chunk's spawned fibers unless
/// it is disarmed on the success path.
///
/// The guard is explicit rather than relying only on `Drop` of the journal,
/// because a suspended fiber task holds a weak program reference and its
/// worker VM may still hold an `Arc` to the journal. Calling `rollback`
/// directly removes the task table entries as soon as a chunk is discarded,
/// before a replay re-runs the items under the live-fiber cap.
pub(crate) struct FiberSpawnGuard<T> {
    log: Option<Arc<FiberSpawnLog<T>>>,
}

impl<T> FiberSpawnGuard<T> {
    pub(crate) fn new(log: Arc<FiberSpawnLog<T>>) -> Self {
        Self { log: Some(log) }
    }

    /// Rolls the journal back now and disarms the guard.
    pub(crate) fn rollback(mut self) {
        if let Some(log) = self.log.take() {
            log.rollback();
        }
    }

    /// Keeps the spawned fibers and hands the journal to its new owner.
    pub(crate) fn disarm(mut self) -> Arc<FiberSpawnLog<T>> {
        self.log
            .take()
            .expect("a live fiber spawn guard owns its journal")
    }
}

impl<T> Drop for FiberSpawnGuard<T> {
    fn drop(&mut self) {
        if let Some(log) = self.log.take() {
            log.rollback();
        }
    }
}

/// Tracks the fiber spawn journals created by one parallel collection call.
///
/// Speculative chunks, deterministic replay items and reduce partial folds all
/// run outside the caller's normal fiber journal, because they may execute
/// more than once or be discarded. Each call records its spawns in a fresh
/// child journal tracked here. Successful calls hand their journal to
/// `retained`, which is committed only when the whole collection succeeds;
/// every other journal is rolled back when the tracker drops or when the
/// collection reports an error or cancellation stop.
pub(crate) struct FiberSpawnTracker<T> {
    all: FiberSpawnSetGuard<T>,
    retained: Vec<Arc<FiberSpawnLog<T>>>,
}

impl<T> FiberSpawnTracker<T> {
    pub(crate) fn new() -> Self {
        Self {
            all: FiberSpawnSetGuard::new(),
            retained: Vec::new(),
        }
    }

    /// Starts a child journal for one speculative chunk, replay item or fold
    /// step, and tracks it for collection-wide rollback on failure.
    pub(crate) fn begin(
        &mut self,
        program: Option<Arc<FiberProgram<T>>>,
        parent: Option<Arc<FiberSpawnLog<T>>>,
    ) -> Option<Arc<FiberSpawnLog<T>>> {
        let log = program.map(|program| FiberSpawnLog::with_parent(program, parent))?;
        self.all.track(Arc::clone(&log));
        Some(log)
    }

    /// Keeps a successful call's journal until the collection commits or rolls
    /// back as a whole.
    pub(crate) fn retain(&mut self, guard: FiberSpawnGuard<T>) {
        self.retained.push(guard.disarm());
    }

    pub(crate) fn commit_all(&self) {
        for log in &self.retained {
            log.commit();
        }
    }

    pub(crate) fn rollback_retained(&self) {
        for log in &self.retained {
            log.rollback();
        }
    }
}

/// Whether a VM owns a fiber program or belongs to one owned by an ancestor.
pub(crate) enum FiberProgramRef<T> {
    Owner(Arc<FiberProgram<T>>),
    Inherited(Weak<FiberProgram<T>>),
}

impl<T> FiberProgramRef<T> {
    pub(crate) fn new_owner() -> Self {
        FiberProgramRef::Owner(Arc::new(FiberProgram::new()))
    }

    /// A reference to the same program for a child VM, without taking an
    /// owning `Arc` that would form a cycle through the shared task map.
    pub(crate) fn inherit(&self) -> Self {
        let weak = match self {
            FiberProgramRef::Owner(program) => Arc::downgrade(program),
            FiberProgramRef::Inherited(program) => program.clone(),
        };
        FiberProgramRef::Inherited(weak)
    }

    pub(crate) fn upgrade(&self) -> Option<Arc<FiberProgram<T>>> {
        match self {
            FiberProgramRef::Owner(program) => Some(Arc::clone(program)),
            FiberProgramRef::Inherited(program) => program.upgrade(),
        }
    }
}

/// Finished fiber ids remembered for the "already finished" refusal.
#[derive(Default)]
pub(crate) struct FinishedFibers {
    ids: VecDeque<usize>,
}

impl FinishedFibers {
    /// Remembers `id`, dropping and returning the oldest tombstone if the bound
    /// is reached.
    ///
    /// A tombstone stays until the bound evicts it, so every later resume of
    /// the same handle still reports the finished refusal rather than forgetting
    /// the fiber after one lookup. The returned id lets the owning program drop
    /// its marker side-table entry at the same time.
    pub(crate) fn remember(&mut self, id: usize) -> Option<usize> {
        if self.contains(id) {
            return None;
        }
        self.ids.push_back(id);
        if self.ids.len() > MAX_FINISHED_FIBERS {
            self.ids.pop_front()
        } else {
            None
        }
    }

    /// Whether `id` was remembered as finished.
    pub(crate) fn contains(&self, id: usize) -> bool {
        self.ids.contains(&id)
    }

    /// Forgets `id` when a discarded speculative chunk is rolled back.
    pub(crate) fn forget(&mut self, id: usize) {
        self.ids.retain(|existing| *existing != id);
    }
}

pub(crate) fn spawn_requires_function(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("fiber.spawn requires a function, got {value}"),
        None => "fiber.spawn requires a function, got no arguments".to_string(),
    }
}

pub(crate) fn await_requires_handle(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("await requires a task handle, got {value}"),
        None => "await requires a task handle, got no arguments".to_string(),
    }
}

pub(crate) fn spawn_syntax_requires_function(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("spawn requires a function, got {value}"),
        None => "spawn requires a function, got no arguments".to_string(),
    }
}

pub(crate) fn await_finished() -> String {
    "Cannot await a task that has already finished".to_string()
}

pub(crate) fn too_many_await_resumes() -> String {
    format!(
        "await resumed a yielding task more than {MAX_AWAIT_RESUMES} times without it finishing"
    )
}

pub(crate) fn yield_outside_fiber() -> String {
    "fiber.yield can only be called inside a fiber".to_string()
}

pub(crate) fn yield_inside_driver() -> String {
    "fiber.yield cannot be called inside a catch, finally, or imported module body".to_string()
}

pub(crate) fn fiber_id_exhausted() -> String {
    "fiber.spawn could not allocate a fiber id: the fiber id space is exhausted".to_string()
}

pub(crate) fn resume_requires_handle(got: Option<&Value>) -> String {
    match got {
        Some(value) => format!("fiber.resume requires a fiber handle, got {value}"),
        None => "fiber.resume requires a fiber handle, got no arguments".to_string(),
    }
}

pub(crate) fn finished() -> String {
    "fiber is finished and cannot be resumed".to_string()
}

pub(crate) fn too_many_fibers() -> String {
    format!(
        "fiber.spawn: at most {MAX_LIVE_FIBERS} live fibers may exist at once; \
         resume or finish one before spawning another"
    )
}

pub(crate) fn output_limit_message(limit: usize) -> String {
    format!(
        "Output past the limit of {limit} bytes: this program said more than the \
         interpreter will hold"
    )
}

pub(crate) fn wrong_arity(method: &str, expected: &str, got: usize) -> String {
    format!("fiber.{method} expects {expected}, got {got} arguments")
}

/// Puts a failure raised inside a fiber at the joiner's resume call, so the
/// two engines surface it at the same place.
pub(crate) fn with_span(error: Error, span: Span) -> Error {
    match error {
        Error::Lexer(message, _) => Error::Lexer(message, span),
        Error::Parser(message, _) => Error::Parser(message, span),
        Error::Analyzer(message, _) => Error::Analyzer(message, span),
        Error::Runtime(message, _) => Error::Runtime(message, span),
        Error::Limit(kind, message, _) => Error::Limit(kind, message, span),
        Error::Io(message) => Error::Io(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_forged_fiber_handle_records_are_refused() {
        let program = FiberProgram::<()>::new();

        let mut numeric = Fields::new();
        numeric.insert(HANDLE_FIELD.to_string(), Value::Number(0.0));
        assert_eq!(
            program.handle_id(&Value::record(numeric)),
            None,
            "a record spelling the hidden field with a guessed number is not a handle"
        );

        let mut wrong_marker = Fields::new();
        wrong_marker.insert(
            HANDLE_FIELD.to_string(),
            Value::object("deque".to_string(), Fields::new()),
        );
        assert_eq!(
            program.handle_id(&Value::record(wrong_marker)),
            None,
            "a record carrying an unrelated object under the hidden field is not a handle"
        );

        let mut incomplete = Fields::new();
        incomplete.insert(
            HANDLE_FIELD.to_string(),
            Value::object(format!("{HANDLE_MARKER_PREFIX}{:016x}", 1), Fields::new()),
        );
        assert_eq!(
            program.handle_id(&Value::record(incomplete)),
            None,
            "a marker this program never minted is not a handle"
        );
    }

    #[test]
    fn edge_fiber_handle_is_scoped_to_its_vm() {
        let first = FiberProgram::<()>::new();
        let second = FiberProgram::<()>::new();
        let handle = first.make_handle(7);
        assert_eq!(first.handle_id(&handle), Some(7));
        assert_eq!(
            second.handle_id(&handle),
            None,
            "a handle from one VM must not resolve in another VM"
        );
        assert_eq!(
            handle.to_string(),
            "{__fiber_handle: <object>}",
            "printing a handle must not leak a process-wide counter"
        );
        let ValueKind::Record(fields) = handle.kind() else {
            panic!("a handle must be a record");
        };
        let ValueKind::Object(marker) = fields
            .get(HANDLE_FIELD)
            .expect("a handle has the hidden field")
            .kind()
        else {
            panic!("the marker must be an object");
        };
        assert!(
            is_handle_marker_name(&marker.name),
            "the marker object's name is the internal opaque tag"
        );
        assert!(
            !marker.name.contains(":7") && !marker.name.contains("::"),
            "the marker name must not encode the fiber id or a token:id layout: {}",
            marker.name
        );
    }

    #[test]
    fn edge_fiber_id_allocation_refuses_exhaustion_instead_of_reusing_id() {
        let program = FiberProgram::<()>::new();
        program.next_id.store(usize::MAX - 1, Ordering::Relaxed);
        assert_eq!(
            program.next_id(),
            Some(usize::MAX - 1),
            "the last free id may still be minted"
        );
        assert_eq!(
            program.next_id(),
            None,
            "exhaustion must be reported rather than reusing usize::MAX"
        );
        assert_eq!(
            program.next_id(),
            None,
            "the exhausted allocator must keep refusing instead of minting again"
        );
    }

    #[test]
    fn edge_finished_fiber_tombstones_survive_lookups_until_evicted() {
        let mut finished = FinishedFibers::default();
        finished.remember(7);
        finished.remember(7);
        assert_eq!(
            finished.ids.len(),
            1,
            "remembering the same finished id twice must not duplicate its tombstone"
        );
        assert!(finished.contains(7));
        assert!(
            finished.contains(7),
            "a second lookup must not consume the finished tombstone"
        );

        for id in 100..100 + (MAX_FINISHED_FIBERS - 1) {
            finished.remember(id);
        }
        assert!(
            finished.contains(7),
            "tombstones stay until the bounded ring evicts them"
        );
        finished.remember(999);
        assert!(
            !finished.contains(7),
            "the oldest tombstone must be evicted once the bound is exceeded"
        );
        assert!(finished.contains(999));
    }

    #[test]
    fn edge_mutating_a_marker_field_cannot_retarget_a_handle() {
        let _serial = crate::value::cycle_test_lock();
        {
            let program = FiberProgram::<()>::new();
            let handle = program.make_handle(7);
            let ValueKind::Record(fields) = handle.kind() else {
                panic!("a handle must be a record");
            };
            let mut marker = fields
                .get(HANDLE_FIELD)
                .expect("a handle has the hidden field")
                .clone();
            assert!(
                marker.set_field("id", Value::Number(9.0)),
                "source can write fields on the marker object"
            );
            let mut forged = Fields::new();
            forged.insert(HANDLE_FIELD.to_string(), marker);
            assert_eq!(
                program.handle_id(&Value::record(forged)),
                Some(7),
                "a written field must not change the identity behind the marker object"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_finished_tombstone_eviction_releases_its_marker_mapping() {
        let program = FiberProgram::<()>::new();
        let first = program.make_handle(0);
        program.remember_finished(0);
        for id in 1..MAX_FINISHED_FIBERS {
            let handle = program.make_handle(id);
            assert_eq!(program.handle_id(&handle), Some(id));
            program.remember_finished(id);
        }
        assert_eq!(program.handle_id(&first), Some(0));
        let newest = program.make_handle(MAX_FINISHED_FIBERS);
        assert_eq!(program.handle_id(&newest), Some(MAX_FINISHED_FIBERS));
        program.remember_finished(MAX_FINISHED_FIBERS);
        assert_eq!(
            program.handle_id(&first),
            None,
            "evicting the oldest finished tombstone must also drop its marker mapping"
        );
        assert_eq!(
            program.handle_id(&newest),
            Some(MAX_FINISHED_FIBERS),
            "the newest finished marker stays resolvable with its tombstone"
        );
    }
}
