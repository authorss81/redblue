//! The opt-in `ffi` bridge: capability gate, signature checks, handle safety.
//!
//! `ffi.open`, `ffi.symbol`, `ffi.call` and `ffi.close` are the only way a
//! Redblue program reaches a native shared library, and they are refused unless
//! the run was started with `--allow-ffi`. Unlike the read, write and network
//! capabilities — which are ambient when no sandbox is installed, because that
//! is the authority every existing program already had — `ffi` is **denied by
//! default**: a native call is not something a program has ever been able to do,
//! so there is no compatibility argument for granting it silently.
//!
//! These tests drive the real `rb` binary, because the capability is installed
//! from the CLI flags and the behaviour under test *is* the CLI contract. Every
//! path lives under `target/tmp/` inside the checkout, and every child run has a
//! hard timeout so a hang fails the test instead of the suite.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long any one child `rb` run may take before the test fails loudly.
const RUN_LIMIT: Duration = Duration::from_secs(30);

struct CliRun {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs `rb run <args...>` and answers what it printed.
fn run_rb(args: &[&str]) -> CliRun {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the rb binary should start");

    let mut stdout_pipe = child.stdout.take().expect("stdout should be piped");
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let mut stderr_pipe = child.stderr.take().expect("stderr should be piped");
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });

    let deadline = Instant::now() + RUN_LIMIT;
    let status = loop {
        match child.try_wait().expect("child status should be readable") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("rb run {:?} did not finish within {:?}", args, RUN_LIMIT);
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    CliRun {
        success: status.success(),
        stdout: stdout_reader.join().expect("the reader should not panic"),
        stderr: stderr_reader.join().expect("the reader should not panic"),
    }
}

/// One test's private directory under `target/tmp/ffi164`.
///
/// Created rather than recreated: a test that writes a fixture library and then
/// writes its program would delete the library if every call wiped the
/// directory. Each file is written by name, so a leftover from an interrupted
/// run is overwritten rather than read.
fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/ffi164")
        .join(tag);
    std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// Writes `source` to `<tag>/program.rb` and answers its path.
fn program(tag: &str, source: &str) -> String {
    let file = scratch(tag).join("program.rb");
    std::fs::write(&file, source).expect("the program should be written");
    file.to_string_lossy().into_owned()
}

/// A file that stands in for a shared library.
///
/// The bridge's `ffi.open` checks that the path names a real file before it
/// hands out a library handle, so the happy-path tests need one. It is not a
/// loadable object on purpose: this phase's bridge validates declarations and
/// handles, it does not map code into the process, and a test that needed a
/// compiler to build a `.so` would fail on a machine without one.
fn declared_library(tag: &str) -> String {
    let dir = scratch(tag);
    let _ = std::fs::remove_file(dir.join("libfixture.so"));
    let path = dir.join("libfixture.so");
    std::fs::write(&path, b"\x7fELF not a real shared object").expect("the fixture is written");
    path.to_string_lossy().replace('\\', "\\\\")
}

/// Runs `source` with `flags` ahead of the file and asserts it was refused,
/// answering the message so the caller can say what it named.
#[track_caller]
fn refused(tag: &str, flags: &[&str], source: &str) -> String {
    let file = program(tag, source);
    let mut args: Vec<&str> = flags.to_vec();
    args.push(&file);
    let run = run_rb(&args);
    assert!(
        !run.success,
        "the program should have been refused:\n{source}\n--- stdout\n{}",
        run.stdout
    );
    assert!(
        !run.stderr.contains("panicked at") && !run.stderr.contains("thread '"),
        "the refusal must be a clean error, not a panic:\n{}",
        run.stderr
    );
    run.stderr
}

/// Runs `source` with `flags` ahead of the file and asserts it printed `expected`.
#[track_caller]
fn says(tag: &str, flags: &[&str], source: &str, expected: &str) {
    let file = program(tag, source);
    let mut args: Vec<&str> = flags.to_vec();
    args.push(&file);
    let run = run_rb(&args);
    assert!(
        run.success,
        "the program failed:\n{source}\n--- stderr\n{}",
        run.stderr
    );
    assert_eq!(run.stdout, expected, "--- stderr\n{}", run.stderr);
}

// ==================================================== denied unless asked for

#[test]
fn ffi_without_allow_ffi_is_a_permission_error() {
    let message = refused("denied_open", &[], r#"say ffi.open("libm.so.6")"#);
    assert!(
        message.contains("PermissionError"),
        "a denied ffi call must say it is a permission error:\n{message}"
    );
    assert!(
        message.contains("ffi.open") && message.contains("--allow-ffi"),
        "the refusal must name the call and the flag that would grant it:\n{message}"
    );
}

#[test]
fn edge_allow_read_alone_does_not_grant_ffi() {
    // A sandbox is installed by any capability flag, so `--allow-read` is a run
    // that *has* a sandbox and does not grant `ffi`. The denial must be the
    // same one: a grant of one authority is not a grant of another.
    let message = refused(
        "denied_read_only",
        &["--allow-read"],
        r#"say ffi.open("libm.so.6")"#,
    );
    assert!(
        message.contains("PermissionError") && message.contains("--allow-ffi"),
        "an ffi call under a read-only sandbox must be denied for ffi:\n{message}"
    );
}

#[test]
fn edge_a_denied_ffi_call_with_no_arguments_is_still_a_permission_error() {
    // The capability check must come before argument extraction, so a
    // zero-argument call is denied for the missing grant rather than reported
    // as an arity error.
    for (tag, source) in [
        ("open", "say ffi.open()"),
        ("symbol", "say ffi.symbol()"),
        ("call", "say ffi.call()"),
        ("close", "say ffi.close()"),
    ] {
        let message = refused(&format!("denied_no_args_{tag}"), &[], source);
        assert!(
            message.contains("PermissionError") && message.contains("--allow-ffi"),
            "`{source}` must be denied for the capability before argument checks:\n{message}"
        );
    }
}

#[test]
fn edge_a_denied_ffi_call_is_catchable_and_does_not_abort() {
    // The denial is an ordinary catchable runtime error, not a process abort:
    // a program that reports the refusal itself keeps running.
    says(
        "denied_caught",
        &[],
        r#"set answer to "allowed"
try
    ffi.open("libm.so.6")
catch error problem
    set answer to "denied"
end
say answer"#,
        "denied\n",
    );
}

// ==================================================== the opt-in path

#[test]
fn allow_ffi_opens_and_closes_a_declared_library() {
    let library = declared_library("open_close");
    let file = program(
        "open_close_program",
        &format!(
            r#"set library to ffi.open("{library}")
say library.kind
ffi.close(library)
say "closed""#
        ),
    );
    let run = run_rb(&["--allow-ffi", &file]);
    assert!(run.success, "--- stderr\n{}", run.stderr);
    assert_eq!(run.stdout, "library\nclosed\n");
}

#[test]
fn edge_open_of_a_path_that_does_not_exist_is_refused_cleanly() {
    let message = refused(
        "open_missing",
        &["--allow-ffi"],
        r#"say ffi.open("target/tmp/ffi164/no_such_library_at_all.so")"#,
    );
    assert!(
        message.contains("ffi.open") && message.contains("no_such_library_at_all.so"),
        "opening a path that does not exist must name the call and the path:\n{message}"
    );
}

#[test]
fn edge_open_of_an_empty_path_is_refused_cleanly() {
    let message = refused("open_empty", &["--allow-ffi"], r#"say ffi.open("")"#);
    assert!(
        message.contains("ffi.open") && message.contains("path"),
        "an empty path must be refused by name rather than opened:\n{message}"
    );
}

#[test]
fn edge_open_of_a_directory_path_is_refused_cleanly() {
    // A directory exists and is a valid path, so it is the case that would slip
    // through if `ffi.open` only checked existence instead of `is_file`.
    let directory = scratch("open_directory");
    let message = refused(
        "open_directory_program",
        &["--allow-ffi"],
        &format!(
            r#"say ffi.open("{}")"#,
            directory.to_string_lossy().replace('\\', "\\\\")
        ),
    );
    assert!(
        message.contains("ffi.open") && message.contains("not a regular file"),
        "opening a directory must name the call and the reason:\n{message}"
    );
}

// ==================================================== handles cannot be forged

#[test]
fn edge_a_closed_handle_cannot_be_used_again() {
    let library = declared_library("closed");
    let message = refused(
        "closed_handle",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
ffi.close(library)
say ffi.symbol(library, "getpid")"#
        ),
    );
    assert!(
        message.contains("ffi.symbol") && message.contains("closed"),
        "a closed handle must be refused as closed:\n{message}"
    );
}

#[test]
fn edge_a_symbol_whose_library_was_closed_is_refused() {
    // Closing a library must also close the symbols looked up in it: a symbol
    // handle that outlives its library is the use-after-dlclose path.
    let library = declared_library("closed_symbol");
    let message = refused(
        "closed_symbol",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
ffi.close(library)
say ffi.call(symbol, "int()", [])"#
        ),
    );
    assert!(
        message.contains("ffi.call")
            && message.contains("closed")
            && !message.contains("native invocation stage"),
        "a symbol whose library was closed must be refused as closed, before the \
         native-stage check:\n{message}"
    );
}

#[test]
fn edge_a_symbol_cannot_follow_its_library_into_a_reused_slot() {
    // Closing the library frees its slot, and the next ffi.open reuses it. The
    // old symbol must not start naming the new library through that slot.
    let library = declared_library("reused_owner");
    let message = refused(
        "reused_owner",
        &["--allow-ffi"],
        &format!(
            r#"set first to ffi.open("{library}")
set symbol to ffi.symbol(first, "getpid")
ffi.close(first)
set second to ffi.open("{library}")
say second.kind
say ffi.call(symbol, "int()", [])"#
        ),
    );
    assert!(
        message.contains("ffi.call")
            && message.contains("closed")
            && !message.contains("native invocation stage"),
        "a symbol must not attach to the new handle that reuses its library's slot:\n{message}"
    );
}

#[test]
fn edge_printing_a_handle_is_deterministic_across_runs() {
    // A handle is a record a program can print; it must not carry a process id
    // that makes the same program print different records on every run.
    let library = declared_library("print_handle");
    let file = program(
        "print_handle_program",
        &format!(
            r#"set library to ffi.open("{library}")
say library"#
        ),
    );
    let first = run_rb(&["--allow-ffi", &file]);
    assert!(first.success, "--- stderr\n{}", first.stderr);
    let second = run_rb(&["--allow-ffi", &file]);
    assert!(second.success, "--- stderr\n{}", second.stderr);
    assert_eq!(
        first.stdout, second.stdout,
        "printing a handle must not include a process id"
    );
}

#[test]
fn edge_closing_a_handle_twice_is_refused() {
    let library = declared_library("double_close");
    let message = refused(
        "double_close",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
ffi.close(library)
ffi.close(library)"#
        ),
    );
    assert!(
        message.contains("ffi.close") && message.contains("closed"),
        "a second close must say the handle is already closed:\n{message}"
    );
}

#[test]
fn edge_a_mismatched_handle_kind_is_refused() {
    let library = declared_library("mismatched");
    let message = refused(
        "mismatched",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.symbol(symbol, "another")"#
        ),
    );
    assert!(
        message.contains("ffi.symbol") && message.contains("library handle"),
        "a symbol handle where a library handle is wanted must be refused by kind:\n{message}"
    );
}

#[test]
fn edge_a_forged_handle_record_is_refused() {
    // A handle is a record, and a program can write a record that looks like
    // one. It must not be accepted: the id and the token have to match a handle
    // this process actually handed out.
    let library = declared_library("forged");
    let message = refused(
        "forged",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set forged to {{ffi: "handle", kind: "library", id: 999999, token: "0"}}
say ffi.symbol(forged, "getpid")"#
        ),
    );
    assert!(
        message.contains("ffi.symbol") && message.contains("handle"),
        "a forged handle record must be refused by name:\n{message}"
    );
}

#[test]
fn edge_a_handle_whose_id_was_edited_is_refused() {
    let library = declared_library("edited_id");
    let message = refused(
        "edited_id",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set edited to library
set edited.id to 1
say ffi.symbol(edited, "getpid")"#
        ),
    );
    assert!(
        message.contains("ffi.symbol") && message.contains("handle"),
        "an edited handle id must not name a live handle:\n{message}"
    );
}

#[test]
fn edge_a_non_handle_argument_is_refused_by_type() {
    let library = declared_library("non_handle");
    for (tag, value) in [
        ("nothing", "nothing"),
        ("number", "7"),
        ("text", "\"library\""),
        ("list", "[1]"),
    ] {
        let message = refused(
            &format!("non_handle_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
say ffi.symbol({value}, "getpid")"#
            ),
        );
        assert!(
            message.contains("ffi.symbol") && message.contains("library handle"),
            "`{value}` is not a library handle and must be refused as one:\n{message}"
        );
    }
}

#[test]
fn edge_a_forged_pointer_handle_is_refused_as_a_void_pointer_argument() {
    // A pointer handle is a registry object like any other. A record written
    // by hand that claims to be one must be checked against the registry, not
    // accepted on the strength of its own `kind` field.
    let library = declared_library("forged_pointer");
    let message = refused(
        "forged_pointer",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
set forged to {{ffi: "handle", kind: "pointer", id: 999999, token: "0"}}
say ffi.call(symbol, "int(void*)", [forged])"#
        ),
    );
    assert!(
        message.contains("ffi.call")
            && message.contains("handle")
            && !message.contains("native invocation stage"),
        "a forged pointer handle must be refused by the registry, not accepted as a void*:\n{message}"
    );
}

#[test]
fn edge_closing_a_forged_pointer_handle_is_refused() {
    // `ffi.close` refuses a pointer handle before it touches the registry: a
    // pointer is released by the call that owns it. A forged record claiming to
    // be one must get the same clean refusal, not a registry lookup or a panic.
    let message = refused(
        "close_forged_pointer",
        &["--allow-ffi"],
        r#"set forged to {ffi: "handle", kind: "pointer", id: 999999, token: "0"}
say ffi.close(forged)"#,
    );
    assert!(
        message.contains("ffi.close") && message.contains("pointer"),
        "closing a pointer handle must be refused by name:\n{message}"
    );
}

#[test]
fn edge_a_library_handle_relabelled_pointer_is_refused_as_a_void_pointer() {
    let library = declared_library("relabelled_pointer");
    let message = refused(
        "relabelled_pointer",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
set edited to library
set edited.kind to "pointer"
say ffi.call(symbol, "int(void*)", [edited])"#
        ),
    );
    assert!(
        message.contains("ffi.call")
            && message.contains("handle")
            && !message.contains("native invocation stage"),
        "a library handle whose kind was edited to pointer must still be refused:\n{message}"
    );
}

#[test]
fn edge_nothing_is_accepted_as_a_null_void_pointer() {
    let library = declared_library("null_pointer");
    let message = refused(
        "null_pointer",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "int(void*)", [nothing])"#
        ),
    );
    assert!(
        message.contains("ffi.call") && message.contains("native invocation stage"),
        "nothing is the null void* and must pass argument validation to the native-stage refusal:\n{message}"
    );
}

#[test]
fn edge_a_number_outside_the_f32_range_is_refused() {
    let library = declared_library("f32_range");
    let message = refused(
        "f32_range_outside",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "cosf")
say ffi.call(symbol, "float(float)", [1e300])"#
        ),
    );
    assert!(
        message.contains("ffi.call") && message.contains("float") && message.contains("f32"),
        "a number outside the f32 range must be refused naming f32:\n{message}"
    );
    assert!(
        !message.contains("native invocation stage"),
        "the f32 range check must refuse before the native-stage error:\n{message}"
    );
    let in_range = refused(
        "f32_range_inside",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "cosf")
say ffi.call(symbol, "float(float)", [3.5])"#
        ),
    );
    assert!(
        in_range.contains("native invocation stage"),
        "a float inside the f32 range must pass validation to the native-stage refusal:\n{in_range}"
    );
}

#[test]
fn edge_allow_ffi_with_a_scoped_read_still_opens_a_library_outside_it() {
    // `--allow-ffi` is the whole authority for the bridge, including the one
    // filesystem question `ffi.open` asks (is the path a regular file?). A
    // scoped `--allow-read` does not restrict it, and it does not grant reading
    // the file's contents either.
    let library = declared_library("scoped_read_ffi");
    let other = scratch("scoped_read_other");
    let flags = [
        "--allow-ffi".to_string(),
        format!("--allow-read={}", other.to_string_lossy()),
    ];
    let file = program(
        "scoped_read_ffi_program",
        &format!(
            r#"set library to ffi.open("{library}")
say library.kind
try
    files.read("{library}")
    say "read allowed"
catch error problem
    say "read denied"
end"#
        ),
    );
    let mut args: Vec<&str> = flags.iter().map(String::as_str).collect();
    args.push(&file);
    let run = run_rb(&args);
    assert!(run.success, "--- stderr\n{}", run.stderr);
    assert_eq!(run.stdout, "library\nread denied\n");
}

// ==================================================== the registry is bounded

#[test]
fn edge_the_handle_registry_refuses_past_its_bound() {
    let library = declared_library("registry_bound");
    let message = refused(
        "registry_bound",
        &["--allow-ffi"],
        &format!(
            r#"set i to 0
while i is less than 1025
    set handle to ffi.open("{library}")
    set i to i + 1
end
say "opened""#
        ),
    );
    assert!(
        message.contains("ffi.open") && message.contains("live handles"),
        "opening past the registry bound must be a clean refusal naming the call and the bound:\n{message}"
    );
}

#[test]
fn edge_closing_a_handle_makes_room_for_another() {
    let library = declared_library("registry_reuse");
    let file = program(
        "registry_reuse_program",
        &format!(
            r#"set i to 0
while i is less than 2000
    set handle to ffi.open("{library}")
    ffi.close(handle)
    set i to i + 1
end
say "reused""#
        ),
    );
    let run = run_rb(&["--allow-ffi", &file]);
    assert!(run.success, "--- stderr\n{}", run.stderr);
    assert_eq!(run.stdout, "reused\n");
}

#[test]
fn edge_closing_a_library_reclaims_the_slots_of_its_symbols() {
    // open → symbol → close(library) is the order the spec example uses. Each
    // cycle must release both the library's slot and its symbol's slot, or a
    // program that follows the example in a loop fills the registry with
    // handles it has already closed and can never free.
    let library = declared_library("registry_symbol_reuse");
    let file = program(
        "registry_symbol_reuse_program",
        &format!(
            r#"set i to 0
while i is less than 2000
    set library to ffi.open("{library}")
    set symbol to ffi.symbol(library, "getpid")
    ffi.close(library)
    set i to i + 1
end
say "reclaimed""#
        ),
    );
    let run = run_rb(&["--allow-ffi", &file]);
    assert!(run.success, "--- stderr\n{}", run.stderr);
    assert_eq!(run.stdout, "reclaimed\n");
}

#[test]
fn edge_closing_a_symbol_after_its_library_is_refused_as_closed() {
    // Closing the library closes its symbols too, so the symbol's own close is
    // a second close rather than a silent success.
    let library = declared_library("registry_symbol_double_close");
    let message = refused(
        "registry_symbol_double_close",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
ffi.close(library)
ffi.close(symbol)"#
        ),
    );
    assert!(
        message.contains("ffi.close") && message.contains("closed"),
        "a symbol closed with its library must already be closed:\n{message}"
    );
}

// ==================================================== signatures are checked

#[test]
fn edge_a_malformed_signature_is_refused_without_a_panic() {
    let library = declared_library("bad_signature");
    let cases = [
        ("empty", ""),
        ("no_parens", "int"),
        ("unclosed", "int(int"),
        ("trailing_junk", "int(int) x"),
        ("empty_parameter", "int(int, )"),
        ("unknown_type", "integer(int)"),
        ("void_parameter", "int(void)"),
        ("double_pointer", "int(char**)"),
        ("leading_comma", "int(, int)"),
        ("nested", "int(int(int))"),
    ];
    for (tag, signature) in cases {
        let message = refused(
            &format!("bad_signature_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "{signature}", [])"#
            ),
        );
        assert!(
            message.contains("ffi.call") && message.contains("signature"),
            "`{signature}` must be refused by ffi.call, naming the signature:\n{message}"
        );
    }
}

#[test]
fn edge_an_argument_that_does_not_fit_the_signature_is_refused() {
    let library = declared_library("bad_argument");
    let cases = [
        ("arity", "int(int)", "[1, 2]"),
        ("fraction_for_int", "int(int)", "[1.5]"),
        ("text_for_int", "int(int)", "[\"1\"]"),
        ("number_for_char_pointer", "int(char*)", "[1]"),
        ("yesno_for_double", "double(double)", "[yes]"),
        ("list_for_void_pointer", "int(void*)", "[[1]]"),
        ("too_large_for_int", "int(int)", "[2147483648]"),
        ("nothing_for_int", "int(int)", "[nothing]"),
    ];
    for (tag, signature, arguments) in cases {
        let message = refused(
            &format!("bad_argument_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "{signature}", {arguments})"#
            ),
        );
        assert!(
            message.contains("ffi.call"),
            "`{signature}` with {arguments} must be refused by ffi.call:\n{message}"
        );
    }
}

#[test]
fn edge_a_valid_signature_names_the_unimplemented_native_stage() {
    // The bridge validates a declaration; it does not yet marshal a call into
    // the shared library. That has to be a clean refusal that says so, not a
    // fabricated answer and not a panic.
    let library = declared_library("valid_signature");
    let message = refused(
        "valid_signature",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "int()", [])"#
        ),
    );
    assert!(
        message.contains("ffi.call") && message.contains("native"),
        "a valid declaration must be refused by naming the missing native stage:\n{message}"
    );
}

#[test]
fn edge_a_long_argument_is_accepted_at_two_to_the_fifty_third_and_refused_above_it() {
    // `Value::Number` is an f64, so 2^53 is the largest integer a `long` can
    // carry exactly: 9007199254740992 is in range and must pass the argument
    // check and reach the missing native stage, while 2^54 (and 2^53 + 2, the
    // nearest representable step above the bound) must be refused by the long
    // rule itself naming 2^53.
    let library = declared_library("long_range");
    let accepted = refused(
        "long_range_exact",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "long(long)", [9007199254740992])"#
        ),
    );
    assert!(
        accepted.contains("native") && !accepted.contains("2^53"),
        "a long of exactly 2^53 is in range and must reach the missing native stage:\n{accepted}"
    );

    for (tag, argument) in [
        ("two_to_the_fifty_fourth", "18014398509481984"),
        ("negative_two_to_the_fifty_fourth", "-18014398509481984"),
        ("just_above_the_bound", "9007199254740994"),
    ] {
        let message = refused(
            &format!("long_range_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "long(long)", [{argument}])"#
            ),
        );
        assert!(
            message.contains("2^53") && message.contains("long") && message.contains("ffi.call"),
            "{argument} is beyond the long range and must be refused naming 2^53:\n{message}"
        );
    }

    let fraction = refused(
        "long_range_fraction",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "long(long)", [1.5])"#
        ),
    );
    assert!(
        fraction.contains("whole number"),
        "a fraction where a long is wanted must be refused as not whole:\n{fraction}"
    );

    let text = refused(
        "long_range_text",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "long(long)", ["9"])"#
        ),
    );
    assert!(
        text.contains("a long"),
        "text where a long is wanted must be refused by type:\n{text}"
    );
}

#[test]
fn edge_a_bool_argument_accepts_only_yes_or_no() {
    let library = declared_library("bool_argument");
    for (tag, argument) in [("yes", "yes"), ("no", "no")] {
        let accepted = refused(
            &format!("bool_argument_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "bool(bool)", [{argument}])"#
            ),
        );
        assert!(
            accepted.contains("native"),
            "{argument} is a bool and must reach the missing native stage:\n{accepted}"
        );
    }
    for (tag, argument) in [("number", "1"), ("text", "\"yes\""), ("nothing", "nothing")] {
        let message = refused(
            &format!("bool_argument_bad_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "bool(bool)", [{argument}])"#
            ),
        );
        assert!(
            message.contains("yes/no") && message.contains("ffi.call"),
            "{argument} is not a bool and must be refused naming yes/no:\n{message}"
        );
    }
}

#[test]
fn edge_text_carrying_a_nul_byte_is_refused_where_a_char_pointer_is_wanted() {
    // A C string ends at the first NUL, so text with a NUL in the middle would
    // be marshalled as a different string than the program wrote. `\u0000` is
    // the escape that puts one in a Redblue text (a raw NUL is a lexer error).
    let library = declared_library("nul_text");
    let accepted = refused(
        "nul_text_plain",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "int(char*)", ["hello"])"#
        ),
    );
    assert!(
        accepted.contains("native"),
        "text without a NUL must reach the missing native stage:\n{accepted}"
    );

    let message = refused(
        "nul_text_embedded",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
set symbol to ffi.symbol(library, "getpid")
say ffi.call(symbol, "int(char*)", ["a\u0000b"])"#
        ),
    );
    assert!(
        message.contains("NUL") && message.contains("char*") && message.contains("ffi.call"),
        "text carrying a NUL must be refused where a char* is wanted:\n{message}"
    );
}

#[test]
fn edge_a_handle_record_rebuilt_from_a_printed_one_still_validates() {
    // The serial is a per-process counter, not a secret: it is printed in the
    // handle record like every other field. A record rebuilt from a handle the
    // program was given carries that live slot's id and token, so the registry
    // accepts it as the same handle; what the registry refuses is an id or
    // token this process never issued.
    let library = declared_library("rebuilt_handle");
    let file = program(
        "rebuilt_handle",
        &format!(
            r#"set library to ffi.open("{library}")
set rebuilt to {{ffi: "handle", kind: "library", id: library.id, token: library.token, path: library.path}}
set symbol to ffi.symbol(rebuilt, "getpid")
say "rebuilt handle accepted""#
        ),
    );
    let run = run_rb(&["--allow-ffi", &file]);
    assert!(run.success, "--- stderr\n{}", run.stderr);
    assert_eq!(run.stdout, "rebuilt handle accepted\n");
}

#[test]
fn edge_a_symbol_name_over_the_length_bound_is_refused() {
    // A 257-byte name is a valid C identifier, so it would pass the identifier
    // rule: the length bound is what has to refuse it.
    let library = declared_library("long_symbol");
    let name = "a".repeat(257);
    let message = refused(
        "long_symbol",
        &["--allow-ffi"],
        &format!(
            r#"set library to ffi.open("{library}")
say ffi.symbol(library, "{name}")"#
        ),
    );
    assert!(
        message.contains("ffi.symbol") && message.contains("257") && message.contains("at most"),
        "a symbol name over the bound must be refused with its length:\n{message}"
    );
}

#[test]
fn edge_a_symbol_name_that_is_not_an_identifier_is_refused() {
    let library = declared_library("bad_symbol");
    for (tag, name) in [
        ("empty", ""),
        ("space", "get pid"),
        ("leading_digit", "1getpid"),
        ("punctuation", "get-pid"),
        ("nul", "get\\0pid"),
    ] {
        let message = refused(
            &format!("bad_symbol_{tag}"),
            &["--allow-ffi"],
            &format!(
                r#"set library to ffi.open("{library}")
say ffi.symbol(library, "{name}")"#
            ),
        );
        assert!(
            message.contains("ffi.symbol"),
            "`{name}` is not a symbol name and must be refused by ffi.symbol:\n{message}"
        );
    }
}

// ==================================================== the flag itself

#[test]
fn edge_allow_ffi_after_the_file_is_refused() {
    // `--allow-ffi` after the path would be handed to the program as an
    // argument, so a user who wrote it there would believe the grant was made.
    let file = program("flag_after_file", r#"say "ran""#);
    let run = run_rb(&[&file, "--allow-ffi"]);
    assert!(
        !run.success,
        "a capability flag after the file must be refused: {}",
        run.stdout
    );
    assert!(
        run.stderr.contains("--allow-ffi"),
        "the refusal must name the flag:\n{}",
        run.stderr
    );
}

#[test]
fn edge_allow_ffi_with_a_path_is_refused() {
    let file = program("flag_with_path", r#"say "ran""#);
    let run = run_rb(&["--allow-ffi=libm.so.6", &file]);
    assert!(
        !run.success,
        "ffi is not a scoped capability, so `--allow-ffi=<path>` must be refused: {}",
        run.stdout
    );
    assert!(
        run.stderr.contains("--allow-ffi"),
        "the refusal must name the flag:\n{}",
        run.stderr
    );
}
