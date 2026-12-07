use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{NaiveDateTime, TimeDelta};

use crate::decimal::Decimal;
use indexmap::IndexMap;

use crate::bytecode::Chunk;
use crate::error::{Error, Result, Span};
use crate::parser::Stmt;
use crate::runtime::LruCache;

/// Field storage for records and objects.
///
/// `IndexMap` is used rather than `HashMap` so that field order is the order
/// the fields were inserted in. A `HashMap` iterates in an arbitrary, per-map
/// random order, which made `say` and `json.stringify` emit the same record
/// differently on every run.
pub type Fields = IndexMap<String, Value>;

/// One lexical scope's bindings, captured when a function value was declared.
///
/// `IndexMap` for the same reason [`Fields`] uses it: a captured scope's field
/// order must not vary between runs, so two closures that closed over equal
/// bindings always compare equal.
pub type CapturedScope = IndexMap<String, Value>;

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
        }
    }

    /// Gives this function a memory of `capacity` entries, if it has none yet.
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
        let cache = self.cache.get()?;
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.get(args)
    }

    /// Records `value` as this function's answer for `args`.
    pub fn remember(&self, args: &[Value], value: Value) {
        let Some(cache) = self.cache.get() else {
            return;
        };
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(args, value);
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
        self.name == other.name && self.params == other.params && self.captured == other.captured
    }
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
    match value.kind() {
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
        }
        ValueKind::List(items) => {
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
    }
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
    match value.kind() {
        ValueKind::Number(n) => Ok(*n),
        other => Err(Error::Runtime(
            format!(
                "The '{}' value of a range loop must be a number, but it is {}",
                argument,
                other.type_name()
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
    match value.kind() {
        ValueKind::List(items) => Ok(items.clone()),
        other => Err(Error::Runtime(
            format!(
                "The 'for each' loop needs a list to draw its values from, but it was given {}",
                other.type_name()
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
    let count = match value.kind() {
        ValueKind::Number(n) => *n,
        _ => return Ok(0),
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

/// The variants a [`Value`] can hold.
///
/// This is the full tagged representation, and it is deliberately not the type
/// a program or the VM stores. A [`Value`] is one machine word: a shared pointer
/// to one of these, so every stack slot, list element and record field is eight
/// bytes rather than the width of the widest payload. `ValueKind` exists only so
/// the variant data has a home behind that pointer.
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
}

/// A Redblue runtime value: one machine word.
///
/// The variants live behind a shared pointer in [`ValueKind`], so
/// `size_of::<Value>()` is the width of a pointer (eight bytes on the supported
/// 64-bit targets) regardless of how wide an individual payload is. The handle
/// is an [`Arc`] rather than a `Box` so reading a binding clones the handle: a
/// refcount increment with no payload copy, whatever the variant. Copy-on-write
/// is preserved by cloning the shared `ValueKind` through [`Arc::make_mut`]
/// before the one writer, [`Value::append`], mutates it.
///
/// The trade-off is deliberate and measurable: constructing any value,
/// including a scalar, allocates one `Arc` control block and `ValueKind`, while
/// reading it is a refcount clone rather than the 112-byte copy the pre-phase
/// inline enum performed. That is why the shipped benchmarks compare the whole
/// tree against the pre-phase tree instead of assuming allocation alone decides
/// the result; the raw alternating-run medians are in
/// `docs/PERFORMANCE_HISTORY.md` §3. An `Rc` would remove the atomic traffic
/// but cannot be used here: a [`crate::interpreter::Vm`] carrying `Value`s is
/// moved to the sized interpreter thread, so `Value` must be `Send`.
///
/// Every constructor below is named after the variant it builds, so
/// `Value::Number(1.0)` and `Value::Text(..)` read exactly as they did when
/// `Value` was the enum itself.
#[derive(Clone)]
pub struct Value(Arc<ValueKind>);

/// Lets a `match` on `Option<Value>` or `Option<&Value>` see the variants, so a
/// pattern reads `Some(ValueKind::Text(..))` just as `Some(Value::Text(..))`
/// did when `Value` was the enum itself.
pub trait ValueKindOption {
    type Output;
    fn kind(self) -> Self::Output;
}

impl<'a> ValueKindOption for Option<&'a Value> {
    type Output = Option<&'a ValueKind>;
    fn kind(self) -> Self::Output {
        self.map(Value::kind)
    }
}

impl<'a> ValueKindOption for Option<&'a mut Value> {
    type Output = Option<&'a mut ValueKind>;
    /// A mutable borrow, so this has write intent: it goes through
    /// [`Value::kind_mut`] and copies a shared variant before handing out the
    /// `&mut`. A caller that only wants to *read* a variant must take the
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
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self.kind(), other.kind()) {
            (ValueKind::Nothing, ValueKind::Nothing) => true,
            (ValueKind::Number(left), ValueKind::Number(right)) => left == right,
            (ValueKind::Text(left), ValueKind::Text(right)) => left == right,
            (ValueKind::YesNo(left), ValueKind::YesNo(right)) => left == right,
            (ValueKind::List(left), ValueKind::List(right)) => left == right,
            (ValueKind::Record(left), ValueKind::Record(right)) => left == right,
            (ValueKind::Object(object), ValueKind::Text(text)) => {
                crate::path::object_text(&object.name, &object.fields) == Some(text.as_str())
            }
            (ValueKind::Text(text), ValueKind::Object(object)) => {
                crate::path::object_text(&object.name, &object.fields) == Some(text.as_str())
            }
            (ValueKind::Object(left), ValueKind::Object(right)) => {
                if left.name == "deque" && right.name == "deque" {
                    if let Some(equal) = crate::runtime::deques_equal(self, other) {
                        return equal;
                    }
                }
                left.name == right.name && left.fields == right.fields
            }
            (ValueKind::Function(left), ValueKind::Function(right)) => left == right,
            (ValueKind::Builtin(left), ValueKind::Builtin(right)) => left == right,
            (ValueKind::Date(left), ValueKind::Date(right)) => left == right,
            (ValueKind::Duration(left), ValueKind::Duration(right)) => left == right,
            (ValueKind::Decimal(left), ValueKind::Decimal(right)) => left == right,
            _ => false,
        }
    }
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
/// by cloning the handle, write through [`Arc::make_mut`] and never through
/// `&mut`**. A `&mut Vec` reaching an element of a shared list is the one way
/// to make a change a program cannot see through the name it made it with.
pub type Shared<T> = std::sync::Arc<T>;

/// How many bytes a [`SmallString`] can hold without allocating.
pub const SMALL_STRING_CAPACITY: usize = 24;

/// How many items a [`SmallList`] can hold without allocating.
pub const SMALL_LIST_CAPACITY: usize = 4;

/// A text value that keeps short UTF-8 strings inline instead of on the heap.
///
/// A short string does not need the `String` buffer it used to own: the bytes
/// fit in the [`ValueKind`] that is already allocated behind the [`Value`]
/// handle, so the second allocation every `Value::Text` used to perform is
/// gone. A string longer than [`SMALL_STRING_CAPACITY`] falls back to owning a
/// `String`, so large text keeps the same storage it always had.
///
/// The inline variant only stores whole byte strings, so it never splits a
/// multi-byte character: a string is inlined by byte length, and the bytes are
/// copied verbatim. Equality, ordering and every string method compare the
/// same `str` whichever variant holds it.
#[derive(Clone)]
pub enum SmallString {
    /// Bytes stored directly in the value, up to [`SMALL_STRING_CAPACITY`].
    Inline {
        /// The UTF-8 bytes, used up to `len`.
        bytes: [u8; SMALL_STRING_CAPACITY],
        /// How many bytes are live.
        len: u8,
    },
    /// A string too long to fit inline.
    Heap(String),
}

impl SmallString {
    /// The text, whichever variant holds it.
    pub fn as_str(&self) -> &str {
        match self {
            SmallString::Inline { bytes, len } => {
                // The only way to build an inline value is from a `&str`, so
                // the live prefix is always valid UTF-8.
                std::str::from_utf8(&bytes[..*len as usize])
                    .expect("inline text is copied from valid UTF-8")
            }
            SmallString::Heap(text) => text.as_str(),
        }
    }

    /// Whether this text is stored inline rather than on the heap.
    pub fn is_inline(&self) -> bool {
        matches!(self, SmallString::Inline { .. })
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
            let mut bytes = [0u8; SMALL_STRING_CAPACITY];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            SmallString::Inline {
                bytes,
                len: text.len() as u8,
            }
        } else {
            SmallString::Heap(text.to_string())
        }
    }
}

impl From<String> for SmallString {
    fn from(text: String) -> Self {
        if text.len() <= SMALL_STRING_CAPACITY {
            SmallString::from(text.as_str())
        } else {
            SmallString::Heap(text)
        }
    }
}

impl From<&String> for SmallString {
    fn from(text: &String) -> Self {
        SmallString::from(text.as_str())
    }
}

impl From<SmallString> for String {
    fn from(text: SmallString) -> Self {
        match text {
            SmallString::Inline { .. } => text.as_str().to_string(),
            SmallString::Heap(text) => text,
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

/// One heap-allocated placeholder used to fill the unused slots of an inline
/// list. Cloning it is a refcount increment, so filling a small list does not
/// allocate.
fn nothing_handle() -> Value {
    static NOTHING: OnceLock<Value> = OnceLock::new();
    NOTHING.get_or_init(Value::Nothing).clone()
}

/// A list that keeps up to [`SMALL_LIST_CAPACITY`] items inline.
///
/// Like [`SmallString`], the inline variant removes the storage allocation for
/// small lists; a list with more items keeps the shared `Vec` that gives the
/// copy-on-write behaviour its cheap reads. `Deref` to a slice means every read
/// sees the same items whichever variant holds them.
#[derive(Clone)]
pub enum SmallList {
    /// Items stored directly in the value, used up to `len`.
    Inline {
        /// The live items, then placeholder handles in the unused slots.
        items: [Value; SMALL_LIST_CAPACITY],
        /// How many leading slots are live.
        len: u8,
    },
    /// A list too long to fit inline, shared with every copy of the value.
    Heap(Shared<Vec<Value>>),
}

impl SmallList {
    /// A list holding `items`, inline when it is short enough.
    pub fn new(items: Vec<Value>) -> Self {
        if items.len() <= SMALL_LIST_CAPACITY {
            let len = items.len();
            let mut slots: [Value; SMALL_LIST_CAPACITY] = std::array::from_fn(|_| nothing_handle());
            for (slot, item) in slots.iter_mut().zip(items) {
                *slot = item;
            }
            SmallList::Inline {
                items: slots,
                len: len as u8,
            }
        } else {
            SmallList::Heap(Shared::new(items))
        }
    }

    /// The items, whichever variant holds them.
    pub fn as_slice(&self) -> &[Value] {
        match self {
            SmallList::Inline { items, len } => &items[..*len as usize],
            SmallList::Heap(items) => items.as_slice(),
        }
    }

    /// Whether this list is stored inline rather than on the heap.
    pub fn is_inline(&self) -> bool {
        matches!(self, SmallList::Inline { .. })
    }

    /// A process-unique address for cycle detection.
    ///
    /// A heap-backed list is identified by its shared `Vec` allocation, so two
    /// handles to the same storage agree. An inline list is identified by the
    /// `ValueKind` that holds it, which is stable for as long as the value is.
    pub fn identity(&self) -> usize {
        match self {
            SmallList::Inline { .. } => self as *const SmallList as usize,
            SmallList::Heap(items) => Arc::as_ptr(items) as *const () as usize,
        }
    }

    /// The number of items.
    pub fn len(&self) -> usize {
        self.as_slice().len()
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
        match self {
            SmallList::Inline { items, len } => {
                if *len == 0 {
                    return None;
                }
                *len -= 1;
                Some(std::mem::replace(
                    &mut items[*len as usize],
                    nothing_handle(),
                ))
            }
            SmallList::Heap(items) => Shared::make_mut(items).pop(),
        }
    }

    /// Appends `value`, growing inline storage until it spills to the heap.
    ///
    /// A heap-backed list keeps the copy-on-write rule: when another handle to
    /// the `Vec` still exists, `Arc::make_mut` clones it before writing, so the
    /// append is never visible through another binding.
    pub fn push(&mut self, value: Value) {
        match self {
            SmallList::Inline { items, len } => {
                let used = *len as usize;
                if used < SMALL_LIST_CAPACITY {
                    items[used] = value;
                    *len += 1;
                } else {
                    let mut grown = Vec::with_capacity(used + 1);
                    grown.extend(items.iter().cloned());
                    grown.push(value);
                    *self = SmallList::Heap(Shared::new(grown));
                }
            }
            SmallList::Heap(items) => Shared::make_mut(items).push(value),
        }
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
            SmallList::new((*items).clone())
        } else {
            SmallList::Heap(items)
        }
    }
}

impl PartialEq for SmallList {
    fn eq(&self, other: &Self) -> bool {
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
    /// The variant this value holds, borrowed.
    pub fn kind(&self) -> &ValueKind {
        &self.0
    }

    /// The variant this value holds, mutably.
    ///
    /// The handle is shared, so this copies the variant first when another
    /// handle still refers to it. That is what keeps a write through one binding
    /// from reaching a clone, and it is why the only writer goes through
    /// [`Value::append`] rather than holding onto a `&mut` across a read.
    pub fn kind_mut(&mut self) -> &mut ValueKind {
        Arc::make_mut(&mut self.0)
    }

    /// The variants a slice of values holds, borrowed in order.
    ///
    /// Slice patterns need a slice of the same element type, and the variants
    /// are behind each value's pointer, so this collects their borrows. The
    /// original slice stays available for bindings that need a `&Value`.
    pub(crate) fn kinds(values: &[Value]) -> Vec<&ValueKind> {
        values.iter().map(Value::kind).collect()
    }

    /// Wraps a variant behind the one-word handle.
    pub fn from_kind(kind: ValueKind) -> Value {
        Value(Arc::new(kind))
    }

    /// The variant this value holds, moved out of the handle.
    ///
    /// When this value holds the last handle the variant moves without copying.
    /// When another handle still shares it the variant is cloned, because the
    /// caller asked to own one and the other binding must keep its value.
    pub fn into_kind(self) -> ValueKind {
        match Arc::try_unwrap(self.0) {
            Ok(kind) => kind,
            Err(shared) => (*shared).clone(),
        }
    }

    /// The `nothing` value.
    pub fn Nothing() -> Value {
        Value::from_kind(ValueKind::Nothing)
    }

    /// A number, as a `f64`.
    pub fn Number(number: f64) -> Value {
        Value::from_kind(ValueKind::Number(number))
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
        Value::from_kind(ValueKind::YesNo(flag))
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

    /// A list holding `items`.
    pub fn list(items: Vec<Value>) -> Value {
        Value::List(SmallList::new(items))
    }

    /// A record holding `fields`.
    pub fn record(fields: Fields) -> Value {
        Value::Record(Shared::new(fields))
    }

    /// An object of type `name` holding `fields`.
    pub fn object(name: String, fields: Fields) -> Value {
        Value::Object(Box::new(ObjectValue {
            name,
            fields: Shared::new(fields),
        }))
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
        match self.kind_mut() {
            ValueKind::List(items) => {
                items.push(value);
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
        match self.kind_mut() {
            ValueKind::Record(fields) => {
                Shared::make_mut(fields).insert(name.to_string(), value);
                true
            }
            ValueKind::Object(object) => {
                Shared::make_mut(&mut object.fields).insert(name.to_string(), value);
                true
            }
            _ => false,
        }
    }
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
/// variant name. It is now a one-word handle, and delegating keeps that output
/// identical for every caller that renders a `Value` with `{:?}`.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind().fmt(f)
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
                let fields: Vec<String> = fields
                    .iter()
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
        self.kind().type_name()
    }

    pub fn is_truthy(&self) -> bool {
        self.kind().is_truthy()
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
        }
    }
}
