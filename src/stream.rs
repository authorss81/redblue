//! Streaming line readers: the handles `files.open_lines` hands out.
//!
//! `files.lines` holds every line of a file as a list, so the memory it needs
//! is the file's size. A log or CSV file that is larger than the host has room
//! for cannot be walked that way at all. This module holds the other kind of
//! reader: `files.open_lines(path)` opens the file and answers a handle,
//! `files.next_line(handle)` answers the next line (or `nothing` at end of
//! file), and `files.close(handle)` releases it. The file is read through
//! [`crate::vfs::LineReader`], which buffers one line at a time, so a program
//! walking a multi-gigabyte file holds one line rather than the file.
//!
//! **Handles are records that only match the registry while they are live.**
//! Each one carries the reader's id and a serial the registry issued for it.
//! An id is never reused, so a stale handle can never reach a later reader's
//! file: it either names the reader it was issued for or is refused by name.
//! The serial is drawn from the host's random source rather than made from the
//! id, so a record a program builds by hand cannot guess a live reader's
//! serial: the only way to name a reader is to hold the handle
//! `files.open_lines` answered for it. A copy of that handle is the same
//! capability, exactly as a copy of a file descriptor is.
//!
//! **A reader releases its OS handle at the earliest of three moments:** when
//! `next_line` answers `nothing` for the end of the file (the entry is
//! *finished*), when a line fails to decode (the error names the path and the
//! entry is finished the same way), and when `files.close` is called.
//! `files.close` on a finished reader succeeds; on a reader that was already
//! closed it is a clean error, because the handle is no longer live.
//!
//! **A running program holds at most [`MAX_READERS`] open readers at once.**
//! Walking any number of files one after another without calling `files.close`
//! therefore never runs out: reaching the end of a file closes its descriptor
//! and frees the slot it held. Opening one more while every slot is still open
//! is a clean error rather than an unbounded set of descriptors. Finished
//! readers are remembered so an exhausted handle keeps answering `nothing`
//! until it is closed, but only the most recent [`MAX_FINISHED`] of them: a
//! handle whose reader finished longer ago than that is treated as closed. A
//! program that forgets finished handles therefore leaks nothing, and one it
//! forgot is refused rather than silently answering.
//!
//! **A handle's printed form is a debugging view, not a stable identifier.**
//! A handle is an ordinary record (`kind`, `id`, `token`, `path`), so `to_text`,
//! `say` and JSON serialisation show the random serial too. The serial changes
//! from run to run and between builds; compare or carry the live value itself,
//! never its printed text, across runs.
//!
//! **The table belongs to the running program, not to the host process.** A
//! native program runs on a thread of its own, so its table is dropped, readers
//! and all, when the program ends. A host that runs several programs on one
//! thread — the REPL, the bytecode VM driven directly, the inline wasm path —
//! calls [`reset`] at each program boundary, which is also what the REPL's
//! `:reset` does for a session.

use std::cell::RefCell;

use crate::error::{Error, Result, Span};
use crate::value::{Fields, Value, ValueKind};
use crate::vfs::LineReader;

/// The most readers one process may hold open at once.
///
/// A bound rather than a guess: without one, a loop that opens a file and
/// forgets to close it runs the process out of file descriptors, and the
/// failure lands on whatever call happens to need one next rather than on the
/// open that caused it.
const MAX_READERS: usize = 64;

/// The most finished readers a running program remembers.
///
/// A handle that reached the end of its file keeps answering `nothing` until
/// `files.close` or until this many later readers have finished, whichever
/// comes first. Remembering every finished reader forever would be a leak in
/// a long-running program that never closes; remembering this many is enough
/// for any loop that walks a file to its end and closes it. A handle the table
/// has forgotten is refused as closed — the bound is documented in `SPEC.md`
/// and pinned by a test rather than left to be discovered.
const MAX_FINISHED: usize = 1024;

/// The number of random bytes behind one reader's serial.
const TOKEN_BYTES: usize = 16;

/// A serial a program cannot derive from the id it is handed.
///
/// The id is a counter, so a serial made from it — `reader-<id>` was the first
/// attempt — is a value any record a program builds by hand can spell. A
/// forged record naming a live id would then name a live reader and read or
/// close a file the program never opened; since `files.next_line` and
/// `files.close` cannot check a path (the handle is the authority), that
/// would be a capability bypass whenever any reader is live. The serial is
/// drawn from the host's random source instead, so the only way to name a
/// reader is to hold the handle `files.open_lines` answered for it.
fn random_serial(stream_type: StreamType, span: Span) -> Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    crate::random::fill(&mut bytes).map_err(|error| {
        Error::Runtime(
            format!(
                "{}: could not read random bytes for a reader serial: {error}",
                stream_type.open_call()
            ),
            span,
        )
    })?;
    Ok(hex::encode(bytes))
}

/// The field that marks a record as a streaming reader handle.
const KIND_FIELD: &str = "kind";
const KIND_VALUE: &str = "file_reader";
const JSON_KIND_VALUE: &str = "json_reader";
const CSV_KIND_VALUE: &str = "csv_reader";
/// The id the registry issued for the reader.
const ID_FIELD: &str = "id";
/// The serial the registry issued for that id.
const TOKEN_FIELD: &str = "token";

/// The largest physical line or reconstructed record a streaming format reader
/// will buffer. A record past this bound is refused rather than allowed to
/// consume memory in proportion to the input.
const MAX_RECORD_BYTES: usize = 1024 * 1024;

/// Which streaming surface issued a handle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamType {
    Files,
    Json,
    Csv,
}

impl StreamType {
    fn marker(self) -> &'static str {
        match self {
            StreamType::Files => KIND_VALUE,
            StreamType::Json => JSON_KIND_VALUE,
            StreamType::Csv => CSV_KIND_VALUE,
        }
    }

    fn noun(self) -> &'static str {
        match self {
            StreamType::Files => "file",
            StreamType::Json => "json",
            StreamType::Csv => "csv",
        }
    }

    fn open_call(self) -> &'static str {
        match self {
            StreamType::Files => "files.open_lines",
            StreamType::Json => "json.open_lines",
            StreamType::Csv => "csv.open_stream",
        }
    }

    fn from_call(call: &str) -> StreamType {
        if call.starts_with("json.") {
            StreamType::Json
        } else if call.starts_with("csv.") {
            StreamType::Csv
        } else {
            StreamType::Files
        }
    }
}

/// A JSON Lines reader: one bounded line at a time.
struct JsonReader {
    reader: LineReader,
    line: usize,
}

/// A CSV record reader. The state is the one `csv.parse` uses, driven one
/// character at a time so a record can span physical lines inside quotes
/// without the whole document ever being held.
struct CsvReader {
    reader: LineReader,
    chars: Vec<char>,
    pos: usize,
    line_number: usize,
    record_line: usize,
    field: String,
    row: Vec<Value>,
    in_quotes: bool,
    quote_pending: bool,
    was_quoted: bool,
    quote_closed: bool,
    at_field_start: bool,
    skip_lf: bool,
    record_bytes: usize,
}

impl CsvReader {
    fn new(reader: LineReader) -> CsvReader {
        CsvReader {
            reader,
            chars: Vec::new(),
            pos: 0,
            line_number: 0,
            record_line: 0,
            field: String::new(),
            row: Vec::new(),
            in_quotes: false,
            quote_pending: false,
            was_quoted: false,
            quote_closed: false,
            at_field_start: true,
            skip_lf: false,
            record_bytes: 0,
        }
    }

    fn next_char(&mut self) -> std::result::Result<Option<char>, String> {
        loop {
            if self.pos < self.chars.len() {
                let c = self.chars[self.pos];
                self.pos += 1;
                return Ok(Some(c));
            }
            match self.reader.next_raw_line_bounded(MAX_RECORD_BYTES) {
                Ok(Some(line)) => {
                    self.line_number += 1;
                    let line = if self.line_number == 1 {
                        line.strip_prefix('\u{feff}').unwrap_or(&line).to_string()
                    } else {
                        line
                    };
                    self.chars = line.chars().collect();
                    self.pos = 0;
                }
                Ok(None) => return Ok(None),
                Err(error) => {
                    return Err(format!(
                        "Failed to read CSV line {}: {error}",
                        self.line_number + 1
                    ))
                }
            }
        }
    }

    fn next_row(&mut self) -> std::result::Result<Option<Value>, String> {
        loop {
            let Some(c) = self.next_char()? else {
                return self.finish();
            };
            if self.skip_lf {
                self.skip_lf = false;
                if c == '\n' {
                    continue;
                }
            }
            if self.record_bytes == 0 {
                self.record_line = self.line_number;
            }
            self.record_bytes = self.record_bytes.saturating_add(c.len_utf8());
            if self.record_bytes > MAX_RECORD_BYTES {
                return Err(format!(
                    "CSV record at line {} exceeds the maximum record size of {MAX_RECORD_BYTES} bytes",
                    self.record_line
                ));
            }
            if self.quote_pending {
                if c == '"' {
                    self.field.push('"');
                    self.quote_pending = false;
                    continue;
                }
                self.quote_pending = false;
                self.in_quotes = false;
                self.quote_closed = true;
            }
            if self.in_quotes {
                if c == '"' {
                    self.quote_pending = true;
                } else {
                    self.field.push(c);
                }
                continue;
            }
            if self.quote_closed {
                if matches!(c, ',' | '\n' | '\r') {
                    self.quote_closed = false;
                } else {
                    continue;
                }
            }
            match c {
                '"' if self.at_field_start => {
                    self.in_quotes = true;
                    self.was_quoted = true;
                    self.at_field_start = false;
                }
                ',' | '\n' | '\r' => {
                    let cell = if self.was_quoted {
                        std::mem::take(&mut self.field)
                    } else {
                        self.field.trim().to_string()
                    };
                    self.field.clear();
                    self.row.push(Value::Text(cell));
                    self.was_quoted = false;
                    self.at_field_start = true;
                    if c != ',' {
                        if c == '\r' {
                            self.skip_lf = true;
                        }
                        let row = Value::list(std::mem::take(&mut self.row));
                        self.record_bytes = 0;
                        return Ok(Some(row));
                    }
                }
                _ => {
                    self.field.push(c);
                    self.at_field_start = false;
                }
            }
        }
    }

    fn finish(&mut self) -> std::result::Result<Option<Value>, String> {
        if self.quote_pending {
            self.quote_pending = false;
            self.in_quotes = false;
            self.quote_closed = true;
        }
        if self.in_quotes {
            return Err(format!(
                "Invalid CSV at line {}: unterminated quoted field",
                self.record_line
            ));
        }
        if self.at_field_start && self.row.is_empty() {
            return Ok(None);
        }
        let cell = if self.was_quoted {
            std::mem::take(&mut self.field)
        } else {
            self.field.trim().to_string()
        };
        self.field.clear();
        self.row.push(Value::Text(cell));
        self.was_quoted = false;
        self.at_field_start = true;
        self.record_bytes = 0;
        Ok(Some(Value::list(std::mem::take(&mut self.row))))
    }
}

enum StreamReader {
    Lines(LineReader),
    Json(JsonReader),
    Csv(CsvReader),
}

/// One open reader.
struct Open {
    id: u64,
    token: String,
    path: String,
    stream_type: StreamType,
    reader: StreamReader,
}

/// One reader that reached end of file or failed to decode.
struct Finished {
    id: u64,
    token: String,
    stream_type: StreamType,
}

/// The table of readers one program running on one thread holds.
struct Registry {
    serial: u64,
    open: Vec<Open>,
    finished: Vec<Finished>,
}

impl Registry {
    fn new() -> Registry {
        Registry {
            serial: 0,
            open: Vec::new(),
            finished: Vec::new(),
        }
    }

    /// Records a file reader as finished, keeping the finished list bounded.
    fn finish(&mut self, id: u64, token: String) {
        self.finish_kind(id, token, StreamType::Files);
    }

    /// Records a reader of any streaming surface as finished, keeping the
    /// finished list bounded.
    fn finish_kind(&mut self, id: u64, token: String, stream_type: StreamType) {
        self.finished.push(Finished {
            id,
            token,
            stream_type,
        });
        if self.finished.len() > MAX_FINISHED {
            self.finished.remove(0);
        }
    }
}

thread_local! {
    /// The table of readers the program running on this thread holds.
    ///
    /// Scoped to the thread rather than to the process: a native program runs
    /// on a thread of its own, so a program that forgets to close its readers
    /// cannot take the slots of the program after it — the thread ends and the
    /// table, with every reader in it, is dropped. A host that runs several
    /// programs on one thread calls [`reset`] at each boundary instead.
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::new());
}

/// Releases every reader the calling thread's program holds.
///
/// This is the program-boundary hook: the REPL calls it on `:reset` and when a
/// session is made, each program VM (both the tree-walker and the bytecode
/// VM) when it is built at the start of a run, and the inline wasm path (which
/// has no thread of its own) at the start of a program. Dropping the entries
/// closes their OS handles. The serial is kept rather than reset, so an id is
/// never handed out twice on one thread even across a reset: a handle from the
/// program before still names a reader that is gone.
pub fn reset() {
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        registry.open.clear();
        registry.finished.clear();
    });
}

/// `files.open_lines(path)` — opens `path` and answers a reader handle.
///
/// The open itself reads nothing, so a line that is not valid UTF-8 fails at
/// the line that holds it rather than here. A path that is not there, or is
/// not readable, is an `IoError` naming the path.
pub fn open(args: &[Value], span: Span) -> Result<Value> {
    let Some(path) = args.first().and_then(crate::path::text_of) else {
        return Err(Error::Runtime(
            "files.open_lines requires a text path or a path value".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        // The bound is checked before the file is opened, so a refused open
        // never holds a descriptor even briefly, and the refusal does not
        // depend on whether the path happens to exist: at the bound a missing
        // path is refused for the same reason an existing one is.
        refuse_when_full(&registry, path, span)?;
        let reader = crate::vfs::open_lines(path)
            .map_err(|error| Error::Io(format!("Failed to open '{path}': {error}")))?;
        open_in(&mut registry, path, reader, span)
    })
}

/// `files.next_line(handle)` — the next line, or `nothing` at end of file.
pub fn next_line(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "files.next_line requires a file reader handle from files.open_lines".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| next_line_in(&mut cell.borrow_mut(), "files.next_line", handle, span))
}

/// `files.close(handle)` — releases the reader and its OS handle.
pub fn close(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "files.close requires a file reader handle from files.open_lines".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| close_in(&mut cell.borrow_mut(), "files.close", handle, span))
}

/// `json.open_lines(path)` — opens a JSON Lines file as a streaming handle.
pub fn json_open_lines(args: &[Value], span: Span) -> Result<Value> {
    let Some(path) = args.first().and_then(crate::path::text_of) else {
        return Err(Error::Runtime(
            "json.open_lines requires a text path or a path value".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        refuse_when_full_for(&registry, "json.open_lines", StreamType::Json, path, span)?;
        let reader = crate::vfs::open_lines(path)
            .map_err(|error| Error::Io(format!("Failed to open '{path}': {error}")))?;
        open_stream_in(
            &mut registry,
            path,
            StreamType::Json,
            StreamReader::Json(JsonReader { reader, line: 0 }),
            span,
        )
    })
}

/// `json.next_item(handle)` — the next JSON value, or `nothing` at end of file.
pub fn json_next_item(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "json.next_item requires a json reader handle from json.open_lines".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| json_next_item_in(&mut cell.borrow_mut(), "json.next_item", handle, span))
}

/// `json.close(handle)` — releases a JSON Lines reader.
pub fn json_close(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "json.close requires a json reader handle from json.open_lines".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| {
        close_kind_in(
            &mut cell.borrow_mut(),
            "json.close",
            handle,
            span,
            StreamType::Json,
        )
    })
}

/// `csv.open_stream(path)` — opens a CSV file as a streaming handle.
pub fn csv_open_stream(args: &[Value], span: Span) -> Result<Value> {
    let Some(path) = args.first().and_then(crate::path::text_of) else {
        return Err(Error::Runtime(
            "csv.open_stream requires a text path or a path value".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        refuse_when_full_for(&registry, "csv.open_stream", StreamType::Csv, path, span)?;
        let reader = crate::vfs::open_lines(path)
            .map_err(|error| Error::Io(format!("Failed to open '{path}': {error}")))?;
        open_stream_in(
            &mut registry,
            path,
            StreamType::Csv,
            StreamReader::Csv(CsvReader::new(reader)),
            span,
        )
    })
}

/// `csv.next_row(handle)` — the next row, or `nothing` at end of file.
pub fn csv_next_row(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "csv.next_row requires a csv reader handle from csv.open_stream".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| csv_next_row_in(&mut cell.borrow_mut(), "csv.next_row", handle, span))
}

/// `csv.close(handle)` — releases a CSV reader.
pub fn csv_close(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "csv.close requires a csv reader handle from csv.open_stream".to_string(),
            span,
        ));
    };
    REGISTRY.with(|cell| {
        close_kind_in(
            &mut cell.borrow_mut(),
            "csv.close",
            handle,
            span,
            StreamType::Csv,
        )
    })
}

/// Refuses a reader when every slot is taken, naming the path that was asked
/// for. Shared by [`open`] — which checks before opening the OS file so a
/// refused open never holds a descriptor — and [`open_in`], which keeps the
/// bound pinned for a registry a test owns.
fn refuse_when_full(registry: &Registry, path: &str, span: Span) -> Result<()> {
    refuse_when_full_for(registry, "files.open_lines", StreamType::Files, path, span)
}

fn refuse_when_full_for(
    registry: &Registry,
    call: &str,
    stream_type: StreamType,
    path: &str,
    span: Span,
) -> Result<()> {
    if registry.open.len() >= MAX_READERS {
        return Err(Error::Runtime(
            format!(
                "{call}: this program already holds {MAX_READERS} open {} readers, the most \
                 it allows; close one before opening '{path}'",
                stream_type.noun()
            ),
            span,
        ));
    }
    Ok(())
}

/// Opens a file reader into `registry`. Split out so the slot bound and the
/// serial check are testable against a registry a test owns, rather than the
/// thread's table other tests in the same binary might be using at the same
/// time.
fn open_in(registry: &mut Registry, path: &str, reader: LineReader, span: Span) -> Result<Value> {
    open_stream_in(
        registry,
        path,
        StreamType::Files,
        StreamReader::Lines(reader),
        span,
    )
}

fn open_stream_in(
    registry: &mut Registry,
    path: &str,
    stream_type: StreamType,
    reader: StreamReader,
    span: Span,
) -> Result<Value> {
    refuse_when_full_for(registry, stream_type.open_call(), stream_type, path, span)?;
    registry.serial = registry.serial.wrapping_add(1);
    // `serial` starts at zero and is incremented before use, so it names a
    // reader only once it is positive; a wrapped counter skips zero rather than
    // handing an old handle's id out again.
    if registry.serial == 0 {
        registry.serial = 1;
    }
    let id = registry.serial;
    let token = random_serial(stream_type, span)?;
    registry.open.push(Open {
        id,
        token: token.clone(),
        path: path.to_string(),
        stream_type,
        reader,
    });
    let mut fields = Fields::new();
    fields.insert(
        KIND_FIELD.to_string(),
        Value::Text(stream_type.marker().to_string()),
    );
    fields.insert(ID_FIELD.to_string(), Value::Number(id as f64));
    fields.insert(TOKEN_FIELD.to_string(), Value::Text(token));
    fields.insert("path".to_string(), Value::Text(path.to_string()));
    Ok(Value::record(fields))
}

/// What a handle names.
enum Named {
    /// The index of a live reader in `registry.open`.
    Open(usize),
    /// The index of a finished reader in `registry.finished`.
    Finished(usize),
}

/// Resolves `handle` to the reader it names, or refuses it by name.
///
/// The registry is the authority on whether a record is a live handle: the
/// marker, the id and the serial all have to match a reader this program
/// issued. The serial is random, so a record built by hand cannot guess one
/// from the id it copies off a real handle.
fn named(registry: &Registry, call: &str, handle: &Value, span: Span) -> Result<Named> {
    named_for(registry, call, handle, span, StreamType::from_call(call))
}

fn named_for(
    registry: &Registry,
    call: &str,
    handle: &Value,
    span: Span,
    expected: StreamType,
) -> Result<Named> {
    let noun = expected.noun();
    let refuse = |detail: String| {
        Err(Error::Runtime(
            format!(
                "{call} requires a {noun} reader handle from {}, but was given {}{detail}",
                expected.open_call(),
                if handle.type_name() == "record" {
                    format!("a record that is not a live {noun} reader handle")
                } else {
                    handle.type_name().to_string()
                }
            ),
            span,
        ))
    };
    let ValueKind::Record(fields) = handle.kind() else {
        return refuse(String::new());
    };
    let Some(ValueKind::Text(marker)) = fields.get(KIND_FIELD).map(Value::kind) else {
        return refuse(String::new());
    };
    if marker.as_str() != expected.marker() {
        return refuse(String::new());
    }
    let Some(ValueKind::Number(number)) = fields.get(ID_FIELD).map(Value::kind) else {
        return refuse(" whose id is not a reader's".to_string());
    };
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 {
        return refuse(" whose id is not a reader's".to_string());
    }
    let id = number as u64;
    let Some(ValueKind::Text(token)) = fields.get(TOKEN_FIELD).map(Value::kind) else {
        return refuse(" with no serial".to_string());
    };
    let token = token.to_string();

    if let Some(index) = registry.open.iter().position(|open| open.id == id) {
        if registry.open[index].token != token {
            return refuse(format!(
                "; that serial is not the one this program issued for id {id}"
            ));
        }
        if registry.open[index].stream_type != expected {
            return refuse(String::new());
        }
        return Ok(Named::Open(index));
    }
    if let Some(index) = registry.finished.iter().position(|finished| {
        finished.id == id && finished.token == token && finished.stream_type == expected
    }) {
        return Ok(Named::Finished(index));
    }
    Err(Error::Runtime(
        format!(
            "{call}: {noun} reader id {id} is closed or was never issued; open one with {}",
            expected.open_call()
        ),
        span,
    ))
}

/// `files.next_line(handle)` against `registry`.
fn next_line_in(registry: &mut Registry, call: &str, handle: &Value, span: Span) -> Result<Value> {
    match named(registry, call, handle, span)? {
        Named::Finished(_) => Ok(Value::Nothing()),
        Named::Open(index) => {
            let label = registry.open[index].path.clone();
            let step = match &mut registry.open[index].reader {
                StreamReader::Lines(reader) => reader.next_line(),
                _ => unreachable!("a files handle holds a line reader"),
            };
            match step {
                Ok(Some(line)) => Ok(Value::Text(line)),
                // End of file or a line that does not decode: either way the
                // reader is done and its OS handle is dropped here.
                Ok(None) => {
                    finish_open_entry(registry, index);
                    Ok(Value::Nothing())
                }
                Err(error) => {
                    // A line that does not decode finishes the file reader,
                    // matching the documented `files.open_lines` contract: the
                    // OS handle is released, the next read answers nothing, and
                    // `files.close` still succeeds.
                    finish_open_entry(registry, index);
                    Err(Error::Io(format!("Failed to read '{label}': {error}")))
                }
            }
        }
    }
}

/// `json.next_item(handle)` against `registry`.
fn json_next_item_in(
    registry: &mut Registry,
    call: &str,
    handle: &Value,
    span: Span,
) -> Result<Value> {
    match named_for(registry, call, handle, span, StreamType::Json)? {
        Named::Finished(_) => Ok(Value::Nothing()),
        Named::Open(index) => loop {
            let label = registry.open[index].path.clone();
            let line_number = match &mut registry.open[index].reader {
                StreamReader::Json(reader) => {
                    reader.line += 1;
                    reader.line
                }
                _ => unreachable!("a json handle holds a JSON Lines reader"),
            };
            let step = match &mut registry.open[index].reader {
                StreamReader::Json(reader) => reader.reader.next_line_bounded(MAX_RECORD_BYTES),
                _ => unreachable!("a json handle holds a JSON Lines reader"),
            };
            match step {
                Ok(None) => {
                    finish_open_entry(registry, index);
                    return Ok(Value::Nothing());
                }
                Err(error) => {
                    finish_open_entry(registry, index);
                    return Err(Error::Runtime(
                        format!("Invalid JSON on line {line_number} of '{label}': {error}"),
                        span,
                    ));
                }
                Ok(Some(raw)) => {
                    let raw = if line_number == 1 {
                        raw.strip_prefix('\u{feff}').unwrap_or(&raw)
                    } else {
                        &raw
                    };
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match crate::runtime::parse_json_document(trimmed) {
                        Ok(value) => return Ok(value),
                        Err(message) => {
                            finish_open_entry(registry, index);
                            return Err(Error::Runtime(
                                format!(
                                    "Invalid JSON on line {line_number} of '{label}': {}",
                                    message.trim_start_matches("Invalid JSON: ")
                                ),
                                span,
                            ));
                        }
                    }
                }
            }
        },
    }
}

/// `csv.next_row(handle)` against `registry`.
fn csv_next_row_in(
    registry: &mut Registry,
    call: &str,
    handle: &Value,
    span: Span,
) -> Result<Value> {
    match named_for(registry, call, handle, span, StreamType::Csv)? {
        Named::Finished(_) => Ok(Value::Nothing()),
        Named::Open(index) => {
            let label = registry.open[index].path.clone();
            let step = match &mut registry.open[index].reader {
                StreamReader::Csv(reader) => reader.next_row(),
                _ => unreachable!("a csv handle holds a CSV reader"),
            };
            match step {
                Ok(Some(row)) => Ok(row),
                Ok(None) => {
                    finish_open_entry(registry, index);
                    Ok(Value::Nothing())
                }
                Err(message) => {
                    finish_open_entry(registry, index);
                    Err(Error::Runtime(
                        format!("{call} on '{label}': {message}"),
                        span,
                    ))
                }
            }
        }
    }
}

fn finish_open_entry(registry: &mut Registry, index: usize) {
    let open = registry.open.remove(index);
    if open.stream_type == StreamType::Files {
        registry.finish(open.id, open.token);
    } else {
        registry.finish_kind(open.id, open.token, open.stream_type);
    }
}

/// `files.close(handle)` against `registry`.
fn close_in(registry: &mut Registry, call: &str, handle: &Value, span: Span) -> Result<Value> {
    close_kind_in(registry, call, handle, span, StreamType::from_call(call))
}

fn close_kind_in(
    registry: &mut Registry,
    call: &str,
    handle: &Value,
    span: Span,
    expected: StreamType,
) -> Result<Value> {
    match named_for(registry, call, handle, span, expected)? {
        Named::Open(index) => {
            registry.open.remove(index);
            Ok(Value::Nothing())
        }
        Named::Finished(index) => {
            registry.finished.remove(index);
            Ok(Value::Nothing())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_file(tag: &str, content: &str) -> String {
        // Named for this process as well as this test: two `cargo test`
        // processes in one checkout share `target/tmp`, and a directory one
        // removes at setup must not be the one the other is reading.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/p177-unit")
            .join(format!("{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let path = dir.join("data.txt");
        std::fs::write(&path, content).expect("fixture written");
        path.to_string_lossy().into_owned()
    }

    /// A record spelled the way a program would build one by hand.
    fn handle_value(id: u64, token: &str) -> Value {
        let mut fields = Fields::new();
        fields.insert(KIND_FIELD.to_string(), Value::Text(KIND_VALUE.to_string()));
        fields.insert(ID_FIELD.to_string(), Value::Number(id as f64));
        fields.insert(TOKEN_FIELD.to_string(), Value::Text(token.to_string()));
        Value::record(fields)
    }

    /// The serial a handle record carries.
    fn token_of(handle: &Value) -> String {
        let ValueKind::Record(fields) = handle.kind() else {
            panic!("a reader handle is a record, got {handle}");
        };
        let Some(ValueKind::Text(token)) = fields.get(TOKEN_FIELD).map(Value::kind) else {
            panic!("a reader handle carries a serial, got {handle}");
        };
        token.to_string()
    }

    #[test]
    fn edge_the_reader_registry_is_bounded_and_never_reuses_an_id() {
        let span = Span::new(1, 1);
        let path = scratch_file("bounded", "a\nb\n");
        let mut registry = Registry::new();
        let mut first = None;
        for _ in 0..MAX_READERS {
            let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
            let handle = open_in(&mut registry, &path, reader, span).expect("a slot is free");
            if first.is_none() {
                first = Some(handle);
            }
        }
        let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let error = open_in(&mut registry, &path, reader, span)
            .expect_err("a full registry refuses another reader");
        assert!(
            error.to_string().contains("open file readers"),
            "the refusal must name the bound: {error}"
        );

        // Closing releases the descriptor and the slot, and the next open gets
        // an id of its own: the old handle never reaches the new reader.
        let first = first.expect("the first handle was recorded");
        close_in(&mut registry, "files.close", &first, span).expect("a live handle closes");
        let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let fresh = open_in(&mut registry, &path, reader, span).expect("the slot is free again");
        assert_ne!(first, fresh, "a new reader must not reuse an id");
        let stale = close_in(&mut registry, "files.close", &first, span)
            .expect_err("a closed handle names no live reader");
        assert!(
            stale.to_string().contains("closed"),
            "the refusal must say the reader is closed: {stale}"
        );

        // Reading to end of file releases the slot without `files.close`, and
        // leaves the handle answering `nothing` until it is closed.
        let mut lines = 0;
        loop {
            match next_line_in(&mut registry, "files.next_line", &fresh, span) {
                Ok(value) if matches!(value.kind(), ValueKind::Text(_)) => lines += 1,
                Ok(value) => {
                    assert!(matches!(value.kind(), ValueKind::Nothing));
                    break;
                }
                Err(error) => panic!("the fixture should read cleanly: {error}"),
            }
        }
        assert_eq!(lines, 2);
        assert_eq!(
            registry.open.len(),
            MAX_READERS - 1,
            "end of file freed its slot"
        );
        close_in(&mut registry, "files.close", &fresh, span)
            .expect("closing a finished reader succeeds");
        assert_eq!(
            registry.finished.len(),
            0,
            "closing a finished reader forgets it"
        );
    }

    #[test]
    fn edge_the_finished_list_is_bounded() {
        let mut registry = Registry::new();
        for index in 0..(MAX_FINISHED as u64 + 10) {
            registry.finish(index + 1, format!("reader-{}", index + 1));
        }
        assert_eq!(
            registry.finished.len(),
            MAX_FINISHED,
            "forgotten finished readers must not accumulate"
        );
        assert_eq!(
            registry.finished.first().map(|entry| entry.id),
            Some(11),
            "the oldest finished readers are the ones forgotten"
        );
    }

    #[test]
    fn edge_a_reader_serial_is_not_derivable_from_its_id() {
        let span = Span::new(1, 1);
        let path = scratch_file("serial", "line\n");
        let mut first = Registry::new();
        let mut second = Registry::new();
        let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let a = open_in(&mut first, &path, reader, span).expect("the first registry opens");
        let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let b = open_in(&mut second, &path, reader, span).expect("the second registry opens");

        // Both registries hand out id 1 for their first reader. A serial that
        // were `reader-1` — a function of the id — would be identical here and
        // any program could spell it. The serials differ because they are
        // drawn from the host's random source, not made from the id.
        let (token_a, token_b) = (token_of(&a), token_of(&b));
        let id_of = |handle: &Value| {
            let ValueKind::Record(fields) = handle.kind() else {
                panic!("a reader handle is a record, got {handle}");
            };
            let Some(ValueKind::Number(id)) = fields.get(ID_FIELD).map(Value::kind) else {
                panic!("a reader handle carries an id, got {handle}");
            };
            id
        };
        assert_eq!(id_of(&a), 1.0, "the first registry's first reader is id 1");
        assert_eq!(
            id_of(&b),
            1.0,
            "the second registry's first reader is id 1 too"
        );
        assert_ne!(
            token_a, token_b,
            "two readers with the same id must not share a serial"
        );
        assert_ne!(
            token_a,
            format!("reader-{}", 1),
            "a serial must not be derivable from the id it accompanies"
        );
        assert_eq!(
            token_a.len(),
            TOKEN_BYTES * 2,
            "a serial is {TOKEN_BYTES} random bytes in hex"
        );

        // The old, derivable spelling names a live id in `first` and is still
        // refused: the id is not the capability, the serial is.
        let forged = handle_value(1, "reader-1");
        let error = next_line_in(&mut first, "files.next_line", &forged, span)
            .expect_err("a forged record names no live reader");
        assert!(
            error.to_string().contains("serial"),
            "the refusal must name the serial: {error}"
        );
        // Another registry's serial for the same id is refused too.
        let crossed = handle_value(1, &token_b);
        let error = next_line_in(&mut first, "files.next_line", &crossed, span)
            .expect_err("a serial from another registry names no live reader");
        assert!(
            error.to_string().contains("serial"),
            "the refusal must name the serial: {error}"
        );
        // The handle the registry did issue still reads its line.
        let line = next_line_in(&mut first, "files.next_line", &a, span)
            .expect("the issued handle names its reader");
        assert_eq!(line, Value::Text("line".to_string()));
    }

    #[test]
    fn edge_the_oldest_finished_reader_is_forgotten_past_the_bound() {
        let span = Span::new(1, 1);
        let path = scratch_file("forgotten", "only\n");
        let mut registry = Registry::new();
        let reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let handle = open_in(&mut registry, &path, reader, span).expect("a slot is free");
        let line = next_line_in(&mut registry, "files.next_line", &handle, span)
            .expect("the one line is read");
        assert_eq!(line, Value::Text("only".to_string()));
        let end = next_line_in(&mut registry, "files.next_line", &handle, span)
            .expect("end of file is an answer, not a failure");
        assert!(matches!(end.kind(), ValueKind::Nothing));
        assert_eq!(registry.finished.len(), 1, "the reader is finished");

        // Fill the rest of the finished list without pushing this one out: at
        // the bound it is still remembered and keeps answering `nothing`.
        for index in 0..(MAX_FINISHED as u64 - 1) {
            registry.finish(1_000 + index, format!("other-{index}"));
        }
        assert_eq!(registry.finished.len(), MAX_FINISHED);
        let end = next_line_in(&mut registry, "files.next_line", &handle, span)
            .expect("a finished reader at the bound is still remembered");
        assert!(matches!(end.kind(), ValueKind::Nothing));

        // One more finish evicts the oldest entry — this reader. Its handle is
        // now refused as closed, for reading and for closing alike.
        registry.finish(9_999, "other-last".to_string());
        assert_eq!(
            registry.finished.first().map(|entry| entry.id),
            Some(1_000),
            "only the oldest entry is forgotten"
        );
        let error = next_line_in(&mut registry, "files.next_line", &handle, span)
            .expect_err("a forgotten finished reader is refused");
        assert!(
            error.to_string().contains("closed or was never issued"),
            "the refusal must say the reader is closed: {error}"
        );
        let error = close_in(&mut registry, "files.close", &handle, span)
            .expect_err("closing a forgotten finished reader is refused too");
        assert!(
            error.to_string().contains("closed or was never issued"),
            "the refusal must say the reader is closed: {error}"
        );

        // The newest finished reader is still remembered.
        let newest = handle_value(9_999, "other-last");
        let end = next_line_in(&mut registry, "files.next_line", &newest, span)
            .expect("a recently finished reader is still remembered");
        assert!(matches!(end.kind(), ValueKind::Nothing));
    }

    #[test]
    fn edge_open_at_the_bound_refuses_before_touching_the_file() {
        let span = Span::new(1, 1);
        let path = scratch_file("bound-order", "a\n");
        let missing = std::path::Path::new(&path)
            .with_file_name("never-written.txt")
            .to_string_lossy()
            .into_owned();
        let _ = std::fs::remove_file(&missing);
        reset();

        let mut held = Vec::new();
        for _ in 0..MAX_READERS {
            held.push(open(&[Value::Text(path.clone())], span).expect("a slot is free"));
        }

        // An existing path and a path that is not there are refused for the
        // same reason: the bound is checked before the OS file is opened, so a
        // refused open holds no descriptor even briefly and the refusal does
        // not depend on whether the path happens to exist.
        for candidate in [path.clone(), missing.clone()] {
            let error = open(&[Value::Text(candidate)], span)
                .expect_err("a full table refuses another reader");
            let message = error.to_string();
            assert!(
                message.contains("open file readers"),
                "the refusal must name the bound, not the open: {message}"
            );
            assert!(
                !message.contains("Failed to open"),
                "the bound must be checked before the file is opened: {message}"
            );
        }

        // Closing one frees the slot, so the same missing path is then refused
        // by the open it could not do, in the documented sentence.
        close(std::slice::from_ref(&held[0]), span).expect("a live handle closes");
        let error = open(&[Value::Text(missing)], span).expect_err("the file is not there");
        assert!(
            error.to_string().contains("Failed to open"),
            "with a free slot the open is attempted and its failure named: {error}"
        );
        reset();
    }

    #[test]
    fn edge_reset_releases_every_reader_the_program_held() {
        let span = Span::new(1, 1);
        let path = scratch_file("reset", "a\nb\n");
        let handle = open(&[Value::Text(path.clone())], span).expect("the fixture opens");
        let line = next_line(std::slice::from_ref(&handle), span).expect("a live reader answers");
        assert_eq!(line, Value::Text("a".to_string()));

        reset();

        // The handle names a reader from before the reset: the table is empty
        // again, so it is refused rather than reaching another program's file.
        let error = next_line(std::slice::from_ref(&handle), span)
            .expect_err("a reset releases the reader the handle named");
        assert!(
            error.to_string().contains("closed or was never issued"),
            "the refusal must say the reader is gone: {error}"
        );
        let error = close(&[handle], span).expect_err("closing it after a reset is refused too");
        assert!(
            error.to_string().contains("closed or was never issued"),
            "the refusal must say the reader is gone: {error}"
        );

        // And a reader opened after the reset works, with an id of its own.
        let fresh = open(&[Value::Text(path)], span).expect("the table is free again");
        let line = next_line(std::slice::from_ref(&fresh), span).expect("a fresh reader answers");
        assert_eq!(line, Value::Text("a".to_string()));
        close(&[fresh], span).expect("a fresh reader closes");
        reset();
    }

    #[test]
    fn edge_a_handle_prints_as_a_debugging_record_with_its_random_serial() {
        let span = Span::new(1, 1);
        let path = scratch_file("printed", "line\n");
        let mut registry = Registry::new();
        let first_reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let first = open_in(&mut registry, &path, first_reader, span).expect("first opens");
        let second_reader = crate::vfs::open_lines(&path).expect("the fixture opens");
        let second = open_in(&mut registry, &path, second_reader, span).expect("second opens");

        // The documented contract is that a printed handle is a debugging
        // view, not a stable identifier: its text is the record's fields,
        // including the random serial, so it changes between openings/runs.
        for handle in [&first, &second] {
            let printed = handle.to_string();
            assert!(
                printed.contains("kind: file_reader"),
                "the printout must name the handle kind: {printed}"
            );
            assert!(
                printed.contains("id: "),
                "the printout must show the reader id: {printed}"
            );
            assert!(
                printed.contains(&format!("path: {path}")),
                "the printout must show the path: {printed}"
            );
            let token = token_of(handle);
            assert_eq!(
                token.len(),
                TOKEN_BYTES * 2,
                "the serial is {TOKEN_BYTES} random bytes in hex"
            );
            assert!(
                token
                    .chars()
                    .all(|digit| digit.is_ascii_digit() || ('a'..='f').contains(&digit)),
                "the serial must be lowercase hex: {token}"
            );
            assert!(
                printed.contains(&format!("token: {token}")),
                "the printout must include the serial that makes it unstable: {printed}"
            );
        }
        assert_ne!(
            first.to_string(),
            second.to_string(),
            "two handles must not print with the same random serial"
        );
    }
}
