//! The capability-gated `window` module: deterministic headless pixel surfaces
//! and a program-supplied non-blocking input event queue.
//!
//! This module is the runtime half of the windowing contract `rbl-gui` targets.
//! It creates no OS-level window and reads no OS input devices; every call runs
//! against an in-process registry. A window owns a deterministic RGBA8 software
//! framebuffer laid out exactly as the `rbos` framebuffer expects: four bytes
//! per pixel (red, green, blue, alpha) in row-major order, top-left first.
//! `window.backend` reports that headless surface and its `rbos-framebuffer`
//! parity, so a UI component can drive pixels, present a frame and poll its
//! queued events without branching on whether it is running on Linux, Windows
//! or the headless test host.
//!
//! **The whole module is opt-in.** Like `ffi`, a `window.*` call is refused
//! unless the run started with `--allow-window`; the absence of a sandbox is a
//! denial rather than a grant, because driving a display surface and input
//! events is authority no Redblue program had before this module.
//! Every function checks the capability before looking at its arguments, so a
//! denied call with no arguments is still a `PermissionError:` naming the call
//! and the flag.
//!
//! **Handles are records that only match the registry while they are live.**
//! `window.open` answers a record carrying the kind, an id and an opaque
//! per-open serial token whose internal random name is never printed (`say
//! handle` renders it as `<object>`). The registry authenticates that token by
//! its allocation identity — the exact opaque object instance `window.open`
//! minted — rather than by comparing its internal name, so even a separately
//! constructed object spelling the same name cannot forge a live window's
//! handle. Every other call validates all three against the live entries, so an
//! edited record, a record that names no live window, and a handle used after
//! `window.close` are refused by name. A running program holds at most
//! `MAX_WINDOWS` windows at once.
//!
//! **Bounds are part of the contract.** Dimensions are whole numbers from 1 to
//! `MAX_DIMENSION`, a surface may not exceed `MAX_SURFACE_BYTES`, and the live
//! surfaces of one program together may not exceed `MAX_TOTAL_SURFACE_BYTES`,
//! so a malformed size or an over-budget open/resize is refused before any
//! framebuffer is allocated. Turning a
//! surface into a list with `window.pixels` is capped at `MAX_PIXEL_LIST_BYTES`
//! because each byte becomes a list value. The event queue holds at most
//! `MAX_EVENTS` events, and `window.poll_event` is non-blocking: it answers the
//! oldest queued event or `nothing` immediately.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::error::{Error, Result, Span};
use crate::value::{Fields, Value, ValueKind};

/// The largest width or height a window may have.
const MAX_DIMENSION: usize = 4096;

/// The largest framebuffer a single window may allocate, in bytes.
///
/// 16 MiB is 2048 × 2048 RGBA pixels. The ceiling keeps a program from asking
/// for a surface whose allocation is the only thing between it and a crash.
const MAX_SURFACE_BYTES: usize = 16 * 1024 * 1024;

/// The largest total live surface bytes one program may hold at once.
///
/// A single surface is capped at `MAX_SURFACE_BYTES`, but `MAX_WINDOWS` such
/// surfaces would still sum to 1 GiB; this aggregate budget keeps the whole
/// program's pixel buffers to a bounded allocation that fails as a catchable
/// `Runtime` error instead of an allocator abort.
const MAX_TOTAL_SURFACE_BYTES: usize = 64 * 1024 * 1024;

/// The most live windows one program may hold at once.
const MAX_WINDOWS: usize = 64;

/// The most events one window's input queue may hold.
const MAX_EVENTS: usize = 1024;

/// The longest window title accepted, in bytes.
const MAX_TITLE_LENGTH: usize = 256;

/// The longest key name accepted in a key event, in bytes.
const MAX_KEY_LENGTH: usize = 64;

/// The longest pointer button name accepted, in bytes.
const MAX_BUTTON_LENGTH: usize = 32;

/// The largest absolute pointer coordinate accepted.
const MAX_POINTER_COORDINATE: f64 = 1_000_000.0;

/// The number of random bytes behind one window handle's serial.
const TOKEN_BYTES: usize = 16;

/// The internal prefix of the opaque object name carrying a window serial.
const TOKEN_PREFIX: &str = "window_serial:";

/// The largest surface `window.pixels` will turn into a list of byte values.
///
/// A surface byte becomes one boxed list value, so a 16 MiB surface would
/// materialise millions of values; capping the enumeration keeps that
/// amplification bounded while `window.open`, `window.fill`, `window.present`
/// and `window.size` still work on the full 16 MiB surface.
const MAX_PIXEL_LIST_BYTES: usize = 256 * 1024;

/// The fields a window handle record carries.
const KIND_FIELD: &str = "kind";
const KIND_VALUE: &str = "window";
const ID_FIELD: &str = "id";
const TOKEN_FIELD: &str = "token";

/// The RGBA8 surface layout the headless backend renders into.
const RGBA_BYTES_PER_PIXEL: usize = 4;

fn runtime(span: Span, message: impl Into<String>) -> Error {
    Error::Runtime(message.into(), span)
}

/// A fresh serial the registry issues for a window handle.
///
/// A serial rather than a value derived from the id: the id is a counter, so a
/// record a program built by hand could otherwise spell a live window's handle.
/// The serial is drawn from the host's random source and carried as the name of
/// an opaque object, so the only way to name a window is to hold the record
/// `window.open` answered.
fn random_serial(span: Span) -> Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    crate::random::fill(&mut bytes).map_err(|error| {
        runtime(
            span,
            format!("window.open: could not read random bytes for a window serial: {error}"),
        )
    })?;
    Ok(format!("{TOKEN_PREFIX}{}", hex::encode(bytes)))
}

/// Wraps one serial string in an opaque object value.
fn serial_token(serial: &str) -> Value {
    Value::object(serial.to_string(), Fields::new())
}

/// Whether `value` has the shape of a window serial token.
///
/// This checks only the shape; handle lookup also requires the token's
/// allocation identity to match the exact object the registry minted.
fn is_window_token_shape(value: &Value) -> bool {
    let ValueKind::Object(token) = value.kind() else {
        return false;
    };
    if !token.fields.is_empty() {
        return false;
    }
    let Some(serial) = token.name.strip_prefix(TOKEN_PREFIX) else {
        return false;
    };
    serial.len() == TOKEN_BYTES * 2
        && serial
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One live window and its software surface.
struct WindowEntry {
    id: u64,
    /// The exact opaque token object `window.open` minted; the handle's token
    /// must share this allocation identity, not merely spell its internal name.
    token: Value,
    width: usize,
    height: usize,
    /// Row-major RGBA8 pixels, `width * height * 4` bytes.
    pixels: Vec<u8>,
    /// Queued input events in arrival order.
    events: VecDeque<Fields>,
}

/// The windows one program running on one thread holds.
struct Registry {
    serial: u64,
    windows: Vec<WindowEntry>,
    /// Sum of `pixels.len()` across every live window.
    live_surface_bytes: usize,
}

impl Registry {
    fn new() -> Self {
        Registry {
            serial: 0,
            windows: Vec::new(),
            live_surface_bytes: 0,
        }
    }
}

thread_local! {
    /// The table of windows the program running on this thread holds.
    ///
    /// Scoped to the thread, like the streaming reader table: a native program
    /// runs on a thread of its own, so a program that forgets to close a window
    /// cannot take the slots of the program after it. A host that runs several
    /// programs on one thread calls [`reset`] at each boundary.
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::new());
}

/// Releases every window the calling thread's program holds.
///
/// This is the program-boundary hook: the program VMs call it when one is built
/// at the start of a run, and the REPL calls it on `:reset` and when a session
/// is made. The serial is kept rather than reset, so a handle from the program
/// before still names a window that is gone.
pub fn reset() {
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        registry.windows.clear();
        registry.live_surface_bytes = 0;
    });
}

fn text_argument<'a>(
    call: &str,
    args: &'a [Value],
    index: usize,
    what: &str,
    span: Span,
) -> Result<&'a str> {
    match args.get(index) {
        Some(value) => match value.kind_ref() {
            Some(ValueKind::Text(text)) => Ok(text.as_str()),
            _ => Err(runtime(
                span,
                format!(
                    "{call} requires {what} as text at argument {}, not a {}",
                    index + 1,
                    value.type_name()
                ),
            )),
        },
        None => Err(runtime(
            span,
            format!("{call} requires {what} at argument {}", index + 1),
        )),
    }
}

/// Reads a whole number argument without applying a range yet.
fn whole_number_argument(
    call: &str,
    args: &[Value],
    index: usize,
    what: &str,
    span: Span,
) -> Result<f64> {
    let value = args.get(index).ok_or_else(|| {
        runtime(
            span,
            format!("{call} requires {what} at argument {}", index + 1),
        )
    })?;
    let number = match value.kind() {
        ValueKind::Number(number) => number,
        other => {
            return Err(runtime(
                span,
                format!(
                    "{call} requires a number for {what} at argument {}, not a {}",
                    index + 1,
                    other.type_name()
                ),
            ))
        }
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(runtime(
            span,
            format!(
                "{call} requires a whole number for {what} at argument {}",
                index + 1
            ),
        ));
    }
    Ok(number)
}

/// Reads a whole dimension of at least one and at most [`MAX_DIMENSION`].
fn dimension_argument(
    call: &str,
    args: &[Value],
    index: usize,
    what: &str,
    span: Span,
) -> Result<usize> {
    let number = whole_number_argument(call, args, index, what, span)?;
    if number < 1.0 {
        return Err(runtime(
            span,
            format!(
                "{call} requires {what} to be at least 1 at argument {}",
                index + 1
            ),
        ));
    }
    if number > MAX_DIMENSION as f64 {
        return Err(runtime(
            span,
            format!(
                "{call} requires {what} no greater than {MAX_DIMENSION} at argument {}",
                index + 1
            ),
        ));
    }
    Ok(number as usize)
}

/// The RGBA byte length of a `width` × `height` surface, bounded by
/// [`MAX_SURFACE_BYTES`].
fn surface_bytes(call: &str, width: usize, height: usize, span: Span) -> Result<usize> {
    let bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or_else(|| {
            runtime(
                span,
                format!("{call}: the requested surface {width}x{height} is too large"),
            )
        })?;
    if bytes > MAX_SURFACE_BYTES {
        return Err(runtime(
            span,
            format!(
                "{call}: a {width}x{height} RGBA surface needs {bytes} bytes, more than \
                 the {MAX_SURFACE_BYTES}-byte limit"
            ),
        ));
    }
    Ok(bytes)
}

/// Refuses a change that would push the program's live surface buffers past
/// [`MAX_TOTAL_SURFACE_BYTES`].
fn check_total_surface_bytes(call: &str, total: usize, span: Span) -> Result<()> {
    if total > MAX_TOTAL_SURFACE_BYTES {
        return Err(runtime(
            span,
            format!(
                "{call}: the live windows would need {total} surface bytes, more than the \
                 {MAX_TOTAL_SURFACE_BYTES}-byte total surface limit; close a window before \
                 opening or resizing one"
            ),
        ));
    }
    Ok(())
}

fn list_argument<'a>(
    call: &str,
    args: &'a [Value],
    index: usize,
    what: &str,
    span: Span,
) -> Result<&'a [Value]> {
    match args.get(index) {
        Some(value) => match value.kind_ref() {
            Some(ValueKind::List(items)) => Ok(items.as_slice()),
            _ => Err(runtime(
                span,
                format!(
                    "{call} requires {what} as a list at argument {}, not a {}",
                    index + 1,
                    value.type_name()
                ),
            )),
        },
        None => Err(runtime(
            span,
            format!("{call} requires {what} at argument {}", index + 1),
        )),
    }
}

/// Reads one RGBA byte from a pixel or colour list.
fn rgba_byte(call: &str, value: &Value, position: usize, list: &str, span: Span) -> Result<u8> {
    match value.kind() {
        ValueKind::Number(number)
            if number.is_finite() && number.fract() == 0.0 && (0.0..=255.0).contains(&number) =>
        {
            Ok(number as u8)
        }
        other => Err(runtime(
            span,
            format!(
                "{call} requires every {list} entry to be a whole number from 0 to 255; \
                 entry {position} is {}",
                other.type_name()
            ),
        )),
    }
}

/// Validates a handle record and answers its index in `registry`.
fn handle_index(registry: &Registry, call: &str, handle: &Value, span: Span) -> Result<usize> {
    let ValueKind::Record(fields) = handle.kind() else {
        return Err(runtime(
            span,
            format!(
                "{call} requires a window handle from window.open, but was given a {}",
                handle.type_name()
            ),
        ));
    };
    match fields.get(KIND_FIELD).map(Value::kind) {
        Some(ValueKind::Text(kind)) if kind == KIND_VALUE => {}
        _ => {
            return Err(runtime(
                span,
                format!("{call} requires a window handle from window.open"),
            ))
        }
    }
    let id = match fields.get(ID_FIELD).map(Value::kind) {
        Some(ValueKind::Number(id)) if id.is_finite() && id.fract() == 0.0 && id >= 0.0 => {
            id as u64
        }
        _ => {
            return Err(runtime(
                span,
                format!("{call} requires a window handle carrying a whole-number id"),
            ))
        }
    };
    let Some(index) = registry.windows.iter().position(|entry| entry.id == id) else {
        return Err(runtime(
            span,
            format!("{call}: the window handle is closed or was never issued"),
        ));
    };
    let token_identity = match fields.get(TOKEN_FIELD) {
        Some(value) if is_window_token_shape(value) => crate::value::value_identity(value),
        Some(_) => {
            return Err(runtime(
                span,
                format!("{call}: the window handle's serial does not match the window it names"),
            ))
        }
        None => {
            return Err(runtime(
                span,
                format!("{call} requires a window handle carrying an opaque serial"),
            ))
        }
    };
    if crate::value::value_identity(&registry.windows[index].token) != token_identity {
        return Err(runtime(
            span,
            format!("{call}: the window handle's serial does not match the window it names"),
        ));
    }
    Ok(index)
}

fn handle_value(id: u64, token: Value) -> Value {
    let mut fields = Fields::new();
    fields.insert(KIND_FIELD.to_string(), Value::Text(KIND_VALUE.to_string()));
    fields.insert(ID_FIELD.to_string(), Value::Number(id as f64));
    fields.insert(TOKEN_FIELD.to_string(), token);
    Value::record(fields)
}

/// `window.open(title, width, height)` — opens a headless window and its RGBA
/// surface, answering an opaque window handle record.
fn open_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.open";
    let title = text_argument(CALL, args, 0, "a title", span)?;
    if title.len() > MAX_TITLE_LENGTH {
        return Err(runtime(
            span,
            format!(
                "{CALL}: the title is {} bytes; a title is at most {MAX_TITLE_LENGTH}",
                title.len()
            ),
        ));
    }
    let width = dimension_argument(CALL, args, 1, "a width", span)?;
    let height = dimension_argument(CALL, args, 2, "a height", span)?;
    let bytes = surface_bytes(CALL, width, height, span)?;
    if registry.windows.len() >= MAX_WINDOWS {
        return Err(runtime(
            span,
            format!(
                "{CALL}: this program already holds {MAX_WINDOWS} live windows, the most \
                 it allows; close one before opening another"
            ),
        ));
    }
    let new_total = registry
        .live_surface_bytes
        .checked_add(bytes)
        .ok_or_else(|| {
            runtime(
                span,
                format!(
                    "{CALL}: the live windows would need more than the \
                     {MAX_TOTAL_SURFACE_BYTES}-byte total surface limit"
                ),
            )
        })?;
    check_total_surface_bytes(CALL, new_total, span)?;
    let serial = random_serial(span)?;
    let token = serial_token(&serial);
    let id = registry.serial;
    registry.serial += 1;
    registry.windows.push(WindowEntry {
        id,
        token: token.clone(),
        width,
        height,
        pixels: vec![0u8; bytes],
        events: VecDeque::new(),
    });
    registry.live_surface_bytes = new_total;
    Ok(handle_value(id, token))
}

/// `window.close(handle)` — closes a window and releases its surface.
fn close_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.close requires a window handle"))?;
    let index = handle_index(registry, "window.close", handle, span)?;
    let freed = registry.windows[index].pixels.len();
    registry.windows.remove(index);
    registry.live_surface_bytes = registry.live_surface_bytes.saturating_sub(freed);
    Ok(Value::Nothing())
}

/// `window.size(handle)` — answers `{width, height}` for a live window.
fn size_with(registry: &Registry, args: &[Value], span: Span) -> Result<Value> {
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.size requires a window handle"))?;
    let index = handle_index(registry, "window.size", handle, span)?;
    let entry = &registry.windows[index];
    let mut fields = Fields::new();
    fields.insert("width".to_string(), Value::Number(entry.width as f64));
    fields.insert("height".to_string(), Value::Number(entry.height as f64));
    Ok(Value::record(fields))
}

/// `window.present(handle, pixels)` — copies a full RGBA8 frame onto the
/// window's surface.
fn present_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.present";
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.present requires a window handle"))?;
    let index = handle_index(registry, CALL, handle, span)?;
    let entries = list_argument(CALL, args, 1, "a pixel list", span)?;
    let expected = registry.windows[index].pixels.len();
    if entries.len() != expected {
        return Err(runtime(
            span,
            format!(
                "{CALL}: a {}x{} RGBA surface needs {expected} bytes, but the list holds {}",
                registry.windows[index].width,
                registry.windows[index].height,
                entries.len()
            ),
        ));
    }
    let mut pixels = Vec::with_capacity(expected);
    for (position, entry) in entries.iter().enumerate() {
        pixels.push(rgba_byte(CALL, entry, position, "pixel list", span)?);
    }
    registry.windows[index].pixels = pixels;
    Ok(Value::Nothing())
}

/// `window.pixels(handle)` — copies the current RGBA8 surface as a byte list.
fn pixels_with(registry: &Registry, args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.pixels";
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.pixels requires a window handle"))?;
    let index = handle_index(registry, CALL, handle, span)?;
    let entry = &registry.windows[index];
    if entry.pixels.len() > MAX_PIXEL_LIST_BYTES {
        return Err(runtime(
            span,
            format!(
                "{CALL}: a {}x{} surface holds {} bytes, more than the \
                 {MAX_PIXEL_LIST_BYTES}-byte limit for turning pixels into a list",
                entry.width,
                entry.height,
                entry.pixels.len()
            ),
        ));
    }
    let entries = entry
        .pixels
        .iter()
        .map(|byte| Value::Number(f64::from(*byte)))
        .collect();
    Ok(Value::list(entries))
}

/// `window.fill(handle, color)` — fills the surface with one RGBA colour.
fn fill_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.fill";
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.fill requires a window handle"))?;
    let index = handle_index(registry, CALL, handle, span)?;
    let color = list_argument(CALL, args, 1, "an RGBA colour list", span)?;
    if color.len() != RGBA_BYTES_PER_PIXEL {
        return Err(runtime(
            span,
            format!(
                "{CALL}: an RGBA colour has {RGBA_BYTES_PER_PIXEL} entries, but the list \
                 holds {}",
                color.len()
            ),
        ));
    }
    let mut rgba = [0u8; RGBA_BYTES_PER_PIXEL];
    for (position, entry) in color.iter().enumerate() {
        rgba[position] = rgba_byte(CALL, entry, position, "colour list", span)?;
    }
    let entry = &mut registry.windows[index];
    for pixel in entry.pixels.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0 {
        *pixel = rgba;
    }
    Ok(Value::Nothing())
}

/// A validated input event ready to queue.
struct NormalizedEvent {
    fields: Fields,
    /// A `resize` event changes the window's dimensions and framebuffer.
    resize: Option<(usize, usize)>,
}

fn record_field<'a>(fields: &'a Fields, name: &str) -> Option<&'a Value> {
    fields.get(name)
}

/// Reads a normalised pointer coordinate, bounded to a finite whole number.
fn pointer_coordinate(call: &str, fields: &Fields, name: &str, span: Span) -> Result<Value> {
    let Some(value) = record_field(fields, name) else {
        return Err(runtime(
            span,
            format!("{call}: a pointer event requires a number field `{name}`"),
        ));
    };
    let ValueKind::Number(number) = value.kind() else {
        return Err(runtime(
            span,
            format!(
                "{call}: pointer field `{name}` must be a number, not a {}",
                value.type_name()
            ),
        ));
    };
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > MAX_POINTER_COORDINATE {
        return Err(runtime(
            span,
            format!(
                "{call}: pointer field `{name}` must be a whole number between \
                 -{MAX_POINTER_COORDINATE} and {MAX_POINTER_COORDINATE}"
            ),
        ));
    }
    Ok(Value::Number(number))
}

fn normalize_event(call: &str, event: &Value, span: Span) -> Result<NormalizedEvent> {
    let Some(ValueKind::Record(fields)) = event.kind_ref() else {
        return Err(runtime(
            span,
            format!(
                "{call} requires an event record, but was given a {}",
                event.type_name()
            ),
        ));
    };
    let kind = match fields.get("kind") {
        Some(value) => match value.kind_ref() {
            Some(ValueKind::Text(kind)) => kind.as_str(),
            Some(other) => {
                return Err(runtime(
                    span,
                    format!(
                        "{call}: an event's `kind` field must be text, not a {}",
                        other.type_name()
                    ),
                ))
            }
            None => {
                return Err(runtime(
                    span,
                    format!(
                        "{call}: an event's `kind` field must be text, not a {}",
                        value.type_name()
                    ),
                ))
            }
        },
        None => {
            return Err(runtime(
                span,
                format!("{call}: an event record requires a text `kind` field"),
            ))
        }
    };

    let mut normalized = Fields::new();
    normalized.insert("kind".to_string(), Value::Text(kind.to_string()));

    match kind {
        "key_down" | "key_up" => {
            let key = match fields.get("key") {
                Some(value) => match value.kind_ref() {
                    Some(ValueKind::Text(key)) => key.as_str(),
                    Some(other) => {
                        return Err(runtime(
                            span,
                            format!(
                                "{call}: a `{kind}` event's `key` field must be text, not a {}",
                                other.type_name()
                            ),
                        ))
                    }
                    None => {
                        return Err(runtime(
                            span,
                            format!(
                                "{call}: a `{kind}` event's `key` field must be text, not a {}",
                                value.type_name()
                            ),
                        ))
                    }
                },
                None => {
                    return Err(runtime(
                        span,
                        format!("{call}: a `{kind}` event requires a text `key` field"),
                    ))
                }
            };
            if key.is_empty() {
                return Err(runtime(
                    span,
                    format!("{call}: a `{kind}` event requires a non-empty `key`"),
                ));
            }
            if key.len() > MAX_KEY_LENGTH {
                return Err(runtime(
                    span,
                    format!(
                        "{call}: a `{kind}` event's `key` is {} bytes; the limit is \
                         {MAX_KEY_LENGTH}",
                        key.len()
                    ),
                ));
            }
            normalized.insert("key".to_string(), Value::Text(key.to_string()));
            Ok(NormalizedEvent {
                fields: normalized,
                resize: None,
            })
        }
        "pointer_move" | "pointer_down" | "pointer_up" => {
            let x = pointer_coordinate(call, fields, "x", span)?;
            let y = pointer_coordinate(call, fields, "y", span)?;
            normalized.insert("x".to_string(), x);
            normalized.insert("y".to_string(), y);
            if kind != "pointer_move" {
                let button = match fields.get("button") {
                    Some(value) => match value.kind_ref() {
                        Some(ValueKind::Text(button)) => button.as_str(),
                        Some(other) => {
                            return Err(runtime(
                                span,
                                format!(
                                    "{call}: a `{kind}` event's `button` field must be text, \
                                     not a {}",
                                    other.type_name()
                                ),
                            ))
                        }
                        None => {
                            return Err(runtime(
                                span,
                                format!(
                                    "{call}: a `{kind}` event's `button` field must be text, \
                                     not a {}",
                                    value.type_name()
                                ),
                            ))
                        }
                    },
                    None => {
                        return Err(runtime(
                            span,
                            format!("{call}: a `{kind}` event requires a text `button` field"),
                        ))
                    }
                };
                if button.is_empty() {
                    return Err(runtime(
                        span,
                        format!("{call}: a `{kind}` event requires a non-empty `button`"),
                    ));
                }
                if button.len() > MAX_BUTTON_LENGTH {
                    return Err(runtime(
                        span,
                        format!(
                            "{call}: a `{kind}` event's `button` is {} bytes; the limit \
                             is {MAX_BUTTON_LENGTH}",
                            button.len()
                        ),
                    ));
                }
                normalized.insert("button".to_string(), Value::Text(button.to_string()));
            }
            Ok(NormalizedEvent {
                fields: normalized,
                resize: None,
            })
        }
        "resize" => {
            let width = field_dimension(call, fields, "width", span)?;
            let height = field_dimension(call, fields, "height", span)?;
            surface_bytes(call, width, height, span)?;
            normalized.insert("width".to_string(), Value::Number(width as f64));
            normalized.insert("height".to_string(), Value::Number(height as f64));
            Ok(NormalizedEvent {
                fields: normalized,
                resize: Some((width, height)),
            })
        }
        other => Err(runtime(
            span,
            format!(
                "{call}: unknown event kind '{other}'; expected key_down, key_up, \
                 pointer_move, pointer_down, pointer_up or resize"
            ),
        )),
    }
}

/// Reads a whole dimension field of at least one and at most [`MAX_DIMENSION`].
fn field_dimension(call: &str, fields: &Fields, name: &str, span: Span) -> Result<usize> {
    let Some(value) = fields.get(name) else {
        return Err(runtime(
            span,
            format!("{call}: a resize event requires a number field `{name}`"),
        ));
    };
    let ValueKind::Number(number) = value.kind() else {
        return Err(runtime(
            span,
            format!(
                "{call}: resize field `{name}` must be a number, not a {}",
                value.type_name()
            ),
        ));
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(runtime(
            span,
            format!("{call}: resize field `{name}` must be a whole number"),
        ));
    }
    if number < 1.0 {
        return Err(runtime(
            span,
            format!("{call}: resize field `{name}` must be at least 1"),
        ));
    }
    if number > MAX_DIMENSION as f64 {
        return Err(runtime(
            span,
            format!("{call}: resize field `{name}` must be no greater than {MAX_DIMENSION}"),
        ));
    }
    Ok(number as usize)
}

/// `window.push_event(handle, event)` — queues one input event on a window.
fn push_event_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.push_event";
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.push_event requires a window handle"))?;
    let index = handle_index(registry, CALL, handle, span)?;
    let event = args.get(1).ok_or_else(|| {
        runtime(
            span,
            "window.push_event requires an event record at argument 2",
        )
    })?;
    let normalized = normalize_event(CALL, event, span)?;
    if registry.windows[index].events.len() >= MAX_EVENTS {
        return Err(runtime(
            span,
            format!(
                "{CALL}: the window's input queue already holds {MAX_EVENTS} events, \
                 the most it allows; poll before pushing more"
            ),
        ));
    }
    if let Some((width, height)) = normalized.resize {
        let bytes = surface_bytes(CALL, width, height, span)?;
        let old_bytes = registry.windows[index].pixels.len();
        let new_total = registry
            .live_surface_bytes
            .checked_sub(old_bytes)
            .and_then(|live| live.checked_add(bytes))
            .ok_or_else(|| {
                runtime(
                    span,
                    format!(
                        "{CALL}: the live windows would need more than the \
                         {MAX_TOTAL_SURFACE_BYTES}-byte total surface limit"
                    ),
                )
            })?;
        check_total_surface_bytes(CALL, new_total, span)?;
        let entry = &mut registry.windows[index];
        let mut pixels = vec![0u8; bytes];
        let keep_width = entry.width.min(width);
        let keep_height = entry.height.min(height);
        for row in 0..keep_height {
            let old_start = row * entry.width * RGBA_BYTES_PER_PIXEL;
            let new_start = row * width * RGBA_BYTES_PER_PIXEL;
            let row_bytes = keep_width * RGBA_BYTES_PER_PIXEL;
            pixels[new_start..new_start + row_bytes]
                .copy_from_slice(&entry.pixels[old_start..old_start + row_bytes]);
        }
        entry.width = width;
        entry.height = height;
        entry.pixels = pixels;
        registry.live_surface_bytes = new_total;
    }
    registry.windows[index].events.push_back(normalized.fields);
    Ok(Value::Nothing())
}

/// `window.poll_event(handle)` — answers the oldest queued event, or `nothing`.
fn poll_event_with(registry: &mut Registry, args: &[Value], span: Span) -> Result<Value> {
    let handle = args
        .first()
        .ok_or_else(|| runtime(span, "window.poll_event requires a window handle"))?;
    let index = handle_index(registry, "window.poll_event", handle, span)?;
    match registry.windows[index].events.pop_front() {
        Some(fields) => Ok(Value::record(fields)),
        None => Ok(Value::Nothing()),
    }
}

/// `window.backend()` — describes the headless software framebuffer backend and
/// its `rbos` parity contract.
fn backend_with(args: &[Value], span: Span) -> Result<Value> {
    const CALL: &str = "window.backend";
    if !args.is_empty() {
        return Err(runtime(
            span,
            format!("{CALL} takes no arguments, but was given {}", args.len()),
        ));
    }
    let mut fields = Fields::new();
    fields.insert("backend".to_string(), Value::Text("headless".to_string()));
    fields.insert("surface".to_string(), Value::Text("rgba8".to_string()));
    fields.insert(
        "parity".to_string(),
        Value::Text("rbos-framebuffer".to_string()),
    );
    fields.insert("gpu".to_string(), Value::YesNo(false));
    Ok(Value::record(fields))
}

/// Runs `f` against the thread's window registry after the capability check.
fn invoke<F>(call: &str, span: Span, args: &[Value], f: F) -> Result<Value>
where
    F: FnOnce(&mut Registry, &[Value], Span) -> Result<Value>,
{
    crate::capability::check_window(call, span)?;
    REGISTRY.with(|cell| f(&mut cell.borrow_mut(), args, span))
}

/// Answers a `window_*` call, or `None` when `name` is not one of them.
pub fn builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let value = match name {
        "window_open" => invoke("window.open", span, args, open_with)?,
        "window_close" => invoke("window.close", span, args, close_with)?,
        "window_size" => invoke("window.size", span, args, |registry, args, span| {
            size_with(registry, args, span)
        })?,
        "window_present" => invoke("window.present", span, args, present_with)?,
        "window_pixels" => invoke("window.pixels", span, args, |registry, args, span| {
            pixels_with(registry, args, span)
        })?,
        "window_fill" => invoke("window.fill", span, args, fill_with)?,
        "window_poll_event" => invoke("window.poll_event", span, args, poll_event_with)?,
        "window_push_event" => invoke("window.push_event", span, args, push_event_with)?,
        "window_backend" => invoke("window.backend", span, args, |_, args, span| {
            backend_with(args, span)
        })?,
        _ => return Ok(None),
    };
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(pairs: &[(&str, Value)]) -> Value {
        let mut fields = Fields::new();
        for (name, value) in pairs {
            fields.insert((*name).to_string(), value.clone());
        }
        Value::record(fields)
    }

    fn refusal(result: Result<NormalizedEvent>) -> String {
        match result {
            Ok(_) => panic!("the malformed event should have been refused"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn edge_normalize_event_rejects_inline_scalar_text_fields_by_type_name() {
        let span = Span::new(1, 1);
        for (value, type_name) in [
            (Value::Number(1.0), "number"),
            (Value::YesNo(true), "yes/no"),
            (Value::Nothing(), "nothing"),
        ] {
            let event = event(&[("kind", value)]);
            let message = refusal(normalize_event("window.push_event", &event, span));
            assert!(
                message.contains(&format!("`kind` field must be text, not a {type_name}")),
                "{message}"
            );
            assert!(!message.contains("requires a text"), "{message}");
        }

        let key_event = event(&[
            ("kind", Value::Text("key_down".to_string())),
            ("key", Value::Number(1.0)),
        ]);
        let error = refusal(normalize_event("window.push_event", &key_event, span));
        assert!(
            error.contains("`key` field must be text, not a number"),
            "{error}"
        );

        let button_event = event(&[
            ("kind", Value::Text("pointer_down".to_string())),
            ("x", Value::Number(0.0)),
            ("y", Value::Number(0.0)),
            ("button", Value::YesNo(false)),
        ]);
        let error = refusal(normalize_event("window.push_event", &button_event, span));
        assert!(
            error.contains("`button` field must be text, not a yes/no"),
            "{error}"
        );
    }

    #[test]
    fn failure_missing_event_field_differs_from_present_inline_scalar() {
        let span = Span::new(1, 1);
        let missing = normalize_event("window.push_event", &Value::record(Fields::new()), span);
        assert!(missing.is_err(), "an event without kind must be refused");
        let message = refusal(missing);
        assert!(
            message.contains("requires a text `kind` field"),
            "{message}"
        );

        let present = event(&[("kind", Value::Number(1.0))]);
        let error = normalize_event("window.push_event", &present, span);
        assert!(error.is_err(), "a numeric kind must be refused");
        let message = refusal(error);
        assert!(
            message.contains("`kind` field must be text, not a number"),
            "{message}"
        );
        assert!(!message.contains("requires a text"), "{message}");
    }

    #[test]
    fn edge_normalize_event_accepts_text_fields_with_inline_scalar_coordinates() {
        let span = Span::new(1, 1);
        let event = event(&[
            ("kind", Value::Text("pointer_down".to_string())),
            ("x", Value::Number(-2.0)),
            ("y", Value::Number(1_000_000.0)),
            ("button", Value::Text("left".to_string())),
        ]);
        let normalized = normalize_event("window.push_event", &event, span)
            .expect("valid pointer event with inline scalars");
        assert!(matches!(
            normalized.fields.get("kind").map(Value::kind),
            Some(ValueKind::Text(kind)) if kind == "pointer_down"
        ));
        assert!(matches!(
            normalized.fields.get("button").map(Value::kind),
            Some(ValueKind::Text(button)) if button == "left"
        ));
        assert!(matches!(
            normalized.fields.get("x").map(Value::kind),
            Some(ValueKind::Number(x)) if x == -2.0
        ));
        assert!(matches!(
            normalized.fields.get("y").map(Value::kind),
            Some(ValueKind::Number(y)) if y == 1_000_000.0
        ));
    }
}
