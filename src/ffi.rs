//! The opt-in bridge to native shared libraries.
//!
//! A Redblue program has no native call surface by default, and this module is
//! the one place it can ask for one. It is **denied unless the run was started
//! with `--allow-ffi`**, and unlike the read, write and network capabilities —
//! which stay ambient when no sandbox is installed, because every existing
//! program already had them — `ffi` has no compatibility mode. A native call is
//! authority a program never had, so it is opt-in and cannot be inherited.
//!
//! Three stages, each of which refuses what it cannot check:
//!
//! | Call | What it does |
//! |---|---|
//! | `ffi.open(path)` | Checks that `path` names a regular file and hands back an opaque **library** handle |
//! | `ffi.symbol(library, name)` | Checks that the name is a C identifier and hands back an opaque **symbol** handle |
//! | `ffi.call(symbol, signature, arguments)` | Parses the C signature, type-checks every argument against it, and then refuses because this build has no native invocation stage yet |
//! | `ffi.close(handle)` | Marks a handle closed; using it afterwards is a clean error |
//!
//! **Handles are records that only match the registry while they are live.**
//! Each one carries the kind it is, a registry id and the serial the registry
//! issued for that slot. Every call validates all three against the live
//! entries, so an edited id, a record that names no live slot, a handle whose
//! slot was recycled and a handle used after `ffi.close` are all refused as a
//! `Runtime` error rather than reaching a dangling pointer. A symbol belongs to
//! the library it was looked up in, so closing the library closes the symbol
//! with it. There is no `unsafe` in this module and no address is ever exposed
//! to the program.
//!
//! The serial is a per-process counter, not a secret: it is printed in the
//! handle record like every other field, and uniqueness — not secrecy — is what
//! keeps a stale handle from naming a recycled slot. A record a program rebuilds
//! from a handle it was given therefore names that same live slot and validates;
//! a record naming an id or token this process never issued does not.
//!
//! **What is not implemented.** The signature is parsed and every argument is
//! checked against it, but `ffi.call` does not yet marshal the call or map the
//! shared library's code into the process. It refuses by name instead of
//! answering a value it did not compute. That is the next stage of the bridge,
//! not a hidden fallback: nothing here silently substitutes a Rust fast path for
//! the native call the program asked for.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::error::{Error, Result, Span};
use crate::value::{Fields, Value, ValueKind};

/// The most parameters one signature may name.
///
/// A bound rather than a guess: it caps the work a malformed declaration can
/// make the parser do and keeps the arity error a sentence rather than a list
/// of hundreds of missing arguments.
const MAX_PARAMETERS: usize = 16;

/// The longest symbol name the bridge accepts.
const MAX_SYMBOL_LENGTH: usize = 256;

/// The most live handles one process may hold at once.
///
/// The registry is process-global because handles are opaque to the run and
/// shared across embedded invocations, so it has to have a ceiling: a program
/// that opens libraries in a loop must not grow it without bound for the
/// lifetime of the host process. Closed slots are reused, so closing handles
/// makes room again without ids ever shifting under a live record.
const MAX_HANDLES: usize = 1024;

/// The field a handle record uses to say what it is.
const HANDLE_MARKER: &str = "ffi";
/// The field carrying the registry id.
const HANDLE_ID: &str = "id";
/// The field carrying the serial the registry issued for the handle's slot.
const HANDLE_TOKEN: &str = "token";
/// The field naming the handle's kind.
const HANDLE_KIND: &str = "kind";

/// One C primitive the bridge can marshal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primitive {
    /// No value, as an answer only.
    Void,
    /// A 32-bit signed integer.
    Int,
    /// A 64-bit signed integer.
    Long,
    /// A 32-bit float.
    Float,
    /// A 64-bit float.
    Double,
    /// A NUL-terminated C string.
    CharPointer,
    /// An untyped pointer: `nothing` is null, or a pointer handle.
    VoidPointer,
    /// A C boolean.
    Bool,
}

impl Primitive {
    /// The spelling a signature writes.
    pub fn spelling(self) -> &'static str {
        match self {
            Primitive::Void => "void",
            Primitive::Int => "int",
            Primitive::Long => "long",
            Primitive::Float => "float",
            Primitive::Double => "double",
            Primitive::CharPointer => "char*",
            Primitive::VoidPointer => "void*",
            Primitive::Bool => "bool",
        }
    }

    /// Every spelling a signature may write, in one message.
    pub fn vocabulary() -> &'static str {
        "void, int, long, float, double, char*, void*, bool"
    }
}

/// A parsed C signature: one answer type and the parameter types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    /// What the call answers.
    pub answer: Primitive,
    /// What the call takes, in order.
    pub parameters: Vec<Primitive>,
}

impl Signature {
    /// The signature as a program wrote it, normalised for a message.
    pub fn spelling(&self) -> String {
        let parameters: Vec<&str> = self.parameters.iter().map(|p| p.spelling()).collect();
        format!("{}({})", self.answer.spelling(), parameters.join(", "))
    }
}

/// How much of a signature a refusal message quotes.
///
/// A signature is refused *while* it is read — the parameter bound stops at the
/// seventeenth — so a message that quoted the whole declaration would make the
/// message proportional to the input it refused: a thousand-parameter
/// declaration would produce a thousand-parameter error text. The first 64 bytes
/// are enough to recognise which declaration was refused.
const QUOTE_LIMIT: usize = 64;

/// `text`, shortened to a readable quote for a refusal message.
///
/// Truncation lands on a character boundary, so a declaration written in a
/// script outside ASCII is quoted as whole characters rather than as a byte
/// sequence that is not text.
fn quote(text: &str) -> String {
    let mut end = QUOTE_LIMIT.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < text.len() {
        format!("{}…", &text[..end])
    } else {
        text.to_string()
    }
}

/// Parses a C signature such as `int(char*, int)`.
///
/// Strict on purpose: every spelling it does not understand is refused with a
/// message that names the signature and what is wrong with it, because a
/// signature the bridge silently guessed at is a call whose arguments are
/// marshalled into the wrong registers.
pub fn parse_signature(text: &str) -> std::result::Result<Signature, String> {
    let trimmed = text.trim();
    let quoted = quote(trimmed);
    if trimmed.is_empty() {
        return Err(
            "the signature is empty; write it as `int(int, char*)`, or `void()` for \
             a call that takes nothing"
                .to_string(),
        );
    }
    let Some(open) = trimmed.find('(') else {
        return Err(format!(
            "the signature `{quoted}` has no argument list; write it as `int(int)`, \
             or `void()` for a call that takes nothing"
        ));
    };
    let Some(close) = trimmed.rfind(')') else {
        return Err(format!(
            "the signature `{quoted}` has no closing `)`; write it as `int(int)`"
        ));
    };
    if close != trimmed.len() - 1 || close < open {
        return Err(format!(
            "the signature `{quoted}` has text after its closing `)` or a `)` before \
             its `(`; write it as `int(int, char*)`"
        ));
    }
    let answer_text = &trimmed[..open];
    let answer = parse_primitive(answer_text, trimmed)?;
    if answer == Primitive::Void && answer_text.trim() != "void" {
        return Err(format!(
            "the signature `{quoted}` is malformed; write it as `void()` for a call \
             that answers nothing"
        ));
    }

    let list = &trimmed[open + 1..close];
    let mut parameters = Vec::new();
    if !list.trim().is_empty() {
        for parameter in list.split(',') {
            let parameter = parameter.trim();
            if parameter.is_empty() {
                return Err(format!(
                    "the signature `{quoted}` has an empty parameter; write `void()` \
                     for a call that takes nothing, and drop the extra comma"
                ));
            }
            let primitive = parse_primitive(parameter, trimmed)?;
            if primitive == Primitive::Void {
                return Err(format!(
                    "the signature `{quoted}` names `void` as a parameter; void is an \
                     answer type only, because a parameter that carries no value cannot \
                     be passed"
                ));
            }
            parameters.push(primitive);
            // Checked as each parameter is read rather than after the whole
            // list is materialised: a signature with a thousand commas must not
            // make the parser build a thousand entries before refusing it.
            if parameters.len() > MAX_PARAMETERS {
                return Err(format!(
                    "the signature `{quoted}` names more than {MAX_PARAMETERS} \
                     parameters; the bridge marshals at most {MAX_PARAMETERS}"
                ));
            }
        }
    }
    Ok(Signature { answer, parameters })
}

/// One type spelling inside a signature.
fn parse_primitive(text: &str, whole: &str) -> std::result::Result<Primitive, String> {
    // `char *` and `char*` are the same C type, and a signature a person typed
    // by hand may carry either spacing. Only the space before the star is
    // normalised; anything else has to be one of the listed spellings.
    let compact = text.trim().replace(" *", "*");
    let primitive = match compact.as_str() {
        "void" => Primitive::Void,
        "int" => Primitive::Int,
        "long" => Primitive::Long,
        "float" => Primitive::Float,
        "double" => Primitive::Double,
        "char*" => Primitive::CharPointer,
        "void*" => Primitive::VoidPointer,
        "bool" => Primitive::Bool,
        _ => {
            return Err(format!(
                "the signature `{}` names `{}`, which is not a C type the bridge \
                 marshals; it accepts {}",
                quote(whole),
                quote(text.trim()),
                Primitive::vocabulary()
            ))
        }
    };
    Ok(primitive)
}

/// The kind of thing a handle names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleKind {
    /// A shared library `ffi.open` was given.
    Library,
    /// A symbol looked up in a library.
    Symbol,
    /// An untyped pointer, which no shipped call hands out yet.
    Pointer,
}

impl HandleKind {
    fn field(self) -> &'static str {
        match self {
            HandleKind::Library => "library",
            HandleKind::Symbol => "symbol",
            HandleKind::Pointer => "pointer",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            HandleKind::Library => "library",
            HandleKind::Symbol => "symbol",
            HandleKind::Pointer => "pointer",
        }
    }
}

/// One handle the process has handed out.
struct Entry {
    kind: HandleKind,
    /// The label a message can print: the library path or the symbol name.
    label: String,
    /// The serial issued to this slot, so a record left over from a recycled
    /// slot cannot name the handle that now occupies it.
    token: String,
    /// For a symbol: the library it was looked up in and that library's serial,
    /// so a symbol cannot outlive the library even when the slot is reused.
    owner: Option<(usize, String)>,
    live: bool,
}

/// Every handle this process has handed out, in id order.
///
/// A `Mutex<Vec<Entry>>` rather than a `HashMap` so an id is a small integer and
/// iteration is deterministic; the id is the index, and the token is what
/// actually authorises a handle.
static REGISTRY: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// The next token to hand out.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// A fresh serial, distinct from every other one this process has issued.
///
/// A counter rather than a process id: a handle is a value a program can print,
/// so the serial it carries has to be the same on every run of the same
/// program. Uniqueness, not secrecy, is what keeps a stale handle from naming a
/// recycled slot.
fn next_token() -> String {
    NEXT_TOKEN.fetch_add(1, Ordering::Relaxed).to_string()
}

/// Registers one handle and answers the value a program receives.
///
/// A closed slot is reused before the registry grows, keeping the id space
/// bounded. A stale handle from that slot still carries the old token, so it
/// is refused by the registry token check rather than becoming live again.
fn register(
    call: &str,
    kind: HandleKind,
    label: String,
    owner: Option<(usize, String)>,
    span: Span,
) -> Result<Value> {
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    register_in(&mut registry, call, kind, label, owner, span)
}

/// Registers one handle in `registry`, which the caller already holds locked.
///
/// Split out of [`register`] so `ffi.symbol` can validate its library and
/// register the symbol under one critical section, rather than releasing the
/// lock that validated the library before the symbol records it as its owner.
fn register_in(
    registry: &mut Vec<Entry>,
    call: &str,
    kind: HandleKind,
    label: String,
    owner: Option<(usize, String)>,
    span: Span,
) -> Result<Value> {
    let token = next_token();
    let entry = Entry {
        kind,
        label: label.clone(),
        token: token.clone(),
        owner,
        live: true,
    };
    let id = if let Some(index) = registry.iter().position(|slot| !slot.live) {
        registry[index] = entry;
        index
    } else {
        if registry.len() >= MAX_HANDLES {
            return Err(Error::Runtime(
                format!(
                    "{call}: this process already holds {MAX_HANDLES} live handles; \
                     close one before opening another"
                ),
                span,
            ));
        }
        let index = registry.len();
        registry.push(entry);
        index
    };
    Ok(handle_value(kind, id, &token, label))
}

/// The record a program sees for a handle.
fn handle_value(kind: HandleKind, id: usize, token: &str, label: String) -> Value {
    let mut fields = Fields::new();
    fields.insert(HANDLE_MARKER.to_string(), Value::Text("handle".to_string()));
    fields.insert(
        HANDLE_KIND.to_string(),
        Value::Text(kind.field().to_string()),
    );
    fields.insert(HANDLE_ID.to_string(), Value::Number(id as f64));
    fields.insert(HANDLE_TOKEN.to_string(), Value::Text(token.to_string()));
    fields.insert(
        match kind {
            HandleKind::Library => "path",
            HandleKind::Symbol => "name",
            HandleKind::Pointer => "address",
        }
        .to_string(),
        Value::Text(label),
    );
    Value::record(fields)
}

/// The record's text field `name`, if it has one.
fn text_field<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    match fields.get(name).and_then(Value::kind_ref) {
        Some(ValueKind::Text(text)) => Some(text.as_str()),
        _ => None,
    }
}

/// The handle record's kind, if the value looks like a handle at all.
fn handle_kind_of(value: &Value) -> Option<HandleKind> {
    let Some(ValueKind::Record(fields)) = value.kind_ref() else {
        return None;
    };
    if text_field(fields, HANDLE_MARKER)? != "handle" {
        return None;
    }
    match text_field(fields, HANDLE_KIND)? {
        "library" => Some(HandleKind::Library),
        "symbol" => Some(HandleKind::Symbol),
        "pointer" => Some(HandleKind::Pointer),
        _ => None,
    }
}

/// How a message names the value it was handed instead of a handle.
fn given(value: &Value) -> String {
    match handle_kind_of(value) {
        Some(kind) => format!("a {} handle", kind.noun()),
        None => value.type_name().to_string(),
    }
}

/// The identity a handle record was validated against.
///
/// The slot, the serial the registry issued for it, the kind the registry
/// recorded and the label a message can print. Every field is read under the
/// registry lock, so a caller that has to act on the slot can re-check this
/// identity against the same lock instead of trusting a second lookup.
struct HandleRef {
    id: usize,
    token: String,
    kind: HandleKind,
    label: String,
}

/// Validates `value` as a handle of `want` kind and answers its identity.
///
/// A symbol must still have a live owner library for a use of it to mean
/// anything, so the owner link is checked here. `ffi.close` is the one caller
/// that does not want that check: releasing a symbol must never require its
/// library to still be open.
fn handle_of(call: &str, value: &Value, want: HandleKind, span: Span) -> Result<HandleRef> {
    handle_of_with(call, value, want, span, true)
}

/// Validates `value` as a handle of `want` kind, optionally refusing a symbol
/// whose owner library is no longer live.
fn handle_of_with(
    call: &str,
    value: &Value,
    want: HandleKind,
    span: Span,
    require_live_owner: bool,
) -> Result<HandleRef> {
    let registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    validate_in(&registry, call, value, want, span, require_live_owner)
}

/// Validates `value` against `registry`, which the caller already holds locked.
///
/// Split out of [`handle_of_with`] so a caller that must act on the slot — close
/// it, or attach a symbol to it — can validate and act under **one** critical
/// section instead of releasing the lock between the check and the use.
fn validate_in(
    registry: &[Entry],
    call: &str,
    value: &Value,
    want: HandleKind,
    span: Span,
    require_live_owner: bool,
) -> Result<HandleRef> {
    let wanted = format!("a {} handle", want.noun());
    let Some(actual) = handle_kind_of(value) else {
        return Err(Error::Runtime(
            format!("{call} requires {wanted}, but was given {}", given(value)),
            span,
        ));
    };
    let Some(ValueKind::Record(fields)) = value.kind_ref() else {
        return Err(Error::Runtime(
            format!("{call} requires {wanted}, but was given {}", given(value)),
            span,
        ));
    };
    let id = match fields.get(HANDLE_ID).map(Value::kind) {
        Some(ValueKind::Number(number))
            if number.is_finite() && number.fract() == 0.0 && number >= 0.0 =>
        {
            number as usize
        }
        _ => {
            return Err(Error::Runtime(
                format!(
                    "{call} requires {wanted}, but was given a handle whose id is not a \
                     slot number this process issued"
                ),
                span,
            ))
        }
    };
    let Some(token) = text_field(fields, HANDLE_TOKEN) else {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but was given a handle with no token; the \
                 token is the serial the registry issued for that slot"
            ),
            span,
        ));
    };
    let Some(entry) = registry.get(id) else {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but was given a handle this process never \
                 issued (id {id})"
            ),
            span,
        ));
    };
    if !entry.live {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but that handle is closed; open it again with \
                 ffi.open"
            ),
            span,
        ));
    }
    if entry.token != token {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but was given a handle whose token is not the \
                 serial this process issued for id {id}; an edited token does not name a \
                 live handle"
            ),
            span,
        ));
    }
    // The registry's kind is the authority, not the record's: a program can edit
    // a record's `kind` field, and a library handle relabelled `symbol` must not
    // become one.
    if actual != entry.kind {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but was given a handle whose kind was edited; \
                 the registry's kind is the authority, so a record relabelled by hand is \
                 not a handle of that kind"
            ),
            span,
        ));
    }
    if entry.kind != want {
        return Err(Error::Runtime(
            format!(
                "{call} requires {wanted}, but was given a {} handle",
                entry.kind.noun()
            ),
            span,
        ));
    }
    // A symbol is tied to the library it was looked up in. Closing the library
    // tombstones its slot and clears its serial, and a recycled slot carries a
    // new serial, so this check rejects both.
    if require_live_owner {
        if let Some((owner, owner_token)) = &entry.owner {
            let library_is_live = matches!(
                registry.get(*owner),
                Some(library) if library.live && &library.token == owner_token
            );
            if !library_is_live {
                return Err(Error::Runtime(
                    format!(
                        "{call} requires {wanted}, but that symbol's library is closed; open \
                         the library again with ffi.open"
                    ),
                    span,
                ));
            }
        }
    }
    Ok(HandleRef {
        id,
        token: token.to_string(),
        kind: entry.kind,
        label: entry.label.clone(),
    })
}

/// Whether `text` is a C identifier, which is what `dlsym` takes.
fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// `ffi.open(path)` — a library handle for a path that names a regular file.
///
/// The capability check is first: nothing about the path is read, and no
/// handle is created, until the run has been granted `--allow-ffi`.
pub fn open(path_value: &Value, span: Span) -> Result<Value> {
    crate::capability::check_ffi("ffi.open", span)?;
    let Some(path) = crate::path::text_of(path_value) else {
        return Err(Error::Runtime(
            format!(
                "ffi.open requires a text path to a shared library, but was given {}",
                path_value.type_name()
            ),
            span,
        ));
    };
    if path.is_empty() {
        return Err(Error::Runtime(
            "ffi.open requires a path, but was given an empty one".to_string(),
            span,
        ));
    }
    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::Runtime(format!("ffi.open: cannot open '{path}': {error}"), span)
    })?;
    if !metadata.is_file() {
        return Err(Error::Runtime(
            format!("ffi.open: cannot open '{path}': it is not a regular file"),
            span,
        ));
    }
    register(
        "ffi.open",
        HandleKind::Library,
        path.to_string(),
        None,
        span,
    )
}

/// `ffi.symbol(library, name)` — a symbol handle for a C identifier.
pub fn symbol(library: &Value, name: &Value, span: Span) -> Result<Value> {
    crate::capability::check_ffi("ffi.symbol", span)?;
    // The library is validated, its owner link is read and the symbol is
    // registered under one lock. Releasing it in between would let a concurrent
    // close free the library slot that the new symbol records as its owner.
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let owner = validate_in(
        &registry,
        "ffi.symbol",
        library,
        HandleKind::Library,
        span,
        true,
    )?;
    let Some(name) = crate::path::text_of(name) else {
        return Err(Error::Runtime(
            format!(
                "ffi.symbol requires a text symbol name, but was given {}",
                name.type_name()
            ),
            span,
        ));
    };
    if name.is_empty() {
        return Err(Error::Runtime(
            "ffi.symbol requires a symbol name, but was given an empty one".to_string(),
            span,
        ));
    }
    if name.len() > MAX_SYMBOL_LENGTH {
        return Err(Error::Runtime(
            format!(
                "ffi.symbol: '{name}' is {} bytes long; a symbol name is at most \
                 {MAX_SYMBOL_LENGTH}",
                name.len()
            ),
            span,
        ));
    }
    if !is_identifier(name) {
        return Err(Error::Runtime(
            format!(
                "ffi.symbol: '{name}' is not a C identifier; a symbol name is letters, \
                 digits and underscores, and does not start with a digit"
            ),
            span,
        ));
    }
    register_in(
        &mut registry,
        "ffi.symbol",
        HandleKind::Symbol,
        format!("{}:{name}", owner.label),
        Some((owner.id, owner.token)),
        span,
    )
}

/// `ffi.call(symbol, signature, arguments)` — validate, then refuse the call.
pub fn call(symbol: &Value, signature: &Value, arguments: &Value, span: Span) -> Result<Value> {
    crate::capability::check_ffi("ffi.call", span)?;
    let validated = handle_of("ffi.call", symbol, HandleKind::Symbol, span)?;
    let Some(text) = crate::path::text_of(signature) else {
        return Err(Error::Runtime(
            format!(
                "ffi.call requires a text signature, but was given {}",
                signature.type_name()
            ),
            span,
        ));
    };
    let parsed = parse_signature(text)
        .map_err(|message| Error::Runtime(format!("ffi.call: {message}"), span))?;
    let ValueKind::List(values) = arguments.kind() else {
        return Err(Error::Runtime(
            format!(
                "ffi.call requires a list of arguments, but was given {}",
                arguments.type_name()
            ),
            span,
        ));
    };
    if values.len() != parsed.parameters.len() {
        return Err(Error::Runtime(
            format!(
                "ffi.call: the signature `{}` takes {} argument{}, but {} were given",
                parsed.spelling(),
                parsed.parameters.len(),
                if parsed.parameters.len() == 1 {
                    ""
                } else {
                    "s"
                },
                values.len()
            ),
            span,
        ));
    }
    for (index, (parameter, value)) in parsed.parameters.iter().zip(values.iter()).enumerate() {
        check_argument(*parameter, value, index + 1, &parsed, span)?;
    }
    let label = validated.label;
    Err(Error::Runtime(
        format!(
            "ffi.call: the binding '{label}' with signature `{}` is valid, but this build \
             has no native invocation stage: the ffi bridge validates declarations, \
             signatures and handles, and does not call into a shared library yet",
            parsed.spelling()
        ),
        span,
    ))
}

/// Checks one argument against the parameter type it is being passed as.
fn check_argument(
    parameter: Primitive,
    value: &Value,
    position: usize,
    signature: &Signature,
    span: Span,
) -> Result<()> {
    let wrong = |wanted: &str| {
        Error::Runtime(
            format!(
                "ffi.call: argument {position} of `{}` must be {wanted}, but was given {}",
                signature.spelling(),
                given(value)
            ),
            span,
        )
    };
    match parameter {
        // The parser refuses a `void` parameter, so this arm is a second refusal
        // rather than an assumption: a signature that reached here with one is
        // refused by name instead of panicking on the branch nobody expects.
        Primitive::Void => Err(Error::Runtime(
            format!(
                "ffi.call: argument {position} of `{}` is passed as void, which cannot \
                 carry a value",
                signature.spelling()
            ),
            span,
        )),
        Primitive::Int => match value.kind() {
            ValueKind::Number(number) if number.fract() == 0.0 => {
                if number < f64::from(i32::MIN) || number > f64::from(i32::MAX) {
                    Err(Error::Runtime(
                        format!(
                            "ffi.call: argument {position} of `{}` must be an int in \
                             {}..={}, but {number} is outside it",
                            signature.spelling(),
                            i32::MIN,
                            i32::MAX
                        ),
                        span,
                    ))
                } else {
                    Ok(())
                }
            }
            ValueKind::Number(number) => Err(Error::Runtime(
                format!(
                    "ffi.call: argument {position} of `{}` must be a whole number, but \
                     {number} is not",
                    signature.spelling()
                ),
                span,
            )),
            _ => Err(wrong("an int")),
        },
        Primitive::Long => match value.kind() {
            ValueKind::Number(number) if number.fract() == 0.0 => {
                // 2^53 is the largest integer a 64-bit float carries exactly, and
                // `Value::Number` is a float, so a longer integer is not the value
                // the program wrote and must not be passed as one.
                const EXACT: f64 = 9_007_199_254_740_992.0;
                if number.abs() > EXACT {
                    Err(Error::Runtime(
                        format!(
                            "ffi.call: argument {position} of `{}` must be a long a number \
                             carries exactly (|n| <= 2^53), but {number} is outside that \
                             range",
                            signature.spelling()
                        ),
                        span,
                    ))
                } else {
                    Ok(())
                }
            }
            ValueKind::Number(number) => Err(Error::Runtime(
                format!(
                    "ffi.call: argument {position} of `{}` must be a whole number, but \
                     {number} is not",
                    signature.spelling()
                ),
                span,
            )),
            _ => Err(wrong("a long")),
        },
        Primitive::Float => match value.kind() {
            // `number.abs() > F32_MAX` is false for `NaN`, so the range check
            // alone would let a non-finite number through as a `float`. An
            // `f32` cannot carry the value the program wrote, so it is refused
            // here rather than silently converted.
            ValueKind::Number(number) if !number.is_finite() => Err(Error::Runtime(
                format!(
                    "ffi.call: argument {position} of `{}` must be a finite number in the \
                     range an f32 carries (|n| <= {}), but {number} is not finite",
                    signature.spelling(),
                    f32::MAX
                ),
                span,
            )),
            ValueKind::Number(number) => {
                const F32_MAX: f64 = f32::MAX as f64;
                if number.abs() > F32_MAX {
                    Err(Error::Runtime(
                        format!(
                            "ffi.call: argument {position} of `{}` must be a float in the \
                             range an f32 carries (|n| <= {}), but {number} is outside it",
                            signature.spelling(),
                            f32::MAX
                        ),
                        span,
                    ))
                } else {
                    Ok(())
                }
            }
            _ => Err(wrong(parameter.spelling())),
        },
        Primitive::Double => match value.kind() {
            ValueKind::Number(_) => Ok(()),
            _ => Err(wrong(parameter.spelling())),
        },
        Primitive::CharPointer => match value.kind() {
            ValueKind::Text(text) if text.contains('\0') => Err(Error::Runtime(
                format!(
                    "ffi.call: argument {position} of `{}` is text carrying a NUL byte, \
                     which a C string cannot hold",
                    signature.spelling()
                ),
                span,
            )),
            ValueKind::Text(_) => Ok(()),
            _ => Err(wrong("a char* (text)")),
        },
        Primitive::VoidPointer => match value.kind() {
            ValueKind::Nothing => Ok(()),
            _ if handle_kind_of(value) == Some(HandleKind::Pointer) => {
                handle_of("ffi.call", value, HandleKind::Pointer, span).map(|_| ())
            }
            _ => Err(wrong("a void* (a pointer handle, or nothing for null)")),
        },
        Primitive::Bool => match value.kind() {
            ValueKind::YesNo(_) => Ok(()),
            _ => Err(wrong("yes/no")),
        },
    }
}

/// `ffi.close(handle)` — mark a library or symbol handle closed.
pub fn close(handle: &Value, span: Span) -> Result<Value> {
    crate::capability::check_ffi("ffi.close", span)?;
    close_handle(handle, span)?;
    Ok(Value::Nothing())
}

/// Validates and closes one handle under a single lock.
fn close_handle(handle: &Value, span: Span) -> Result<()> {
    let Some(kind) = handle_kind_of(handle) else {
        return Err(Error::Runtime(
            format!(
                "ffi.close requires a library or symbol handle, but was given {}",
                given(handle)
            ),
            span,
        ));
    };
    if kind == HandleKind::Pointer {
        return Err(Error::Runtime(
            "ffi.close requires a library or symbol handle, but was given a pointer \
             handle; a pointer is released by the call that owns it"
                .to_string(),
            span,
        ));
    }
    // The handle is validated and tombstoned under one lock. Re-acquiring the
    // lock in between would let a concurrent `register` reuse the slot after the
    // check and before the close, freeing a handle this call never validated.
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let validated = validate_in(&registry, "ffi.close", handle, kind, span, false)?;
    close_entry(&mut registry, &validated);
    Ok(())
}

/// Marks one validated registry entry closed and releases the strings it held.
///
/// Closing a library also closes every symbol looked up in it, so their slots
/// are reclaimed along with the library's. Without that sweep a symbol would
/// stay live-but-refused after its library closed: it could neither be used nor
/// freed, and enough open→symbol→close cycles would fill the registry with
/// entries a program has no way to release.
///
/// The entry stays as a tombstone so its id is never shifted under a live
/// record, and so reusing the closed handle still reports it as closed.
fn close_entry(registry: &mut [Entry], validated: &HandleRef) {
    // Re-verified under the same lock that tombstones: a `HandleRef` is only
    // produced by `validate_in`, but the slot it names could have been closed or
    // recycled by another invocation, and a close must never free a handle it
    // did not validate.
    let Some(entry) = registry.get(validated.id) else {
        return;
    };
    if !entry.live || entry.token != validated.token || entry.kind != validated.kind {
        return;
    }
    let owner = if validated.kind == HandleKind::Library {
        Some((validated.id, validated.token.clone()))
    } else {
        None
    };
    if let Some(owner) = owner {
        for slot in registry.iter_mut() {
            if slot.live && slot.owner.as_ref() == Some(&owner) {
                tombstone(slot);
            }
        }
    }
    if let Some(entry) = registry.get_mut(validated.id) {
        tombstone(entry);
    }
}

/// Marks one slot closed and releases the strings it held.
fn tombstone(entry: &mut Entry) {
    entry.live = false;
    entry.label = String::new();
    entry.token = String::new();
    entry.owner = None;
}

/// Every builtin the `ffi` module publishes, in the order `MODULE_MEMBERS` lists
/// the members. The registry tables read this rather than repeating the names.
pub const BUILTINS: &[&str] = &["ffi_open", "ffi_symbol", "ffi_call", "ffi_close"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_a_signature_parses_and_normalises_its_spelling() {
        let signature = parse_signature("int( char * , int )").expect("the signature parses");
        assert_eq!(signature.answer, Primitive::Int);
        assert_eq!(
            signature.parameters,
            vec![Primitive::CharPointer, Primitive::Int]
        );
        assert_eq!(signature.spelling(), "int(char*, int)");
    }

    #[test]
    fn edge_an_empty_signature_is_refused_with_a_shape_to_write() {
        for text in ["", "   "] {
            let message = parse_signature(text).expect_err("an empty signature is refused");
            assert!(message.contains("signature"), "{message}");
        }
    }

    #[test]
    fn edge_a_signature_with_too_many_parameters_is_refused() {
        let parameters: Vec<&str> = vec!["int"; MAX_PARAMETERS + 1];
        let text = format!("void({})", parameters.join(", "));
        let message = parse_signature(&text).expect_err("the parameter bound is enforced");
        assert!(message.contains("at most"), "{message}");
    }

    #[test]
    fn edge_a_thousand_parameter_signature_is_refused_at_the_bound() {
        // The bound is checked as each parameter is read, so a signature with a
        // thousand commas stops at the seventeenth rather than materialising a
        // thousand entries first. What proves *when* the refusal happened is
        // the parameters past the bound: they are spelled `bogus`, which no
        // parameter may be, so a refusal produced after the whole list was read
        // would name `bogus` — or the list — instead of the bound.
        let parameters: Vec<&str> = (0..1000)
            .map(|index| {
                if index <= MAX_PARAMETERS {
                    "int"
                } else {
                    "bogus"
                }
            })
            .collect();
        let text = format!("void({})", parameters.join(", "));
        let message = parse_signature(&text).expect_err("a thousand parameters is refused");
        assert!(message.contains("at most"), "{message}");
        assert!(message.contains("16"), "{message}");
        assert!(
            !message.contains("bogus"),
            "the refusal must come at the bound, before the tail of the list is read: {message}"
        );
        assert!(
            message.len() < 512,
            "the refusal must quote a bound on the declaration, not the whole of it: {} bytes",
            message.len()
        );
    }

    #[test]
    fn edge_a_refusal_quotes_at_most_a_short_prefix_of_a_long_signature() {
        // A message proportional to the input would let a declaration of one
        // huge parameter make the error text as large as the declaration.
        let huge = "x".repeat(100_000);
        let text = format!("notatype({huge})");
        let message = parse_signature(&text).expect_err("an unknown answer type is refused");
        assert!(
            message.len() < 512,
            "a 100,000-byte declaration must not produce a 100,000-byte message: {} bytes",
            message.len()
        );
        assert!(
            message.contains('…'),
            "the truncated quote must say it is truncated: {message}"
        );
        assert!(
            !message.contains(&huge[..200]),
            "the whole declaration must not be quoted: {message}"
        );

        let parameter = format!("int(void{})", "x".repeat(100_000));
        let message =
            parse_signature(&parameter).expect_err("an unknown parameter type is refused");
        assert!(
            message.len() < 512,
            "a 100,000-byte parameter must not produce a 100,000-byte message: {} bytes",
            message.len()
        );
    }

    #[test]
    fn edge_the_quote_of_a_non_ascii_signature_stays_valid_text() {
        // Truncation lands on a character boundary, never inside a UTF-8
        // sequence, and the ellipsis is the only non-input byte added.
        let text = format!("int({})", "é".repeat(100));
        let message = parse_signature(&text).expect_err("a non-ASCII parameter is refused");
        assert!(message.contains('…'), "{message}");
        assert!(message.len() < 512, "{} bytes", message.len());
    }

    #[test]
    fn edge_a_void_parameter_is_refused() {
        let message = parse_signature("int(void)").expect_err("void is an answer type only");
        assert!(message.contains("void"), "{message}");
    }

    #[test]
    fn edge_an_identifier_rule_matches_c() {
        assert!(is_identifier("getpid"));
        assert!(is_identifier("_start"));
        assert!(is_identifier("sqlite3_open_v2"));
        assert!(!is_identifier(""));
        assert!(!is_identifier("1getpid"));
        assert!(!is_identifier("get pid"));
        assert!(!is_identifier("get-pid"));
        assert!(!is_identifier("naïve"));
    }

    /// The registry id a handle record carries.
    fn handle_id(handle: &Value) -> usize {
        let Some(ValueKind::Record(fields)) = handle.kind_ref() else {
            panic!("a handle is a record");
        };
        let Some(ValueKind::Number(id)) = fields.get(HANDLE_ID).map(Value::kind) else {
            panic!("a handle carries an id");
        };
        id as usize
    }

    /// The serial a handle record carries.
    fn handle_token(handle: &Value) -> String {
        let Some(ValueKind::Record(fields)) = handle.kind_ref() else {
            panic!("a handle is a record");
        };
        let Some(token) = text_field(fields, HANDLE_TOKEN) else {
            panic!("a handle carries a token");
        };
        token.to_string()
    }

    #[test]
    fn edge_the_handle_registry_is_bounded_and_reuses_closed_slots() {
        let span = Span::new(1, 1);
        // Driven against a caller-supplied registry, never the process-global
        // `REGISTRY`. Filling the global one to `MAX_HANDLES` and leaving it
        // there would make every later `register` in this test binary fail
        // depending on which test ran first, and there is no way to restore it
        // without racing whatever else the same process is running.
        let mut registry: Vec<Entry> = Vec::new();
        let mut first = None;
        for index in 0..MAX_HANDLES {
            let handle = register_in(
                &mut registry,
                "ffi.open",
                HandleKind::Library,
                format!("lib{index}.so"),
                None,
                span,
            )
            .expect("the registry accepts handles up to its bound");
            if index == 0 {
                first = Some(handle);
            }
        }
        let error = register_in(
            &mut registry,
            "ffi.open",
            HandleKind::Library,
            "overflow.so".to_string(),
            None,
            span,
        )
        .expect_err("a live registry at the bound refuses another handle");
        let message = error.to_string();
        assert!(
            message.contains("ffi.open") && message.contains("live handles"),
            "the refusal must name the call and the bound: {message}"
        );

        let first = first.expect("the first slot was recorded");
        let id = handle_id(&first);
        let stale_token = handle_token(&first);
        let validated = validate_in(
            &registry,
            "ffi.close",
            &first,
            HandleKind::Library,
            span,
            false,
        )
        .expect("a live handle validates");
        close_entry(&mut registry, &validated);
        let reused = register_in(
            &mut registry,
            "ffi.symbol",
            HandleKind::Symbol,
            "lib0.so:getpid".to_string(),
            None,
            span,
        )
        .expect("a closed slot makes room for a new handle");
        assert_eq!(
            handle_id(&reused),
            id,
            "the closed slot is reused instead of growing the registry"
        );

        // A close carrying the old serial must not free the handle that reused
        // the slot: `close_entry` re-checks the token under the lock that
        // tombstones, so a validated-but-stale reference is a no-op.
        let stale = HandleRef {
            id,
            token: stale_token,
            kind: HandleKind::Library,
            label: String::new(),
        };
        close_entry(&mut registry, &stale);
        validate_in(
            &registry,
            "ffi.symbol",
            &reused,
            HandleKind::Symbol,
            span,
            true,
        )
        .expect("a stale close must not free the handle that reused the slot");
    }

    #[test]
    fn edge_a_non_finite_number_is_refused_for_float_and_accepted_for_double() {
        let span = Span::new(1, 1);
        let signature = Signature {
            answer: Primitive::Float,
            parameters: vec![Primitive::Float],
        };
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error =
                check_argument(Primitive::Float, &Value::Number(value), 1, &signature, span)
                    .expect_err("a non-finite number is not an f32 a program wrote");
            let message = error.to_string();
            assert!(
                message.contains("float") && message.contains("finite"),
                "the refusal must name float and the finite rule: {message}"
            );
        }

        // A `double` is a 64-bit float, so it carries the value unchanged; the
        // asymmetry with `float` is deliberate and pinned here.
        check_argument(
            Primitive::Double,
            &Value::Number(f64::NAN),
            1,
            &signature,
            span,
        )
        .expect("a double carries NaN unchanged");
    }
}
