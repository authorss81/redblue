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
//! Each one carries the reader's id and the serial issued for it. An id is
//! never reused, so a stale handle can never reach a later reader's file: it
//! either names the reader it was issued for or is refused by name.
//!
//! **A reader releases its OS handle at the earliest of three moments:** when
//! `next_line` answers `nothing` for the end of the file (the entry is
//! *finished*, and further calls keep answering `nothing` until `files.close`
//! or until the finished list forgets it), when a line fails to decode (the
//! error names the path and the entry is finished the same way), and when
//! `files.close` is called. `files.close` on a finished reader succeeds; on a
//! reader that was already closed it is a clean error, because the handle is
//! no longer live.
//!
//! A process holds at most [`MAX_READERS`] open readers at once. Walking any
//! number of files one after another without calling `files.close` therefore
//! never runs out: reaching the end of a file closes its descriptor and frees
//! the slot it held. Opening one more while every slot is still open is a
//! clean error rather than an unbounded set of descriptors. The finished list
//! is bounded too ([`MAX_FINISHED`]), so a program that forgets finished
//! handles leaks nothing; a handle forgotten that way is refused as closed.

use std::sync::{Mutex, MutexGuard, OnceLock};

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

/// The most finished readers a process remembers.
///
/// A handle that reached the end of its file keeps answering `nothing` until
/// `files.close` or until this many later readers have finished, whichever
/// comes first. Remembering every finished reader forever would be a leak in
/// a long-running program that never closes; remembering this many is enough
/// for any loop that walks a file to its end and closes it.
const MAX_FINISHED: usize = 1024;

/// The field that marks a record as a file reader handle.
const KIND_FIELD: &str = "kind";
const KIND_VALUE: &str = "file_reader";
/// The id the registry issued for the reader.
const ID_FIELD: &str = "id";
/// The serial the registry issued for that id.
const TOKEN_FIELD: &str = "token";

/// One open reader.
struct Open {
    id: u64,
    token: String,
    path: String,
    reader: LineReader,
}

/// One reader that reached end of file or failed to decode.
struct Finished {
    id: u64,
    token: String,
}

/// The process-wide table of readers.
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

    /// Records a reader as finished, keeping the finished list bounded.
    fn finish(&mut self, id: u64, token: String) {
        self.finished.push(Finished { id, token });
        if self.finished.len() > MAX_FINISHED {
            self.finished.remove(0);
        }
    }
}

/// The one registry a running process has.
fn registry() -> MutexGuard<'static, Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| Mutex::new(Registry::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    let reader = crate::vfs::open_lines(path)
        .map_err(|error| Error::Io(format!("Failed to open '{path}': {error}")))?;
    let mut registry = registry();
    open_in(&mut registry, path, reader, span)
}

/// `files.next_line(handle)` — the next line, or `nothing` at end of file.
pub fn next_line(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "files.next_line requires a file reader handle from files.open_lines".to_string(),
            span,
        ));
    };
    let mut registry = registry();
    next_line_in(&mut registry, "files.next_line", handle, span)
}

/// `files.close(handle)` — releases the reader and its OS handle.
pub fn close(args: &[Value], span: Span) -> Result<Value> {
    let Some(handle) = args.first() else {
        return Err(Error::Runtime(
            "files.close requires a file reader handle from files.open_lines".to_string(),
            span,
        ));
    };
    let mut registry = registry();
    close_in(&mut registry, "files.close", handle, span)
}

/// Opens a reader into `registry`. Split out so the slot bound is testable
/// against a registry a test owns, rather than the process-global one other
/// tests in the same binary are using at the same time.
fn open_in(registry: &mut Registry, path: &str, reader: LineReader, span: Span) -> Result<Value> {
    if registry.open.len() >= MAX_READERS {
        return Err(Error::Runtime(
            format!(
                "files.open_lines: this process already holds {MAX_READERS} open file \
                 readers, the most it allows; close one before opening '{path}'"
            ),
            span,
        ));
    }
    registry.serial = registry.serial.wrapping_add(1);
    // `serial` starts at zero and is incremented before use, so it names a
    // reader only once it is positive; a wrapped counter skips zero rather than
    // handing an old handle's id out again.
    if registry.serial == 0 {
        registry.serial = 1;
    }
    let id = registry.serial;
    let token = format!("reader-{id}");
    registry.open.push(Open {
        id,
        token: token.clone(),
        path: path.to_string(),
        reader,
    });
    let mut fields = Fields::new();
    fields.insert(KIND_FIELD.to_string(), Value::Text(KIND_VALUE.to_string()));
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
/// marker, the id and the serial all have to match a reader this process
/// issued.
fn named(registry: &Registry, call: &str, handle: &Value, span: Span) -> Result<Named> {
    let refuse = |detail: String| {
        Err(Error::Runtime(
            format!(
                "{call} requires a file reader handle from files.open_lines, but was given \
                 {}{detail}",
                if handle.type_name() == "record" {
                    "a record that is not a live file reader handle".to_string()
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
    if marker.as_str() != KIND_VALUE {
        return refuse(String::new());
    }
    let Some(ValueKind::Number(number)) = fields.get(ID_FIELD).map(Value::kind) else {
        return refuse(" whose id is not a reader's".to_string());
    };
    if !number.is_finite() || number.fract() != 0.0 || *number < 0.0 {
        return refuse(" whose id is not a reader's".to_string());
    }
    let id = *number as u64;
    let Some(ValueKind::Text(token)) = fields.get(TOKEN_FIELD).map(Value::kind) else {
        return refuse(" with no serial".to_string());
    };
    let token = token.to_string();

    if let Some(index) = registry.open.iter().position(|open| open.id == id) {
        if registry.open[index].token != token {
            return refuse(format!(
                "; that serial is not the one this process issued for id {id}"
            ));
        }
        return Ok(Named::Open(index));
    }
    if let Some(index) = registry
        .finished
        .iter()
        .position(|finished| finished.id == id && finished.token == token)
    {
        return Ok(Named::Finished(index));
    }
    Err(Error::Runtime(
        format!(
            "{call}: file reader id {id} is closed or was never issued; open one with \
             files.open_lines"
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
            let id = registry.open[index].id;
            let token = registry.open[index].token.clone();
            let step = registry.open[index].reader.next_line();
            match step {
                Ok(Some(line)) => Ok(Value::Text(line)),
                // End of file or a line that does not decode: either way the
                // reader is done and its OS handle is dropped here.
                Ok(None) => {
                    registry.open.remove(index);
                    registry.finish(id, token);
                    Ok(Value::Nothing())
                }
                Err(error) => {
                    registry.open.remove(index);
                    registry.finish(id, token);
                    Err(Error::Io(format!("Failed to read '{label}': {error}")))
                }
            }
        }
    }
}

/// `files.close(handle)` against `registry`.
fn close_in(registry: &mut Registry, call: &str, handle: &Value, span: Span) -> Result<Value> {
    match named(registry, call, handle, span)? {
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
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/p177-unit")
            .join(tag);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        let path = dir.join("data.txt");
        std::fs::write(&path, content).expect("fixture written");
        path.to_string_lossy().into_owned()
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
}
