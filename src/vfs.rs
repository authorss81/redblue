//! The filesystem the `files` and `bytes` modules talk to.
//!
//! On a native target this is `std::fs`, re-exported name for name — the same
//! functions, the same `std::io::Result`, the same error kinds — so every
//! `files.*` and `bytes.write` call is the code it always was and its error text
//! is unchanged.
//!
//! `wasm32-unknown-unknown` has no filesystem at all: `std::fs` compiles in and
//! every call fails with "operation not supported on this platform". A
//! playground with no file module cannot run `examples/files.rb`, and that
//! example is part of the specification-by-example, so on that target this
//! module supplies a filesystem in memory: a flat map from path to content that
//! lives for the life of the module instance.
//!
//! This is an I/O-boundary difference and nothing else. `files.read` still reads
//! what `files.write` wrote, `files.exists` still answers about a file another
//! call created — and about the directory that file sits in, which the native
//! `Path::exists` answers for and this has to answer for too — `files.copy` and
//! `files.rename` still move content, and a path nobody wrote is still an error
//! rather than an empty file. What differs is where the bytes go, and that a
//! browser tab cannot see the disk. What an in-memory filesystem does not offer
//! — permissions, symlinks, and *empty* directories — it does not offer
//! silently either: `files.read` of a directory-shaped path is an
//! `IsADirectory`, exactly as it would be against a disk, and the one
//! directory case it cannot reproduce is written down at
//! [`memory::exists`].
//!
//! **Every path into the filesystem goes through here.** A `std::fs` call left
//! in a builtin compiles on `wasm32-unknown-unknown`, fails there at runtime,
//! and passes `cargo test` on the host — so `bytes.write` would have written to
//! a disk the playground cannot see while `files.write` wrote to the map, and
//! the two would disagree only in the one environment nobody tests in.

#[cfg(not(target_arch = "wasm32"))]
pub use std::fs::{copy, read_to_string, remove_file, rename, write};

/// One line from `reader`, split the way `str::lines` splits a whole text.
///
/// `read_until(b'\n')` holds at most the line being read, so a caller walking
/// a file through this holds one line rather than the whole file — which is
/// the reason `files.open_lines` exists beside `files.lines`. The line ending
/// is `\n`, or `\r\n` when a `\r` comes right before it; a lone `\r` that is
/// not followed by `\n` is part of the line, and the last line has no ending
/// if the file does not end in one. Those are `str::lines`' own rules, so the
/// streaming reader and `files.lines` answer the same lines for every file.
///
/// A line that is not valid UTF-8 is an `InvalidData` error with the wording
/// `std::fs::read_to_string` uses, so a program reading the message reads the
/// same sentence in the native and in-memory builds.
fn next_streamed_line<R: std::io::BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> std::io::Result<Option<String>> {
    next_streamed_line_bounded(reader, buffer, usize::MAX)
}

/// The same line reader, refusing a line longer than `limit` bytes before the
/// buffer grows past the bound. A streaming format caller uses this so a
/// multi-gigabyte single line cannot exhaust memory.
fn next_streamed_line_bounded<R: std::io::BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<Option<String>> {
    let Some(mut line) = next_streamed_raw_line_bounded(reader, buffer, limit)? else {
        return Ok(None);
    };
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(Some(line))
}

/// One physical line, keeping its line ending.
///
/// The CSV streaming reader needs the line ending because a CRLF inside a
/// quoted field is part of that field's text, while the same pair between
/// fields ends a record. Keeping the ending here lets the CSV state machine
/// make that distinction exactly as `csv.parse` does.
fn next_streamed_raw_line_bounded<R: std::io::BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<Option<String>> {
    buffer.clear();
    let too_long = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("line exceeds the maximum record size of {limit} bytes"),
        )
    };
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buffer.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buffer.len().saturating_add(pos) > limit {
                return Err(too_long());
            }
            buffer.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            break;
        }
        let take = available.len();
        if buffer.len().saturating_add(take) > limit {
            return Err(too_long());
        }
        buffer.extend_from_slice(available);
        reader.consume(take);
    }
    match std::str::from_utf8(buffer) {
        Ok(line) => Ok(Some(line.to_string())),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )),
    }
}

/// Every line of `path`, read through the streaming reader.
///
/// `files.lines` and `files.open_lines` therefore split lines in exactly one
/// place: a file walked with the handle answers the same lines as the list
/// `files.lines` builds from it. This still holds the whole list, because that
/// is what a list is; the streaming handle is the spelling for a caller that
/// cannot hold the file.
pub fn read_lines(path: &str) -> std::io::Result<Vec<String>> {
    let mut reader = open_lines(path)?;
    let mut lines = Vec::new();
    while let Some(line) = reader.next_line()? {
        lines.push(line);
    }
    Ok(lines)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::io::{self, Write};

    /// Whether `path` names something on disk.
    pub fn exists(path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    /// Whether `path` names a *file* — a module the `import` search opens, as
    /// distinct from the `modules/Foo/` directory the versions live in.
    pub fn is_file(path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }

    /// Creates `path` only if nothing is there yet, and writes `content`.
    ///
    /// `create_new(true)` is the one filesystem operation that is atomic about
    /// this: two processes racing to take the same lock file cannot both be
    /// told they created it, because the kernel decides the winner of the
    /// `O_EXCL` open. An existing path is `Ok(false)` rather than an error so a
    /// caller can answer "somebody else owns the lock" without catching one.
    pub fn create_exclusive(path: &str, content: &[u8]) -> io::Result<bool> {
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(content) {
                    drop(file);
                    let _ = std::fs::remove_file(path);
                    return Err(error);
                }
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// `files.append`'s builder — `create(true).append(true)` — against the
    /// real filesystem.
    pub fn append(path: &str, content: &str) -> io::Result<()> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(content.as_bytes()))
    }

    /// `bytes.write`, which is bytes rather than text and must not be routed
    /// through a UTF-8 conversion to get there.
    pub fn write_bytes(path: &str, content: &[u8]) -> io::Result<()> {
        std::fs::write(path, content)
    }

    /// A binary read for the archive formats, which must see the file's bytes
    /// rather than a UTF-8 conversion of them.
    pub fn read_bytes(path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    /// A binary read that never holds more than `limit + 1` bytes, and never
    /// opens anything that is not a regular file.
    ///
    /// [`read_bytes`] is `std::fs::read`, which sizes its buffer from the file
    /// and grows it as it reads, so a caller that wants to refuse a file bigger
    /// than some bound has already allocated the whole file by the time it can
    /// look at the length. That is fine for a path the program itself named and
    /// wrong for one a host is asked to open: a huge file would make the host
    /// allocate however much the other end supplies.
    ///
    /// Allocation is bounded in time by [`std::io::Read::take`], but that alone
    /// does not bound *when the call returns*: opening a FIFO with no writer
    /// blocks indefinitely, and a character device can keep supplying bytes
    /// slowly forever. Since a guest names the path, every path is checked with
    /// [`std::fs::metadata`] before it is opened and must be a regular file — a
    /// FIFO, device, socket or directory is an `InvalidInput` error rather than
    /// a hang. The check is repeated on the open handle to narrow the window
    /// between the two calls.
    ///
    /// This reads through [`std::io::Read::take`] as well, so at most one byte
    /// past the caller's limit is ever read. A returned `Vec` longer than
    /// `limit` is the caller's signal that the file did not fit; it is at most
    /// `limit + 1` bytes long, never the file's real size.
    pub fn read_bytes_bounded(path: &str, limit: usize) -> io::Result<Vec<u8>> {
        use std::io::Read;

        fn not_regular_file() -> io::Error {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to read a non-regular file (a directory, FIFO, socket or device)",
            )
        }

        if !std::fs::metadata(path)?.is_file() {
            return Err(not_regular_file());
        }
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(not_regular_file());
        }
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1) as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// The names directly inside `path`, sorted so a listing is deterministic.
    ///
    /// A directory that does not exist is an error, as it is for `read_dir`
    /// itself. A directory that exists and is empty is an empty list, not an
    /// error: "there is nothing here" is an answer.
    pub fn read_dir(path: &str) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(path)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    /// A streaming line reader: one line at a time, over a buffered handle.
    ///
    /// Dropping it closes the file. [`LineReader::next_line`] reads through a
    /// `BufReader` with `read_until`, so the buffer holds one line and the
    /// handle holds no more than a fixed-size chunk of the file, whatever the
    /// file's size.
    pub struct LineReader {
        reader: io::BufReader<std::fs::File>,
        buffer: Vec<u8>,
    }

    impl LineReader {
        /// The next line of the file, or `None` at end of file.
        pub fn next_line(&mut self) -> io::Result<Option<String>> {
            super::next_streamed_line(&mut self.reader, &mut self.buffer)
        }

        /// The next line, refusing one longer than `limit` bytes without
        /// buffering past the limit.
        pub fn next_line_bounded(&mut self, limit: usize) -> io::Result<Option<String>> {
            super::next_streamed_line_bounded(&mut self.reader, &mut self.buffer, limit)
        }

        /// The next physical line including its line ending, bounded by `limit`.
        pub fn next_raw_line_bounded(&mut self, limit: usize) -> io::Result<Option<String>> {
            super::next_streamed_raw_line_bounded(&mut self.reader, &mut self.buffer, limit)
        }
    }

    /// Opens `path` for streaming line reads.
    ///
    /// Nothing is decoded here: the file is opened and buffered, so a line
    /// that is not valid UTF-8 fails at the line that holds it rather than at
    /// the open, and a caller that stops early never reads the rest.
    pub fn open_lines(path: &str) -> io::Result<LineReader> {
        Ok(LineReader {
            reader: io::BufReader::new(std::fs::File::open(path)?),
            buffer: Vec::new(),
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    append, create_exclusive, exists, is_file, open_lines, read_bytes, read_bytes_bounded,
    read_dir, write_bytes, LineReader,
};

/// The path `relative` names inside `root`, as the one string a read takes.
///
/// The root is *data* rather than process state: a program at `subdir/prog.rb`
/// resolves its `import`s against `subdir/redblue.manifest` and opens
/// `subdir/modules/Foo.rb`, whichever directory the host happens to be in. This
/// is where a search path that is relative to a root and a path a filesystem can
/// be asked about become the same thing.
///
/// The two shapes of "no root" are spelled the way they come. An empty root is
/// what [`std::path::Path::parent`] gives for a bare `prog.rb`, and a root of `.` is what
/// [`std::path::Path::new`] gives for the working directory; both answer `relative` itself,
/// without a `./` in front of it. That is not tidiness. On
/// `wasm32-unknown-unknown` the filesystem is a map from path *text* to bytes,
/// so the text `files.write("modules/Foo.rb", …)` wrote is the text a module
/// loader has to look up, and `./modules/Foo.rb` would be a second name for that
/// same file which the map has never heard of.
pub fn rooted(root: &std::path::Path, relative: &str) -> String {
    rooted_with_separator(root, relative, std::path::MAIN_SEPARATOR)
}

/// [`rooted`] with the host's path separator supplied explicitly, so the
/// POSIX and Windows normalization branches are testable on any host for
/// rootless (`""` or `.`) roots.
///
/// On Windows `\` is a separator: it is rewritten to `/` before stripping a
/// leading `./` or `.\` and after joining, because the playground map follows
/// POSIX spelling. On POSIX a backslash is an ordinary filename character and
/// is never rewritten. Only the normalization and final spelling are
/// parameterized: joining a non-empty root delegates to [`std::path::Path`]'s
/// `join`, which always uses the host's [`std::path::MAIN_SEPARATOR`].
fn rooted_with_separator(root: &std::path::Path, relative: &str, separator: char) -> String {
    let normalized_relative = if separator == '\\' {
        relative.replace('\\', "/")
    } else {
        relative.to_string()
    };
    let relative = normalized_relative
        .strip_prefix("./")
        .unwrap_or(&normalized_relative);
    let joined = if root.as_os_str().is_empty() || root == std::path::Path::new(".") {
        relative.to_string()
    } else {
        root.join(relative).to_string_lossy().into_owned()
    };
    if separator == '\\' {
        joined.replace('\\', "/")
    } else {
        joined
    }
}

/// The playground's filesystem: a flat path → bytes map that lives as long as
/// the module instance.
///
/// It is compiled on **every** target, not only on `wasm32-unknown-unknown`, and
/// that is deliberate. The logic in here is the whole of what the playground
/// does differently from a native `rb`, and a `#[cfg]` would put all of it
/// outside the reach of `cargo test`: the suite would pass while every line of it
/// went unexecuted, because the host never compiles it. Compiled here, natively
/// and tested there, the two builds' filesystem agrees by construction and the
/// test that says so is one `cargo test` runs.
pub mod memory {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

    /// One stored file, shared by the map and every open streaming reader.
    ///
    /// Bytes live behind an `Arc<Mutex<Vec<u8>>>` rather than a snapshot so a
    /// reader walks the file it opened, as an OS file descriptor does: a
    /// rewrite or append to the path is seen by an already-open reader at its
    /// current offset, and deleting the path drops only the map's handle while
    /// the reader keeps reading the bytes it opened.
    type File = Arc<Mutex<Vec<u8>>>;
    type Store = BTreeMap<String, File>;

    fn store() -> &'static Mutex<Store> {
        static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(BTreeMap::new()))
    }

    fn lock() -> MutexGuard<'static, Store> {
        store()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Locks one stored file's bytes, recovering from a poisoned lock the same
    /// way [`lock`] recovers the map.
    fn lock_file(file: &File) -> MutexGuard<'_, Vec<u8>> {
        file.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn read_to_string(path: &str) -> io::Result<String> {
        let key = file_key(path)?;
        let file = lock().get(&key).cloned().ok_or_else(not_found)?;
        let bytes = lock_file(&file);
        String::from_utf8(bytes.clone()).map_err(|_| {
            // Exactly the sentence `std::fs` gives, with nothing added. The
            // caller in `runtime.rs` prefixes the path itself, so a path in
            // here as well would print it twice in the playground and once
            // natively — the same program reading two different messages.
            io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        })
    }

    /// The in-memory twin of the native streaming reader.
    ///
    /// The map holds one shared byte buffer per file, so "streaming" here means
    /// the reader shares that live buffer and decodes one line at a time
    /// through a byte position rather than holding the decoded text or a
    /// second copy of the file: a file that is not valid UTF-8 fails at the
    /// line that holds the bad byte, exactly as the native reader does.
    pub struct LineReader {
        bytes: File,
        position: usize,
        buffer: Vec<u8>,
    }

    impl LineReader {
        /// The next line of the file, or `None` at end of file.
        pub fn next_line(&mut self) -> io::Result<Option<String>> {
            self.next_line_bounded(usize::MAX)
        }

        /// The next line, refusing one longer than `limit` bytes.
        pub fn next_line_bounded(&mut self, limit: usize) -> io::Result<Option<String>> {
            let raw = self.next_raw_line_bounded(limit)?;
            Ok(raw.map(|mut line| {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                line
            }))
        }

        /// The next physical line including its line ending, bounded by `limit`.
        pub fn next_raw_line_bounded(&mut self, limit: usize) -> io::Result<Option<String>> {
            let bytes = lock_file(&self.bytes);
            if self.position >= bytes.len() {
                return Ok(None);
            }
            let mut cursor = io::Cursor::new(&bytes[self.position..]);
            let line = super::next_streamed_raw_line_bounded(&mut cursor, &mut self.buffer, limit);
            self.position = self.position.saturating_add(cursor.position() as usize);
            line
        }
    }

    /// Opens `path` for streaming line reads; a path nobody wrote is `NotFound`.
    pub fn open_lines(path: &str) -> io::Result<LineReader> {
        let key = file_key(path)?;
        let bytes = lock().get(&key).cloned().ok_or_else(not_found)?;
        Ok(LineReader {
            bytes,
            position: 0,
            buffer: Vec::new(),
        })
    }

    /// Writes `content` into `path`'s existing file in place, or creates it.
    ///
    /// Rewriting a file on disk truncates and reuses the same inode, so an
    /// already-open reader sees the new bytes from its current offset; mutating
    /// the shared buffer gives that same behaviour here.
    pub fn write(path: &str, content: impl AsRef<[u8]>) -> io::Result<()> {
        let key = file_key(path)?;
        write_bytes_locked(&key, content.as_ref())
    }

    fn write_bytes_locked(key: &str, content: &[u8]) -> io::Result<()> {
        let mut files = lock();
        match files.get(key) {
            Some(file) => {
                let mut bytes = lock_file(file);
                bytes.clear();
                bytes.extend_from_slice(content);
            }
            None => {
                files.insert(key.to_string(), Arc::new(Mutex::new(content.to_vec())));
            }
        }
        Ok(())
    }

    /// A binary read from the same map, with no UTF-8 conversion.
    pub fn read_bytes(path: &str) -> io::Result<Vec<u8>> {
        let key = file_key(path)?;
        let file = lock().get(&key).cloned().ok_or_else(not_found)?;
        let bytes = lock_file(&file).clone();
        Ok(bytes)
    }

    /// The in-memory twin of the native bounded read: at most `limit + 1`
    /// bytes come back, so a caller sees the same "the file did not fit"
    /// signal here as it does against a disk.
    pub fn read_bytes_bounded(path: &str, limit: usize) -> io::Result<Vec<u8>> {
        let key = file_key(path)?;
        let file = lock().get(&key).cloned().ok_or_else(not_found)?;
        let bytes = lock_file(&file);
        Ok(bytes
            .iter()
            .copied()
            .take(limit.saturating_add(1))
            .collect())
    }

    /// `bytes.write`, against the same map as `files.write` — a byte-oriented
    /// path has to reach the same filesystem, or `bytes.write` would land
    /// somewhere `files.read` cannot see.
    pub fn write_bytes(path: &str, content: &[u8]) -> io::Result<()> {
        let key = file_key(path)?;
        write_bytes_locked(&key, content)
    }

    /// The in-memory `O_EXCL` open: insert only when no key holds the path and
    /// no key names a file underneath it, which is what the native
    /// `create_new(true)` refuses. The one process holding the map is the whole
    /// playground, so the check and the insert happen under the same lock.
    pub fn create_exclusive(path: &str, content: &[u8]) -> io::Result<bool> {
        let key = file_key(path)?;
        let mut files = lock();
        let prefix = directory_prefix(&key);
        let has_children = files.keys().any(|stored| stored.starts_with(&prefix));
        if files.contains_key(&key) || has_children {
            return Ok(false);
        }
        files.insert(key, Arc::new(Mutex::new(content.to_vec())));
        Ok(true)
    }

    /// Unlike a disk, `append` does not create: `std::fs::OpenOptions` with
    /// `create(true).append(true)` creates, so the native build has to match it
    /// here, and it does.
    pub fn append(path: &str, content: &str) -> io::Result<()> {
        let key = file_key(path)?;
        let mut files = lock();
        match files.get(&key) {
            Some(file) => {
                lock_file(file).extend_from_slice(content.as_bytes());
                Ok(())
            }
            None => {
                files.insert(key, Arc::new(Mutex::new(content.as_bytes().to_vec())));
                Ok(())
            }
        }
    }

    /// Whether `path` names something in this filesystem.
    ///
    /// A file, or a directory — because a flat map has no directory entries of
    /// its own and the native `Path::exists` this replaces answers `true` for
    /// one, so `files.exists("modules")` after a program wrote
    /// `modules/thing.rb` has to answer the same thing here or the two builds
    /// disagree about the same filesystem.
    ///
    /// A directory is implied by its contents: it exists when something is
    /// stored underneath it. That is the one case this cannot answer for — a
    /// named *empty* directory on disk exists and this one does not, because
    /// nothing in the language creates one and nothing in the map could
    /// remember it. The working directory and the root are the exceptions: `.`,
    /// `./` and `/` always name a directory that exists. See `normalize`.
    pub fn exists(path: &str) -> bool {
        let files = lock();
        let Ok(Some(key)) = normalize(path, &files) else {
            return false;
        };
        let names_directory = names_directory(path);
        if key.is_empty() || key == "/" {
            return true;
        }
        if files.contains_key(&key) {
            // A trailing separator names a directory, and a file is not one.
            // Native `Path::exists("note/")` is false when `note` is a file.
            return !names_directory;
        }
        let prefix = directory_prefix(&key);
        files.keys().any(|stored| stored.starts_with(&prefix))
    }

    /// Whether `path` names a file rather than a directory.
    ///
    /// The map holds only files, so a key is a file and anything else is not:
    /// the directory `modules/Foo/` is implied by a file underneath it and is
    /// never a key of its own, which is exactly what a `std::fs::Path::is_file`
    /// against the equivalent tree answers. The `import` search needs the
    /// distinction — `modules/Foo/` is where the *versions* of `Foo` are
    /// published, and opening it is not what an import means.
    pub fn is_file(path: &str) -> bool {
        if names_directory(path) {
            return false;
        }
        let files = lock();
        match normalize(path, &files) {
            Ok(Some(key)) if !key.is_empty() => files.contains_key(&key),
            _ => false,
        }
    }

    pub fn remove_file(path: &str) -> io::Result<()> {
        let key = file_key(path)?;
        lock().remove(&key).map(|_| ()).ok_or_else(not_found)
    }

    pub fn copy(from: &str, to: &str) -> io::Result<u64> {
        let from = file_key(from)?;
        let to = file_key(to)?;
        let mut files = lock();
        let source = files.get(&from).cloned().ok_or_else(not_found)?;
        // A copy is its own inode: writing to the source afterwards must not
        // rewrite the copy. The bytes are cloned out of the shared buffer
        // rather than sharing its `Arc`. Overwriting an existing destination
        // mutates its buffer in place, as `std::fs::copy` truncates the same
        // inode, so a reader that already has that destination open sees the
        // replacement from its current offset.
        let content = lock_file(&source).clone();
        let length = content.len() as u64;
        match files.get(&to).cloned() {
            Some(target) => {
                let mut bytes = lock_file(&target);
                bytes.clear();
                bytes.extend_from_slice(&content);
            }
            None => {
                files.insert(to, Arc::new(Mutex::new(content)));
            }
        }
        Ok(length)
    }

    pub fn rename(from: &str, to: &str) -> io::Result<()> {
        let from = file_key(from)?;
        let to = file_key(to)?;
        let mut files = lock();
        let content = files.remove(&from).ok_or_else(not_found)?;
        files.insert(to, content);
        Ok(())
    }

    /// The names directly inside `path`, sorted so a listing is deterministic.
    ///
    /// A directory is implied by the keys underneath it, so a path with no
    /// stored key under it is not a directory this filesystem has: it is the
    /// same `NotFound` the native `read_dir` gives for a path that is not
    /// there. That is also the one case a flat map cannot reproduce — a named
    /// empty directory that exists on a disk has no key here, so it is reported
    /// as missing rather than as an empty list; see [`exists`].
    /// The working directory and the root are the exceptions: `.`, `./` and `/`
    /// always exist, so an empty one is the empty list a native `read_dir(".")`
    /// or `read_dir("/")` gives, not an error.
    pub fn read_dir(path: &str) -> io::Result<Vec<String>> {
        let files = lock();
        let key = normalize(path, &files)?.ok_or_else(not_found)?;
        if !key.is_empty() && files.contains_key(&key) {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "Not a directory (os error 20)",
            ));
        }
        let prefix = directory_prefix(&key);
        let mut names = BTreeSet::new();
        for stored in files.keys() {
            let Some(rest) = stored.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            // This is the playground's filesystem, which follows POSIX: only
            // `/` separates components there, and `path.join` deliberately
            // leaves a backslash alone on that target. Splitting on `\\` here
            // too would list a file written as `"a\\b.txt"` as `"a"`, which is
            // a filename the program never wrote.
            let name = rest.split('/').next().unwrap_or(rest);
            if !name.is_empty() {
                names.insert(name.to_string());
            }
        }
        if names.is_empty() && !prefix.is_empty() && key != "/" {
            return Err(not_found());
        }
        Ok(names.into_iter().collect())
    }

    /// Empties the map. Only a test calls this: the store is a process-wide
    /// singleton, so a test that wrote into it has to be able to start from
    /// nothing, and nothing a program can reach.
    pub fn clear() {
        lock().clear();
    }

    /// The wording `std::fs` uses for a path that is not there, so a Redblue
    /// program that reads the message reads the same sentence in both builds.
    ///
    /// The path is not part of the sentence: `std::fs` on a Linux host does not
    /// put it there, and the caller in `runtime.rs` prefixes it itself, so a
    /// path in here as well would print it twice in the playground and once
    /// natively — the same mistake reading two different messages.
    fn not_found() -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            "No such file or directory (os error 2)",
        )
    }

    /// The key a stored path has for `path`, with `.` and `..` folded away.
    ///
    /// The map is flat and creates parent directories implicitly, so it folds
    /// `.` and `..` lexically: `data/./x` and `data/sub/../x` are the same key
    /// as `data/x`, which is the file a native `std::fs` call reaches when the
    /// intermediate directory exists. A leading `..` on a relative path has no
    /// parent to fold into here, so the path names nothing at all: `None`, the
    /// same answer as the empty path, rather than a literal key no native
    /// `read_dir(".")` would ever list. `None` for the empty path too, which
    /// names no file or directory at all.
    ///
    /// Folding is not enough on its own. A native lookup walks every component
    /// in turn, so whatever a `..` climbs out of has to be a directory that
    /// exists. Folding lexically would hide both failures: `missing/..` would
    /// name the current directory instead of `NotFound`, and `file.txt/..`
    /// would name the file's parent instead of `NotADirectory`. Every component
    /// popped by a `..` — not only the one before a *final* `..` — is checked
    /// against the store before it is folded away.
    fn normalize(path: &str, files: &Store) -> io::Result<Option<String>> {
        // A NUL byte is not a filename character on any host: `std::fs` refuses
        // the path outright, because the OS call takes a NUL-terminated string
        // and a byte inside one would silently truncate it. The map is keyed by
        // text and would happily store `"a\0b"` as its own file, so without this
        // check a playground program could write and read a name no native build
        // can ever open — the one thing this module promises cannot happen.
        //
        // It is checked here rather than in each entry point because every
        // operation reaches the store through `normalize`, so one guard covers
        // reads, writes, listings, renames and the two existence questions. The
        // wording is `std::fs`'s own, so the message is the same in both builds.
        if path.contains('\0') {
            return Err(nul_in_path());
        }
        if path.is_empty() {
            return Ok(None);
        }
        let absolute = path.starts_with('/');
        let mut components: Vec<&str> = Vec::new();
        for component in path.split('/') {
            match component {
                "" | "." => {}
                ".." => {
                    if matches!(components.last(), Some(last) if *last != "..") {
                        let traversed = join_components(&components, absolute);
                        ensure_directory(&traversed, files)?;
                        components.pop();
                    } else if !absolute {
                        components.push(component);
                    }
                }
                _ => components.push(component),
            }
        }
        if matches!(components.first(), Some(&"..")) {
            return Ok(None);
        }
        Ok(Some(join_components(&components, absolute)))
    }

    /// The normalized key for `components`, keeping a leading `/` when the
    /// original path was absolute.
    fn join_components(components: &[&str], absolute: bool) -> String {
        let mut normalized = String::new();
        if absolute {
            normalized.push('/');
        }
        normalized.push_str(&components.join("/"));
        normalized
    }

    /// Refuse a `..` that climbs out of something that is not a directory.
    ///
    /// `key` is the normalized path of the component being popped. When it is a
    /// stored file the answer is `NotADirectory`, and when nothing is stored
    /// under it there is no directory to climb out of, so the answer is
    /// `NotFound`. The working directory and root always exist and need no
    /// entry of their own; see [`normalize`].
    fn ensure_directory(key: &str, files: &Store) -> io::Result<()> {
        if key.is_empty() || key == "/" {
            return Ok(());
        }
        if files.contains_key(key) {
            return Err(not_a_directory());
        }
        let prefix = directory_prefix(key);
        if !files.keys().any(|stored| stored.starts_with(&prefix)) {
            return Err(not_found());
        }
        Ok(())
    }

    /// Whether the path as written asks for a directory rather than a file.
    ///
    /// A trailing separator is the obvious spelling, but a final `.` or `..`
    /// names a directory too: `note/.` is the directory `note`, so a file
    /// called `note` must not be opened through it. [`normalize`] folds those
    /// components away before the lookup, so the question has to be asked of
    /// the text the caller wrote.
    fn names_directory(path: &str) -> bool {
        path.ends_with('/') || matches!(path.rsplit('/').next(), Some("." | ".."))
    }

    /// The key a file operation writes or reads, refusing a directory spelling.
    ///
    /// An empty path is `NotFound` as it is for `std::fs`, while `.`, `..` and
    /// `/` name directories and are `IsADirectory` rather than a key holding
    /// bytes. A path that normalizes onto a directory implied by the files
    /// underneath it — `data/.` or `data/sub/..` when `data/x` is stored — is
    /// that same `IsADirectory`, not a new file that hides the directory.
    fn file_key(path: &str) -> io::Result<String> {
        let files = lock();
        let key = normalize(path, &files)?.ok_or_else(not_found)?;
        let names_directory = names_directory(path);
        if key.is_empty() || key == "/" {
            return Err(is_a_directory());
        }
        let prefix = directory_prefix(&key);
        let is_file = files.contains_key(&key);
        let has_children = files.keys().any(|stored| stored.starts_with(&prefix));
        if names_directory {
            if is_file {
                return Err(not_a_directory());
            }
            if has_children {
                return Err(is_a_directory());
            }
            return Err(not_found());
        }
        if has_children {
            return Err(is_a_directory());
        }
        Ok(key)
    }

    /// The wording `std::fs` uses for a path carrying a NUL byte, so a Redblue
    /// program that reads the message reads the same sentence in both builds.
    ///
    /// A NUL byte is not a filename character: the host call takes a
    /// NUL-terminated string, so a path with one inside it would be truncated at
    /// that byte — the classic way a name check and the open it guards disagree.
    fn nul_in_path() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file name contained an unexpected NUL byte",
        )
    }

    /// The wording `std::fs` uses for a path that is a directory, so a Redblue
    /// program that reads the message reads the same sentence in both builds.
    fn is_a_directory() -> io::Error {
        io::Error::new(io::ErrorKind::IsADirectory, "Is a directory (os error 21)")
    }

    /// The wording `std::fs` uses when a file appears where a directory was
    /// expected, so `files.write("note/")` says the same thing in both builds.
    fn not_a_directory() -> io::Error {
        io::Error::new(
            io::ErrorKind::NotADirectory,
            "Not a directory (os error 20)",
        )
    }

    /// The prefix a stored path has to carry for `key` to name a directory
    /// holding it — `"notes/"` for `"notes"`, `"notes/"` for `"notes/"`.
    ///
    /// The trailing separator is the whole of it, and it is why
    /// [`exists`] does not confuse the directory `notes` with a
    /// file called `notes.txt`. The key is already normalized, so `./data`,
    /// `data/.` and `data` all answer the prefix `"data/"` rather than a
    /// literal `"./data/"` no key carries.
    fn directory_prefix(key: &str) -> String {
        if key.is_empty() || key.ends_with('/') {
            key.to_string()
        } else {
            format!("{key}/")
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use memory::{
    append, copy, create_exclusive, exists, is_file, open_lines, read_bytes, read_bytes_bounded,
    read_dir, read_to_string, remove_file, rename, write, write_bytes, LineReader,
};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::rooted_with_separator;

    #[test]
    fn edge_rooted_with_separator_pins_both_host_separator_branches() {
        // Rootless shapes (`""` and `.`) never call `Path::join`, so both
        // normalization branches are exercised on every host.
        //
        // Windows: backslashes are separators and are rewritten to `/`, and a
        // `.\` prefix is stripped just like `./` on POSIX.
        assert_eq!(
            rooted_with_separator(Path::new("."), ".\\a\\b.rb", '\\'),
            "a/b.rb"
        );
        assert_eq!(
            rooted_with_separator(Path::new(""), ".\\a\\b.rb", '\\'),
            "a/b.rb"
        );
        // The rootless POSIX shape must not mistake a backslash for a separator.
        assert_eq!(
            rooted_with_separator(Path::new("."), ".\\a\\b.rb", '/'),
            ".\\a\\b.rb"
        );
        // Empty inputs that take the rootless branch.
        assert_eq!(rooted_with_separator(Path::new(""), "", '/'), "");
        assert_eq!(rooted_with_separator(Path::new(""), "", '\\'), "");

        // Joining a non-empty root delegates to `Path::join`, which always uses
        // the host's `MAIN_SEPARATOR`; only the matching host branch is pinned
        // here, while the opposite host is covered by the `cfg`-gated
        // integration tests in tests/vfs_path_boundary_test.rs.
        #[cfg(unix)]
        {
            // POSIX: a backslash is an ordinary filename character in both the
            // relative path and the root.
            assert_eq!(
                rooted_with_separator(Path::new("subdir"), "a\\b.rb", '/'),
                "subdir/a\\b.rb"
            );
            assert_eq!(
                rooted_with_separator(Path::new("a\\b"), "c.rb", '/'),
                "a\\b/c.rb"
            );
            assert_eq!(
                rooted_with_separator(Path::new("subdir"), "", '/'),
                "subdir/"
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(
                rooted_with_separator(Path::new("subdir"), "a\\b.rb", '\\'),
                "subdir/a/b.rb"
            );
            assert_eq!(
                rooted_with_separator(Path::new("a\\b"), "c.rb", '\\'),
                "a/b/c.rb"
            );
            assert_eq!(
                rooted_with_separator(Path::new("subdir"), "", '\\'),
                "subdir/"
            );
        }
    }
}
