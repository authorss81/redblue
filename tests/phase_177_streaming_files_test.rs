//! Streaming buffered file reads: `files.open_lines`, `files.next_line` and
//! `files.close`.
//!
//! The finding these tests pin (`docs/FUTURE_ROADMAP_AND_DEFERRED.md:630-633`,
//! `src/runtime.rs`): `files.lines` called `crate::vfs::read_to_string` and so
//! read a whole file into memory before splitting it — a multi-gigabyte log
//! file was an out-of-memory crash rather than a loop over its lines. The
//! phase adds a reader that holds one line at a time, and these tests pin that
//! it answers the same lines as `files.lines` for every line shape, that it
//! reads a multi-megabyte file a line at a time, and that a missing file or an
//! undecodable line is a clean catchable `IoError` that closes its handle.
//!
//! Every case runs through both engines, because the reader is a builtin
//! reached through `runtime::builtin`, which the tree-walker and the bytecode
//! VM both call: a reader that answered on one engine and refused on the other
//! would be a language whose file reading depends on how it is run.

use std::path::{Path, PathBuf};

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{run_source_value, Value, ValueKind};

/// The tree-walking engine's value for `source`.
#[track_caller]
fn tree(source: &str) -> Value {
    run_source_value(source)
        .unwrap_or_else(|error| panic!("tree-walker should run:\n{source}\n{error:?}"))
}

/// The bytecode engine's value for `source`.
#[track_caller]
fn bytecode(source: &str) -> Value {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM should run:\n{source}\n{error:?}"))
}

/// Runs `source` on both engines, asserts they agree, and answers the value.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree(source);
    let compiled = bytecode(source);
    assert_eq!(
        walked, compiled,
        "the two engines disagree about the value of:\n{source}"
    );
    walked
}

/// Runs `source` on both engines and asserts both refuse it with `needle`.
#[track_caller]
fn both_refuse(source: &str, needle: &str) {
    let walked = run_source_value(source)
        .expect_err("the tree-walker should have refused the program")
        .to_string();
    assert!(
        walked.contains(needle),
        "the tree-walker's refusal does not mention '{needle}':\n{source}\n{walked}"
    );

    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should have refused the program")
        .to_string();
    assert!(
        compiled.contains(needle),
        "the bytecode VM's refusal does not mention '{needle}':\n{source}\n{compiled}"
    );
}

/// A fresh scratch directory for one test, under the project's own `target`.
///
/// One directory per test so `cargo test` running these in parallel cannot have
/// one test's file be another's.
fn scratch(tag: &str) -> PathBuf {
    // Named for this process as well as this test: `cargo test` runs several
    // suites in one checkout, and the directory one removes at setup must not
    // be the one another process is reading.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/p177")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

/// The text of `value` when it is a list of text, so an assertion sees data
/// rather than formatted output.
#[track_caller]
fn texts(value: &Value) -> Vec<String> {
    let ValueKind::List(items) = value.kind() else {
        panic!("expected a list of text, got {value}");
    };
    items
        .iter()
        .map(|item| match item.kind() {
            ValueKind::Text(text) => text.to_string(),
            other => panic!("expected text in the list, got {other:?}"),
        })
        .collect()
}

/// The source text a path is embedded as, with the two characters that would
/// end a Redblue string literal escaped.
fn quoted(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// Collects every line of `path` through the streaming reader.
fn streaming_source(path: &Path) -> String {
    format!(
        "set path to \"{}\"\n\
         set handle to files.open_lines(path)\n\
         set collected to []\n\
         set line to files.next_line(handle)\n\
         while line is not nothing\n\
             append(\"collected\", line)\n\
             set line to files.next_line(handle)\n\
         end\n\
         files.close(handle)\n\
         collected",
        quoted(path)
    )
}

#[test]
fn edge_streaming_matches_files_lines_on_mixed_line_endings() {
    let dir = scratch("mixed");
    let path = dir.join("mixed.txt");
    // CRLF, LF, a blank line, a final line with no newline at all.
    std::fs::write(&path, "alpha\r\nbeta\ngamma\r\n\nlast").expect("fixture written");

    let streamed = both(&streaming_source(&path));
    let expected = both(&format!("files.lines(\"{}\")", quoted(&path)));
    assert_eq!(
        streamed, expected,
        "the streaming reader and files.lines must answer the same lines"
    );
    assert_eq!(
        texts(&streamed),
        vec!["alpha", "beta", "gamma", "", "last"],
        "CRLF strips its CR, LF strips its LF, a blank line is a line, and a \
         missing final newline still ends the last line"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_empty_file_answers_no_lines() {
    let dir = scratch("empty");
    let path = dir.join("empty.txt");
    std::fs::write(&path, "").expect("fixture written");

    // The first read is already end of file, and reading again keeps answering
    // `nothing` rather than failing: a loop whose condition asks once more than
    // there is data must not trip over the handle.
    let value = both(&format!(
        "set handle to files.open_lines(\"{}\")\n\
         set first to files.next_line(handle)\n\
         set second to files.next_line(handle)\n\
         files.close(handle)\n\
         [first is nothing, second is nothing, files.lines(\"{}\")]",
        quoted(&path),
        quoted(&path)
    ));
    assert_eq!(
        value.to_string(),
        "[yes, yes, []]",
        "an empty file has no lines and an exhausted reader answers nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_reads_a_multimegabyte_file_line_by_line() {
    let dir = scratch("large");
    let path = dir.join("large.txt");
    // 2 MiB over 256 lines of 8 KiB each: larger than the file cache a small
    // host is likely to have free for one allocation, and long enough that a
    // reader which held the whole file would hold every byte of it.
    let line_length = 8192usize;
    let line_count = 256usize;
    let lines: Vec<String> = (0..line_count)
        .map(|index| {
            let mut line = format!("{index:08}");
            line.push_str(&"x".repeat(line_length - 8));
            line
        })
        .collect();
    let content = lines.join("\n");
    assert!(
        content.len() > 2_000_000,
        "the fixture must be over two megabytes, is {} bytes",
        content.len()
    );
    std::fs::write(&path, &content).expect("fixture written");

    let value = both(&format!(
        "set path to \"{path}\"\n\
         set handle to files.open_lines(path)\n\
         set collected to []\n\
         set line to files.next_line(handle)\n\
         while line is not nothing\n\
             append(\"collected\", line)\n\
             set line to files.next_line(handle)\n\
         end\n\
         files.close(handle)\n\
         set expected to files.lines(path)\n\
         [length(collected), collected is expected, collected at 0 is expected at 0, \
          collected at 255 is expected at 255, length(collected at 255)]",
        path = quoted(&path)
    ));
    assert_eq!(
        value.to_string(),
        format!("[{line_count}, yes, yes, yes, {line_length}]"),
        "streaming must answer the same {line_count} lines as files.lines on a \
         multi-megabyte file, the last line without a trailing newline included"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_reports_invalid_utf8_at_the_offending_line() {
    let dir = scratch("utf8");
    let path = dir.join("bad.bin");
    // Two good lines, then a byte no UTF-8 sequence can start, then another
    // good line the reader must never reach. A reader that read the whole file
    // before splitting would fail on the open rather than on line three.
    std::fs::write(&path, b"first\nsecond\n\xff\xfe\nafter\n").expect("fixture written");

    let value = both(&format!(
        "set path to \"{path}\"\n\
         set handle to files.open_lines(path)\n\
         set first to files.next_line(handle)\n\
         set second to files.next_line(handle)\n\
         set third to \"not read\"\n\
         set message to \"\"\n\
         try\n\
             set third to files.next_line(handle)\n\
         catch error of Io failure\n\
             set message to failure.message\n\
         end\n\
         set after to files.next_line(handle)\n\
         files.close(handle)\n\
         [first, second, third, message, after is nothing]",
        path = quoted(&path)
    ));
    let ValueKind::List(items) = value.kind() else {
        panic!("expected a list, got {value}");
    };
    assert_eq!(items[0].to_string(), "first", "the good lines come first");
    assert_eq!(items[1].to_string(), "second");
    assert_eq!(
        items[2].to_string(),
        "not read",
        "the failing read must not answer a line"
    );
    let message = items[3].to_string();
    assert!(
        message.contains("Failed to read") && message.contains("valid UTF-8"),
        "the failure must be an IoError naming the read and the encoding: {message}"
    );
    assert!(
        message.contains(&*path.to_string_lossy()),
        "the failure must name the path: {message}"
    );
    // The failing read dropped the OS handle: the reader is finished, so the
    // next read answers nothing and `files.close` still succeeds.
    assert_eq!(
        items[4].to_string(),
        "yes",
        "a reader that failed to decode must have released its file"
    );

    // `files.lines` refuses the same file with the same sentence, because both
    // read lines through the same decoder.
    both_refuse(
        &format!("files.lines(\"{}\")", quoted(&path)),
        "valid UTF-8",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_open_lines_missing_file_is_a_catchable_io_error() {
    let dir = scratch("missing");
    let path = dir.join("never-written.txt");

    both_refuse(
        &format!("files.open_lines(\"{}\")", quoted(&path)),
        "Failed to open",
    );
    both_refuse(
        &format!("files.open_lines(\"{}\")", quoted(&path)),
        if cfg!(windows) {
            "cannot find the file"
        } else {
            "No such file"
        },
    );

    // Catchable, so a program that expects a file might not be there can carry
    // on: the caught message is the IoError's text.
    let value = both(&format!(
        "set message to \"\"\n\
         try\n\
             set handle to files.open_lines(\"{}\")\n\
         catch error of Io failure\n\
             set message to failure.message\n\
         end\n\
         [contains(message, \"Failed to open\"), contains(message, \"never-written.txt\")]",
        quoted(&path)
    ));
    assert_eq!(value.to_string(), "[yes, yes]");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_next_line_requires_a_live_reader_handle() {
    let dir = scratch("handles");
    let path = dir.join("lines.txt");
    std::fs::write(&path, "one\ntwo\n").expect("fixture written");

    // A record a program built by hand is not a handle, however it is spelled.
    both_refuse(
        "files.next_line({kind: \"file_reader\", id: 9999, token: \"reader-9999\"})",
        "closed or was never issued",
    );
    both_refuse(
        &format!(
            "set handle to files.open_lines(\"{path}\")\n\
             set forged to {{kind: \"file_reader\", id: handle.id, token: \"made-up\"}}\n\
             files.next_line(forged)",
            path = quoted(&path)
        ),
        "serial",
    );
    both_refuse("files.next_line(\"not a handle\")", "file reader handle");
    both_refuse("files.next_line()", "file reader handle");
    both_refuse("files.close(\"not a handle\")", "file reader handle");

    // A closed reader refuses another read and a second close, both catchably,
    // while closing a reader that reached end of file is allowed.
    let value = both(&format!(
        "set handle to files.open_lines(\"{path}\")\n\
         set line to files.next_line(handle)\n\
         files.close(handle)\n\
         set read_message to \"\"\n\
         try\n\
             files.next_line(handle)\n\
         catch error of Runtime failure\n\
             set read_message to failure.message\n\
         end\n\
         set close_message to \"\"\n\
         try\n\
             files.close(handle)\n\
         catch error of Runtime failure\n\
             set close_message to failure.message\n\
         end\n\
         set second to files.open_lines(\"{path}\")\n\
         set exhausted to 0\n\
         while files.next_line(second) is not nothing\n\
             set exhausted to exhausted + 1\n\
         end\n\
         files.close(second)\n\
         [line, contains(read_message, \"closed\"), contains(close_message, \"closed\"), exhausted]",
        path = quoted(&path)
    ));
    assert_eq!(
        value.to_string(),
        "[one, yes, yes, 2]",
        "a closed reader is refused by name, and closing an exhausted reader succeeds"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_forgery_cannot_name_a_live_reader() {
    let dir = scratch("forgery");
    let path = dir.join("lines.txt");
    std::fs::write(&path, "one\ntwo\n").expect("fixture written");

    // The program holds a real handle, so it knows a live id. The serial is
    // drawn from the host's random source, not made from the id, so `reader-1`
    // — the spelling a serial derived from the id would have — is refused even
    // though the id names a live reader. A serial that were a function of the
    // id would let this record read a file the program never opened.
    both_refuse(
        &format!(
            "set handle to files.open_lines(\"{path}\")\n\
             set forged to {{kind: \"file_reader\", id: handle.id, token: join([\"reader-\", handle.id], \"\")}}\n\
             files.next_line(forged)",
            path = quoted(&path)
        ),
        "serial",
    );
    // A near copy of the real serial is refused too: only the exact serial the
    // registry issued names the reader.
    both_refuse(
        &format!(
            "set handle to files.open_lines(\"{path}\")\n\
             set forged to {{kind: \"file_reader\", id: handle.id, token: join([\"x\", handle.token], \"\")}}\n\
             files.next_line(forged)",
            path = quoted(&path)
        ),
        "serial",
    );
    // The handle itself still reads, so the refusal is of the forgery and not
    // of every record with that id.
    let value = both(&format!(
        "set handle to files.open_lines(\"{path}\")\n\
         set line to files.next_line(handle)\n\
         files.close(handle)\n\
         line",
        path = quoted(&path)
    ));
    assert_eq!(value.to_string(), "one");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_leaked_readers_do_not_break_the_next_program() {
    let dir = scratch("leak");
    let path = dir.join("two.txt");
    std::fs::write(&path, "one\ntwo\n").expect("fixture written");

    // A program that opens all 64 reader slots, reads one line from each so
    // none reaches end of file, and closes none: the 65th open is refused, and
    // every handle is unreachable by the time the program ends.
    let leaky = format!(
        "set path to \"{path}\"\n\
         set held to []\n\
         repeat 64 times\n\
             set handle to files.open_lines(path)\n\
             append(\"held\", handle)\n\
             set line to files.next_line(handle)\n\
         end\n\
         set message to \"\"\n\
         try\n\
             set extra to files.open_lines(path)\n\
         catch error of Runtime failure\n\
             set message to failure.message\n\
         end\n\
         contains(message, \"open file readers\")",
        path = quoted(&path)
    );
    let next = format!(
        "set handle to files.open_lines(\"{path}\")\n\
         set line to files.next_line(handle)\n\
         files.close(handle)\n\
         line",
        path = quoted(&path)
    );

    // Each run is a program of its own: the readers the first left open are
    // gone when the second starts, so all 64 slots are free again.
    assert_eq!(
        tree(&leaky).to_string(),
        "yes",
        "the leaky program fills the table and is refused one more"
    );
    assert_eq!(
        tree(&next).to_string(),
        "one",
        "the next program starts with every slot free"
    );

    assert_eq!(
        bytecode(&leaky).to_string(),
        "yes",
        "the bytecode VM fills the table and refuses one more too"
    );
    assert_eq!(
        bytecode(&next).to_string(),
        "one",
        "the bytecode VM's next run resets the table as well"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_walks_many_files_without_running_out_of_slots() {
    let dir = scratch("many");
    let path = dir.join("three.txt");
    std::fs::write(&path, "a\nb\nc\n").expect("fixture written");

    // Sixty-four readers may be open at once. Walking 100 files one after the
    // other, each to end of file and without calling `files.close`, must still
    // succeed: a reader that reached the end has already released its OS handle
    // and its slot is reused by the next open.
    let value = both(&format!(
        "set path to \"{path}\"\n\
         set total to 0\n\
         set last to nothing\n\
         repeat 100 times\n\
             set handle to files.open_lines(path)\n\
             set line to files.next_line(handle)\n\
             while line is not nothing\n\
                 set total to total + 1\n\
                 set line to files.next_line(handle)\n\
             end\n\
             set last to handle\n\
         end\n\
         files.close(last)\n\
         total",
        path = quoted(&path)
    ));
    assert_eq!(
        value.to_string(),
        "300",
        "100 files of three lines walked to end of file release their handles \
         as they go, so the 64-slot table never fills"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_preserves_bom_and_unicode_exactly() {
    let dir = scratch("unicode");
    let path = dir.join("unicode.txt");
    // A byte-order mark is part of the first line, as `str::lines` keeps it;
    // multi-byte emoji, CJK and combining marks survive; a lone CR that is not
    // followed by LF is part of its line rather than an ending.
    let content = "\u{feff}first\r\nemoji 😀 日本語\nمرحبا\ncombining e\u{0301}\nkept\rcarriage";
    std::fs::write(&path, content).expect("fixture written");

    let streamed = both(&streaming_source(&path));
    let expected = both(&format!("files.lines(\"{}\")", quoted(&path)));
    assert_eq!(
        streamed, expected,
        "streaming must match files.lines on unicode, a BOM and a lone CR"
    );
    assert_eq!(
        texts(&streamed),
        vec![
            "\u{feff}first",
            "emoji 😀 日本語",
            "مرحبا",
            "combining e\u{0301}",
            "kept\rcarriage",
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_rejects_non_text_paths() {
    both_refuse(
        "files.open_lines(42)",
        "files.open_lines requires a text path",
    );
    both_refuse("files.next_line(42)", "file reader handle");
    let _ = scratch("nontext");
}

#[test]
fn edge_streaming_singleton_delimiters_and_one_very_long_line() {
    let dir = scratch("singleton");
    let newline_only = dir.join("newline.txt");
    let crlf_only = dir.join("crlf.txt");
    let long_line = dir.join("long.txt");
    // A file that is only a line ending is one empty line, not zero lines; the
    // shortest line and the longest line are both one line, and the long one
    // has no newline at all.
    std::fs::write(&newline_only, "\n").expect("fixture written");
    std::fs::write(&crlf_only, "\r\n").expect("fixture written");
    let long = "x".repeat(1024 * 1024);
    std::fs::write(&long_line, &long).expect("fixture written");

    for (path, expected) in [
        (&newline_only, vec![String::new()]),
        (&crlf_only, vec![String::new()]),
    ] {
        let streamed = both(&streaming_source(path));
        let expected_value = both(&format!("files.lines(\"{}\")", quoted(path)));
        assert_eq!(streamed, expected_value);
        assert_eq!(texts(&streamed), expected);
    }

    let streamed = both(&streaming_source(&long_line));
    let values = texts(&streamed);
    assert_eq!(values.len(), 1, "one line with no final newline");
    assert_eq!(values[0].len(), long.len(), "the whole line survives");
    assert_eq!(
        texts(&both(&format!("files.lines(\"{}\")", quoted(&long_line)))),
        values,
        "and files.lines agrees on a one-megabyte line"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_open_lines_on_a_directory_is_a_catchable_io_failure() {
    let dir = scratch("directory");
    // Opening a directory may fail at open or at the first read, depending on
    // the platform; either way it is an Io failure that a program can catch and
    // report rather than a panic.
    let value = both(&format!(
        "set message to \"\"\n\
         try\n\
             set handle to files.open_lines(\"{}\")\n\
             set line to files.next_line(handle)\n\
         catch error of Io failure\n\
             set message to failure.message\n\
         end\n\
         message",
        quoted(&dir)
    ));
    let ValueKind::Text(message) = value.kind() else {
        panic!("expected the caught IoError's message as text, got {value}");
    };
    let message = message.to_string();
    assert!(
        message.contains("Failed to open") || message.contains("Failed to read"),
        "the failure is the reader's IoError: {message}"
    );
    assert!(
        message.contains(&*dir.to_string_lossy()),
        "and it names the path that was not a file: {message}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_streaming_first_line_invalid_utf8_is_a_catchable_failure() {
    let dir = scratch("first-utf8");
    let path = dir.join("bad-first.bin");
    std::fs::write(&path, b"\xfffirst\nsecond\n").expect("fixture written");

    let value = both(&format!(
        "set handle to files.open_lines(\"{path}\")\n\
         set message to \"\"\n\
         try\n\
             set line to files.next_line(handle)\n\
         catch error of Io failure\n\
             set message to failure.message\n\
         end\n\
         set closed to \"no\"\n\
         try\n\
             files.close(handle)\n\
             set closed to \"yes\"\n\
         catch error of Runtime failure\n\
             set closed to \"no\"\n\
         end\n\
         [message, closed]",
        path = quoted(&path)
    ));
    let ValueKind::List(items) = value.kind() else {
        panic!("expected a list, got {value}");
    };
    let message = items[0].to_string();
    assert!(
        message.contains("valid UTF-8"),
        "the first undecodable line must name the encoding: {message}"
    );
    assert!(
        message.contains(&*path.to_string_lossy()),
        "and the path: {message}"
    );
    assert_eq!(
        items[1].to_string(),
        "yes",
        "a decode failure releases the reader so close still succeeds"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Collects every remaining line a reader answers through `next`.
fn read_all(mut next: impl FnMut() -> std::io::Result<Option<String>>) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        match next().expect("the reader should read cleanly") {
            Some(line) => lines.push(line),
            None => return lines,
        }
    }
}

/// The native reader and the in-memory reader must follow an open file the
/// same way: like an OS descriptor, a reader sees a rewrite or append made
/// before its next read, and deleting the path leaves the open reader on the
/// bytes it opened while a new file at that path gets a fresh reader.
#[test]
fn edge_open_reader_follows_live_rewrites_appends_and_deletes_on_both_filesystems() {
    use redblue::vfs::{append, memory, open_lines, remove_file, write};

    macro_rules! exercise {
        ($path:expr, $write:path, $append:path, $remove:path, $open:path) => {{
            let path = $path;
            let _ = $remove(path);

            // A rewrite before the first read is seen from offset zero.
            $write(path, "first\nsecond\nthird\n").expect("the initial file is writable");
            let mut reader = $open(path).expect("the file opens");
            $write(path, "rewritten\nlast").expect("the rewrite succeeds");
            assert_eq!(
                read_all(|| reader.next_line()),
                vec!["rewritten".to_string(), "last".to_string()],
                "a reader opened before a rewrite sees the rewritten file"
            );

            // An append before the first read extends what the reader sees.
            $write(path, "base\n").expect("the base file is writable");
            let mut reader = $open(path).expect("the file opens");
            $append(path, "more").expect("the append succeeds");
            assert_eq!(
                read_all(|| reader.next_line()),
                vec!["base".to_string(), "more".to_string()],
                "an open reader sees an append made before it reads"
            );

            // Deleting the path while open leaves the reader on its bytes; a
            // new file at the same path is a new inode with its own reader.
            $write(path, "kept\nrest\n").expect("the deletable file is writable");
            let mut reader = $open(path).expect("the file opens");
            assert_eq!(
                reader.next_line().expect("the first line reads"),
                Some("kept".to_string())
            );
            $remove(path).expect("removing the open path succeeds");
            assert_eq!(
                read_all(|| reader.next_line()),
                vec!["rest".to_string()],
                "an unlinked reader finishes the bytes it opened"
            );
            $write(path, "fresh").expect("a new file at the path writes");
            assert_eq!(
                reader
                    .next_line()
                    .expect("end of the old file is not an error"),
                None,
                "the old reader must not start reading the replacement file"
            );
            let mut replacement = $open(path).expect("the replacement file opens");
            assert_eq!(
                read_all(|| replacement.next_line()),
                vec!["fresh".to_string()],
                "a reader opened after the replacement reads the new bytes"
            );
            $remove(path).expect("the fixture cleans up");
        }};
    }

    let dir = scratch("live-open");
    let native_path = dir.join("live.txt").to_string_lossy().into_owned();
    exercise!(&native_path, write, append, remove_file, open_lines);

    let memory_path = "/p177-live-open/note.txt";
    exercise!(
        memory_path,
        memory::write,
        memory::append,
        memory::remove_file,
        memory::open_lines
    );
    let _ = memory::remove_file(memory_path);
    let _ = std::fs::remove_dir_all(&dir);
}
