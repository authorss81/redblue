use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use std::mem::{ManuallyDrop, MaybeUninit};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{NaiveDateTime, TimeDelta};

use crate::bigint::BigInt;
use crate::decimal::Decimal;
use crate::intrusive::{HeapRc, HeapWeak, TYPE_LIST, TYPE_RECORD};
use indexmap::IndexMap;

use crate::bytecode::Chunk;
use crate::error::{Error, Result, Span};
use crate::parser::{Expr, Stmt};
use crate::runtime::LruCache;

/// Field storage for records and objects.
///
/// `IndexMap` is used rather than `HashMap` so that field order is the order
/// the fields were inserted in. A `HashMap` iterates in an arbitrary, per-map
/// random order, which made `say` and `json.stringify` emit the same record
/// differently on every run.
///
/// The map carries a cached [`ShapeId`](crate::shape::ShapeId): the shared,
/// immutable descriptor of its field layout. Two records whose fields were
/// inserted in the same order therefore answer the same shape id, and a write
/// through [`std::ops::DerefMut`] marks the cached id stale so the next read re-interns
/// the layout rather than serving an offset that no longer exists.
pub struct Fields {
    map: IndexMap<String, Value>,
    /// The interned shape, or [`SHAPE_UNKNOWN`] after a mutable borrow.
    shape: AtomicU32,
}

/// The cache value meaning "the map changed, re-intern before answering".
const SHAPE_UNKNOWN: u32 = u32::MAX;

impl Fields {
    /// An empty field map, which always has [`crate::shape::ShapeId::EMPTY`].
    pub fn new() -> Self {
        Fields {
            map: IndexMap::new(),
            shape: AtomicU32::new(crate::shape::ShapeId::EMPTY.get()),
        }
    }

    /// The shared shape descriptor for this field layout.
    ///
    /// The answer is cached until the next mutable borrow. Interning walks the
    /// key sequence through the shape transition table, so a record that grew
    /// field by field shares the same descriptor as one built in a single
    /// literal with that order.
    pub fn shape_id(&self) -> crate::shape::ShapeId {
        let cached = self.shape.load(Ordering::Relaxed);
        if cached != SHAPE_UNKNOWN {
            return crate::shape::ShapeId(cached);
        }
        let id = crate::shape::intern_unique_iter(self.map.keys().map(String::as_str));
        self.shape.store(id.get(), Ordering::Relaxed);
        id
    }

    /// Inserts `key` into the field map, keeping the cached shape valid when
    /// this is an overwrite and advancing it by one transition when the key is
    /// new.
    ///
    /// The blanket [`std::ops::DerefMut`] invalidation remains for arbitrary
    /// mutations, but the hot field-write path goes through here so a loop that
    /// writes an existing field does not re-intern the whole layout on the next
    /// read.
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        let cached = self.shape.load(Ordering::Relaxed);
        let is_new = !self.map.contains_key(key.as_str());
        if is_new && cached != SHAPE_UNKNOWN {
            let next = crate::shape::transition_new(crate::shape::ShapeId(cached), &key);
            self.shape.store(next.get(), Ordering::Relaxed);
        }
        self.map.insert(key, value)
    }
}

impl Default for Fields {
    fn default() -> Self {
        Fields::new()
    }
}

impl Clone for Fields {
    fn clone(&self) -> Self {
        Fields {
            map: self.map.clone(),
            shape: AtomicU32::new(self.shape.load(Ordering::Relaxed)),
        }
    }
}

impl std::ops::Deref for Fields {
    type Target = IndexMap<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl std::ops::DerefMut for Fields {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.shape.store(SHAPE_UNKNOWN, Ordering::Relaxed);
        &mut self.map
    }
}

impl PartialEq for Fields {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl Eq for Fields {}

impl std::fmt::Debug for Fields {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.map, formatter)
    }
}

impl<const N: usize> From<[(String, Value); N]> for Fields {
    fn from(entries: [(String, Value); N]) -> Self {
        Fields {
            map: IndexMap::from(entries),
            shape: AtomicU32::new(SHAPE_UNKNOWN),
        }
    }
}

impl From<IndexMap<String, Value>> for Fields {
    fn from(map: IndexMap<String, Value>) -> Self {
        Fields {
            map,
            shape: AtomicU32::new(SHAPE_UNKNOWN),
        }
    }
}

impl FromIterator<(String, Value)> for Fields {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        Fields {
            map: iter.into_iter().collect(),
            shape: AtomicU32::new(SHAPE_UNKNOWN),
        }
    }
}

impl<'a> IntoIterator for &'a Fields {
    type Item = (&'a String, &'a Value);
    type IntoIter = indexmap::map::Iter<'a, String, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl IntoIterator for Fields {
    type Item = (String, Value);
    type IntoIter = indexmap::map::IntoIter<String, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.into_iter()
    }
}

/// One lexical scope's bindings, captured when a function value was declared.
///
/// `IndexMap` for the same reason [`Fields`] uses it: a captured scope's field
/// order must not vary between runs, so two closures that closed over equal
/// bindings always compare equal.
///
/// The map lives behind an `Arc` so capturing or pushing a scope only clones a
/// handle. A `set` to a local goes through [`std::ops::DerefMut`], which copies the map
/// on write (`Arc::make_mut`) and so keeps the declaration-time snapshot a
/// closure captured isolated from later writes.
pub struct CapturedScope {
    map: Arc<IndexMap<String, Value>>,
    /// Key strings released by [`CapturedScope::clear_for_reuse`] and
    /// [`CapturedScope::remove_reusing`], kept so the next binding of the same
    /// name reuses the allocation instead of allocating a fresh `String` for
    /// every loop turn. These are not visible bindings: equality, iteration and
    /// capture inspect only `map`.
    recycled: Vec<String>,
}

impl Clone for CapturedScope {
    fn clone(&self) -> Self {
        // A closure capture clones the scope handle, not the spare key cache;
        // the cache belongs to the loop turn that is being reused, and copying
        // it into every captured function would itself allocate.
        Self {
            map: Arc::clone(&self.map),
            recycled: Vec::new(),
        }
    }
}

impl CapturedScope {
    /// An empty scope.
    pub fn new() -> Self {
        Self {
            map: Arc::new(IndexMap::new()),
            recycled: Vec::new(),
        }
    }

    /// A weak handle to this scope's shared bindings, for a cache that must not
    /// keep the scope alive.
    pub(crate) fn downgrade(&self) -> WeakCapturedScope {
        WeakCapturedScope {
            map: Arc::downgrade(&self.map),
        }
    }

    /// Binds `name` to `value`, reusing a key string kept by
    /// [`CapturedScope::clear_for_reuse`] or [`CapturedScope::remove_reusing`]
    /// when one is available.
    ///
    /// Returns the value the binding displaced, exactly like
    /// [`IndexMap::insert`], so callers can release-note it.
    pub(crate) fn insert_reusing(&mut self, name: &str, value: Value) -> Option<Value> {
        let map = Arc::make_mut(&mut self.map);
        if let Some(existing) = map.get_mut(name) {
            return Some(std::mem::replace(existing, value));
        }
        let key = match self.recycled.iter().rposition(|key| key == name) {
            Some(index) => self.recycled.swap_remove(index),
            None => name.to_string(),
        };
        map.insert(key, value)
    }

    /// Removes `name`, returning its value and keeping the key string for a
    /// later binding of the same name in this scope.
    pub(crate) fn remove_reusing(&mut self, name: &str) -> Option<Value> {
        let map = Arc::make_mut(&mut self.map);
        let (key, value) = map.shift_remove_entry(name)?;
        if !self.recycled.iter().any(|kept| kept == &key) {
            self.recycled.push(key);
        }
        Some(value)
    }

    /// Removes every binding while keeping the map's allocation and recycling
    /// its key strings, noting each released value for cycle collection.
    ///
    /// Returns `false` without touching anything when the scope is shared with
    /// a closure snapshot: clearing a captured turn would destroy what a
    /// closure captured, so the caller must detach or replace it instead. An
    /// uncontested turn scope is cleared in place with no allocation.
    pub(crate) fn clear_for_reuse(&mut self) -> bool {
        // A weak handle names this exact map allocation. If the map is cleared
        // in place (or kept alive in a reuse pool) the weak handle stays live
        // and could upgrade to a later turn's bindings, so a weak handle is a
        // contest on the scope just like another strong handle.
        if Arc::strong_count(&self.map) != 1 || Arc::weak_count(&self.map) != 0 {
            return false;
        }
        let Self { map, recycled } = self;
        let Some(map) = Arc::get_mut(map) else {
            return false;
        };
        if map.is_empty() {
            return true;
        }
        let mut roots = Vec::new();
        let mut addresses = Vec::new();
        for (_, value) in map.iter() {
            if let Some(weak) = cycle_weak(value) {
                roots.push(weak);
                addresses.push(cycle_node_address(value));
            }
        }
        for (key, value) in map.drain(..) {
            if !recycled.iter().any(|kept| kept == &key) {
                recycled.push(key);
            }
            drop(value);
        }
        for weak in roots {
            if let Some(node) = weak.upgrade() {
                buffer_purple_root(&node);
            }
        }
        for address in addresses {
            mark_cycle_candidate_at(Some(address));
        }
        true
    }
}

/// A [`CapturedScope`] handle that does not keep its bindings alive.
///
/// Module runtime scope caches store one of these so a cached expanded view,
/// whose functions hold the raw module scope strongly, cannot retain the raw
/// scope after the last program-reachable function using it is gone.
#[derive(Clone)]
pub(crate) struct WeakCapturedScope {
    map: std::sync::Weak<IndexMap<String, Value>>,
}

impl WeakCapturedScope {
    /// Rebuilds a scope handle if the bindings it names are still live.
    pub(crate) fn upgrade(&self) -> Option<CapturedScope> {
        self.map.upgrade().map(|map| CapturedScope {
            map,
            recycled: Vec::new(),
        })
    }

    /// Whether the scope this handle names is still alive.
    pub(crate) fn is_live(&self) -> bool {
        self.map.strong_count() > 0
    }
}

impl Default for CapturedScope {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CapturedScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.map, formatter)
    }
}

impl PartialEq for CapturedScope {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl std::ops::Deref for CapturedScope {
    type Target = IndexMap<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl std::ops::DerefMut for CapturedScope {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.map)
    }
}

impl From<IndexMap<String, Value>> for CapturedScope {
    fn from(map: IndexMap<String, Value>) -> Self {
        Self {
            map: Arc::new(map),
            recycled: Vec::new(),
        }
    }
}

impl From<CapturedScope> for IndexMap<String, Value> {
    fn from(scope: CapturedScope) -> Self {
        Arc::try_unwrap(scope.map).unwrap_or_else(|map| (*map).clone())
    }
}

impl FromIterator<(String, Value)> for CapturedScope {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        Self {
            map: Arc::new(iter.into_iter().collect()),
            recycled: Vec::new(),
        }
    }
}

impl Extend<(String, Value)> for CapturedScope {
    fn extend<I: IntoIterator<Item = (String, Value)>>(&mut self, iter: I) {
        Arc::make_mut(&mut self.map).extend(iter);
    }
}

impl<'a> IntoIterator for &'a CapturedScope {
    type Item = (&'a String, &'a Value);
    type IntoIter = indexmap::map::Iter<'a, String, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl IntoIterator for CapturedScope {
    type Item = (String, Value);
    type IntoIter = indexmap::map::IntoIter<String, Value>;

    fn into_iter(self) -> Self::IntoIter {
        Arc::try_unwrap(self.map)
            .unwrap_or_else(|map| (*map).clone())
            .into_iter()
    }
}

/// The local scopes a function value closed over, outermost first.
///
/// A declaration is executed with every enclosing local scope live, and that
/// stack is what the declaration captures. Globals are deliberately absent:
/// they live in the interpreter, not on the stack, and a function that reads
/// one at call time must see the value the program has by then rather than the
/// value it had where the function was written.
pub type Captured = Vec<CapturedScope>;

/// What a function value runs when it is called.
///
/// Two VMs exist and a program may be run by either, so a function value has to
/// be able to hold either representation of a body. This is the whole of the
/// difference between them: the tree-walker interprets the statements, and the
/// bytecode VM runs the compiled block, and everything else about a call — how
/// the parameters are bound, how the captured scopes are restored, how deep a
/// call chain may be — is the same.
#[derive(Debug, Clone)]
pub enum FunctionBody {
    /// Statements, as the tree-walking VM wants them.
    Statements(Arc<Vec<Stmt>>),
    /// A compiled block, named by the chunk it was compiled from and the path of
    /// child-block indexes that leads to it from that chunk's `main`.
    ///
    /// A path and a shared chunk rather than a reference because a `Value` may
    /// outlive the run that built it — it can be stored in a record, put in a
    /// list, or returned from a function — and because a module's blocks live in
    /// a chunk of their own. The bytecode VM reads the path against the chunk.
    Block {
        /// The compiled program the block belongs to.
        chunk: Arc<Chunk>,
        /// Child-block indexes from that program's `main`.
        path: Vec<u32>,
    },
}

impl FunctionBody {
    /// The chunk and path that reach the block, or `None` for a body that is
    /// statements rather than a compiled block.
    pub fn block(&self) -> Option<(&Arc<Chunk>, &[u32])> {
        match self {
            FunctionBody::Statements(_) => None,
            FunctionBody::Block { chunk, path } => Some((chunk, path)),
        }
    }
}

/// A function value: a body, its parameters, and the bindings the declaration
/// closed over.
///
/// Before this existed, `Value::Function` held a name and a parameter list and
/// the body lived in a single flat map keyed by that name, so a nested
/// declaration lost its enclosing bindings and two nested declarations of the
/// same name overwrote each other.
#[derive(Debug, Clone)]
pub struct FunctionValue {
    /// An identity unique to this function value.
    ///
    /// Name, parameters and captured bindings are not an identity: a factory
    /// executed twice can build two closures with the same name and the same
    /// parameter list that closed over different values, and a memoisation
    /// cache keyed by name alone would let one answer for the other. Cloning a
    /// value keeps this number, so every reference to one declaration's
    /// closure shares its memory, while a second declaration never does.
    pub id: usize,
    /// The name in the declaration. Used for display and error messages.
    pub name: String,
    /// The declared parameter names, in order.
    pub params: Vec<String>,
    /// The declared body, in whichever representation the caller that built this
    /// function value works in.
    ///
    /// Behind an `Arc` because reading any variable clones the value bound to
    /// it, and a recursive call reads the name it was reached through. Cloning
    /// a function value must therefore not copy the body.
    pub body: FunctionBody,
    /// The local scopes live where the declaration was executed.
    pub captured: Arc<Captured>,
    /// The memory an `lru_cache` declaration gave this function, shared by every
    /// clone of it.
    ///
    /// Kept here rather than in a table on the VM so that it dies with the last
    /// reference to the function. A declaration inside a loop creates a new
    /// function value on every turn; a VM-level table keyed by identity would
    /// keep every turn's cache alive for the rest of the run even though no
    /// value could reach it.
    cache: Arc<OnceLock<Mutex<LruCache>>>,
    /// The `needs` preconditions and `guarantees` postconditions the
    /// declaration wrote, checked on every call.
    needs: Arc<Vec<Expr>>,
    guarantees: Arc<Vec<Expr>>,
    /// Where the declaration that carries these clauses was written, so a
    /// clause failure points at the callable rather than at whatever body
    /// statement happened to run last.
    declaration_span: Span,
    /// The package capability declaration that was in force when this function
    /// was declared, if it came from a package that declared its capabilities.
    package: Option<crate::capability::PackageCapability>,
    /// Whether calling this function starts a task instead of running its body
    /// on the caller's stack. Shared across clones so the bytecode VM can mark
    /// a closure after defining it without changing the `.rbc` format.
    async_flag: Arc<AtomicBool>,
    /// The module scope this function belongs to, when it was declared in a
    /// module. The scope holds the module's hidden variables and every sibling
    /// function, so a function value that leaves the module keeps reaching
    /// later-declared and unlisted siblings. Stored as a shared immutable map
    /// of raw siblings so following it cannot form a reference cycle.
    module_scope: Option<Arc<CapturedScope>>,
}

/// The next identity [`FunctionValue::new`] hands out.
///
/// One counter for the process rather than per run: an identity has to be
/// unique across two runs sharing one VM, and the value is only used as a cache
/// key, never printed, so a number that differs between processes changes no
/// observable answer.
static NEXT_FUNCTION_ID: AtomicUsize = AtomicUsize::new(1);

impl FunctionValue {
    /// Builds a function value with a fresh identity.
    pub fn new(
        name: String,
        params: Vec<String>,
        body: FunctionBody,
        captured: Arc<Captured>,
    ) -> Self {
        Self {
            id: NEXT_FUNCTION_ID.fetch_add(1, Ordering::Relaxed),
            name,
            params,
            body,
            captured,
            cache: Arc::new(OnceLock::new()),
            needs: Arc::new(Vec::new()),
            guarantees: Arc::new(Vec::new()),
            declaration_span: Span::unknown(),
            package: crate::capability::current_package(),
            async_flag: Arc::new(AtomicBool::new(false)),
            module_scope: None,
        }
    }

    /// Marks this function as async, keeping the shared flag so every clone
    /// observes the change.
    pub fn with_async(self) -> Self {
        self.mark_async();
        self
    }

    /// Marks this function as async in place.
    pub fn mark_async(&self) {
        self.async_flag.store(true, Ordering::Release);
    }

    /// Whether calling this function starts a task.
    pub fn is_async(&self) -> bool {
        self.async_flag.load(Ordering::Acquire)
    }

    /// The package capability scope that must be active while this function's
    /// body runs, when one was recorded at declaration time.
    pub fn package(&self) -> Option<&crate::capability::PackageCapability> {
        self.package.as_ref()
    }

    /// Attaches the declaration's contract clauses to this function value.
    pub fn with_contracts(self, needs: Vec<Expr>, guarantees: Vec<Expr>) -> Self {
        Self {
            needs: Arc::new(needs),
            guarantees: Arc::new(guarantees),
            ..self
        }
    }

    /// Records where the declaration carrying the contract clauses was written.
    pub fn with_contract_span(mut self, span: Span) -> Self {
        self.declaration_span = span;
        self
    }

    /// The span of the declaration that carries these contract clauses.
    pub fn declaration_span(&self) -> Span {
        self.declaration_span
    }

    /// The `needs` preconditions, in the order they were written.
    pub fn needs(&self) -> &[Expr] {
        &self.needs
    }

    /// The `guarantees` postconditions, in the order they were written.
    pub fn guarantees(&self) -> &[Expr] {
        &self.guarantees
    }

    /// Gives this function a memory of `capacity` entries, if it has none yet.
    /// The same function, able to read one more scope.
    ///
    /// The identity and the cache are kept, so a closure that is given a scope
    /// afterwards is still the one declaration's closure and still answers from
    /// the memory an `lru_cache` gave it. Used for a module's own functions:
    /// they are moved onto qualified names when the module finishes, so without
    /// this a body calling a sibling by its bare name would find nothing and
    /// fall through to the builtin of that spelling - see
    /// [`crate::bytecode::vm::BytecodeVm`] and the tree-walking
    /// [`crate::interpreter::Vm`], which keep the module's declarations in one
    /// scope all of its functions captured.
    pub fn with_captured_scope(self, scope: CapturedScope) -> Self {
        let mut captured: Captured = (*self.captured).clone();
        captured.push(scope);
        Self {
            captured: Arc::new(captured),
            ..self
        }
    }

    /// Attaches the module scope this function belongs to.
    ///
    /// Every function in the module shares the same immutable scope map, so a
    /// sibling returned from a module function or passed as a callback still
    /// carries the module's hidden variables and sibling functions after the
    /// caller's frame is gone.
    pub fn with_module_scope(mut self, scope: Arc<CapturedScope>) -> Self {
        if self.module_scope.is_none() {
            self.module_scope = Some(scope);
        }
        self
    }

    /// The module scope attached to this function, if it was declared in one.
    pub fn module_scope(&self) -> Option<&Arc<CapturedScope>> {
        self.module_scope.as_ref()
    }

    pub fn attach_cache(&self, capacity: usize) {
        if self.cache.get().is_none() {
            self.cache
                .set(Mutex::new(LruCache::new(capacity)))
                .expect("an empty cache slot accepts a cache");
        }
    }

    /// Gives this function an empty memory of `capacity` entries.
    pub fn with_cache(self, capacity: usize) -> Self {
        self.attach_cache(capacity);
        self
    }

    /// Whether this function has an `lru_cache` memory.
    pub fn has_cache(&self) -> bool {
        self.cache.get().is_some()
    }

    /// Drops every answer this function remembers, keeping its capacity.
    pub fn reset_cache(&self) {
        let Some(cache) = self.cache.get() else {
            return;
        };
        cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// The answer this function remembers for `args`, if any.
    pub fn cached(&self, args: &[Value]) -> Option<Value> {
        self.cached_entry(args).map(|(value, _)| value)
    }

    /// The answer and callee frame snapshot this function remembers for `args`,
    /// if any.
    pub fn cached_entry(&self, args: &[Value]) -> Option<(Value, CapturedScope)> {
        let cache = self.cache.get()?;
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .get_entry(args)
            .map(|entry| (entry.value, entry.frame))
    }

    /// Records `value` as this function's answer for `args`.
    ///
    /// A remembered answer can point back at this function, so filling a cache
    /// marks a cycle candidate for the automatic end-of-run pass.
    pub fn remember(&self, args: &[Value], value: Value) {
        self.remember_with_frame(args, value, CapturedScope::new());
    }

    /// Records `value` and the callee frame snapshot as this function's answer
    /// for `args`.
    pub fn remember_with_frame(&self, args: &[Value], value: Value, frame: CapturedScope) {
        let Some(cache) = self.cache.get() else {
            return;
        };
        remember_cycle_answer(cache, args, value, frame);
    }
}

/// Two function values are the same function when they were declared with the
/// same name and parameters and closed over equal bindings.
///
/// The body is not compared: `Stmt` has no equality, and every function value
/// built by one declaration shares that body anyway. Under capture-by-value two
/// closures from the same declaration over equal environments are the same
/// function value, which is what comparing them answers.
impl PartialEq for FunctionValue {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.params == other.params
            && self.captured == other.captured
            && same_module_scope(&self.module_scope, &other.module_scope)
    }
}

/// Two functions belong to the same module scope only when they share the one
/// scope handle. Comparing the maps structurally would walk every hidden value
/// and sibling on every comparison, and an `IndexMap`'s equality ignores
/// insertion order while its structural hash does not.
fn same_module_scope(
    left: &Option<Arc<CapturedScope>>,
    right: &Option<Arc<CapturedScope>>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

/// Attaches `scope` to every function reachable from `value`, including
/// functions held inside lists, records, and objects.
///
/// A function that already belongs to a nested module keeps its inner scope.
/// Container cycles are broken with an active-path set, and each container is
/// memoized by its shared handle so a DAG with many paths to one subtree is
/// walked once rather than once per path. The walk uses an explicit worklist
/// rather than Rust recursion, so arbitrarily deep container chains keep the
/// module scope without bounding the depth or risking a stack overflow.
pub(crate) fn attach_module_scope(value: Value, scope: &Arc<CapturedScope>) -> Value {
    enum Work {
        Enter(Value),
        BuildList { original: Value, address: usize },
        BuildRecord { original: Value, address: usize },
        BuildObject { original: Value, address: usize },
    }

    let fallback = value.clone();
    let mut work = vec![Work::Enter(value)];
    let mut results: Vec<Value> = Vec::new();
    let mut active: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut visited: std::collections::HashMap<usize, Value> = std::collections::HashMap::new();

    while let Some(item) = work.pop() {
        match item {
            Work::Enter(value) => match value.kind() {
                ValueKind::Function(function) => {
                    if function.module_scope.is_some() {
                        results.push(value);
                    } else {
                        let scoped = (*function).clone().with_module_scope(Arc::clone(scope));
                        results.push(Value::Function(Box::new(scoped)));
                    }
                }
                ValueKind::List(items) => {
                    let address = value
                        .heap_address()
                        .expect("a container value has a heap node");
                    if let Some(done) = visited.get(&address) {
                        results.push(done.clone());
                    } else if !active.insert(address) {
                        results.push(value);
                    } else {
                        let children: Vec<Value> = items.iter().cloned().collect();
                        work.push(Work::BuildList {
                            original: value,
                            address,
                        });
                        for child in children.into_iter().rev() {
                            work.push(Work::Enter(child));
                        }
                    }
                }
                ValueKind::Record(fields) => {
                    let address = value
                        .heap_address()
                        .expect("a container value has a heap node");
                    if let Some(done) = visited.get(&address) {
                        results.push(done.clone());
                    } else if !active.insert(address) {
                        results.push(value);
                    } else {
                        let children: Vec<Value> = fields.values().cloned().collect();
                        work.push(Work::BuildRecord {
                            original: value,
                            address,
                        });
                        for child in children.into_iter().rev() {
                            work.push(Work::Enter(child));
                        }
                    }
                }
                ValueKind::Object(object) => {
                    let address = value
                        .heap_address()
                        .expect("a container value has a heap node");
                    if let Some(done) = visited.get(&address) {
                        results.push(done.clone());
                    } else if !active.insert(address) {
                        results.push(value);
                    } else {
                        let children: Vec<Value> = object.fields.values().cloned().collect();
                        work.push(Work::BuildObject {
                            original: value,
                            address,
                        });
                        for child in children.into_iter().rev() {
                            work.push(Work::Enter(child));
                        }
                    }
                }
                _ => results.push(value),
            },
            Work::BuildList { original, address } => {
                let count = match original.kind() {
                    ValueKind::List(items) => items.len(),
                    _ => 0,
                };
                let children = results.split_off(results.len() - count);
                let changed = match original.kind() {
                    ValueKind::List(items) => items
                        .iter()
                        .zip(children.iter())
                        .any(|(old, new)| !new.ptr_eq(old)),
                    _ => false,
                };
                let result = if changed {
                    Value::list(children)
                } else {
                    original.clone()
                };
                active.remove(&address);
                visited.insert(address, result.clone());
                results.push(result);
            }
            Work::BuildRecord { original, address } => {
                let count = match original.kind() {
                    ValueKind::Record(fields) => fields.len(),
                    _ => 0,
                };
                let children = results.split_off(results.len() - count);
                let changed = match original.kind() {
                    ValueKind::Record(fields) => fields
                        .iter()
                        .zip(children.iter())
                        .any(|((_, old), new)| !new.ptr_eq(old)),
                    _ => false,
                };
                let result = if changed {
                    let mut transformed = Fields::new();
                    if let ValueKind::Record(fields) = original.kind() {
                        for ((name, _), next) in fields.iter().zip(children) {
                            transformed.insert(name.clone(), next);
                        }
                    }
                    Value::record(transformed)
                } else {
                    original.clone()
                };
                active.remove(&address);
                visited.insert(address, result.clone());
                results.push(result);
            }
            Work::BuildObject { original, address } => {
                let count = match original.kind() {
                    ValueKind::Object(object) => object.fields.len(),
                    _ => 0,
                };
                let children = results.split_off(results.len() - count);
                let changed = match original.kind() {
                    ValueKind::Object(object) => object
                        .fields
                        .iter()
                        .zip(children.iter())
                        .any(|((_, old), new)| !new.ptr_eq(old)),
                    _ => false,
                };
                let result = if changed {
                    let mut transformed = Fields::new();
                    let mut object_name = String::new();
                    if let ValueKind::Object(object) = original.kind() {
                        object_name = object.name.clone();
                        for ((name, _), next) in object.fields.iter().zip(children) {
                            transformed.insert(name.clone(), next);
                        }
                    }
                    Value::object(object_name, transformed)
                } else {
                    original.clone()
                };
                active.remove(&address);
                visited.insert(address, result.clone());
                results.push(result);
            }
        }
    }

    results.pop().unwrap_or(fallback)
}

/// Builds the scope a module function runs with from its shared module map.
///
/// The stored map holds raw functions so it cannot reference itself in a cycle;
/// each call makes a view whose functions carry the same module scope, so a
/// sibling obtained from it keeps the module's hidden variables and siblings
/// after being returned or passed as a callback. Containers inside the scope
/// receive the same scope recursively, so a helper stored in a list or record
/// reaches later siblings as one bound directly can. A function that already
/// belongs to an inner module keeps that scope.
pub(crate) fn module_runtime_scope(scope: &Arc<CapturedScope>) -> CapturedScope {
    scope
        .iter()
        .map(|(name, value)| (name.clone(), attach_module_scope(value.clone(), scope)))
        .collect()
}

/// Drops every `lru_cache` answer reachable from `value`.
///
/// A run starts with empty memories even when the VM still holds a function it
/// declared in an earlier run. The caches live in the function values now, so
/// clearing them means walking the bindings a program can still reach rather
/// than clearing one table on the VM.
pub fn reset_caches(value: &Value) {
    let mut seen = std::collections::HashSet::new();
    reset_caches_in(value, &mut seen);
}

fn reset_caches_in(value: &Value, seen: &mut std::collections::HashSet<usize>) {
    value.with_kind(|kind| match kind {
        ValueKind::Function(function) => {
            if !seen.insert(function.id) {
                return;
            }
            function.reset_cache();
            for scope in function.captured.iter() {
                for captured in scope.values() {
                    reset_caches_in(captured, seen);
                }
            }
            if let Some(scope) = &function.module_scope {
                for captured in scope.values() {
                    reset_caches_in(captured, seen);
                }
            }
        }
        ValueKind::List(items) => {
            if items.is_numeric() {
                return;
            }
            for item in items.iter() {
                reset_caches_in(item, seen);
            }
        }
        ValueKind::Record(fields) => {
            for field in fields.values() {
                reset_caches_in(field, seen);
            }
        }
        ValueKind::Object(object) => {
            for field in object.fields.values() {
                reset_caches_in(field, seen);
            }
        }
        _ => {}
    });
}

/// `2^53`, the largest magnitude at which every whole number is still held
/// exactly by an `f64`.
///
/// A Redblue `number` is an `f64`, so a wider integer is rounded on the way
/// in: `9007199254740993` reads as `9007199254740992`. Printing such a value
/// through the `i64` path would state a whole number the program never held, so
/// the display of a whole number outside this range uses the full `f64` form
/// instead.
pub const MAX_EXACT_INT: f64 = 9_007_199_254_740_992.0;

/// The words `say` prints for the three numbers that are not finite.
///
/// No Redblue program can produce one — `Value::number` rejects them — but
/// `Value::Number` is a public variant, so a Rust caller can build
/// `Value::Number(f64::NAN)` and the display still has to be defined.
pub fn non_finite_display(n: f64) -> Option<&'static str> {
    if n.is_finite() {
        None
    } else if n.is_nan() {
        Some("not a number")
    } else if n > 0.0 {
        Some("infinity")
    } else {
        Some("negative infinity")
    }
}

/// The short name of a number that is not finite, for error messages.
///
/// Only meaningful where `non_finite_display` would return `Some`: a finite
/// number has no such name and gives the empty string.
pub fn non_finite_name(n: f64) -> &'static str {
    if n.is_finite() {
        ""
    } else if n.is_nan() {
        "NaN"
    } else if n > 0.0 {
        "infinity"
    } else {
        "-infinity"
    }
}

/// The same policy as [`Value::number`], for a number that stays a number.
///
/// A loop counter is an `f64` and not a `Value`, but it is computed, so it is
/// held to the same rule: a step that overflows the counter fails rather than
/// leaving an infinity in it.
pub fn finite_number(n: f64, span: Span) -> Result<f64> {
    if n.is_finite() {
        Ok(n)
    } else {
        Err(Error::Runtime(
            format!("{} is not a finite number", non_finite_name(n)),
            span,
        ))
    }
}

/// The bound of a `for each x from <argument> ...` loop, refused when it is
/// not a number.
///
/// `from`, `to` and `by` are all bounds of the same arithmetic, so all three
/// are named in the failure. Silently skipping a loop whose bounds are text
/// would leave the reader with a program that runs and does nothing.
pub fn expect_range_number(value: &Value, argument: &str, span: Span) -> Result<f64> {
    match value.as_number() {
        Some(number) => Ok(number),
        None => Err(Error::Runtime(
            format!(
                "The '{}' value of a range loop must be a number, but it is {}",
                argument,
                value.type_name()
            ),
            span,
        )),
    }
}

/// The iterable of a `for each <variable> in <value>` loop, refused when it is
/// not a list.
///
/// A record, number, text, yes/no, nothing, function or object has no items to
/// draw, and skipping the loop would answer a question the program never asked.
/// Both VMs call this, so a non-list iterable is the same clean `Runtime` error
/// on either engine rather than zero silent turns.
pub fn expect_for_each_list(value: Value, span: Span) -> Result<SmallList> {
    match value.as_list() {
        Some(items) => Ok(items.clone()),
        None => Err(Error::Runtime(
            format!(
                "The 'for each' loop needs a list to draw its values from, but it was given {}",
                value.type_name()
            ),
            span,
        )),
    }
}

/// The number of turns a `repeat <count> times` loop takes.
///
/// A loop needs a whole number of turns, so the count — an `f64` like every
/// number — is turned into one here rather than by the `as i64` cast each VM
/// used with its own `_ => 0` beside it. Two engines that each narrowed a count
/// themselves agree only by accident, and the shapes a cast cannot answer are
/// the ones where they had least reason to:
///
/// - A count that is not a number is not a loop at all, and runs no times.
///   `for each` refuses a non-list iterable outright; `repeat` keeps zero turns
///   because its count is an arity, not a collection to draw from.
/// - A count is the number of *whole* turns before the fraction, so
///   `repeat 2.5 times` runs twice and `repeat -5 times` runs no times: there is
///   no turn before the first one for a negative count to be counted back from.
/// - A count past [`i64::MAX`] saturates rather than refusing, because the bound
///   on turns is [`crate::interpreter::MAX_ITERATIONS`] and not the width of this counter:
///   such a loop is stopped by the iteration cap, which names the limit that
///   stopped it, or left by a `break` on its first turn.
/// - A count that is not finite is refused by `finite_number`, the refusal
///   every computed number gets. A Redblue program cannot write one — the number
///   door refuses it before a loop ever sees it — so this is the second door, and
///   it is here so that the first one is not the only thing between a `NaN` and
///   a turn count.
///
/// Both VMs call this, so a count cannot be read two ways.
pub fn expect_repeat_count(value: &Value, span: Span) -> Result<i64> {
    let Some(count) = value.as_number() else {
        return Ok(0);
    };
    let count = finite_number(count, span)?;
    // `trunc` towards zero is what leaves `-5` at zero rather than at a negative
    // turn count, which a loop cannot have.
    let turns = count.trunc();
    if turns <= 0.0 {
        return Ok(0);
    }
    if turns >= i64::MAX as f64 {
        return Ok(i64::MAX);
    }
    Ok(turns as i64)
}

/// Whether a `for each x from current to end by step` range has another value
/// to visit.
///
/// The step's sign decides the direction: a positive step counts up while
/// `current <= end`, a negative one counts down while `current >= end`. A zero
/// step is not special-cased here — it never reaches `end`, so the caller's
/// iteration guard stops the loop, which is the same error a `while` that never
/// ends gives.
pub fn range_has_next(current: f64, end: f64, step: f64) -> bool {
    if step < 0.0 {
        current >= end
    } else {
        current <= end
    }
}

/// The heap-backed payloads a [`Value`] can hold.
///
/// This is the full tagged representation for values that carry a payload wider
/// than a machine word. It is deliberately not the type a program or the VM
/// stores: a [`Value`] is one machine word, holding the three inline scalars
/// (`Nothing`, `Number`, `YesNo`) directly and keeping every other variant in a
/// [`ValueKind`] behind a tagged [`HeapRc<CycleCell>`] pointer. `ValueKind` exists
/// so that variant data has a home behind that pointer, and it also supplies the
/// owned `kind()` snapshot callers match on.
#[derive(Debug, Clone)]
pub enum ValueKind {
    Nothing,
    Number(f64),
    Text(SmallString),
    YesNo(bool),
    List(SmallList),
    Record(Shared<Fields>),
    Object(Box<ObjectValue>),
    Function(Box<FunctionValue>),
    Builtin(String),
    /// A timezone-naive calendar date and time.
    ///
    /// There is no zone behind it: every component is read and written as the
    /// same wall-clock reading, so adding 24 hours is always one day and no
    /// daylight-saving transition can make an hour disappear. See SPEC.md §
    /// time for the stance.
    Date(Box<NaiveDateTime>),
    /// A signed span of time, as the difference between two dates.
    Duration(Box<TimeDelta>),
    /// An exact base-10 number, for money and other values an `f64` cannot
    /// hold exactly. See [`crate::decimal`].
    Decimal(Box<Decimal>),
    /// An exact arbitrary-precision integer, for values past the `2^53`
    /// precision boundary of a `number`. See [`crate::bigint`].
    BigInt(Box<BigInt>),
    /// A non-owning reference to another heap value, which never keeps its
    /// target alive and can be upgraded back to a strong value while it is
    /// still live. See [`WeakValue`].
    Weak(Box<WeakValue>),
}

/// A first-class weak reference to a heap-backed [`Value`].
///
/// The handle keeps the target's allocation header alive while it exists, but
/// not the target payload. Once the last strong handle drops, [`Self::is_alive`]
/// answers `false` and [`Self::upgrade`] returns `None`; a program sees
/// `nothing` from `upgrade`. A transient exclusive write guard is retried for a
/// bounded window before [`Self::upgrade`] gives up, so an in-place mutation
/// that ends promptly does not make a live target look dead. A detached list
/// transform or a destruction claim still answers `None` immediately. A weak
/// handle is not itself a cycle edge, so a parent/child cycle broken by a weak
/// child pointer reclaims without waiting for the trial-deletion collector.
pub struct WeakValue {
    handle: HeapWeak<CycleCell>,
}

impl WeakValue {
    /// Whether the target value still has at least one strong owner.
    pub fn is_alive(&self) -> bool {
        self.handle.strong_count() > 0
    }

    /// Upgrades this weak reference to a strong value while the target lives.
    pub fn upgrade(&self) -> Option<Value> {
        let handle = self.handle.upgrade()?;
        Some(Value::encode_heap_arc(handle))
    }

    /// Whether two weak handles name the same allocation.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.handle.as_ptr(), other.handle.as_ptr())
    }

    /// The target allocation address, which stays stable while this weak
    /// handle keeps the allocation header alive.
    pub fn target_address(&self) -> usize {
        self.handle.as_ptr() as usize
    }
}

impl Clone for WeakValue {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle.clone(),
        }
    }
}

impl fmt::Debug for WeakValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "weak({})", if self.is_alive() { "yes" } else { "no" })
    }
}

/// A Redblue runtime value: one machine word, NaN-boxed.
///
/// `Value` is a `u64`. The `Nothing`, `YesNo` and `Number` scalars live
/// entirely inside that word: `Nothing` and `YesNo` use reserved quiet-NaN tags
/// (`TAG_NOTHING`, `TAG_YESNO`), any NaN number canonicalizes to
/// `CANONICAL_NAN_BITS` so it cannot collide with a tag, and every other float
/// (`-0.0`, the infinities and subnormals included) stores its raw IEEE-754 bits.
/// Constructing a scalar therefore performs no heap allocation and reading one
/// never dereferences a pointer.
///
/// Every other variant is stored in a [`ValueKind`] inside an `Arc` cell. When
/// the node address is 8-byte aligned and fits in 51 bits, the word points to
/// it directly behind `TAG_HEAP` (the low 48 bits of the address shifted past
/// alignment). A host whose allocator returns a high-mapped address (for
/// example 52-bit AArch64 or 57-bit LA57 virtual addresses) beyond that range
/// does not abort: the node is instead stored behind `TAG_HEAP_INDIRECT` as a
/// 48-bit index into a side table of live nodes. Normal 48-bit hosts never
/// touch that table. The shared pointer makes reads cheap clones and preserves
/// copy-on-write: [`Value::kind_mut`] installs a fresh node before handing out
/// a write, and [`Value::append`] only grows the list through that copy. The
/// cell carries the collector's link so a record/function cycle can be
/// reclaimed without a tracing collector's root scan.
///
/// The `PhantomData<HeapRc<CycleCell>>` field ties `Value`'s auto traits
/// (`Send`/`Sync`) to the `CycleCell` the raw tagged pointer reconstitutes.
/// It is zero-sized, so it changes neither the eight-byte layout nor any
/// encoding. The pointer is stored as `u64` and reconstituted to `Arc` only
/// while the handle owns a live strong count.
///
/// Every constructor below is named after the variant it builds, so
/// `Value::Number(1.0)` and `Value::Text(..)` read exactly as they did when
/// `Value` was the enum itself. Numbers are `f64`s and keep their IEEE-754
/// semantics (`NaN != NaN`, `-0.0 == 0.0` with the sign bit stored, exact
/// 53-bit integer boundaries); the `Value::number` guarded constructor refuses a
/// non-finite value with a clean error. The custom [`Drop`] dismantles a deeply
/// nested heap graph iteratively without recursing through the call stack; an
/// inline scalar's drop is a no-op.
pub struct Value(u64, PhantomData<HeapRc<CycleCell>>);

const _: () = assert!(std::mem::size_of::<Value>() == 8);

/// Tag bits reserved in the quiet-NaN space for inline scalar payloads.
///
/// A stored float is raw IEEE-754 bits except when it is a NaN: every NaN is
/// canonicalized to [`CANONICAL_NAN_BITS`], whose top sixteen bits (`0x7FF8`)
/// are not one of the tags below. The tags therefore never collide with any
/// stored number, including `-0.0`, the infinities and subnormals.
const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
const TAG_NOTHING: u64 = 0x7FF9_0000_0000_0000;
const TAG_YESNO: u64 = 0x7FFA_0000_0000_0000;
const TAG_HEAP: u64 = 0x7FFB_0000_0000_0000;
const TAG_HEAP_INDIRECT: u64 = 0x7FFC_0000_0000_0000;
const PAYLOAD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const CANONICAL_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

impl Value {
    const fn from_word(word: u64) -> Value {
        Value(word, PhantomData)
    }

    fn encode_number(number: f64) -> u64 {
        if number.is_nan() {
            CANONICAL_NAN_BITS
        } else {
            number.to_bits()
        }
    }

    /// Packs an address directly behind `TAG_HEAP` when it fits the payload.
    ///
    /// A node address that does not fit (a high-mapped host address or an
    /// unexpected alignment) returns `None` instead of aborting; the caller
    /// routes it through the indirect side table.
    fn try_encode_inline_heap_address(address: u64) -> Option<u64> {
        if address & 7 == 0 && address >> 51 == 0 {
            Some(TAG_HEAP | (address >> 3))
        } else {
            None
        }
    }

    fn encode_heap_ptr(pointer: *const CycleCell) -> u64 {
        Self::encode_heap_ptr_with_mode(pointer, false)
    }

    fn encode_heap_ptr_with_mode(pointer: *const CycleCell, force_indirect: bool) -> u64 {
        let address = pointer as usize as u64;
        if !force_indirect {
            if let Some(word) = Self::try_encode_inline_heap_address(address) {
                return word;
            }
        }
        if force_indirect && Self::try_encode_inline_heap_address(address).is_some() {
            FORCED_INDIRECT_HEAP_NODE_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        register_indirect_heap_node(pointer)
    }

    fn encode_heap_arc(handle: HeapRc<CycleCell>) -> Value {
        track_live_heap_node(&handle);
        Value::from_word(Self::encode_heap_ptr(HeapRc::into_raw(handle)))
    }

    #[inline]
    fn heap_ptr(&self) -> Option<*const CycleCell> {
        let tag = self.0 & TAG_MASK;
        if tag == TAG_HEAP {
            Some(((self.0 & PAYLOAD_MASK) << 3) as *const CycleCell)
        } else if tag == TAG_HEAP_INDIRECT {
            Some(lookup_indirect_heap_node(self.0 & PAYLOAD_MASK))
        } else {
            None
        }
    }

    fn heap_address(&self) -> Option<usize> {
        self.heap_ptr().map(|pointer| pointer as usize)
    }

    fn inline_kind(&self) -> Option<ValueKind> {
        let tag = self.0 & TAG_MASK;
        if tag == TAG_NOTHING {
            Some(ValueKind::Nothing)
        } else if tag == TAG_YESNO {
            Some(ValueKind::YesNo((self.0 & 1) != 0))
        } else if tag == TAG_HEAP || tag == TAG_HEAP_INDIRECT {
            None
        } else {
            Some(ValueKind::Number(f64::from_bits(self.0)))
        }
    }

    #[inline]
    pub(crate) fn with_kind<R>(&self, visit: impl FnOnce(&ValueKind) -> R) -> R {
        if let Some(pointer) = self.heap_ptr() {
            // SAFETY: this handle keeps the cell alive for the borrow, and the
            // collector never writes a reachable node.
            visit(unsafe { &*(*pointer).get() })
        } else {
            let kind = self
                .inline_kind()
                .expect("a non-heap value has an inline kind");
            visit(&kind)
        }
    }

    fn with_heap_arc<R>(&self, visit: impl FnOnce(&HeapRc<CycleCell>) -> R) -> Option<R> {
        let pointer = self.heap_ptr()?;
        // SAFETY: the handle is live, so reconstructing an `Arc` from its raw
        // pointer is valid; `ManuallyDrop` keeps the borrow from changing the
        // strong count.
        let handle = unsafe { ManuallyDrop::new(HeapRc::from_raw(pointer)) };
        Some(visit(&handle))
    }

    fn heap_arc(&self) -> Option<HeapRc<CycleCell>> {
        let pointer = self.heap_ptr()?;
        record_rc_operation();
        // SAFETY: the handle is live; the explicit increment balances the
        // clone we hand back.
        unsafe {
            HeapRc::increment_strong_count(pointer);
            Some(HeapRc::from_raw(pointer))
        }
    }

    fn take_heap_handle(&mut self) -> Option<HeapRc<CycleCell>> {
        let pointer = self.heap_ptr()?;
        self.0 = TAG_NOTHING;
        // SAFETY: the caller gave up the handle stored in this value.
        Some(unsafe { HeapRc::from_raw(pointer) })
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        if let Some(pointer) = self.heap_ptr() {
            record_rc_operation();
            // SAFETY: the source handle is alive, so incrementing its count is
            // a valid clone of the shared node.
            unsafe { HeapRc::increment_strong_count(pointer) };
        }
        Value::from_word(self.0)
    }
}

/// Moves a child's backing handle out of its [`Value`] without running
/// [`Value::drop`], so the dismantling loop owns every child. Inline scalars
/// hold no heap node and answer `None`.
fn take_handle(value: Value) -> Option<HeapRc<CycleCell>> {
    let pointer = value.heap_ptr()?;
    std::mem::forget(value);
    // SAFETY: the value owned one strong handle and is not dropped again.
    Some(unsafe { HeapRc::from_raw(pointer) })
}

/// Releases the value graph without recursing through the call stack.
///
/// Dropping a 20,000-deep chain of lists would otherwise put one `Drop` frame
/// on the stack per level (`Value` -> `ValueKind` -> `SmallList` -> `Value`)
/// and abort the process. Instead, when this handle is the last owner, its
/// children are moved into an explicit work list and released one by one; a
/// handle that still has another owner just decrements its count. Inline
/// scalars own no heap node, so their drop is a no-op.
impl Drop for Value {
    fn drop(&mut self) {
        let Some(pointer) = self.heap_ptr() else {
            return;
        };
        record_rc_operation();
        // SAFETY: this value owned one strong handle to the cell.
        let handle = unsafe { HeapRc::from_raw(pointer) };
        let is_leaf = matches!(
            // SAFETY: this handle keeps the cell alive for the read.
            unsafe { &*handle.get() },
            ValueKind::Nothing
                | ValueKind::Number(_)
                | ValueKind::Text(_)
                | ValueKind::YesNo(_)
                | ValueKind::Builtin(_)
                | ValueKind::Date(_)
                | ValueKind::Duration(_)
                | ValueKind::Decimal(_)
                | ValueKind::BigInt(_)
                | ValueKind::Weak(_)
        );
        if is_leaf {
            drop(handle);
            return;
        }
        dismantle(handle);
    }
}

/// Releases one owned value node, harvesting every child into an explicit work
/// list instead of letting nested `Drop` glue recurse.
fn dismantle(handle: HeapRc<CycleCell>) {
    let mut work: Vec<HeapRc<CycleCell>> = vec![handle];
    while let Some(handle) = work.pop() {
        // `None` means another owner remains; consuming the handle released
        // this reference and the other owner will destroy the payload later.
        let address = HeapRc::as_ptr(&handle);
        let Ok(cell) = HeapRc::into_inner(handle) else {
            continue;
        };
        let kind = cell.into_inner(address);
        note_dropped_node_edges(&kind);
        match kind {
            ValueKind::List(mut list) => list.take_items_into(&mut work),
            ValueKind::Record(fields) => match Shared::into_inner(fields) {
                Ok(fields) => {
                    for (_, value) in fields {
                        if let Some(handle) = take_handle(value) {
                            work.push(handle);
                        }
                    }
                }
                Err(fields) => drop(fields),
            },
            ValueKind::Object(object) => {
                let ObjectValue { name: _, fields } = *object;
                match Shared::into_inner(fields) {
                    Ok(fields) => {
                        for (_, value) in fields {
                            if let Some(handle) = take_handle(value) {
                                work.push(handle);
                            }
                        }
                    }
                    Err(fields) => drop(fields),
                }
            }
            ValueKind::Function(function) => {
                let FunctionValue {
                    id: _,
                    name: _,
                    params: _,
                    body: _,
                    captured,
                    cache,
                    needs: _,
                    guarantees: _,
                    declaration_span: _,
                    package: _,
                    async_flag: _,
                    module_scope,
                } = *function;
                match Arc::try_unwrap(captured) {
                    Ok(scopes) => {
                        for scope in scopes {
                            for (_, value) in scope {
                                if let Some(handle) = take_handle(value) {
                                    work.push(handle);
                                }
                            }
                        }
                    }
                    Err(captured) => drop(captured),
                }
                if let Some(scope) = module_scope {
                    match Arc::try_unwrap(scope) {
                        Ok(scope) => {
                            for (_, value) in scope {
                                if let Some(handle) = take_handle(value) {
                                    work.push(handle);
                                }
                            }
                        }
                        Err(scope) => drop(scope),
                    }
                }
                if let Some(cache) = Arc::try_unwrap(cache)
                    .ok()
                    .and_then(|slot| slot.into_inner())
                {
                    let cache = cache
                        .into_inner()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for (args, entry) in cache.into_entries() {
                        for value in args {
                            if let Some(handle) = take_handle(value) {
                                work.push(handle);
                            }
                        }
                        if let Some(handle) = take_handle(entry.value) {
                            work.push(handle);
                        }
                        for (_, value) in entry.frame {
                            if let Some(handle) = take_handle(value) {
                                work.push(handle);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// SmallList helper used by `dismantle` to move items out without dropping
/// them; see `SmallList::take_items_into`.
impl SmallList {
    /// Moves every item into `work` as a backing handle, leaving this list
    /// empty so its own destructor has nothing left to drop.
    fn take_items_into(&mut self, work: &mut Vec<HeapRc<CycleCell>>) {
        if self.is_numeric() {
            let handle = unsafe {
                let handle = std::ptr::read(&self.repr.numeric);
                self.repr = Self::inline_repr(std::array::from_fn(|_| MaybeUninit::uninit()), 0);
                ManuallyDrop::into_inner(handle)
            };
            // Unboxed numeric storage has only primitive leaves, so releasing
            // it never needs to push child handles onto the dismantle worklist.
            drop(handle);
            return;
        }
        if self.is_heap() {
            let handle = unsafe {
                // Move the shared handle out, then overwrite the union with an
                // empty inline list so `SmallList::drop` sees no heap payload.
                let handle = std::ptr::read(&self.repr.heap);
                self.repr = Self::inline_repr(std::array::from_fn(|_| MaybeUninit::uninit()), 0);
                ManuallyDrop::into_inner(handle)
            };
            match Shared::into_inner(handle) {
                Ok(items) => {
                    for value in items {
                        if let Some(handle) = take_handle(value) {
                            work.push(handle);
                        }
                    }
                }
                Err(handle) => drop(handle),
            }
            return;
        }
        let inline = unsafe { &mut self.repr.inline };
        let len = inline.len as usize;
        inline.len = 0;
        let pointer = inline.items.as_mut_ptr() as *mut Value;
        for index in 0..len {
            // SAFETY: only the first `len` slots were initialized, and `len` is
            // now zero so the inline destructor will not drop them again.
            let value = unsafe { std::ptr::read(pointer.add(index)) };
            if let Some(handle) = take_handle(value) {
                work.push(handle);
            }
        }
    }
}

/// Lets a `match` on `Option<Value>` or `Option<&Value>` see the variants, so a
/// pattern reads `Some(ValueKind::Text(..))` just as `Some(Value::Text(..))`
/// did when `Value` was the enum itself.
pub trait ValueKindOption {
    type Output;
    fn kind(self) -> Self::Output;
}

impl ValueKindOption for Option<&Value> {
    type Output = Option<ValueKind>;
    fn kind(self) -> Self::Output {
        self.map(Value::kind)
    }
}

impl<'a> ValueKindOption for Option<&'a mut Value> {
    type Output = Option<KindMut<'a>>;
    /// A mutable borrow, so this has write intent: it goes through
    /// [`Value::kind_mut`] and copies a shared variant before handing out the
    /// write. A caller that only wants to *read* a variant must take the
    /// `Option<&Value>` implementation above instead, which borrows without
    /// touching the allocator.
    fn kind(self) -> Self::Output {
        self.map(Value::kind_mut)
    }
}

impl ValueKindOption for Option<Value> {
    type Output = Option<ValueKind>;
    fn kind(self) -> Self::Output {
        self.map(Value::into_kind)
    }
}

/// An object's type name and its fields.
///
/// Behind a box so the [`Value`] enum stays small: the name is a `String` and
/// the fields are shared, which would otherwise make every `Value` as wide as
/// the widest object.
#[derive(Debug, Clone)]
pub struct ObjectValue {
    /// The object's type name, spelled at its declaration.
    pub name: String,
    /// The object's fields, shared with every copy of the value.
    pub fields: Shared<Fields>,
}

/// Value equality, with one exception to structural comparison: two deques
/// made by `collections` compare by the items they hold, in order.
///
/// A deque's `front` and `back` are persistent stack trees, and the same
/// sequence can be split across them differently depending on how it was built.
/// Comparing those fields structurally would make a deque from
/// `collections.deque([1, 2])` unequal to one made by two `push_right` calls,
/// leaking the construction history through `is`, `==`, Counter keys and
/// `collections.get`. The runtime answers the logical comparison; an object that
/// is not a well-formed deque falls back to the structural rule below.
///
/// The structural comparison itself is `structural_eq`, which is coinductive
/// and iterative: a record can reach itself through a field holding a function
/// whose captured scope holds the record again (a host embedding the runtime
/// can build such a graph, and `lru_cache` answers can close one), and a
/// structure can be nested deeper than the call stack. Comparing either used to
/// overflow the stack.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        structural_eq(self, other)
    }
}

/// Whether two values are structurally equal, coinductively.
///
/// The two values are walked in lockstep with an explicit work list rather than
/// by recursion, so how deeply they nest is bounded by memory instead of by the
/// call stack. A pair of containers already being compared is assumed equal
/// when it is reached again: that is what lets a self-referential record, or
/// two separately built cycles of the same shape, answer `true` instead of
/// descending into the cycle forever, while two cycles that differ anywhere
/// still answer `false` when the walk reaches the difference.
///
/// Equality of a record or object's fields is order-independent, matching
/// `IndexMap`'s own equality: the same names with the same values compare
/// equal whichever order the fields were written in.
pub(crate) fn structural_eq(left: &Value, right: &Value) -> bool {
    let mut work: Vec<EqTask> = Vec::new();
    // Only the pairs on the current path are remembered. A pair reached again
    // while it is still being compared is a cycle and is assumed equal; a pair
    // reached twice along different branches is simply compared twice. The set
    // is therefore bounded by the nesting depth, not by the number of
    // containers, so a wide value pays no cycle bookkeeping at all. An empty
    // `Vec` and `HashSet` allocate nothing, so scalar and identity comparisons
    // still allocate no work buffers.
    let mut active: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    if !step_eq(left, right, &mut work, &mut active) {
        return false;
    }
    while let Some(task) = work.pop() {
        match task {
            EqTask::Leave(pair) => {
                active.remove(&pair);
            }
            EqTask::Compare(left, right) => {
                if !step_eq(&left, &right, &mut work, &mut active) {
                    return false;
                }
            }
        }
    }
    true
}

/// A pending step in the iterative [`structural_eq`] walk.
enum EqTask {
    /// Compare this pair, queueing its children.
    Compare(Value, Value),
    /// The pair's whole subtree has been compared, so it is no longer on the
    /// path and can be entered again without looking like a cycle.
    Leave((usize, usize)),
}

/// Compares one pair for [`structural_eq`], queueing its children instead of
/// recursing into them.
fn step_eq(
    left: &Value,
    right: &Value,
    work: &mut Vec<EqTask>,
    active: &mut std::collections::HashSet<(usize, usize)>,
) -> bool {
    let left_identity = value_node_identity(left);
    let right_identity = value_node_identity(right);
    let (left_value, right_value) = (left, right);
    // Borrow both variants for the comparison: cloning each kind into an owned
    // snapshot would atomically bump and drop every container handle on every
    // step, defeating uniqueness fast paths for no benefit.
    left.with_kind(|left_kind| {
        right.with_kind(|right_kind| match (left_kind, right_kind) {
            (ValueKind::Nothing, ValueKind::Nothing) => true,
            (ValueKind::Number(left), ValueKind::Number(right)) => left == right,
            (ValueKind::Text(left), ValueKind::Text(right)) => left == right,
            (ValueKind::YesNo(left), ValueKind::YesNo(right)) => left == right,
            (ValueKind::List(left), ValueKind::List(right)) => {
                // One storage allocation means one list: no walk or visited entry
                // is needed.
                if left_identity.is_some() && left_identity == right_identity {
                    return true;
                }
                if left.len() != right.len() {
                    return false;
                }
                if !enter_pair(left_identity, right_identity, work, active) {
                    return true;
                }
                work.extend(
                    left.iter()
                        .cloned()
                        .zip(right.iter().cloned())
                        .map(|(left, right)| EqTask::Compare(left, right)),
                );
                true
            }
            (ValueKind::Record(left), ValueKind::Record(right)) => {
                if Shared::ptr_eq(left, right) {
                    return true;
                }
                if left.len() != right.len() {
                    return false;
                }
                if !enter_pair(left_identity, right_identity, work, active) {
                    return true;
                }
                queue_scope(left, right, work)
            }
            (ValueKind::Object(object), ValueKind::Text(text)) => {
                crate::path::object_text(&object.name, &object.fields) == Some(text.as_str())
            }
            (ValueKind::Text(text), ValueKind::Object(object)) => {
                crate::path::object_text(&object.name, &object.fields) == Some(text.as_str())
            }
            (ValueKind::Object(left), ValueKind::Object(right)) => {
                if left.name == right.name && Shared::ptr_eq(&left.fields, &right.fields) {
                    return true;
                }
                if left.name == "deque" && right.name == "deque" {
                    if let Some(equal) = crate::runtime::deques_equal(left_value, right_value) {
                        return equal;
                    }
                }
                if left.name != right.name || left.fields.len() != right.fields.len() {
                    return false;
                }
                if !enter_pair(left_identity, right_identity, work, active) {
                    return true;
                }
                queue_scope(&left.fields, &right.fields, work)
            }
            (ValueKind::Function(left), ValueKind::Function(right)) => {
                if left.name != right.name
                    || left.params != right.params
                    || left.captured.len() != right.captured.len()
                {
                    return false;
                }
                if !same_module_scope(&left.module_scope, &right.module_scope) {
                    return false;
                }
                if Arc::ptr_eq(&left.captured, &right.captured) {
                    return true;
                }
                if !enter_pair(left_identity, right_identity, work, active) {
                    return true;
                }
                left.captured
                    .iter()
                    .zip(right.captured.iter())
                    .all(|(left, right)| queue_scope(left, right, work))
            }
            (ValueKind::Builtin(left), ValueKind::Builtin(right)) => left == right,
            (ValueKind::Date(left), ValueKind::Date(right)) => left == right,
            (ValueKind::Duration(left), ValueKind::Duration(right)) => left == right,
            (ValueKind::Decimal(left), ValueKind::Decimal(right)) => left == right,
            (ValueKind::BigInt(left), ValueKind::BigInt(right)) => left == right,
            (ValueKind::Weak(left), ValueKind::Weak(right)) => left.ptr_eq(right),
            (ValueKind::BigInt(left), ValueKind::Number(right)) => {
                crate::runtime::compare_bigint_number(left, *right)
                    == Some(std::cmp::Ordering::Equal)
            }
            (ValueKind::Number(right), ValueKind::BigInt(left)) => {
                crate::runtime::compare_bigint_number(left, *right)
                    == Some(std::cmp::Ordering::Equal)
            }
            _ => false,
        })
    })
}

/// Marks a pair of containers as being compared, answering `false` when the
/// pair is already on the current path and may therefore be assumed equal.
///
/// The matching [`EqTask::Leave`] is pushed before the caller queues the pair's
/// children, so it is popped after them: the pair stays on the path for exactly
/// the subtree it covers.
///
/// A `ValueKind` borrowed from a value lives inside its `Arc` and does not move
/// while the top-level pair is held, so [`value_node_identity`] stays fixed for the
/// whole walk, and every container the walk reaches is kept alive by the value
/// it was reached through.
fn enter_pair(
    left: Option<usize>,
    right: Option<usize>,
    work: &mut Vec<EqTask>,
    active: &mut std::collections::HashSet<(usize, usize)>,
) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            let pair = (left, right);
            if !active.insert(pair) {
                return false;
            }
            work.push(EqTask::Leave(pair));
            true
        }
        _ => true,
    }
}

/// Queues one pair of value pairs for every field name both maps share.
///
/// Field order is not compared, matching `IndexMap`'s own equality. Both maps
/// must hold the same number of fields: a scope that is a strict subset of
/// the other is a different scope and must not compare equal (the `Record` and
/// `Object` callers check this first, and the `Function` arm relies on this
/// check for each captured scope pair).
///
/// The parameter is the underlying `IndexMap` so both a record's [`Fields`] and
/// a function's captured [`CapturedScope`] compare through the same walk.
fn queue_scope(
    left: &IndexMap<String, Value>,
    right: &IndexMap<String, Value>,
    work: &mut Vec<EqTask>,
) -> bool {
    if left.len() != right.len() {
        return false;
    }
    for (name, value) in left.iter() {
        let Some(other) = right.get(name) else {
            return false;
        };
        work.push(EqTask::Compare(value.clone(), other.clone()));
    }
    true
}

/// The process-unique identity of one heap-backed [`Value`] allocation.
///
/// Cloning a `Value` shares its underlying `CycleCell`, so every copy of a
/// handle token keeps the same identity while a separately constructed value
/// with the same shape never can. Inline scalars own no allocation and have no
/// process-unique identity; callers pass heap-backed values (the channel
/// markers and window tokens this authenticates are objects) and this panics
/// with a clear message if handed a scalar instead of inventing an identity
/// from its inline bits.
pub(crate) fn value_identity(value: &Value) -> usize {
    value
        .heap_address()
        .expect("value_identity requires a heap-backed value, not an inline scalar")
}

/// A process-unique address for a container value, or `None` for a scalar.
///
/// Used to recognise a pair the equality walk has already assumed equal, and by
/// the runtime's mixed-kind scan for the same purpose. An inline list is
/// identified by the node that owns it, which only the value itself knows.
pub(crate) fn value_node_identity(value: &Value) -> Option<usize> {
    value.with_kind(|kind| match kind {
        ValueKind::List(items) => Some(if items.is_numeric() || items.is_heap() {
            items.identity(kind)
        } else {
            value_identity(value)
        }),
        ValueKind::Record(fields) => Some(Shared::as_ptr(fields) as *const () as usize),
        ValueKind::Object(object) => Some(Shared::as_ptr(&object.fields) as *const () as usize),
        ValueKind::Function(function) => {
            Some(Arc::as_ptr(&function.captured) as *const () as usize)
        }
        _ => None,
    })
}

/// Storage a list or a record's contents live in, shared rather than owned.
///
/// This is the one place Redblue's value semantics are implemented, and the
/// reason a *copy* of a list is not a *traversal* of it. Every value a program
/// binds is copied when it is read — a variable read, an argument, a returned
/// value — and with an owned `Vec` each of those copies walked the whole list,
/// so a loop that indexes a list of n cost n per index and a loop that appended
/// to one cost n per append. Redblue has no way to observe the difference: an
/// append still produces a new list for every other binding to see, because
/// [`Arc::make_mut`] copies whenever the storage is shared and only writes
/// through when the value holds the last handle.
///
/// The rule that keeps the meaning of a program unchanged is therefore: **read
/// by cloning the handle, write through [`Shared::make_mut`] and never through
/// `&mut`**. A `&mut Vec` reaching an element of a shared list is the one way
/// to make a change a program cannot see through the name it made it with.
///
/// [`Shared`] is the runtime's intrusive reference-counted handle (see
/// [`crate::intrusive`]): its control block is a header embedded immediately
/// before the payload, so [`Shared::is_unique`] is one atomic load beside the
/// data rather than a second pointer hop.
pub use crate::intrusive::Shared;

/// How many bytes a [`SmallString`] can hold without allocating.
pub const SMALL_STRING_CAPACITY: usize = 24;

/// How many items a [`SmallList`] can hold without allocating.
///
/// Two is the largest inline list that fits in the same 24-byte payload a text
/// value uses. A four-item array would be 32 bytes and push
/// `size_of::<ValueKind>()` from 32 to 40, growing every heap-backed container
/// node to make short lists cheaper. Inline scalars are stored in the word
/// itself and pay neither size, so the capacity stays at two.
pub const SMALL_LIST_CAPACITY: usize = 2;

/// A byte that never appears in valid UTF-8, used as the inline end marker.
///
/// An inline string stores its bytes first and fills the rest of the slot with
/// this marker, so its length is the index of the first marker. Valid UTF-8
/// cannot contain `0xFF`, so no real byte can be mistaken for the end.
const SMALL_STRING_PAD: u8 = 0xFF;

/// A byte that never appears in valid UTF-8, used to mark the heap variant.
///
/// The heap variant stores a `Box<str>` in the first bytes of the slot and puts
/// this marker in the last byte. An inline slot never holds it: its content is
/// valid UTF-8 and its unused tail is [`SMALL_STRING_PAD`].
const SMALL_STRING_HEAP: u8 = 0xFE;

/// The union that keeps a [`SmallString`] one [`SMALL_STRING_CAPACITY`] slot
/// wide whatever it holds.
///
/// The inline array is the widest field, so `size_of::<SmallString>()` is the
/// capacity (24) rather than the capacity plus a discriminant. That matters:
/// a [`SmallString`] is stored directly in [`ValueKind`], and a separate tag
/// would grow *every* value's allocation, including a bare number's.
/// The growable heap backing of a long [`SmallString`].
///
/// `SmallString` is a 24-byte slot, so the pointer, length and capacity fill
/// the slot exactly on a 64-bit target. The heap marker lives in the top byte
/// of the capacity word (capacities are far below 2^56) and never collides
/// with a valid UTF-8 inline string, whose final byte cannot be `0xFE`.
#[repr(C)]
struct HeapText {
    ptr: *mut u8,
    len: usize,
    cap: usize,
}

// SAFETY: a HeapText owns its byte buffer exactly like a `Vec<u8>`/`Box<str>`.
// A shared `Value` only ever lends immutable `&str` views; mutation requires an
// exclusive handle (`try_lock_exclusive`) or a copy-on-write clone, so moving or
// sharing the bytes between threads is as sound as `Box<str>`.
unsafe impl Send for HeapText {}
unsafe impl Sync for HeapText {}

const HEAP_CAP_MASK: usize = if usize::BITS == 64 {
    usize::MAX >> 8
} else {
    usize::MAX
};

#[repr(C)]
union SmallStringRepr {
    inline: [u8; SMALL_STRING_CAPACITY],
    heap: std::mem::ManuallyDrop<HeapText>,
}

/// A text value that keeps short UTF-8 strings inline instead of on the heap.
///
/// A short string does not need a `String` buffer it used to own: the bytes
/// fit in the [`ValueKind`] that is already allocated behind the [`Value`]
/// handle, so the second allocation every `Value::Text` used to perform is
/// gone. A string longer than [`SMALL_STRING_CAPACITY`] falls back to a
/// growable heap buffer, so unique-owner concatenation appends into the same
/// allocation whenever capacity remains.
pub struct SmallString {
    repr: SmallStringRepr,
}

impl SmallString {
    /// An empty inline string.
    pub fn new() -> Self {
        Self {
            repr: SmallStringRepr {
                inline: [SMALL_STRING_PAD; SMALL_STRING_CAPACITY],
            },
        }
    }

    /// Whether the heap variant is live.
    fn is_heap(&self) -> bool {
        // Every byte of the union is initialized by every constructor, so
        // reading the inline view only reads initialized storage.
        unsafe { self.repr.inline[SMALL_STRING_CAPACITY - 1] == SMALL_STRING_HEAP }
    }

    /// The live length of the inline variant.
    fn inline_len(&self) -> usize {
        unsafe {
            self.repr
                .inline
                .iter()
                .position(|&byte| byte == SMALL_STRING_PAD)
                .unwrap_or(SMALL_STRING_CAPACITY)
        }
    }

    /// The pointer, length and capacity of the heap variant.
    ///
    /// # Safety
    ///
    /// Only call when [`SmallString::is_heap`] is true.
    unsafe fn heap_parts(&self) -> (*mut u8, usize, usize) {
        let heap: &HeapText = &self.repr.heap;
        (heap.ptr, heap.len, heap.cap & HEAP_CAP_MASK)
    }

    /// Installs a growable heap allocation, writing the variant marker.
    fn set_heap_vec(&mut self, mut bytes: Vec<u8>) {
        let ptr = bytes.as_mut_ptr();
        let len = bytes.len();
        let cap = bytes.capacity();
        std::mem::forget(bytes);
        let mut repr = SmallStringRepr {
            heap: std::mem::ManuallyDrop::new(HeapText { ptr, len, cap }),
        };
        unsafe {
            let raw = &mut repr as *mut SmallStringRepr as *mut u8;
            *raw.add(SMALL_STRING_CAPACITY - 1) = SMALL_STRING_HEAP;
        }
        self.repr = repr;
    }

    /// Moves `text` into the heap variant, writing the variant marker.
    fn set_heap(&mut self, text: String) {
        self.set_heap_vec(text.into_bytes());
    }

    /// Reconstructs the growable byte buffer, taking ownership out of `self`.
    ///
    /// # Safety
    ///
    /// Only call when [`SmallString::is_heap`] is true and the caller replaces
    /// `self`'s representation before using it again.
    unsafe fn take_heap_vec(&mut self) -> Vec<u8> {
        let (ptr, len, cap) = self.heap_parts();
        Vec::from_raw_parts(ptr, len, cap)
    }

    /// The text, whichever variant holds it.
    pub fn as_str(&self) -> &str {
        if self.is_heap() {
            let (ptr, len, _) = unsafe { self.heap_parts() };
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
            // Every constructor stores bytes from a `&str`/`String`, so the
            // buffer is valid UTF-8 by construction.
            debug_assert!(std::str::from_utf8(bytes).is_ok());
            unsafe { std::str::from_utf8_unchecked(bytes) }
        } else {
            let len = self.inline_len();
            let bytes = unsafe { &self.repr.inline };
            debug_assert!(
                std::str::from_utf8(&bytes[..len]).is_ok(),
                "inline text is copied from valid UTF-8"
            );
            unsafe { std::str::from_utf8_unchecked(&bytes[..len]) }
        }
    }

    /// A growable capacity for a long string, leaving spare room so the first
    /// in-place concatenations need no reallocation.
    fn capacity_for(len: usize) -> usize {
        len.saturating_add((len / 2).max(16))
    }

    /// Appends `text`, staying inline while the result fits and spilling to a
    /// growable heap buffer once it does not.
    pub fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.is_heap() {
            let used = self.inline_len();
            let total = used + text.len();
            if total <= SMALL_STRING_CAPACITY {
                unsafe {
                    self.repr.inline[used..total].copy_from_slice(text.as_bytes());
                }
                return;
            }
            let capacity = Self::capacity_for(total);
            let mut bytes = Vec::with_capacity(capacity);
            bytes.extend_from_slice(&unsafe { self.repr.inline }[..used]);
            bytes.extend_from_slice(text.as_bytes());
            self.set_heap_vec(bytes);
            return;
        }
        let mut bytes = unsafe { self.take_heap_vec() };
        let needed = bytes.len().saturating_add(text.len());
        if needed > bytes.capacity() {
            bytes.reserve(needed.saturating_sub(bytes.len()).max(16));
        }
        bytes.extend_from_slice(text.as_bytes());
        self.set_heap_vec(bytes);
    }

    /// The concatenation of two pieces, inline when the result fits.
    pub fn concat(left: &str, right: &str) -> Self {
        let mut text = Self::new();
        text.push_str(left);
        text.push_str(right);
        text
    }

    /// Whether this text is stored inline rather than on the heap.
    pub fn is_inline(&self) -> bool {
        !self.is_heap()
    }
}

impl Clone for SmallString {
    fn clone(&self) -> Self {
        if self.is_heap() {
            let mut clone = Self::new();
            let bytes = self.as_str().as_bytes().to_vec();
            clone.set_heap_vec(bytes);
            clone
        } else {
            Self {
                repr: SmallStringRepr {
                    inline: unsafe { self.repr.inline },
                },
            }
        }
    }
}

impl Drop for SmallString {
    fn drop(&mut self) {
        if self.is_heap() {
            unsafe {
                let bytes = self.take_heap_vec();
                drop(bytes);
            }
        }
    }
}

impl Default for SmallString {
    fn default() -> Self {
        Self::new()
    }
}

impl std::ops::Deref for SmallString {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for SmallString {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for SmallString {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for SmallString {
    fn from(text: &str) -> Self {
        if text.len() <= SMALL_STRING_CAPACITY {
            let mut inline = [SMALL_STRING_PAD; SMALL_STRING_CAPACITY];
            inline[..text.len()].copy_from_slice(text.as_bytes());
            Self {
                repr: SmallStringRepr { inline },
            }
        } else {
            let capacity = Self::capacity_for(text.len());
            let mut bytes = Vec::with_capacity(capacity);
            bytes.extend_from_slice(text.as_bytes());
            let mut value = Self::new();
            value.set_heap_vec(bytes);
            value
        }
    }
}

impl From<String> for SmallString {
    fn from(text: String) -> Self {
        if text.len() <= SMALL_STRING_CAPACITY {
            SmallString::from(text.as_str())
        } else {
            let mut value = Self::new();
            value.set_heap(text);
            value
        }
    }
}

impl From<&String> for SmallString {
    fn from(text: &String) -> Self {
        SmallString::from(text.as_str())
    }
}

impl From<SmallString> for String {
    fn from(mut text: SmallString) -> Self {
        if text.is_heap() {
            let bytes = unsafe { text.take_heap_vec() };
            // The buffer now belongs to the `Vec`, so suppress `SmallString`'s
            // destructor: leaving the heap marker set would drop the same
            // allocation a second time.
            text.repr = SmallStringRepr {
                inline: [SMALL_STRING_PAD; SMALL_STRING_CAPACITY],
            };
            // SAFETY: the heap buffer always holds valid UTF-8.
            unsafe { String::from_utf8_unchecked(bytes) }
        } else {
            text.as_str().to_string()
        }
    }
}

impl PartialEq for SmallString {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SmallString {}

impl PartialOrd for SmallString {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SmallString {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl std::hash::Hash for SmallString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.as_str(), state)
    }
}

impl PartialEq<str> for SmallString {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SmallString {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SmallString {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Debug for SmallString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for SmallString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The inline payload of a [`SmallList`]: the items then the live length.
///
/// Only the first `len` item slots are initialized. The unused slots are
/// [`MaybeUninit`] padding, so building a short list never has to fabricate
/// placeholder [`Value`] handles for them; a placeholder would clone a global
/// `Arc` and spend atomic refcount traffic on a slot that holds no item.
#[repr(C)]
struct SmallListInline {
    items: [MaybeUninit<Value>; SMALL_LIST_CAPACITY],
    len: u8,
}

/// A byte that never appears in a live inline list's padding, used to mark the
/// heap variant. Inline padding is zeroed, so the last slot byte is `0` there
/// and [`SMALL_LIST_HEAP`] only on the heap.
const SMALL_LIST_HEAP: u8 = 0xFE;

/// The marker byte for a heap-allocated, contiguous unboxed numeric list.
///
/// Like [`SMALL_LIST_HEAP`] it lives in the last byte of the 24-byte union,
/// past the pointer-sized shared handle, and is never produced by the zeroed
/// inline padding.
const SMALL_LIST_NUMERIC: u8 = 0xFD;

///The size of the widest [`SmallList`] payload. The union is this wide whatever
/// it holds, so a list value is the same 24 bytes a short text is and does not
/// grow [`ValueKind`] past the pre-phase footprint.
const SMALL_LIST_SLOT: usize = std::mem::size_of::<SmallListInline>();

/// Contiguous unboxed storage for a homogeneous list of numbers.
enum NumericData {
    Ints(Vec<i64>),
    Floats(Vec<f64>),
}

/// A shared homogeneous numeric list buffer plus its lazy boxed view.
///
/// The buffer is the real storage: appending a `Value::Number` writes an
/// `i64` or `f64` directly, so a list of 50,000 numbers owns one contiguous
/// allocation rather than 50,000 `HeapRc<CycleCell>` element allocations. The
/// slice-based list API still has to be able to hand out `&[Value]`; the lazy
/// [`OnceLock`] materialises that view at most once and is invalidated whenever
/// the buffer is mutated through [`Shared::make_mut`].
struct NumericList {
    data: NumericData,
    materialized: OnceLock<Vec<Value>>,
}

/// Whether `n` is an `f64` that round-trips through `i64` bit-for-bit.
///
/// Negative zero is excluded because `i64` cannot carry its sign; `NaN` and
/// infinities fail the finite check; values beyond the `i64` range fall back to
/// the `f64` buffer rather than saturating.
fn exact_i64(n: f64) -> Option<i64> {
    if !n.is_finite() || n.fract() != 0.0 {
        return None;
    }
    if n == 0.0 && n.is_sign_negative() {
        return None;
    }
    if n < -9_223_372_036_854_775_808.0 || n >= 9_223_372_036_854_775_808.0 {
        return None;
    }
    let integer = n as i64;
    if (integer as f64) == n {
        Some(integer)
    } else {
        None
    }
}

impl NumericData {
    fn len(&self) -> usize {
        match self {
            NumericData::Ints(values) => values.len(),
            NumericData::Floats(values) => values.len(),
        }
    }

    fn number_at(&self, index: usize) -> Option<f64> {
        match self {
            NumericData::Ints(values) => values.get(index).map(|&v| v as f64),
            NumericData::Floats(values) => values.get(index).copied(),
        }
    }

    fn push_number(&mut self, n: f64) {
        match self {
            NumericData::Ints(values) => {
                if let Some(integer) = exact_i64(n) {
                    values.push(integer);
                } else {
                    let mut floats: Vec<f64> = values.iter().map(|&v| v as f64).collect();
                    floats.push(n);
                    *self = NumericData::Floats(floats);
                }
            }
            NumericData::Floats(values) => values.push(n),
        }
    }

    fn reverse(&mut self) {
        match self {
            NumericData::Ints(values) => values.reverse(),
            NumericData::Floats(values) => values.reverse(),
        }
    }

    fn truncate(&mut self, count: usize) {
        match self {
            NumericData::Ints(values) => values.truncate(count),
            NumericData::Floats(values) => values.truncate(count),
        }
    }

    fn skip(&mut self, count: usize) {
        match self {
            NumericData::Ints(values) => {
                let drop = count.min(values.len());
                values.drain(..drop);
            }
            NumericData::Floats(values) => {
                let drop = count.min(values.len());
                values.drain(..drop);
            }
        }
    }

    fn pop_number(&mut self) -> Option<f64> {
        match self {
            NumericData::Ints(values) => values.pop().map(|v| v as f64),
            NumericData::Floats(values) => values.pop(),
        }
    }

    fn to_values(&self) -> Vec<Value> {
        match self {
            NumericData::Ints(values) => values.iter().map(|&v| Value::Number(v as f64)).collect(),
            NumericData::Floats(values) => values.iter().map(|&v| Value::Number(v)).collect(),
        }
    }
}

impl NumericList {
    fn from_numbers(numbers: &[f64]) -> Self {
        let mut data = NumericData::Ints(Vec::with_capacity(numbers.len()));
        for &number in numbers {
            data.push_number(number);
        }
        Self {
            data,
            materialized: OnceLock::new(),
        }
    }

    fn from_values(values: &[Value]) -> Option<Self> {
        // Check homogeneity before allocating the numeric buffer, so building a
        // mixed or non-numeric list does not pay for a rejected `Vec<i64>`.
        if !values.iter().all(|value| value.as_number().is_some()) {
            return None;
        }
        let mut data = NumericData::Ints(Vec::with_capacity(values.len()));
        for value in values {
            let number = value.as_number()?;
            data.push_number(number);
        }
        Some(Self {
            data,
            materialized: OnceLock::new(),
        })
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn number_at(&self, index: usize) -> Option<f64> {
        self.data.number_at(index)
    }

    fn push_number(&mut self, number: f64) {
        self.materialized.take();
        self.data.push_number(number);
    }

    fn reverse(&mut self) {
        self.materialized.take();
        self.data.reverse();
    }

    fn truncate(&mut self, count: usize) {
        self.materialized.take();
        self.data.truncate(count);
    }

    fn skip(&mut self, count: usize) {
        self.materialized.take();
        self.data.skip(count);
    }

    fn pop_number(&mut self) -> Option<f64> {
        self.materialized.take();
        self.data.pop_number()
    }

    fn materialize(&self) -> &[Value] {
        self.materialized
            .get_or_init(|| self.data.to_values())
            .as_slice()
    }

    fn take_boxed_values(&mut self) -> Vec<Value> {
        self.materialized
            .take()
            .unwrap_or_else(|| self.data.to_values())
    }

    fn numeric_eq(&self, other: &Self) -> bool {
        // Match `Value`'s number equality exactly (`step_eq` compares two
        // `ValueKind::Number` payloads with `f64` equality, not bit equality):
        // `NaN` differs from itself and `-0.0` equals `0.0` whichever storage
        // variant a list uses. `Ints` holds only values that round-trip
        // exactly through `f64`, so comparing them directly as `i64` and
        // promoting only across the `Ints`/`Floats` boundary preserves the
        // same answers as the boxed `Value` path.
        match (&self.data, &other.data) {
            (NumericData::Ints(left), NumericData::Ints(right)) => left == right,
            (NumericData::Floats(left), NumericData::Floats(right)) => left == right,
            (NumericData::Ints(ints), NumericData::Floats(floats))
            | (NumericData::Floats(floats), NumericData::Ints(ints)) => {
                ints.len() == floats.len()
                    && ints
                        .iter()
                        .zip(floats.iter())
                        .all(|(&integer, &float)| integer as f64 == float)
            }
        }
    }
}

impl Clone for NumericList {
    fn clone(&self) -> Self {
        Self {
            data: match &self.data {
                NumericData::Ints(values) => NumericData::Ints(values.clone()),
                NumericData::Floats(values) => NumericData::Floats(values.clone()),
            },
            materialized: OnceLock::new(),
        }
    }
}

/// The union behind [`SmallList`].
#[repr(C)]
union SmallListRepr {
    inline: std::mem::ManuallyDrop<SmallListInline>,
    heap: std::mem::ManuallyDrop<Shared<Vec<Value>>>,
    numeric: std::mem::ManuallyDrop<Shared<NumericList>>,
}

/// A list that keeps up to [`SMALL_LIST_CAPACITY`] items inline.
///
/// Like [`SmallString`], the inline variant removes the storage allocation for
/// small lists; a homogeneous numeric list longer than that keeps its numbers
/// in a contiguous unboxed `Vec<i64>` / `Vec<f64>` buffer behind a shared handle,
/// and a mixed list keeps the shared `Vec<Value>` that gives the copy-on-write
/// behaviour its cheap reads. `Deref` to a slice means every read sees the same
/// items whichever variant holds them.
///
/// `SMALL_LIST_CAPACITY` is 2 so the inline payload (two `Value` handles plus
/// the live length) fits the 24-byte slot; a list of three or more items is
/// therefore never inline, even when it is a homogeneous numeric list. The
/// numeric storage saves the boxing allocations of a long numeric list rather
/// than moving the inline boundary.
///
/// The storage is private so the length can never disagree with the initialized
/// prefix; external code builds a list through [`SmallList::new`] or
/// [`SmallList::from_values`], never by naming a variant.
pub struct SmallList {
    repr: SmallListRepr,
}

const _: () = assert!(std::mem::size_of::<Shared<Vec<Value>>>() < SMALL_LIST_SLOT);
const _: () = assert!(std::mem::size_of::<Shared<NumericList>>() < SMALL_LIST_SLOT);

impl SmallList {
    /// A list holding `items`, inline when `items.len() <= SMALL_LIST_CAPACITY`.
    pub fn new(items: Vec<Value>) -> Self {
        if items.len() <= SMALL_LIST_CAPACITY {
            Self::from_values(items)
        } else if let Some(numeric) = NumericList::from_values(&items) {
            drop(items);
            Self::from_numeric(Shared::new_typed(numeric, TYPE_LIST))
        } else {
            Self::from_arc(Shared::new_typed(items, TYPE_LIST))
        }
    }

    /// A list built directly from an iterator, inline when it yields at most
    /// [`SMALL_LIST_CAPACITY`] items.
    ///
    /// Building from the iterator rather than from a `Vec` is what lets a short
    /// list literal skip the temporary storage allocation: only the first
    /// [`SMALL_LIST_CAPACITY`] values are read into the inline slots, and a
    /// longer iterator falls back to one shared `Vec`.
    pub fn from_values<I>(values: I) -> Self
    where
        I: IntoIterator<Item = Value>,
    {
        let mut values = values.into_iter();
        // A source that already knows it is longer than the inline slot (a
        // four-item `split`, say) goes straight to the shared storage instead
        // of reading two values only to discard the inline work.
        if values.size_hint().0 > SMALL_LIST_CAPACITY {
            return Self::from_long_values(values);
        }
        let first = values.next();
        let second = values.next();
        let third = values.next();
        match (first, second, third) {
            (None, _, _) => Self::from_inline([None, None], 0),
            (Some(first), None, _) => Self::from_inline([Some(first), None], 1),
            (Some(first), Some(second), None) => Self::from_inline([Some(first), Some(second)], 2),
            (Some(first), Some(second), Some(third)) => {
                let capacity = 3 + values.size_hint().0;
                let staged = [first, second, third];
                if staged.iter().all(|value| value.as_number().is_some()) {
                    let mut numeric = NumericList {
                        data: NumericData::Ints(Vec::with_capacity(capacity)),
                        materialized: OnceLock::new(),
                    };
                    for value in staged {
                        if let Some(number) = value.as_number() {
                            numeric.data.push_number(number);
                        }
                    }
                    let mut overflow: Option<Vec<Value>> = None;
                    for value in values {
                        if overflow.is_none() {
                            if let Some(number) = value.as_number() {
                                numeric.data.push_number(number);
                                continue;
                            }
                        }
                        {
                            let items = overflow.get_or_insert_with(|| {
                                let mut items = Vec::with_capacity(capacity);
                                items.extend(numeric.data.to_values());
                                items
                            });
                            items.push(value);
                        }
                    }
                    return match overflow {
                        Some(items) => Self::new(items),
                        None => Self::from_numeric(Shared::new_typed(numeric, TYPE_LIST)),
                    };
                }
                let mut items = Vec::with_capacity(capacity);
                items.extend(staged);
                items.extend(values);
                Self::new(items)
            }
        }
    }

    /// Builds a list from an iterator known to hold more than the inline
    /// capacity, streaming homogeneous numbers straight into the unboxed
    /// numeric buffer without a temporary `Vec<Value>` allocation.
    fn from_long_values<I>(values: I) -> Self
    where
        I: IntoIterator<Item = Value>,
    {
        let values = values.into_iter();
        let capacity = values.size_hint().0.max(SMALL_LIST_CAPACITY + 1);
        let mut numeric: Option<NumericList> = None;
        let mut items: Option<Vec<Value>> = None;
        for value in values {
            if let Some(vec) = items.as_mut() {
                vec.push(value);
                continue;
            }
            if let Some(number) = value.as_number() {
                let numeric = numeric.get_or_insert_with(|| {
                    let data = if exact_i64(number).is_some() {
                        NumericData::Ints(Vec::with_capacity(capacity))
                    } else {
                        NumericData::Floats(Vec::with_capacity(capacity))
                    };
                    NumericList {
                        data,
                        materialized: OnceLock::new(),
                    }
                });
                numeric.data.push_number(number);
            } else {
                let mut vec = Vec::with_capacity(capacity);
                if let Some(mut numeric) = numeric.take() {
                    vec.extend(numeric.take_boxed_values());
                }
                vec.push(value);
                items = Some(vec);
            }
        }
        match (numeric, items) {
            (_, Some(items)) => Self::from_arc(Shared::new_typed(items, TYPE_LIST)),
            (Some(numeric), None) => Self::from_numeric(Shared::new_typed(numeric, TYPE_LIST)),
            (None, None) => Self::from_inline([None, None], 0),
        }
    }

    /// Builds the inline variant and zeroes the padding so the heap marker can
    /// never be mistaken for it.
    ///
    /// `items` carries only the live item slots as `Some`; the remaining slots
    /// stay uninitialized instead of being filled with a placeholder value.
    fn from_inline(items: [Option<Value>; SMALL_LIST_CAPACITY], len: u8) -> Self {
        let mut slots: [MaybeUninit<Value>; SMALL_LIST_CAPACITY] =
            std::array::from_fn(|_| MaybeUninit::uninit());
        for (slot, item) in slots.iter_mut().zip(items) {
            if let Some(value) = item {
                slot.write(value);
            }
        }
        Self {
            repr: Self::inline_repr(slots, len),
        }
    }

    /// The inline storage, with the padding zeroed.
    fn inline_repr(items: [MaybeUninit<Value>; SMALL_LIST_CAPACITY], len: u8) -> SmallListRepr {
        let mut repr = SmallListRepr {
            inline: std::mem::ManuallyDrop::new(SmallListInline { items, len }),
        };
        unsafe {
            let bytes = &mut repr as *mut SmallListRepr as *mut u8;
            let used = std::mem::size_of::<[MaybeUninit<Value>; SMALL_LIST_CAPACITY]>() + 1;
            for index in used..SMALL_LIST_SLOT {
                *bytes.add(index) = 0;
            }
        }
        repr
    }

    /// Builds the heap variant, initializing the marker tail so the inline view
    /// is never read uninitialized.
    fn from_arc(items: Shared<Vec<Value>>) -> Self {
        Self {
            repr: Self::heap_repr(items),
        }
    }

    /// The heap storage, with the variant marker written.
    fn heap_repr(items: Shared<Vec<Value>>) -> SmallListRepr {
        let mut repr = SmallListRepr {
            heap: std::mem::ManuallyDrop::new(items),
        };
        // Only the last byte is read to tell the variants apart; the unused
        // middle bytes stay uninitialized and are never read on this path.
        unsafe {
            let bytes = &mut repr as *mut SmallListRepr as *mut u8;
            *bytes.add(SMALL_LIST_SLOT - 1) = SMALL_LIST_HEAP;
        }
        repr
    }

    /// The unboxed numeric storage, with the variant marker written.
    fn numeric_repr(items: Shared<NumericList>) -> SmallListRepr {
        let mut repr = SmallListRepr {
            numeric: std::mem::ManuallyDrop::new(items),
        };
        unsafe {
            let bytes = &mut repr as *mut SmallListRepr as *mut u8;
            *bytes.add(SMALL_LIST_SLOT - 1) = SMALL_LIST_NUMERIC;
        }
        repr
    }

    fn from_numeric(items: Shared<NumericList>) -> Self {
        Self {
            repr: Self::numeric_repr(items),
        }
    }

    /// The marker byte at the end of the union, which distinguishes the three
    /// representations without growing the payload.
    fn marker(&self) -> u8 {
        unsafe {
            let bytes = &self.repr as *const SmallListRepr as *const u8;
            *bytes.add(SMALL_LIST_SLOT - 1)
        }
    }

    /// Whether the heap variant is live.
    fn is_heap(&self) -> bool {
        self.marker() == SMALL_LIST_HEAP
    }

    /// Whether the contiguous unboxed numeric variant is live.
    pub fn is_numeric(&self) -> bool {
        self.marker() == SMALL_LIST_NUMERIC
    }

    /// The items, whichever variant holds them.
    pub fn as_slice(&self) -> &[Value] {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            items.materialize()
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            items.as_slice()
        } else {
            let inline = unsafe { &self.repr.inline };
            let len = inline.len as usize;
            let pointer = inline.items.as_ptr() as *const Value;
            // Only the first `len` slots are initialized; that prefix is a
            // contiguous `[Value]` because `MaybeUninit<Value>` has the same
            // layout as `Value`.
            unsafe { std::slice::from_raw_parts(pointer, len) }
        }
    }

    /// The value at `index`, reading an unboxed numeric element directly
    /// without materialising the boxed slice cache.
    pub fn value_at(&self, index: usize) -> Option<Value> {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            return items.number_at(index).map(Value::Number);
        }
        self.as_slice().get(index).cloned()
    }

    /// Whether this list is stored inline rather than on the heap.
    pub fn is_inline(&self) -> bool {
        !self.is_heap() && !self.is_numeric()
    }

    /// Drops whichever representation is live, leaving the union logically
    /// empty until the caller writes a new representation over it.
    fn drop_repr(&mut self) {
        unsafe {
            match self.marker() {
                SMALL_LIST_NUMERIC => std::mem::ManuallyDrop::drop(&mut self.repr.numeric),
                SMALL_LIST_HEAP => std::mem::ManuallyDrop::drop(&mut self.repr.heap),
                _ => {
                    let inline = &mut self.repr.inline;
                    let len = inline.len as usize;
                    let pointer = inline.items.as_mut_ptr() as *mut Value;
                    std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(pointer, len));
                    inline.len = 0;
                }
            }
        }
    }

    /// A process-unique address for cycle detection.
    ///
    /// A heap-backed list is identified by its shared `Vec` allocation, so two
    /// handles to the same storage agree. An inline list has no allocation of
    /// its own, so it is identified by the `ValueKind` allocation that owns it:
    /// the caller must pass the `&ValueKind` from which `self` was borrowed.
    /// Keying on `owner` rather than on `self`'s own address means moving the
    /// `SmallList` within a stack frame cannot change its identity.
    pub fn identity(&self, owner: &ValueKind) -> usize {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            Shared::as_ptr(items) as *const () as usize
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            Shared::as_ptr(items) as *const () as usize
        } else {
            owner as *const ValueKind as usize
        }
    }

    /// The strong count of this list's shared heap storage.
    ///
    /// An inline list lives inside its owning node and cannot be held by a
    /// container outside the value graph, so it answers `None`.
    fn heap_strong_count(&self) -> Option<usize> {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            Some(Shared::strong_count(items))
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            Some(Shared::strong_count(items))
        } else {
            None
        }
    }

    /// The number of items.
    pub fn len(&self) -> usize {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            items.len()
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            items.len()
        } else {
            let inline = unsafe { &self.repr.inline };
            inline.len as usize
        }
    }

    /// Whether the list holds no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The items in order.
    pub fn iter(&self) -> std::slice::Iter<'_, Value> {
        self.as_slice().iter()
    }

    /// An owned vector holding the same items.
    pub fn to_vec(&self) -> Vec<Value> {
        self.as_slice().to_vec()
    }

    /// Removes and returns the last item, or `None` when the list is empty.
    ///
    /// Taking the item out before the list is dropped is what lets a caller
    /// dismantle a deep chain of one-element lists without the recursive drop
    /// that would overflow the stack.
    pub fn pop_last(&mut self) -> Option<Value> {
        if self.is_numeric() {
            let empty = {
                let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
                items.len() == 0
            };
            if empty {
                return None;
            }
            let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
            return Shared::make_mut(items).pop_number().map(Value::Number);
        }
        if self.is_heap() {
            let items: &mut Shared<Vec<Value>> = unsafe { &mut self.repr.heap };
            return Shared::make_mut(items).pop();
        }
        let inline = unsafe { &mut self.repr.inline };
        if inline.len == 0 {
            return None;
        }
        inline.len -= 1;
        let index = inline.len as usize;
        // Moves the live value out and leaves its slot uninitialized, which the
        // `len` bound already excludes from every read.
        Some(unsafe { inline.items[index].assume_init_read() })
    }

    /// Appends `value`, growing inline storage until it spills to the heap.
    ///
    /// A heap-backed list keeps the copy-on-write rule: when another handle to
    /// the `Vec` still exists, `Arc::make_mut` clones it before writing, so the
    /// append is never visible through another binding. A homogeneous numeric
    /// list grows its contiguous unboxed `i64`/`f64` buffer instead.
    pub fn push(&mut self, value: Value) {
        if self.is_numeric() {
            if let Some(number) = value.as_number() {
                let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
                Shared::make_mut(items).push_number(number);
                return;
            }
            let boxed = {
                let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
                let mut values = Shared::make_mut(items).take_boxed_values();
                values.push(value);
                values
            };
            self.drop_repr();
            self.repr = Self::heap_repr(Shared::new_typed(boxed, TYPE_LIST));
            return;
        }
        if self.is_heap() {
            let items: &mut Shared<Vec<Value>> = unsafe { &mut self.repr.heap };
            Shared::make_mut(items).push(value);
            return;
        }
        if self.is_inline() {
            let used = unsafe { self.repr.inline.len as usize };
            if used < SMALL_LIST_CAPACITY {
                let inline = unsafe { &mut self.repr.inline };
                inline.items[used].write(value);
                inline.len += 1;
                return;
            }
        }
        // The inline list is full. If all three values are numbers, switch to
        // the unboxed numeric buffer instead of allocating a boxed `Vec<Value>`.
        let mut numbers = [0.0f64; SMALL_LIST_CAPACITY + 1];
        let mut all_numbers = true;
        {
            let inline = unsafe { &self.repr.inline };
            let used = inline.len as usize;
            for (index, slot) in inline.items.iter().take(used).enumerate() {
                match unsafe { slot.assume_init_ref() }.as_number() {
                    Some(number) => numbers[index] = number,
                    None => {
                        all_numbers = false;
                        break;
                    }
                }
            }
            match value.as_number() {
                Some(number) => numbers[used] = number,
                None => all_numbers = false,
            }
            if all_numbers {
                let numeric = NumericList::from_numbers(&numbers[..=used]);
                let replacement = Self::numeric_repr(Shared::new_typed(numeric, TYPE_LIST));
                self.drop_repr();
                self.repr = replacement;
                return;
            }
        }
        let grown = {
            let inline = unsafe { &mut self.repr.inline };
            let used = inline.len as usize;
            let mut grown = Vec::with_capacity(used + 1);
            for slot in inline.items.iter().take(used) {
                grown.push(unsafe { slot.assume_init_ref() }.clone());
            }
            grown.push(value);
            // The inline items were cloned into `grown`; drop the originals so
            // their handles are released exactly once when the union switches.
            let pointer = inline.items.as_mut_ptr() as *mut Value;
            unsafe { std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(pointer, used)) };
            grown
        };
        self.repr = Self::heap_repr(Shared::new_typed(grown, TYPE_LIST));
    }

    /// Promotes this list's backing storage handles to shared atomic counting.
    pub(crate) fn promote_storage(&self) {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            items.promote();
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            items.promote();
        }
    }

    /// The heap item buffer, when this list is backed by one and this handle is
    /// the only owner of it.
    ///
    /// This is the Perceus uniqueness query a transformation asks before it
    /// rewrites an item: one header load answers whether the buffer may be
    /// written in place or has to be copied for another binding first. An
    /// inline list answers `None`; its slots are the list's own storage, so a
    /// transformation rewrites them without a buffer to hand out.
    fn unique_buffer(&mut self) -> Option<&mut Vec<Value>> {
        if !self.is_heap() {
            return None;
        }
        let items: &mut Shared<Vec<Value>> = unsafe { &mut self.repr.heap };
        if !items.is_unique() {
            return None;
        }
        Shared::get_mut(items)
    }

    /// Appends `value`, reusing the buffer when this handle is its only owner.
    ///
    /// This is the consuming form of [`SmallList::push`]: the caller owns the
    /// list, so a buffer nobody else holds is grown in place and a shared one
    /// is copied by [`Shared::make_mut`] before the write.
    pub fn into_pushed(mut self, value: Value) -> Self {
        self.push(value);
        self
    }

    /// Reverses the items, reusing the buffer when this handle is its only
    /// owner.
    ///
    /// A shared list copies first, so the order another binding sees is its
    /// own. An inline list reverses its slots through a fresh inline list —
    /// there is no heap buffer to allocate either way.
    pub fn into_reversed(mut self) -> Self {
        if self.is_numeric() {
            if self.len() > 1 {
                let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
                Shared::make_mut(items).reverse();
            }
            return self;
        }
        let rewritten = match self.unique_buffer() {
            Some(items) => {
                items.reverse();
                true
            }
            None => false,
        };
        if rewritten {
            return self;
        }
        Self::from_values(self.as_slice().iter().rev().cloned())
    }

    /// Keeps the first `count` items, reusing the buffer when this handle is
    /// its only owner.
    ///
    /// A count at or past the length answers the list unchanged, so a unique
    /// buffer is handed back without being touched. A shared list copies its
    /// kept prefix, leaving the other binding's items where they are.
    pub fn into_taken(mut self, count: usize) -> Self {
        if count >= self.len() {
            return self;
        }
        if self.is_numeric() {
            let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
            Shared::make_mut(items).truncate(count);
            return self;
        }
        let rewritten = match self.unique_buffer() {
            Some(items) => {
                items.truncate(count);
                true
            }
            None => false,
        };
        if rewritten {
            return self;
        }
        Self::from_values(self.as_slice().iter().take(count).cloned())
    }

    /// Drops the first `count` items, reusing the buffer when this handle is
    /// its only owner.
    ///
    /// A count of zero answers the list unchanged. A shared list copies the
    /// items it keeps, so the other binding still holds the ones dropped here.
    pub fn into_skipped(mut self, count: usize) -> Self {
        if count == 0 {
            return self;
        }
        if self.is_numeric() {
            let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
            Shared::make_mut(items).skip(count);
            return self;
        }
        let rewritten = match self.unique_buffer() {
            Some(items) => {
                let drop = count.min(items.len());
                items.drain(..drop).for_each(std::mem::drop);
                true
            }
            None => false,
        };
        if rewritten {
            return self;
        }
        Self::from_values(self.as_slice().iter().skip(count).cloned())
    }
    /// Replaces the item at `index`, writing in place when this list owns its
    /// storage uniquely and copying first when another binding shares it.
    ///
    /// Returns the displaced value. The caller has already checked the bounds.
    pub fn set_index(&mut self, index: usize, value: Value) -> Option<Value> {
        if index >= self.len() {
            return None;
        }
        if self.is_numeric() {
            let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
            if let Some(number) = value.as_number() {
                let numeric = Shared::make_mut(items);
                match &mut numeric.data {
                    NumericData::Ints(ints) => {
                        if let Some(integer) = exact_i64(number) {
                            numeric.materialized.take();
                            let old = std::mem::replace(&mut ints[index], integer);
                            return Some(Value::Number(old as f64));
                        }
                    }
                    NumericData::Floats(floats) => {
                        numeric.materialized.take();
                        let old = std::mem::replace(&mut floats[index], number);
                        return Some(Value::Number(old));
                    }
                }
            }
            // The replacement is not an integer fitting the compact buffer
            // (or not a number at all): rebuild as boxed values once.
            let items: &mut Shared<NumericList> = unsafe { &mut self.repr.numeric };
            let numeric = Shared::make_mut(items);
            let (old, mut values) = match &mut numeric.data {
                NumericData::Ints(ints) => {
                    let old = Value::Number(ints[index] as f64);
                    let values: Vec<Value> = ints
                        .iter()
                        .map(|&number| Value::Number(number as f64))
                        .collect();
                    (old, values)
                }
                NumericData::Floats(floats) => {
                    let old = Value::Number(floats[index]);
                    let values: Vec<Value> =
                        floats.iter().map(|&number| Value::Number(number)).collect();
                    (old, values)
                }
            };
            values[index] = value;
            self.drop_repr();
            self.repr = Self::heap_repr(Shared::new_typed(values, TYPE_LIST));
            return Some(old);
        }
        if self.is_heap() {
            let items: &mut Shared<Vec<Value>> = unsafe { &mut self.repr.heap };
            return Some(std::mem::replace(
                &mut Shared::make_mut(items)[index],
                value,
            ));
        }
        let inline = unsafe { &mut self.repr.inline };
        let old = unsafe { inline.items[index].assume_init_read() };
        inline.items[index].write(value);
        Some(old)
    }
}

impl Clone for SmallList {
    fn clone(&self) -> Self {
        if self.is_numeric() {
            let items: &Shared<NumericList> = unsafe { &self.repr.numeric };
            Self::from_numeric(items.clone())
        } else if self.is_heap() {
            let items: &Shared<Vec<Value>> = unsafe { &self.repr.heap };
            Self::from_arc(items.clone())
        } else {
            let inline = unsafe { &self.repr.inline };
            let len = inline.len;
            let mut items: [Option<Value>; SMALL_LIST_CAPACITY] = std::array::from_fn(|_| None);
            for (slot, source) in items.iter_mut().zip(inline.items.iter()).take(len as usize) {
                *slot = Some(unsafe { source.assume_init_ref() }.clone());
            }
            Self::from_inline(items, len)
        }
    }
}

impl Drop for SmallList {
    fn drop(&mut self) {
        self.drop_repr();
    }
}

impl std::ops::Deref for SmallList {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        self.as_slice()
    }
}

impl From<Vec<Value>> for SmallList {
    fn from(items: Vec<Value>) -> Self {
        SmallList::new(items)
    }
}

impl From<Shared<Vec<Value>>> for SmallList {
    fn from(items: Shared<Vec<Value>>) -> Self {
        if items.len() <= SMALL_LIST_CAPACITY {
            // Fill the inline slots straight from the shared slice. Cloning
            // into a temporary `Vec` only to copy it into the slots would pay
            // the very allocation inline storage exists to avoid.
            SmallList::from_values(items.iter().cloned())
        } else {
            Self::from_arc(items)
        }
    }
}

impl FromIterator<Value> for SmallList {
    fn from_iter<I: IntoIterator<Item = Value>>(values: I) -> Self {
        SmallList::from_values(values)
    }
}

impl PartialEq for SmallList {
    fn eq(&self, other: &Self) -> bool {
        if self.is_numeric() && other.is_numeric() {
            let left: &Shared<NumericList> = unsafe { &self.repr.numeric };
            let right: &Shared<NumericList> = unsafe { &other.repr.numeric };
            return left.numeric_eq(right);
        }
        self.as_slice() == other.as_slice()
    }
}

impl fmt::Debug for SmallList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> IntoIterator for &'a SmallList {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The hidden binding a method call puts beside `this`, holding the name of
/// the object type the receiver is an instance of.
///
/// A declaration binds a record, so `this` alone does not say which object
/// chain to resolve a self-call against. The name is not spellable in Redblue
/// and the VMs keep it out of a session's user-visible names.
pub(crate) const THIS_TYPE_NAME: &str = "\u{0}this_type";

#[allow(non_snake_case)]
impl Value {
    /// The variant this value holds.
    ///
    /// Inline scalars have no backing node, so the variant is returned by
    /// value; the heap variants clone their shared payload handle. Callers
    /// that only need to inspect a field can borrow without materialising the
    /// payload through the internal `with_kind` path.
    pub fn kind(&self) -> ValueKind {
        self.with_kind(ValueKind::clone)
    }

    /// The process-unique address of this value's heap node, when it has one.
    ///
    /// A cloned value shares the same node, while an independently built value
    /// with equal contents has a different one. Inline scalars have no heap
    /// node and answer `None`.
    pub fn heap_identity(&self) -> Option<usize> {
        self.heap_address()
    }

    /// The variant this value holds, borrowed, when it lives in a heap node.
    ///
    /// Inline scalars (`Number`, `YesNo`, `Nothing`) have no backing node and
    /// answer `None`. Callers that need a reference into a container's storage
    /// (a text's bytes, a record's fields, a list's items) use this so the
    /// borrow stays tied to the handle that keeps the node alive.
    pub(crate) fn kind_ref(&self) -> Option<&ValueKind> {
        let pointer = self.heap_ptr()?;
        // SAFETY: this handle keeps the cell alive for the borrow, and the
        // collector never writes a reachable node.
        Some(unsafe { &*(*pointer).get() })
    }

    /// The number this value holds, copied out without cloning a heap payload.
    #[inline]
    pub(crate) fn as_number(&self) -> Option<f64> {
        self.with_kind(|kind| match kind {
            ValueKind::Number(number) => Some(*number),
            _ => None,
        })
    }

    /// The text this value holds, borrowed without cloning its bytes.
    #[inline]
    pub(crate) fn as_text(&self) -> Option<&str> {
        match self.kind_ref()? {
            ValueKind::Text(text) => Some(text.as_str()),
            _ => None,
        }
    }

    /// The list this value holds, borrowed without cloning its items.
    #[inline]
    pub(crate) fn as_list(&self) -> Option<&SmallList> {
        match self.kind_ref()? {
            ValueKind::List(items) => Some(items),
            _ => None,
        }
    }

    /// Whether this value is the inline `Nothing` scalar.
    #[inline]
    pub(crate) fn is_nothing(&self) -> bool {
        self.with_kind(|kind| matches!(kind, ValueKind::Nothing))
    }

    /// The variant this value holds, mutably.
    ///
    /// For a heap-backed value the handle is shared, and the collector may hold
    /// a weak handle to any cycle-capable node, so this always copies the
    /// variant into a fresh node before handing out the write. The fresh node is
    /// neither registered for cycle collection nor published to the leak
    /// verifier until the returned `KindMut` is dropped, so no collector or
    /// leak snapshot can reach it while the caller still holds the `&mut`. That
    /// is what keeps a write through one binding from reaching a clone, and it
    /// is why the only writer goes through [`Value::append`] rather than holding
    /// onto a `&mut` across a read.
    ///
    /// An inline scalar has no node to copy: the guard holds the scalar variant
    /// in a scratch value and writes it back into the same word on drop, so
    /// reading or writing a scalar through `kind_mut` keeps it inline and
    /// allocation-free unless the caller actually changes it to a heap kind.
    pub fn kind_mut(&mut self) -> KindMut<'_> {
        if self.heap_ptr().is_some() {
            let kind = self.kind();
            let previous = self.take_heap_handle();
            let fresh = HeapRc::new(CycleCell::new(kind));
            self.0 = Value::encode_heap_ptr(HeapRc::into_raw(fresh));
            drop(previous);
            return KindMut {
                value: self,
                inline: None,
            };
        }
        let kind = self
            .inline_kind()
            .expect("a non-heap value has an inline kind");
        KindMut {
            value: self,
            inline: Some(kind),
        }
    }

    /// Mutates this value's payload in place when it is the only strong
    /// handle, keeping the existing node and its tracking intact.
    ///
    /// The exclusive write bit prevents a weak handle from upgrading and
    /// observing the cell while it is being rewritten. `None` means another
    /// strong handle exists; the caller then follows the copy-on-write path.
    fn with_unique_kind_mut<R>(&mut self, mutate: impl FnOnce(&mut ValueKind) -> R) -> Option<R> {
        let pointer = self.heap_ptr()?;
        // SAFETY: this value owns one strong handle, so reconstructing the
        // handle without taking ownership is valid for the lifetime of the lock.
        let handle = unsafe { ManuallyDrop::new(HeapRc::from_raw(pointer)) };
        let guard = handle.try_lock_exclusive_guard()?;
        // SAFETY: the exclusive write bit proves no other strong handle exists
        // and blocks weak upgrades until the guard is dropped.
        let result = mutate(unsafe { &mut *(*pointer).get() });
        drop(guard);
        let cycle_capable = self.with_kind(is_cycle_node);
        let address = self.heap_address();
        let _ = self.with_heap_arc(register_cycle_node);
        if cycle_capable {
            mark_cycle_candidate_at(address);
        }
        Some(result)
    }

    /// Appends `text` to a text value's buffer.
    ///
    /// A uniquely owned heap text extends its existing allocation without
    /// allocating a new value node; shared text copies first through the
    /// copy-on-write path in [`Value::kind_mut`]. Returns `false` when this
    /// value is not text.
    pub fn append_text(&mut self, text: &str) -> bool {
        if self.as_text().is_none() {
            return false;
        }
        if let Some(mutated) = self.with_unique_kind_mut(|kind| match kind {
            ValueKind::Text(existing) => {
                existing.push_str(text);
                true
            }
            _ => false,
        }) {
            return mutated;
        }
        match &mut *self.kind_mut() {
            ValueKind::Text(existing) => {
                existing.push_str(text);
                true
            }
            _ => false,
        }
    }

    /// Appends another value's text to this text in place when this value is
    /// its only owner. Returns `false` when either side is not text or when
    /// the receiver is shared and must be concatenated copy-on-write by the
    /// caller.
    pub fn try_concat_text(&mut self, right: &Value) -> bool {
        let Some(extra) = right.as_text() else {
            return false;
        };
        self.with_unique_kind_mut(|kind| match kind {
            ValueKind::Text(existing) => {
                existing.push_str(extra);
                true
            }
            _ => false,
        })
        .unwrap_or(false)
    }

    /// Replaces the item at `index` of a list, mutating in place when this
    /// value uniquely owns its node and list storage.
    ///
    /// A shared list copies the node and storage before writing, so every alias
    /// keeps the value it was bound to. Out-of-bounds indices and non-list
    /// values are refused with a clean runtime error rather than a panic.
    pub fn set_index(&mut self, index: usize, value: Value) -> Result<()> {
        self.set_index_at(Span::unknown(), index, value)
    }

    /// [`Value::set_index`] with an explicit diagnostic span.
    pub fn set_index_at(&mut self, span: Span, index: usize, value: Value) -> Result<()> {
        let len = match self.as_list() {
            Some(items) => items.len(),
            None => {
                return Err(Error::Runtime(
                    "set_index requires a list".to_string(),
                    span,
                ))
            }
        };
        if index >= len {
            return Err(Error::Runtime(
                format!(
                    "Index {} is out of bounds: length is {}, {}",
                    index,
                    len,
                    if len == 0 {
                        "the list is empty, so it has no valid index".to_string()
                    } else {
                        format!("valid indexes are 0 to {}", len - 1)
                    }
                ),
                span,
            ));
        }
        let inserted = if is_cycle_value(&value) {
            Some(cycle_node_address(&value))
        } else {
            None
        };
        let mut staged = Some(value);
        let displaced = match self.with_unique_kind_mut(|kind| match kind {
            ValueKind::List(items) => {
                items.set_index(index, staged.take().expect("list checked above"))
            }
            _ => None,
        }) {
            Some(result) => result,
            None => {
                let value = staged.take().expect("list checked above");
                match &mut *self.kind_mut() {
                    ValueKind::List(items) => items.set_index(index, value),
                    _ => None,
                }
            }
        };
        if let Some(address) = inserted {
            note_graph_mutation_at(Some(address));
        }
        note_released_optional(displaced);
        Ok(())
    }

    /// Extracts a uniquely owned list's storage, leaving an inline empty list
    /// placeholder in the owning node so the node itself can be reused.
    ///
    /// The shell node is marked detached before the exclusive lock is released
    /// and stays detached until [`Value::put_unique_list_items`] restores the
    /// list, so a concurrent weak upgrade observes `None` instead of the
    /// temporary empty placeholder and cannot turn the restore into a copy.
    pub(crate) fn take_unique_list_items(&mut self) -> Option<SmallList> {
        let pointer = self.heap_ptr()?;
        // SAFETY: this value owns one strong handle, so reconstructing the
        // handle without taking ownership is valid for the lifetime of the lock.
        let handle = unsafe { ManuallyDrop::new(HeapRc::from_raw(pointer)) };
        let guard = handle.try_lock_exclusive_guard()?;
        // SAFETY: the exclusive lock proves no other strong handle or weak
        // upgrade can reach the cell while this borrow is live.
        let kind = unsafe { &mut *(*pointer).get() };
        let ValueKind::List(items) = kind else {
            return None;
        };
        // Publish the detached state while the write bit still blocks weak
        // upgrades, so there is no window where the empty shell is visible.
        handle.header().set_detached(true);
        let taken = std::mem::replace(items, SmallList::from_values(std::iter::empty()));
        drop(guard);
        Some(taken)
    }

    /// Restores a list into a node that [`Value::take_unique_list_items`] left
    /// holding an empty placeholder.
    pub(crate) fn put_unique_list_items(
        &mut self,
        items: SmallList,
    ) -> std::result::Result<(), SmallList> {
        let Some(pointer) = self.heap_ptr() else {
            return Err(items);
        };
        // SAFETY: this value owns one strong handle, so reconstructing the
        // handle without taking ownership is valid for the lifetime of the lock.
        let handle = unsafe { ManuallyDrop::new(HeapRc::from_raw(pointer)) };
        let Some(guard) = handle.lock_detached_guard() else {
            return Err(items);
        };
        // SAFETY: exclusive ownership was just re-established.
        let kind = unsafe { &mut *(*pointer).get() };
        if !matches!(kind, ValueKind::List(_)) {
            handle.header().set_detached(false);
            drop(guard);
            return Err(items);
        }
        *kind = ValueKind::List(items);
        // The write bit still excludes weak upgrades, so clearing the detached
        // flag here cannot expose a half-restored shell.
        handle.header().set_detached(false);
        drop(guard);
        let cycle_capable = self.with_kind(is_cycle_node);
        let address = self.heap_address();
        let _ = self.with_heap_arc(register_cycle_node);
        if cycle_capable {
            mark_cycle_candidate_at(address);
        }
        Ok(())
    }

    /// Maps every element of a list, reusing the list node and buffer in place
    /// when this value is its only owner and copying for a shared handle.
    ///
    /// Errors are reported with [`Span::unknown`]. Callers that have a source
    /// span should use [`Value::into_mapped_at`] instead.
    pub fn into_mapped<F>(self, f: F) -> Result<Value>
    where
        F: FnMut(Value) -> Result<Value>,
    {
        self.into_mapped_at(Span::unknown(), f)
    }

    /// Maps every element of a list, reusing the list node and buffer in place
    /// when this value is its only owner and copying for a shared handle.
    ///
    /// The type-mismatch refusal names `span`, so an engine wiring this call
    /// into `map` reports the call site rather than an unknown location.
    pub fn into_mapped_at<F>(mut self, span: Span, mut f: F) -> Result<Value>
    where
        F: FnMut(Value) -> Result<Value>,
    {
        let Some(mut items) = self.take_unique_list_items() else {
            let items = match self.into_kind() {
                ValueKind::List(items) => items,
                _ => {
                    return Err(Error::Runtime(
                        "map requires a list and a function".to_string(),
                        span,
                    ))
                }
            };
            let mut mapped = Vec::with_capacity(items.len());
            for item in items.iter() {
                mapped.push(f(item.clone())?);
            }
            return Ok(Value::list(mapped));
        };
        let len = items.len();
        for index in 0..len {
            let item = items
                .value_at(index)
                .expect("the index is within the list's current length");
            let mapped = f(item)?;
            items.set_index(index, mapped);
        }
        match self.put_unique_list_items(items) {
            Ok(()) => Ok(self),
            Err(items) => Ok(Value::list(items.to_vec())),
        }
    }

    /// Filters a list, compacting the existing buffer in place when this value
    /// is its only owner and copying for a shared handle.
    ///
    /// Errors are reported with [`Span::unknown`]. Callers that have a source
    /// span should use [`Value::into_filtered_at`] instead.
    pub fn into_filtered<F>(self, predicate: F) -> Result<Value>
    where
        F: FnMut(Value) -> Result<bool>,
    {
        self.into_filtered_at(Span::unknown(), predicate)
    }

    /// Filters a list, compacting the existing buffer in place when this value
    /// is its only owner and copying for a shared handle.
    ///
    /// The type-mismatch refusal names `span`, so an engine wiring this call
    /// into `filter` reports the call site rather than an unknown location.
    pub fn into_filtered_at<F>(mut self, span: Span, mut predicate: F) -> Result<Value>
    where
        F: FnMut(Value) -> Result<bool>,
    {
        let Some(mut items) = self.take_unique_list_items() else {
            let items = match self.into_kind() {
                ValueKind::List(items) => items,
                _ => {
                    return Err(Error::Runtime(
                        "filter requires a list and a function".to_string(),
                        span,
                    ))
                }
            };
            let mut kept = Vec::new();
            for item in items.iter() {
                if predicate(item.clone())? {
                    kept.push(item.clone());
                }
            }
            return Ok(Value::list(kept));
        };
        let len = items.len();
        let mut write = 0usize;
        for index in 0..len {
            let item = items
                .value_at(index)
                .expect("the index is within the list's current length");
            if predicate(item)? {
                if write != index {
                    let original = items
                        .value_at(index)
                        .expect("the index is within the list's current length");
                    items.set_index(write, original);
                }
                write += 1;
            }
        }
        let items = items.into_taken(write);
        match self.put_unique_list_items(items) {
            Ok(()) => Ok(self),
            Err(items) => Ok(Value::list(items.to_vec())),
        }
    }

    /// The variants a slice of values holds, borrowed in order.
    ///
    /// Slice patterns need a slice of the same element type, and the variants
    /// are behind each value's pointer, so this collects their borrows. The
    /// original slice stays available for bindings that need a `&Value`.
    pub(crate) fn kinds(values: &[Value]) -> Vec<ValueKind> {
        values.iter().map(Value::kind).collect()
    }

    /// Wraps a variant behind the one-word handle.
    ///
    /// Construction of a record, list or object does not register a cycle
    /// node. Such a value that is only built and read cannot close a cycle:
    /// every cycle needs an edge written after both endpoints exist, and the
    /// only writer is [`Value::kind_mut`], which registers on drop. Keeping
    /// those kinds off the registry path is what makes building one as cheap as
    /// building a scalar, which the bootstrap compiler depends on.
    ///
    /// A function is the exception. Filling its `lru_cache` is a second write
    /// path that closes a cycle without `kind_mut`, so a function registers
    /// when it is constructed. Functions are rare next to records and lists, so
    /// the hot path stays clean.
    pub fn from_kind(kind: ValueKind) -> Value {
        let register = matches!(&kind, ValueKind::Function(_));
        let value = Value::encode_kind_unregistered(kind);
        if register {
            let _ = value.with_heap_arc(register_cycle_node);
        }
        value
    }

    /// Encodes `kind` into a [`Value`] without the function-registration side
    /// effect [`Value::from_kind`] applies.
    ///
    /// [`KindMut::drop`] uses this to write a scalar's scratch variant back into
    /// its word and then registers the resulting heap node exactly once, just
    /// as it does for a copied container node. Keeping the registration in one
    /// place there avoids double-registering a scalar promoted to a function.
    fn encode_kind_unregistered(kind: ValueKind) -> Value {
        match kind {
            ValueKind::Nothing => Value::from_word(TAG_NOTHING),
            ValueKind::Number(number) => Value::from_word(Value::encode_number(number)),
            ValueKind::YesNo(flag) => Value::from_word(TAG_YESNO | u64::from(flag)),
            other => {
                let handle = HeapRc::new(CycleCell::new(other));
                Value::encode_heap_arc(handle)
            }
        }
    }

    /// The variant this value holds, moved out of the handle.
    ///
    /// When this value holds the last handle the variant moves without copying.
    /// When another handle still shares it the variant is cloned, because the
    /// caller asked to own one and the other binding must keep its value.
    pub fn into_kind(self) -> ValueKind {
        let Some(pointer) = self.heap_ptr() else {
            return self
                .inline_kind()
                .expect("a non-heap value has an inline kind");
        };
        // SAFETY: this value owned one strong handle; taking it and forgetting
        // the value transfers that handle to `handle` exactly once.
        let handle = unsafe { HeapRc::from_raw(pointer) };
        std::mem::forget(self);
        match HeapRc::try_unwrap(handle) {
            Ok(kind) => {
                // Taking the variant out skips the node's own `Drop`, so record
                // any child edge that will outlive it as a purple root first.
                let variant = kind.get();
                // SAFETY: `kind` is uniquely owned here and stays alive until
                // `into_inner` moves the variant out below.
                note_dropped_node_edges(unsafe { &*variant });
                kind.into_inner(pointer)
            }
            Err(shared) => unsafe { (*shared.get()).clone() },
        }
    }

    /// Registers this value as a cycle node.
    ///
    /// Runtime writes register automatically when the `KindMut` guard is
    /// dropped. This hook is for a host that reaches a container's storage
    /// without [`Value::kind_mut`], such as an embedding that must close a
    /// cycle on a node other bindings already share. The host must call it
    /// after the write; otherwise the collector cannot see that node.
    #[doc(hidden)]
    pub fn register_cycle_candidate(&self) {
        let _ = self.with_heap_arc(register_cycle_node);
    }

    /// Whether this value's heap header has already been promoted to shared
    /// atomic counting.
    #[cfg(test)]
    pub(crate) fn is_promoted_for_test(&self) -> bool {
        self.with_heap_arc(|node| node.header().is_promoted_for_test())
            .unwrap_or(false)
    }

    /// Promotes every heap node and shared container reachable from this value
    /// to atomic shared counting.
    ///
    /// This is the explicit Send boundary: a value handed to another thread
    /// (through `channel`, `parallel`, or a host thread) must have all of its
    /// reference counts promoted before the other thread can touch them. A
    /// unique isolated subgraph still moves as one handle without copying; its
    /// counts simply switch from local non-atomic loads/stores to atomic RMWs.
    pub fn promote_for_send(&self) {
        let mut stack: Vec<Value> = vec![self.clone()];
        let mut visited: HashSet<usize> = HashSet::new();
        while let Some(value) = stack.pop() {
            let Some(pointer) = value.heap_ptr() else {
                continue;
            };
            if !visited.insert(pointer as usize) {
                continue;
            }
            let _ = value.with_heap_arc(|node| node.promote());
            value.with_kind(|kind| match kind {
                ValueKind::Record(fields) => {
                    fields.promote();
                    for child in fields.values() {
                        stack.push(child.clone());
                    }
                }
                ValueKind::Object(object) => {
                    object.fields.promote();
                    for child in object.fields.values() {
                        stack.push(child.clone());
                    }
                }
                ValueKind::List(items) => {
                    items.promote_storage();
                    if !items.is_numeric() {
                        for child in items.iter() {
                            stack.push(child.clone());
                        }
                    }
                }
                ValueKind::Weak(weak) => {
                    // A weak handle can be upgraded on the receiving thread, so
                    // the target graph must use shared atomic counting before
                    // it crosses the boundary even though this handle alone
                    // does not keep the target alive.
                    weak.handle.promote();
                    if let Some(target) = weak.upgrade() {
                        stack.push(target);
                    }
                }
                ValueKind::Function(function) => {
                    // A `CapturedScope` (and the `function.captured` /
                    // `module_scope` lists holding it) is a `std::sync::Arc`
                    // over an `IndexMap<String, Value>`, not a `Shared`/`HeapRc`
                    // container with an intrusive local header, so its own
                    // storage is already atomic and only the child values need
                    // promotion.
                    for scope in function.captured.iter() {
                        for child in scope.values() {
                            stack.push(child.clone());
                        }
                    }
                    if let Some(scope) = &function.module_scope {
                        for child in scope.values() {
                            stack.push(child.clone());
                        }
                    }
                    if let Some(cache) = function.cache.get() {
                        let entries = {
                            let cache = cache
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            cache.entries().to_vec()
                        };
                        for (args, entry) in entries {
                            for arg in args {
                                stack.push(arg);
                            }
                            stack.push(entry.value);
                            for child in entry.frame.values() {
                                stack.push(child.clone());
                            }
                        }
                    }
                }
                _ => {}
            });
        }
    }

    /// The `nothing` value.
    pub fn Nothing() -> Value {
        Value::from_word(TAG_NOTHING)
    }

    /// Whether two handles refer to the same value node.
    ///
    /// Used by the interpreter's owned-push path to confirm that a target
    /// binding still holds the same list it read before evaluating the
    /// appended value; a different handle means the value changed underneath
    /// and the normal copy-on-write call path must run.
    ///
    /// Inline scalars have no shared node: independently constructed scalars
    /// are distinct values even when their bits match (and canonical `NaN`
    /// must never compare equal to itself), so they never report node identity
    /// and callers fall through to structural comparison.
    pub(crate) fn ptr_eq(&self, other: &Value) -> bool {
        match (self.heap_ptr(), other.heap_ptr()) {
            (Some(left), Some(right)) => std::ptr::eq(left, right),
            _ => false,
        }
    }

    /// A number, as a `f64`.
    pub fn Number(number: f64) -> Value {
        Value::from_word(Value::encode_number(number))
    }

    /// A text value.
    ///
    /// Anything that converts to [`SmallString`] is accepted, so a short
    /// literal can be stored inline without building a `String` first.
    pub fn Text(text: impl Into<SmallString>) -> Value {
        Value::from_kind(ValueKind::Text(text.into()))
    }

    /// A `yes`/`no` value.
    pub fn YesNo(flag: bool) -> Value {
        Value::from_word(TAG_YESNO | u64::from(flag))
    }

    /// A list backed by the given storage, inlined when it is short enough.
    pub fn List(items: impl Into<SmallList>) -> Value {
        Value::from_kind(ValueKind::List(items.into()))
    }

    /// A record backed by shared storage.
    pub fn Record(fields: Shared<Fields>) -> Value {
        Value::from_kind(ValueKind::Record(fields))
    }

    /// An object payload.
    pub fn Object(object: Box<ObjectValue>) -> Value {
        Value::from_kind(ValueKind::Object(object))
    }

    /// A function payload.
    pub fn Function(function: Box<FunctionValue>) -> Value {
        Value::from_kind(ValueKind::Function(function))
    }

    /// A builtin's name.
    pub fn Builtin(name: String) -> Value {
        Value::from_kind(ValueKind::Builtin(name))
    }

    /// A calendar date and time.
    pub fn Date(date: Box<NaiveDateTime>) -> Value {
        Value::from_kind(ValueKind::Date(date))
    }

    /// A span of time.
    pub fn Duration(duration: Box<TimeDelta>) -> Value {
        Value::from_kind(ValueKind::Duration(duration))
    }

    /// An exact base-10 number.
    pub fn Decimal(decimal: Box<Decimal>) -> Value {
        Value::from_kind(ValueKind::Decimal(decimal))
    }

    /// An exact arbitrary-precision integer value.
    pub fn BigInt(bigint: Box<BigInt>) -> Value {
        Value::from_kind(ValueKind::BigInt(bigint))
    }

    /// A weak reference to another heap-backed value.
    pub fn Weak(weak: WeakValue) -> Value {
        Value::from_kind(ValueKind::Weak(Box::new(weak)))
    }

    /// Builds a weak reference to this heap value, or `None` when the value is
    /// not a legal weak target.
    ///
    /// Legal targets are the heap-backed language kinds a program can own and
    /// observe: text, list, record, object, function, date, duration, decimal
    /// and bigint. Inline scalars have no allocation header, while builtins and
    /// other weak handles are refused rather than wrapped as targets.
    pub fn downgrade(&self) -> Option<WeakValue> {
        let allowed = self.with_kind(|kind| {
            matches!(
                kind,
                ValueKind::Text(_)
                    | ValueKind::List(_)
                    | ValueKind::Record(_)
                    | ValueKind::Object(_)
                    | ValueKind::Function(_)
                    | ValueKind::Date(_)
                    | ValueKind::Duration(_)
                    | ValueKind::Decimal(_)
                    | ValueKind::BigInt(_)
            )
        });
        if !allowed {
            return None;
        }
        let pointer = self.heap_ptr()?;
        // SAFETY: this handle keeps the allocation alive for the borrow.
        let handle = unsafe { ManuallyDrop::new(HeapRc::from_raw(pointer)) };
        Some(WeakValue {
            handle: HeapRc::downgrade(&handle),
        })
    }

    /// A list holding `items`.
    pub fn list(items: Vec<Value>) -> Value {
        Value::List(SmallList::new(items))
    }

    /// A record holding `fields`.
    pub fn record(fields: Fields) -> Value {
        Value::Record(Shared::new_typed(fields, TYPE_RECORD))
    }

    /// An object of type `name` holding `fields`.
    pub fn object(name: String, fields: Fields) -> Value {
        Value::Object(Box::new(ObjectValue {
            name,
            fields: Shared::new_typed(fields, TYPE_RECORD),
        }))
    }

    /// The items of this list, moved out of the handle.
    ///
    /// When this value holds the only handle to its variant the items move
    /// without copying, so a caller that consumed a list — a transformation
    /// the VM owns the only handle to — reaches the buffer without allocating.
    /// When another binding still shares it the items are cloned, which is the
    /// copy-on-write rule.
    pub fn into_list(self) -> Option<SmallList> {
        match self.into_kind() {
            ValueKind::List(items) => Some(items),
            _ => None,
        }
    }

    /// Appends `value` to this list if it is a list, growing the storage in
    /// place when this value holds the only handle to it and copying it when it
    /// does not.
    ///
    /// This is the whole of the growth contract in one place, and both callers
    /// of a growing list go through it: `push`, which returns the grown list, and
    /// `append`, which writes it back through a name. What it never does is
    /// grow a list another binding can see, which is what makes sharing the
    /// storage invisible.
    pub fn append(&mut self, value: Value) -> bool {
        let inserted = if is_cycle_value(&value) {
            Some(cycle_node_address(&value))
        } else {
            None
        };
        let mut staged = Some(value);
        let unique = self.with_unique_kind_mut(|kind| match kind {
            ValueKind::List(items) => {
                items.push(staged.take().expect("value staged for append"));
                if let Some(address) = inserted {
                    note_graph_mutation_at(Some(address));
                }
                true
            }
            _ => false,
        });
        if let Some(appended) = unique {
            return appended;
        }
        let value = staged.take().expect("value not consumed by unique path");
        match &mut *self.kind_mut() {
            ValueKind::List(items) => {
                items.push(value);
                if let Some(address) = inserted {
                    note_graph_mutation_at(Some(address));
                }
                true
            }
            _ => false,
        }
    }

    /// Writes `value` to the field `name` of this record or object, copying the
    /// shared field map first when another binding still refers to it.
    ///
    /// Records and objects are both writable by `set x.field to ...`, and both
    /// go through this one method so a field write cannot silently disappear on
    /// one kind while it works on the other. Any other kind is left alone and
    /// reported by the `false` answer rather than replaced with a field map.
    pub fn set_field(&mut self, name: &str, value: Value) -> bool {
        let inserted = if is_cycle_value(&value) {
            Some(cycle_node_address(&value))
        } else {
            None
        };
        let mut staged = Some(value);
        let unique = self.with_unique_kind_mut(|kind| {
            let fields = match kind {
                ValueKind::Record(fields) => fields,
                ValueKind::Object(object) => &mut object.fields,
                _ => return None,
            };
            let map = Shared::make_mut(fields);
            let value = staged.take().expect("value staged for set_field");
            if let Some(slot) = map.get_mut(name) {
                Some(Some(std::mem::replace(slot, value)))
            } else {
                Some(map.insert(name.to_string(), value))
            }
        });
        let displaced = match unique {
            Some(Some(displaced)) => displaced,
            Some(None) => return false,
            None => {
                let value = staged.take().expect("value not consumed by unique path");
                match &mut *self.kind_mut() {
                    ValueKind::Record(fields) => {
                        let map = Shared::make_mut(fields);
                        if let Some(slot) = map.get_mut(name) {
                            Some(std::mem::replace(slot, value))
                        } else {
                            map.insert(name.to_string(), value)
                        }
                    }
                    ValueKind::Object(object) => {
                        let map = Shared::make_mut(&mut object.fields);
                        if let Some(slot) = map.get_mut(name) {
                            Some(std::mem::replace(slot, value))
                        } else {
                            map.insert(name.to_string(), value)
                        }
                    }
                    _ => return false,
                }
            }
        };
        // Storing a cycle-capable value gives its node an outside handle. A
        // parked sweep records that address so it can re-seed liveness for the
        // node instead of trusting a count that predates the new edge.
        if let Some(address) = inserted {
            note_graph_mutation_at(Some(address));
        }
        // A replaced field is an edge leaving the graph without going through a
        // binding, so note it like any other release. A displaced cycle whose
        // only outside handle was this field is then buffered before the old
        // value drops instead of waiting for the end-of-run registry sweep.
        note_released_optional(displaced);
        true
    }
}

use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet};
use std::sync::MutexGuard;

/// A cell whose contents only [`collect_cycles`] mutates through a shared
/// handle.
///
/// Normal writes still copy first in [`Value::kind_mut`], so safe code cannot
/// reach the interior mutability. The collector writes only to a node that
/// trial deletion has proved unreachable, meaning every strong handle to it is
/// an edge inside the graph being collected. The manual `Send`/`Sync` say that:
/// a reachable value always has an outside reference and is never written, so a
/// handle sent to another thread is never raced by the collector.
///
/// That last sentence is the whole thread-safety argument, and it is why a
/// reader needs no lock. A safe reader must hold a `Value` handle for as long as
/// it borrows the variant through [`Value::kind`]. That handle is an outside
/// strong reference, so the root test counts the node as live and the collector
/// never writes it. The only way to obtain a new handle is to clone one that
/// already exists (or to upgrade a `Weak`), and no `Weak` to a value is exposed
/// to a host; a cloned handle's source was already counted. The collector
/// re-checks the count immediately before a write as a second line of defence.
struct CycleCell(UnsafeCell<ValueKind>);

// The tagged heap encoding shifts node addresses right by three bits, so every
// node the allocator hands out must be 8-byte aligned for the direct path.
// Fail at compile time if the cell's layout ever drops below that alignment;
// any address that still cannot be packed directly falls back to the indirect
// table instead of panicking.
const _: () = assert!(std::mem::align_of::<CycleCell>() >= 8);

/// Side table for heap nodes whose address cannot fit in the 48-bit inline
/// payload (high-mapped 52/57-bit virtual addresses, or any misaligned host
/// address). Normal 48-bit hosts never create an entry and never lock it.
struct IndirectHeapNodes {
    /// Live node addresses indexed by the encoded payload; `None` marks a free
    /// slot.
    slots: Vec<Option<usize>>,
    /// Slots released by a dying node, reused before growing `slots`.
    free: Vec<u64>,
    /// Maps a live node address back to its slot so the node's destructor can
    /// release it without threading the index through `CycleCell`.
    reverse: HashMap<usize, u64>,
    /// Unique identity token for each live side-table entry, so a leak report
    /// can distinguish a newly registered entry from one that merely replaced
    /// a baseline entry at the same address or slot.
    entry_ids: HashMap<usize, u64>,
    /// Next identity token assigned to a side-table entry.
    next_entry_id: u64,
}

static INDIRECT_HEAP_NODE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Live nodes forced into the side table even though their address fits the
/// inline payload. Production code never does this; tests use it to exercise
/// the fallback lifecycle on a 48-bit host.
static FORCED_INDIRECT_HEAP_NODE_COUNT: AtomicUsize = AtomicUsize::new(0);
static INDIRECT_HEAP_NODES: OnceLock<Mutex<IndirectHeapNodes>> = OnceLock::new();

/// Serializes unit tests that fabricate indirect side-table state (including a
/// deliberate counter/table imbalance) with any test that opens a leak
/// verification window, whose baseline snapshot reads that state.
#[cfg(test)]
static INDIRECT_TABLE_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquires the indirect side-table test lock.
#[cfg(test)]
pub(crate) fn lock_indirect_table_tests() -> MutexGuard<'static, ()> {
    INDIRECT_TABLE_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn indirect_heap_nodes() -> &'static Mutex<IndirectHeapNodes> {
    INDIRECT_HEAP_NODES.get_or_init(|| {
        Mutex::new(IndirectHeapNodes {
            slots: Vec::new(),
            free: Vec::new(),
            reverse: HashMap::new(),
            entry_ids: HashMap::new(),
            next_entry_id: 0,
        })
    })
}

fn register_indirect_heap_node(pointer: *const CycleCell) -> u64 {
    let address = pointer as usize;
    let mut table = indirect_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = match table.free.pop() {
        Some(index) => {
            table.slots[index as usize] = Some(address);
            index
        }
        None => {
            let index = table.slots.len() as u64;
            assert!(
                index <= PAYLOAD_MASK,
                "indirect heap node table exhausted its 48-bit index space"
            );
            table.slots.push(Some(address));
            index
        }
    };
    table.reverse.insert(address, index);
    table.next_entry_id = table.next_entry_id.wrapping_add(1).max(1);
    let entry_id = table.next_entry_id;
    table.entry_ids.insert(address, entry_id);
    INDIRECT_HEAP_NODE_COUNT.fetch_add(1, Ordering::SeqCst);
    TAG_HEAP_INDIRECT | index
}

fn lookup_indirect_heap_node(index: u64) -> *const CycleCell {
    let table = indirect_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let address = table
        .slots
        .get(index as usize)
        .and_then(|slot| *slot)
        .expect("indirect heap node slot is live");
    address as *const CycleCell
}

fn unregister_indirect_heap_node(pointer: *const CycleCell) {
    if INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst) == 0 {
        return;
    }
    let address = pointer as usize;
    // A direct-encoded node has an address that fits the inline payload, and
    // production code only registers a side-table entry when that fit fails.
    // Skip the process-wide table lock for the direct path even when a
    // fallback host has made the table non-empty.
    if Value::try_encode_inline_heap_address(address as u64).is_some()
        && FORCED_INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst) == 0
    {
        return;
    }
    let mut table = indirect_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(index) = table.reverse.remove(&address) {
        table.entry_ids.remove(&address);
        if let Some(slot) = table.slots.get_mut(index as usize) {
            *slot = None;
        }
        table.free.push(index);
        if Value::try_encode_inline_heap_address(address as u64).is_some() {
            let _ = FORCED_INDIRECT_HEAP_NODE_COUNT.try_update(
                Ordering::SeqCst,
                Ordering::SeqCst,
                |count| count.checked_sub(1),
            );
        }
        INDIRECT_HEAP_NODE_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
fn indirect_heap_slot_index(address: usize) -> Option<u64> {
    let table = indirect_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    table.reverse.get(&address).copied()
}

impl CycleCell {
    fn new(value: ValueKind) -> Self {
        Self(UnsafeCell::new(value))
    }

    fn get(&self) -> *mut ValueKind {
        self.0.get()
    }

    fn into_inner(self, allocated_at: *const CycleCell) -> ValueKind {
        untrack_live_heap_node(allocated_at);
        unregister_indirect_heap_node(allocated_at);
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: `this` is owned and its inner value is read exactly once.
        // ManuallyDrop suppresses the node-teardown hook only where the caller
        // has already recorded the node being dismantled.
        unsafe { std::ptr::read(this.0.get()) }
    }
}

impl Drop for CycleCell {
    fn drop(&mut self) {
        untrack_live_heap_node(self as *const CycleCell);
        unregister_indirect_heap_node(self as *const CycleCell);
        // Move the variant out before it drops and leave a scalar behind for
        // the field's automatic drop. Any child that stays shared after this
        // node dies is then already a purple root, so a cycle behind the node
        // is reclaimed by the next bounded step instead of hiding from it.
        let kind = unsafe { std::ptr::replace(self.0.get(), ValueKind::Nothing) };
        note_dropped_node_edges(&kind);
        drop(kind);
    }
}

/// A mutable borrow of a [`Value`]'s variant that publishes the new node to
/// cycle collection and leak tracking when the borrow ends.
///
/// [`Value::kind_mut`] copies a heap-backed variant into a fresh, unregistered
/// node, so while this guard is alive neither a collector nor a leak snapshot
/// can see the node being written; an inline scalar stays inline in the value's
/// word and is held in the guard's scratch variant instead. Dropping the guard
/// writes the scratch
/// scalar back (encoding a heap node only if the variant actually changed to a
/// heap kind) and publishes any heap node to a later collection. A guard that
/// published a cycle-capable node also arms the next end-of-run pass. A write
/// can close a cycle on the node it just installed, and that cycle may then
/// lose its last outside binding through a path that never notes the release
/// (a whole scope or global map dropped at once, or a non-binding handle
/// dropped). Marking the candidate here, on the same write that could close the
/// cycle, means those paths cannot hide a cycle behind the allocation-free
/// staging slot.
pub struct KindMut<'a> {
    value: &'a mut Value,
    /// The variant of an inline scalar, mutated in place and written back on
    /// drop. `None` means `value` itself holds the fresh heap node.
    inline: Option<ValueKind>,
}

impl std::ops::Deref for KindMut<'_> {
    type Target = ValueKind;

    fn deref(&self) -> &ValueKind {
        if let Some(kind) = &self.inline {
            return kind;
        }
        let pointer = self
            .value
            .heap_ptr()
            .expect("kind_mut installs a heap node for a heap-backed value");
        // SAFETY: the fresh node is owned by this value and is not published to
        // the collector or the leak verifier until this guard drops, so no
        // other thread can read its cell while this shared borrow is live.
        unsafe { &*(*pointer).get() }
    }
}

impl std::ops::DerefMut for KindMut<'_> {
    fn deref_mut(&mut self) -> &mut ValueKind {
        if let Some(kind) = &mut self.inline {
            return kind;
        }
        let pointer = self
            .value
            .heap_ptr()
            .expect("kind_mut installs a heap node for a heap-backed value");
        // SAFETY: `kind_mut` installed an unregistered node behind `value`,
        // and this guard is the only handle to it; no collector can upgrade a
        // weak handle that does not exist yet and no leak snapshot can read a
        // node that has not been tracked yet.
        unsafe { &mut *(*pointer).get() }
    }
}

impl Drop for KindMut<'_> {
    fn drop(&mut self) {
        // A heap-backed guard owns a fresh node that `kind_mut` deliberately
        // kept out of leak tracking until the write finished. A promoted inline
        // scalar already went through `encode_heap_arc`, which tracked it after
        // its payload was fully written.
        let fresh_heap_node = self.inline.is_none();
        if let Some(kind) = self.inline.take() {
            *self.value = Value::encode_kind_unregistered(kind);
        }
        let cycle_capable = self.value.with_kind(is_cycle_node);
        let address = self.value.heap_address();
        let _ = self.value.with_heap_arc(register_cycle_node);
        if fresh_heap_node {
            // Publish only after the mutation is complete, so a concurrent
            // snapshot can never read this cell while `deref_mut` holds it.
            let _ = self.value.with_heap_arc(track_live_heap_node);
        }
        if cycle_capable {
            // A write can close a cycle, and the cycle can then be torn down
            // without any release hook call. Arm the end-of-run pass
            // from the write itself so that shape is still collected.
            mark_cycle_candidate_at(address);
        }
    }
}

// SAFETY: the collector is the only interior writer, and it writes a node only
// after proving no handle outside the unreachable graph exists. There is no
// sound way for another thread to hold such a node while it is written. `Sync`
// also requires `ValueKind: Sync` because [`Value::kind`] hands out a `&ValueKind`
// from the interior cell, and a shared reference across threads is sound only
// when the payload is `Sync`; `Send` alone would let a `Send`-but-not-`Sync`
// payload be read concurrently.
unsafe impl Send for CycleCell {}
unsafe impl Sync for CycleCell {}

// `Value` carries `PhantomData<HeapRc<CycleCell>>`, so its derived `Send`/`Sync`
// bounds are whatever `CycleCell` and `ValueKind` allow. Anchor those facts
// here as compile-time checks: if a future payload stops being `Send`/`Sync`,
// or `CycleCell` loses its justified manual impls, this fails to compile
// instead of leaving `Value` silently auto-trait through its raw `u64` word.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CycleCell>();
    assert_send_sync::<HeapRc<CycleCell>>();
    assert_send_sync::<ValueKind>();
    assert_send_sync::<Value>();
};

const CYCLE_INLINE_NODES: usize = 1024;

/// The cycle registry for one thread.
///
/// Only a mutation registers a value (see [`KindMut::drop`]); a function also
/// registers when it is constructed because its `lru_cache` is a second write
/// path. Plain construction of a record, list or object does not register
/// anything. The registry is therefore small in a program that builds but never
/// writes containers, and the first entry still lives in the fixed slot so a
/// program whose first write closes a cycle does not allocate just to remember
/// it. A thread that mutates more cycle-capable values than
/// [`CYCLE_INLINE_NODES`] spills into a `Vec`; this only changes allocation
/// behaviour at that point, not which values the collector can see.
struct CycleNodes {
    slots: [Option<HeapWeak<CycleCell>>; CYCLE_INLINE_NODES],
    len: usize,
    spill: Vec<HeapWeak<CycleCell>>,
    compact_at: usize,
}

impl CycleNodes {
    const fn new() -> Self {
        Self {
            slots: [const { None }; CYCLE_INLINE_NODES],
            len: 0,
            spill: Vec::new(),
            compact_at: CYCLE_INLINE_NODES,
        }
    }

    fn push(&mut self, node: HeapWeak<CycleCell>) {
        if self.len < CYCLE_INLINE_NODES {
            self.slots[self.len] = Some(node);
            self.len += 1;
        } else {
            self.spill.push(node);
            if self.spill.len() >= self.compact_at {
                self.compact();
            }
        }
    }

    /// Drops the dead handles and moves the survivors back into the inline
    /// slots. Without this the spill would grow for the whole life of the
    /// thread, remembering every cycle-capable value ever created rather than
    /// the ones still alive, and end-of-run collection would be linear in total
    /// allocations. The trigger doubles with the live set, so a large but
    /// stable graph is not compacted on every push.
    fn compact(&mut self) {
        let mut seen = HashSet::new();
        let live: Vec<_> = self
            .entries()
            .filter(|weak| weak.strong_count() > 0)
            .filter(|weak| seen.insert(weak.as_ptr() as usize))
            .cloned()
            .collect();
        for slot in &mut self.slots {
            *slot = None;
        }
        self.len = 0;
        self.spill.clear();
        for weak in live {
            if self.len < CYCLE_INLINE_NODES {
                self.slots[self.len] = Some(weak);
                self.len += 1;
            } else {
                self.spill.push(weak);
            }
        }
        self.compact_at = self.spill.len().saturating_mul(2).max(CYCLE_INLINE_NODES);
    }

    fn entries(&self) -> impl Iterator<Item = &HeapWeak<CycleCell>> {
        self.slots[..self.len]
            .iter()
            .filter_map(Option::as_ref)
            .chain(self.spill.iter())
    }
}

impl Default for CycleNodes {
    fn default() -> Self {
        Self::new()
    }
}

/// One registry slot owned by a thread that is still running, or retained after
/// that thread exits while nodes it remembered are still alive.
///
/// A `Value` is `Send`, so a cycle built on one thread can be moved to another
/// and outlive the thread that created it. The slot therefore cannot live only
/// in the creating thread's TLS: when that thread exits, its handle to the slot
/// drops, but the process-global list keeps the slot strongly while any of its
/// nodes are still alive. `detached` records that the creating thread has
/// finished, which lets a later collection release the slot once the last node
/// it remembered is freed instead of leaking the inline slot array forever.
struct RegistrySlot {
    nodes: Mutex<CycleNodes>,
    detached: AtomicBool,
    id: u64,
}

/// Unique identity token for a registry slot, so a leak report can tell a
/// newly detached slot from one that was already detached at the baseline.
static NEXT_REGISTRY_SLOT_ID: AtomicU64 = AtomicU64::new(0);

impl RegistrySlot {
    fn with_nodes(detached: bool, nodes: CycleNodes) -> Self {
        Self {
            nodes: Mutex::new(nodes),
            detached: AtomicBool::new(detached),
            id: NEXT_REGISTRY_SLOT_ID
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1)
                .max(1),
        }
    }
}

/// Registry slots already merged from the lock-free publication stack.
///
/// Collectors and leak snapshots read or prune this list only while holding
/// [`CYCLE_COLLECTION`], never on the ordinary value-construction or mutation
/// path. Newly promoted and detached slots reach it through
/// [`PUBLISHED_REGISTRY_SLOTS`], so ordinary execution does not take a global
/// mutex to register a cycle-capable node.
static CYCLE_REGISTRIES: Mutex<Vec<Arc<RegistrySlot>>> = Mutex::new(Vec::new());

/// One node on the lock-free registry publication stack.
struct PublishedRegistry {
    slot: Arc<RegistrySlot>,
    next: AtomicPtr<PublishedRegistry>,
}

/// Stack of freshly promoted or detached registry slots waiting to be merged
/// into [`CYCLE_REGISTRIES`]. Publication is a single CAS, so a thread that
/// creates its first cycle registry never contends on a process-wide mutex
/// with threads starting or exiting their own.
static PUBLISHED_REGISTRY_SLOTS: AtomicPtr<PublishedRegistry> =
    AtomicPtr::new(std::ptr::null_mut());

/// Publishes `slot` to the lock-free registry stack.
fn publish_registry(slot: Arc<RegistrySlot>) {
    let node = Box::into_raw(Box::new(PublishedRegistry {
        slot,
        next: AtomicPtr::new(std::ptr::null_mut()),
    }));
    loop {
        let head = PUBLISHED_REGISTRY_SLOTS.load(Ordering::Acquire);
        // SAFETY: `node` is uniquely owned until the successful CAS publishes it.
        unsafe { (*node).next.store(head, Ordering::Relaxed) };
        if PUBLISHED_REGISTRY_SLOTS
            .compare_exchange_weak(head, node, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
    }
}

/// Detaches every slot published since the last collection.
///
/// Callers hold [`CYCLE_COLLECTION`], so only one drainer can run at a time.
/// A publisher racing with the swap pushes onto the fresh stack and is merged
/// by the next collection instead of being lost.
fn drain_published_registries() -> Vec<Arc<RegistrySlot>> {
    let mut head = PUBLISHED_REGISTRY_SLOTS.swap(std::ptr::null_mut(), Ordering::AcqRel);
    let mut slots = Vec::new();
    while !head.is_null() {
        // SAFETY: `head` was created by `publish_registry` and atomically
        // removed from the stack above, so this drainer owns the node.
        let node = unsafe { Box::from_raw(head) };
        let next = node.next.load(Ordering::Acquire);
        slots.push(node.slot);
        head = next;
    }
    slots
}

/// The cycle registry state for one thread.
///
/// A thread's first cycle-capable value is staged in `pending`, a single weak
/// handle that costs no allocation. The full registry (and its inline slot
/// array) is created only when a second value arrives, or when an operation
/// that can close a cycle runs. That keeps ordinary first-value construction —
/// the Phase 152 inline-list and short-text hot paths — allocation-free while
/// still making every node that can take part in a cycle visible to a
/// collector: a cycle needs either a second node or a cycle-closing write, and
/// both promote the staged node.
struct ThreadCycleRegistry {
    pending: Option<HeapWeak<CycleCell>>,
    full: Option<Arc<RegistrySlot>>,
}

/// Serialises every test that can arm or consume the process-wide cycle
/// candidate flag, buffer a purple root, or run a collection.
///
/// The candidate flag, cycle registry and purple-root handoff queue are
/// process-wide, and a test binary runs its tests in parallel in one process,
/// so two tests on different threads can otherwise consume each other's flag,
/// or one test's buffered roots can enter the shared handoff queue while
/// another test asserts exact buffer counts. Every unit test and integration
/// test that executes Redblue code or creates, mutates, or releases a
/// cycle-capable value (a list, record, object, or function) must hold this
/// lock for its whole body — not merely around its assertions — and work its
/// child threads do runs while the parent still holds the guard. The lock is a
/// non-reentrant `Mutex`, so child threads must not call `cycle_test_lock()`
/// (or any guarded helper that takes it) while the parent guard is live, or
/// they will block forever. Tests that only touch scalars or non-value
/// subsystems need not take it. The guard is exposed under the test-only
/// `test-support` feature so integration test binaries, where the library is
/// not built with test cfg, can opt in and serialise against the same
/// process-wide state.
#[cfg(any(test, feature = "test-support"))]
static CYCLE_TEST_SERIAL: Mutex<()> = Mutex::new(());

// How many private purple roots guarded test teardown has discarded on this
// thread, so a test can observe that guard drop accounts for its buffer instead
// of silently dropping roots.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DISCARDED_PURPLE_ROOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// Set when a guarded test releases its serial lock and cleared when a
    /// guard is acquired again. The sibling thread-local destructors consult it
    /// so a guarded test thread's TLS teardown never publishes purple roots or
    /// a registry slot after the next test has taken the lock.
    static CYCLE_TEST_SEALED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread has released a guarded test lock and not re-acquired it.
///
/// Production builds compile this to a constant `false`; guarded test threads
/// only become sealed after their `CycleTestLock` drops, so a mid-test lock
/// handoff does not affect the thread's live values or registry state.
fn cycle_test_teardown_sealed() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        CYCLE_TEST_SEALED
            .try_with(std::cell::Cell::get)
            .unwrap_or(false)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        false
    }
}

/// Guard for [`cycle_test_lock`]; the lock is held until the guard drops.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub struct CycleTestLock {
    _guard: MutexGuard<'static, ()>,
}

/// Name of the most recent guarded test, recorded when its guard drops so a
/// later acquisition that finds shared handoff roots can name the test that
/// last held [`CYCLE_TEST_SERIAL`].
#[cfg(test)]
static CYCLE_TEST_OWNER: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// Whether this thread explicitly opted into publishing leftover purple
    /// roots to the shared handoff queue at thread teardown.
    static DELIBERATE_PURPLE_HANDOFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Acquires the process-wide cycle-test serial lock.
///
/// Test builds keep cross-thread publication opt-in so an unguarded libtest
/// worker thread cannot publish its leftover private roots into
/// `SHARED_PURPLE_BUFFER` while a guarded test is asserting exact buffer
/// counts. The deliberate child-thread handoff tests call
/// `enable_purple_handoff_for_thread` on the child thread, exercising the
/// production publication path explicitly. In lib-test builds the lock also
/// names the owner and reports a shared handoff queue leaked by an earlier
/// guarded test.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn cycle_test_lock() -> CycleTestLock {
    let guard = CYCLE_TEST_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    CYCLE_TEST_SEALED.with(|sealed| sealed.set(false));
    #[cfg(test)]
    {
        let current = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_string();
        let leaked = {
            let mut shared = lock_shared_purple_buffer();
            let count = shared.roots.len();
            if count > 0 {
                *shared = PurpleBuffer::default();
            }
            count
        };
        if leaked > 0 {
            let owner = CYCLE_TEST_OWNER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .unwrap_or_else(|| "<none>".to_string());
            panic!(
                "cycle test isolation violation: {current} acquired the serialized cycle-test lock \
                 while SHARED_PURPLE_BUFFER still held {leaked} purple root(s) left behind by {owner}"
            );
        }
        *CYCLE_TEST_OWNER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(current);
    }
    CycleTestLock { _guard: guard }
}

#[cfg(test)]
impl CycleTestLock {
    /// Flushes this thread's private purple roots to the shared handoff queue
    /// while the serial lock is still held, returning whether any root moved.
    ///
    /// Only the handoff tests call this: they exercise the shared-queue
    /// handoff synchronously under the lock and then drain the queue before
    /// releasing the guard. Ordinary test teardown discards private roots
    /// instead, so one test's cleanup can never mutate global collector state
    /// that a later test observes.
    fn flush_for_handoff(&mut self) -> bool {
        if let Some(drained) = with_thread_purple(std::mem::take) {
            let flushed = !drained.roots.is_empty();
            flush_buffer_to_shared(drained);
            flushed
        } else {
            false
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for CycleTestLock {
    fn drop(&mut self) {
        // Libtest runs each test on its own thread. The thread-local purple
        // buffer would otherwise be flushed only by the TLS destructor after
        // the test body returned and this guard released the serial lock,
        // letting a stale root land in the shared queue while the next locked
        // test is already asserting on that queue. Clear the buffer before the
        // handoff. Discarding (rather than flushing) keeps teardown from
        // mutating process-global collector state, overflowing the shared
        // buffer, or arming the registry backstop that a later test observes.
        // Count what was discarded so a test can pin that this masking is
        // intentional and bounded. A test thread that explicitly opted into
        // deliberate handoff via `enable_purple_handoff_for_thread` retains
        // its private roots for the production teardown path instead.
        let deliberate = {
            #[cfg(test)]
            {
                DELIBERATE_PURPLE_HANDOFF.with(std::cell::Cell::get)
            }
            #[cfg(not(test))]
            {
                false
            }
        };
        if !deliberate {
            let discarded = with_thread_purple(std::mem::take);
            let discarded_roots = discarded.as_ref().map_or(0, |buffer| buffer.roots.len());
            DISCARDED_PURPLE_ROOTS.with(|count| count.set(count.get() + discarded_roots));
            drop(discarded);
        }

        // Seal this thread so its TLS destructors cannot flush purple roots or
        // publish a registry slot after the serial lock is released. The live
        // registry is deliberately left untouched: dropping the guard mid-test
        // (a lock handoff) must not detach a promoted slot or discard a staged
        // node that is still alive. Only actual TLS teardown consults the seal.
        CYCLE_TEST_SEALED.with(|sealed| sealed.set(true));

        #[cfg(test)]
        {
            let current = std::thread::current()
                .name()
                .unwrap_or("<unnamed>")
                .to_string();
            let shared_leaked = {
                let mut shared = lock_shared_purple_buffer();
                let count = shared.roots.len();
                if count > 0 {
                    *shared = PurpleBuffer::default();
                }
                count
            };
            *CYCLE_TEST_OWNER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(current.clone());
            if shared_leaked > 0 && !std::thread::panicking() {
                panic!(
                    "cycle test isolation violation: {current} finished with purple root(s) still \
                     buffered ({shared_leaked} in SHARED_PURPLE_BUFFER) — the test must collect \
                     its own roots"
                );
            }
        }
    }
}

/// Whether this thread may publish purple roots to the shared handoff queue.
///
/// Production always publishes on thread teardown and at a bounded step's
/// deferred boundary. Unit-test builds keep publication opt-in: only a test
/// thread that called `enable_purple_handoff_for_thread` may write to
/// `SHARED_PURPLE_BUFFER`, so an unrelated unguarded libtest worker exiting
/// cannot make a later guarded test observe foreign roots.
#[cfg(not(test))]
fn purple_handoff_allowed() -> bool {
    true
}

#[cfg(test)]
fn purple_handoff_allowed() -> bool {
    DELIBERATE_PURPLE_HANDOFF
        .try_with(std::cell::Cell::get)
        .unwrap_or(false)
}

/// Marks a test thread that deliberately relies on cross-thread purple-root
/// publication from a child thread.
///
/// This opts the thread into the production handoff path for this test process
/// and exempts its private buffer from the guard's teardown drain, so a
/// deliberate handoff test can observe the shared queue the shipping build
/// uses.
#[cfg(test)]
pub(crate) fn enable_purple_handoff_for_thread() {
    DELIBERATE_PURPLE_HANDOFF.with(|opted| opted.set(true));
}

impl Drop for ThreadCycleRegistry {
    /// Detaches the slot when the thread exits, so a cycle moved to another
    /// thread stays registered, and preserves a staged first node the same way.
    fn drop(&mut self) {
        if let Some(full) = &self.full {
            if cycle_test_teardown_sealed() {
                // A guarded test thread reached TLS teardown after releasing the
                // serial lock. Do not mutate its published slot in that
                // post-lock window: dropping the TLS `Arc` leaves the slot
                // ownerless, so a live node it remembers stays registered
                // through the global list and the next registry sweep prunes
                // the slot once its nodes die.
                return;
            }
            // Actual TLS teardown, never a mid-test guard handoff: detaching an
            // already-published slot is thread-exit bookkeeping so a later
            // collection can prune it once its nodes die.
            full.detached.store(true, Ordering::SeqCst);
            return;
        }
        // The thread may have moved its only staged node to another thread
        // before it exited. Keep that node visible to a later collector instead
        // of letting the weak slot vanish with the TLS.
        let Some(pending) = self.pending.take() else {
            return;
        };
        if pending.strong_count() == 0 {
            return;
        }
        if cycle_test_teardown_sealed() {
            // A guarded test thread reached teardown after releasing the serial
            // lock; publishing a new registry slot now would race the next
            // guarded test, so discard the staged handle instead.
            return;
        }
        let mut nodes = CycleNodes::new();
        nodes.push(pending);
        publish_registry(Arc::new(RegistrySlot::with_nodes(true, nodes)));
    }
}

thread_local! {
    /// The cycle registry for the current thread. Registration touches only
    /// this thread's state, so two interpreters on different threads never
    /// serialise their value construction, and a compaction here cannot stall
    /// another thread.
    static THREAD_CYCLE_REGISTRY: RefCell<ThreadCycleRegistry> =
        const { RefCell::new(ThreadCycleRegistry { pending: None, full: None }) };

    /// How many collection passes this thread has run, for the perf guard.
    #[cfg(test)]
    static COLLECTION_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// Whether this thread has seen a release or write that can close a cycle
    /// since its last collection.
    ///
    /// The process-wide flag below is enough to let any thread reclaim a cycle
    /// released elsewhere, but it is a single atomic: whichever collector swaps
    /// it first runs the pass, and the thread that armed it may then find it
    /// already consumed. When that happens while the releasing thread still
    /// holds the last handle, the foreign pass cannot reclaim the cycle and the
    /// releasing thread's own end-of-run pass is skipped, so the garbage waits
    /// for an unrelated collection. Keeping the mark per thread as well means a
    /// thread always collects what it released itself, whatever other threads
    /// do with the shared flag.
    static THREAD_CYCLE_CANDIDATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// How many full registry sweeps this thread has run, for the perf guard.
    #[cfg(test)]
    static FULL_REGISTRY_SWEEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// Weak handles that the next collection on this thread upgrades *after*
    /// the root pass, modelling a handle that appears between the snapshot and
    /// the write. Test-only, so production collection never pays for it.
    #[cfg(test)]
    static LATE_COLLECTION_HANDLES: RefCell<Vec<HeapWeak<CycleCell>>> =
        const { RefCell::new(Vec::new()) };

    /// Whether the next full registry sweep on this thread arms the overflow
    /// flag after it takes its snapshot, modelling a concurrent push that
    /// overflows the purple buffer while the backstop runs. Test-only.
    #[cfg(test)]
    static OVERFLOW_DURING_SWEEP: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// How many unrelated writes the next drain should interleave between its
    /// bounded steps. Test-only: models program writes happening between the
    /// ticks a large component sweep is carried across.
    #[cfg(test)]
    static INTERLEAVED_MUTATIONS_BETWEEN_STEPS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Runs `visit` against this thread's registry state, or returns `None` once the
/// thread-local has been destroyed.
///
/// `try_with` rather than `with`: a value built from a thread-local destructor
/// during teardown must not panic merely because the registry is already gone.
/// Such a value cannot join a live cycle anyway, so registration is skipped.
fn with_thread_registry<T>(visit: impl FnOnce(&mut ThreadCycleRegistry) -> T) -> Option<T> {
    THREAD_CYCLE_REGISTRY
        .try_with(|registry| visit(&mut registry.borrow_mut()))
        .ok()
}

/// Whether this thread has a full cycle registry. Test-only.
#[cfg(test)]
fn test_registry_created() -> bool {
    with_thread_registry(|registry| registry.full.is_some()).unwrap_or(false)
}

/// Moves a staged first value into a full registry, creating it if needed.
///
/// A cycle-closing operation calls this so the staged node is visible to a
/// collector on any thread before the operation returns. Registering a second
/// cycle-capable value calls it too, because two nodes are the minimum a
/// multi-node cycle can have.
fn promote_thread_registry(registry: &mut ThreadCycleRegistry) {
    if registry.full.is_some() {
        return;
    }
    let Some(pending) = registry.pending.take() else {
        return;
    };
    let mut nodes = CycleNodes::new();
    nodes.push(pending);
    let full = Arc::new(RegistrySlot::with_nodes(false, nodes));
    publish_registry(Arc::clone(&full));
    registry.full = Some(full);
}

/// Whether any thread has seen an operation that can close a cycle since the
/// last collection.
///
/// The flag is process-wide, not thread-local, because collection is: a value
/// may be registered by the thread that created it and released by the thread
/// that drops its last binding. A per-thread counter let the releasing thread
/// set only its own flag while the collector ran on the creating thread, which
/// then skipped the pass and leaked the cycle. A single atomic makes the next
/// `collect_then` on *any* thread observe the candidate.
static CYCLE_CANDIDATES: AtomicBool = AtomicBool::new(false);

/// How many statements (tree-walker) or instructions (bytecode) run between
/// mid-run cycle-collection checks.
///
/// The end-of-run pass alone cannot reclaim garbage a program makes during an
/// unbounded loop: each turn can build and drop a cycle that stays registered
/// until the whole run returns, so a long-running server or REPL session grows
/// without bound. Both engines count down this many steps and then give the
/// collector a chance to run, so reclaimable garbage is bounded by a run's
/// recent work rather than by everything it has ever allocated. It is a cadence
/// rather than a per-step check because each pass is O(live); a program that
/// never arms a candidate pays only the countdown.
pub(crate) const CYCLE_COLLECTION_INTERVAL: usize = 1024;

/// Serialises collectors so two threads never walk the same node at once.
///
/// A registry is snapshotted by cloning its weak handles, not by emptying it,
/// so a value stays registered on the thread that created it. A collector on
/// another thread must not take the entry away: if it re-registered survivors
/// on its own registry, a short-lived collector thread would drop those
/// survivors' only registration when it exited, leaving a later cycle
/// uncollectable. This lock is still needed so no second collector walks a
/// node while the first is clearing it, and it is held only for the duration of
/// a collection, never by ordinary value construction.
static CYCLE_COLLECTION: Mutex<()> = Mutex::new(());

/// Locks the list of per-thread registries, recovering from a poisoned mutex.
fn lock_cycle_registries() -> MutexGuard<'static, Vec<Arc<RegistrySlot>>> {
    CYCLE_REGISTRIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Locks one thread's registry, recovering from a poisoned mutex.
fn lock_cycle_registry(registry: &Mutex<CycleNodes>) -> MutexGuard<'_, CycleNodes> {
    registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Locks the collection mutex, recovering from a poisoned mutex.
fn lock_cycle_collection() -> MutexGuard<'static, ()> {
    CYCLE_COLLECTION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Snapshots every registry a collection must scan, pruning detached or
/// ownerless slots whose nodes have all been freed.
///
/// A slot is detached when its creating thread has exited. It cannot receive new
/// nodes after that, but it must stay visible while any node it remembered is
/// still alive: the value may have been moved to another thread, and dropping
/// the slot at thread exit is exactly the leak this design removes. A sealed
/// test thread leaves its slot ownerless without mutating the shared slot after
/// its serial lock is released, so the global list holding the only reference
/// (strong count one) identifies it the same way. The next collection releases
/// the slot once the last node it remembered has died, so a process that keeps
/// spawning short-lived threads does not accumulate one inline slot array per
/// thread indefinitely.
fn live_cycle_registries() -> Vec<Arc<RegistrySlot>> {
    let mut kept = Vec::new();
    let mut orphaned = Vec::new();
    {
        let mut registries = lock_cycle_registries();
        registries.extend(drain_published_registries());
        kept.reserve(registries.len());
        for slot in registries.drain(..) {
            // The only reference lives in this list once the owning thread's
            // TLS handle is gone. A live owning thread still holds its own Arc
            // in its thread registry, so the count is at least two.
            let ownerless = Arc::strong_count(&slot) == 1;
            if slot.detached.load(Ordering::SeqCst) || ownerless {
                orphaned.push(slot);
            } else {
                kept.push(slot);
            }
        }
        // Re-add the still-owned slots now so a concurrent promotion is free to
        // push after this lock is released; orphaned survivors are re-added
        // below once their live set is known.
        registries.extend(kept.iter().cloned());
    }
    // Inspect orphans without holding the list lock, which keeps the
    // registry-then-list ordering used by registration from being inverted.
    for slot in orphaned {
        let live = {
            let nodes = lock_cycle_registry(&slot.nodes);
            let any_live = nodes.entries().any(|weak| weak.strong_count() > 0);
            any_live
        };
        if live {
            lock_cycle_registries().push(Arc::clone(&slot));
            kept.push(slot);
        }
    }
    kept
}

/// Whether a variant can be an edge in a cycle.
///
/// Scalars cannot: none of them holds another `Value`. Lists, records, objects
/// and function captures can, so those are the nodes trial deletion manages.
fn is_cycle_node(kind: &ValueKind) -> bool {
    matches!(
        kind,
        ValueKind::List(_) | ValueKind::Record(_) | ValueKind::Object(_) | ValueKind::Function(_)
    )
}

/// Remembers `node` so [`collect_cycles`] can find a cycle that keeps itself
/// alive after its last program binding is gone.
///
/// Registration happens when a write publishes a node, not when it is
/// constructed. The first node on a thread is staged without allocating; a
/// second one promotes it into the full registry. A write that can close a
/// cycle arms the next end-of-run pass (and promotes the staged node) through
/// [`mark_cycle_candidate_at`]; see [`KindMut::drop`]. That is what keeps a
/// cycle closed by a write visible even when no `note_released_value` call
/// follows.
fn register_cycle_node(node: &HeapRc<CycleCell>) {
    if !is_cycle_node(unsafe { &*node.get() }) {
        return;
    }
    buffer_purple_root(node);
    // One registry entry per live allocation is enough for every collector
    // pass. Repeated in-place writes to the same node still re-buffer it as a
    // purple root (the buffer deduplicates live addresses) and arm the next
    // scan, but they must not push a fresh weak handle into the thread
    // registry on every write.
    if node.header().is_cycle_registered() {
        return;
    }
    if !node.header().mark_cycle_registered() {
        return;
    }
    let _ = with_thread_registry(|registry| {
        if let Some(full) = &registry.full {
            lock_cycle_registry(&full.nodes).push(HeapRc::downgrade(node));
            return;
        }
        if registry.pending.is_none() {
            registry.pending = Some(HeapRc::downgrade(node));
            return;
        }
        promote_thread_registry(registry);
        if let Some(full) = &registry.full {
            lock_cycle_registry(&full.nodes).push(HeapRc::downgrade(node));
        }
    });
}

/// Notes that an operation which can close a cycle happened on some thread and
/// records which node address changed (`None` when the mutation cannot name a
/// single node).
///
/// The process-wide flag gates the automatic end-of-run pass. It is process-wide
/// because the registry is: a cycle created on one thread can be released on
/// another, and the collector that runs next may be on either. The per-thread
/// flag records the same mark for the thread that made it, so another thread
/// consuming the shared flag cannot swallow this thread's own arming. A
/// cycle-closing write also promotes this thread's staged first node, so it
/// becomes visible to a collector on any thread. A parked component sweep only
/// has to re-check the nodes whose address the mutation touched; unrelated
/// writes are logged with their own fresh node address and leave the parked
/// snapshot's progress untouched.
/// Notes that an operation which can close a cycle happened, naming the node
/// whose address changed when the mutation can identify one.
fn mark_cycle_candidate_at(address: Option<usize>) {
    // Promote before arming: a collector on another thread that takes the flag
    // must already be able to see the staged node, or it scans without it and
    // consumes the only wake-up this release gets.
    let _ = with_thread_registry(promote_thread_registry);
    let _ = THREAD_CYCLE_CANDIDATE.try_with(|candidate| candidate.set(true));
    CYCLE_CANDIDATES.store(true, Ordering::SeqCst);
    note_graph_mutation_at(address);
}

/// Takes this thread's pending candidate mark, resetting it.
fn take_thread_cycle_candidate() -> bool {
    THREAD_CYCLE_CANDIDATE
        .try_with(|candidate| candidate.replace(false))
        .unwrap_or(false)
}

/// Takes the pending candidate flags, resetting both the process-wide mark and
/// this thread's own.
fn take_cycle_candidates() -> bool {
    let process = CYCLE_CANDIDATES.swap(false, Ordering::SeqCst);
    let thread = take_thread_cycle_candidate();
    process || thread
}

/// Whether any thread has a pending candidate, or this thread has its own mark.
///
/// The process-wide flag says some thread has a reason to collect; the
/// thread-local mark preserves this thread's arming even if a collector on
/// another thread already consumed the shared flag.
fn has_cycle_candidate_mark() -> bool {
    CYCLE_CANDIDATES.load(Ordering::SeqCst)
        || THREAD_CYCLE_CANDIDATE
            .try_with(|candidate| candidate.get())
            .unwrap_or(false)
}

/// Notes a child edge a dying node is about to release.
///
/// The child survives when another handle still points at it, whether a cycle
/// edge or a host handle. Buffering it as a purple root lets the next bounded
/// step decide whether its component is garbage; an unshared child is about to
/// be freed itself, and its own node-teardown hook handles whatever it owns.
fn is_cycle_value(value: &Value) -> bool {
    value
        .with_heap_arc(|node| {
            // SAFETY: the handle keeps the cell alive for the read.
            is_cycle_node(unsafe { &*node.get() })
        })
        .unwrap_or(false)
}

fn cycle_weak(value: &Value) -> Option<HeapWeak<CycleCell>> {
    value
        .with_heap_arc(|node| {
            // SAFETY: the handle keeps the cell alive for the read.
            is_cycle_node(unsafe { &*node.get() }).then(|| HeapRc::downgrade(node))
        })
        .flatten()
}

fn note_dropped_edge(value: &Value) {
    let Some(address) = value.heap_address() else {
        return;
    };
    let _ = value.with_heap_arc(|node| {
        // SAFETY: the handle keeps the cell alive for the read.
        if !is_cycle_node(unsafe { &*node.get() }) || HeapRc::strong_count(node) <= 1 {
            return;
        }
        mark_cycle_candidate_at(Some(address));
        buffer_purple_root(node);
    });
}

/// Buffers any shared child edges a node is about to release.
///
/// Called when a node dies and when [`Value::into_kind`] dismantles one. The
/// walk is limited to values this node actually releases now: a shared storage
/// handle keeps its entries alive for the other owner, so it is skipped. Cost is
/// proportional to the node's direct children, never its whole subtree; each
/// unshared child that dies does the same for its own children.
fn note_dropped_node_edges(kind: &ValueKind) {
    match kind {
        ValueKind::Record(fields) => {
            if Shared::strong_count(fields) == 1 {
                for value in fields.values() {
                    note_dropped_edge(value);
                }
            }
        }
        ValueKind::Object(object) => {
            if Shared::strong_count(&object.fields) == 1 {
                for value in object.fields.values() {
                    note_dropped_edge(value);
                }
            }
        }
        ValueKind::List(items) => {
            // A numeric list holds only unboxed primitive numbers; no element
            // can be a cycle node and materialising the boxed view here would
            // allocate during drop.
            if items.is_numeric() {
                return;
            }
            let released = items.heap_strong_count().is_none_or(|count| count == 1);
            if released {
                for value in items.iter() {
                    note_dropped_edge(value);
                }
            }
        }
        ValueKind::Function(function) => {
            if Arc::strong_count(&function.captured) == 1 {
                for scope in function.captured.iter() {
                    for value in scope.values() {
                        note_dropped_edge(value);
                    }
                }
            }
            if let Some(scope) = &function.module_scope {
                if Arc::strong_count(scope) == 1 {
                    for value in scope.values() {
                        note_dropped_edge(value);
                    }
                }
            }
            if function.cache.get().is_some() && Arc::strong_count(&function.cache) == 1 {
                if let Some(cache) = function.cache.get() {
                    let cache = cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for (args, entry) in cache.entries() {
                        for arg in args {
                            note_dropped_edge(arg);
                        }
                        note_dropped_edge(&entry.value);
                        for value in entry.frame.values() {
                            note_dropped_edge(value);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Upgrades and holds the late handles a test asked to create after the root
/// pass, as a clone appearing between the snapshot and the write would.
///
/// Test-only: production collection never pays for it. Holding them for the
/// whole collection keeps them alive across every bounded step and registry
/// sweep that collection runs, matching a reader that persists until the
/// collection returns.
fn hold_late_handles() -> Vec<HeapRc<CycleCell>> {
    #[cfg(test)]
    {
        LATE_COLLECTION_HANDLES.with(|handles| {
            let mut handles = handles.borrow_mut();
            handles
                .drain(..)
                .filter_map(|weak| weak.upgrade())
                .collect()
        })
    }
    #[cfg(not(test))]
    {
        Vec::new()
    }
}

/// Performs one unrelated record write for each armed inter-step mutation.
///
/// Test-only: the write is a fresh record outside every parked snapshot, so a
/// sweep that keys invalidation on the mutated address ignores it while one
/// that restarts on any graph mutation would livelock here.
#[cfg(test)]
fn run_interleaved_mutation_between_steps() {
    let remaining = INTERLEAVED_MUTATIONS_BETWEEN_STEPS.with(|steps| {
        let left = steps.get();
        if left > 0 {
            steps.set(left - 1);
        }
        left
    });
    if remaining == 0 {
        return;
    }
    let mut scratch = Value::record(Fields::new());
    let _ = scratch.set_field("turn", Value::Number(remaining as f64));
    drop(scratch);
}

/// Notes that `value` is being released from a binding.
///
/// Any cycle-capable value that leaves a binding can be the last outside root
/// of a cycle, whichever kind it is. A still-shared value is buffered as a
/// purple root so the next bounded step can trial-delete it. A decrement to
/// zero cannot buffer the dying node itself, because its weak handle would die
/// before the step; instead [`CycleCell`]'s drop hook buffers any shared child
/// edge that outlives it. That keeps the hot release path O(1) and avoids the
/// old subtree walk that turned a loop rebuilding a large list into extra O(n)
/// work per release.
pub(crate) fn note_released_value(value: Value) {
    let Some(weak) = cycle_weak(&value) else {
        return;
    };
    // Capture a weak handle and the address, then release this binding's own
    // strong handle *before* noting the mutation or buffering the root. A
    // step that interleaves while the releasing handle still exists sees the
    // node as externally reachable, clears nothing, and consumes the only
    // buffered root; the subsequent drop would then leave the component
    // garbage with no candidate left for a bounded step. Dropping first makes
    // the buffered root describe the graph as it is after the release. The
    // candidate flag is armed after the root is buffered, so a complete
    // collection that slipped in between the drop and the buffer still has a
    // pending candidate to notice instead of finishing with the root stranded.
    let address = cycle_node_address(&value);
    drop(value);
    if let Some(node) = weak.upgrade() {
        buffer_purple_root(&node);
    }
    mark_cycle_candidate_at(Some(address));
}

/// Notes an optional value being released from a binding.
pub(crate) fn note_released_optional(value: Option<Value>) {
    if let Some(value) = value {
        note_released_value(value);
        #[cfg(test)]
        run_release_step_hook();
    }
}

// Test-only: arms one collection step to run inside [`note_released_optional`]
// right after the release note and before the releasing scope drops its copy.
#[cfg(test)]
thread_local! {
    static RELEASE_STEP_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only: runs the armed collection step, modeling a collector thread that
/// interleaved at the worst moment of a release.
#[cfg(test)]
fn run_release_step_hook() {
    if RELEASE_STEP_HOOK.with(|armed| armed.replace(false)) {
        let _ = collect_cycles_step();
    }
}

/// Releases a whole scope, noting every value it held before arming the next
/// collection.
///
/// Marking before the scope's values dropped let a collector on another thread
/// take the flag and scan while the scope was still an outside root, so the
/// cycle survived and the release that actually freed it had already spent its
/// only flag. The weak handles are taken before each value drops so a shared
/// value can be buffered as a purple root once the binding's own handle is gone.
pub(crate) fn note_released_scope(scope: CapturedScope) {
    let mut roots = Vec::new();
    let mut addresses = Vec::new();
    for (_, value) in scope {
        if let Some(weak) = cycle_weak(&value) {
            roots.push(weak);
            addresses.push(cycle_node_address(&value));
        }
        drop(value);
    }
    for weak in roots {
        if let Some(node) = weak.upgrade() {
            buffer_purple_root(&node);
        }
    }
    for address in addresses {
        mark_cycle_candidate_at(Some(address));
    }
}

/// Stores an `lru_cache` answer and marks the cycle candidate that filling a
/// cache can create. Defined here, after the value model, so the helper does
/// not move the documented source lines.
fn remember_cycle_answer(
    cache: &Mutex<LruCache>,
    args: &[Value],
    value: Value,
    frame: CapturedScope,
) {
    // Filling or updating a cache can add a new edge from a parked function
    // node and evict an old one. Record the addresses of every answer, key and
    // frame local the cache touches so a parked sweep can re-seed those nodes
    // instead of dismissing the mutation set as unrelated.
    let mut affected = Vec::new();
    {
        let cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (remembered, entry) in cache.entries() {
            for arg in remembered {
                if is_cycle_value(arg) {
                    affected.push(cycle_node_address(arg));
                }
            }
            if is_cycle_value(&entry.value) {
                affected.push(cycle_node_address(&entry.value));
            }
            for held in entry.frame.values() {
                if is_cycle_value(held) {
                    affected.push(cycle_node_address(held));
                }
            }
        }
    }
    for arg in args {
        if is_cycle_value(arg) {
            affected.push(cycle_node_address(arg));
        }
    }
    if is_cycle_value(&value) {
        affected.push(cycle_node_address(&value));
    }
    for held in frame.values() {
        if is_cycle_value(held) {
            affected.push(cycle_node_address(held));
        }
    }
    CYCLE_CANDIDATES.store(true, Ordering::SeqCst);
    for address in affected {
        note_graph_mutation_at(Some(address));
    }
    let _ = with_thread_registry(promote_thread_registry);
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.insert_entry(args, value, frame);
}

/// Whether some thread has a pending reason to run the cycle collector.
#[cfg(test)]
fn has_cycle_candidates() -> bool {
    CYCLE_CANDIDATES.load(Ordering::SeqCst)
}

/// Whether this thread has a pending reason to run the cycle collector.
#[cfg(test)]
fn has_thread_cycle_candidate() -> bool {
    THREAD_CYCLE_CANDIDATE
        .try_with(|candidate| candidate.get())
        .unwrap_or(false)
}

/// How many collection passes this thread has run, for the perf guard.
#[cfg(test)]
fn collection_passes() -> usize {
    COLLECTION_PASSES.with(std::cell::Cell::get)
}

/// How many full registry sweeps this thread has run, for the perf guard.
#[cfg(test)]
fn full_registry_sweeps() -> usize {
    FULL_REGISTRY_SWEEPS.with(std::cell::Cell::get)
}

/// Test-only: asks the next collection on this thread to take a strong handle
/// to `node` after the root pass but before the write, as a clone that appeared
/// since the snapshot would.
#[cfg(test)]
fn expect_late_handle(node: &HeapRc<CycleCell>) {
    LATE_COLLECTION_HANDLES.with(|handles| handles.borrow_mut().push(HeapRc::downgrade(node)));
}

/// The address of the variant behind a value, used as the node's identity.
fn cycle_node_address(value: &Value) -> usize {
    value.heap_address().unwrap_or(0)
}

/// Calls `visit` on every value directly held by `kind`.
///
/// Two handles to the same list `Vec`, field map, captured scope or function
/// cache share one edge set. `counted` remembers each container address already
/// walked, so shared storage contributes its edges once instead of once per
/// handle. A function has two independent containers — its captured scopes and
/// its `lru_cache` memory — and each is deduplicated on its own address, because
/// two function values can share one without sharing the other.
///
/// The cache is walked because it holds both argument keys and remembered
/// answers as strong references. Ignoring it would leave a cycle that closes
/// through a memoised answer looking externally rooted, and the function (and
/// its cache) could never be reclaimed.
fn visit_cycle_edges(
    kind: &ValueKind,
    counted: &mut HashSet<usize>,
    mut visit: impl FnMut(&Value),
) {
    match kind {
        ValueKind::Record(fields) => {
            let address = Shared::as_ptr(fields) as *const () as usize;
            if counted.insert(address) {
                for value in fields.values() {
                    visit(value);
                }
            }
        }
        ValueKind::Object(object) => {
            let address = Shared::as_ptr(&object.fields) as *const () as usize;
            if counted.insert(address) {
                for value in object.fields.values() {
                    visit(value);
                }
            }
        }
        ValueKind::List(items) => {
            if items.is_numeric() {
                return;
            }
            let address = items.identity(kind);
            if counted.insert(address) {
                for value in items.iter() {
                    visit(value);
                }
            }
        }
        ValueKind::Function(function) => {
            let address = Arc::as_ptr(&function.captured) as *const () as usize;
            if counted.insert(address) {
                for scope in function.captured.iter() {
                    for value in scope.values() {
                        visit(value);
                    }
                }
            }
            if let Some(scope) = &function.module_scope {
                let address = Arc::as_ptr(scope) as *const () as usize;
                if counted.insert(address) {
                    for value in scope.values() {
                        visit(value);
                    }
                }
            }
            if let Some(cache) = function.cache.get() {
                let address = Arc::as_ptr(&function.cache) as *const () as usize;
                if counted.insert(address) {
                    // Snapshot the entries and release the cache lock before
                    // visiting. The lock is the one `remember_cycle_answer`
                    // takes, so holding it for the rest of the walk would stop a
                    // program thread calling this memoised function.
                    let entries = {
                        let cache = cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        cache.entries().to_vec()
                    };
                    for (args, entry) in &entries {
                        for arg in args {
                            visit(arg);
                        }
                        visit(&entry.value);
                        for value in entry.frame.values() {
                            visit(value);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Tallies every container directly held by a cycle node: how many handles the
/// snapshot takes on it, and how many strong handles exist in the process.
///
/// A container with more strong handles than snapshot handles is held outside
/// the graph — by a host that kept a `Shared<Fields>`, a heap list's
/// `Shared<Vec>`, or a captured scope — even when the node that exposed it is
/// garbage.
fn count_cycle_containers(
    kind: &ValueKind,
    handles: &mut HashMap<usize, usize>,
    strong: &mut HashMap<usize, usize>,
) {
    match kind {
        ValueKind::Record(fields) => {
            let address = Shared::as_ptr(fields) as *const () as usize;
            *handles.entry(address).or_insert(0) += 1;
            strong
                .entry(address)
                .or_insert_with(|| Shared::strong_count(fields));
        }
        ValueKind::Object(object) => {
            let fields = &object.fields;
            let address = Shared::as_ptr(fields) as *const () as usize;
            *handles.entry(address).or_insert(0) += 1;
            strong
                .entry(address)
                .or_insert_with(|| Shared::strong_count(fields));
        }
        ValueKind::List(items) => {
            let Some(count) = items.heap_strong_count() else {
                return;
            };
            let address = items.identity(kind);
            *handles.entry(address).or_insert(0) += 1;
            strong.entry(address).or_insert(count);
        }
        ValueKind::Function(function) => {
            let captured = &function.captured;
            let address = Arc::as_ptr(captured) as *const () as usize;
            *handles.entry(address).or_insert(0) += 1;
            strong
                .entry(address)
                .or_insert_with(|| Arc::strong_count(captured));
            if let Some(scope) = &function.module_scope {
                let address = Arc::as_ptr(scope) as *const () as usize;
                *handles.entry(address).or_insert(0) += 1;
                strong
                    .entry(address)
                    .or_insert_with(|| Arc::strong_count(scope));
            }
            if function.cache.get().is_some() {
                let address = Arc::as_ptr(&function.cache) as *const () as usize;
                *handles.entry(address).or_insert(0) += 1;
                strong
                    .entry(address)
                    .or_insert_with(|| Arc::strong_count(&function.cache));
            }
        }
        _ => {}
    }
}

/// Visits the values held by each externally held container of `kind`.
///
/// Clearing a garbage node's share of a shared container copies it, so a host's
/// copy is safe. The values inside that copy are not: they are still strong
/// handles the host can reach, so they have to be treated as roots and walked
/// for liveness rather than cleared with the garbage node.
fn visit_external_container_edges(
    kind: &ValueKind,
    external: &HashSet<usize>,
    walked: &mut HashSet<usize>,
    mut visit: impl FnMut(&Value),
) {
    match kind {
        ValueKind::Record(fields) => {
            let address = Shared::as_ptr(fields) as *const () as usize;
            if external.contains(&address) && walked.insert(address) {
                for value in fields.values() {
                    visit(value);
                }
            }
        }
        ValueKind::Object(object) => {
            let fields = &object.fields;
            let address = Shared::as_ptr(fields) as *const () as usize;
            if external.contains(&address) && walked.insert(address) {
                for value in fields.values() {
                    visit(value);
                }
            }
        }
        ValueKind::List(items) => {
            if items.is_inline() || items.is_numeric() {
                return;
            }
            let address = items.identity(kind);
            if external.contains(&address) && walked.insert(address) {
                for value in items.iter() {
                    visit(value);
                }
            }
        }
        ValueKind::Function(function) => {
            let captured = &function.captured;
            let address = Arc::as_ptr(captured) as *const () as usize;
            if external.contains(&address) && walked.insert(address) {
                for scope in captured.iter() {
                    for value in scope.values() {
                        visit(value);
                    }
                }
            }
            if let Some(scope) = &function.module_scope {
                let address = Arc::as_ptr(scope) as *const () as usize;
                if external.contains(&address) && walked.insert(address) {
                    for value in scope.values() {
                        visit(value);
                    }
                }
            }
            if let Some(cache) = function.cache.get() {
                let address = Arc::as_ptr(&function.cache) as *const () as usize;
                if external.contains(&address) && walked.insert(address) {
                    // Snapshot and release the cache lock before visiting, as
                    // `visit_cycle_edges` does, so a concurrent call into the
                    // memoised function is not blocked for the whole walk.
                    let entries = {
                        let cache = cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        cache.entries().to_vec()
                    };
                    for (args, entry) in &entries {
                        for arg in args {
                            visit(arg);
                        }
                        visit(&entry.value);
                        for value in entry.frame.values() {
                            visit(value);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Records one internal edge that clearing `value` actually drops.
///
/// `remaining` holds, per snapshot node, how many of the snapshot's own edges
/// still point at it. Clearing a node always removes the edges it uniquely
/// owns, so the re-check that runs before a later node is cleared must see a
/// matching, lower expectation; without this an earlier clear would silently
/// lower a later node's strong count and let a concurrent handle hide behind
/// the difference.
fn count_removed_edge(value: &Value, index: &HashMap<usize, usize>, remaining: &mut [usize]) {
    if let Some(&target) = index.get(&cycle_node_address(value)) {
        remaining[target] = remaining[target].saturating_sub(1);
    }
}

/// Drops the outgoing edges of a node the collector has proved unreachable.
///
/// Clearing the field map through [`Shared::make_mut`] leaves a copy-on-write
/// clone alone if a live node still shares the storage. Lists and captured
/// scopes are replaced the same way, so breaking a cycle can never reach a value
/// the program can still name. For each edge that is genuinely dropped (the
/// container this node uniquely owns), the target's live-edge count in
/// `remaining` is decremented so the next re-check stays accurate even though a
/// clear lowers the target's strong count.
fn clear_cycle_edges(kind: &mut ValueKind, index: &HashMap<usize, usize>, remaining: &mut [usize]) {
    match kind {
        ValueKind::Record(fields) => {
            if Shared::strong_count(fields) == 1 {
                for value in fields.values() {
                    count_removed_edge(value, index, remaining);
                }
            }
            Shared::make_mut(fields).clear();
        }
        ValueKind::Object(object) => {
            if Shared::strong_count(&object.fields) == 1 {
                for value in object.fields.values() {
                    count_removed_edge(value, index, remaining);
                }
            }
            Shared::make_mut(&mut object.fields).clear();
        }
        ValueKind::List(items) => {
            let uniquely_owned = items.heap_strong_count().is_none_or(|count| count == 1);
            if uniquely_owned {
                for value in items.iter() {
                    count_removed_edge(value, index, remaining);
                }
            }
            *items = SmallList::new(Vec::new());
        }
        ValueKind::Function(function) => {
            if Arc::strong_count(&function.captured) == 1 {
                for scope in function.captured.iter() {
                    for value in scope.values() {
                        count_removed_edge(value, index, remaining);
                    }
                }
            }
            function.captured = Arc::new(Vec::new());
            if let Some(scope) = function.module_scope.take() {
                if Arc::strong_count(&scope) == 1 {
                    for value in scope.values() {
                        count_removed_edge(value, index, remaining);
                    }
                }
                drop(scope);
            }
            if function.cache.get().is_some() {
                if Arc::strong_count(&function.cache) == 1 {
                    let cache = function.cache.get().expect("cache is initialised");
                    let cache = cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for (args, entry) in cache.entries() {
                        for arg in args {
                            count_removed_edge(arg, index, remaining);
                        }
                        count_removed_edge(&entry.value, index, remaining);
                        for value in entry.frame.values() {
                            count_removed_edge(value, index, remaining);
                        }
                    }
                }
                function.cache = Arc::new(OnceLock::new());
            }
        }
        _ => {}
    }
}

/// How many buffered purple roots one incremental collection step examines.
///
/// Bacon-Rajan trial deletion only has to visit objects whose reference count
/// dropped or that a cycle-closing write published, so which nodes a step starts
/// from is a function of the dirty candidate set rather than of the whole live
/// heap. The budget caps how many candidates a single step takes out of the
/// buffer; the roots left over stay buffered for the next step.
///
/// Taking a bounded batch is only half the bound. Walking the component those
/// candidates reach costs work proportional to the component, and one buffered
/// root at the head of a large live component would otherwise make a single
/// cadence tick cost that whole component. [`PURPLE_SWEEP_NODE_BUDGET`] caps the
/// walk itself, carrying an unfinished component sweep across steps as a
/// continuation.
pub const PURPLE_SWEEP_BUDGET: usize = 256;

/// How many cycle nodes one incremental sweep step visits across every phase of
/// the trial deletion.
///
/// A component sweep runs in phases — expand the reachable component, count the
/// snapshot's own edges, count externally held containers, seed and propagate
/// liveness, then clear the garbage — and each phase visits each snapshot node
/// once. This budget caps the total node visits a single [`collect_cycles_step`]
/// performs, so one step's cost no longer depends on how large the component
/// behind a buffered root is: a sweep that runs out of budget leaves a
/// work-list continuation and resumes on the next step. Scanning one node's
/// outgoing edges is part of that node's visit, so the only
/// work beyond the budget is the fan-out of the node a step stopped on, which
/// is that node's own container size rather than the component's.
pub const PURPLE_SWEEP_NODE_BUDGET: usize = 1_024;

/// The most purple roots buffered before the oldest half is dropped.
///
/// The buffer is a candidate set, not a log. A program that allocates more
/// candidates than this without collecting has outgrown a bounded candidate
/// set, so the oldest half is discarded and the registry backstop pass is asked
/// for: the dropped roots are still in the per-thread registries.
const PURPLE_BUFFER_CAPACITY: usize = 4_096;

/// What one incremental purple sweep step did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PurpleSweepReport {
    /// Buffered roots whose node was still alive and started a component sweep.
    pub examined: usize,
    /// Buffered roots skipped because their storage was already freed.
    pub skipped_dead: usize,
    /// Roots still buffered after the step, left for the next step.
    pub deferred: usize,
    /// Cycle nodes visited across all phases of the component sweeps this step
    /// ran. Never more than [`PURPLE_SWEEP_NODE_BUDGET`].
    pub nodes_visited: usize,
    /// Whether a component sweep ran out of its node budget and was carried to
    /// the next step.
    pub sweep_pending: bool,
    /// Whether the step ran the full-registry sweep because the purple buffer
    /// overflowed and dropped candidates.
    pub registry_sweep: bool,
}

/// Why a bounded collection step could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CycleSweepError {
    /// Another collector holds the collection lock; the step did not block and
    /// left the buffer untouched.
    Busy,
}

impl fmt::Display for CycleSweepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CycleSweepError::Busy => {
                write!(f, "another cycle collector is already running")
            }
        }
    }
}

impl std::error::Error for CycleSweepError {}

/// The buffered purple roots: nodes a cycle-closing write published or whose
/// reference count dropped while still shared.
#[derive(Default)]
struct PurpleBuffer {
    roots: std::collections::VecDeque<(usize, HeapWeak<CycleCell>)>,
    /// The live buffered node at each address.
    ///
    /// Keeping the weak handle, rather than only the address, lets an insert
    /// tell a duplicate of a live root from an address whose storage was freed
    /// and then reused by a new node: a dead weak is stale and must be replaced
    /// instead of treated as a duplicate.
    addresses: HashMap<usize, HeapWeak<CycleCell>>,
}

impl PurpleBuffer {
    /// Buffers `weak` at `address`, unless a live root already occupies it.
    fn push(&mut self, address: usize, weak: HeapWeak<CycleCell>) {
        if let Some(existing) = self.addresses.get(&address) {
            if existing.strong_count() > 0 {
                return;
            }
            // A dead root at this address must stay queued so the stale entry
            // can be popped without erasing the newer live reservation, as
            // `edge_reused_address_is_buffered_after_stale_root_dies` pins.
        } else {
            // Dead roots at other addresses are not candidates. Dropping them
            // from the front keeps a loop that rewrites one record from filling
            // the cap with dead addresses and forcing registry sweeps.
            while self
                .roots
                .front()
                .is_some_and(|(_, queued)| queued.strong_count() == 0)
            {
                if let Some((dead_address, dead)) = self.roots.pop_front() {
                    self.forget_address(dead_address, &dead);
                }
            }
        }
        self.addresses.insert(address, weak.clone());
        self.roots.push_back((address, weak));
        if self.roots.len() >= PURPLE_BUFFER_CAPACITY {
            let _ = self.compact_dead();
        }
        if self.roots.len() >= PURPLE_BUFFER_CAPACITY {
            for _ in 0..PURPLE_BUFFER_CAPACITY / 2 {
                let Some((address, weak)) = self.roots.pop_front() else {
                    break;
                };
                self.forget_address(address, &weak);
            }
            PURPLE_OVERFLOWED.store(true, Ordering::SeqCst);
        }
    }

    /// Drops every buffered root whose storage is already gone.
    ///
    /// Only needed when live roots pin the front of the queue while dead ones
    /// behind them would otherwise reach the capacity cap.
    fn compact_dead(&mut self) -> usize {
        let mut kept = std::collections::VecDeque::with_capacity(self.roots.len());
        let mut addresses = HashMap::with_capacity(self.addresses.len());
        let mut removed = 0usize;
        while let Some((address, weak)) = self.roots.pop_front() {
            if weak.strong_count() > 0 {
                addresses.entry(address).or_insert_with(|| weak.clone());
                kept.push_back((address, weak));
            } else {
                removed += 1;
            }
        }
        self.roots = kept;
        self.addresses = addresses;
        removed
    }

    /// Forgets `address` when its buffered handle is popped, unless a newer live
    /// node now owns the address.
    ///
    /// A dead buffered root whose address has been reused by a live node must
    /// not erase that node's reservation. If the popped handle is dead and the
    /// address now maps to a live weak, the reservation belongs to the newer
    /// entry and is left alone.
    fn forget_address(&mut self, address: usize, weak: &HeapWeak<CycleCell>) {
        let replaced = weak.strong_count() == 0
            && self
                .addresses
                .get(&address)
                .is_some_and(|current| current.strong_count() > 0);
        if !replaced {
            self.addresses.remove(&address);
        }
    }
}

/// Whether the purple buffer discarded any candidate when it overflowed.
static PURPLE_OVERFLOWED: AtomicBool = AtomicBool::new(false);

/// Incremented whenever a complete collection drains the purple buffer and runs
/// the registry sweep.
///
/// A bounded step that leaves work behind records this epoch on its own thread
/// as an obligation to finish the drain at end of run. Any thread's complete
/// collection advances the epoch, which discharges every earlier obligation:
/// the work those threads deferred has already been reclaimed.
static FULL_DRAIN_EPOCH: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The [`FULL_DRAIN_EPOCH`] at which a bounded step on this thread left
    /// purple work behind, if any.
    ///
    /// The end-of-run drain consults only this thread's own obligation. Work
    /// another thread buffered or deferred is that thread's responsibility and
    /// must not make an unrelated acyclic run pay a collection it did not ask
    /// for.
    static DEFERRED_PURPLE_EPOCH: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Records that this thread's bounded step left purple work for the end-of-run
/// drain to finish.
fn note_deferred_purple_work() {
    let epoch = FULL_DRAIN_EPOCH.load(Ordering::SeqCst);
    DEFERRED_PURPLE_EPOCH.with(|deferred| deferred.set(Some(epoch)));
}

/// Whether this thread deferred purple work that no complete collection has
/// drained since.
fn has_deferred_purple_work() -> bool {
    let current = FULL_DRAIN_EPOCH.load(Ordering::SeqCst);
    DEFERRED_PURPLE_EPOCH.with(|deferred| deferred.get().is_some_and(|epoch| epoch >= current))
}

/// Bumped by every graph mutation that can change a node's edge counts while a
/// component sweep is parked between two bounded steps.
///
/// The generation is backed by a short bounded journal of the affected node
/// addresses. A parked [`PendingSweep`] that sees a new generation reads the
/// journal and conservatively re-seeds liveness only for nodes in its snapshot
/// that the mutation actually touched; unrelated writes no longer discard the
/// sweep's progress. A wildcard mutation (one whose node cannot be named) or a
/// journal overflow marks the snapshot as possibly live so it is left intact
/// rather than trusting stale counts.
const MUTATION_LOG_CAPACITY: usize = 4_096;

/// Bounded attempts a journal reader performs in total while waiting for
/// reserved generations' slots to be published.
///
/// The budget belongs to the whole `mutations_since` call rather than each
/// slot, so several unpublished generations cannot multiply the wait. The wait
/// must stay bounded: a writer descheduled between its `fetch_add` and its
/// slot stores must not stall a collector sweep indefinitely, so after this
/// many attempts the reader treats the journal as truncated and conserves its
/// snapshot instead. A healthy concurrent writer publishes within a couple of
/// stores and never approaches the limit.
const MUTATION_PUBLICATION_SPIN_LIMIT: usize = 1_024;

/// Every Nth publication attempt sleeps instead of only yielding, so a
/// descheduled writer costs the collector idle wait rather than a hot spin.
/// At this stride the full budget waits roughly 128 ms before giving up.
const MUTATION_PUBLICATION_SLEEP_STRIDE: usize = 8;

/// The current graph mutation generation.
static GRAPH_MUTATION_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Bounded lock-free journal of mutation generations and touched addresses.
///
/// Normal value writes must not contend on a process-wide mutex, but a parked
/// component sweep still needs to observe a mutation that landed on another
/// thread. Each mutation claims a unique generation with one atomic increment
/// and publishes `(sequence, address)` into its ring slot; a reader validates
/// the sequence before and after loading the address, waits for an in-flight
/// writer to publish the reserved slot, and treats any genuinely overwritten or
/// missing entry as a truncated journal (the sweep then conservatively keeps
/// its snapshot alive rather than trusting stale counts).
static MUTATION_RING_SEQ: [AtomicU64; MUTATION_LOG_CAPACITY] =
    [const { AtomicU64::new(0) }; MUTATION_LOG_CAPACITY];
static MUTATION_RING_ADDR: [AtomicU64; MUTATION_LOG_CAPACITY] =
    [const { AtomicU64::new(u64::MAX) }; MUTATION_LOG_CAPACITY];

/// The current graph mutation generation.
fn graph_mutation_epoch() -> u64 {
    GRAPH_MUTATION_EPOCH.load(Ordering::SeqCst)
}

/// Encodes a mutation target; `u64::MAX` is the wildcard (`None`) marker.
fn encode_mutation_address(address: Option<usize>) -> u64 {
    address.map(|value| value as u64).unwrap_or(u64::MAX)
}

/// Decodes a mutation target written by [`encode_mutation_address`].
fn decode_mutation_address(encoded: u64) -> Option<usize> {
    if encoded == u64::MAX {
        None
    } else {
        Some(encoded as usize)
    }
}

/// Records a write, release, registration or handle addition that can change
/// the graph.
///
/// The collector's own clear pass is excluded: its edge removals are accounted
/// for by [`PendingSweep`]'s `remaining` counts, so they must not invalidate the
/// snapshot the same pass is still using.
fn note_graph_mutation_at(address: Option<usize>) {
    if IN_COLLECTOR_SWEEP.with(|inside| inside.get()) {
        return;
    }
    let seq = GRAPH_MUTATION_EPOCH
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);
    let index = (seq as usize) & (MUTATION_LOG_CAPACITY - 1);
    // Invalidate the slot before writing its address so a concurrent reader
    // that saw the old sequence detects the rewrite and treats the journal as
    // truncated instead of pairing an old sequence with a new address.
    MUTATION_RING_SEQ[index].store(0, Ordering::Release);
    MUTATION_RING_ADDR[index].store(encode_mutation_address(address), Ordering::Relaxed);
    MUTATION_RING_SEQ[index].store(seq, Ordering::Release);
}

/// Takes the mutations recorded after `epoch`, reporting whether the journal
/// dropped or could not expose any of them and the newest generation it saw.
fn mutations_since(epoch: u64) -> (bool, Vec<(u64, Option<usize>)>, u64) {
    let current = graph_mutation_epoch();
    if current <= epoch {
        return (false, Vec::new(), current);
    }
    let span = current - epoch;
    let truncated_by_capacity = span > MUTATION_LOG_CAPACITY as u64;
    let start = if truncated_by_capacity {
        current + 1 - MUTATION_LOG_CAPACITY as u64
    } else {
        epoch + 1
    };
    let mut truncated = truncated_by_capacity;
    let mut entries = Vec::with_capacity((current - start + 1) as usize);
    let mut seq = current;
    // The publication wait is shared by the whole call rather than granted
    // afresh to each generation, so several unpublished slots cannot multiply
    // the collector's bounded pause.
    let mut publication_attempts = 0usize;
    loop {
        let index = (seq as usize) & (MUTATION_LOG_CAPACITY - 1);
        // A writer reserves its sequence with `fetch_add` before publishing
        // the slot. If this reader observes that reserved generation, the
        // slot is briefly still `0` (or its previous generation) until the
        // writer finishes its address and sequence stores. Treating that
        // in-flight publication as a truncated journal would abort a live
        // sweep whenever any other thread writes concurrently. Wait for the
        // writer to publish, unless the ring has genuinely wrapped past this
        // generation in the meantime.
        let before = loop {
            let seen = MUTATION_RING_SEQ[index].load(Ordering::Acquire);
            if seen == seq
                || graph_mutation_epoch() >= seq.wrapping_add(MUTATION_LOG_CAPACITY as u64)
            {
                break seen;
            }
            if publication_attempts >= MUTATION_PUBLICATION_SPIN_LIMIT {
                // The writer was descheduled after reserving this generation.
                // Treat the unpublished slot as truncation rather than waiting
                // on another thread's scheduling any longer.
                break seen;
            }
            publication_attempts += 1;
            if publication_attempts.is_multiple_of(MUTATION_PUBLICATION_SLEEP_STRIDE) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            } else {
                std::thread::yield_now();
            }
        };
        if before != seq {
            truncated = true;
        } else {
            let encoded = MUTATION_RING_ADDR[index].load(Ordering::Relaxed);
            let after = MUTATION_RING_SEQ[index].load(Ordering::Acquire);
            if after == seq {
                entries.push((seq, decode_mutation_address(encoded)));
            } else {
                truncated = true;
            }
        }
        if seq <= start {
            break;
        }
        seq -= 1;
    }
    (truncated, entries, current)
}

thread_local! {
    /// Whether this thread is executing a collector sweep's own phases.
    static IN_COLLECTOR_SWEEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the current thread as inside a collector sweep for as long as it is
/// held, restoring the previous flag on drop (including on unwind).
struct InCollectorSweep(bool);

impl InCollectorSweep {
    fn enter() -> Self {
        let previous = IN_COLLECTOR_SWEEP.with(|inside| inside.replace(true));
        Self(previous)
    }
}

impl Drop for InCollectorSweep {
    fn drop(&mut self) {
        IN_COLLECTOR_SWEEP.with(|inside| inside.set(self.0));
    }
}

/// Whether a buffer overflow left the candidate set unable to see the whole
/// graph, so only the registry backstop can finish the job.
fn cycle_backstop_pending() -> bool {
    PURPLE_OVERFLOWED.load(Ordering::SeqCst)
}

/// This thread's private purple-root buffer.
///
/// Normal writes push into this thread-local buffer without touching any
/// process-wide mutex. When a thread exits, or when a bounded collector step
/// leaves roots for a later tick, the remaining handles are handed to the
/// shared purple queue so another thread's explicit collection can still see
/// them; that handoff happens only on thread teardown or a collector boundary,
/// never on the ordinary mutation path.
struct ThreadPurpleState {
    buffer: PurpleBuffer,
}

impl Drop for ThreadPurpleState {
    fn drop(&mut self) {
        if self.buffer.roots.is_empty() {
            return;
        }
        if cycle_test_teardown_sealed() {
            // A guarded test thread already discarded its private roots when
            // the guard dropped. Anything buffered here afterwards belongs to a
            // teardown path running after the serial lock was released and must
            // not be injected into the process-global handoff queue.
            return;
        }
        let drained = std::mem::take(&mut self.buffer);
        if purple_handoff_allowed() {
            flush_buffer_to_shared(drained);
        }
    }
}

thread_local! {
    /// The current thread's private purple buffer. Its destructor flushes
    /// surviving weak handles to the shared queue for cross-thread collection.
    static THREAD_PURPLE_STATE: std::cell::RefCell<ThreadPurpleState> =
        std::cell::RefCell::new(ThreadPurpleState {
            buffer: PurpleBuffer::default(),
        });
}

/// Runs `visit` against this thread's purple buffer, returning `None` once the
/// thread-local has been destroyed.
fn with_thread_purple<R>(visit: impl FnOnce(&mut PurpleBuffer) -> R) -> Option<R> {
    THREAD_PURPLE_STATE
        .try_with(|state| {
            let mut state = state.try_borrow_mut().ok()?;
            Some(visit(&mut state.buffer))
        })
        .ok()
        .flatten()
}

/// The shared purple queue, used only as a handoff for roots left behind by a
/// thread exit or a collector step that deferred work. Ordinary mutations never
/// touch this mutex.
static SHARED_PURPLE_BUFFER: OnceLock<Mutex<PurpleBuffer>> = OnceLock::new();

/// Locks the shared purple handoff queue, recovering from a poisoned mutex.
fn lock_shared_purple_buffer() -> MutexGuard<'static, PurpleBuffer> {
    SHARED_PURPLE_BUFFER
        .get_or_init(|| Mutex::new(PurpleBuffer::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Merges `older` roots in front of `newer` roots, preserving FIFO order.
fn merge_purple_buffers(older: PurpleBuffer, newer: PurpleBuffer) -> PurpleBuffer {
    let mut merged = older;
    for (address, weak) in newer.roots {
        merged.push(address, weak);
    }
    merged
}

/// Publishes a drained per-thread buffer to the shared handoff queue, in front
/// of any roots another thread has already published there.
fn flush_buffer_to_shared(drained: PurpleBuffer) {
    if drained.roots.is_empty() {
        return;
    }
    let mut shared = lock_shared_purple_buffer();
    let current = std::mem::take(&mut *shared);
    *shared = merge_purple_buffers(drained, current);
}

/// Pulls roots another thread exited with or a previous step deferred into this
/// thread's private buffer, ahead of roots buffered here since.
fn adopt_shared_purple_roots() {
    let shared = {
        let mut shared = lock_shared_purple_buffer();
        if shared.roots.is_empty() {
            return;
        }
        std::mem::take(&mut *shared)
    };
    let own = with_thread_purple(std::mem::take).unwrap_or_default();
    let merged = merge_purple_buffers(shared, own);
    let _ = with_thread_purple(move |buffer| {
        *buffer = merged;
    });
}

/// Buffers `node` as a purple root, once per live address.
///
/// Deduplication is what keeps a tight loop of writes to one node from growing
/// the buffer without bound. An address is dropped from the set when its entry
/// is popped, so a later node that reuses the address is buffered again.
fn buffer_purple_root(node: &HeapRc<CycleCell>) {
    let address = HeapRc::as_ptr(node) as *const () as usize;
    note_graph_mutation_at(Some(address));
    let pushed = with_thread_purple(|buffer| {
        buffer.push(address, HeapRc::downgrade(node));
    });
    if pushed.is_none() {
        if cycle_test_teardown_sealed() {
            // A guarded test thread is past its serial lock release; a root
            // buffered by a late teardown path must not enter the shared queue.
            return;
        }
        // The thread-local is gone during teardown; preserve the root in the
        // shared handoff queue instead of dropping it silently.
        lock_shared_purple_buffer().push(address, HeapRc::downgrade(node));
    }
}

/// How many purple roots are still waiting for a bounded sweep step.
pub fn purple_roots_buffered() -> usize {
    let own = with_thread_purple(|buffer| buffer.roots.len()).unwrap_or(0);
    let shared = lock_shared_purple_buffer().roots.len();
    own + shared
}

/// Every address currently buffered in this thread's private queue or the
/// shared handoff queue, for tests that must assert about a specific root
/// while other threads may hold unrelated roots.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn buffered_purple_addresses() -> Vec<usize> {
    let mut addresses = with_thread_purple(|buffer| {
        buffer
            .roots
            .iter()
            .map(|(address, _)| *address)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    addresses.extend(
        lock_shared_purple_buffer()
            .roots
            .iter()
            .map(|(address, _)| *address),
    );
    addresses
}

/// The cycle-node heap address of `value`, for tests that must assert on a
/// specific root while other threads may hold unrelated roots.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn purple_root_address(value: &Value) -> Option<usize> {
    value.heap_address()
}

/// Number of purple roots in this thread's private buffer only.
///
/// Tests use this instead of the process-wide total when they want to prove
/// their own buffer was drained without depending on unrelated threads.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn thread_purple_roots_buffered() -> usize {
    with_thread_purple(|buffer| buffer.roots.len()).unwrap_or(0)
}

/// Every address currently queued in the shared purple handoff queue.
#[cfg(test)]
fn shared_purple_addresses() -> Vec<usize> {
    lock_shared_purple_buffer()
        .roots
        .iter()
        .map(|(address, _)| *address)
        .collect()
}

/// Takes up to `limit` buffered purple roots from this thread's buffer.
///
/// Returns the roots whose node is still alive and the count whose storage was
/// already freed. A dead root is normal — its node left the cycle before the
/// step ran — so it is skipped rather than treated as a failure.
fn take_purple_roots(limit: usize) -> (Vec<HeapRc<CycleCell>>, usize) {
    with_thread_purple(|buffer| {
        let take = buffer.roots.len().min(limit);
        let mut batch = Vec::with_capacity(take);
        let mut skipped_dead = 0;
        for _ in 0..take {
            let Some((address, weak)) = buffer.roots.pop_front() else {
                break;
            };
            buffer.forget_address(address, &weak);
            match weak.upgrade() {
                Some(node) => batch.push(node),
                None => skipped_dead += 1,
            }
        }
        (batch, skipped_dead)
    })
    .unwrap_or_else(|| (Vec::new(), 0))
}

/// The phases of one component sweep, in the order they must run.
///
/// Splitting the trial deletion into phases is what lets a sweep stop between
/// two nodes and resume next step: a phase boundary is a consistent prefix of
/// the full pass, and the node ordering inside each phase is the same one a
/// one-shot sweep uses, so a carried sweep frees the same nodes a one-shot
/// sweep of the same component would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepPhase {
    Expand,
    CountInternal,
    CountContainers,
    SeedLiveness,
    ExternalEdges,
    ReachLiveness,
    Clear,
    Done,
}

/// One component's trial deletion, resumable between node visits.
///
/// It holds strong handles to its snapshot for the whole sweep — that is the
/// single handle per node its liveness test subtracts — and releases them when
/// the clear pass finishes, which is what lets the cleared garbage reach zero.
struct PendingSweep {
    phase: SweepPhase,
    /// Next position in `nodes` a phase's node loop should process.
    cursor: usize,
    /// Graph mutation generation this sweep has already observed.
    epoch: u64,
    /// Snapshot node addresses touched by mutations since `epoch`. They are
    /// folded into `live` conservatively instead of resetting the expansion.
    affected: HashSet<usize>,
    /// Whether a wildcard mutation or journal overflow means the snapshot can
    /// no longer prove any node unreachable; the sweep stops rather than clear.
    leak_all: bool,
    /// Snapshot nodes, in expansion order. Grows only during [`SweepPhase::Expand`].
    nodes: Vec<HeapRc<CycleCell>>,
    /// Addresses already admitted to `nodes`, so shared edges expand once.
    seen: HashSet<usize>,
    /// Gray stack of nodes whose outgoing edges have not been expanded yet.
    reachable: Vec<HeapRc<CycleCell>>,
    /// Containers whose edges the expansion already walked.
    walked_containers: HashSet<usize>,
    /// Snapshot node address to its position in `nodes`.
    index: HashMap<usize, usize>,
    /// Edges from inside the snapshot that point at each snapshot node.
    internal: Vec<usize>,
    /// Containers whose edges the internal count already walked.
    counted_containers: HashSet<usize>,
    /// Strong handles the snapshot takes on each container it exposes.
    container_handles: HashMap<usize, usize>,
    /// Strong handles that exist in the process for each such container.
    container_strong: HashMap<usize, usize>,
    /// Containers the host still holds, whose contents are roots.
    external_containers: HashSet<usize>,
    /// Nodes proven live.
    live: Vec<bool>,
    /// Work list of live nodes whose outgoing edges have not propagated yet.
    pending: Vec<usize>,
    /// External containers whose root edges were already seeded.
    external_walked: HashSet<usize>,
    /// Containers whose edges the liveness propagation already walked.
    walked: HashSet<usize>,
    /// Internal edges still pointing at each snapshot node; decremented as
    /// earlier garbage nodes clear theirs, so the pre-write re-check stays
    /// accurate.
    remaining: Vec<usize>,
}

impl PendingSweep {
    /// Starts a component sweep from `seeds`.
    fn new(seeds: Vec<HeapRc<CycleCell>>) -> Self {
        let mut seen = HashSet::with_capacity(seeds.len());
        for node in &seeds {
            seen.insert(HeapRc::as_ptr(node) as *const () as usize);
        }
        Self {
            phase: SweepPhase::Expand,
            cursor: 0,
            epoch: graph_mutation_epoch(),
            affected: HashSet::new(),
            leak_all: false,
            reachable: seeds.clone(),
            nodes: seeds,
            seen,
            walked_containers: HashSet::new(),
            index: HashMap::new(),
            internal: Vec::new(),
            counted_containers: HashSet::new(),
            container_handles: HashMap::new(),
            container_strong: HashMap::new(),
            external_containers: HashSet::new(),
            live: Vec::new(),
            pending: Vec::new(),
            external_walked: HashSet::new(),
            walked: HashSet::new(),
            remaining: Vec::new(),
        }
    }

    /// Folds mutations recorded since the snapshot was taken into this sweep.
    ///
    /// The expansion is retained: it is a conservative superset of the
    /// component, so new nodes are left for a later sweep and existing nodes
    /// stay pinned by the snapshot handles. A mutation whose address belongs
    /// to the snapshot only makes that node conservatively live, so a write to
    /// an unrelated record costs no progress and a burst of mutations cannot
    /// restart the sweep forever. A wildcard mutation stops the sweep without
    /// clearing anything.
    fn observe_mutations(&mut self) {
        let current = graph_mutation_epoch();
        if current == self.epoch {
            return;
        }
        let (truncated, entries, newest) = mutations_since(self.epoch);
        self.epoch = newest;
        if truncated {
            self.leak_all = true;
        }
        for (_, address) in entries {
            match address {
                Some(address) if self.seen.contains(&address) => {
                    self.affected.insert(address);
                }
                Some(_) => {}
                None => self.leak_all = true,
            }
        }
        self.promote_affected();
    }

    /// Marks snapshot nodes touched by mutations live so their reachable
    /// subgraph cannot be cleared with stale counts.
    fn promote_affected(&mut self) {
        if self.live.len() != self.nodes.len() {
            return;
        }
        if self.leak_all {
            self.live.fill(true);
            self.affected.clear();
            self.pending.clear();
            return;
        }
        let affected: Vec<usize> = self.affected.drain().collect();
        for address in affected {
            if let Some(&position) = self.index.get(&address) {
                if !self.live[position] {
                    self.live[position] = true;
                    self.pending.push(position);
                }
            }
        }
    }

    /// Advances the sweep by at most `budget` node visits.
    ///
    /// Returns whether the clear pass finished and how many node visits were
    /// spent, so a caller can run another component with what is left of its
    /// own budget. A `false` result leaves the sweep parked in its current
    /// phase for the next call. A node's visit includes scanning its outgoing
    /// edges, so a step may spend a little more work than `budget` nodes' worth
    /// only through the fan-out of the nodes it visited.
    fn advance(&mut self, budget: usize) -> (bool, usize) {
        let mut used = 0usize;
        let _in_sweep = InCollectorSweep::enter();
        while used < budget {
            self.observe_mutations();
            if self.leak_all {
                self.phase = SweepPhase::Done;
                break;
            }
            match self.phase {
                SweepPhase::Expand => {
                    let Some(node) = self.reachable.pop() else {
                        // The component is fully reachable now; freeze the
                        // index and the per-node edge counts before any later
                        // phase runs.
                        let mut index = HashMap::with_capacity(self.nodes.len());
                        for (position, node) in self.nodes.iter().enumerate() {
                            index.insert(HeapRc::as_ptr(node) as *const () as usize, position);
                        }
                        self.index = index;
                        self.internal = vec![0usize; self.nodes.len()];
                        self.cursor = 0;
                        self.phase = SweepPhase::CountInternal;
                        continue;
                    };
                    used += 1;
                    let kind = unsafe { &*node.get() };
                    let Self {
                        nodes,
                        seen,
                        reachable,
                        walked_containers,
                        ..
                    } = self;
                    visit_cycle_edges(kind, walked_containers, |value| {
                        if !is_cycle_value(value) {
                            return;
                        }
                        let address = cycle_node_address(value);
                        if seen.insert(address) {
                            let Some(child) = value.heap_arc() else {
                                return;
                            };
                            reachable.push(child.clone());
                            nodes.push(child);
                        }
                    });
                }
                SweepPhase::CountInternal => {
                    if self.cursor >= self.nodes.len() {
                        self.cursor = 0;
                        self.phase = SweepPhase::CountContainers;
                        continue;
                    }
                    let position = self.cursor;
                    self.cursor += 1;
                    used += 1;
                    let kind = unsafe { &*self.nodes[position].get() };
                    let Self {
                        index,
                        internal,
                        counted_containers,
                        ..
                    } = self;
                    visit_cycle_edges(kind, counted_containers, |value| {
                        if let Some(&target) = index.get(&cycle_node_address(value)) {
                            internal[target] += 1;
                        }
                    });
                }
                SweepPhase::CountContainers => {
                    if self.cursor >= self.nodes.len() {
                        // A container with more strong handles than the
                        // snapshot accounts for is still held by a host. Its
                        // contents are roots even if the node that exposed the
                        // container is garbage, because the host can reach them
                        // through its own handle after the garbage node is
                        // cleared.
                        let external: HashSet<usize> = self
                            .container_handles
                            .iter()
                            .filter(|(address, handles)| {
                                self.container_strong.get(*address).copied().unwrap_or(0)
                                    > **handles
                            })
                            .map(|(address, _)| *address)
                            .collect();
                        self.external_containers = external;
                        self.live = vec![false; self.nodes.len()];
                        self.promote_affected();
                        self.cursor = 0;
                        self.phase = SweepPhase::SeedLiveness;
                        continue;
                    }
                    let position = self.cursor;
                    self.cursor += 1;
                    used += 1;
                    let kind = unsafe { &*self.nodes[position].get() };
                    let Self {
                        container_handles,
                        container_strong,
                        ..
                    } = self;
                    count_cycle_containers(kind, container_handles, container_strong);
                }
                SweepPhase::SeedLiveness => {
                    if self.cursor >= self.nodes.len() {
                        self.cursor = 0;
                        self.phase = SweepPhase::ExternalEdges;
                        continue;
                    }
                    let position = self.cursor;
                    self.cursor += 1;
                    used += 1;
                    // A node still held after its internal references are
                    // subtracted is either named by the program or held by a
                    // container the collector does not own. Both mean "do not
                    // collect": only the unmarked nodes are garbage.
                    let outside = HeapRc::strong_count(&self.nodes[position]) as isize
                        - self.internal[position] as isize
                        - 1;
                    if outside > 0 {
                        self.live[position] = true;
                        self.pending.push(position);
                    }
                }
                SweepPhase::ExternalEdges => {
                    if self.cursor >= self.nodes.len() {
                        self.cursor = 0;
                        self.phase = SweepPhase::ReachLiveness;
                        continue;
                    }
                    let position = self.cursor;
                    self.cursor += 1;
                    used += 1;
                    let kind = unsafe { &*self.nodes[position].get() };
                    let Self {
                        index,
                        live,
                        pending,
                        external_containers,
                        external_walked,
                        ..
                    } = self;
                    visit_external_container_edges(
                        kind,
                        external_containers,
                        external_walked,
                        |value| {
                            if let Some(&target) = index.get(&cycle_node_address(value)) {
                                if !live[target] {
                                    live[target] = true;
                                    pending.push(target);
                                }
                            }
                        },
                    );
                }
                SweepPhase::ReachLiveness => {
                    let Some(position) = self.pending.pop() else {
                        // Reachability is complete, again by work list rather
                        // than recursion.
                        self.remaining = self.internal.clone();
                        self.cursor = 0;
                        self.phase = SweepPhase::Clear;
                        continue;
                    };
                    used += 1;
                    let kind = unsafe { &*self.nodes[position].get() };
                    let Self {
                        index,
                        live,
                        pending,
                        walked,
                        ..
                    } = self;
                    visit_cycle_edges(kind, walked, |value| {
                        if let Some(&target) = index.get(&cycle_node_address(value)) {
                            if !live[target] {
                                live[target] = true;
                                pending.push(target);
                            }
                        }
                    });
                }
                SweepPhase::Clear => {
                    if let Some(position) = self.pending.pop() {
                        // A mutation observed during the clear pass made a
                        // snapshot node conservatively live. Propagate that
                        // liveness along its current edges before clearing
                        // anything else.
                        used += 1;
                        let kind = unsafe { &*self.nodes[position].get() };
                        let Self {
                            index,
                            live,
                            pending,
                            walked,
                            ..
                        } = self;
                        visit_cycle_edges(kind, walked, |value| {
                            if let Some(&target) = index.get(&cycle_node_address(value)) {
                                if !live[target] {
                                    live[target] = true;
                                    pending.push(target);
                                }
                            }
                        });
                        continue;
                    }
                    if self.cursor >= self.nodes.len() {
                        self.phase = SweepPhase::Done;
                        continue;
                    }
                    let position = self.cursor;
                    self.cursor += 1;
                    used += 1;
                    if self.live[position] {
                        continue;
                    }
                    // Re-check immediately before the write. A safe reader must
                    // hold a strong handle for the whole borrow, so if one
                    // appeared since the root test the count is now above the
                    // snapshot's own handle plus the edges that still point at
                    // this node, and the node must be left alone. `remaining`
                    // tracks those live edges as earlier garbage nodes clear
                    // theirs, so a concurrent handle that only fits within the
                    // snapshot's now-stale count is still caught. A count at or
                    // below the expectation means fewer handles than the
                    // snapshot accounted for, which is still garbage, so it
                    // does not skip.
                    if HeapRc::strong_count(&self.nodes[position]) > self.remaining[position] + 1 {
                        continue;
                    }
                    let Self {
                        index,
                        remaining,
                        nodes,
                        ..
                    } = self;
                    let node = &nodes[position];
                    clear_cycle_edges(unsafe { &mut *node.get() }, index, remaining);
                }
                SweepPhase::Done => break,
            }
        }
        (self.phase == SweepPhase::Done, used)
    }
}

/// The component sweep a previous bounded step left unfinished.
///
/// Only the collection-lock holder touches it, so no protocol beyond the mutex
/// that owns the option is needed.
static PENDING_SWEEP: OnceLock<Mutex<Option<PendingSweep>>> = OnceLock::new();

/// Locks the carried component sweep, recovering from a poisoned mutex.
fn lock_pending_sweep() -> MutexGuard<'static, Option<PendingSweep>> {
    PENDING_SWEEP
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether a previous bounded step left a component sweep unfinished.
#[cfg(test)]
fn sweep_pending() -> bool {
    lock_pending_sweep().is_some()
}

/// Runs one bounded purple sweep step while the caller already holds the
/// collection lock.
///
/// The step budget covers both what it pulls out of the purple buffer (at most
/// [`PURPLE_SWEEP_BUDGET`] roots) and the node visits every component sweep it
/// runs (at most [`PURPLE_SWEEP_NODE_BUDGET`] nodes). A component that does not
/// fit in what is left of the node budget is parked in [`PENDING_SWEEP`] and
/// resumed by the next step, so no single call walks more than one budget's
/// worth of a large component.
fn purple_sweep_step_locked() -> PurpleSweepReport {
    adopt_shared_purple_roots();
    let mut report = PurpleSweepReport::default();
    let mut budget = PURPLE_SWEEP_NODE_BUDGET;
    let mut slot = lock_pending_sweep();

    // A carried sweep resumes before any new candidate is taken: the snapshot
    // it is counting must not change under it by having unrelated roots added
    // mid-phase.
    if let Some(mut sweep) = slot.take() {
        let (done, visited) = sweep.advance(budget);
        budget -= visited;
        report.nodes_visited += visited;
        if done {
            // Dropping the finished sweep releases its snapshot handles.
            drop(sweep);
        } else {
            report.sweep_pending = true;
            *slot = Some(sweep);
        }
    }

    // Start new components while both budgets last. One component per sweep
    // keeps reclamation incremental — a step still frees the small cycles it
    // examined — while the node budget bounds the work a big component can
    // charge to one call. A dead root costs no node visit but is charged to the
    // same root budget, so a run of dead entries at the head is skipped inside
    // this step instead of ending it and deferring every live root behind them
    // to a later tick.
    while !report.sweep_pending
        && budget > 0
        && report.examined + report.skipped_dead < PURPLE_SWEEP_BUDGET
    {
        let (batch, skipped_dead) = take_purple_roots(1);
        report.skipped_dead += skipped_dead;
        let Some(seed) = batch.into_iter().next() else {
            if skipped_dead > 0 {
                // A dead root was popped; keep going while the root budget
                // lasts instead of abandoning the live roots behind it.
                continue;
            }
            // The buffer is empty, so there is nothing left to examine.
            break;
        };
        report.examined += 1;
        let mut sweep = PendingSweep::new(vec![seed]);
        let (done, visited) = sweep.advance(budget);
        budget -= visited;
        report.nodes_visited += visited;
        if done {
            drop(sweep);
        } else {
            report.sweep_pending = true;
            *slot = Some(sweep);
        }
    }
    drop(slot);
    let remaining = with_thread_purple(|buffer| {
        let removed = buffer.compact_dead();
        if !purple_handoff_allowed() {
            return (removed, None);
        }
        let drained = if buffer.roots.is_empty() {
            None
        } else {
            Some(std::mem::take(buffer))
        };
        (removed, drained)
    });
    if let Some((removed, drained)) = remaining {
        report.skipped_dead += removed;
        if let Some(drained) = drained {
            // A bounded step that did not finish hands its remaining roots to
            // the shared queue so a later tick on this or another thread can
            // resume them without keeping normal writes on a global lock.
            flush_buffer_to_shared(drained);
        }
    }
    report.deferred = purple_roots_buffered();
    report
}

/// Reclaims record, object, list and closure cycles that reference counting
/// cannot free on its own.
///
/// The collector is a bounded trial deletion driven by the purple buffer. A
/// node enters the buffer when a cycle-closing write publishes it, or when a
/// reference to it is released while it is still shared; that is the
/// Bacon-Rajan condition under which a deletion may have removed a cycle's last
/// outside root. A collection snapshots the buffered candidates, counts the
/// references that come from inside that snapshot, and treats a node with a
/// reference left over as reachable. A node with no outside reference is
/// reachable only if a reachable node points at it; the rest are garbage, and
/// their outgoing edges are cleared so dropping them finally takes their counts
/// to zero.
///
/// Every step uses an explicit work list. A chain ten thousand records deep is
/// walked by index, not by recursion, so collection cannot overflow the native
/// stack on a deep acyclic chain. The result is deterministic: the same graph
/// always leaves the same nodes live and frees the same nodes, with no pause and
/// no background thread.
///
/// The cost of one bounded step is capped on both axes: it takes at most
/// [`PURPLE_SWEEP_BUDGET`] candidates out of the buffer and visits at most
/// [`PURPLE_SWEEP_NODE_BUDGET`] cycle nodes across the component sweeps it runs.
/// A component larger than the node budget is carried across steps as a
/// work-list continuation, so no cadence tick walks a whole large component. An
/// explicit call and the automatic end-of-run pass drain the buffer and finish
/// any carried sweep through those same bounded steps, then always run the
/// registry sweep as a backstop, so they still pay O(live) once and are
/// guaranteed to reclaim every registered cycle.
pub fn collect_cycles() {
    let _collection = lock_cycle_collection();
    collect_cycles_locked();
}

/// Runs the buffer to empty, finishes any carried component sweep, and then
/// runs the registry sweep while the caller holds the collection lock.
///
/// The public entry point takes the lock; this split lets a test hold it across
/// a build-and-collect sequence so no other collector can observe a half-built
/// graph. The registry sweep is unconditional: explicit and end-of-run
/// collection must reclaim a cycle even when a release path never noted the
/// handle it dropped, and even when live candidates kept the buffer non-empty.
///
/// The drain still runs through the same bounded steps as the mid-run cadence,
/// so a large component takes as many steps as its node count needs rather than
/// walking the whole heap in one call. Only the closing registry sweep is
/// O(live).
const MAX_STALLED_DRAIN_STEPS: usize = 8;

fn collect_cycles_locked() {
    take_cycle_candidates();
    // This thread's first cycle-capable value may still be staged in the
    // allocation-free single slot. Promote it so an explicit collection on the
    // creating thread can see it.
    let _ = with_thread_registry(promote_thread_registry);
    #[cfg(test)]
    COLLECTION_PASSES.with(|passes| passes.set(passes.get() + 1));
    let _late_handles = hold_late_handles();

    // An explicit collection is a full sweep, so gather every buffered root and
    // any parked change together with the registry into one snapshot. Draining
    // the purple buffer one component at a time makes a chain of live records
    // that registered each link quadratic: every root re-walks the suffix below
    // it. One union snapshot expands each connected component once.
    let mut seeds = take_all_purple_roots();
    if let Some(parked) = lock_pending_sweep().take() {
        seeds.extend(parked.nodes);
    }
    // A dropped candidate is still in its thread's registry, so the snapshot
    // below covers every overflow raised before it. Consuming the flag first
    // loses nothing and leaves an overflow raised while the sweep runs set, so
    // the next collection repeats the sweep instead of silently dropping it.
    let _ = PURPLE_OVERFLOWED.swap(false, Ordering::SeqCst);
    full_registry_and_roots_sweep_locked(seeds);
    // A write that ran while the sweep advanced (a concurrent host mutation or
    // the test's interleaved hook) can have buffered fresh roots after the
    // union snapshot was taken. Drain those through bounded steps so the
    // end-of-run pass still leaves the buffer empty and reclaims any cycle
    // those writes closed.
    let mut stalled_steps = 0usize;
    loop {
        if purple_roots_buffered() == 0 && lock_pending_sweep().is_none() {
            break;
        }
        let report = purple_sweep_step_locked();
        #[cfg(test)]
        run_interleaved_mutation_between_steps();
        if report.nodes_visited == 0
            && report.examined == 0
            && report.skipped_dead == 0
            && report.sweep_pending
        {
            stalled_steps += 1;
            if stalled_steps >= MAX_STALLED_DRAIN_STEPS {
                let parked = lock_pending_sweep().take();
                drop(parked);
                break;
            }
        } else {
            stalled_steps = 0;
        }
        if report.examined == 0 && report.skipped_dead == 0 && !report.sweep_pending {
            break;
        }
    }
    // The buffer is drained and the registry swept, so any bounded step's
    // deferred work on any thread is finished.
    FULL_DRAIN_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// Takes every buffered purple root whose node is still alive and empties the
/// buffer. Dead roots need no sweep; their storage is already gone.
fn take_all_purple_roots() -> Vec<HeapRc<CycleCell>> {
    let shared = {
        let mut shared = lock_shared_purple_buffer();
        std::mem::take(&mut *shared)
    };
    let own = with_thread_purple(std::mem::take).unwrap_or_default();
    shared
        .roots
        .into_iter()
        .chain(own.roots)
        .filter_map(|(_, weak)| weak.upgrade())
        .collect()
}

/// Takes one bounded step over the purple buffer.
///
/// At most [`PURPLE_SWEEP_BUDGET`] buffered roots are examined and at most
/// [`PURPLE_SWEEP_NODE_BUDGET`] cycle nodes visited, so a long-running program
/// can pay this cost at a cadence without a full-heap snapshot. Roots the step
/// does not reach stay buffered and a component sweep that runs out of node
/// budget is carried to the next step, and the candidate flag is re-armed so a
/// later tick (or the end-of-run drain) finishes them.
pub fn collect_cycles_step() -> PurpleSweepReport {
    let _collection = lock_cycle_collection();
    collect_cycles_step_locked()
}

/// Takes one bounded step, reporting [`CycleSweepError::Busy`] instead of
/// blocking when another collector already holds the collection lock.
pub fn try_collect_cycles_step() -> std::result::Result<PurpleSweepReport, CycleSweepError> {
    let _collection = match CYCLE_COLLECTION.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => return Err(CycleSweepError::Busy),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    Ok(collect_cycles_step_locked())
}

/// Runs one bounded purple sweep step with the collection lock held.
fn collect_cycles_step_locked() -> PurpleSweepReport {
    take_cycle_candidates();
    let _ = with_thread_registry(promote_thread_registry);
    #[cfg(test)]
    COLLECTION_PASSES.with(|passes| passes.set(passes.get() + 1));
    let _late_handles = hold_late_handles();

    let mut report = purple_sweep_step_locked();
    // A buffer overflow means the candidate set cannot see the whole graph: the
    // roots it dropped are still registered, so only the registry backstop can
    // reach them. The bounded step alone would leave that cycle alive until the
    // run returns, which is the unbounded-memory shape the cadence exists to
    // prevent, so run the backstop in this same tick. Ordinary unshared releases
    // do not arm this: their shared child edges are buffered as purple roots by
    // the dying node itself.
    //
    // The flag is consumed exactly once, right before the decision. An overflow
    // raised while the backstop itself runs stays set: its dropped roots were
    // not in the backstop's snapshot and still need a sweep, and the re-arm
    // below makes the next tick take it.
    if PURPLE_OVERFLOWED.swap(false, Ordering::SeqCst) {
        // Discard a carried component sweep before the backstop snapshots the
        // registry. The parked sweep holds a strong handle to every node in
        // its snapshot, and the backstop's liveness test subtracts only its own
        // single snapshot handle, so a parked component would look externally
        // rooted and survive the backstop. Dropping it releases those handles;
        // the backstop sweeps every registered node, including whatever
        // component the parked sweep was carrying, so nothing is lost.
        let parked = lock_pending_sweep().take();
        drop(parked);
        report.sweep_pending = false;
        full_registry_sweep_locked();
        report.registry_sweep = true;
    }
    // A step consumes the candidate flag but only spends its budget. When roots
    // remain, a component sweep is still parked, or an overflow is pending, the
    // flag has to be re-armed so the next cadence tick and the end-of-run drain
    // still run. Without this a burst that deferred work would leave the flag
    // clear, and both the next tick and the end-of-run pass would no-op.
    if report.deferred > 0 || report.sweep_pending || cycle_backstop_pending() {
        CYCLE_CANDIDATES.store(true, Ordering::SeqCst);
        note_deferred_purple_work();
    }
    report
}

/// Sweeps every registered cycle node, the backstop for a candidate set that
/// could not see the whole graph.
fn full_registry_sweep_locked() {
    full_registry_and_roots_sweep_locked(Vec::new());
}

/// Sweeps every registered cycle node together with `seeds` in one snapshot.
///
/// Seeds may also name nodes that were never registered (a constructed member
/// or a cycle created through the raw-map test escape hatch), so an explicit
/// collection cannot rely on the registry alone.
fn full_registry_and_roots_sweep_locked(seeds: Vec<HeapRc<CycleCell>>) {
    #[cfg(test)]
    FULL_REGISTRY_SWEEPS.with(|sweeps| sweeps.set(sweeps.get() + 1));
    let mut seen = HashSet::new();
    let mut nodes: Vec<HeapRc<CycleCell>> = Vec::new();
    for node in seeds {
        let address = HeapRc::as_ptr(&node) as *const () as usize;
        if seen.insert(address) {
            nodes.push(node);
        }
    }
    let registries = live_cycle_registries();
    for registry in registries {
        let snapshot: Vec<HeapWeak<CycleCell>> = {
            let registry = lock_cycle_registry(&registry.nodes);
            registry.entries().cloned().collect()
        };
        for weak in snapshot {
            if let Some(node) = weak.upgrade() {
                let address = HeapRc::as_ptr(&node) as *const () as usize;
                if seen.insert(address) {
                    nodes.push(node);
                }
            }
        }
    }
    #[cfg(test)]
    OVERFLOW_DURING_SWEEP.with(|armed| {
        if armed.replace(false) {
            // Models a concurrent push overflowing the purple buffer after
            // this sweep took its registry snapshot: its dropped roots are not
            // in `nodes`, so the overflow flag must survive the sweep and make
            // the next collection repeat the backstop.
            PURPLE_OVERFLOWED.store(true, Ordering::SeqCst);
        }
    });
    sweep_cycle_roots(nodes);
}

/// Trial-deletes the components reachable from `seeds`.
///
/// `nodes` grows to every cycle-capable value reachable from the seeds, because
/// a member only constructed inside a cycle is never registered on its own and
/// the closing write's target is what makes the whole component visible. The
/// trial deletion itself is [`PendingSweep`]'s resumable state machine; this
/// driver runs it to completion for the one-shot registry backstop, where the
/// phase deliberately pays O(live).
fn sweep_cycle_roots(nodes: Vec<HeapRc<CycleCell>>) {
    if nodes.is_empty() {
        return;
    }
    let mut sweep = PendingSweep::new(nodes);
    let mut stalled_steps = 0usize;
    loop {
        let (done, visited) = sweep.advance(PURPLE_SWEEP_NODE_BUDGET);
        #[cfg(test)]
        run_interleaved_mutation_between_steps();
        if done {
            break;
        }
        if visited == 0 {
            stalled_steps += 1;
            if stalled_steps >= MAX_STALLED_DRAIN_STEPS {
                // No progress after repeated attempts: releasing the snapshot
                // is safe (it clears nothing) and a later sweep can retry.
                break;
            }
        } else {
            stalled_steps = 0;
        }
    }
}

/// Runs the cycle collector when any thread has a pending cycle candidate and
/// then answers `value`.
///
/// A single-expression call is what lets both VMs collect on the same line they
/// already returned on, so adding collection does not move any documented source
/// location. The value is held by the caller across the collection, so it is an
/// outside reference and stays live.
pub(crate) fn collect_then<T>(value: T) -> T {
    // Only peek here; the flags are cleared inside the collection critical
    // section, just before the drain. Clearing them before acquiring the lock
    // let a release that landed while this thread waited for a pass be consumed
    // by a snapshot that had already been taken, leaving no pending wake-up.
    // Deferred roots from a previous bounded step on this thread, a parked
    // component sweep, and a pending backstop all mean that step could not
    // finish, so the end-of-run drain must run even when no write armed the flag
    // since. Work left behind by another thread is that thread's to finish;
    // draining it here would make an unrelated acyclic run pay a scan it did
    // not cause.
    if has_cycle_candidate_mark() || has_deferred_purple_work() {
        collect_cycles();
    }
    value
}

/// Runs one bounded purple sweep step when any thread has a pending cycle
/// candidate and then answers `value`.
///
/// This is the mid-run cadence: a long-running program reclaims garbage
/// incrementally without ever paying for a full-heap pass, while the buffer keeps
/// whatever the step did not reach for the next tick. The end-of-run entry point
/// still drains the whole buffer through `collect_cycles`.
pub(crate) fn collect_then_step<T>(value: T) -> T {
    if has_cycle_candidate_mark() || has_deferred_purple_work() {
        let _collection = lock_cycle_collection();
        collect_cycles_step_locked();
    }
    value
}

/// Whether the opt-in Lobster-style exit leak verifier is currently tracing
/// heap `CycleCell` nodes.
static LEAK_TRACKING_ENABLED: AtomicBool = AtomicBool::new(false);

/// Serializes window ownership changes and records the thread that owns the
/// currently open [`LeakVerification`] window (if any) and how many nested
/// windows it has opened. A second thread cannot open a window until the owner
/// closes all of its windows, so one window's live-node map is never shared
/// with an unrelated concurrent verifier.
static LEAK_WINDOW_STATE: Mutex<LeakWindowState> = Mutex::new(LeakWindowState {
    owner: None,
    depth: 0,
});

#[derive(Debug)]
struct LeakWindowState {
    owner: Option<std::thread::ThreadId>,
    depth: usize,
}

/// Error returned when a [`LeakVerification`] window cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeakVerificationError {
    /// Another thread already has a leak-verification window open. Tracking
    /// state is process-wide for the owner and its worker threads, so windows
    /// are single-owner (nested windows on the same thread are allowed).
    ConcurrentWindow,
}

impl fmt::Display for LeakVerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConcurrentWindow => write!(
                f,
                "another thread already owns an active LeakVerification window"
            ),
        }
    }
}

impl std::error::Error for LeakVerificationError {}

/// Counts heap reference-count operations (`Value` heap clone/drop/handle
/// clone) while leak tracking is enabled, so tests can prove inline scalar
/// construction, cloning, comparison and dropping perform none.
static LEAK_RC_OPERATIONS: AtomicUsize = AtomicUsize::new(0);

/// Unique identity token assigned to each tracked live node. Identity, rather
/// than an address or a signed total, is what lets a report distinguish a
/// baseline node from a replacement allocated during the window.
static NEXT_LIVE_NODE_ID: AtomicU64 = AtomicU64::new(0);

/// One live `CycleCell` node tracked while the opt-in leak verifier is active.
#[derive(Debug)]
struct LiveHeapNode {
    id: u64,
    weak: HeapWeak<CycleCell>,
}

/// Live `CycleCell` nodes tracked while the opt-in leak verifier is active.
///
/// The map holds weak handles keyed by node address. A dying node removes its
/// entry in `CycleCell::drop` (and `into_inner`, which suppresses that drop),
/// so the map never keeps an allocation alive. Entries are only inserted while
/// tracking is enabled, leaving ordinary runs with a single atomic load on the
/// heap-node construction path and none on inline scalars.
static LIVE_HEAP_NODES: OnceLock<Mutex<HashMap<usize, LiveHeapNode>>> = OnceLock::new();

fn live_heap_nodes() -> &'static Mutex<HashMap<usize, LiveHeapNode>> {
    LIVE_HEAP_NODES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_live_node_id() -> u64 {
    NEXT_LIVE_NODE_ID
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1)
        .max(1)
}

fn track_live_heap_node(handle: &HeapRc<CycleCell>) {
    if !LEAK_TRACKING_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let id = next_live_node_id();
    let mut live = live_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !LEAK_TRACKING_ENABLED.load(Ordering::Acquire) {
        return;
    }
    live.insert(
        HeapRc::as_ptr(handle) as usize,
        LiveHeapNode {
            id,
            weak: HeapRc::downgrade(handle),
        },
    );
}

fn untrack_live_heap_node(pointer: *const CycleCell) {
    if !LEAK_TRACKING_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let mut live = live_heap_nodes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    live.remove(&(pointer as usize));
}

fn record_rc_operation() {
    if LEAK_TRACKING_ENABLED.load(Ordering::Acquire) {
        LEAK_RC_OPERATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

/// The name a leak report uses for a heap node's variant.
fn leak_node_kind_name(kind: &ValueKind) -> &'static str {
    match kind {
        ValueKind::Nothing => "nothing",
        ValueKind::Number(_) => "number",
        ValueKind::Text(_) => "text",
        ValueKind::YesNo(_) => "yes/no",
        ValueKind::List(_) => "list",
        ValueKind::Record(_) => "record",
        ValueKind::Object(_) => "object",
        ValueKind::Function(_) => "function",
        ValueKind::Builtin(_) => "builtin",
        ValueKind::Date(_) => "date",
        ValueKind::Duration(_) => "duration",
        ValueKind::Decimal(_) => "decimal",
        ValueKind::BigInt(_) => "bigint",
        ValueKind::Weak(_) => "weak",
    }
}

/// A point-in-time snapshot of the memory accounting the leak verifier checks.
///
/// `live_nodes`, `nodes_by_kind` and the identity sets are tracked only while
/// a [`LeakVerification`] window is active. `indirect_entries`,
/// `indirect_counter`, `indirect_unbalanced` and `detached_registry_slots` are
/// always live process-wide counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LeakSnapshot {
    pub live_nodes: usize,
    pub nodes_by_kind: BTreeMap<&'static str, usize>,
    /// Identity tokens of live tracked `CycleCell` nodes.
    pub live_node_ids: BTreeSet<u64>,
    /// The variant of each live tracked node, keyed by its identity token.
    pub live_node_kinds: BTreeMap<u64, &'static str>,
    /// Identity tokens of live `TAG_HEAP_INDIRECT` side-table entries.
    pub indirect_entry_ids: BTreeSet<u64>,
    /// Identity tokens of detached registry slots that still retain live nodes.
    pub detached_registry_slot_ids: BTreeSet<u64>,
    pub indirect_entries: usize,
    pub indirect_counter: usize,
    pub indirect_unbalanced: bool,
    pub detached_registry_slots: usize,
}

/// The result of comparing two [`LeakSnapshot`]s over one execution.
///
/// Every `net_*` field is the signed change `current - baseline`: positive
/// values are accounting that became live during the window, while negative
/// values are pre-existing accounting that was released. `net_live_nodes` is
/// the signed difference of the snapshot totals, so it is consistent with
/// `current.live_nodes` and `baseline.live_nodes` as well as with the sum of
/// `net_nodes_by_kind` when the per-kind maps account for those totals.
///
/// Signed totals alone can mask a leak when a baseline node is released while a
/// new node of the same kind is leaked during the window (the net change is
/// zero). The `new_*` fields compare identities instead: a node, side-table
/// entry or detached slot present in `current` but absent from `baseline` is a
/// leak regardless of signed totals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeakReport {
    pub net_live_nodes: i64,
    pub net_nodes_by_kind: BTreeMap<&'static str, i64>,
    pub net_indirect_entries: i64,
    pub net_detached_registry_slots: i64,
    /// Count of current live nodes whose identity was not live at the baseline.
    pub new_live_nodes: usize,
    /// Per-kind breakdown of [`Self::new_live_nodes`].
    pub new_live_nodes_by_kind: BTreeMap<&'static str, usize>,
    /// Count of current indirect entries whose identity was not present at baseline.
    pub new_indirect_entries: usize,
    /// Count of current detached registry slots whose identity was not present at baseline.
    pub new_detached_registry_slots: usize,
    /// Whether the indirect side table became unbalanced during this window.
    /// A pre-existing imbalance at the baseline is reported in
    /// [`Self::baseline`] instead of failing every later window.
    pub indirect_unbalanced: bool,
    pub baseline: LeakSnapshot,
    pub current: LeakSnapshot,
}

impl LeakReport {
    /// Computes the signed net changes and identity additions from `baseline`
    /// to `current`.
    ///
    /// Only node kinds whose count changed appear in `net_nodes_by_kind`,
    /// including negative changes for kinds released during the window.
    pub fn between(baseline: LeakSnapshot, current: LeakSnapshot) -> Self {
        let mut net_nodes_by_kind = BTreeMap::new();
        let mut kinds: BTreeSet<&'static str> = baseline.nodes_by_kind.keys().copied().collect();
        kinds.extend(current.nodes_by_kind.keys().copied());
        for kind in kinds {
            let before = baseline.nodes_by_kind.get(kind).copied().unwrap_or(0);
            let after = current.nodes_by_kind.get(kind).copied().unwrap_or(0);
            let net = after as i64 - before as i64;
            if net != 0 {
                net_nodes_by_kind.insert(kind, net);
            }
        }
        let mut new_live_nodes_by_kind = BTreeMap::new();
        for (id, kind) in &current.live_node_kinds {
            if !baseline.live_node_kinds.contains_key(id) {
                *new_live_nodes_by_kind.entry(*kind).or_insert(0usize) += 1;
            }
        }
        let new_live_node_ids = current
            .live_node_ids
            .iter()
            .filter(|id| !baseline.live_node_ids.contains(id))
            .count();
        let new_live_nodes =
            new_live_node_ids.max(new_live_nodes_by_kind.values().copied().sum::<usize>());
        let new_indirect_entries = current
            .indirect_entry_ids
            .iter()
            .filter(|id| !baseline.indirect_entry_ids.contains(id))
            .count();
        let new_detached_registry_slots = current
            .detached_registry_slot_ids
            .iter()
            .filter(|id| !baseline.detached_registry_slot_ids.contains(id))
            .count();
        let net_live_nodes = current.live_nodes as i64 - baseline.live_nodes as i64;
        let net_indirect_entries =
            current.indirect_entries as i64 - baseline.indirect_entries as i64;
        let net_detached_registry_slots =
            current.detached_registry_slots as i64 - baseline.detached_registry_slots as i64;
        let indirect_unbalanced = !baseline.indirect_unbalanced && current.indirect_unbalanced;
        Self {
            net_live_nodes,
            net_nodes_by_kind,
            net_indirect_entries,
            net_detached_registry_slots,
            new_live_nodes,
            new_live_nodes_by_kind,
            new_indirect_entries,
            new_detached_registry_slots,
            indirect_unbalanced,
            baseline,
            current,
        }
    }

    /// Whether no node identity, indirect side-table entry identity or detached
    /// registry slot identity was added during the window, no signed counter
    /// grew, and the indirect side table did not become unbalanced.
    ///
    /// A negative signed change is cleanup of accounting that existed at the
    /// baseline, not a leak. Identity checks ensure that a same-kind release
    /// plus leak inside the window (a signed net of zero) is still reported.
    pub fn is_clean(&self) -> bool {
        self.new_live_nodes == 0
            && self.new_indirect_entries == 0
            && self.new_detached_registry_slots == 0
            && self.net_live_nodes <= 0
            && self.net_nodes_by_kind.values().all(|net| *net <= 0)
            && self.net_indirect_entries <= 0
            && self.net_detached_registry_slots <= 0
            && !self.indirect_unbalanced
    }

    /// A multi-line report of the current accounting, including signed
    /// node-kind deltas when any kind changed.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "leak verifier: net live CycleCell nodes={} [{}], \
             net TAG_HEAP_INDIRECT entries={} (new={}, counter={}, table={}, unbalanced={}), \
             net detached RegistrySlots={} (new={}, current={}, baseline={})",
            self.net_live_nodes,
            format_kind_counts(&self.net_nodes_by_kind),
            self.net_indirect_entries,
            self.new_indirect_entries,
            self.current.indirect_counter,
            self.current.indirect_entries,
            self.indirect_unbalanced,
            self.net_detached_registry_slots,
            self.new_detached_registry_slots,
            self.current.detached_registry_slots,
            self.baseline.detached_registry_slots,
        );
        let mut leaked_kinds: BTreeMap<&'static str, i64> = self
            .net_nodes_by_kind
            .iter()
            .filter(|(_, net)| **net > 0)
            .map(|(kind, net)| (*kind, *net))
            .collect();
        for (kind, count) in &self.new_live_nodes_by_kind {
            leaked_kinds
                .entry(*kind)
                .and_modify(|existing| *existing = (*existing).max(*count as i64))
                .or_insert(*count as i64);
        }
        if !leaked_kinds.is_empty() {
            text.push_str(&format!(
                "; leaked node kinds: {}",
                format_kind_counts(&leaked_kinds)
            ));
        }
        text
    }

    /// The loud failure message for a non-clean report, or `None` if clean.
    pub fn failure_message(&self) -> Option<String> {
        if self.is_clean() {
            return None;
        }
        Some(format!("Memory leak detected at exit: {}", self.summary()))
    }
}

fn format_kind_counts(counts: &BTreeMap<&'static str, i64>) -> String {
    if counts.is_empty() {
        return "none".to_string();
    }
    counts
        .iter()
        .map(|(kind, count)| format!("{kind}={count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Snapshots live tracked `CycleCell` nodes, the `TAG_HEAP_INDIRECT` side
/// table and the cycle registry slots.
pub fn leak_verification_snapshot() -> LeakSnapshot {
    // Serialize against the cycle collector: it mutates tracked `CycleCell`
    // contents (`std::ptr::replace(..., ValueKind::Nothing)` in drop and
    // `CycleCell::into_inner`) while holding this lock. Reading a cell here
    // without it would race with a collection triggered by a worker thread.
    // Taking it before `live_heap_nodes()` also matches the lock order of the
    // collection/drop paths, which never acquire the collection lock while
    // holding the live-node map.
    let _collection = lock_cycle_collection();
    let mut nodes_by_kind = BTreeMap::new();
    let mut live_node_ids = BTreeSet::new();
    let mut live_node_kinds = BTreeMap::new();
    if LEAK_TRACKING_ENABLED.load(Ordering::Acquire) {
        // Upgrade under the map lock but drop the map lock before releasing the
        // upgraded handles: the last handle to a node runs `CycleCell::drop`,
        // which removes the node from this same map and must not deadlock.
        let mut upgraded = Vec::new();
        let mut identities = Vec::new();
        {
            let mut live = live_heap_nodes()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            live.retain(|_, entry| {
                let Some(node) = entry.weak.upgrade() else {
                    return false;
                };
                upgraded.push(node);
                identities.push(entry.id);
                true
            });
        }
        for (node, id) in upgraded.iter().zip(identities) {
            // SAFETY: the upgraded handle keeps the cell alive for this read.
            let kind = leak_node_kind_name(unsafe { &*node.get() });
            live_node_ids.insert(id);
            live_node_kinds.insert(id, kind);
            *nodes_by_kind.entry(kind).or_insert(0) += 1;
        }
    }
    let live_nodes = nodes_by_kind.values().sum();

    let (indirect_counter, indirect_entries, indirect_unbalanced, indirect_entry_ids) = {
        let table = indirect_heap_nodes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Load the counter while holding the table lock: both registration and
        // unregistration update it under this lock, so the counter and the
        // table are always observed from the same instant.
        let indirect_counter = INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst);
        let occupied = table.slots.iter().filter(|slot| slot.is_some()).count();
        let entries = occupied.max(table.reverse.len());
        let unbalanced = indirect_counter != occupied || table.reverse.len() != occupied;
        let ids: BTreeSet<u64> = table
            .reverse
            .keys()
            .filter_map(|address| table.entry_ids.get(address).copied())
            .collect();
        (indirect_counter, entries, unbalanced, ids)
    };

    let registries: Vec<Arc<RegistrySlot>> = {
        let mut managed = lock_cycle_registries();
        managed.extend(drain_published_registries());
        managed.clone()
    };
    let detached_registry_slot_ids: BTreeSet<u64> = registries
        .iter()
        .filter_map(|slot| {
            if !slot.detached.load(Ordering::SeqCst) {
                return None;
            }
            let nodes = lock_cycle_registry(&slot.nodes);
            let has_live = nodes.entries().any(|weak| weak.strong_count() > 0);
            has_live.then_some(slot.id)
        })
        .collect();
    let detached_registry_slots = detached_registry_slot_ids.len();

    LeakSnapshot {
        live_nodes,
        nodes_by_kind,
        live_node_ids,
        live_node_kinds,
        indirect_entry_ids,
        detached_registry_slot_ids,
        indirect_entries,
        indirect_counter,
        indirect_unbalanced,
        detached_registry_slots,
    }
}

/// An active leak-verification window.
///
/// Starting one enables `CycleCell` tracking and records a baseline snapshot;
/// [`LeakVerification::finish`] compares the current accounting against it and
/// returns `Err(report)` with the exact kind breakdown on any newly live node,
/// newly registered indirect entry, newly detached registry slot, positive
/// counter delta or newly unbalanced indirect side table.
///
/// A window owns the process-wide tracking state: nested windows on the same
/// thread are allowed, while starting a window from another thread while one
/// is open returns [`LeakVerificationError::ConcurrentWindow`]. The window
/// disables tracking and clears its map when the last nested window drops, so
/// ordinary execution is unaffected when no window is active.
#[derive(Debug)]
pub struct LeakVerification {
    baseline: LeakSnapshot,
    owner: std::thread::ThreadId,
    _not_send: PhantomData<std::rc::Rc<()>>,
}

impl LeakVerification {
    /// Enables tracking and takes the baseline snapshot for one execution.
    ///
    /// Returns [`LeakVerificationError::ConcurrentWindow`] when another thread
    /// already has an active window, because the tracked heap map is shared by
    /// the owner and its worker threads.
    pub fn start() -> std::result::Result<Self, LeakVerificationError> {
        let owner = std::thread::current().id();
        let mut state = LEAK_WINDOW_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active_owner) = state.owner {
            if active_owner != owner {
                return Err(LeakVerificationError::ConcurrentWindow);
            }
        } else {
            let mut live = live_heap_nodes()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            live.clear();
            LEAK_TRACKING_ENABLED.store(true, Ordering::Release);
            state.owner = Some(owner);
        }
        state.depth += 1;
        let baseline = leak_verification_snapshot();
        drop(state);
        Ok(Self {
            baseline,
            owner,
            _not_send: PhantomData,
        })
    }

    /// The baseline captured when this window opened.
    pub fn baseline(&self) -> &LeakSnapshot {
        &self.baseline
    }

    /// Takes a snapshot inside this window without closing it.
    pub fn snapshot(&self) -> LeakSnapshot {
        leak_verification_snapshot()
    }

    /// Closes the window and reports a leak as `Err` with exact counts.
    pub fn finish(self) -> std::result::Result<LeakReport, Box<LeakReport>> {
        let current = leak_verification_snapshot();
        let report = LeakReport::between(self.baseline.clone(), current);
        if report.is_clean() {
            Ok(report)
        } else {
            Err(Box::new(report))
        }
    }
}

impl Drop for LeakVerification {
    fn drop(&mut self) {
        let mut state = LEAK_WINDOW_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.owner != Some(self.owner) {
            return;
        }
        state.depth = state.depth.saturating_sub(1);
        if state.depth != 0 {
            return;
        }
        LEAK_TRACKING_ENABLED.store(false, Ordering::Release);
        let mut live = live_heap_nodes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        live.clear();
        state.owner = None;
    }
}

/// Number of heap reference-count operations observed while leak tracking was
/// active. Inline scalar operations never touch this counter.
pub fn leak_verification_rc_operations() -> usize {
    LEAK_RC_OPERATIONS.load(Ordering::Relaxed)
}

/// The text a date prints as: `YYYY-MM-DD HH:MM:SS`, with the fractional
/// second appended when the value holds one.
///
/// `%.f` writes the fraction only when it is non-zero, and uses the shortest
/// of three, six or nine digits that keeps every digit, so a date with no
/// fraction keeps the text it always had. This is the one text form `say`,
/// `to_text` and JSON use, so a parsed fraction survives a round trip through
/// `to_text` instead of being silently dropped.
pub(crate) fn date_text(date: NaiveDateTime) -> String {
    date.format("%Y-%m-%d %H:%M:%S%.f").to_string()
}

/// Debug prints the variant directly, `Nothing` rather than `Value(Nothing)`.
///
/// `Value` used to be the enum itself, so its derived `Debug` rendered the
/// variant name. It is now one tagged machine word, and delegating to its
/// current [`ValueKind`] keeps that output identical for every caller that
/// renders a `Value` with `{:?}`.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_kind(|kind| fmt::Debug::fmt(kind, f))
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_kind(|kind| kind.fmt(f))
    }
}

impl fmt::Display for ValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueKind::Nothing => write!(f, "nothing"),
            ValueKind::Number(n) => {
                if let Some(text) = non_finite_display(*n) {
                    write!(f, "{}", text)
                } else if n.fract() == 0.0 && n.abs() <= MAX_EXACT_INT {
                    write!(f, "{}", *n as i64)
                } else {
                    write!(f, "{}", n)
                }
            }
            ValueKind::Text(s) => write!(f, "{}", s),
            ValueKind::YesNo(b) => write!(f, "{}", if *b { "yes" } else { "no" }),
            ValueKind::List(items) => {
                let items: Vec<String> = items.iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", items.join(", "))
            }
            ValueKind::Record(fields) => {
                let channel_handle = crate::channel::is_channel_handle_fields(fields);
                let fields: Vec<String> = fields
                    .iter()
                    .filter(|(k, _)| {
                        !(channel_handle && k.as_str() == crate::channel::HANDLE_FIELD)
                    })
                    .map(|(k, v)| format!("{}: {}", k, v))
                    .collect();
                write!(f, "{{{}}}", fields.join(", "))
            }
            ValueKind::Function(function) => write!(f, "<function {}>", function.name),
            ValueKind::Builtin(name) => write!(f, "<builtin {}>", name),
            ValueKind::Object(object) => {
                if let Some(text) = crate::matrix::text(&object.name, &object.fields) {
                    write!(f, "{}", text)
                } else {
                    match crate::path::object_text(&object.name, &object.fields) {
                        Some(text) => write!(f, "{}", text),
                        None => write!(f, "<object>"),
                    }
                }
            }
            ValueKind::Date(date) => write!(f, "{}", date_text(**date)),
            ValueKind::Duration(duration) => write!(f, "{}", display_duration(**duration)),
            ValueKind::Decimal(decimal) => write!(f, "{}", decimal),
            ValueKind::BigInt(bigint) => write!(f, "{}", bigint),
            ValueKind::Weak(weak) => {
                write!(f, "weak({})", if weak.is_alive() { "yes" } else { "no" })
            }
        }
    }
}

/// The words `say` prints for a duration, such as `1 day, 2 hours, 3 seconds`.
///
/// Zero is `0 seconds` and a negative span carries one leading `-`. Every
/// component is read from the absolute span, so `-90000` seconds is
/// `-1 day, 1 hour` rather than a mixture of signs.
fn display_duration(duration: TimeDelta) -> String {
    if duration.is_zero() {
        return "0 seconds".to_string();
    }
    let negative = duration < TimeDelta::zero();
    let span = duration.abs();
    let days = span.num_days();
    let hours = span.num_hours() % 24;
    let minutes = span.num_minutes() % 60;
    let seconds = span.num_seconds() % 60;
    let nanos = span.subsec_nanos();

    let mut parts = Vec::new();
    let mut push = |amount: i64, unit: &str| {
        if amount != 0 {
            parts.push(format!(
                "{} {}{}",
                amount,
                unit,
                if amount == 1 { "" } else { "s" }
            ));
        }
    };
    push(days, "day");
    push(hours, "hour");
    push(minutes, "minute");
    push(seconds, "second");
    if nanos != 0 {
        parts.push(format!(
            "{} nanosecond{}",
            nanos,
            if nanos == 1 { "" } else { "s" }
        ));
    }
    format!("{}{}", if negative { "-" } else { "" }, parts.join(", "))
}

impl Value {
    /// Wraps `n` as a `Value::Number`, refusing the values that are not finite.
    ///
    /// This is the guarded door every computed number goes through, so `NaN`,
    /// `infinity` and `-infinity` cannot enter a value silently: `5 % 0` and
    /// `1e308 * 1e308` are `Runtime` errors rather than values that print as
    /// `not a number` and compare false against everything. [`Value::Number`] is
    /// the raw variant constructor and does not re-check, which is what lets a
    /// Rust caller or a boundary test round-trip a non-finite float; a program's
    /// computed numbers never take that path.
    pub fn number(n: f64, span: Span) -> Result<Value> {
        finite_number(n, span).map(Value::Number)
    }

    /// The name `type_of` reports, and the name a `Runtime` error quotes when
    /// it has to say what it was handed instead of the type it wanted.
    pub fn type_name(&self) -> &'static str {
        self.with_kind(ValueKind::type_name)
    }

    pub fn is_truthy(&self) -> bool {
        self.with_kind(ValueKind::is_truthy)
    }
}

#[allow(non_snake_case)]
impl ValueKind {
    /// The name `type_of` reports for a variant.
    pub fn type_name(&self) -> &'static str {
        match self {
            ValueKind::Nothing => "nothing",
            ValueKind::Number(_) => "number",
            ValueKind::Text(_) => "text",
            ValueKind::YesNo(_) => "yes/no",
            ValueKind::List(_) => "list",
            ValueKind::Record(_) => "record",
            ValueKind::Object(object) if crate::matrix::is_matrix(&object.name, &object.fields) => {
                "matrix"
            }
            ValueKind::Object(object)
                if crate::path::object_text(&object.name, &object.fields).is_some() =>
            {
                "path"
            }
            ValueKind::Object(_) => "object",
            ValueKind::Function(_) => "function",
            ValueKind::Builtin(_) => "builtin",
            ValueKind::Date(_) => "date",
            ValueKind::Duration(_) => "duration",
            ValueKind::Decimal(_) => "decimal",
            ValueKind::BigInt(_) => "bigint",
            ValueKind::Weak(_) => "weak",
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            ValueKind::Nothing => false,
            ValueKind::YesNo(b) => *b,
            ValueKind::Number(n) => *n != 0.0,
            ValueKind::Text(s) => !s.is_empty(),
            ValueKind::List(items) => !items.is_empty(),
            ValueKind::Record(_) => true,
            ValueKind::Object(_) => true,
            ValueKind::Function(_) => true,
            ValueKind::Builtin(_) => true,
            ValueKind::Date(_) => true,
            ValueKind::Duration(_) => true,
            ValueKind::Decimal(decimal) => !decimal.is_zero(),
            ValueKind::BigInt(bigint) => !bigint.is_zero(),
            ValueKind::Weak(weak) => weak.is_alive(),
        }
    }
}

#[cfg(test)]
mod module_scope_tests {
    use super::*;
    use std::sync::Arc;

    fn leaf() -> Value {
        Value::Function(Box::new(FunctionValue::new(
            "leaf".to_string(),
            Vec::new(),
            FunctionBody::Statements(Arc::new(Vec::new())),
            Arc::new(Vec::new()),
        )))
    }

    fn wrapped(mut value: Value, layers: usize) -> Value {
        for _ in 0..layers {
            value = Value::list(vec![value]);
        }
        value
    }

    fn leaf_has_scope(value: &Value, layers: usize) -> bool {
        let mut cursor = value;
        for _ in 0..layers {
            cursor = match cursor.kind_ref() {
                Some(ValueKind::List(items)) => items
                    .iter()
                    .next()
                    .expect("the nested export should hold its child"),
                _ => panic!("expected a nested list, got {:?}", cursor.kind()),
            };
        }
        match cursor.kind_ref() {
            Some(ValueKind::Function(function)) => function.module_scope().is_some(),
            _ => panic!("expected the leaf function, got {:?}", cursor.kind()),
        }
    }

    #[test]
    fn edge_module_scope_attaches_beyond_128_containers_without_stack_growth() {
        let _serial = crate::value::cycle_test_lock();
        {
            let scope = Arc::new(CapturedScope::new());

            for layers in [128, 129, 513, 4096] {
                let attached = attach_module_scope(wrapped(leaf(), layers), &scope);
                assert!(
                    leaf_has_scope(&attached, layers),
                    "a function {layers} container layers deep must still receive the module scope"
                );
            }
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_clear_for_reuse_refuses_scope_with_weak_handle() {
        for empty in [false, true] {
            let mut scope = CapturedScope::new();
            if !empty {
                scope.insert("x".to_string(), Value::Number(1.0));
            }
            let weak = scope.downgrade();
            assert!(weak.is_live(), "the weak handle should see the live scope");
            assert!(
                !scope.clear_for_reuse(),
                "a scope with a live weak handle must not be cleared or pooled (empty={empty})"
            );
            if !empty {
                assert!(
                    scope.contains_key("x"),
                    "a refused clear must leave the scope's bindings untouched"
                );
            }
            drop(scope);
            assert!(
                !weak.is_live(),
                "once the last strong handle drops, the weak handle must be dead (empty={empty})"
            );
            assert!(
                weak.upgrade().is_none(),
                "a dead weak handle must not upgrade to a later scope's map (empty={empty})"
            );
        }
    }
}

#[cfg(test)]
mod cycle_registry_tests {
    use super::*;

    /// Serialises the tests in this module and the other cycle-collection
    /// tests in the crate.
    ///
    /// `#[test]` functions in one binary run in parallel, and the cycle
    /// candidate flag is process-wide while the pass counter is thread-local.
    /// Without this lock a test on another thread can set or consume the shared
    /// flag between a test's `take_cycle_candidates` and its measurement, so an
    /// "a pass did not run" assertion could see a pass (or the reverse). Every
    /// test that can touch the flag or run a collection holds this lock, and
    /// clears the flag while holding it.
    fn test_lock() -> super::CycleTestLock {
        super::cycle_test_lock()
    }

    /// The heap node behind a test value, for tests that observe strong/weak
    /// counts or drive the collector's registration directly.
    fn heap_arc(value: &Value) -> HeapRc<CycleCell> {
        value.heap_arc().expect("the test value has a heap node")
    }

    /// Strong count without temporarily adding the helper's own handle.
    fn heap_strong_count(value: &Value) -> usize {
        value
            .with_heap_arc(HeapRc::strong_count)
            .expect("the test value has a heap node")
    }

    /// Runs `run` while a child thread holds the collection lock, so a
    /// `try_collect_cycles_step` refusal comes from a genuinely foreign owner
    /// instead of same-thread `Mutex::try_lock` self-contention.
    fn with_foreign_collection_lock<R>(run: impl FnOnce() -> R) -> R {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _held = lock_cycle_collection();
            ready_tx
                .send(())
                .expect("the collection-lock holder should announce");
            release_rx.recv().expect("the holder should await release");
        });
        ready_rx
            .recv()
            .expect("the collection lock should be held by another thread");
        let result = run();
        release_tx
            .send(())
            .expect("the collection-lock holder should release");
        holder
            .join()
            .expect("the holder thread should exit cleanly");
        result
    }

    /// Moves a live sentinel root into the shared handoff queue and returns the
    /// sentinel with its heap address.
    ///
    /// The sentinel stays alive until the end of the test, so asserting its
    /// address is no longer buffered proves the shared queue was drained
    /// without inspecting a freed node's address.
    fn share_live_sentinel_root() -> (Value, usize) {
        let sentinel = Value::record(Fields::new());
        let address = sentinel.heap_address().expect("heap value");
        buffer_purple_root(&heap_arc(&sentinel));
        let private = with_thread_purple(std::mem::take).unwrap_or_default();
        flush_buffer_to_shared(private);
        (sentinel, address)
    }

    /// Whether either purple queue still holds this exact weak allocation.
    ///
    /// The weak handle keeps its header allocation alive after the payload
    /// drops, so pointer identity remains exact even for an intentionally dead
    /// root whose raw address might later be reused by a new node.
    fn purple_buffer_tracks_weak(target: &HeapWeak<CycleCell>) -> bool {
        let same =
            |(_, weak): &(usize, HeapWeak<CycleCell>)| std::ptr::eq(weak.as_ptr(), target.as_ptr());
        if with_thread_purple(|buffer| buffer.roots.iter().any(same)).unwrap_or(false) {
            return true;
        }
        lock_shared_purple_buffer().roots.iter().any(same)
    }

    #[test]
    fn edge_many_dead_candidates_do_not_grow_the_registry_without_bound() {
        let _serial = test_lock();
        // Exercise the registry's own compaction directly, so the assertion is
        // not disturbed by unrelated live values another test thread may have
        // registered in the process-wide registry.
        let mut registry = CycleNodes::new();
        for _ in 0..5_000 {
            let value = Value::record(Fields::new());
            registry.push(HeapRc::downgrade(&heap_arc(&value)));
            drop(value);
        }

        let dead = registry
            .entries()
            .filter(|weak| weak.strong_count() == 0)
            .count();
        assert!(
            dead <= CYCLE_INLINE_NODES * 2,
            "the registry kept {dead} dead handles after 5,000 dead records; it must compact the spill"
        );
    }

    /// Live weak handles registered for this thread, one address per entry.
    ///
    /// Repeated weak duplicates for the same live node show up as repeated
    /// addresses, which is what the dedup regression test pins.
    fn live_registry_addresses() -> Vec<usize> {
        with_thread_registry(|registry| {
            let mut addresses = Vec::new();
            if let Some(pending) = &registry.pending {
                if pending.strong_count() > 0 {
                    addresses.push(pending.as_ptr() as usize);
                }
            }
            if let Some(full) = &registry.full {
                let nodes = lock_cycle_registry(&full.nodes);
                for weak in nodes.entries() {
                    if weak.strong_count() > 0 {
                        addresses.push(weak.as_ptr() as usize);
                    }
                }
            }
            addresses
        })
        .unwrap_or_default()
    }

    #[test]
    fn edge_repeated_unique_mutations_keep_registry_and_purple_buffer_bounded() {
        let _serial = test_lock();
        {
            let _ = take_cycle_candidates();
            let _collection = lock_cycle_collection();
            collect_cycles_locked();
            let before = live_registry_addresses();

            let mut record =
                Value::record(Fields::from([("value".to_string(), Value::Number(0.0))]));
            let record_address = cycle_node_address(&record);
            for turn in 0..10_000 {
                assert!(record.set_field("value", Value::Number(turn as f64)));
            }
            let after_record = live_registry_addresses();
            assert_eq!(
                after_record
                    .iter()
                    .filter(|&&address| address == record_address)
                    .count(),
                1,
                "10,000 in-place writes to one record must register exactly one weak handle"
            );
            let mut unique = after_record.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(
                unique.len(),
                after_record.len(),
                "the thread registry must not contain duplicate live weak handles"
            );
            assert!(
                after_record.len() <= before.len() + 2,
                "repeated writes grew the live registry from {} to {}",
                before.len(),
                after_record.len()
            );
            assert!(
                purple_roots_buffered() <= 4,
                "repeated writes to one live node must not grow the purple buffer linearly, got {}",
                purple_roots_buffered()
            );

            let mut list = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
            let list_address = cycle_node_address(&list);
            for turn in 0..500 {
                list = list
                    .into_mapped(|value| match value.kind() {
                        ValueKind::Number(number) => {
                            Ok(Value::Number(number + f64::from(turn % 2)))
                        }
                        other => panic!("expected number, got {other:?}"),
                    })
                    .expect("unique list map succeeds");
            }
            let after_list = live_registry_addresses();
            assert_eq!(
                after_list
                    .iter()
                    .filter(|&&address| address == list_address)
                    .count(),
                1,
                "500 transforms of one list must register exactly one weak handle"
            );
            assert!(
                after_list.len() <= before.len() + 3,
                "repeated list transforms grew the live registry from {} to {}",
                before.len(),
                after_list.len()
            );
            assert!(
                purple_roots_buffered() <= 4,
                "repeated list transforms must not grow the purple buffer linearly, got {}",
                purple_roots_buffered()
            );
            let (_, mutations, _) = mutations_since(0);
            assert!(
                mutations.len() <= MUTATION_LOG_CAPACITY,
                "the mutation journal must stay bounded after large mutation loops"
            );
            drop(record);
            drop(list);
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_mutation_journal_waits_for_an_in_flight_writer_instead_of_truncating() {
        let _serial = test_lock();
        let base = graph_mutation_epoch();
        let seq = GRAPH_MUTATION_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
        let index = (seq as usize) & (MUTATION_LOG_CAPACITY - 1);
        let synthetic_address = 0x1234usize;
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            started_tx.send(()).expect("reader should announce start");
            let result = mutations_since(base);
            result_tx.send(result).expect("reader should report");
        });
        started_rx.recv().expect("reader should start");
        // Give the reader time to observe the reserved-but-unpublished slot
        // before the writer finishes publishing it.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            result_rx.try_recv().is_err(),
            "a reader must wait for an in-flight writer instead of reporting a truncated journal"
        );
        MUTATION_RING_ADDR[index].store(
            encode_mutation_address(Some(synthetic_address)),
            Ordering::Relaxed,
        );
        MUTATION_RING_SEQ[index].store(seq, Ordering::Release);
        let (truncated, entries, newest) = result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("reader should finish once the writer publishes");
        reader.join().expect("reader thread should not panic");
        assert!(
            !truncated,
            "an in-flight slot publication is not journal truncation"
        );
        assert_eq!(newest, seq);
        assert!(
            entries.iter().any(
                |(entry_seq, address)| *entry_seq == seq && *address == Some(synthetic_address)
            ),
            "the published in-flight entry must be returned to the sweep"
        );
    }

    #[test]
    fn edge_mutation_journal_returns_every_published_entry() {
        let _serial = test_lock();
        let base = graph_mutation_epoch();
        let first = 0xabc0usize;
        let second = 0xabc8usize;
        note_graph_mutation_at(Some(first));
        note_graph_mutation_at(Some(second));
        let (truncated, entries, newest) = mutations_since(base);
        assert!(
            !truncated,
            "a tiny burst of published mutations must not truncate the journal"
        );
        assert!(
            newest >= base + 2,
            "the newest generation must advance past the burst"
        );
        assert!(
            entries.iter().any(|(_, address)| *address == Some(first)),
            "the first published mutation must be returned"
        );
        assert!(
            entries.iter().any(|(_, address)| *address == Some(second)),
            "the second published mutation must be returned"
        );
    }

    #[test]
    fn edge_mutation_journal_reader_gives_up_after_bounded_spin() {
        let _serial = test_lock();
        let base = graph_mutation_epoch();
        let seq = GRAPH_MUTATION_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
        let index = (seq as usize) & (MUTATION_LOG_CAPACITY - 1);
        // Simulate a writer that reserved a generation and was then descheduled
        // before publishing its slot. The reader must stop spinning in bounded
        // time and conservatively report a truncated journal instead of
        // waiting on the stalled writer forever.
        MUTATION_RING_SEQ[index].store(0, Ordering::Release);
        let started = std::time::Instant::now();
        let (truncated, _entries, newest) = mutations_since(base);
        let elapsed = started.elapsed();
        // Publish the reserved slot after the measurement so later tests see a
        // consistent journal rather than a permanently missing generation.
        MUTATION_RING_ADDR[index].store(
            encode_mutation_address(Some(0xfeed_beef)),
            Ordering::Relaxed,
        );
        MUTATION_RING_SEQ[index].store(seq, Ordering::Release);
        assert!(
            truncated,
            "an unpublished reserved generation must report a truncated journal"
        );
        assert!(
            newest >= seq,
            "the newest generation must include the stalled reservation"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "the reader must give up its bounded spin promptly, took {elapsed:?}"
        );
    }

    #[test]
    fn edge_collection_reclaims_cycle_across_concurrent_unrelated_mutations() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let (cycle, watch) = raw_cycle_over_budget();
        buffer_purple_root(&heap_arc(&cycle));
        drop(cycle);
        let (sentinel, sentinel_address) = share_live_sentinel_root();

        let go = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let go = std::sync::Arc::clone(&go);
            let ready = std::sync::Arc::clone(&ready);
            std::thread::spawn(move || {
                ready.store(true, Ordering::SeqCst);
                while !go.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
                let mut writes = 0usize;
                while writes < 3_000 {
                    // Unrelated node addresses: they are not in the snapshot,
                    // so they may not invalidate the sweep.
                    note_graph_mutation_at(Some(0xfeed_0000 + (writes & 0xff)));
                    writes += 1;
                    std::thread::yield_now();
                }
                writes
            })
        };
        while !ready.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        go.store(true, Ordering::SeqCst);
        collect_cycles_locked();
        let writes = writer.join().expect("the writer thread should not panic");
        assert!(writes > 0, "the concurrent writer must have run");
        assert!(
            watch.upgrade().is_none(),
            "explicit collection must reclaim the cycle despite concurrent unrelated mutations"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the concurrent mutations must not leave the shared queue undrained"
        );
        drop(sentinel);
    }

    #[test]
    fn edge_construction_alone_does_not_initialize_the_cycle_registry() {
        let _serial = test_lock();
        // Use a fresh thread so no earlier test on this thread has already
        // promoted the registry. Constructing a record, list or object cannot
        // close a cycle, so it must not touch the collector's thread-local
        // path. A write registers its node and arms the pass, so the full
        // registry exists once the first write returns.
        let (after_scalars, after_construction, after_write) = std::thread::spawn(|| {
            let _number = Value::Number(1.0);
            let _text = Value::Text("scalar");
            let after_scalars = test_registry_created();
            let mut first = Value::list(vec![Value::Number(2.0)]);
            let record = Value::record(Fields::new());
            let after_construction = test_registry_created();
            assert!(first.append(Value::Number(3.0)));
            let after_write = test_registry_created();
            drop(record);
            drop(first);
            (after_scalars, after_construction, after_write)
        })
        .join()
        .expect("the probe thread should finish");

        assert!(
            !after_scalars,
            "constructing scalars must not create the cycle registry"
        );
        assert!(
            !after_construction,
            "constructing a list or record must not create the cycle registry"
        );
        assert!(
            after_write,
            "a write must register its node before the write returns"
        );
        collect_cycles_locked();
    }

    #[test]
    fn edge_promoting_thread_registry_does_not_block_on_collector_registry_lock() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let registries = lock_cycle_registries();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut record = Value::record(Fields::new());
            for turn in 0..16 {
                assert!(record.set_field("turn", Value::Number(turn as f64)));
            }
            let _ = sender.send(());
            record
        });
        let signalled = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .is_ok();
        drop(registries);
        drop(_collection);
        let record = worker.join().expect("the write thread should finish");
        assert!(
            signalled,
            "normal cycle-capable writes must not wait for a cross-thread registry mutex"
        );
        drop(record);
        let _collection = lock_cycle_collection();
        collect_cycles_locked();
    }

    #[test]
    fn edge_cycle_with_a_constructed_member_is_reclaimed() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();

        // The record is only constructed; the list is the only node that is
        // written. The cycle is list -> record (the write) and record -> list
        // (built at construction), so the record is a member the registry never
        // saw. Collection must reach it from the registered list instead of
        // treating the record's handle back as an outside reference.
        let list = Value::list(Vec::new());
        let record = Value::record({
            let mut fields = Fields::new();
            fields.insert("items".to_string(), list.clone());
            fields
        });
        let watch = Shared::downgrade(match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        });

        let mut list = list;
        assert!(list.append(record.clone()));
        assert!(
            has_cycle_candidates(),
            "the write must arm the end-of-run pass"
        );

        drop(record);
        drop(list);
        collect_cycles_locked();

        assert!(
            watch.upgrade().is_none(),
            "a cycle whose other member was only constructed must still be reclaimed"
        );
    }

    #[test]
    fn edge_acyclic_live_graph_does_not_force_end_of_run_collection() {
        let _serial = test_lock();
        // A run that only holds a large acyclic graph must not pay a full heap
        // scan. The graph is built before the measured call, so any candidate
        // left by another test on this thread is cleared first.
        let _ = take_cycle_candidates();
        let graph = Value::list((0..10_000).map(|n| Value::Number(n as f64)).collect());

        let before = collection_passes();
        let kept = collect_then(graph.clone());

        assert_eq!(
            collection_passes(),
            before,
            "an acyclic live graph must not trigger an end-of-run collection"
        );
        assert!(
            matches!(kept.kind(), ValueKind::List(items) if items.len() == 10_000),
            "the graph must survive the skipped collection unchanged"
        );
        drop(kept);
        drop(graph);
    }

    #[test]
    fn edge_releasing_a_shared_value_marks_a_cycle_candidate() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        let record = Value::record(Fields::new());
        let clone = record.clone();

        note_released_value(clone);
        assert!(
            has_cycle_candidates(),
            "releasing a still-shared cycle-capable value must enable the end-of-run pass"
        );

        let before = collection_passes();
        collect_then(());
        assert_eq!(
            collection_passes(),
            before + 1,
            "a pending candidate must make collect_then run the collector"
        );
        assert!(
            !has_cycle_candidates(),
            "collection must clear the candidate flag"
        );

        drop(record);
    }

    #[test]
    fn edge_cycle_closed_by_a_field_write_arms_the_end_of_run_pass() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();

        // Close a self-cycle through a real field write (`kind_mut`) rather
        // than the test-only raw-map escape hatch. The write installs a fresh
        // node and stores a handle to that same node in its own field, so the
        // cycle is closed on the node the write published.
        let mut record = Value::record(Fields::new());
        {
            let mut write = record.kind_mut();
            let node = heap_arc(write.value);
            match &mut *write {
                ValueKind::Record(fields) => {
                    Shared::make_mut(fields)
                        .insert("self".to_string(), Value::encode_heap_arc(node));
                }
                other => panic!("expected a record, got {other:?}"),
            }
        }
        let watch = HeapRc::downgrade(&heap_arc(&record));

        assert!(
            has_cycle_candidates(),
            "a cycle-capable field write must arm the end-of-run pass"
        );

        // Drop the only outside binding without `note_released_value`, as a
        // wholesale scope or global map teardown would, then collect. The write
        // above is the only thing that recorded the possible cycle, so this
        // fails before the write path marks a candidate.
        drop(record);
        collect_cycles_locked();

        assert!(
            watch.upgrade().is_none(),
            "a cycle closed by a write must be reclaimed even when no release note follows"
        );
    }

    /// Builds a closure whose `lru_cache` answer is a record that points back at
    /// the closure. Returns the function and a weak handle to the answer's field
    /// storage, so a test can observe whether the cycle was freed.
    fn cache_answer_cycle() -> (Value, crate::intrusive::SharedWeak<Fields>) {
        let mut answer = Value::record(Fields::new());
        let watch = Shared::downgrade(match answer.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", answer.kind()),
        });
        let function = Value::Function(Box::new(
            FunctionValue::new(
                "memo".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            )
            .with_cache(4),
        ));
        assert!(answer.set_field("function", function.clone()));
        if let ValueKind::Function(inner) = function.kind() {
            inner.remember(&[], answer.clone());
        } else {
            panic!("expected a function");
        }
        drop(answer);
        (function, watch)
    }

    #[test]
    fn edge_cache_frame_snapshot_deep_list_tears_down_iteratively() {
        let _serial = test_lock();
        {
            let _collection = lock_cycle_collection();
            let _ = take_cycle_candidates();

            let mut deep = Value::Nothing();
            for _ in 0..50_000 {
                deep = Value::list(vec![deep]);
            }
            let watch = HeapRc::downgrade(&heap_arc(&deep));
            let function = Value::Function(Box::new(
                FunctionValue::new(
                    "deep_memo".to_string(),
                    Vec::new(),
                    FunctionBody::Statements(Arc::new(Vec::new())),
                    Arc::new(Vec::new()),
                )
                .with_cache(4),
            ));
            let mut frame = CapturedScope::new();
            frame.insert("local".to_string(), deep);
            if let ValueKind::Function(inner) = function.kind() {
                inner.remember_with_frame(&[], Value::Number(1.0), frame);
            } else {
                panic!("expected a function");
            }

            drop(function);
            assert!(
                watch.upgrade().is_none(),
                "tearing a function down must release a deep list held only in a frame snapshot"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_cycle_through_cache_frame_snapshot_is_reclaimed() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();

        let function = Value::Function(Box::new(
            FunctionValue::new(
                "frame_cycle".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            )
            .with_cache(4),
        ));
        let mut record = Value::record(Fields::new());
        let watch = Shared::downgrade(match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        });
        assert!(record.set_field("function", function.clone()));
        let mut frame = CapturedScope::new();
        frame.insert("local".to_string(), record);
        if let ValueKind::Function(inner) = function.kind() {
            inner.remember_with_frame(&[], Value::Number(1.0), frame);
        } else {
            panic!("expected a function");
        }

        drop(function);
        collect_cycles_locked();
        assert!(
            watch.upgrade().is_none(),
            "a cycle closed through a frame snapshot must be visible to the collector"
        );
    }

    #[test]
    fn edge_handle_appearing_after_the_root_pass_is_not_cleared() {
        let _serial = test_lock();
        // Hold the collector lock across the build and both passes so no other
        // test's collector can reclaim the garbage node between them.
        let _collection = lock_cycle_collection();

        let function = Value::Function(Box::new(
            FunctionValue::new(
                "late_handle".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            )
            .with_cache(4),
        ));
        let watch = HeapRc::downgrade(&heap_arc(&function));

        // Close a one-node self cycle: the function's cache holds the function.
        if let ValueKind::Function(inner) = function.kind() {
            inner.remember(&[], function.clone());
        } else {
            panic!("expected a function");
        }

        // Ask the next pass to take a strong handle after the root pass, as a
        // clone that slipped in since the snapshot would.
        expect_late_handle(&heap_arc(&function));
        drop(function);

        // First pass: the node is garbage at the root test, but the late handle
        // appears before the write, so the re-check must leave it untouched.
        collect_cycles_locked();
        let node = Value::encode_heap_arc(
            watch
                .upgrade()
                .expect("the node must survive the pass that skipped it"),
        );
        let still_cached = match node.kind() {
            ValueKind::Function(inner) => inner.cached(&[]).is_some(),
            other => panic!("expected a function, got {other:?}"),
        };
        assert!(
            still_cached,
            "the re-check must not clear a node that gained a handle after the root pass"
        );
        drop(node);

        // Second pass with no late handle: the node is garbage again and the
        // re-check lets it be cleared and freed.
        collect_cycles_locked();
        assert!(
            watch.upgrade().is_none(),
            "the cycle must be reclaimed once no late handle remains"
        );
    }

    /// Writes a field through the map a record already owns.
    ///
    /// The language surface copies before writing, so this is the test-only
    /// escape hatch needed to form a cycle (or an incoming edge) on the node a
    /// clone still points at. Single-threaded, and the map is not borrowed
    /// across the call.
    fn force_insert_record(value: &Value, name: &str, item: Value) {
        let fields = match value.kind_ref() {
            Some(ValueKind::Record(fields)) => Shared::as_ptr(fields) as *mut Fields,
            _ => panic!("expected a record, got {:?}", value.kind()),
        };
        // SAFETY: the test is the only thread touching the record and the map is
        // not borrowed across the call.
        unsafe {
            (*fields).insert(name.to_string(), item);
        }
    }

    /// Removes a field through the map a record already owns, returning the
    /// removed value so a test can note its release the way a real write does.
    ///
    /// Single-threaded, and the map is not borrowed across the call.
    fn force_remove_record(value: &Value, name: &str) -> Option<Value> {
        let fields = match value.kind_ref() {
            Some(ValueKind::Record(fields)) => Shared::as_ptr(fields) as *mut Fields,
            _ => panic!("expected a record, got {:?}", value.kind()),
        };
        // SAFETY: the same single-threaded, unborrowed-map argument as
        // [`force_insert_record`].
        unsafe { (*fields).shift_remove(name) }
    }

    #[test]
    fn edge_late_handle_is_not_hidden_behind_an_earlier_cleared_edge() {
        let _serial = test_lock();
        // Hold the collector lock across the build and both passes so no other
        // test's collector can reclaim either node between them.
        let _collection = lock_cycle_collection();

        // M is registered first, so the clear pass visits it before N and
        // removes its incoming edge to N before N's re-check runs. That is the
        // shape where a stale snapshot count would hide a late handle.
        let m = Value::record(Fields::new());
        // Construction no longer registers, so register M explicitly. The order
        // matters: the collector must visit M before N.
        register_cycle_node(&heap_arc(&m));

        // N is built raw (no automatic registration) so it can be registered
        // after M. It carries a self-cycle so it stays garbage but alive
        // through the pass that skips it.
        let n = Value::encode_heap_arc(HeapRc::new(CycleCell::new(ValueKind::Record(
            Shared::new_typed(Fields::new(), TYPE_RECORD),
        ))));
        let n_watch = match n.kind_ref() {
            Some(ValueKind::Record(fields)) => Shared::downgrade(fields),
            _ => panic!("expected a record, got {:?}", n.kind()),
        };
        register_cycle_node(&heap_arc(&n));

        // M -> N is the incoming edge an earlier clear removes; N -> N keeps N
        // alive as garbage; M -> M keeps M in the snapshot until the pass
        // instead of freeing it by plain reference counting when `m` drops.
        force_insert_record(&m, "next", n.clone());
        force_insert_record(&n, "self", n.clone());
        force_insert_record(&m, "self", m.clone());

        // Ask the next pass to take a strong handle to N after the root pass,
        // as a clone appearing since the snapshot would.
        expect_late_handle(&heap_arc(&n));
        drop(n);
        drop(m);

        // First pass: clearing M lowers N's count, then the late handle raises
        // it back to the count measured at snapshot time. The stale comparison
        // would clear N while that handle is held; the live-edge accounting must
        // leave it untouched instead.
        collect_cycles_locked();
        let survivor_fields = n_watch.upgrade().expect(
            "a node with a late handle must survive even after an earlier garbage \
             node's edge to it was cleared",
        );
        assert!(
            survivor_fields.contains_key("self"),
            "the re-check must not clear a node that gained a handle after the root pass"
        );
        drop(survivor_fields);

        // Second pass with no late handle: N is garbage again and reclaimed.
        collect_cycles_locked();
        assert!(
            n_watch.upgrade().is_none(),
            "the cycle must be reclaimed once no late handle remains"
        );
    }

    #[test]
    fn edge_a_step_interleaved_with_a_release_note_cannot_strand_the_cycle() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        // A self-referencing record whose only outside handle is the one the
        // release note consumes. The armed hook runs a bounded step after the
        // release was noted but before the releasing scope drops its copy,
        // modeling a collector thread that interleaves at the worst moment.
        let record = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&record));
        force_insert_record(&record, "self", record.clone());

        RELEASE_STEP_HOOK.with(|armed| armed.set(true));
        note_released_optional(Some(record));
        assert!(
            !RELEASE_STEP_HOOK.with(|armed| armed.get()),
            "the armed release step must have run"
        );

        assert!(
            watch.upgrade().is_none(),
            "a bounded step interleaved with a release must not see the releasing handle as an outside root and strand the cycle"
        );
    }

    #[test]
    fn edge_releasing_the_only_handle_of_a_self_cycle_buffers_it() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let record = Value::record(Fields::new());
        let record_address = record.heap_address().expect("heap value");
        let watch = HeapRc::downgrade(&heap_arc(&record));
        force_insert_record(&record, "self", record.clone());
        assert_eq!(
            heap_strong_count(&record),
            2,
            "the record must hold only its own self-edge plus this handle"
        );

        note_released_value(record);

        assert!(
            has_cycle_candidates(),
            "releasing the only outside handle must arm the candidate flag"
        );
        assert!(
            buffered_purple_addresses().contains(&record_address),
            "the release must buffer the shared node as a purple root"
        );
        let report = collect_cycles_step();
        assert!(
            report.examined >= 1,
            "the bounded step must examine the buffered root"
        );
        assert!(
            watch.upgrade().is_none(),
            "one bounded step must reclaim the released self-cycle"
        );
    }

    #[test]
    fn edge_a_busy_collector_refuses_a_bounded_step_while_a_release_is_pending() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();
        let _collection = lock_cycle_collection();

        let result = try_collect_cycles_step();
        assert!(
            result.is_err(),
            "a bounded step must refuse instead of blocking while another collector holds the lock"
        );
        assert_eq!(result.err(), Some(CycleSweepError::Busy));
    }

    #[test]
    fn edge_cycle_released_on_another_thread_is_collected_by_this_threads_run_end() {
        let _serial = test_lock();
        let (function, watch) = cache_answer_cycle();
        // `remember` marked the build as a candidate; clear it so the only mark
        // this test relies on is the one the releasing thread makes.
        let _ = take_cycle_candidates();

        let releasing = std::thread::spawn(move || {
            enable_purple_handoff_for_thread();
            note_released_value(function);
        });
        releasing
            .join()
            .expect("the releasing thread should finish");

        // Nothing on this thread marked a candidate. The end-of-run pass must
        // still observe the release the other thread recorded.
        collect_then(());
        assert!(
            watch.upgrade().is_none(),
            "a cycle whose last handle dropped on another thread must be reclaimed by this thread's end-of-run pass"
        );
    }

    #[test]
    fn edge_a_candidate_consumed_by_another_thread_still_arms_this_threads_pass() {
        let _serial = test_lock();
        let (function, watch) = cache_answer_cycle();
        let _ = take_cycle_candidates();

        // This thread releases a handle into the cycle, which arms the pass this
        // thread will run at its own run end.
        note_released_value(function.clone());

        // A collector on another thread consumes the process-wide candidate
        // flag and runs a full pass. This thread still holds the value, so that
        // pass must leave the cycle live; the arming recorded here has to
        // survive the consumption, or this thread's own run end never collects.
        let held = function.clone();
        std::thread::spawn(move || {
            collect_then(());
            drop(held);
        })
        .join()
        .expect("the collecting thread should finish");

        let before = collection_passes();
        drop(function);
        collect_then(());

        assert_eq!(
            collection_passes(),
            before + 1,
            "a release on this thread must arm this thread's own end-of-run pass, even after another thread consumed the shared candidate"
        );
        assert!(
            watch.upgrade().is_none(),
            "the cycle this thread released must be reclaimed by its own end-of-run pass"
        );
    }

    #[test]
    fn edge_a_thread_candidate_is_consumed_by_its_own_collection() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        let record = Value::record(Fields::new());
        note_released_value(record.clone());
        assert!(
            has_thread_cycle_candidate(),
            "releasing a cycle-capable value must arm this thread's pass"
        );

        collect_then(());
        assert!(
            !has_thread_cycle_candidate(),
            "this thread's collection must clear the mark it consumed"
        );
        drop(record);
    }

    #[test]
    fn edge_another_threads_collection_does_not_clear_this_threads_candidate() {
        let _serial = test_lock();
        {
            let _ = take_cycle_candidates();
            let record = Value::record(Fields::new());
            note_released_value(record.clone());
            assert!(has_thread_cycle_candidate());

            std::thread::spawn(|| {
                let _ = take_cycle_candidates();
            })
            .join()
            .expect("the other thread should finish");

            assert!(
                has_thread_cycle_candidate(),
                "another thread taking the shared flag must not clear this thread's own mark"
            );
            let _ = take_cycle_candidates();
            drop(record);
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_end_of_run_drain_finishes_roots_deferred_by_a_cadence_step() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();

        // More self-cycles than one bounded step examines, so the step must
        // leave roots buffered rather than finish the work.
        let cycles = PURPLE_SWEEP_BUDGET + 8;
        let mut watches = Vec::with_capacity(cycles);
        {
            let _collection = lock_cycle_collection();
            for _ in 0..cycles {
                let mut record = Value::record(Fields::new());
                {
                    let mut write = record.kind_mut();
                    let node = heap_arc(write.value);
                    match &mut *write {
                        ValueKind::Record(fields) => {
                            Shared::make_mut(fields)
                                .insert("self".to_string(), Value::encode_heap_arc(node));
                        }
                        other => panic!("expected a record, got {other:?}"),
                    }
                }
                watches.push(HeapRc::downgrade(&heap_arc(&record)));
                drop(record);
            }
            assert!(
                thread_purple_roots_buffered() > PURPLE_SWEEP_BUDGET,
                "the test must buffer more roots than a single step examines"
            );

            // Mimic the mid-run cadence: consume the flag and run one bounded step.
            let _ = take_cycle_candidates();
            let report = collect_cycles_step_locked();
            assert!(
                report.examined > 0 && report.examined <= PURPLE_SWEEP_BUDGET,
                "the cadence step must examine between one and its candidate budget of roots"
            );
            assert!(
                report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
                "the cadence step must stay inside its node budget"
            );
            assert!(
                report.deferred > 0,
                "the cadence step must leave the rest of the roots deferred"
            );
            assert!(
                has_cycle_candidates(),
                "a step that deferred roots must re-arm the candidate flag"
            );
            assert!(
                watches.iter().any(|watch| watch.upgrade().is_some()),
                "one bounded step must leave the deferred cycles alive"
            );
        }

        // Place a live sentinel in the shared handoff queue so its stable
        // address proves the drain consumed the queue without depending on a
        // freed node's address.
        let (sentinel, sentinel_address) = share_live_sentinel_root();
        // Clear the flag so the end-of-run drain has to run from the deferred
        // roots themselves, not merely from a re-armed flag. The cadence guard
        // is released first: `collect_then` takes the collection lock itself.
        let _ = take_cycle_candidates();
        collect_then(());

        assert!(
            watches.iter().all(|watch| watch.upgrade().is_none()),
            "the end-of-run drain must reclaim every root a cadence step deferred"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the end-of-run drain must not leave the shared handoff queue occupied"
        );
        drop(sentinel);
    }

    #[test]
    fn edge_leftover_purple_roots_on_another_thread_do_not_force_an_acyclic_run_to_collect() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        // Another thread buffers a live purple root and leaves it behind with
        // no candidate flag armed for this thread.
        let keep_alive = Value::record(Fields::new());
        let keep_alive_address = keep_alive.heap_address().expect("heap value");
        let clone = keep_alive.clone();
        let kept = std::thread::spawn(move || {
            enable_purple_handoff_for_thread();
            buffer_purple_root(&heap_arc(&clone));
            let _ = take_cycle_candidates();
            clone
        })
        .join()
        .expect("the buffering thread should finish");
        assert!(
            buffered_purple_addresses().contains(&keep_alive_address),
            "the other thread must leave a buffered root behind"
        );
        assert!(
            !has_deferred_purple_work(),
            "this thread deferred nothing, so it owes no end-of-run drain"
        );

        let graph = Value::list((0..100).map(|n| Value::Number(n as f64)).collect());
        let before = collection_passes();
        let kept_graph = collect_then(graph.clone());
        assert_eq!(
            collection_passes(),
            before,
            "another thread's leftover purple root must not force this thread's acyclic run to collect"
        );
        assert!(
            matches!(kept_graph.kind(), ValueKind::List(items) if items.len() == 100),
            "the acyclic graph must survive unchanged"
        );

        drop(kept_graph);
        drop(graph);
        drop(kept);
        collect_cycles_locked();
        assert!(
            !buffered_purple_addresses().contains(&keep_alive_address),
            "the drain must consume the other thread's leftover buffered root"
        );
        drop(keep_alive);
    }

    #[test]
    fn edge_other_threads_complete_collection_discharges_deferred_purple_work() {
        let _serial = test_lock();
        enable_purple_handoff_for_thread();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        // This thread runs a bounded step that leaves roots deferred, so it
        // owes an end-of-run drain.
        let cycles = PURPLE_SWEEP_BUDGET + 4;
        let mut watches = Vec::with_capacity(cycles);
        for _ in 0..cycles {
            let record = Value::record(Fields::new());
            force_insert_record(&record, "self", record.clone());
            record.register_cycle_candidate();
            watches.push(HeapRc::downgrade(&heap_arc(&record)));
            drop(record);
        }
        let _ = take_cycle_candidates();
        let report = collect_cycles_step_locked();
        assert!(
            report.deferred > 0,
            "the bounded step must leave roots deferred"
        );
        assert!(
            has_deferred_purple_work(),
            "a step that left work behind must record this thread's drain obligation"
        );

        // Place a live sentinel in the shared handoff queue so its stable
        // address proves the other thread's collection drained the queue
        // without depending on a freed node's address.
        let (sentinel, sentinel_address) = share_live_sentinel_root();
        // Another thread completes a full collection, reclaiming the deferred
        // roots and discharging this thread's obligation.
        std::thread::spawn(|| {
            collect_cycles();
        })
        .join()
        .expect("the draining thread should finish");
        assert!(
            !has_deferred_purple_work(),
            "a complete collection on another thread must discharge this thread's obligation"
        );
        assert!(
            watches.iter().all(|watch| watch.upgrade().is_none()),
            "the other thread's full collection must reclaim every deferred cycle"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the other thread's full collection must drain the shared handoff queue"
        );
        drop(sentinel);

        let before = collection_passes();
        collect_then(());
        assert_eq!(
            collection_passes(),
            before,
            "a discharged obligation must not force a second collection at end of run"
        );
    }

    #[test]
    fn edge_busy_step_preserves_deferred_obligation_until_end_of_run() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let cycles = PURPLE_SWEEP_BUDGET + 4;
        let mut watches = Vec::with_capacity(cycles);
        for _ in 0..cycles {
            let record = Value::record(Fields::new());
            force_insert_record(&record, "self", record.clone());
            record.register_cycle_candidate();
            watches.push(HeapRc::downgrade(&heap_arc(&record)));
            drop(record);
        }
        let _ = take_cycle_candidates();
        let report = collect_cycles_step_locked();
        assert!(
            report.deferred > 0,
            "the bounded step must leave roots deferred"
        );

        let refused = with_foreign_collection_lock(try_collect_cycles_step);
        assert!(
            refused.is_err(),
            "a bounded step must refuse while another thread holds the collection lock"
        );
        assert_eq!(
            refused.unwrap_err(),
            CycleSweepError::Busy,
            "the refusal must name the busy collector"
        );
        assert!(
            has_deferred_purple_work(),
            "a refused step must not discharge this thread's deferred obligation"
        );
        assert!(
            watches.iter().any(|watch| watch.upgrade().is_some()),
            "a refused step must leave the deferred cycles alive"
        );

        let (sentinel, sentinel_address) = share_live_sentinel_root();
        let _ = take_cycle_candidates();
        collect_then(());
        assert!(
            watches.iter().all(|watch| watch.upgrade().is_none()),
            "the end-of-run drain must still reclaim every deferred cycle"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the end-of-run drain must drain the shared handoff queue"
        );
        drop(sentinel);
    }

    #[test]
    fn edge_unshared_container_release_buffers_its_shared_cycle_child() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();

        // Build a self-cycle through the raw-map escape hatch so the watch is on
        // the node itself, not on a field map that a copy-on-write would replace.
        let inner = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&inner));
        force_insert_record(&inner, "self", inner.clone());
        inner.register_cycle_candidate();

        // Drain buffered roots while the cycle is still held by the binding, so
        // the cycle has to be reached through the outer container's dying child
        // edge instead of a leftover candidate.
        collect_cycles();
        assert!(
            watch.upgrade().is_some(),
            "the cycle held by the binding must survive the drain"
        );
        assert!(
            !purple_buffer_tracks_weak(&watch),
            "the drain must consume the buffered root"
        );

        // Put the cycle inside an unshared container and release that container.
        // Its own reference count is one, so note_released_value cannot buffer
        // it (the weak handle would die); the node's drop hook must buffer the
        // shared child that outlives it instead of arming a full-heap backstop.
        let outer = Value::record({
            let mut fields = Fields::new();
            fields.insert("inner".to_string(), inner);
            fields
        });
        assert_eq!(
            heap_strong_count(&outer),
            1,
            "the outer container must be unshared"
        );
        let before = full_registry_sweeps();
        note_released_value(outer);
        assert!(
            has_cycle_candidates(),
            "releasing the unshared container must arm the candidate flag"
        );
        assert!(
            !cycle_backstop_pending(),
            "an ordinary unshared release must not arm the full-registry backstop"
        );
        assert!(
            watch.upgrade().is_some(),
            "plain drop leaves the cycle alive because it owns its own last handles"
        );
        assert!(
            purple_buffer_tracks_weak(&watch),
            "the dying container must buffer its shared child edge"
        );

        // One mid-run cadence tick must reclaim the cycle from that buffered
        // child instead of waiting for the run to return. A live sentinel in
        // the same handoff proves the step drained the queue without checking
        // the freed cycle's address.
        let (sentinel, sentinel_address) = share_live_sentinel_root();
        collect_then_step(());

        assert!(
            watch.upgrade().is_none(),
            "a cadence step must reclaim the cycle from the buffered child root"
        );
        assert_eq!(
            full_registry_sweeps(),
            before,
            "reclaiming the buffered child must stay a bounded step, not a full sweep"
        );
        assert!(
            !cycle_backstop_pending(),
            "the backstop flag must stay clear after a bounded step"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the cadence step must drain the buffered roots"
        );
        drop(sentinel);
    }

    #[test]
    fn edge_plain_record_writes_do_not_force_registry_sweeps() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();
        let before = full_registry_sweeps();

        // Every field write installs and buffers a fresh node while the previous
        // node dies. Dead roots must not pile up to the cap and turn a plain
        // record loop into full registry sweeps.
        let mut record = Value::record(Fields::new());
        for turn in 0..(PURPLE_BUFFER_CAPACITY + 32) {
            assert!(record.set_field("turn", Value::Number(turn as f64)));
        }
        let buffered_roots = with_thread_purple(|buffer| buffer.roots.len()).unwrap_or(0);
        assert!(
            buffered_roots < PURPLE_BUFFER_CAPACITY,
            "dead roots from earlier writes must not fill the buffer to its cap, got {}",
            buffered_roots
        );
        assert!(
            !cycle_backstop_pending(),
            "ordinary record writes must not overflow the purple buffer"
        );
        collect_then_step(());
        assert_eq!(
            full_registry_sweeps(),
            before,
            "a live record's buffered write must not force a registry sweep"
        );

        // Releasing a plain unshared record from a binding is equally ordinary:
        // the cadence tick may consume the candidate, but it must stay bounded.
        for _ in 0..crate::value::CYCLE_COLLECTION_INTERVAL {
            let released = Value::record(Fields::new());
            note_released_value(released);
            collect_then_step(());
            assert!(
                !cycle_backstop_pending(),
                "an unshared acyclic release must not arm the backstop"
            );
        }
        assert_eq!(
            full_registry_sweeps(),
            before,
            "ordinary unshared releases must not force registry sweeps"
        );
        drop(record);
    }

    #[test]
    fn edge_explicit_collection_clears_overflow_backstop() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        // Fill the buffer with live roots until the cap overflows and arms the
        // backstop, as a burst of writes would.
        let mut nodes = Vec::with_capacity(PURPLE_BUFFER_CAPACITY);
        with_thread_purple(|buffer| {
            for _ in 0..PURPLE_BUFFER_CAPACITY {
                let node = Value::record(Fields::new());
                let address = node.heap_address().expect("heap value");
                buffer.push(address, HeapRc::downgrade(&heap_arc(&node)));
                nodes.push(node);
            }
        })
        .expect("the test thread has a purple buffer");
        let node_addresses: Vec<usize> = nodes
            .iter()
            .map(|node| node.heap_address().expect("heap value"))
            .collect();
        assert!(
            cycle_backstop_pending(),
            "overflowing the cap must arm the registry backstop"
        );

        collect_cycles_locked();
        assert!(
            !cycle_backstop_pending(),
            "a complete drain and registry sweep must clear the overflow flag"
        );
        let buffered = buffered_purple_addresses();
        assert!(
            node_addresses
                .iter()
                .all(|address| !buffered.contains(address)),
            "the explicit collection must consume the overflowed buffer's roots"
        );
        drop(nodes);
    }

    /// Fills the purple buffer past its cap so a push overflows and arms the
    /// registry backstop, returning the live nodes that keep it non-empty.
    ///
    /// The caller must start from an empty buffer.
    fn overflow_purple_buffer() -> Vec<Value> {
        let mut nodes = Vec::with_capacity(PURPLE_BUFFER_CAPACITY);
        with_thread_purple(|buffer| {
            for _ in 0..PURPLE_BUFFER_CAPACITY {
                let node = Value::record(Fields::new());
                let address = node.heap_address().expect("heap value");
                buffer.push(address, HeapRc::downgrade(&heap_arc(&node)));
                nodes.push(node);
            }
        })
        .expect("the test thread has a purple buffer");
        nodes
    }

    /// Builds and drops a registered self-cycle without noting the release, so
    /// only the registry backstop can see it once its write-buffered root is
    /// drained. Returns the handle that observes whether its storage is freed.
    fn unbuffered_orphan_cycle() -> HeapWeak<CycleCell> {
        let mut orphan = Value::record(Fields::new());
        {
            let mut write = orphan.kind_mut();
            let node = heap_arc(write.value);
            match &mut *write {
                ValueKind::Record(fields) => {
                    Shared::make_mut(fields)
                        .insert("self".to_string(), Value::encode_heap_arc(node));
                }
                other => panic!("expected a record, got {other:?}"),
            }
        }
        let watch = HeapRc::downgrade(&heap_arc(&orphan));
        let orphan_address = orphan.heap_address().expect("heap value");
        // Drain the write-buffered root while the binding still holds the
        // cycle; the plain drop below then releases it with no candidate note.
        collect_cycles_locked();
        assert!(
            !buffered_purple_addresses().contains(&orphan_address),
            "the drain must consume the orphan's write-buffered root"
        );
        drop(orphan);
        assert!(
            watch.upgrade().is_some(),
            "the self-cycle stays allocated until a sweep breaks it"
        );
        watch
    }

    #[test]
    fn edge_cadence_step_runs_registry_backstop_on_buffer_overflow() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let orphan_watch = unbuffered_orphan_cycle();
        let nodes = overflow_purple_buffer();
        assert!(
            cycle_backstop_pending(),
            "overflowing the cap must arm the registry backstop"
        );

        let before = full_registry_sweeps();
        let report = collect_cycles_step_locked();

        assert!(
            report.registry_sweep,
            "a cadence step that sees the overflow must report the registry backstop"
        );
        assert_eq!(
            full_registry_sweeps(),
            before + 1,
            "a buffer overflow must run the registry backstop in the same cadence tick"
        );
        assert!(
            orphan_watch.upgrade().is_none(),
            "the backstop the cadence step ran must reclaim a cycle the buffer cannot see"
        );
        assert!(
            !cycle_backstop_pending(),
            "consuming the overflow and running the backstop must leave the flag clear"
        );
        assert!(
            report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
            "the overflowing cadence tick must still bound its bounded step"
        );

        collect_cycles_locked();
        drop(nodes);
    }

    #[test]
    fn edge_overflow_raised_during_the_backstop_survives_for_the_next_step() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let nodes = overflow_purple_buffer();
        assert!(cycle_backstop_pending());

        // Model a push on another thread overflowing the buffer after the
        // backstop took its registry snapshot: its dropped roots are not in
        // that sweep's snapshot, so the next tick still owes them a backstop.
        OVERFLOW_DURING_SWEEP.with(|armed| armed.set(true));
        let before = full_registry_sweeps();
        let first = collect_cycles_step_locked();
        assert!(first.registry_sweep, "the first step must run the backstop");
        assert_eq!(full_registry_sweeps(), before + 1);
        assert!(
            cycle_backstop_pending(),
            "an overflow raised while the backstop ran must not be silently consumed"
        );
        assert!(
            has_cycle_candidates(),
            "a still-pending backstop must re-arm the next cadence tick"
        );

        let second = collect_cycles_step_locked();
        assert!(
            second.registry_sweep,
            "the next step must run the backstop the late overflow asked for"
        );
        assert_eq!(
            full_registry_sweeps(),
            before + 2,
            "the late overflow must produce exactly one more backstop"
        );
        assert!(!cycle_backstop_pending());

        collect_cycles_locked();
        drop(nodes);
    }

    #[test]
    fn edge_explicit_collection_sweeps_registry_even_with_live_candidates() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();

        // One live node stays buffered so the candidate set is non-empty, and a
        // registered self-cycle loses its binding without any
        // `note_released_value` call.
        let live = Value::record(Fields::new());
        let live_address = live.heap_address().expect("heap value");
        let mut orphan = Value::record(Fields::new());
        {
            let mut write = orphan.kind_mut();
            let node = heap_arc(write.value);
            match &mut *write {
                ValueKind::Record(fields) => {
                    Shared::make_mut(fields)
                        .insert("self".to_string(), Value::encode_heap_arc(node));
                }
                other => panic!("expected a record, got {other:?}"),
            }
        }
        let orphan_watch = HeapRc::downgrade(&heap_arc(&orphan));

        // Drain the write-buffered roots while both bindings still hold the
        // cycles, then buffer only the live one so the candidate set is
        // non-empty when the orphan is released.
        collect_cycles_locked();
        assert!(
            !buffered_purple_addresses().contains(&live_address),
            "the drain must consume any write-buffered root before the test buffers the live one"
        );
        live.register_cycle_candidate();
        assert!(
            buffered_purple_addresses().contains(&live_address),
            "registering the live candidate must buffer its root"
        );

        drop(orphan);
        assert!(
            orphan_watch.upgrade().is_some(),
            "the orphaned self-cycle stays allocated until a collection breaks it"
        );

        let before = full_registry_sweeps();
        collect_cycles_locked();
        assert_eq!(
            full_registry_sweeps(),
            before + 1,
            "explicit collection must always run the registry sweep"
        );
        assert!(
            orphan_watch.upgrade().is_none(),
            "a cycle released without a candidate note must still be reclaimed"
        );
        drop(live);
    }

    #[test]
    fn edge_a_busy_collector_refuses_a_bounded_step() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();

        let held = lock_cycle_collection();
        let refused = try_collect_cycles_step();
        assert!(
            refused.as_ref().is_err(),
            "a step must report a failure instead of blocking while another collector runs"
        );
        assert_eq!(
            refused.err(),
            Some(CycleSweepError::Busy),
            "the refusal must name the busy collector rather than a generic error"
        );
        drop(held);

        assert!(
            try_collect_cycles_step().is_ok(),
            "the step must run once the collector lock is free"
        );
        collect_cycles();
    }

    #[test]
    fn edge_reused_address_is_buffered_after_stale_root_dies() {
        let _serial = test_lock();
        let dead = Value::record(Fields::new());
        let address = dead.heap_address().expect("heap value");
        let dead_weak = HeapRc::downgrade(&heap_arc(&dead));
        drop(dead);
        assert!(
            dead_weak.upgrade().is_none(),
            "the node occupying the address must have been freed"
        );

        let live = Value::record(Fields::new());
        let live_weak = HeapRc::downgrade(&heap_arc(&live));

        let mut buffer = PurpleBuffer::default();
        buffer.push(address, dead_weak);
        buffer.push(address, live_weak);
        assert_eq!(
            buffer.roots.len(),
            2,
            "a dead root at an address must not suppress a new root at the same address"
        );
        let mapped = buffer
            .addresses
            .get(&address)
            .expect("the reused address must stay reserved for the live node");
        assert!(
            mapped.strong_count() > 0,
            "the reservation must point at the live node, not the dead root"
        );

        // Popping the stale dead entry must not erase the live node's reservation.
        let (stale_address, stale) = buffer
            .roots
            .pop_front()
            .expect("the dead root was buffered");
        buffer.forget_address(stale_address, &stale);
        assert!(
            buffer.addresses.contains_key(&address),
            "forgetting the stale root must leave the newer live reservation in place"
        );

        // Popping the live entry releases the reservation.
        let (live_address, current) = buffer
            .roots
            .pop_front()
            .expect("the live root was buffered");
        buffer.forget_address(live_address, &current);
        assert!(
            !buffer.addresses.contains_key(&address),
            "popping the live root must release its address reservation"
        );
        assert!(
            buffer.roots.is_empty(),
            "both buffered roots must have been consumed"
        );
        drop(live);
    }

    #[test]
    #[should_panic(expected = "cycle storage is gone")]
    fn edge_collected_cache_cycle_cannot_be_revived() {
        let _serial = test_lock();
        let function = Value::Function(Box::new(
            FunctionValue::new(
                "memo".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            )
            .with_cache(4),
        ));
        let watch = HeapRc::downgrade(&heap_arc(&function));

        let answer = Value::list(vec![function.clone(), Value::Number(1.0)]);
        if let ValueKind::Function(inner) = function.kind() {
            inner.remember(&[], answer.clone());
        } else {
            panic!("expected a function");
        }
        drop(answer);
        drop(function);

        collect_cycles();

        let _revived = watch.upgrade().expect("cycle storage is gone");
    }

    #[test]
    fn edge_mutation_while_parked_restarts_the_sweep_instead_of_clearing_a_reachable_node() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();

        // B -> P -> B, a two-node garbage component. B expands first, so it is
        // the first node a stale clear pass would visit.
        let b = Value::record(Fields::new());
        let p = Value::record(Fields::new());
        force_insert_record(&b, "next", p.clone());
        force_insert_record(&p, "next", b.clone());
        let b_watch = HeapRc::downgrade(&heap_arc(&b));
        let p_watch = HeapRc::downgrade(&heap_arc(&p));
        let b_seed = b_watch.upgrade().expect("B is alive");
        drop(b);
        drop(p);

        let mut sweep = PendingSweep::new(vec![b_seed]);
        loop {
            let (done, _) = sweep.advance(1);
            assert!(
                !done,
                "the snapshot and liveness phases must not finish the sweep yet"
            );
            if sweep.phase == SweepPhase::ExternalEdges {
                break;
            }
        }

        // Program code ran between the bounded steps: the internal P -> B edge
        // is gone and B now has an outside handle held by a live record, so
        // B's strong count is unchanged although its outside reference count
        // went from zero to one. The parked snapshot still expects P's edge.
        let p_value = Value::encode_heap_arc(p_watch.upgrade().expect("P is alive"));
        let removed = force_remove_record(&p_value, "next");
        assert!(
            removed.is_some(),
            "the test must remove the internal edge into B"
        );
        note_released_optional(removed);

        let b_value = Value::encode_heap_arc(b_watch.upgrade().expect("B is alive"));
        let mut keeper = Value::record(Fields::new());
        assert!(
            keeper.set_field("b", b_value),
            "the live keeper must take an outside handle to B"
        );
        drop(p_value);

        // Resuming with a fresh epoch must re-snapshot instead of trusting the
        // stale counts, so B's edge survives the clear pass.
        let mut finished = false;
        let mut steps = 0;
        while !finished {
            let (done, visited) = sweep.advance(64);
            assert!(
                visited > 0,
                "a resumed sweep must make progress towards completion"
            );
            finished = done;
            steps += 1;
            assert!(
                steps < 32,
                "a two-node component must finish in a bounded number of steps"
            );
        }

        let keeper_fields = match keeper.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", keeper.kind()),
        };
        let reachable = keeper_fields
            .get("b")
            .expect("the live keeper must still point at B");
        match reachable.kind_ref() {
            Some(ValueKind::Record(fields)) => assert!(
                fields.contains_key("next"),
                "a node reachable from a live root must keep its edges even when the \
                 sweep's snapshot predates the external handle"
            ),
            _ => panic!("expected a record, got {:?}", reachable.kind()),
        }
        assert!(
            p_watch.upgrade().is_some(),
            "P stays reachable through the live B node and must not be wiped either"
        );

        // Releasing the keeper makes the component garbage again; once the
        // sweep's own snapshot handles are released it is reclaimable.
        drop(sweep);
        drop(keeper);
        collect_cycles_locked();
        assert!(
            b_watch.upgrade().is_none() && p_watch.upgrade().is_none(),
            "the component must be reclaimable once its live root is gone"
        );
    }

    #[test]
    fn edge_overflow_backstop_reclaims_a_parked_component_in_the_same_tick() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        // A cycle larger than one bounded step's node budget so the first step
        // parks a component sweep in `PENDING_SWEEP`. The sweep's snapshot
        // handles keep the whole component alive while it is parked.
        let depth = PURPLE_SWEEP_NODE_BUDGET;
        let mut root = Value::record(Fields::new());
        let bottom_watch = match root.kind_ref() {
            Some(ValueKind::Record(fields)) => Shared::downgrade(fields),
            _ => panic!("expected a record, got {:?}", root.kind()),
        };
        let bottom = root.clone();
        for _ in 0..depth {
            let mut parent = Value::record(Fields::new());
            assert!(parent.set_field("next", root));
            root = parent;
        }
        force_insert_record(&bottom, "next", root.clone());
        root.register_cycle_candidate();
        drop(bottom);
        drop(root);

        let first = collect_cycles_step_locked();
        assert!(
            first.sweep_pending && sweep_pending(),
            "the large cycle must leave a parked sweep in PENDING_SWEEP"
        );
        assert!(
            bottom_watch.upgrade().is_some(),
            "the parked sweep must be holding the component alive"
        );

        // Overflow the purple buffer so the next cadence tick runs the
        // registry backstop while the sweep is still parked.
        let nodes = overflow_purple_buffer();
        assert!(cycle_backstop_pending());
        assert!(
            sweep_pending(),
            "filling the buffer must not disturb the parked sweep"
        );

        let backstop = collect_cycles_step_locked();
        assert!(
            backstop.registry_sweep,
            "the overflowing step must run the registry backstop"
        );
        assert!(
            !backstop.sweep_pending && !sweep_pending(),
            "the backstop must discard the parked sweep it supersedes"
        );
        assert!(
            bottom_watch.upgrade().is_none(),
            "the overflow backstop must reclaim the parked component in the same tick, \
             not treat the parked sweep's snapshot handles as outside roots"
        );
        assert!(
            !cycle_backstop_pending(),
            "consuming the overflow must leave the flag clear"
        );

        drop(nodes);
        collect_cycles_locked();
    }
    /// Builds a cycle with `depth + 1` records, larger than one bounded step's
    /// node budget, and returns its top and a handle watching the bottom cell.
    fn bounded_overflow_cycle(depth: usize) -> (Value, HeapWeak<CycleCell>) {
        let mut root = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&root));
        let bottom = root.clone();
        for _ in 0..depth {
            let mut parent = Value::record(Fields::new());
            assert!(parent.set_field("next", root));
            root = parent;
        }
        force_insert_record(&bottom, "next", root.clone());
        bottom.register_cycle_candidate();
        (root, watch)
    }

    #[test]
    fn edge_large_cycle_is_reclaimed_mid_run_while_unrelated_records_are_written() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let depth = PURPLE_SWEEP_NODE_BUDGET + 64;
        let (top, watch) = bounded_overflow_cycle(depth);
        let cycle_address = watch.as_ptr() as *const () as usize;
        assert!(
            watch.upgrade().is_some(),
            "the closing edge must keep the large cycle alive"
        );
        assert!(
            buffered_purple_addresses().contains(&cycle_address),
            "the cycle's root must be buffered before the drain"
        );
        drop(top);

        let mut steps = 0usize;
        while watch.upgrade().is_some() {
            // An unrelated record write between every pair of bounded steps.
            // It touches only its own fresh node, so the parked sweep keeps
            // its expansion and verification progress instead of restarting.
            let mut scratch = Value::record(Fields::new());
            assert!(scratch.set_field("turn", Value::Number(steps as f64)));
            drop(scratch);

            let report = collect_cycles_step();
            assert!(
                report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
                "a carried sweep must stay inside its node budget, visited {}",
                report.nodes_visited
            );
            steps += 1;
            assert!(
                steps < 64,
                "a {depth}-node cycle with unrelated writes must be reclaimed in bounded steps"
            );
        }
        assert!(
            steps > 1,
            "a cycle larger than the node budget must need more than one bounded step"
        );
        let (sentinel, sentinel_address) = share_live_sentinel_root();
        collect_cycles();
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the final drain must consume the buffered roots"
        );
        drop(sentinel);
    }

    /// Builds a cycle larger than one bounded step's node budget without
    /// registering any intermediate node, so only the root the caller buffers
    /// is in the purple buffer. Returns `bottom` (whose cell is the cycle's
    /// observation point) and a weak handle to it.
    fn raw_cycle_over_budget() -> (Value, HeapWeak<CycleCell>) {
        let mut root = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&root));
        let bottom = root.clone();
        for _ in 0..(PURPLE_SWEEP_NODE_BUDGET + 64) {
            let parent = Value::record(Fields::new());
            force_insert_record(&parent, "next", root);
            root = parent;
        }
        force_insert_record(&bottom, "next", root);
        (bottom, watch)
    }

    #[test]
    fn edge_step_compacts_dead_roots_after_a_parked_sweep() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let (cycle, watch) = raw_cycle_over_budget();
        buffer_purple_root(&heap_arc(&cycle));
        drop(cycle);

        let dead = Value::record(Fields::new());
        let dead_weak = HeapRc::downgrade(&heap_arc(&dead));
        buffer_purple_root(&heap_arc(&dead));
        drop(dead);
        assert!(
            purple_buffer_tracks_weak(&watch) && purple_buffer_tracks_weak(&dead_weak),
            "the parked seed and the dead root must both be buffered"
        );

        let report = collect_cycles_step_locked();

        assert!(
            report.sweep_pending,
            "the over-budget cycle must park in the continuation"
        );
        assert!(
            report.skipped_dead >= 1,
            "the dead root behind the parked seed must be compacted and counted"
        );
        assert!(
            !purple_buffer_tracks_weak(&dead_weak),
            "a dead root behind a parked sweep must not stay buffered"
        );
        assert!(
            !purple_buffer_tracks_weak(&watch),
            "the parked seed must leave the buffer once it starts its continuation"
        );
        assert!(
            watch.upgrade().is_some(),
            "the parked sweep still holds the large cycle until its continuation finishes"
        );

        collect_cycles_locked();
        assert!(
            watch.upgrade().is_none(),
            "the continuation must reclaim the large cycle on the explicit drain"
        );
    }

    #[test]
    fn edge_test_thread_teardown_publishes_through_the_production_handoff() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        assert_eq!(purple_roots_buffered(), 0);

        let suppressed = Value::record(Fields::new());
        let suppressed_clone = suppressed.clone();
        std::thread::spawn(move || {
            buffer_purple_root(&heap_arc(&suppressed_clone));
        })
        .join()
        .expect("suppressed worker thread should finish");
        assert_eq!(
            purple_roots_buffered(),
            0,
            "an un-opted test thread must keep its teardown roots out of the shared queue"
        );

        let leaked = Value::record(Fields::new());
        let leaked_clone = leaked.clone();
        std::thread::spawn(move || {
            enable_purple_handoff_for_thread();
            buffer_purple_root(&heap_arc(&leaked_clone));
        })
        .join()
        .expect("worker thread should finish");
        assert_eq!(
            purple_roots_buffered(),
            1,
            "a deliberate test thread's teardown must publish its root through the shared handoff queue"
        );
        collect_cycles_locked();
        assert_eq!(purple_roots_buffered(), 0);

        let handed = Value::record(Fields::new());
        let handed_clone = handed.clone();
        std::thread::spawn(move || {
            enable_purple_handoff_for_thread();
            buffer_purple_root(&heap_arc(&handed_clone));
        })
        .join()
        .expect("handoff worker thread should finish");
        assert_eq!(
            purple_roots_buffered(),
            1,
            "a child thread's handoff root must enter the shared queue"
        );

        drop(suppressed);
        drop(leaked);
        drop(handed);
        collect_cycles_locked();
        assert_eq!(purple_roots_buffered(), 0);
    }

    #[test]
    fn edge_guarded_deliberate_handoff_keeps_private_roots_without_panicking() {
        let counts = std::thread::spawn(|| {
            let guard = test_lock();
            let _ = take_cycle_candidates();
            collect_cycles_locked();
            assert_eq!(purple_roots_buffered(), 0);

            enable_purple_handoff_for_thread();
            let record = Value::record(Fields::new());
            buffer_purple_root(&heap_arc(&record));

            let before = purple_roots_buffered();
            drop(guard);
            let private_after_drop = with_thread_purple(|buffer| buffer.roots.len()).unwrap_or(0);

            // Reacquire the serial lock before draining this thread's retained
            // root so it cannot leak into the shared queue at thread teardown.
            let cleanup_guard = test_lock();
            let private = with_thread_purple(std::mem::take).unwrap_or_default();
            let shared = {
                let mut shared = lock_shared_purple_buffer();
                std::mem::take(&mut *shared)
            };
            drop(cleanup_guard);
            drop(record);
            (before, private_after_drop, private.roots.len(), shared.roots.len())
        })
        .join()
        .expect("a guarded thread that opted into deliberate handoff must drop its guard without panicking");

        assert_eq!(
            counts.0, 1,
            "the buffered root must be visible before the guard drops"
        );
        assert_eq!(
            counts.1, 1,
            "deliberate handoff must retain the thread's private roots for teardown"
        );
        assert_eq!(
            counts.2, 1,
            "the retained private root must still be drainable after the guard drops"
        );
        assert_eq!(
            counts.3, 0,
            "the root must not flush to the shared queue during the guarded lifetime"
        );
    }

    #[test]
    fn edge_guarded_thread_without_opt_in_discards_and_clears_private_leak() {
        let serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        let record = Value::record(Fields::new());
        let address = record.heap_address().expect("heap value");
        buffer_purple_root(&heap_arc(&record));
        assert!(
            buffered_purple_addresses().contains(&address),
            "the root must start in this thread's private purple buffer"
        );
        let before = DISCARDED_PURPLE_ROOTS.with(|count| count.get());
        drop(serial);
        let discarded = DISCARDED_PURPLE_ROOTS.with(|count| count.get()) - before;
        assert!(
            discarded >= 1,
            "guard teardown must account for the discarded private root"
        );
        assert!(
            !buffered_purple_addresses().contains(&address),
            "guard teardown must clear the thread's private purple buffer"
        );
        assert!(
            !shared_purple_addresses().contains(&address),
            "teardown of an un-opted test thread must not inject into the shared handoff queue"
        );
        let _serial = test_lock();
    }

    #[test]
    #[should_panic(expected = "SHARED_PURPLE_BUFFER")]
    fn edge_guarded_deliberate_handoff_still_reports_shared_leak() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        enable_purple_handoff_for_thread();
        let record = Value::record(Fields::new());
        let node = heap_arc(&record);
        let address = HeapRc::as_ptr(&node) as *const () as usize;
        lock_shared_purple_buffer().push(address, HeapRc::downgrade(&node));
    }

    #[test]
    fn edge_guard_drop_is_silent_while_the_test_body_is_unwinding() {
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _serial = test_lock();
            let _ = take_cycle_candidates();
            collect_cycles_locked();
            let record = Value::record(Fields::new());
            buffer_purple_root(&heap_arc(&record));
            panic!("original test failure");
        }));
        let payload = failed.expect_err("the test body must keep its original failure");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-text panic>");
        assert_eq!(
            message, "original test failure",
            "the guard must not replace an in-flight failure with a drop panic"
        );
        assert_eq!(
            purple_roots_buffered(),
            0,
            "the guard must still clear the leaked roots while unwinding"
        );

        // A live-frame acquisition after the panicked guard must still work:
        // the serial lock is poisoned by the unwind and has to recover.
        let guard = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        drop(guard);
    }

    #[test]
    fn edge_child_thread_deferred_roots_enter_shared_queue_and_busy_step_refuses() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        assert_eq!(purple_roots_buffered(), 0);

        let held = lock_cycle_collection();
        let refused = try_collect_cycles_step();
        assert!(
            refused.is_err(),
            "a busy collector must refuse a bounded step"
        );
        drop(held);

        let report = std::thread::spawn(|| {
            enable_purple_handoff_for_thread();
            let (cycle, _watch) = raw_cycle_over_budget();
            buffer_purple_root(&heap_arc(&cycle));
            drop(cycle);
            let live = Value::record(Fields::new());
            let live_clone = live.clone();
            buffer_purple_root(&heap_arc(&live_clone));
            drop(live_clone);
            let report = collect_cycles_step_locked();
            drop(live);
            report
        })
        .join()
        .expect("bounded-step worker thread should finish");
        assert!(
            report.sweep_pending,
            "the over-budget cycle must park in the continuation"
        );
        assert!(
            report.deferred > 0,
            "the live root behind the parked sweep must stay deferred for a later step"
        );
        assert_eq!(
            purple_roots_buffered(),
            1,
            "a bounded step's deferred live root must be handed to the shared queue"
        );

        collect_cycles_locked();
        assert_eq!(purple_roots_buffered(), 0);
    }

    #[test]
    fn edge_step_compacts_dead_roots_but_keeps_live_buffered_roots() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let (cycle, watch) = raw_cycle_over_budget();
        buffer_purple_root(&heap_arc(&cycle));
        drop(cycle);

        let dead = Value::record(Fields::new());
        let dead_weak = HeapRc::downgrade(&heap_arc(&dead));
        buffer_purple_root(&heap_arc(&dead));
        drop(dead);

        let live = Value::record(Fields::new());
        let live_address = live.heap_address().expect("heap value");
        let live_watch = HeapRc::downgrade(&heap_arc(&live));
        force_insert_record(&live, "self", live.clone());
        live.register_cycle_candidate();
        let buffered = buffered_purple_addresses();
        assert!(
            purple_buffer_tracks_weak(&watch)
                && purple_buffer_tracks_weak(&dead_weak)
                && buffered.contains(&live_address),
            "the parked seed, the dead root, and the live root must all be buffered"
        );

        let report = collect_cycles_step_locked();

        assert!(report.sweep_pending);
        assert!(
            report.skipped_dead >= 1,
            "the dead buffered root must be compacted and counted"
        );
        assert!(
            report.deferred >= 1,
            "the live root must stay deferred behind the parked sweep"
        );
        let buffered = buffered_purple_addresses();
        assert!(
            buffered.contains(&live_address)
                && !purple_buffer_tracks_weak(&dead_weak)
                && !purple_buffer_tracks_weak(&watch),
            "compaction must keep the live root and remove only the dead one and parked seed"
        );
        assert!(
            live_watch.upgrade().is_some(),
            "the live cycle reachable from a binding must never be freed"
        );
        assert!(watch.upgrade().is_some());

        collect_cycles_locked();
        assert!(watch.upgrade().is_none());
        assert!(
            live_watch.upgrade().is_some(),
            "explicit collection must preserve the cycle still held by a binding"
        );
        drop(live);
        collect_cycles_locked();
        assert!(
            live_watch.upgrade().is_none(),
            "the cycle must be reclaimed once its binding is released"
        );
    }

    #[test]
    fn edge_serial_lock_handoff_flushes_private_roots_before_release() {
        let mut guard = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let root = Value::record(Fields::new());
        let address = HeapRc::as_ptr(&heap_arc(&root)) as *const () as usize;
        buffer_purple_root(&heap_arc(&root));
        assert!(
            !shared_purple_addresses().contains(&address),
            "the root must start in this thread's private purple buffer"
        );

        // The handoff flushes this thread's private roots synchronously while
        // the serial guard is still held, before the next holder can run. Keep
        // the serial guard live for the whole test so no other test body can
        // interleave with the assertions or the drain.
        assert!(
            guard.flush_for_handoff(),
            "the handoff must report the private root it flushed"
        );
        assert!(
            shared_purple_addresses().contains(&address),
            "the serial lock handoff must flush the owning thread's private purple roots before the next holder runs"
        );

        collect_cycles_locked();
        assert!(
            !shared_purple_addresses().contains(&address),
            "collection must consume the handed-off root from the shared queue"
        );
        assert!(
            !buffered_purple_addresses().contains(&address),
            "collection must consume the handed-off root"
        );
        drop(root);
    }

    #[test]
    fn edge_serial_lock_handoff_flushes_multiple_roots_and_refuses_busy_step() {
        let mut guard = test_lock();
        let collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let record = Value::record(Fields::new());
        let list = Value::list(vec![Value::Number(1.0)]);
        let record_address = HeapRc::as_ptr(&heap_arc(&record)) as *const () as usize;
        let list_address = HeapRc::as_ptr(&heap_arc(&list)) as *const () as usize;
        buffer_purple_root(&heap_arc(&record));
        buffer_purple_root(&heap_arc(&list));
        assert!(
            !shared_purple_addresses().contains(&record_address)
                && !shared_purple_addresses().contains(&list_address),
            "both roots must start in this thread's private purple buffer"
        );

        assert!(guard.flush_for_handoff());
        let shared = shared_purple_addresses();
        assert!(
            shared.contains(&record_address) && shared.contains(&list_address),
            "the lock handoff must flush every private root, not only the first"
        );
        drop(collection);

        // The serial guard stays live for the whole test; only the collection
        // lock is released so a foreign thread can own it for the refusal check.
        let refused = with_foreign_collection_lock(try_collect_cycles_step);
        assert!(
            refused.is_err(),
            "a bounded step must refuse while another thread holds the collection lock"
        );
        assert_eq!(
            refused.unwrap_err(),
            CycleSweepError::Busy,
            "the refusal must name the busy collector"
        );

        let _collection = lock_cycle_collection();
        collect_cycles_locked();
        assert!(
            !shared_purple_addresses().contains(&record_address)
                && !shared_purple_addresses().contains(&list_address),
            "collection must consume both handed-off roots from the shared queue"
        );
        assert!(
            !buffered_purple_addresses().contains(&record_address)
                && !buffered_purple_addresses().contains(&list_address),
            "collection must consume both handed-off roots"
        );
        drop(record);
        drop(list);
    }

    #[test]
    fn edge_serial_lock_handoff_preserves_live_self_cycle_reclamation() {
        let mut guard = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let cycle = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&cycle));
        force_insert_record(&cycle, "self", cycle.clone());
        let address = HeapRc::as_ptr(&heap_arc(&cycle)) as *const () as usize;
        buffer_purple_root(&heap_arc(&cycle));
        drop(cycle);
        let sentinel = Value::record(Fields::new());
        let sentinel_address = HeapRc::as_ptr(&heap_arc(&sentinel)) as *const () as usize;
        buffer_purple_root(&heap_arc(&sentinel));
        assert!(
            !shared_purple_addresses().contains(&address)
                && !shared_purple_addresses().contains(&sentinel_address),
            "the live cycle and sentinel must start in this thread's private purple buffer"
        );

        // Keep the serial guard live and drain while it is still held, so no
        // foreign collector can steal the handed-off root between the handoff
        // and the collection.
        assert!(guard.flush_for_handoff());
        assert!(
            shared_purple_addresses().contains(&address)
                && shared_purple_addresses().contains(&sentinel_address),
            "the live cycle root must survive the lock handoff in the shared queue"
        );

        collect_cycles_locked();
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "explicit collection must drain the shared handoff queue"
        );
        assert!(
            watch.upgrade().is_none(),
            "the handed-off live self-cycle must be reclaimed from the purple root without a registry entry"
        );
        drop(sentinel);
    }

    #[test]
    fn edge_serial_lock_handoff_flushes_empty_private_buffer_as_noop() {
        let mut guard = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();
        assert_eq!(
            thread_purple_roots_buffered(),
            0,
            "the private purple buffer must start empty"
        );
        assert!(
            !guard.flush_for_handoff(),
            "flushing an empty private purple buffer must report that no root moved"
        );
        assert_eq!(
            thread_purple_roots_buffered(),
            0,
            "an empty handoff must not leave roots in the private buffer"
        );
    }

    #[test]
    fn edge_serial_lock_handoff_preserves_fifo_order_across_roots() {
        let mut guard = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        let first = Value::record(Fields::new());
        let second = Value::record(Fields::new());
        let first_address = HeapRc::as_ptr(&heap_arc(&first)) as *const () as usize;
        let second_address = HeapRc::as_ptr(&heap_arc(&second)) as *const () as usize;
        buffer_purple_root(&heap_arc(&first));
        buffer_purple_root(&heap_arc(&second));
        assert!(guard.flush_for_handoff());

        let shared = shared_purple_addresses();
        let positions: Vec<usize> = shared
            .iter()
            .enumerate()
            .filter_map(|(position, address)| {
                (*address == first_address || *address == second_address).then_some(position)
            })
            .collect();
        assert_eq!(
            positions.len(),
            2,
            "the handoff must move both private roots into the shared queue"
        );
        assert!(
            positions[0] < positions[1],
            "the handoff must preserve the private buffer's FIFO order"
        );

        collect_cycles_locked();
        let shared = shared_purple_addresses();
        assert!(
            !shared.contains(&first_address) && !shared.contains(&second_address),
            "collection must consume both handed-off roots"
        );
        drop(first);
        drop(second);
    }

    /// Releases `guard` and immediately acquires a fresh serial guard, so a
    /// test can exercise guard teardown and re-take the lock before asserting
    /// on process-global state.
    fn hand_off_serial_lock(guard: super::CycleTestLock) -> super::CycleTestLock {
        drop(guard);
        super::cycle_test_lock()
    }

    /// Whether any live or still-published registry slot remembers a weak
    /// handle for `address`.
    fn registry_tracks_address(address: usize) -> bool {
        let _collection = lock_cycle_collection();
        let slot_tracks = |slot: &RegistrySlot| {
            let nodes = lock_cycle_registry(&slot.nodes);
            let tracked = nodes
                .entries()
                .any(|weak| weak.as_ptr() as *const () as usize == address);
            tracked
        };
        {
            let registries = lock_cycle_registries();
            if registries.iter().any(|slot| slot_tracks(slot)) {
                return true;
            }
        }
        let mut head = PUBLISHED_REGISTRY_SLOTS.load(Ordering::Acquire);
        while !head.is_null() {
            // SAFETY: the collection lock prevents a drain from freeing the
            // published stack nodes while this probe walks them.
            let node = unsafe { &*head };
            if slot_tracks(&node.slot) {
                return true;
            }
            head = node.next.load(Ordering::Acquire);
        }
        false
    }

    /// Whether any live or still-published registry slot with `slot_id` exists,
    /// and if so whether it has been marked detached.
    fn registry_slot_detached(slot_id: u64) -> Option<bool> {
        let _collection = lock_cycle_collection();
        let slot_detached = |slot: &RegistrySlot| {
            (slot.id == slot_id).then(|| slot.detached.load(Ordering::SeqCst))
        };
        {
            let registries = lock_cycle_registries();
            if let Some(detached) = registries.iter().find_map(|slot| slot_detached(slot)) {
                return Some(detached);
            }
        }
        let mut head = PUBLISHED_REGISTRY_SLOTS.load(Ordering::Acquire);
        while !head.is_null() {
            // SAFETY: the collection lock prevents a drain from freeing the
            // published stack nodes while this probe walks them.
            let node = unsafe { &*head };
            if let Some(detached) = slot_detached(&node.slot) {
                return Some(detached);
            }
            head = node.next.load(Ordering::Acquire);
        }
        None
    }

    /// Runs `after_guard` on a probe thread after the probe's serial guard has
    /// dropped, while the parent holds the serial lock (and the collection
    /// lock) so no other test can run during the post-lock window.
    ///
    /// `parent_setup` runs once the parent holds both locks and before the
    /// probe is allowed to continue, so a test can prepare process-global state
    /// that the probe's post-lock teardown must not perturb.
    fn run_sealed_thread_probe<R, S>(
        parent_setup: S,
        after_guard: impl FnOnce() -> R + Send + 'static,
    ) -> (R, super::CycleTestLock, std::sync::MutexGuard<'static, ()>)
    where
        R: Send + 'static,
        S: FnOnce(),
    {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel::<()>();
        let (exit_tx, exit_rx) = std::sync::mpsc::channel::<()>();
        let probe = std::thread::spawn(move || {
            let guard = test_lock();
            ready_tx
                .send(())
                .expect("the sealed probe should announce its lock");
            proceed_rx
                .recv()
                .expect("the sealed probe should be told to release the lock");
            drop(guard);
            dropped_tx
                .send(())
                .expect("the sealed probe should announce the lock release");
            exit_rx
                .recv()
                .expect("the sealed probe should be told to continue");
            after_guard()
        });
        ready_rx
            .recv()
            .expect("the sealed probe should acquire the serial lock");
        proceed_tx
            .send(())
            .expect("the sealed probe should be released");
        dropped_rx
            .recv()
            .expect("the sealed probe should drop its guard");
        let serial = test_lock();
        assert!(
            CYCLE_TEST_SERIAL.try_lock().is_err(),
            "the parent must hold the serial lock while the probe runs its post-lock window"
        );
        let collection = lock_cycle_collection();
        parent_setup();
        exit_tx.send(()).expect("the sealed probe should exit");
        let result = probe.join().expect("the sealed probe should not panic");
        (result, serial, collection)
    }

    /// Clears shared purple roots and the overflow backstop before a test that
    /// asserts on process-global purple-buffer state.
    fn reset_shared_purple_state() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();
        PURPLE_OVERFLOWED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn edge_serial_lock_drop_discards_private_roots_without_global_injection() {
        let guard = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let roots: Vec<Value> = (0..64).map(|_| Value::record(Fields::new())).collect();
        let addresses: Vec<usize> = roots
            .iter()
            .map(|root| HeapRc::as_ptr(&heap_arc(root)) as *const () as usize)
            .collect();
        for root in &roots {
            buffer_purple_root(&heap_arc(root));
        }
        let buffered = buffered_purple_addresses();
        assert!(
            addresses.iter().all(|address| buffered.contains(address)),
            "the roots must start in this thread's private purple buffer"
        );

        let _serial = hand_off_serial_lock(guard);
        let shared = shared_purple_addresses();
        assert!(
            addresses.iter().all(|address| !shared.contains(address)),
            "releasing the serial lock must not inject private roots into the shared handoff queue"
        );
        let buffered = buffered_purple_addresses();
        assert!(
            addresses.iter().all(|address| !buffered.contains(address)),
            "releasing the serial lock must clear the thread's private purple buffer"
        );
        drop(roots);
    }

    #[test]
    fn edge_serial_lock_drop_counts_discarded_private_roots() {
        let guard = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let roots: Vec<Value> = (0..7).map(|_| Value::record(Fields::new())).collect();
        let addresses: Vec<usize> = roots
            .iter()
            .map(|root| HeapRc::as_ptr(&heap_arc(root)) as *const () as usize)
            .collect();
        for root in &roots {
            buffer_purple_root(&heap_arc(root));
        }
        let buffered = buffered_purple_addresses();
        assert!(
            addresses.iter().all(|address| buffered.contains(address)),
            "every root must be buffered before guard teardown"
        );

        let before = DISCARDED_PURPLE_ROOTS.with(|count| count.get());
        let _serial = hand_off_serial_lock(guard);
        let discarded = DISCARDED_PURPLE_ROOTS.with(|count| count.get()) - before;
        assert_eq!(
            discarded,
            roots.len(),
            "guard teardown must report the exact count of discarded private roots"
        );
        let buffered = buffered_purple_addresses();
        assert!(
            addresses.iter().all(|address| !buffered.contains(address)),
            "the counted roots must all be discarded from the private buffer"
        );
        drop(roots);
    }

    #[test]
    fn edge_serial_lock_drop_suppresses_staged_registry_publication_on_thread_exit() {
        // Drain previously published slots so no older slot can be mistaken
        // for a publication from the probe thread below.
        {
            let _serial = test_lock();
            let _collection = lock_cycle_collection();
            let _ = take_cycle_candidates();
            collect_cycles_locked();
        }

        let (value, address) = std::thread::spawn(|| {
            let _guard = test_lock();
            let _ = take_cycle_candidates();
            let value = Value::record(Fields::new());
            register_cycle_node(&heap_arc(&value));
            let staged = with_thread_registry(|registry| {
                registry.pending.is_some() && registry.full.is_none()
            })
            .unwrap_or(false);
            assert!(
                staged,
                "one registered value must remain staged in the thread registry pending slot"
            );
            let address = HeapRc::as_ptr(&heap_arc(&value)) as *const () as usize;
            (value, address)
        })
        .join()
        .expect("the staged-registry probe thread should finish");

        let _serial = test_lock();
        assert!(
            !registry_tracks_address(address),
            "guard drop must clear the staged pending node so thread exit never publishes a registry slot"
        );
        drop(value);
    }

    #[test]
    fn edge_serial_lock_drop_preserves_live_promoted_cycle_registration() {
        let guard = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let cycle = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&cycle));
        let address = HeapRc::as_ptr(&heap_arc(&cycle)) as *const () as usize;
        force_insert_record(&cycle, "self", cycle.clone());
        cycle.register_cycle_candidate();
        mark_cycle_candidate_at(Some(address));

        let promoted = with_thread_registry(|registry| {
            registry.full.as_ref().is_some_and(|full| {
                !full.detached.load(Ordering::SeqCst)
                    && lock_cycle_registry(&full.nodes)
                        .entries()
                        .any(|weak| weak.as_ptr() as *const () as usize == address)
            })
        })
        .unwrap_or(false);
        assert!(
            promoted,
            "closing a cycle must promote its node into a live, non-detached full registry slot"
        );

        let _serial = hand_off_serial_lock(guard);

        let still_live = with_thread_registry(|registry| {
            registry.full.as_ref().is_some_and(|full| {
                !full.detached.load(Ordering::SeqCst)
                    && lock_cycle_registry(&full.nodes)
                        .entries()
                        .any(|weak| weak.as_ptr() as *const () as usize == address)
            })
        })
        .unwrap_or(false);
        assert!(
            still_live,
            "dropping the serial guard mid-test must keep a live promoted cycle registered"
        );

        drop(cycle);
        collect_cycles();
        assert!(
            watch.upgrade().is_none(),
            "a live cycle that crossed a mid-test guard drop must still be reclaimed once released"
        );
    }

    #[test]
    fn edge_serial_lock_drop_does_not_detach_promoted_slot_at_thread_exit() {
        reset_shared_purple_state();

        let (cycle, address, slot_id) = std::thread::spawn(|| {
            let guard = test_lock();
            let cycle = Value::record(Fields::new());
            let address = HeapRc::as_ptr(&heap_arc(&cycle)) as *const () as usize;
            force_insert_record(&cycle, "self", cycle.clone());
            cycle.register_cycle_candidate();
            mark_cycle_candidate_at(Some(address));
            let slot_id =
                with_thread_registry(|registry| registry.full.as_ref().map(|full| full.id))
                    .flatten()
                    .expect("closing a cycle must promote a full registry slot");
            drop(guard);
            (cycle, address, slot_id)
        })
        .join()
        .expect("the promoted-registry probe thread should finish");

        let _serial = test_lock();
        assert_eq!(
            registry_slot_detached(slot_id),
            Some(false),
            "sealed thread teardown must not detach a promoted registry slot after releasing the serial lock"
        );
        assert!(
            registry_tracks_address(address),
            "an ownerless sealed slot must still keep its live node visible to collectors"
        );

        drop(cycle);
        {
            let _collection = lock_cycle_collection();
            let _ = take_cycle_candidates();
            collect_cycles_locked();
            collect_cycles_locked();
        }
        assert_eq!(
            registry_slot_detached(slot_id),
            None,
            "the registry sweeps after the sealed owner and its nodes die must prune the slot"
        );
    }

    #[test]
    fn edge_serial_lock_drop_suppresses_purple_flush_at_thread_exit() {
        reset_shared_purple_state();

        let mut roots: Vec<Value> = Vec::with_capacity(PURPLE_BUFFER_CAPACITY - 1);
        let ((record, address), _serial, _collection) = run_sealed_thread_probe(
            || {
                let mut shared = lock_shared_purple_buffer();
                for _ in 0..(PURPLE_BUFFER_CAPACITY - 1) {
                    let root = Value::record(Fields::new());
                    let root_address = root.heap_address().expect("heap value");
                    shared.push(root_address, HeapRc::downgrade(&heap_arc(&root)));
                    roots.push(root);
                }
                assert_eq!(
                    shared.roots.len(),
                    PURPLE_BUFFER_CAPACITY - 1,
                    "the shared handoff queue must sit one root below its cap"
                );
                drop(shared);
                assert!(
                    !cycle_backstop_pending(),
                    "filling the shared queue below its cap must not arm the backstop"
                );
            },
            || {
                let record = Value::record(Fields::new());
                let address = record.heap_address().expect("heap value");
                buffer_purple_root(&heap_arc(&record));
                let buffered = with_thread_purple(|buffer| {
                    buffer.roots.iter().any(|(queued, _)| *queued == address)
                })
                .unwrap_or(false);
                assert!(
                    buffered,
                    "a root buffered after guard drop must enter the still-live private buffer"
                );
                (record, address)
            },
        );

        assert!(
            !buffered_purple_addresses().contains(&address),
            "sealed thread teardown must discard its private purple buffer instead of flushing it into the shared queue"
        );
        assert!(
            !cycle_backstop_pending(),
            "discarding a sealed private buffer must not overflow the shared queue and arm the backstop"
        );

        let _ = std::mem::take(&mut *lock_shared_purple_buffer());
        drop(record);
        drop(roots);
    }

    #[test]
    fn edge_serial_lock_drop_suppresses_teardown_fallback_purple_push() {
        reset_shared_purple_state();

        let ((record, address), _serial, _collection) = run_sealed_thread_probe(
            || {},
            || {
                let record = Value::record(Fields::new());
                let address = record.heap_address().expect("heap value");
                with_thread_purple(|_buffer| {
                    // Hold the private-buffer borrow so `buffer_purple_root`
                    // cannot reach TLS and must take its teardown fallback.
                    buffer_purple_root(&heap_arc(&record));
                });
                assert!(
                    !shared_purple_addresses().contains(&address),
                    "a sealed thread's fallback buffer path must not inject into the shared queue"
                );
                (record, address)
            },
        );

        assert!(
            !buffered_purple_addresses().contains(&address),
            "sealed thread teardown must not expose its fallback-buffered root in either purple queue"
        );
        assert!(
            !cycle_backstop_pending(),
            "the suppressed fallback push must leave the overflow backstop clear"
        );

        drop(record);
    }

    #[test]
    fn edge_busy_bounded_step_preserves_dead_buffer_for_next_step() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        collect_cycles();

        let dead = Value::record(Fields::new());
        let dead_weak = HeapRc::downgrade(&heap_arc(&dead));
        buffer_purple_root(&heap_arc(&dead));
        drop(dead);
        assert!(
            purple_buffer_tracks_weak(&dead_weak),
            "the dead root must be buffered after its write"
        );

        // A child thread holds the collection lock so the refusal comes from a
        // genuinely foreign collector rather than same-thread self-contention.
        let refused = with_foreign_collection_lock(try_collect_cycles_step);
        assert!(
            refused.is_err(),
            "a bounded step must refuse while another thread holds the collection lock"
        );
        assert_eq!(
            refused.unwrap_err(),
            CycleSweepError::Busy,
            "the refusal must name the busy collector"
        );
        assert!(
            purple_buffer_tracks_weak(&dead_weak),
            "a refused step must not compact or consume the buffered dead root"
        );

        let report = try_collect_cycles_step().expect("the step must run once the lock is free");
        assert!(
            report.skipped_dead >= 1,
            "the next step must compact and count the dead buffered root"
        );
        assert!(
            !purple_buffer_tracks_weak(&dead_weak),
            "the next step must consume the dead buffered root"
        );
    }

    #[test]
    fn edge_dead_roots_at_the_head_do_not_starve_a_live_cycle_in_the_same_step() {
        let _serial = test_lock();
        let _collection = lock_cycle_collection();
        let _ = take_cycle_candidates();
        collect_cycles_locked();

        // Buffer two acyclic records while they are still alive, then a
        // garbage self-cycle. Releasing the records leaves their dead weak
        // roots at the head of the FIFO with the live cycle behind them — the
        // state an acyclic release leaves between two cadence ticks.
        let dead_a = Value::record(Fields::new());
        let dead_a_weak = HeapRc::downgrade(&heap_arc(&dead_a));
        buffer_purple_root(&heap_arc(&dead_a));
        let dead_b = Value::record(Fields::new());
        let dead_b_weak = HeapRc::downgrade(&heap_arc(&dead_b));
        buffer_purple_root(&heap_arc(&dead_b));

        let cycle = Value::record(Fields::new());
        let watch = HeapRc::downgrade(&heap_arc(&cycle));
        force_insert_record(&cycle, "self", cycle.clone());
        buffer_purple_root(&heap_arc(&cycle));

        drop(dead_a);
        drop(dead_b);
        drop(cycle);
        assert!(
            purple_buffer_tracks_weak(&dead_a_weak)
                && purple_buffer_tracks_weak(&dead_b_weak)
                && purple_buffer_tracks_weak(&watch),
            "two dead roots and the live cycle must all be buffered"
        );

        let report = collect_cycles_step_locked();

        assert!(
            report.skipped_dead >= 2,
            "the step must skip both dead roots, skipped {}",
            report.skipped_dead
        );
        assert!(
            report.examined >= 1,
            "the step must still examine the live cycle behind the dead roots"
        );
        assert!(
            report.nodes_visited > 0,
            "the step must actually run the component sweep for the live cycle"
        );
        assert!(
            watch.upgrade().is_none(),
            "one bounded step must reclaim the garbage cycle behind the dead roots"
        );
        assert!(
            !purple_buffer_tracks_weak(&dead_a_weak)
                && !purple_buffer_tracks_weak(&dead_b_weak)
                && !purple_buffer_tracks_weak(&watch),
            "the step must consume the whole head, dead roots and live cycle alike"
        );
    }

    #[test]
    fn edge_end_of_run_collect_terminates_with_mutations_between_steps() {
        let _serial = test_lock();
        let _ = take_cycle_candidates();
        INTERLEAVED_MUTATIONS_BETWEEN_STEPS.with(|steps| steps.set(0));
        collect_cycles();

        let depth = PURPLE_SWEEP_NODE_BUDGET + 64;
        let (top, watch) = bounded_overflow_cycle(depth);
        let cycle_address = watch.as_ptr() as *const () as usize;
        drop(top);
        assert!(
            watch.upgrade().is_some(),
            "the large cycle must need multiple bounded drain steps"
        );
        assert!(
            buffered_purple_addresses().contains(&cycle_address),
            "the large cycle's root must be buffered before the drain"
        );

        // Mutate unrelated records between every step of the end-of-run drain.
        INTERLEAVED_MUTATIONS_BETWEEN_STEPS.with(|steps| steps.set(4));
        let (sentinel, sentinel_address) = share_live_sentinel_root();
        collect_cycles();

        assert_eq!(
            INTERLEAVED_MUTATIONS_BETWEEN_STEPS.with(|steps| steps.get()),
            0,
            "the drain must have taken the armed steps and stopped"
        );
        assert!(
            watch.upgrade().is_none(),
            "end-of-run collection must terminate and reclaim the cycle while epochs bump between steps"
        );
        assert!(
            !buffered_purple_addresses().contains(&sentinel_address),
            "the end-of-run drain must consume the shared handoff queue"
        );
        drop(sentinel);
    }
}

#[cfg(test)]
mod representation_invariants_tests {
    use super::*;
    use std::panic::AssertUnwindSafe;

    #[test]
    fn edge_heap_pointer_encoding_rejects_unaligned_and_oversized_addresses() {
        let valid = 0x0000_1234_5678_9000u64;
        assert_eq!(
            Value::try_encode_inline_heap_address(valid),
            Some(TAG_HEAP | (valid >> 3)),
            "a valid aligned address packs into the tag and shifted payload"
        );
        assert_eq!(
            Value::try_encode_inline_heap_address(valid + 4),
            None,
            "an unaligned heap address must not be packed directly into the payload"
        );
        assert_eq!(
            Value::try_encode_inline_heap_address(1u64 << 51),
            None,
            "an address above the 51-bit payload must not overwrite the tag"
        );
    }

    /// Releases a fabricated or forced side-table entry even if an assertion
    /// unwinds, so a failing test cannot leave a bogus address behind for the
    /// rest of the test binary.
    struct IndirectRegistration(*const CycleCell);

    impl Drop for IndirectRegistration {
        fn drop(&mut self) {
            unregister_indirect_heap_node(self.0);
        }
    }

    #[test]
    fn edge_high_heap_addresses_use_the_indirect_side_table_without_panicking() {
        if usize::BITS <= 51 {
            return;
        }
        let _serial = lock_indirect_table_tests();
        let before = INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst);
        let address = (usize::MAX & !7) as u64;
        assert_eq!(
            Value::try_encode_inline_heap_address(address),
            None,
            "a non-canonical high address cannot fit the inline payload"
        );
        let pointer = address as usize as *const CycleCell;
        let word = Value::encode_heap_ptr_with_mode(pointer, false);
        let _registration = IndirectRegistration(pointer);
        assert_eq!(
            word & TAG_MASK,
            TAG_HEAP_INDIRECT,
            "a host address beyond 51 bits must route through the indirect tag"
        );
        let index = word & PAYLOAD_MASK;
        assert_eq!(lookup_indirect_heap_node(index), pointer);
        assert_eq!(indirect_heap_slot_index(address as usize), Some(index));
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before + 1,
            "registering an indirect node adds one live entry"
        );
        unregister_indirect_heap_node(pointer);
        assert_eq!(
            indirect_heap_slot_index(address as usize),
            None,
            "unregistering an indirect node releases its slot"
        );
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before,
            "unregistering an indirect node removes its live entry"
        );
    }

    #[test]
    fn edge_indirect_heap_slot_reuse_rebinds_the_lookup_to_the_new_node() {
        if usize::BITS <= 51 {
            return;
        }
        let _serial = lock_indirect_table_tests();
        let before = INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst);
        let first_address = (usize::MAX & !7) as u64;
        let second_address = first_address - 8;
        assert_ne!(first_address, second_address);
        assert_eq!(Value::try_encode_inline_heap_address(first_address), None);
        assert_eq!(Value::try_encode_inline_heap_address(second_address), None);
        let first_pointer = first_address as usize as *const CycleCell;
        let second_pointer = second_address as usize as *const CycleCell;

        let first_word = Value::encode_heap_ptr_with_mode(first_pointer, false);
        let _first_registration = IndirectRegistration(first_pointer);
        let first_index = first_word & PAYLOAD_MASK;
        assert_eq!(
            lookup_indirect_heap_node(first_index),
            first_pointer,
            "the first registration resolves to the first address"
        );
        assert_eq!(
            indirect_heap_slot_index(first_address as usize),
            Some(first_index)
        );
        assert_eq!(INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst), before + 1);
        unregister_indirect_heap_node(first_pointer);
        assert_eq!(indirect_heap_slot_index(first_address as usize), None);
        assert_eq!(INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst), before);

        let second_word = Value::encode_heap_ptr_with_mode(second_pointer, false);
        let _second_registration = IndirectRegistration(second_pointer);
        let second_index = second_word & PAYLOAD_MASK;
        assert_eq!(
            second_index, first_index,
            "the released slot must be reused before the table grows"
        );
        assert_eq!(
            lookup_indirect_heap_node(second_index),
            second_pointer,
            "the reused slot must resolve to the new address"
        );
        assert_eq!(
            indirect_heap_slot_index(second_address as usize),
            Some(second_index)
        );
        assert_eq!(
            indirect_heap_slot_index(first_address as usize),
            None,
            "the released address must not remain bound to the reused index"
        );
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before + 1,
            "reusing a slot keeps the live entry count balanced"
        );
        unregister_indirect_heap_node(second_pointer);
        assert_eq!(indirect_heap_slot_index(second_address as usize), None);
        assert_eq!(INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst), before);
        let released_lookup = std::panic::catch_unwind(AssertUnwindSafe(|| {
            lookup_indirect_heap_node(second_index);
        }));
        assert!(
            released_lookup.is_err(),
            "a released slot must not resurrect any old address"
        );
    }

    #[test]
    fn edge_indirect_heap_values_round_trip_and_release_their_slot() {
        let _serial = lock_indirect_table_tests();
        let before = INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst);
        let handle = HeapRc::new(CycleCell::new(ValueKind::Text(SmallString::from(
            "fallback",
        ))));
        let address = HeapRc::as_ptr(&handle) as usize;
        let value = Value::from_word(Value::encode_heap_ptr_with_mode(
            HeapRc::into_raw(handle),
            true,
        ));
        let index = indirect_heap_slot_index(address)
            .expect("an indirect value occupies a side-table slot");
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before + 1,
            "registering an indirect value adds one live entry"
        );
        assert_eq!(value.heap_address(), Some(address));
        assert_eq!(value.as_text(), Some("fallback"));
        let clone = value.clone();
        assert!(clone.ptr_eq(&value));
        assert_eq!(clone.type_name(), "text");
        drop(value);
        assert_eq!(clone.type_name(), "text");
        assert_eq!(
            indirect_heap_slot_index(address),
            Some(index),
            "a live clone keeps the side-table slot alive"
        );
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before + 1,
            "dropping one of two handles keeps the node registered"
        );
        drop(clone);
        assert_eq!(
            indirect_heap_slot_index(address),
            None,
            "the last drop releases the side-table slot"
        );
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before,
            "the last drop removes exactly one live entry"
        );
        unregister_indirect_heap_node(address as *const CycleCell);
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before,
            "releasing an already-released indirect value is a no-op"
        );

        // The `into_kind` teardown suppresses `CycleCell::drop`, so it must
        // release the indirect slot itself.
        let handle = HeapRc::new(CycleCell::new(ValueKind::Text(SmallString::from(
            "consume",
        ))));
        let address = HeapRc::as_ptr(&handle) as usize;
        let value = Value::from_word(Value::encode_heap_ptr_with_mode(
            HeapRc::into_raw(handle),
            true,
        ));
        indirect_heap_slot_index(address).expect("the consumed value occupies a slot");
        assert_eq!(INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst), before + 1);
        match value.into_kind() {
            ValueKind::Text(text) => assert_eq!(text.as_str(), "consume"),
            other => panic!("expected text, got {other:?}"),
        }
        assert_eq!(
            indirect_heap_slot_index(address),
            None,
            "into_kind releases the indirect slot"
        );
        assert_eq!(
            INDIRECT_HEAP_NODE_COUNT.load(Ordering::SeqCst),
            before,
            "into_kind removes exactly one live entry"
        );
    }

    #[test]
    fn edge_leak_snapshot_detects_a_leaked_indirect_side_table_entry() {
        if usize::BITS <= 51 {
            return;
        }
        let _serial = lock_indirect_table_tests();
        let baseline = leak_verification_snapshot();
        let address = (usize::MAX & !7) as u64;
        let pointer = address as usize as *const CycleCell;
        let _word = Value::encode_heap_ptr_with_mode(pointer, false);
        let _registration = IndirectRegistration(pointer);
        let current = leak_verification_snapshot();
        let report = LeakReport::between(baseline, current);

        assert_eq!(
            report.net_indirect_entries,
            1,
            "one leaked side-table entry must be counted: {}",
            report.summary()
        );
        assert!(!report.is_clean());
        let message = report
            .failure_message()
            .expect("a leaked indirect entry must fail the verifier");
        assert!(
            message.contains("TAG_HEAP_INDIRECT") && message.contains("entries=1"),
            "the failure must identify the unbalanced indirect side table: {message}"
        );
    }

    struct IndirectCounterGuard;

    impl Drop for IndirectCounterGuard {
        fn drop(&mut self) {
            INDIRECT_HEAP_NODE_COUNT.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn edge_leak_snapshot_detects_replaced_indirect_entry_at_same_address() {
        if usize::BITS <= 51 {
            return;
        }
        let _serial = lock_indirect_table_tests();
        let address = (usize::MAX & !7) as u64;
        let pointer = address as usize as *const CycleCell;
        let baseline = {
            let _word = Value::encode_heap_ptr_with_mode(pointer, false);
            let registration = IndirectRegistration(pointer);
            let snapshot = leak_verification_snapshot();
            unregister_indirect_heap_node(pointer);
            drop(registration);
            snapshot
        };
        let _word = Value::encode_heap_ptr_with_mode(pointer, false);
        let _registration = IndirectRegistration(pointer);
        let current = leak_verification_snapshot();
        let report = LeakReport::between(baseline, current);

        assert_eq!(
            report.net_indirect_entries,
            0,
            "replacing one entry at the same address has a zero signed net: {}",
            report.summary()
        );
        assert_eq!(report.new_indirect_entries, 1, "{}", report.summary());
        assert!(
            !report.is_clean(),
            "an entry replaced during the window must still fail even with zero net: {}",
            report.summary()
        );
    }

    #[test]
    fn edge_leak_snapshot_detects_an_unbalanced_indirect_counter() {
        let _serial = lock_indirect_table_tests();
        let baseline = leak_verification_snapshot();
        INDIRECT_HEAP_NODE_COUNT.fetch_add(1, Ordering::SeqCst);
        let _guard = IndirectCounterGuard;
        let current = leak_verification_snapshot();
        assert!(
            current.indirect_unbalanced,
            "a counter that disagrees with the side table must be flagged"
        );
        assert_ne!(
            current.indirect_counter, current.indirect_entries,
            "the mismatching counter and table counts must both be reported"
        );
        let report = LeakReport::between(baseline, current);
        assert!(!report.is_clean());
        let message = report
            .failure_message()
            .expect("an unbalanced counter must fail the verifier");
        assert!(
            message.contains("unbalanced=true"),
            "the failure must say the indirect side table is unbalanced: {message}"
        );
    }

    #[test]
    fn edge_leak_snapshot_stays_balanced_under_concurrent_indirect_updates() {
        if usize::BITS <= 51 {
            return;
        }
        let _serial = lock_indirect_table_tests();
        let top = (usize::MAX & !0xfff) as u64;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
        let workers: Vec<_> = (0..4u64)
            .map(|worker| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    for step in 0..1_000u64 {
                        let address = (top - (worker * 2_000 + step) * 8) as usize;
                        let pointer = address as *const CycleCell;
                        register_indirect_heap_node(pointer);
                        let _registration = IndirectRegistration(pointer);
                        unregister_indirect_heap_node(pointer);
                    }
                })
            })
            .collect();
        barrier.wait();

        let mut snapshots = 0;
        while !workers.iter().all(|worker| worker.is_finished()) {
            let snapshot = leak_verification_snapshot();
            assert!(
                !snapshot.indirect_unbalanced,
                "a concurrent registration must never look unbalanced: {}",
                snapshot.indirect_counter
            );
            assert_eq!(
                snapshot.indirect_counter, snapshot.indirect_entries,
                "counter and table must be observed from the same instant"
            );
            snapshots += 1;
        }
        for worker in workers {
            worker.join().expect("worker thread should finish");
        }
        assert!(
            snapshots > 0,
            "the snapshot loop must overlap the concurrent updates"
        );
        let final_snapshot = leak_verification_snapshot();
        assert!(
            !final_snapshot.indirect_unbalanced,
            "the side table must be balanced after every registration is released"
        );
    }

    #[test]
    fn edge_value_identity_requires_a_heap_allocation() {
        for scalar in [Value::Number(42.0), Value::YesNo(true), Value::Nothing()] {
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| value_identity(&scalar)));
            assert!(
                result.is_err(),
                "an inline scalar has no process-unique allocation identity"
            );
        }

        let list = Value::list(vec![Value::Number(1.0)]);
        let shared = list.clone();
        assert_eq!(
            value_identity(&list),
            value_identity(&shared),
            "clones of one heap value share its allocation identity"
        );
        let other = Value::list(vec![Value::Number(1.0)]);
        assert_ne!(
            value_identity(&list),
            value_identity(&other),
            "separately allocated values never share an identity"
        );
    }

    #[test]
    fn edge_heap_value_crosses_threads_with_shared_node() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Value>();

        let record = Value::record(Fields::new());
        let shared = record.clone();
        let type_name = std::thread::spawn(move || shared.type_name())
            .join()
            .expect("a heap value should cross a thread boundary");
        assert_eq!(type_name, "record");
        assert_eq!(record.type_name(), "record");
    }

    #[test]
    fn edge_inline_scalars_have_no_node_identity() {
        assert!(!Value::Number(1.0).ptr_eq(&Value::Number(1.0)));
        assert!(!Value::YesNo(true).ptr_eq(&Value::YesNo(true)));
        assert!(!Value::Nothing().ptr_eq(&Value::Nothing()));

        let nan = Value::Number(f64::NAN);
        assert!(
            !nan.ptr_eq(&nan.clone()),
            "canonical NaN must not gain node identity through inlining"
        );

        let list = Value::list(vec![Value::Number(1.0)]);
        assert!(
            list.ptr_eq(&list.clone()),
            "clones of one heap node still share its identity"
        );
        let other = Value::list(vec![Value::Number(1.0)]);
        assert!(!list.ptr_eq(&other));
        assert!(!Value::Number(1.0).ptr_eq(&list));
    }

    #[test]
    fn edge_unique_mutation_unwind_releases_exclusive_write_lock() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut value = Value::list(vec![Value::Number(1.0)]);
            let identity = value.heap_identity().expect("list has a heap node");
            let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
                value.with_unique_kind_mut(|_| panic!("simulated in-place mutation panic"));
            }))
            .is_err();
            assert!(panicked, "the simulated mutation should unwind");
            let weak = cycle_weak(&value).expect("a list has a weak cycle handle");
            assert!(
                weak.upgrade().is_some(),
                "an unwound mutation must clear WRITER_BIT so weak upgrades do not spin"
            );
            assert!(value.append(Value::Number(2.0)));
            assert_eq!(
                value.heap_identity(),
                Some(identity),
                "the node must be writable in place again after the guard unwinds"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_list_take_put_detaches_shell_until_restore() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut value = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
            let identity = value.heap_identity().expect("list has a heap node");
            let weak = cycle_weak(&value).expect("a list has a weak cycle handle");

            let items = value
                .take_unique_list_items()
                .expect("a unique list yields its storage");
            assert_eq!(items.len(), 2);
            assert!(
                weak.upgrade().is_none(),
                "a weak handle must not upgrade onto the detached empty shell"
            );
            std::thread::scope(|scope| {
                let weak = &weak;
                let upgraded = scope
                    .spawn(move || weak.upgrade().is_some())
                    .join()
                    .expect("the weak-upgrade probe thread should finish");
                assert!(
                    !upgraded,
                    "another thread must not upgrade a weak handle onto the detached shell"
                );
            });
            value
                .put_unique_list_items(items)
                .expect("restoring the detached shell succeeds");
            assert_eq!(value.heap_identity(), Some(identity));
            assert!(
                weak.upgrade().is_some(),
                "weak upgrades must work again once the shell is restored"
            );

            let mapped = value
                .into_mapped(|item| {
                    assert!(
                        weak.upgrade().is_none(),
                        "the transform closure runs while the shell is detached"
                    );
                    Ok(item)
                })
                .expect("unique map succeeds");
            assert_eq!(
                mapped.heap_identity(),
                Some(identity),
                "the detached shell must be restored instead of copied"
            );
            assert!(
                weak.upgrade().is_some(),
                "weak upgrades must work again after the consuming transform completes"
            );

            let err_value = Value::list(vec![Value::Number(3.0)]);
            let err_weak = cycle_weak(&err_value).expect("a list has a weak cycle handle");
            let failed = err_value.into_mapped(|_| {
                Err(Error::Runtime(
                    "simulated transform failure".to_string(),
                    Span::unknown(),
                ))
            });
            assert!(failed.is_err(), "the simulated transform must fail");
            assert!(
                err_weak.upgrade().is_none(),
                "a failed transform must drop the detached shell cleanly"
            );
        }
        crate::value::collect_cycles();
    }
}
