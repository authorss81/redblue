//! `rb doc --serve`: a local HTTP server for generated documentation.
//!
//! `rb doc <file>` prints Markdown. This module turns the same generated
//! documentation into pages a browser can read, without a dependency: the
//! server is a `std::net::TcpListener` on `127.0.0.1` and the pages are
//! rendered from [`crate::doc::generate`].
//!
//! Three properties are deliberate, because they are what make the server
//! testable rather than merely runnable:
//!
//! * **Ephemeral ports.** `DocServer::start(&root, 0)` asks the operating
//!   system for a free port and [`DocServer::address`] reports it, so two
//!   servers can run at once and no test has to guess a port number.
//! * **Graceful shutdown.** [`DocServer::shutdown`] stops the accept loop,
//!   joins its thread, and is idempotent. `Drop` calls it too, so a panic in a
//!   test cannot leak a listening socket.
//! * **Named failures.** A root that is not a directory is an
//!   [`crate::Error::Io`] naming the path; an unknown or traversing route is a
//!   404; malformed Redblue source is a 500 page rather than a crashed server.
//!
//! Routes:
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /` | HTML index of every documented `.rb`/`.rbl`/`.redblue` file |
//! | `GET /doc/<path>.html` | that file's generated documentation as HTML |
//! | `GET /playground.json` | the playground bridge: source examples plus the runtime name |
//! | `GET /playground` | a static playground shell that loads `/playground.json` |
//!
//! Requests are answered on a thread per connection, capped at
//! `MAX_CONNECTIONS`, so a client that connects and stalls cannot delay the
//! next request. Every connection is bounded by a per-request deadline that is
//! re-armed on each read, so a silent or slow-dripping client cannot hold its
//! request thread past `REQUEST_TIMEOUT`, and [`DocServer::shutdown`] never
//! waits for one. The walk is bounded by `MAX_DOC_FILES`, `MAX_WALK_ENTRIES`
//! and `MAX_DEPTH`, and every read by `MAX_DOC_BYTES` per file and
//! `MAX_BRIDGE_BYTES` per bridge, so a large tree is a marked, truncated
//! listing and a large file is a named error rather than an allocation that
//! grows with the root.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::doc;
use crate::error::{Error, Result};

/// The most documents one server will list and export.
///
/// The index and the playground bridge are built per request, so an
/// unbounded directory walk would let a large tree turn every request into
/// unbounded work. The cap is well above any hand-written module tree.
pub const MAX_DOC_FILES: usize = 512;

/// The most directory entries one walk will read from `read_dir`.
///
/// `MAX_DOC_FILES` bounds how many files are listed, but a directory can hold
/// far more entries than it holds documentation: a million non-documentation
/// files would otherwise all be materialized, sorted and stat'ed before the
/// file cap ever fired. This budget covers every scanned entry across the
/// whole tree — excluded names, non-documentation files and directories
/// included — and a walk that exhausts it stops reading `read_dir` and marks
/// the listing truncated.
pub const MAX_WALK_ENTRIES: usize = MAX_DOC_FILES * 2;

/// The most bytes one documented source file may hold.
///
/// `MAX_DOC_FILES` bounds how many files a request touches; this bounds how
/// large any one of them may be. Without it a handful of large data files in a
/// documentation root would make every `/playground.json` and `/doc/...`
/// request allocate their full size, multiplied by the
/// [`MAX_CONNECTIONS`] request threads.
pub const MAX_DOC_BYTES: u64 = 256 * 1024;

/// The most bytes one playground bridge response will carry.
///
/// The bridge concatenates every documented file into one JSON string, so the
/// per-file cap alone would still let 512 × [`MAX_DOC_BYTES`] (128 MiB) be
/// built for a single request, and JSON escaping can expand each control byte
/// below `0x20` to six bytes. The budget is measured over the escaped bridge
/// bytes, so a bridge past it is a named `IoError` (500) rather than an
/// allocation that grows with the root.
pub const MAX_BRIDGE_BYTES: usize = 2 * 1024 * 1024;

/// How deep the walk descends. Symlinks are skipped outright, and the depth
/// bound keeps even a pathological directory tree finite.
pub const MAX_DEPTH: usize = 12;

/// The longest request line or header line the server will read.
const MAX_LINE: usize = 8 * 1024;

/// The most header lines the server will drain for one request.
const MAX_HEADERS: usize = 100;

/// How long a single socket read or write may take.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a client may take to send one whole request, from its first byte
/// to its last header line.
///
/// The socket timeout bounds one read; this bounds the request. It is re-armed
/// before every read, so it also bounds the first read: a client that connects
/// and sends nothing is timed out after `REQUEST_TIMEOUT`, and a client that
/// drips one byte just under the socket timeout cannot keep a request thread
/// busy for the `MAX_LINE` bytes it would take to fill a line.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The most connections answered at once.
///
/// Each connection is handled on its own thread so one stalled client cannot
/// delay the others. The cap is what keeps that from becoming unbounded work:
/// beyond it, the server refuses the connection immediately instead of
/// spawning another thread.
pub const MAX_CONNECTIONS: usize = 16;

/// How often the accept loop checks whether shutdown was requested.
const ACCEPT_POLL: Duration = Duration::from_millis(10);

/// A running documentation server.
pub struct DocServer {
    address: SocketAddr,
    shutdown: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
    failed_requests: Arc<AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl DocServer {
    /// Binds `127.0.0.1:port` and serves the documentation under `root`.
    ///
    /// `port` may be `0`, which asks the operating system for a free port; the
    /// chosen port is then reported by [`DocServer::address`]. A `root` that is
    /// missing or is not a directory is refused here, before any socket is
    /// bound, as an `IoError` naming the path.
    pub fn start(root: impl AsRef<Path>, port: u16) -> Result<Self> {
        let root = root.as_ref();
        if !root.is_dir() {
            return Err(Error::Io(format!(
                "documentation root {} is not a directory",
                root.display()
            )));
        }

        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|error| Error::Io(format!("could not bind 127.0.0.1:{port}: {error}")))?;
        let address = listener
            .local_addr()
            .map_err(|error| Error::Io(format!("could not read the bound address: {error}")))?;
        listener.set_nonblocking(true).map_err(|error| {
            Error::Io(format!(
                "could not set the doc listener non-blocking: {error}"
            ))
        })?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);
        let failure = Arc::new(Mutex::new(None));
        let record = Arc::clone(&failure);
        let failed_requests = Arc::new(AtomicUsize::new(0));
        let count_failed = Arc::clone(&failed_requests);
        let active = Arc::new(AtomicUsize::new(0));
        let root = root.to_path_buf();
        let handle = thread::Builder::new()
            .name("rb-doc-server".to_string())
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stop.load(Ordering::SeqCst) {
                                break;
                            }
                            // An accepted socket is blocking by default, but
                            // asking for it explicitly keeps the read deadline
                            // in `handle_connection` meaningful. Failing to
                            // prepare it is a fatal accept-loop error rather
                            // than a silently dropped connection.
                            if let Err(error) = stream.set_nonblocking(false) {
                                record_failure(
                                    &record,
                                    format!(
                                        "could not prepare an accepted connection: {error}"
                                    ),
                                );
                                break;
                            }
                            if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                                // Refuse rather than queue: an unbounded queue
                                // of stalled clients is the resource leak this
                                // cap exists to prevent.
                                let mut stream = stream;
                                if let Err(error) = respond(
                                    &mut stream,
                                    503,
                                    "Service Unavailable",
                                    "text/plain; charset=utf-8",
                                    "Too many concurrent requests; retry shortly.",
                                    false,
                                ) {
                                    count_failed.fetch_add(1, Ordering::SeqCst);
                                    eprintln!(
                                        "rb doc --serve: could not refuse a connection: {error}"
                                    );
                                }
                                continue;
                            }
                            active.fetch_add(1, Ordering::SeqCst);
                            let guard = ActiveConnection {
                                active: Arc::clone(&active),
                            };
                            let request_root = root.clone();
                            let failed = Arc::clone(&count_failed);
                            // The request thread is deliberately detached:
                            // shutdown must not wait for a client that is slow
                            // to send or read, and every request is bounded by
                            // `REQUEST_TIMEOUT`, so a thread cannot outlive the
                            // server by more than one request.
                            let spawned = thread::Builder::new()
                                .name("rb-doc-request".to_string())
                                .spawn(move || {
                                    let _active = guard;
                                    if let Err(error) = handle_connection(stream, &request_root) {
                                        failed.fetch_add(1, Ordering::SeqCst);
                                        eprintln!(
                                            "rb doc --serve: a request ended early: {error}"
                                        );
                                    }
                                });
                            if let Err(error) = spawned {
                                record_failure(
                                    &record,
                                    format!("could not start a request thread: {error}"),
                                );
                                break;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(ACCEPT_POLL);
                        }
                        Err(error) => {
                            record_failure(
                                &record,
                                format!(
                                    "the documentation listener stopped accepting connections: {error}"
                                ),
                            );
                            break;
                        }
                    }
                }
            })
            .map_err(|error| {
                Error::Io(format!("could not start the doc server thread: {error}"))
            })?;

        Ok(Self {
            address,
            shutdown,
            failure,
            failed_requests,
            handle: Some(handle),
        })
    }

    /// The address the server is listening on, including the port the
    /// operating system chose when `0` was requested.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The URL to open in a browser, with a trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }

    /// Stops the accept loop and waits for its thread to finish.
    ///
    /// Calling it twice is not an error: the second call finds no thread to
    /// join. The accept loop polls a non-blocking listener every
    /// `ACCEPT_POLL`, so shutdown is not dependent on a wake-up connection
    /// succeeding. Requests are answered on their own threads, each bounded by
    /// `REQUEST_TIMEOUT`, so shutdown does not wait for an in-flight or stalled
    /// request.
    ///
    /// An accept loop that stopped because the listener failed is reported
    /// here as an `IoError` instead of looking like a clean shutdown.
    pub fn shutdown(&mut self) -> Result<()> {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle
                .join()
                .map_err(|_| Error::Io("the documentation server thread panicked".to_string()))?;
        }
        match self.failure() {
            Some(error) => Err(Error::Io(error)),
            None => Ok(()),
        }
    }

    /// How many requests ended after the server stopped reading them.
    ///
    /// A request that fails while its response is being written is a client
    /// that went away, not a server fault, so it is counted here rather than
    /// recorded as the fatal accept-loop failure that [`Self::failure`]
    /// reports. A connection that sends an unreadable request is answered
    /// (400) and a stalled one is answered (408); neither is counted.
    pub fn failed_requests(&self) -> usize {
        self.failed_requests.load(Ordering::SeqCst)
    }

    /// The failure that stopped the accept loop, if it stopped unexpectedly.
    ///
    /// `None` while the server is healthy and after a clean shutdown; the CLI
    /// polls this so `rb doc --serve` can exit non-zero instead of parking on
    /// a listener that is no longer accepting.
    pub fn failure(&self) -> Option<String> {
        match self.failure.lock() {
            Ok(failure) => failure.clone(),
            Err(_) => None,
        }
    }
}

/// Records the first fatal accept-loop failure, so shutdown and the CLI can
/// report it instead of treating a dead listener as a healthy server.
fn record_failure(failure: &Mutex<Option<String>>, message: String) {
    let mut slot = match failure.lock() {
        Ok(slot) => slot,
        Err(_) => return,
    };
    if slot.is_none() {
        *slot = Some(message);
    }
}

/// Holds one slot of the [`MAX_CONNECTIONS`] budget for as long as a request
/// thread runs, and gives it back even if the thread unwinds.
struct ActiveConnection {
    active: Arc<AtomicUsize>,
}

impl Drop for ActiveConnection {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for DocServer {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

impl std::fmt::Debug for DocServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocServer")
            .field("address", &self.address)
            .field("running", &self.handle.is_some())
            .finish()
    }
}

/// The outcome of reading one line under [`MAX_LINE`].
enum CappedLine {
    Eof,
    Line,
    TooLong,
}

/// A buffered request source whose next blocking read can be bounded.
///
/// [`SOCKET_TIMEOUT`] bounds one read and [`REQUEST_TIMEOUT`] bounds the whole
/// request. Checking the deadline between reads is not enough on its own: the
/// first read of a request is a blocking `fill_buf`, so a client that connects
/// and sends nothing would block for the full socket timeout without the
/// deadline ever being consulted. [`DeadlineRead::arm`] re-arms the socket
/// timeout from the remaining deadline before every read, which is what lets
/// the request deadline preempt the read rather than only notice it after it
/// returns.
trait DeadlineRead: BufRead {
    /// Bounds the next read by whichever is sooner: [`SOCKET_TIMEOUT`] or the
    /// time left before `deadline`. A deadline that has already passed is a
    /// `TimedOut` error.
    fn arm(&mut self, deadline: Instant) -> io::Result<()>;
}

/// The reader for a real connection: it owns the stream so the read timeout
/// can be re-armed between reads.
struct ConnectionReader {
    inner: BufReader<TcpStream>,
}

impl ConnectionReader {
    fn new(stream: TcpStream) -> Self {
        Self {
            inner: BufReader::new(stream),
        }
    }

    /// The stream back, once the request has been read.
    fn into_stream(self) -> TcpStream {
        self.inner.into_inner()
    }
}

impl Read for ConnectionReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buffer)
    }
}

impl BufRead for ConnectionReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
    }
}

impl DeadlineRead for ConnectionReader {
    fn arm(&mut self, deadline: Instant) -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the request took longer than the per-request deadline",
            ));
        }
        self.inner
            .get_ref()
            .set_read_timeout(Some(remaining.min(SOCKET_TIMEOUT)))
    }
}

/// Keeps the lossy text of `bytes` in `line`, capped at `cap + 1` bytes on a
/// character boundary.
///
/// The prefix is kept even when the read is refused (too long, invalid UTF-8
/// or a deadline/transport error) so a caller can still read the method token
/// and answer a `HEAD` request without a body. Invalid bytes expand to the
/// three-byte U+FFFD replacement character, so the lossy text can be longer
/// than the bounded byte slice; it is trimmed back on a character boundary.
fn keep_line_prefix(line: &mut String, bytes: &[u8], cap: usize) {
    *line = String::from_utf8_lossy(bytes).into_owned();
    if line.len() > cap + 1 {
        let mut end = cap + 1;
        while end > 0 && !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
    }
}

/// Reads one line into `line` without ever buffering more than `cap + 1`
/// bytes, so a client that never sends a newline cannot grow memory without
/// bound. A line longer than `cap` is reported as [`CappedLine::TooLong`].
///
/// `line` carries the lossy prefix of whatever bytes were read, including on
/// a deadline or transport error, so a partially received `HEAD` request still
/// answers without a body. `deadline` bounds the whole line, not each read: a
/// client that drips one byte just under the socket timeout still fails here
/// once the request has taken longer than [`REQUEST_TIMEOUT`]. The source is
/// armed before every read so the deadline can preempt a blocking read as
/// well.
fn read_line_capped(
    reader: &mut impl DeadlineRead,
    cap: usize,
    line: &mut String,
    deadline: Instant,
) -> io::Result<CappedLine> {
    line.clear();
    let mut bytes = Vec::new();
    loop {
        // Checked here as well as in `arm`, so a source that cannot bound its
        // own read is still held to the deadline.
        if Instant::now() >= deadline {
            keep_line_prefix(line, &bytes, cap);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the request took longer than the per-request deadline",
            ));
        }
        if let Err(error) = reader.arm(deadline) {
            keep_line_prefix(line, &bytes, cap);
            return Err(error);
        }
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) => {
                keep_line_prefix(line, &bytes, cap);
                return Err(error);
            }
        };
        if available.is_empty() {
            break;
        }
        let room = cap + 1 - bytes.len();
        let take = available.len().min(room);
        if let Some(position) = available[..take].iter().position(|&byte| byte == b'\n') {
            bytes.extend_from_slice(&available[..=position]);
            reader.consume(position + 1);
            break;
        }
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if bytes.len() > cap {
            break;
        }
    }
    if bytes.is_empty() {
        return Ok(CappedLine::Eof);
    }
    keep_line_prefix(line, &bytes, cap);
    if bytes.len() > cap {
        return Ok(CappedLine::TooLong);
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, error));
    }
    Ok(CappedLine::Line)
}

/// Whether the method token of a request line is `HEAD`.
///
/// Used for a line that will not be parsed as a request — too long, or not
/// UTF-8 — so a `HEAD` request is still answered without a body instead of
/// only the readable routes being consistent.
fn sniff_head(line: &str) -> bool {
    line.split_whitespace().next() == Some("HEAD")
}

/// What reading the request line turned out to be.
enum RequestHead {
    /// The client closed the connection before sending a request line.
    Closed,
    /// The request line was longer than [`MAX_LINE`]. The flag carries the
    /// method token that could still be read, so the 414 stays body-less for
    /// `HEAD`.
    TooLong { head_only: bool },
    /// A header line was longer than [`MAX_LINE`], or the header block had more
    /// than `MAX_HEADERS` lines. The request is refused rather than served with
    /// the rest of its header block still unread.
    HeadersTooLarge { head_only: bool },
    /// The request line could not be read. The error decides the status and
    /// the flag carries the method token that could still be read.
    Unreadable { error: io::Error, head_only: bool },
    /// The request line, with the header block already drained.
    Line(String),
}

/// Reads the request line and drains the header block.
///
/// Draining the headers is what keeps a client from being left writing into a
/// closed socket; the server reads none of them.
fn read_request_head(reader: &mut impl DeadlineRead, deadline: Instant) -> RequestHead {
    let mut line = String::new();
    match read_line_capped(reader, MAX_LINE, &mut line, deadline) {
        Ok(CappedLine::Eof) => return RequestHead::Closed,
        Ok(CappedLine::TooLong) => {
            return RequestHead::TooLong {
                head_only: sniff_head(&line),
            }
        }
        Ok(CappedLine::Line) => {}
        Err(error) => {
            return RequestHead::Unreadable {
                head_only: sniff_head(&line),
                error,
            }
        }
    }
    let mut header = String::new();
    for _ in 0..MAX_HEADERS {
        match read_line_capped(reader, MAX_LINE, &mut header, deadline) {
            Ok(CappedLine::Eof) => return RequestHead::Line(line),
            Ok(CappedLine::TooLong) => {
                return RequestHead::HeadersTooLarge {
                    head_only: sniff_head(&line),
                }
            }
            Ok(CappedLine::Line) => {}
            Err(error) => {
                return RequestHead::Unreadable {
                    head_only: sniff_head(&line),
                    error,
                }
            }
        }
        if header == "\r\n" || header == "\n" {
            return RequestHead::Line(line);
        }
    }
    // The request has used the whole header-line budget, so the next line must
    // be the blank terminator; one more header line is past the cap.
    match read_line_capped(reader, MAX_LINE, &mut header, deadline) {
        Ok(CappedLine::Eof) => RequestHead::Line(line),
        Ok(CappedLine::Line) if header == "\r\n" || header == "\n" => RequestHead::Line(line),
        Ok(CappedLine::Line | CappedLine::TooLong) => RequestHead::HeadersTooLarge {
            head_only: sniff_head(&line),
        },
        Err(error) => RequestHead::Unreadable {
            head_only: sniff_head(&line),
            error,
        },
    }
}

/// Answers one HTTP request on `stream` and closes it.
fn handle_connection(stream: TcpStream, root: &Path) -> io::Result<()> {
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;

    let mut reader = ConnectionReader::new(stream);
    let head = read_request_head(&mut reader, deadline);
    // The request has been read, so the stream is needed back for the answer.
    let mut stream = reader.into_stream();

    let request_line = match head {
        RequestHead::Closed => return Ok(()),
        RequestHead::TooLong { head_only } => {
            return respond(
                &mut stream,
                414,
                "URI Too Long",
                "text/plain",
                "URI too long",
                head_only,
            );
        }
        RequestHead::HeadersTooLarge { head_only } => {
            return respond(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                "text/plain; charset=utf-8",
                "The request headers are too long or too numerous.",
                head_only,
            );
        }
        RequestHead::Unreadable { error, head_only } => {
            return answer_read_error(&mut stream, &error, head_only)
        }
        RequestHead::Line(line) => line,
    };

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let head_only = method == "HEAD";

    if method != "GET" && !head_only {
        // RFC 7231 section 6.5.5 requires a 405 to name the methods it does
        // allow, so a client can discover them from the refusal.
        return respond_with_headers(
            &mut stream,
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            "Allow: GET, HEAD\r\n",
            "Only GET and HEAD are served.",
            head_only,
        );
    }

    // A query string is not part of the path this server routes on.
    let path = target.split('?').next().unwrap_or("");
    let decoded = match percent_decode(path) {
        Some(decoded) => decoded,
        None => {
            return respond(
                &mut stream,
                400,
                "Bad Request",
                "text/plain; charset=utf-8",
                "The request path is not valid UTF-8.",
                head_only,
            );
        }
    };

    if decoded == "/" {
        return match index_page(root) {
            Ok(page) => respond(&mut stream, 200, "OK", HTML, &page, head_only),
            Err(error) => server_error(&mut stream, &error, head_only),
        };
    }

    if decoded == "/playground.json" {
        return match playground_json(root) {
            Ok(bridge) => respond(
                &mut stream,
                200,
                "OK",
                "application/json; charset=utf-8",
                &bridge,
                head_only,
            ),
            Err(error) => server_error(&mut stream, &error, head_only),
        };
    }

    if decoded == "/playground" {
        return respond(&mut stream, 200, "OK", HTML, &playground_page(), head_only);
    }

    if let Some(relative) = decoded
        .strip_prefix("/doc/")
        .and_then(|rest| rest.strip_suffix(".html"))
    {
        return match doc_page(root, relative) {
            Ok(Some(page)) => respond(&mut stream, 200, "OK", HTML, &page, head_only),
            Ok(None) => not_found(&mut stream, head_only),
            Err(error) => server_error(&mut stream, &error, head_only),
        };
    }

    not_found(&mut stream, head_only)
}

const HTML: &str = "text/html; charset=utf-8";

/// Answers a request that could not be read, instead of dropping the
/// connection without a status.
///
/// A read that ran past the per-request deadline is a 408. A request line that
/// is not valid UTF-8 is a 400 naming the encoding failure; any other read
/// failure is a 400 that names the actual transport error kind so a real
/// socket fault is not reported to the operator as an encoding mistake.
/// `head_only` comes from the method token that could still be read, so a
/// `HEAD` request is answered without a body here too.
fn answer_read_error(stream: &mut TcpStream, error: &io::Error, head_only: bool) -> io::Result<()> {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => respond(
            stream,
            408,
            "Request Timeout",
            "text/plain; charset=utf-8",
            "The request was not received before the per-request deadline.",
            head_only,
        ),
        io::ErrorKind::InvalidData => respond(
            stream,
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            "The request is not valid UTF-8 text.",
            head_only,
        ),
        kind => {
            let body = format!("The request could not be read ({kind:?}): {error}");
            respond(
                stream,
                400,
                "Bad Request",
                "text/plain; charset=utf-8",
                &body,
                head_only,
            )
        }
    }
}

fn not_found(stream: &mut TcpStream, head_only: bool) -> std::io::Result<()> {
    respond(
        stream,
        404,
        "Not Found",
        "text/plain; charset=utf-8",
        "No documentation is served at that path.",
        head_only,
    )
}

/// A 500 page that names the failure instead of dropping the connection.
fn server_error(stream: &mut TcpStream, error: &Error, head_only: bool) -> std::io::Result<()> {
    let body = format!("Doc error: {error}\n");
    respond(
        stream,
        500,
        "Internal Server Error",
        "text/plain; charset=utf-8",
        &body,
        head_only,
    )
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &str,
    head_only: bool,
) -> std::io::Result<()> {
    respond_with_headers(stream, status, reason, content_type, "", body, head_only)
}

/// Like [`respond`], with extra header lines written before the blank line.
///
/// A response that has to advertise something about itself — the `Allow` list
/// of a 405 — cannot use [`respond`] alone, and duplicating the whole header
/// block per status is how the two drift apart.
fn respond_with_headers(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    headers: &str,
    body: &str,
    head_only: bool,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         {headers}\
         \r\n",
        body.len()
    )?;
    if !head_only {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()
}

/// The documented source files under `root`, relative to it, in sorted order.
///
/// Sorting is what makes the index, the bridge export and the tests
/// deterministic: `read_dir` promises no order at all.
///
/// A directory that cannot be read is an `IoError` naming it, not a silently
/// shorter index: a permission failure that turned into a missing page would
/// be indistinguishable from a tree that genuinely has fewer files.
fn doc_files(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(doc_tree(root)?.files)
}

/// The documented files under a root, plus whether a bound cut the walk short.
struct DocTree {
    files: Vec<PathBuf>,
    /// `true` when [`MAX_DEPTH`], [`MAX_DOC_FILES`] or [`MAX_WALK_ENTRIES`]
    /// stopped the walk, so the index can say the listing is short instead of
    /// presenting it as the whole tree — the same argument that makes an
    /// unreadable directory an error.
    truncated: bool,
}

fn doc_tree(root: &Path) -> Result<DocTree> {
    let mut files = Vec::new();
    let mut truncated = false;
    let mut probe_budget = MAX_DOC_FILES;
    let mut entry_budget = MAX_WALK_ENTRIES;
    walk(
        root,
        root,
        0,
        &mut files,
        &mut truncated,
        &mut probe_budget,
        &mut entry_budget,
    )?;
    files.sort();
    Ok(DocTree { files, truncated })
}

fn walk(
    directory: &Path,
    root: &Path,
    depth: usize,
    found: &mut Vec<PathBuf>,
    truncated: &mut bool,
    probe_budget: &mut usize,
    entry_budget: &mut usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        // The directory is past the depth bound, so it is not walked. Only
        // report a truncated listing when it could actually hold documentation;
        // a deep directory without any documented source file leaves the index
        // complete, and claiming otherwise would understate its own coverage.
        // The probe shares one budget across the whole walk, and a directory it
        // cannot read is treated as potentially holding documentation instead
        // of failing the request or descending past the depth bound.
        if skipped_directory_may_hold_docs(directory, probe_budget) {
            *truncated = true;
        }
        return Ok(());
    }
    if found.len() >= MAX_DOC_FILES {
        *truncated = true;
        return Ok(());
    }
    if *entry_budget == 0 {
        // The walk already spent its entry-scan budget elsewhere, so this
        // directory is not opened: it may still hold documentation, and saying
        // so is safer than presenting a partial listing as complete.
        *truncated = true;
        return Ok(());
    }
    let entries = fs::read_dir(directory).map_err(|error| {
        Error::Io(format!(
            "could not read the documentation directory {}: {error}",
            directory.display()
        ))
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        if *entry_budget == 0 {
            // Stop scanning a large directory instead of materializing every
            // entry (and sorting and stat'ing them) before the file cap can
            // stop anything. The one entry already fetched by the iterator is
            // left unexamined, so the listing is marked truncated.
            *truncated = true;
            break;
        }
        *entry_budget -= 1;
        let entry = entry.map_err(|error| {
            Error::Io(format!(
                "could not read an entry in {}: {error}",
                directory.display()
            ))
        })?;
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        if found.len() >= MAX_DOC_FILES {
            *truncated = true;
            return Ok(());
        }
        // A name that is not valid UTF-8 cannot be addressed by a route: a
        // request path is decoded to a `String`, so listing the file with
        // U+FFFD replacement characters would link a URL this server answers
        // 404 for. Skipping the entry keeps the index and the routes in
        // agreement about which files exist.
        let name = match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => name,
            None => continue,
        };
        // Build products and hidden directories are not documentation and can
        // dwarf the tree; skipping them keeps the walk bounded in practice as
        // well as by the file cap.
        if is_excluded_name(name) {
            continue;
        }
        // Symlinks are never followed: a linked file or directory could point
        // outside the documentation root or form a cycle.
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            // An entry removed between the listing and the stat is not worth
            // failing the whole index for; any other failure is reported.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(Error::Io(format!(
                    "could not inspect {}: {error}",
                    path.display()
                )))
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            walk(
                &path,
                root,
                depth + 1,
                found,
                truncated,
                probe_budget,
                entry_budget,
            )?;
        } else if metadata.is_file() && is_doc_file(&path) {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            found.push(relative.to_path_buf());
        }
    }
    Ok(())
}

fn is_doc_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("rb" | "rbl" | "redblue")
    )
}

/// Build products and hidden entries are not documentation.
///
/// Shared by the walk and the `/doc/` route so both apply the same name-based
/// exclusion: a file whose path has an excluded component is never served.
fn is_excluded_name(name: &str) -> bool {
    name.starts_with('.') || name == "target" || name == "node_modules"
}

/// Whether a path has any component the walk excludes.
fn is_listed_doc_path(relative: &Path) -> bool {
    relative.components().all(|component| match component {
        Component::Normal(part) => part.to_str().is_some_and(|name| !is_excluded_name(name)),
        _ => false,
    })
}

/// Whether a directory past [`MAX_DEPTH`] could contain documented files.
///
/// Bounded by the shared `budget`, which is decremented for every directory
/// visited and every entry processed. When the probe runs out of budget before
/// finding a documented file it answers `true` so the index reports truncation
/// rather than claiming a listing it could not verify. A directory the probe
/// cannot read, or an entry whose metadata cannot be inspected, also answers
/// `true`: past the depth bound the walk must not fail the request or keep
/// descending, and an unreadable deep directory is indistinguishable from one
/// that might hold documentation.
fn skipped_directory_may_hold_docs(directory: &Path, budget: &mut usize) -> bool {
    if *budget == 0 {
        return true;
    }
    *budget -= 1;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return true,
    };
    for entry in entries {
        if *budget == 0 {
            return true;
        }
        *budget -= 1;
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => return true,
        };
        let path = entry.path();
        let name = match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => name,
            None => continue,
        };
        if is_excluded_name(name) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            if skipped_directory_may_hold_docs(&path, budget) {
                return true;
            }
        } else if metadata.is_file() && is_doc_file(&path) {
            return true;
        }
    }
    false
}

/// The HTML index of every documented file.
fn index_page(root: &Path) -> Result<String> {
    let DocTree { files, truncated } = doc_tree(root)?;
    let mut body = String::from("<h1>Redblue documentation</h1>\n");
    body.push_str(&format!(
        "<p>{} documented file{}. <a href=\"/playground\">Open the playground</a>.</p>\n",
        files.len(),
        if files.len() == 1 { "" } else { "s" }
    ));
    if truncated {
        // A listing stopped by a bound is not the whole tree, and saying so is
        // the same argument that makes an unreadable directory an error rather
        // than a shorter index.
        body.push_str(&format!(
            "<p><em>This listing is truncated: the server lists at most {} files \
             within {} directory levels.</em></p>\n",
            MAX_DOC_FILES, MAX_DEPTH
        ));
    }
    if files.is_empty() {
        body.push_str("<p><em>No Redblue source files were found.</em></p>\n");
    } else {
        body.push_str("<ul>\n");
        for file in &files {
            let name = file.to_string_lossy().replace('\\', "/");
            body.push_str(&format!(
                "<li><a href=\"/doc/{}.html\">{}</a></li>\n",
                encode_path(&name),
                escape(&name)
            ));
        }
        body.push_str("</ul>\n");
    }
    Ok(page("Redblue documentation", &body))
}

/// The page for one documented file, or `None` when the route names no file
/// inside `root`.
///
/// The route is refused before the filesystem is touched when it is absolute,
/// contains `..`, or names something that is not a documented source file.
fn doc_page(root: &Path, relative: &str) -> Result<Option<String>> {
    let relative = match safe_relative(relative) {
        Some(relative) => relative,
        None => return Ok(None),
    };
    if !is_listed_doc_path(&relative) || !is_doc_file(&relative) {
        return Ok(None);
    }
    // The walk never lists a symlink, so the routes must not follow one either:
    // an in-root link could alias an excluded target or a path the index never
    // advertises. Refusing every symlink component keeps the index and the
    // routes in agreement even when the resolved target itself is listed.
    if has_symlink_component(root, &relative)? {
        return Ok(None);
    }
    let path = root.join(&relative);
    let canonical_root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Io(format!(
                "could not resolve documentation root {}: {error}",
                root.display()
            )))
        }
    };
    let resolved = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Io(format!(
                "could not resolve {}: {error}",
                path.display()
            )))
        }
    };
    let Ok(canonical_relative) = resolved.strip_prefix(&canonical_root) else {
        return Ok(None);
    };
    if !is_listed_doc_path(canonical_relative) || !is_doc_file(canonical_relative) {
        return Ok(None);
    }
    // Open with `O_NONBLOCK` and check the opened descriptor rather than the
    // path: a FIFO, socket or device swapped in after any `stat` must not block
    // `open` indefinitely, and only a regular file is a document route.
    let file = match open_regular_file(&resolved) {
        Ok(OpenedFile::Regular(file)) => file,
        Ok(OpenedFile::NotFound | OpenedFile::NotRegular) => return Ok(None),
        Err(error) => {
            return Err(Error::Io(format!(
                "could not read {}: {error}",
                path.display()
            )))
        }
    };
    let source = read_doc_source(file, &path, MAX_DOC_BYTES)?;
    let markdown = doc::generate(&source)?;
    let name = relative.to_string_lossy();
    let body = format!(
        "<p><a href=\"/\">All documentation</a></p>\n{}",
        markdown_to_html(&markdown)
    );
    Ok(Some(page(
        &format!("{name} — Redblue documentation"),
        &body,
    )))
}

/// Whether any component of `relative` under `root` is a symlink.
///
/// Uses `symlink_metadata` on every prefix so an intermediate symlinked
/// directory is refused before the walk descends through it. A missing path is
/// not a symlink: the caller reports it as a 404 through its own lookup.
fn has_symlink_component(root: &Path, relative: &Path) -> Result<bool> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Ok(true);
        };
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(Error::Io(format!(
                    "could not inspect {}: {error}",
                    path.display()
                )))
            }
        }
    }
    Ok(false)
}

/// The result of opening a documentation file with a non-blocking, descriptor-
/// checked open.
enum OpenedFile {
    Regular(fs::File),
    NotFound,
    NotRegular,
}

/// Opens `path` read-only without blocking on a FIFO, then requires the opened
/// descriptor itself to be a regular file.
///
/// The descriptor check closes the swap window between looking at a path and
/// opening it: a non-regular file that replaced the path is rejected and its
/// descriptor is dropped instead of being read from.
fn open_regular_file(path: &Path) -> io::Result<OpenedFile> {
    open_regular_file_with(path, open_nonblocking_read)
}

fn open_regular_file_with<Open>(path: &Path, open: Open) -> io::Result<OpenedFile>
where
    Open: FnOnce(&Path) -> io::Result<fs::File>,
{
    let file = match open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(OpenedFile::NotFound),
        Err(error) => return Err(error),
    };
    if !descriptor_is_regular(&file)? {
        return Ok(OpenedFile::NotRegular);
    }
    Ok(OpenedFile::Regular(file))
}

/// Opens a path non-blocking and close-on-exec.
///
/// `O_NONBLOCK` makes opening a FIFO return immediately when no writer exists
/// rather than pinning the request thread; the descriptor check that follows
/// then rejects it. `O_CLOEXEC` keeps the descriptor out of any child process
/// the server might start.
fn open_nonblocking_read(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    options.open(path)
}

/// Whether the opened descriptor is a regular file.
#[cfg(unix)]
fn descriptor_is_regular(file: &fs::File) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the descriptor belongs to `file` for the whole call and `stat`
    // points to a correctly sized, writable `libc::stat`.
    let result = unsafe { libc::fstat(file.as_raw_fd(), stat.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` returned 0, so it initialized the whole `stat`.
    let stat = unsafe { stat.assume_init() };
    Ok(stat.st_mode & libc::S_IFMT == libc::S_IFREG)
}

/// Whether the opened descriptor is a regular file.
#[cfg(not(unix))]
fn descriptor_is_regular(file: &fs::File) -> io::Result<bool> {
    Ok(file.metadata()?.is_file())
}

/// Rejects anything but a plain relative path: no root, no `..`, no `.`
/// segment, no prefix, and no control characters (including NUL).
///
/// A NUL byte passed through to `canonicalize`/`open` is rejected by the OS as
/// an invalid argument, which would turn a malformed client request into a
/// server-side `IoError` and a 500 page. Control bytes never name a legitimate
/// documented source file, so rejecting them here turns the route into a 404
/// before the filesystem is touched.
fn safe_relative(target: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for component in Path::new(target).components() {
        match component {
            Component::Normal(part) => {
                let name = part.to_str()?;
                if name.chars().any(char::is_control) {
                    return None;
                }
                relative.push(part);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => return None,
        }
    }
    if relative.as_os_str().is_empty() {
        return None;
    }
    Some(relative)
}

/// The playground bridge: the runtime name and the source of every example.
///
/// The browser playground fetches this and runs the sources through the
/// WebAssembly build of the same interpreter; exporting the source here is
/// what makes the generated documentation executable rather than a snapshot.
///
/// A file that cannot be read is an `IoError` naming it. Omitting it would
/// make the bridge disagree with `/`, which lists the same file because the
/// index only needs its path — the browser would silently run fewer examples
/// than the page it came from promised.
fn playground_json(root: &Path) -> Result<String> {
    let prefix = "{\"runtime\":\"redblue\",\"examples\":[";
    let suffix = "]}";
    let mut bridge = String::from(prefix);
    // The budget covers the whole response, so the wrapper counts too.
    let mut total = bridge.len() + suffix.len();
    let mut first = true;
    for file in doc_files(root)? {
        let path = root.join(&file);
        let opened = open_doc_example(&path)?;
        let source = read_doc_source(opened, &path, MAX_DOC_BYTES)?;
        // The bridge is one response built from every file, so the per-file cap
        // alone would still let 512 × `MAX_DOC_BYTES` be assembled here. The
        // length is measured on the JSON-escaped entry, because escaping can
        // expand one source byte to six (`\u00XX`), and the entry is checked
        // before it is appended so the bridge never grows past the budget.
        let entry = format!(
            "{}{{\"name\":{},\"source\":{}}}",
            if first { "" } else { "," },
            json_string(&file.to_string_lossy()),
            json_string(&source)
        );
        first = false;
        total = total.saturating_add(entry.len());
        if total > MAX_BRIDGE_BYTES {
            return Err(Error::Io(format!(
                "the playground bridge would exceed {MAX_BRIDGE_BYTES} bytes; \
                 serve a smaller documentation root"
            )));
        }
        bridge.push_str(&entry);
    }
    bridge.push_str(suffix);
    Ok(bridge)
}

/// Opens one example listed for the playground bridge, refusing a path whose
/// opened descriptor is not a regular file.
///
/// The walk skips FIFOs, sockets and devices, but a listed path can be swapped
/// between the walk and this open. Opening with `O_NONBLOCK` and inspecting
/// the opened descriptor means a non-regular file is a named `IoError` instead
/// of a read that could block forever.
fn open_doc_example(path: &Path) -> Result<fs::File> {
    open_doc_example_with(path, open_nonblocking_read)
}

fn open_doc_example_with<Open>(path: &Path, open: Open) -> Result<fs::File>
where
    Open: FnOnce(&Path) -> io::Result<fs::File>,
{
    let opened = open_regular_file_with(path, open).map_err(|error| {
        Error::Io(format!(
            "could not read the example {}: {error}",
            path.display()
        ))
    })?;
    match opened {
        OpenedFile::Regular(file) => Ok(file),
        OpenedFile::NotFound => Err(Error::Io(format!(
            "could not read the example {}: no such file",
            path.display()
        ))),
        OpenedFile::NotRegular => Err(Error::Io(format!(
            "the example {} is not a regular file",
            path.display()
        ))),
    }
}

/// Reads one documented source file, refusing anything above `cap` bytes.
///
/// The read is bounded by `take(cap + 1)` rather than trusting the file's
/// length: a file can grow between a `stat` and the read, and the point of the
/// cap is that no request allocates more than it. A file past the cap is a
/// named `IoError` (a 500 page) rather than an allocation that grows with the
/// file, multiplied by every concurrent request.
fn read_doc_source(file: fs::File, path: &Path, cap: u64) -> Result<String> {
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::Io(format!("could not read {}: {error}", path.display())))?;
    if bytes.len() as u64 > cap {
        return Err(Error::Io(format!(
            "{} is larger than the {cap}-byte limit for one documented file",
            path.display()
        )));
    }
    String::from_utf8(bytes).map_err(|error| {
        Error::Io(format!(
            "could not read {} as UTF-8 text: {error}",
            path.display()
        ))
    })
}

/// The playground shell: it loads the bridge this server serves and lists the
/// examples it exports.
///
/// It deliberately references nothing else. The WebAssembly build of the
/// interpreter is a separate artifact (see `wasm/README.md`), so a page that
/// loaded `/wasm/redblue.js` here would promise a script this server answers
/// 404 for.
fn playground_page() -> String {
    let body = "<h1>Redblue playground</h1>\n\
                <p>Every example in this documentation root is exported by \
                <a href=\"/playground.json\">/playground.json</a>, which a \
                WebAssembly build of the same interpreter can run in the browser. \
                The build itself is a separate artifact, not part of this server.</p>\n\
                <pre id=\"output\">Loading examples…</pre>\n\
                <script type=\"module\">\n\
                const bridge = await fetch('/playground.json').then((r) => r.json());\n\
                const names = bridge.examples.map((example) => example.name).join('\\n');\n\
                document.getElementById('output').textContent = names;\n\
                </script>\n";
    page("Redblue playground", body)
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n\
         <style>body{{font-family:system-ui,sans-serif;max-width:60rem;margin:2rem auto;padding:0 1rem;line-height:1.5}}code{{background:#f2f2f2;padding:0 .2em}}pre{{background:#f7f7f7;padding:1rem;overflow:auto}}</style>\n\
         </head>\n<body>\n{body}</body>\n</html>\n",
        escape(title)
    )
}

/// The subset of Markdown that `doc::generate` emits: headings, paragraphs,
/// `_No documentation._` and inline code spans.
///
/// Everything is escaped before any tag is written, so a doc-comment cannot
/// inject markup into the page.
fn markdown_to_html(markdown: &str) -> String {
    let mut html = String::new();
    for line in markdown.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            let text = line[hashes..].trim();
            html.push_str(&format!("<h{hashes}>{}</h{hashes}>\n", inline(text)));
        } else if line == "_No documentation._" {
            html.push_str("<p><em>No documentation.</em></p>\n");
        } else {
            html.push_str(&format!("<p>{}</p>\n", inline(line)));
        }
    }
    html
}

/// Escapes text and turns balanced backtick pairs into `<code>` spans.
fn inline(text: &str) -> String {
    let escaped = escape(text);
    let mut out = String::new();
    let mut inside = false;
    for (index, part) in escaped.split('`').enumerate() {
        if index > 0 {
            out.push_str(if inside { "</code>" } else { "<code>" });
            inside = !inside;
        }
        out.push_str(part);
    }
    if inside {
        out.push_str("</code>");
    }
    out
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Percent-encodes a path for an `href`, leaving `/` and the unreserved set.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Decodes `%XX` escapes in a request path. `None` when the result is not
/// valid UTF-8, which is a 400 rather than a panic.
fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push(high << 4 | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Cursor, Read};

    /// The in-memory test reader has no socket to re-arm: its reads cannot
    /// block, so arming is a no-op. The deadline itself is still enforced by
    /// `read_line_capped`.
    impl DeadlineRead for Cursor<Vec<u8>> {
        fn arm(&mut self, _deadline: Instant) -> io::Result<()> {
            Ok(())
        }
    }

    /// A reader that yields one unterminated prefix, then fails with the
    /// timeout a socket read past the deadline returns.
    struct TimeoutAfterFirstRead {
        prefix: Option<Vec<u8>>,
    }

    impl Read for TimeoutAfterFirstRead {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let available = self.fill_buf()?;
            let take = available.len().min(buffer.len());
            buffer[..take].copy_from_slice(&available[..take]);
            self.consume(take);
            Ok(take)
        }
    }

    impl BufRead for TimeoutAfterFirstRead {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            match self.prefix.as_deref() {
                Some(bytes) if !bytes.is_empty() => Ok(bytes),
                _ => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the request took longer than the per-request deadline",
                )),
            }
        }

        fn consume(&mut self, amount: usize) {
            if let Some(bytes) = self.prefix.as_mut() {
                bytes.drain(..amount.min(bytes.len()));
            }
        }
    }

    impl DeadlineRead for TimeoutAfterFirstRead {
        fn arm(&mut self, _deadline: Instant) -> io::Result<()> {
            Ok(())
        }
    }

    /// A scratch directory under the OS temp directory, unique per test and
    /// process, removed first so a rerun starts clean.
    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rb_doc_server_{}_{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create the scratch directory");
        directory
    }

    /// A connected pair of loopback streams, as `(server, client)`.
    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind a loopback listener");
        let address = listener.local_addr().expect("read the loopback address");
        let client = TcpStream::connect(address).expect("connect the loopback client");
        let (server, _) = listener.accept().expect("accept the loopback client");
        (server, client)
    }

    fn read_response(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set the read timeout");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read the response");
        response
    }

    #[test]
    fn edge_read_line_capped_refuses_an_expired_request_deadline() {
        let mut reader = Cursor::new(b"GET / HTTP/1.1\r\n".to_vec());
        let mut line = String::new();
        let error = read_line_capped(
            &mut reader,
            MAX_LINE,
            &mut line,
            Instant::now() - Duration::from_millis(1),
        )
        .err()
        .expect("an expired deadline must be refused");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(line.is_empty(), "a refused line must not be filled");
    }

    #[test]
    fn edge_read_line_capped_keeps_the_method_when_a_timeout_interrupts_the_line() {
        let mut reader = TimeoutAfterFirstRead {
            prefix: Some(b"HEAD / HTTP/1.1".to_vec()),
        };
        let mut line = String::new();
        let error = read_line_capped(
            &mut reader,
            MAX_LINE,
            &mut line,
            Instant::now() + Duration::from_secs(5),
        )
        .err()
        .expect("a timeout mid-line must be refused");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            sniff_head(&line),
            "a partially received HEAD line must keep its method on a timeout, got: {line:?}"
        );

        let mut reader = TimeoutAfterFirstRead {
            prefix: Some(b"HEAD / HTTP/1.1".to_vec()),
        };
        match read_request_head(&mut reader, Instant::now() + Duration::from_secs(5)) {
            RequestHead::Unreadable { error, head_only } => {
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                assert!(
                    head_only,
                    "a timed-out partial HEAD request must be answered without a body"
                );
            }
            _ => panic!("a read that times out mid-line must be an unreadable request"),
        }
    }

    #[test]
    fn read_line_capped_accepts_a_line_before_the_deadline() {
        let mut reader = Cursor::new(b"GET / HTTP/1.1\r\n".to_vec());
        let mut line = String::new();
        let outcome = read_line_capped(
            &mut reader,
            MAX_LINE,
            &mut line,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("a line before the deadline must be read");
        assert!(matches!(outcome, CappedLine::Line));
        assert_eq!(line, "GET / HTTP/1.1\r\n");
    }

    #[test]
    fn edge_doc_files_stops_at_the_file_cap() {
        let root = scratch("file_cap");
        for index in 0..MAX_DOC_FILES + 1 {
            fs::write(root.join(format!("file{index:04}.rb")), "constant A to 1\n")
                .expect("write a documented source file");
        }

        let files = doc_files(&root).expect("the capped walk must still answer");
        assert_eq!(
            files.len(),
            MAX_DOC_FILES,
            "the walk must stop at MAX_DOC_FILES, not list every file on disk"
        );
        assert_eq!(
            files[0].to_string_lossy().as_ref(),
            "file0000.rb",
            "the cap must keep the first files in sorted order"
        );
        assert!(
            !files.iter().any(|path| path.ends_with("file0512.rb")),
            "the file past the cap must not be listed"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_doc_files_stops_at_the_entry_scan_budget() {
        let root = scratch("walk_entry_cap");
        // Far more non-documentation entries than the scan budget: an
        // unbounded walk would read and sort every one of them and still
        // report the tree complete.
        for index in 0..MAX_WALK_ENTRIES * 2 {
            fs::write(
                root.join(format!("note{index:05}.txt")),
                "not documentation\n",
            )
            .expect("write a non-documentation file");
        }

        let tree = doc_tree(&root).expect("the capped walk must still answer");
        assert!(
            tree.files.is_empty(),
            "no documented file exists under the root, got: {:?}",
            tree.files
        );
        assert!(
            tree.truncated,
            "a directory past MAX_WALK_ENTRIES must mark the listing truncated"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_open_doc_example_refuses_a_non_regular_file() {
        let root = scratch("non_regular_example");
        let example = root.join("example.rb");
        fs::create_dir(&example).expect("create a non-regular fixture at the example path");
        let error = open_doc_example(&example)
            .expect_err("a non-regular example must be refused after its descriptor is inspected");
        assert_eq!(
            error.label(),
            "IoError",
            "a non-regular example is an Io failure, got: {error}"
        );
        assert!(
            error.to_string().contains(&example.display().to_string()),
            "the non-regular error must name the example path:\n{error}"
        );
        #[cfg(unix)]
        assert!(
            error.to_string().contains("not a regular file"),
            "the descriptor check must reject a directory opened as an example:\n{error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn edge_open_doc_example_rejects_a_fifo_swapped_after_the_walk() {
        use std::os::unix::ffi::OsStrExt;

        let root = scratch("swapped_fifo_example");
        let example = root.join("example.rb");
        fs::write(&example, "constant A to 1\n").expect("write a listed example");
        assert!(
            doc_files(&root)
                .expect("walk the root")
                .contains(&PathBuf::from("example.rb")),
            "the fixture must be listed before the swap"
        );
        fs::remove_file(&example).expect("remove the listed example");
        let fifo_path = std::ffi::CString::new(example.as_os_str().as_bytes())
            .expect("the FIFO path has no NUL");
        // SAFETY: `fifo_path` is a valid NUL-terminated path and `mkfifo` only
        // creates the named FIFO at the example's former path.
        let created = unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600 as libc::mode_t) };
        assert_eq!(
            created,
            0,
            "the fixture must swap the example for a FIFO: {}",
            io::Error::last_os_error()
        );

        let started = Instant::now();
        let error = open_doc_example(&example)
            .expect_err("a FIFO swapped in after the walk must be refused, not opened");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "opening a swapped-in FIFO must not block the request thread, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            error.label(),
            "IoError",
            "a swapped-in FIFO is an Io failure, got: {error}"
        );
        assert!(
            error.to_string().contains("not a regular file"),
            "the descriptor check must name the non-regular failure:\n{error}"
        );
        assert!(
            error.to_string().contains(&example.display().to_string()),
            "the non-regular error must name the example path:\n{error}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_read_request_head_refuses_an_overlong_header_line() {
        let mut bytes = b"GET / HTTP/1.1\r\nX: ".to_vec();
        bytes.extend(std::iter::repeat_n(b'a', MAX_LINE));
        bytes.extend_from_slice(b"\r\nHost: localhost\r\n\r\n");
        let mut reader = Cursor::new(bytes);
        match read_request_head(&mut reader, Instant::now() + Duration::from_secs(5)) {
            RequestHead::HeadersTooLarge { head_only } => {
                assert!(!head_only, "a GET request is not answered body-less")
            }
            _ => panic!("an overlong header line must be refused, not served"),
        }
    }

    #[test]
    fn edge_read_request_head_refuses_more_headers_than_the_cap() {
        let mut request = String::from("GET / HTTP/1.1\r\n");
        for index in 0..=MAX_HEADERS {
            request.push_str(&format!("X-{index}: value\r\n"));
        }
        request.push_str("\r\n");
        let mut reader = Cursor::new(request.into_bytes());
        match read_request_head(&mut reader, Instant::now() + Duration::from_secs(5)) {
            RequestHead::HeadersTooLarge { .. } => {}
            _ => panic!("more than MAX_HEADERS header lines must be refused"),
        }

        // Exactly MAX_HEADERS headers followed by the blank terminator is the
        // boundary that must still be served.
        let mut boundary = String::from("GET / HTTP/1.1\r\n");
        for index in 0..MAX_HEADERS {
            boundary.push_str(&format!("X-{index}: value\r\n"));
        }
        boundary.push_str("\r\n");
        let mut reader = Cursor::new(boundary.into_bytes());
        match read_request_head(&mut reader, Instant::now() + Duration::from_secs(5)) {
            RequestHead::Line(line) => assert_eq!(line, "GET / HTTP/1.1\r\n"),
            _ => panic!("exactly MAX_HEADERS header lines must still be accepted"),
        }
    }

    #[test]
    fn edge_doc_files_reports_an_unreadable_directory() {
        let missing =
            std::env::temp_dir().join(format!("rb_doc_server_missing_{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);

        let error = doc_files(&missing)
            .expect_err("a directory that cannot be read must be reported, not skipped");
        assert_eq!(
            error.label(),
            "IoError",
            "an unreadable directory is an Io failure, got: {error}"
        );
        assert!(
            error.to_string().contains(&missing.display().to_string()),
            "the error must name the directory it could not read:\n{error}"
        );
    }

    #[test]
    fn edge_request_timeout_is_answered_with_a_408() {
        let (mut server, mut client) = socket_pair();
        let error = io::Error::new(
            io::ErrorKind::TimedOut,
            "the request took longer than the per-request deadline",
        );
        answer_read_error(&mut server, &error, false).expect("the 408 must be written");
        // The response is written; closing the server side is what tells the
        // client the body is complete.
        drop(server);

        let response = read_response(&mut client);
        assert!(
            response.starts_with("HTTP/1.1 408"),
            "a read that ran past the deadline must be a 408, got:\n{response}"
        );
        assert!(
            response.contains("per-request deadline"),
            "the 408 must explain the deadline:\n{response}"
        );
    }

    #[test]
    fn edge_unreadable_request_line_is_answered_with_a_400() {
        let (mut server, mut client) = socket_pair();
        let error = io::Error::new(io::ErrorKind::InvalidData, "invalid utf-8 sequence");
        answer_read_error(&mut server, &error, false).expect("the 400 must be written");
        drop(server);

        let response = read_response(&mut client);
        assert!(
            response.starts_with("HTTP/1.1 400"),
            "an unreadable request line must be a 400, got:\n{response}"
        );
        assert!(
            response.contains("UTF-8"),
            "the 400 must explain the encoding failure:\n{response}"
        );
    }

    #[test]
    fn edge_answer_read_error_omits_the_body_for_a_head_request() {
        for error in [
            io::Error::new(io::ErrorKind::TimedOut, "deadline"),
            io::Error::new(io::ErrorKind::InvalidData, "invalid utf-8 sequence"),
        ] {
            let (mut server, mut client) = socket_pair();
            answer_read_error(&mut server, &error, true).expect("the answer must be written");
            drop(server);

            let response = read_response(&mut client);
            let (head, body) = response
                .split_once("\r\n\r\n")
                .expect("the answer must have a header block");
            assert!(
                head.contains("Content-Length:"),
                "a HEAD answer still advertises the length:\n{head}"
            );
            assert!(
                body.is_empty(),
                "a HEAD answer to `{}` must not carry a body, got: {body:?}",
                error.kind()
            );
        }
    }

    #[test]
    fn edge_read_line_capped_keeps_the_method_of_an_overlong_line() {
        let overlong = format!("HEAD /{}\r\n", "a".repeat(MAX_LINE));
        let mut reader = Cursor::new(overlong.into_bytes());
        let mut line = String::new();
        let outcome = read_line_capped(
            &mut reader,
            MAX_LINE,
            &mut line,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("an overlong line is refused, not an error");
        assert!(
            matches!(outcome, CappedLine::TooLong),
            "a line past MAX_LINE must be TooLong"
        );
        assert!(
            line.len() <= MAX_LINE + 1,
            "the retained prefix must stay within the cap, got {} bytes",
            line.len()
        );
        assert!(
            sniff_head(&line),
            "the method of an overlong line must still be readable, got: {:?}",
            &line[..line.len().min(16)]
        );
    }

    #[test]
    fn edge_read_line_capped_bounds_an_overlong_invalid_utf8_line() {
        let mut bytes = b"HEAD /".to_vec();
        bytes.extend(std::iter::repeat_n(0xFF, MAX_LINE));
        bytes.extend_from_slice(b"\r\n");
        let mut reader = Cursor::new(bytes);
        let mut line = String::new();
        let outcome = read_line_capped(
            &mut reader,
            MAX_LINE,
            &mut line,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("an overlong line is refused, not an error");
        assert!(
            matches!(outcome, CappedLine::TooLong),
            "a line past MAX_LINE must be TooLong even with invalid bytes"
        );
        assert!(
            line.len() <= MAX_LINE + 1,
            "the lossy retained prefix must stay within the cap despite U+FFFD expansion, got {} bytes",
            line.len()
        );
        assert!(
            line.is_char_boundary(line.len()),
            "the retained prefix must end on a character boundary"
        );
        assert!(
            sniff_head(&line),
            "the method of an overlong invalid-UTF-8 line must still be readable"
        );
    }

    #[test]
    fn edge_answer_read_error_names_a_transport_failure() {
        let (mut server, mut client) = socket_pair();
        let error = io::Error::new(io::ErrorKind::ConnectionReset, "connection reset by peer");
        answer_read_error(&mut server, &error, false).expect("the 400 must be written");
        drop(server);

        let response = read_response(&mut client);
        assert!(
            response.starts_with("HTTP/1.1 400"),
            "an unreadable request is still a 400, got:\n{response}"
        );
        assert!(
            response.contains("ConnectionReset"),
            "a transport failure must name its error kind, not claim an encoding mistake:\n{response}"
        );
        assert!(
            !response.contains("UTF-8"),
            "a transport failure must not be reported as a UTF-8 mistake:\n{response}"
        );
    }

    #[test]
    fn edge_excluded_paths_are_not_listed_documentation() {
        assert!(
            !is_listed_doc_path(Path::new("target/deep.rb")),
            "a build-product directory is not documentation"
        );
        assert!(
            !is_listed_doc_path(Path::new(".hidden.rb")),
            "a hidden file is not documentation"
        );
        assert!(
            !is_listed_doc_path(Path::new("src/node_modules/dep.rb")),
            "a dependency directory is not documentation"
        );
        assert!(
            !is_listed_doc_path(Path::new("src/.git/config.rb")),
            "a nested hidden directory is not documentation"
        );
        assert!(
            is_listed_doc_path(Path::new("src/main.rb")),
            "an ordinary relative source path is documentation"
        );
    }

    #[test]
    fn edge_doc_tree_does_not_mark_a_doc_free_deep_directory_as_truncated() {
        let root = scratch("deep_without_docs");
        let mut deep = root.clone();
        for _ in 0..=MAX_DEPTH + 1 {
            deep = deep.join("level");
            fs::create_dir_all(&deep).expect("create a nested directory");
        }
        fs::write(deep.join("notes.txt"), "not documentation\n")
            .expect("write a non-documentation file");

        let tree = doc_tree(&root).expect("a doc-free deep tree must still be walked");
        assert!(
            tree.files.is_empty(),
            "no documented file exists under the root, got: {:?}",
            tree.files
        );
        assert!(
            !tree.truncated,
            "a deep directory without any documented file must not claim the listing is truncated"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_skipped_deep_directory_that_cannot_be_read_is_truncated() {
        let root = scratch("deep_unreadable");
        // A regular file is not a readable directory, so `read_dir` fails
        // deterministically even when the test runner executes as root.
        let not_a_directory = root.join("not_a_directory");
        fs::write(&not_a_directory, "not a directory\n").expect("write a regular file");

        let mut budget = MAX_DOC_FILES;
        assert!(
            skipped_directory_may_hold_docs(&not_a_directory, &mut budget),
            "a deep directory that cannot be read must mark the listing truncated"
        );
        assert!(
            budget > 0,
            "failing to read a directory must not consume the rest of the probe budget"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_skipped_deep_directory_budget_exhaustion_is_truncated() {
        let root = scratch("deep_probe_budget");
        let directory = root.join("many_non_docs");
        fs::create_dir_all(&directory).expect("create a probe directory");
        for index in 0..4 {
            fs::write(directory.join(format!("note{index}.txt")), "not docs\n")
                .expect("write a non-documentation file");
        }

        // The directory visit takes one token and the first entry takes the
        // second; the remaining entries cannot be inspected, so the probe must
        // conservatively answer that documentation may remain.
        let mut budget = 2;
        assert!(
            skipped_directory_may_hold_docs(&directory, &mut budget),
            "a probe that runs out of budget on an entry must report truncation"
        );
        assert_eq!(budget, 0, "both the directory and one entry were charged");

        // An already exhausted shared budget answers `true` without reading on.
        assert!(
            skipped_directory_may_hold_docs(&directory, &mut budget),
            "an exhausted shared budget must report truncation"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_doc_tree_shares_one_probe_budget_across_deep_directories() {
        let root = scratch("shared_probe_budget");
        // Two sibling directories just past MAX_DEPTH. Each holds fewer than
        // MAX_DOC_FILES non-doc entries, so a fresh budget per directory would
        // report the tree complete; a shared budget across the whole walk runs
        // out while probing the second and must mark the listing truncated.
        let mut base = root.clone();
        for _ in 0..MAX_DEPTH {
            base = base.join("level");
        }
        for branch in ["a", "b"] {
            let deep = base.join(branch);
            fs::create_dir_all(&deep).expect("create a deep directory");
            for index in 0..MAX_DOC_FILES / 2 + 44 {
                fs::write(deep.join(format!("note{index:04}.txt")), "not docs\n")
                    .expect("write a non-documentation file");
            }
        }

        let tree = doc_tree(&root).expect("the deep tree must still be walked");
        assert!(
            tree.files.is_empty(),
            "no documented file exists under the root, got: {:?}",
            tree.files
        );
        assert!(
            tree.truncated,
            "a walk whose shared probe budget is exhausted must mark the listing truncated"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
