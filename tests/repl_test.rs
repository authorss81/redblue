//! End-to-end tests for the REPL: `rb` with no arguments, driven over a pipe.
//!
//! The REPL is the one surface a user touches first and the one with no
//! coverage at all — every claim about it was previously made by reading
//! `src/repl/mod.rs` rather than by running it. These tests pipe a session into
//! the real binary and assert on what it printed and on how it exited.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long a session may take before it counts as hung.
///
/// This is a liveness bound, not a performance assertion: nothing here claims a
/// session is *fast*, only that it *finishes*. The pre-fix REPL spins forever on
/// EOF printing prompts, so without a bound a regression would be an unkillable
/// test rather than a failing one.
const SESSION_LIMIT: Duration = Duration::from_secs(20);

/// What one piped REPL session produced.
struct Session {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Session {
    /// Asserts the session exited cleanly, quoting both streams.
    fn assert_exited_ok(&self) -> &Self {
        assert_eq!(
            self.code,
            Some(0),
            "the REPL should exit 0\nstdout:\n{}\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
        self
    }

    fn assert_stdout_contains(&self, needle: &str) -> &Self {
        assert!(
            self.stdout.contains(needle),
            "stdout should contain {:?}\n--- actual ---\n{}",
            needle,
            self.stdout
        );
        self
    }

    fn assert_stdout_lacks(&self, needle: &str) -> &Self {
        assert!(
            !self.stdout.contains(needle),
            "stdout should not contain {:?}\n--- actual ---\n{}",
            needle,
            self.stdout
        );
        self
    }

    /// How many times `needle` appears, for the assertions that are about *how
    /// often* a session says something rather than whether it says it at all.
    fn count_stdout(&self, needle: &str) -> usize {
        self.stdout.matches(needle).count()
    }
}

/// Pipes `input` into `rb` with no arguments and collects the session.
///
/// stdin is closed as soon as `input` is written, so the REPL sees EOF exactly
/// as it would from Ctrl-D at a terminal. Reading stdout on its own thread means
/// a child that fills the pipe buffer cannot deadlock the test while the parent
/// waits for it to exit.
fn session(input: &str) -> Session {
    session_with_env(input, &[])
}

/// The same session, with `env` set on the child and the two variables that
/// decide whether colour is on cleared first.
///
/// The environment is process-global, so this sets them on the child rather than
/// on the test process: a test that exported `REDBLUE_COLOR` for itself would
/// race every sibling in the binary. Clearing `NO_COLOR` is the other half — it
/// is inherited, it is set by whatever launched `cargo`, and a session under
/// test must not depend on that.
fn session_with_env(input: &str, env: &[(&str, &str)]) -> Session {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rb"));
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("NO_COLOR")
        .env_remove("REDBLUE_COLOR");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().expect("the rb binary should start");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let payload = input.to_string();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(payload.as_bytes());
        drop(stdin);
    });

    let mut stdout = child.stdout.take().expect("stdout should be piped");
    let reader = thread::spawn(move || read_all(&mut stdout));
    let mut stderr = child.stderr.take().expect("stderr should be piped");
    let errors = thread::spawn(move || read_all(&mut stderr));

    let deadline = Instant::now() + SESSION_LIMIT;
    let status = loop {
        match child.try_wait().expect("child status should be readable") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                writer.join().ok();
                let _ = reader.join();
                panic!(
                    "the REPL did not exit within {:?} of its input closing: it \
                     hangs instead of terminating on EOF.\ninput:\n{}",
                    SESSION_LIMIT, input
                );
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };

    writer.join().expect("the writer thread should not panic");
    let stdout = reader.join().expect("the reader thread should not panic");
    let stderr = errors.join().expect("the stderr thread should not panic");

    Session {
        code: status.code(),
        stdout,
        stderr,
    }
}

/// Drains a pipe on its own thread: a child writing more than the pipe buffer
/// holds would otherwise block forever waiting for a reader.
fn read_all(pipe: &mut impl Read) -> String {
    let mut buf = Vec::new();
    let _ = pipe.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Where `.rb` files under test are written, inside the project checkout.
fn scratch_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl");
    std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

fn scratch_file(name: &str, source: &str) -> PathBuf {
    let path = scratch_path(name, "rb");
    std::fs::write(&path, source).expect("the program should be writable");
    path
}

/// A path for a file that is not a program — a saved session, mostly — created
/// empty so it exists before a session is asked to save over it.
fn scratch_path(name: &str, extension: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = scratch_dir().join(format!(
        "{}-{}-{}.{}",
        name,
        std::process::id(),
        serial,
        extension
    ));
    std::fs::write(&path, "").expect("the file should be creatable");
    path
}

/// `.reload` re-runs the file the last `:load` ran, so a session iterating on a
/// file does not have to retype the path. Before this, `.reload` was the unknown
/// word `reload` and the file ran once.
#[test]
fn reload_reruns_the_last_loaded_file_and_reproduces_its_output() {
    let program = scratch_file("reload", "say \"RELOADED\"\n");

    let s = session(&format!(":load {}\n.reload\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("RELOADED"),
        2,
        "the file's output should appear once for :load and once for .reload\n--- actual ---\n{}",
        s.stdout
    );
    s.assert_stdout_lacks("Unknown command 'reload'");
}

/// The other half of what `.reload` remembers: a file the last `:run` named is
/// run again in a VM of its own, not loaded into the session. Reloading it as a
/// `:load` would quietly change where its bindings land.
#[test]
fn reload_reruns_the_last_run_file_and_reproduces_its_output() {
    let program = scratch_file("reload-run", "say \"RAN AGAIN\"\n");

    let s = session(&format!(":run {}\n.reload\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("RAN AGAIN"),
        2,
        "the file's output should appear once for :run and once for .reload\n--- actual ---\n{}",
        s.stdout
    );
    assert_eq!(
        s.count_stdout("executed successfully"),
        2,
        ":run and .reload are both runs of the file\n--- actual ---\n{}",
        s.stdout
    );
}

/// `.reload` before any file has been named has nothing to run, and says so by
/// naming the command that gives it one instead of panicking on absent state.
#[test]
fn edge_reload_with_no_file_loaded_names_load() {
    let s = session(".reload\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("nothing to reload")
        .assert_stdout_contains(":load")
        .assert_stdout_lacks("panicked");
}

/// The file `.reload` remembers can be gone by the time it is asked for. That is
/// an I/O failure with a path in it, not a panic and not a reload of nothing.
#[test]
fn edge_reload_after_the_file_was_deleted_names_its_path() {
    let program = scratch_file("reload-deleted", "say \"placeholder\"\n");
    let path = program.display().to_string().replace('\\', "\\\\");
    std::fs::write(&program, format!("files.delete(\"{path}\")\n"))
        .expect("the self-deleting program should be writable");

    let s = session(&format!(":load {}\n.reload\n:quit\n", program.display()));

    s.assert_exited_ok()
        .assert_stdout_contains("Could not load file:")
        .assert_stdout_contains(&program.display().to_string())
        .assert_stdout_lacks("panicked");
}

/// `.format` at a fresh prompt has no block to format and does nothing. The line
/// after it still runs, which is what makes it a no-op rather than a crash.
#[test]
fn edge_format_with_an_empty_buffer_is_a_no_op() {
    let s = session(".format\n2 + 3\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("= 5")
        .assert_stdout_lacks("Error")
        .assert_stdout_lacks("Usage: :format");
}

/// The toggle formats a line when it can read it, and leaves it alone when it
/// cannot. The second half is the one that matters: a formatter error must not
/// turn a malformed program into a silently accepted one.
#[test]
fn edge_format_toggle_leaves_a_line_the_formatter_rejects_to_fail() {
    let s = session(".format on\nsay \"unclosed\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Format on entry: on.")
        .assert_stdout_contains("Error")
        .assert_stdout_lacks("= ");
}

/// A `.format` argument that is neither `on` nor `off` is a mistake, so it is
/// reported as one and does not silently change how the next line runs.
#[test]
fn edge_format_with_an_invalid_argument_is_refused_and_the_session_goes_on() {
    let s = session(".format sideways\n2 + 3\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Error: :format takes 'on' or 'off', not 'sideways'.")
        .assert_stdout_contains("= 5")
        .assert_stdout_lacks("Format on entry:");
}

/// A bare `.timing` reports the preference the session is carrying rather than
/// changing it. Both states are asserted through the printed answer, and the
/// round-trip proves the report follows the toggle: `on`, bare → `on`; `off`,
/// bare → `off`.
#[test]
fn timing_reports_the_current_state_and_round_trips_on_and_off() {
    let s = session(".timing\n.timing on\n.timing\n.timing off\n.timing\n:quit\n");

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("Inline timing: off."),
        3,
        "the fresh session reports off, and the bare .timing after .timing off reports it again\n--- actual ---\n{}",
        s.stdout
    );
    assert_eq!(
        s.count_stdout("Inline timing: on."),
        2,
        ".timing on sets it, and the bare .timing after it reports on\n--- actual ---\n{}",
        s.stdout
    );
}

#[test]
fn repl_runs_commands_and_quits() {
    let s = session(":help\n:vars\n:funcs\n:history\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Redblue REPL Commands:")
        .assert_stdout_contains(":history")
        .assert_stdout_contains("No variables defined.")
        .assert_stdout_contains("No functions defined.")
        .assert_stdout_contains("     1  :help")
        .assert_stdout_contains("     4  :history")
        .assert_stdout_contains("Goodbye!");
}

#[test]
fn repl_shows_the_result_of_an_expression_under_vars() {
    let s = session("2 + 3\n:vars\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("= 5")
        .assert_stdout_contains("  _ = 5");
}

/// `:last` prints the same `= value` line a value-producing line prints, for
/// the value `$_` resolves to. This reads what the dispatch arm actually emits:
/// a stale value, a different value, or no line at all fails here.
#[test]
fn last_command_prints_the_same_value_as_the_name() {
    let s = session("2 + 3\n7 * 6\n:last\n:quit\n");

    s.assert_exited_ok();
    let emitted: Vec<&str> = s
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix(">>> "))
        .filter(|line| line.starts_with("= "))
        .collect();
    assert_eq!(
        emitted,
        ["= 5", "= 42", "= 42"],
        "the final line is the value the previous line left, not a stale one"
    );
}

#[test]
fn repl_runs_a_multiline_block() {
    let s = session("if 1 is greater than 0 then\n    say \"yes\"\nend\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("yes")
        .assert_stdout_lacks("Error");
}

#[test]
fn repl_reports_an_uncaught_error_and_stays_alive() {
    let s = session("1 / 0\nsay \"alive\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Division by zero")
        .assert_stdout_contains("alive");
}

/// A failure typed at the prompt is drawn the way `rb run` draws it: the line
/// that failed, quoted back, with the offending token underlined.
///
/// The end-to-end half of what `render_error` does. A session that described
/// the failure without drawing it left the reader to work out which part of
/// what they had just typed was the part that was wrong.
#[test]
fn a_failure_at_the_prompt_shows_the_line_that_failed() {
    let s = session("say nosuchvar\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Unknown variable 'nosuchvar'")
        .assert_stdout_contains("1 | say nosuchvar")
        .assert_stdout_contains("  |     ^^^^^^^^^");
}

#[test]
fn repl_runs_a_program_that_catches_its_own_error() {
    let program = scratch_file(
        "caught",
        "set caught to no\n\
         try\n\
         \x20   set past_end to [1, 2, 3][999]\n\
         catch error\n\
         \x20   set caught to yes\n\
         end\n\
         if caught is yes then\n\
         \x20   say \"caught is yes\"\n\
         end\n",
    );
    let s = session(&format!(":run {}\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok()
        .assert_stdout_contains("caught is yes")
        .assert_stdout_contains("executed successfully");
}

#[test]
fn edge_first_line_syntax_error_keeps_the_repl_alive() {
    let s = session("say \"unclosed\nsay \"still here\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Error")
        .assert_stdout_contains("still here")
        .assert_stdout_contains("Goodbye!");
}

/// A block the user never closed is reported rather than dropped on the floor at
/// EOF. Discarding the buffer made an unfinished block indistinguishable from a
/// finished one: the session printed `Goodbye!` either way.
///
/// The body's own value is what says it never ran: the report quotes the buffered
/// line back, but `111 * 111` was never evaluated, so its result never appears.
/// The product avoids collision with the version number printed in the banner.
#[test]
fn edge_unterminated_block_then_eof_terminates_saying_what_it_never_ran() {
    let s = session("repeat 3 times\n    say 111 * 111\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Goodbye!")
        .assert_stdout_contains("incomplete block")
        .assert_stdout_contains("never closed with 'end'")
        .assert_stdout_lacks("12321");
}

/// The block openers the old last-word heuristic missed, each of which used to be
/// run half-written and reported as a parse error. Every body prints its own
/// marker, so the table asserts the body ran rather than that the session merely
/// survived.
#[test]
fn repl_runs_a_block_the_last_word_heuristic_missed() {
    let cases: Vec<(&str, &str, &str)> = vec![
        (
            "repeat 3 times",
            "repeat 3 times\n    say \"REPEATED\"\nend\n",
            "REPEATED",
        ),
        (
            "for each i from 1 to 3",
            "for each i from 1 to 3\n    say \"TICKED\"\nend\n",
            "TICKED",
        ),
        (
            "unless",
            "unless 1 is nothing then\n    say \"KEPT\"\nend\n",
            "KEPT",
        ),
        (
            "try",
            "try\n    say \"TRIED\"\ncatch e\n    say \"CAUGHT\"\nend\n",
            "TRIED",
        ),
        (
            "while",
            "while 1 is less than 0\n    say \"NEVER\"\nend\nsay \"AFTER WHILE\"\n",
            "AFTER WHILE",
        ),
    ];

    for (name, input, marker) in cases {
        let s = session(&format!("{}:quit\n", input));

        s.assert_exited_ok();
        assert!(
            !s.stdout.contains("Error"),
            "{} should run without error:\n{}",
            name,
            s.stdout
        );
        if !marker.is_empty() {
            s.assert_stdout_contains(marker);
        }
    }
}

/// `to greet(name)` is a block opener the last-word heuristic missed, and calling
/// it is the next line — which is a name the analyzer used to refuse to resolve
/// there, because each line was analyzed against an empty scope.
#[test]
fn edge_a_to_declaration_is_read_as_a_block_and_callable_afterwards() {
    let s = session("to greet(name)\n    say \"HI \" + name\nend\ngreet(\"World\")\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("HI World")
        .assert_stdout_lacks("Unknown variable");
}

/// A `to` binds into a local scope, not into the globals, so scanning the globals
/// alone never offered a function the session had just defined.
#[test]
fn edge_a_stray_end_does_not_swallow_the_rest_of_the_session() {
    let s = session("say \"before\"\nend\nsay \"after\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("before")
        .assert_stdout_contains("after")
        .assert_stdout_contains("Goodbye!");
}

/// `:load` promises "Load and run a file", so it runs the file. It used to read
/// it and print its size, leaving the session holding none of what it declared.
#[test]
fn repl_load_runs_the_file_rather_than_only_measuring_it() {
    let program = scratch_file("load-runs", "say \"LOADED AND RAN\"\n");
    let s = session(&format!(":load {}\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok()
        .assert_stdout_contains("LOADED AND RAN")
        .assert_stdout_lacks("Error");
}

/// A command's argument is every word after it: a path with a space in it is the
/// whole remainder, not the first word of it.
#[test]
fn edge_a_command_argument_with_a_space_in_it_is_not_truncated() {
    let dir = scratch_dir().join("with a space");
    std::fs::create_dir_all(&dir).expect("the directory should be creatable");
    let program = dir.join("prog.rb");
    std::fs::write(&program, "say \"SPACED PATH\"\n").expect("the file should be writable");

    let s = session(&format!(":load {}\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok()
        .assert_stdout_contains("SPACED PATH")
        .assert_stdout_lacks("No such file");
}

/// The same file, quoted — which is the form TAB offers for a name holding a
/// space, so offering it and not being able to load it would be a completer that
/// lies.
#[test]
fn edge_a_quoted_path_with_a_space_in_it_is_the_file_it_names() {
    let dir = scratch_dir().join("quoted with a space");
    std::fs::create_dir_all(&dir).expect("the directory should be creatable");
    let program = dir.join("my file.rb");
    std::fs::write(&program, "say \"QUOTED PATH\"\n").expect("the file should be writable");

    let s = session(&format!(":load \"{}\"\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok()
        .assert_stdout_contains("QUOTED PATH")
        .assert_stdout_lacks("No such file");
}

/// `:vars` prints a listing, and a listing whose order changes from one session
/// to the next cannot be read. `variables` is a `HashMap`, so it is sorted.
#[test]
fn edge_vars_lists_the_session_bindings() {
    let s = session("2 + 3\n:vars\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Variables:")
        .assert_stdout_contains("  _ = 5");
}

#[test]
fn edge_load_of_a_missing_path_reports_the_failure() {
    let missing = scratch_dir().join("definitely-not-here-9f3a.rb");
    assert!(
        !missing.exists(),
        "the path under test must not exist before the test runs"
    );
    let s = session(&format!(":load {}\n:quit\n", missing.display()));

    s.assert_exited_ok()
        .assert_stdout_contains("Could not load file:")
        // The OS half of the message differs by platform ("No such file ..."
        // vs "The system cannot find ..."), but both carry the os-error tag.
        // Assert that tag, not Unix phrasing.
        .assert_stdout_contains("(os error");
}

/// A command given no argument is reported as missing one, not as an unknown
/// command, and never runs against an empty path.
#[test]
fn edge_command_missing_its_argument_is_reported_not_guessed() {
    let s = session(":load\n:inspect\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :load")
        .assert_stdout_contains("Usage: :inspect")
        .assert_stdout_lacks("Unknown command 'load");
}

/// A command word that does not exist is reported by name, and the session
/// carries on rather than treating it as source.
#[test]
fn edge_unknown_command_is_named_and_the_session_survives() {
    let s = session(":bogus\nsay \"still here\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Unknown command 'bogus'")
        .assert_stdout_contains("still here");
}

/// A REPL carries state from one line to the next, and this could not be asserted
/// end to end before: each line was analyzed against an empty scope, so the second
/// line of `set x to 41` / `set y to x + 1` / `say y` was rejected with
/// `Unknown variable 'x'`. Every other test here avoided a cross-line read.
#[test]
fn repl_carries_a_binding_from_one_line_to_the_next() {
    let s = session("set x to 41\nset y to x + 1\nsay y\n:vars\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("42")
        .assert_stdout_contains("  x = 41")
        .assert_stdout_contains("  y = 42")
        .assert_stdout_lacks("Unknown variable");
}

/// `:vars` is a listing of the session's bindings, and the `set`s above are what
/// it has to show. It read only the REPL's own map, which held `_` and nothing
/// else, so a session that had bound a dozen names listed one.
#[test]
fn edge_vars_lists_the_names_the_session_bound_not_only_the_last_result() {
    let s = session("set alpha to 1\nset beta to 2\n2 + 3\n:vars\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Variables:")
        .assert_stdout_contains("  alpha = 1")
        .assert_stdout_contains("  beta = 2")
        .assert_stdout_contains("  _ = 5");
}

/// `:funcs` names the functions the session declared. It used to print "User-
/// defined functions are stored in the VM" — which named none — and the test that
/// ran `:funcs` asserted that sentence, so a missing listing could not fail.
#[test]
fn edge_funcs_names_the_function_the_session_declared() {
    let s = session("to shout(word)\n    say word\nend\n:funcs\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Functions:")
        .assert_stdout_contains("  shout")
        .assert_stdout_lacks("User-defined functions are stored in the VM.");
}

/// `:inspect` asks the session, not the REPL's own map. `set`, `to` and `import`
/// all bind in the VM, so `:inspect <session-name>` answered "Variable not found"
/// for every name the session had actually bound.
#[test]
fn edge_inspect_reports_a_value_the_session_bound() {
    let s = session("set counter to 7\n:inspect counter\n:inspect nosuchname\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("counter: 7")
        .assert_stdout_contains("Variable 'nosuchname' not found.");
}

/// `:inspect` names the type of the value in Redblue's own words — the name
/// `type_of` reports and a `Runtime` error quotes. It used to print
/// `std::any::type_name_of_val`, the *Rust* type of every value the VM holds, so
/// the second line read `Type: "redblue::value::Value"` for a number and for a
/// text and for a function alike and told the user nothing about any of them.
#[test]
fn edge_inspect_reports_the_redblue_type_of_what_it_found() {
    let s = session(
        "set counter to 7\nset words to [\"a\"]\n:inspect counter\n:inspect words\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("counter: 7\nType: number")
        .assert_stdout_contains("Type: list")
        .assert_stdout_lacks("redblue::value::Value");
}

/// A module's members are published in the VM under the internal
/// `MathUtils_circle_area` name a call through the module resolves to. That name
/// is how the VM reaches the function, not a name the program wrote: `:vars`,
/// `:funcs` and the analyzer's seed are all built from `Vm::user_names`, so
/// before it filtered them out a session that had imported one module listed a
/// dozen names no line of Redblue can call or read.
#[test]
fn edge_an_imported_modules_members_are_not_listed_as_session_names() {
    let s = session("import MathUtils\nMathUtils.circle_area(2)\n:vars\n:funcs\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("12.56636")
        .assert_stdout_contains("  TAU = 6.28318")
        .assert_stdout_contains("  MathUtils = nothing")
        .assert_stdout_lacks("MathUtils_circle_area");
}

/// `:reset` leaves the session at a prompt. It used to replace the VM and clear
/// the last result and nothing else, so a block the user had opened and not
/// closed was still buffered: the line after the reset joined it and nothing ran
/// until an `end` that nobody was going to type arrived.
#[test]
fn edge_reset_after_an_unfinished_block_returns_the_session_to_a_prompt() {
    let s = session("repeat 3 times\n:reset\nsay \"AFTER RESET\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("REPL state reset.")
        .assert_stdout_contains("AFTER RESET");
}

/// A command word carries one sigil. Every leading sigil used to be stripped, so
/// `::quit` ended the session: a doubled sigil was enough to quit, load or clear
/// a session nobody asked it to.
#[test]
fn edge_a_doubled_sigil_is_a_mistyped_command_and_not_the_command() {
    let s = session("::quit\n...vars\nsay \"STILL HERE\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Unknown command ':quit'")
        .assert_stdout_contains("Unknown command '..vars'")
        .assert_stdout_contains("STILL HERE");
}

/// A command, in the help, from the parser: `:help` lists every command under
/// `:` and says the other sigil is the same word, because `.quit` has been
/// accepted since the command table was introduced and `:help` could not mention
/// it.
#[test]
fn edge_help_says_the_second_sigil_reaches_the_same_commands() {
    let s = session(":help\n.quit\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Every command also answers to '.' in place of ':'");
}

/// A path is a path, not a list of words joined by one space. A file whose
/// directory name holds two consecutive spaces was named by neither.
#[test]
fn edge_a_command_argument_with_consecutive_spaces_is_not_collapsed() {
    let dir = scratch_dir().join("two  spaces");
    std::fs::create_dir_all(&dir).expect("the directory should be creatable");
    let program = dir.join("prog.rb");
    std::fs::write(&program, "say \"DOUBLE SPACE\"\n").expect("the file should be writable");

    let s = session(&format!(":load {}\n:quit\n", program.display()));
    let _ = std::fs::remove_file(&program);

    s.assert_exited_ok()
        .assert_stdout_contains("DOUBLE SPACE")
        .assert_stdout_lacks("No such file");
}

/// `:save` and `:restore` are two halves of one command between them. Nothing in
/// the REPL read the file back, so a saved session could not be loaded and the
/// round trip existed only between two histories in a unit test.
#[test]
fn edge_save_then_restore_brings_the_session_back_in_a_second_session() {
    let saved = scratch_path("saved-session", "txt");
    let first = session(&format!(
        "set remembered to 5\nsay \"REMEMBERED\"\n:save {}\n:quit\n",
        saved.display()
    ));
    first
        .assert_exited_ok()
        .assert_stdout_contains("Session saved to");

    let contents = std::fs::read_to_string(&saved).expect("the session file should be readable");
    let second = session(&format!(
        ":restore {}\nsay remembered\n:vars\n:history\n:quit\n",
        saved.display()
    ));
    let _ = std::fs::remove_file(&saved);

    // The saved session is every line it read, and `:save` is one of them: the
    // read loop records a line before it dispatches it, so the file holds the
    // command that wrote it too.
    second
        .assert_exited_ok()
        .assert_stdout_contains("Restored 3 line(s)")
        .assert_stdout_contains("     1  set remembered to 5")
        .assert_stdout_contains("     2  say \"REMEMBERED\"");
    // And the lines are run, not only listed: a restore that filled the history
    // left `say remembered` an `Unknown variable` on the next line, because the
    // binding the saved line made was not part of what `:restore` brought back.
    second
        .assert_stdout_contains("  remembered = 5")
        .assert_stdout_lacks("Unknown variable");
    assert_eq!(
        contents.lines().count(),
        3,
        "every line of the session was written to the file:\n{}",
        contents
    );
}

/// A restore of a file that is not there is reported, and the session that asked
/// for it keeps its own history.
#[test]
fn edge_restore_of_a_missing_path_reports_the_failure() {
    let missing = scratch_path("never-saved", "txt");
    std::fs::remove_file(&missing).expect("the scratch file should be removable");
    assert!(
        !missing.exists(),
        "the path under test must not exist before the test runs"
    );

    let s = session(&format!(
        "set kept to 1\n:restore {}\n:history\n:quit\n",
        missing.display()
    ));

    s.assert_exited_ok()
        .assert_stdout_contains("Could not restore session:")
        .assert_stdout_contains("     1  set kept to 1");
}

/// A checkpoint is the whole session, not just the binding map: `.restore`
/// brings back the value a name had and the last result `_` that was showing,
/// and `.sessions` lists it as the current checkpoint.
#[test]
fn checkpoint_restore_brings_back_bindings_and_last_result_end_to_end() {
    let s = session(
        "set x to 1\n\
         40 + 2\n\
         .checkpoint a\n\
         set x to 9\n\
         1 + 1\n\
         .restore a\n\
         say \"x={x}\"\n\
         .sessions\n\
         :quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("Checkpoint 'a' saved.")
        .assert_stdout_contains("Restored checkpoint 'a'.")
        .assert_stdout_contains("= 42")
        .assert_stdout_contains("x=1")
        .assert_stdout_contains("* a");
}

/// `:sessions` prints the labels and the checkpoints as two separated sections
/// when both exist, which is the shape a labelled session with saved state sees.
#[test]
fn edge_sessions_lists_labels_and_checkpoints_as_separate_sections() {
    let s = session(":session alpha\n.checkpoint first\n:sessions\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Session labels:\n  alpha\n\nCheckpoints:\n  * first");
}

/// `:session` with only spaces is a command missing its name, so the user sees
/// the usage line the parser produces and no label is recorded.
#[test]
fn edge_a_session_command_with_no_name_shows_usage_and_labels_nothing() {
    let s = session(":session   \n:sessions\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :session <name>")
        .assert_stdout_contains("No checkpoints in this session.")
        .assert_stdout_lacks("Session labels:");
}

/// An empty undo or redo stack is a named empty, and a session with no
/// checkpoints says so rather than printing a blank table.
#[test]
fn edge_undo_and_redo_and_sessions_with_nothing_to_show_say_so() {
    let s = session(".undo\n.redo\n.sessions\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Nothing to undo.")
        .assert_stdout_contains("Nothing to redo.")
        .assert_stdout_contains("No checkpoints in this session.");
}

/// A change after an undo clears the redo history, and the session states that
/// rather than letting a stale `.redo` replay a state that no longer follows.
#[test]
fn edge_redo_after_a_new_change_reports_that_the_redo_history_was_cleared() {
    let s = session("set x to 1\n.undo\nset y to 2\n.redo\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Redo history cleared by a new change.")
        .assert_stdout_contains("Nothing to redo.");
}

/// The dot spelling of `.restore` is the in-memory checkpoint; the colon
/// spelling is still the saved session file. The two do not fall through into
/// each other, which is what the help text's one sentence promises.
#[test]
fn edge_dot_restore_of_an_unknown_name_is_a_checkpoint_error_not_a_file_error() {
    let s = session(".restore missing\n:restore missing-file\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("no checkpoint named 'missing'")
        .assert_stdout_contains("Could not restore session:")
        .assert_stdout_lacks("Unknown command 'restore'");
}

/// The undo stack is bounded in the running session too, and the drop is
/// stated: a user who walks back past the bound is told which step is gone.
#[test]
fn edge_undo_past_its_bound_drops_the_oldest_step_with_a_notice() {
    let mut input = String::new();
    for index in 0..=50 {
        input.push_str(&format!("set v{} to {}\n", index, index));
    }
    input.push_str(".undo\n:quit\n");

    let s = session(&input);

    s.assert_exited_ok()
        .assert_stdout_contains("Undo history is full (50 steps); the oldest step was dropped.")
        .assert_stdout_contains("Undid one change.");
}

/// A block whose `end` never arrives is a pipe that will never close. The buffer
/// grew without limit, so the process grew until it was killed; past the limit the
/// session drops the block, says so, and goes back to reading lines.
#[test]
fn edge_a_piped_block_that_never_closes_does_not_grow_without_limit() {
    let mut input = String::from("repeat 3 times\n");
    for index in 0..600 {
        input.push_str(&format!("    say \"LINE {}\"\n", index));
    }
    input.push_str("say \"AFTER THE BLOCK\"\n:quit\n");

    let s = session(&input);

    s.assert_exited_ok()
        .assert_stdout_contains("a session holds at most")
        .assert_stdout_contains("AFTER THE BLOCK")
        .assert_stdout_contains("Goodbye!");
    assert!(
        s.stdout.len() < 64 * 1024,
        "the abandoned block was not echoed back in full: {} bytes",
        s.stdout.len()
    );
}

/// The report of an unclosed block quotes the lines back so the user can see what
/// never ran, and counts what it did not quote rather than printing it all.
#[test]
fn edge_the_report_of_an_unclosed_block_counts_the_lines_it_did_not_echo() {
    let mut input = String::from("repeat 3 times\n");
    for index in 0..40 {
        input.push_str(&format!("    say \"BODY {}\"\n", index));
    }

    let s = session(&input);

    s.assert_exited_ok()
        .assert_stdout_contains("incomplete block")
        .assert_stdout_contains("never closed with 'end'")
        .assert_stdout_contains("and 21 more line(s)")
        .assert_stdout_lacks("BODY 39")
        // The value form of what the block would have produced, not the bare
        // digits: a continuation prompt is numbered, so a block this long prints
        // `... 42` of its own accord and a bare "42" no longer says the block ran.
        .assert_stdout_lacks("= 42");
}

/// `say` output belongs to the line that printed it. `Vm::run` prints the VM's
/// whole buffer at the end of a program and the REPL never drained it, so every
/// line re-printed everything the lines before it had said.
#[test]
fn edge_a_line_says_its_line_once_however_many_lines_follow() {
    let s = session("say \"ONCE\"\nsay \"SECOND\"\nsay \"THIRD\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("ONCE")
        .assert_stdout_contains("THIRD");
    assert_eq!(
        s.count_stdout("ONCE"),
        1,
        "the first line's output is not repeated by the lines after it:\n{}",
        s.stdout
    );
    assert_eq!(
        s.count_stdout("SECOND"),
        1,
        "nor is the second's:\n{}",
        s.stdout
    );
}

/// `:help` and `:example` are the only documentation a user has at the prompt, so
/// what they print has to be Redblue. They promised a string interpolation `say`
/// does not perform — `say "Hello, {{name}}!"` printed `Hello, {{name}}!` — and the
/// quick reference showed `if x > 5 then`, which is not a condition in Redblue.
#[test]
fn edge_help_and_examples_promise_only_what_the_session_can_run() {
    let s = session(":help\n:example\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Quick Reference:")
        .assert_stdout_lacks("{{")
        .assert_stdout_lacks("if x > 5 then");
}

/// Every alias the parser accepts is offered by completion and named by `:help`.
/// The completer kept its own list of sixteen canonical names beside a parser that
/// took thirty aliases, so `:q`, `:h`, `:hist`, `:v`, `:f` and `:examples` all
/// worked and none of them could be completed or read about.
#[test]
fn edge_help_names_every_alias_the_repl_accepts() {
    let s = session(":help\n:quit\n");

    s.assert_exited_ok();
    for alias in [
        ":q",
        ":h",
        ":cls",
        ":hist",
        ":v",
        ":funcs",
        ":f",
        ":l",
        ":s",
        ":r",
        ":i",
        ":examples",
    ] {
        assert!(
            s.stdout.contains(alias),
            "{:?} is accepted by the parser, so :help has to name it:\n{}",
            alias,
            s.stdout
        );
    }
}

/// `:restore` is a command like any other: given no file it is reported as missing
/// its argument, not run against an empty path.
#[test]
fn edge_command_missing_its_argument_is_reported_for_restore_too() {
    let s = session(":restore\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :restore")
        .assert_stdout_lacks("Unknown command");
}

/// The banner has to name the version the binary actually is.
///
/// `env!("CARGO_PKG_VERSION")` is the crate's own version, so this row cannot go
/// stale when the version is bumped: the test moves with it. The greeting said
/// `v0.1.0` while `Cargo.toml` said `0.2.0` for months, and nothing in the tree
/// could have noticed.
#[test]
fn edge_the_banner_names_the_crate_version_and_not_a_stale_one() {
    let s = session(":quit\n");
    let wanted = format!("Redblue v{}", env!("CARGO_PKG_VERSION"));

    s.assert_exited_ok()
        .assert_stdout_contains(&wanted)
        .assert_stdout_lacks("v0.1.0")
        .assert_stdout_contains("tree-walking interpreter")
        .assert_stdout_contains("TAB")
        .assert_stdout_contains("Up");
}

/// A block is read one line at a time, and the prompt says which line.
///
/// A pasted traceback or a multi-line program means nothing without the numbers:
/// a flat marker was the same text for line 2 and line 30, so the reader had to
/// count the lines they typed rather than copy the block somewhere.
#[test]
fn a_block_is_read_at_a_prompt_that_numbers_its_continuations() {
    let s = session("repeat 1 times\n    say \"body\"\nend\n:quit\n");

    s.assert_exited_ok().assert_stdout_contains("body");
    assert_eq!(
        s.count_stdout("... 2 "),
        1,
        "the second line of the block is read at `... 2 `, with the gap the \
         primary prompt has\nstdout:\n{}",
        s.stdout
    );
    assert_eq!(
        s.count_stdout("... 3 "),
        1,
        "and the third at `... 3 `, so a pasted block maps back to what was typed\n\
         stdout:\n{}",
        s.stdout
    );
    assert_eq!(
        s.count_stdout("... 4"),
        0,
        "and nothing asks for a fourth line of a three-line block\nstdout:\n{}",
        s.stdout
    );
}

/// A piped `:prompt` ends where the line ended.
///
/// The space at the end of `:prompt rb> ` is part of the prompt; the newline the
/// pipe delivered after it is not. A session that kept the newline stored a format
/// ending in one and printed a blank line before every line that followed — a
/// pipe's `:prompt` was unusable, and the unit tests could not see it because the
/// scripted source fed lines without one.
#[test]
fn edge_a_piped_prompt_command_leaves_the_newline_out_of_the_prompt() {
    let s = session(":prompt rb> \nsay \"piped\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("rb> piped")
        .assert_stdout_lacks("rb> \n")
        .assert_stdout_contains("Goodbye!");
}

/// A `}` with no `{` in front of it is refused like every other brace mistake.
///
/// The placeholders are a closed set, so `:prompt foo}` closing nothing is a
/// mistake that would otherwise be printed at the user before every line, for the
/// rest of the session.
#[test]
fn edge_a_prompt_format_that_closes_a_brace_it_never_opens_is_refused() {
    let s = session(":prompt rb}\nsay \"alive\"\n:prompt\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("closes a '}' it never opens")
        .assert_stdout_contains("alive")
        .assert_stdout_contains(">>> ");
    assert_eq!(
        s.count_stdout("rb}"),
        1,
        "the refused format is quoted once, by the refusal, and never became a \
         prompt of its own\nstdout:\n{}",
        s.stdout
    );
}

/// `!!` runs the line before it again, output and all, and the line it repeats is
/// the last one *typed* rather than the last one that happened to work.
#[test]
fn edge_bang_bang_repeats_the_last_line_with_its_output() {
    let s = session("say \"once\"\n!!\n:quit\n");

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("once"),
        2,
        "`say \"once\"` typed and then repeated prints twice\nstdout:\n{}",
        s.stdout
    );
}

/// `!!` with nothing before it is a clean error naming `!!`, not a parse error
/// about a stray `!` and not an index into an empty history.
#[test]
fn edge_bang_bang_at_the_start_of_a_session_says_there_is_nothing_to_repeat() {
    let s = session("!!\nsay \"alive\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("nothing to repeat")
        .assert_stdout_contains("!!")
        .assert_stdout_contains("alive");
}

/// `:prompt` hands the prompt to the user, and a placeholder it does not know is
/// refused by name rather than printed as `{nope}` at every line that follows.
#[test]
fn a_prompt_command_replaces_the_prompt_and_refuses_an_unknown_placeholder() {
    let s = session(":prompt rb> \nset x to 41\nx + 1\n:prompt rb{nope} \n:prompt none\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("rb> ")
        .assert_stdout_contains("does not know the placeholder {nope}")
        // The line typed at the custom prompt ran, the refused format never
        // became the prompt, and `:prompt none` put the default back.
        .assert_stdout_contains("= 42")
        .assert_stdout_contains(">>> ");
}

/// A bare `:prompt` asks for the prompt the next line would be read at, and
/// prints it without changing anything. `:prompt none` is the separate command
/// that restores the default, so asking and resetting cannot be confused.
#[test]
fn edge_a_bare_prompt_prints_the_current_prompt_without_changing_it() {
    let s =
        session(":prompt rb> \n:prompt\nsay \"custom\"\n:prompt none\nsay \"default\"\n:quit\n");

    s.assert_exited_ok()
        // The prompt before the bare command, then the command's own answer,
        // which is the same custom prompt.
        .assert_stdout_contains("rb> rb> \n")
        // The next line still ran at the custom prompt: asking did not reset it.
        .assert_stdout_contains("rb> custom")
        // And only `:prompt none` put the default prompt back.
        .assert_stdout_contains(">>> default");
}

/// A literal prompt of `none ` (the trailing space a prompt normally carries)
/// is display text, so the restore sentinel is the exact word `none` only.
#[test]
fn edge_a_prompt_of_none_with_a_trailing_space_is_literal() {
    let s = session(":prompt none  \nsay \"literal\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("none  literal")
        .assert_stdout_lacks(">>> literal");
}

/// A line that failed is very often the line being worked on, so `!!` repeats the
/// failure rather than skipping past it to the last line that worked.
#[test]
fn edge_bang_bang_after_a_failed_line_repeats_the_failure() {
    let s = session("1 / 0\n!!\n:quit\n");

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("Division by zero"),
        2,
        "the failed line ran, and `!!` ran it again rather than skipping it\n\
         stdout:\n{}",
        s.stdout
    );
}

/// `:reset` forgets the bindings and keeps the history — a session that has been
/// reset is a session at a prompt, and the record of what was typed is not part
/// of what a reset forgets. So `!!` still has something to repeat afterwards,
/// and what it repeats is the last line typed, which by then is the `:reset`.
#[test]
fn edge_bang_bang_still_repeats_after_a_reset() {
    let s = session("say \"before the reset\"\n:reset\n!!\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_lacks("nothing to repeat")
        .assert_stdout_contains("before the reset");
    assert_eq!(
        s.count_stdout("REPL state reset."),
        2,
        "the history outlives a reset, so `!!` reached the `:reset` and ran it \
         again\nstdout:\n{}",
        s.stdout
    );
}

/// `!!` twice reaches the line before both of them, so it can be used more than
/// once in a row rather than repeating itself.
#[test]
fn edge_bang_bang_twice_repeats_the_same_line_twice() {
    let s = session("say \"three times\"\n!!\n!!\n:quit\n");

    s.assert_exited_ok();
    assert_eq!(
        s.count_stdout("three times"),
        3,
        "typed once and repeated twice\nstdout:\n{}",
        s.stdout
    );
}

/// `!!` repeats the last line typed, which in this REPL is one line of history —
/// the same line Up-arrow would have given back.
///
/// After a block that is the block's closing `end`, which is not a program on its
/// own. It has to be a clean error and a live session, not a panic and not a
/// silently swallowed line.
#[test]
fn edge_repeating_the_last_line_of_a_block_is_a_clean_error_not_a_dead_session() {
    let s = session("repeat 1 times\n    say \"body\"\nend\n!!\nsay \"still alive\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("body")
        .assert_stdout_contains("Error")
        .assert_stdout_contains("still alive")
        .assert_stdout_contains("Goodbye!");
}

/// What a pipe is promised, in bytes, under both answers to the colour question.
///
/// A piped session has no line editor, so nothing it reads is echoed or coloured
/// token by token. Its prompt is painted like the editor's is, so
/// `REDBLUE_COLOR=always` *does* put escapes on the wire — and the promise that
/// holds either way is the one these assert: with colour off the prompt is the
/// prompt and nothing in the output is an escape, and with colour forced on the
/// prompt arrives painted and the session still reads and runs.
#[test]
fn edge_a_piped_session_prompts_plainly_until_colour_is_asked_for() {
    let plain = session("2 + 3\n:quit\n");
    plain
        .assert_exited_ok()
        .assert_stdout_contains(">>> ")
        .assert_stdout_contains("= 5")
        .assert_stdout_lacks("\u{1b}");

    let coloured = session_with_env("2 + 3\n:quit\n", &[("REDBLUE_COLOR", "always")]);
    let painted = redblue::repl::style::Style::forced(true)
        .paint(redblue::repl::style::Paint::Prompt, ">>> ");
    coloured
        .assert_exited_ok()
        .assert_stdout_contains(&painted)
        .assert_stdout_contains("= 5")
        .assert_stdout_contains("Goodbye!");
}

/// `:type` is a question, and running a program to answer one changed the
/// session. Both halves are observable here in a way they are not from inside
/// the process: `say` printed a line nobody typed, and `set` bound a name the
/// session's history holds no line for — so the *next* question, `.which`,
/// disagreed with the session about what it held.
#[test]
fn edge_type_of_a_statement_prints_nothing_and_binds_nothing() {
    let s = session(
        ":type say \"typed, never said\"\n:which typed_never\nset typed_never to 1\n\
         :type set sneaky to 1\n:which sneaky\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_lacks("typed, never said")
        .assert_stdout_contains("is a statement")
        .assert_stdout_contains("sneaky: unknown");
    assert!(
        !s.stdout.contains("= 1"),
        "a refused statement binds nothing at all\nstdout:\n{}",
        s.stdout
    );
}

/// A question cannot undo what it does. `files.delete` is the sharp end of it:
/// before this, `:type files.delete(path)` deleted the file the question was
/// asked about, and the file is the only witness.
#[test]
fn edge_type_cannot_delete_a_file() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl_type_delete");
    std::fs::create_dir_all(&dir).expect("the test needs a directory");
    let path = dir.join("notes.rb");
    std::fs::write(&path, "original").expect("the test needs a file to protect");
    let quoted = path.display().to_string().replace('\\', "/");

    let s = session(&format!(
        ":type files.delete(\"{quoted}\")\n:type files.write(\"{quoted}\", \"clobbered\")\n\
         :type time.sleep(30)\n:quit\n"
    ));

    s.assert_exited_ok()
        .assert_stdout_contains("files_delete")
        .assert_stdout_lacks("files.write");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file is still there"),
        "original",
        "a question about a value did not write to it\nstdout:\n{}",
        s.stdout
    );
}

/// The half that only shows up through the session: a `to` function's own `set`
/// writes a global, and describing what the call answers must not run it against
/// the session. `:inspect counter` reads the live value, so it is the thing that
/// can be wrong.
#[test]
fn edge_type_of_a_call_does_not_change_the_session_it_runs_against() {
    let s = session(
        "set counter to 3\n:inspect counter\n\
         to bump()\n    set counter to counter + 1\n    return counter\nend\n\
         :type bump()\n:inspect counter\n:quit\n",
    );

    s.assert_exited_ok().assert_stdout_contains("value: 4");
    assert_eq!(
        s.count_stdout("counter: 3"),
        2,
        "the session's own counter is 3 before the question and 3 after it\nstdout:\n{}",
        s.stdout
    );
    assert!(
        !s.stdout.contains("counter: 4"),
        "and was never 4 in the session itself\nstdout:\n{}",
        s.stdout
    );
}

/// The gate that refused `files.delete` when it was written out is a gate that
/// reads the *expression*. `to evil()` calls the same function, and `:type evil()`
/// writes no call at all — so the question ran, on a fork that shares the
/// filesystem, and deleted the file. The file is the only witness that matters,
/// so it is written, protected, and read back at the end.
///
/// Driven through the real binary because the shape of the exploit is two
/// *lines of a session*, and only a session has lines.
#[test]
fn edge_type_cannot_delete_a_file_through_a_function_the_session_declared() {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl_type_indirect");
    std::fs::create_dir_all(&dir).expect("the test needs a directory");
    let path = dir.join("victim.rb");
    std::fs::write(&path, "original").expect("the test needs a file to protect");
    let quoted = path.display().to_string().replace('\\', "/");

    let s = session(&format!(
        "to evil()\n    files.delete(\"{quoted}\")\nend\n\
         to middle()\n    evil()\nend\n\
         :type evil()\n:type middle()\n:type map([1, 2], evil)\n:quit\n"
    ));

    s.assert_exited_ok()
        .assert_stdout_contains("files_delete")
        .assert_stdout_lacks("value:");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file is still there"),
        "original",
        "a question about a call reached the filesystem through a declaration, not \
         through the expression\nstdout:\n{}",
        s.stdout
    );
}

/// A question must not move the random stream, and it must not read the clock.
///
/// Both are refusals rather than sandboxed answers, and both are only visible
/// from outside the process: a `random()` drawn by `.type` is gone by the time
/// the next line runs, and `time.now()` is a different answer every time it is
/// asked with nothing to reproduce either way. So the witness is the program's
/// *own* next draw, which has to be the one it would have got anyway.
#[test]
fn edge_type_cannot_move_the_random_stream_or_read_the_clock() {
    let s = session(
        "random_seed(7)\nset first to random(1, 1000000)\n:type random()\n:type random.number()\n\
         :type random.choice([1, 2])\n:type time.now()\n\
         random_seed(7)\nset again to random(1, 1000000)\n\
         :inspect first\n:inspect again\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("random")
        .assert_stdout_contains("time_now");
    let first = s.stdout.find("first: ").expect("the first draw is printed");
    let again = s
        .stdout
        .rfind("again: ")
        .expect("the second draw is printed");
    assert_eq!(
        s.stdout[first..]
            .split("first: ")
            .nth(1)
            .and_then(|rest| rest.lines().next()),
        s.stdout[again..]
            .split("again: ")
            .nth(1)
            .and_then(|rest| rest.lines().next()),
        "the four refused questions drew nothing: the same seed answers the same \
         number either side of them\nstdout:\n{}",
        s.stdout
    );
}

/// A question must not *speak* either. `say` was covered — it is a statement,
/// so `:type say "x"` is refused before anything runs — and `print` was not: it
/// is a statement too, but it writes straight to stdout rather than into the
/// output buffer, so a question that called a *declaration* reached it without
/// the word ever appearing in the expression. `:type loud(1)` printed a line the
/// user did not ask for.
///
/// Only a test that captures stdout can see this, and both halves have to hold:
/// the question is silent, and the program on the next line still speaks.
#[test]
fn edge_type_cannot_print_through_a_function_the_session_called() {
    let s = session(
        "to loud(n)\n    print \"spoken by loud\"\n    return n\nend\n\
         :type loud(7)\n\
         set spoke to loud(1)\n:quit\n",
    );

    s.assert_exited_ok().assert_stdout_contains("value: 7");
    assert_eq!(
        s.count_stdout("spoken by loud"),
        1,
        "the declaration printed once — when the program called it, and not when \
         the question did\nstdout:\n{}",
        s.stdout
    );
}

/// The three commands that answer about code, through the real binary and
/// through a pipe. The fixes this phase carried are all about what these answer
/// about a *multi-name* line and about a session that has been reset, and both
/// are only fully visible from outside the process.
#[test]
fn edge_which_names_every_module_one_import_binds_and_a_reset_forgets_their_lines() {
    let s = session(
        "import files, network as net\n:which network\n:which net\n\
         :reset\n:which files\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("network: session binding")
        .assert_stdout_contains("net: session binding")
        .assert_stdout_contains("files: unknown");
    assert_eq!(
        s.count_stdout("<session>:1"),
        2,
        "both of the names that import binds point at the line that wrote them\n\
         stdout:\n{}",
        s.stdout
    );
}

/// `.bytecode` answers the question the session is the right place to ask: what
/// does this compile to. The version in the listing is the format the compiler
/// in this build emits, read from the crate rather than written out here, so the
/// assertion moves when the format moves instead of failing.
#[test]
fn bytecode_shows_the_instruction_listing_the_session_compiles_to() {
    let version = redblue::bytecode::FORMAT_VERSION;

    let s = session(".bytecode say 1\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains(&format!("redblue bytecode v{version}"))
        .assert_stdout_contains("PUSH_CONST")
        .assert_stdout_contains("SAY")
        .assert_stdout_lacks("Unknown command");
}

/// `.bytecode` given nothing names what it wanted rather than listing an empty
/// program: whitespace compiles to no instructions at all, so a listing with no
/// instructions in it would be an answer to a question nobody asked.
#[test]
fn edge_bytecode_with_no_argument_is_told_what_it_wanted() {
    let s = session(".bytecode\n:asm\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :bytecode <expression>")
        .assert_stdout_contains("Usage: :asm <expression>")
        .assert_stdout_lacks("redblue bytecode");
}

/// An expression the frontend refuses is reported as the refusal it is. A
/// listing of a program that was never built would read as a program with
/// nothing in it, which is a different and wrong answer.
#[test]
fn bytecode_reports_a_compile_error_instead_of_listing_nothing() {
    let s = session(".bytecode might fail 1 +\n:asm might fail 1 +\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Error")
        .assert_stdout_lacks("redblue bytecode")
        .assert_stdout_lacks("Unknown command");
}

/// `.asm` at the prompt is `rb dis` on the same source, byte for byte: the same
/// frontend, the same chunk, the same renderer. Only the header line the prompt
/// adds is the prompt's own, so the test writes the file, compiles it,
/// disassembles it, and diffs what the session printed against that.
#[test]
fn asm_at_the_prompt_agrees_with_rb_dis_on_the_same_source() {
    let program = "say \"Hello, World!\"";
    let path = scratch_file("prompt-asm", &format!("{program}\n"));
    let rbc = scratch_path("prompt-asm", "rbc");

    let compile = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("compile")
        .arg(&path)
        .arg("-o")
        .arg(&rbc)
        .output()
        .expect("rb should be runnable");
    assert!(
        compile.status.success(),
        "rb compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let dis = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("dis")
        .arg(&rbc)
        .output()
        .expect("rb should be runnable");
    assert!(
        dis.status.success(),
        "rb dis failed: {}",
        String::from_utf8_lossy(&dis.stderr)
    );
    let expected = String::from_utf8(dis.stdout).expect("disassembly is text");

    let s = session(&format!(".asm {program}\n:quit\n"));
    s.assert_exited_ok();

    let printed: Vec<&str> = s.stdout.lines().collect();
    let header = printed
        .iter()
        .position(|line| line.contains("asm: `"))
        .unwrap_or_else(|| panic!("the session printed no .asm header\n{}", s.stdout));
    let body: Vec<&str> = printed[header + 1..]
        .iter()
        .take_while(|line| !line.contains("Goodbye"))
        .copied()
        .collect();

    assert_eq!(
        body.join("\n"),
        expected.trim_end_matches('\n'),
        "`.asm` should print what `rb dis` prints for the same source, modulo the \
         header the prompt adds"
    );
    assert!(
        body.len() > 3,
        "and the annotated form is more than a header and a block: {} lines",
        body.len()
    );
}

/// The first line every exported document starts with, and the fence the input
/// of each exchange is written inside.
///
/// Named here rather than written inline because two assertions are about them:
/// that the document begins where the export began, and that a two-line session
/// has exactly two fences of this kind.
const EXPORT_HEADER: &str = "# Redblue session";
const EXPORT_FENCE: &str = "```redblue";

/// The prompt a session under test uses, so the lines the export itself printed
/// can be told apart from the prompts around them.
///
/// `:prompt` is the REPL's own command and the export runs after it, so every
/// prompt in the session is this one and a line of the document is a line that is
/// not followed by a prompt.
const EXPORT_PROMPT: &str = "~rb~ ";

/// Strips every escape sequence, so an assertion is about text and cannot fail
/// because the palette changed.
fn plain(text: &str) -> String {
    redblue::repl::style::strip_escapes(text)
}

/// The document a session printed, from its header to the next prompt.
///
/// The prompt the export was typed at shares the header's line — it is printed
/// before the line is read — so it is dropped with everything before the header.
/// What is left is the export: the header is the first line of the document, and
/// the next prompt is the next command.
fn exported_document(stdout: &str) -> String {
    let stdout = plain(stdout);
    let start = stdout.find(EXPORT_HEADER).unwrap_or_else(|| {
        panic!(
            "the session exported nothing:\n{stdout}\n\
             (an export is Markdown: a {EXPORT_HEADER:?} heading and the session \
             inside it)"
        )
    });
    let rest = &stdout[start..];
    let end = rest
        .find(&format!("\n{EXPORT_PROMPT}"))
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

/// The lines of a fenced block, as `(fence language, body)` pairs, in the order
/// they appear.
fn fenced_blocks(document: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut fence: Option<String> = None;
    let mut body: Vec<&str> = Vec::new();
    for line in document.lines() {
        let is_fence = line.starts_with("```");
        match (&fence, is_fence) {
            (None, true) => fence = Some(line.trim_start_matches('`').to_string()),
            (Some(_), true) => {
                blocks.push((fence.take().unwrap_or_default(), body.join("\n")));
                body.clear();
            }
            (Some(_), false) => body.push(line),
            (None, false) => {}
        }
    }
    blocks
}

/// `.export` with no path writes the session as Markdown on stdout.
///
/// A session could leave the terminal only as scrollback before this — prompts,
/// colour and all, which is not a thing you can paste into an issue. The shape
/// asserted here is structural: one `redblue` fence per line the session ran, and
/// what the line said as a text block after it.
#[test]
fn edge_export_writes_a_two_line_session_as_two_fenced_markdown_blocks() {
    let s = session(&format!(
        ":prompt {EXPORT_PROMPT}\nsay \"one\"\nsay \"two\"\n.export\n:quit\n"
    ));

    s.assert_exited_ok();
    let document = exported_document(&s.stdout);

    assert!(
        document.starts_with(EXPORT_HEADER),
        "the document says what it is:\n{document}"
    );
    assert_eq!(
        document.matches(EXPORT_FENCE).count(),
        2,
        "one fence per line the session ran, and no other:\n{document}"
    );
    assert_eq!(
        fenced_blocks(&document)
            .iter()
            .map(|(language, body)| (language.as_str(), body.as_str()))
            .collect::<Vec<_>>(),
        vec![("redblue", "say \"one\""), ("redblue", "say \"two\""),],
        "each block is what the user typed, in the order they typed it:\n{document}"
    );
    assert_eq!(
        document.lines().collect::<Vec<_>>(),
        vec![
            EXPORT_HEADER,
            "",
            EXPORT_FENCE,
            "say \"one\"",
            "```",
            "one",
            "",
            EXPORT_FENCE,
            "say \"two\"",
            "```",
            "two",
        ],
        "the whole document, line for line: a fence holding what was typed, and \
         what it said as a text block after it:\n{document}"
    );
    assert!(
        !document.contains('\u{1b}'),
        "an export carries no escape sequence, however the session was coloured"
    );
    assert!(
        !document.contains(EXPORT_PROMPT),
        "and no prompt between the exchanges: what it holds is the session, not \
         the terminal it was typed at:\n{document}"
    );
}

/// The outputs are in the export, and reading the fences back out of a file gives
/// the session to run again.
///
/// Pinned on a fixed two-line session and nothing about wall time: the round trip
/// is export → read the blocks → run them in a fresh session → the same lines of
/// output, which is the whole claim.
#[test]
fn edge_a_session_exported_to_a_file_runs_again_from_the_fences_read_back() {
    let path = scratch_path("exported-session", "md");
    let first = session(&format!(
        "say \"one\"\nsay \"two\"\n.export {}\n:quit\n",
        path.display()
    ));
    first
        .assert_exited_ok()
        .assert_stdout_contains("Exported 2 exchange(s)");

    let document = std::fs::read_to_string(&path).expect("the export should be readable");
    let _ = std::fs::remove_file(&path);

    let blocks = fenced_blocks(&plain(&document));
    let inputs: Vec<&str> = blocks
        .iter()
        .filter(|(language, _)| language == "redblue")
        .map(|(_, body)| body.as_str())
        .collect();
    assert_eq!(
        inputs,
        vec!["say \"one\"", "say \"two\""],
        "the file holds the session's own lines, fenced:\n{document}"
    );

    let second = session(&format!("{}\n:quit\n", inputs.join("\n")));
    second
        .assert_exited_ok()
        .assert_stdout_contains("one")
        .assert_stdout_contains("two");
    for said in ["one", "two"] {
        assert_eq!(
            second.count_stdout(said),
            1,
            "each line of the read-back session says {said:?} once, as it did \
             before it was exported\n--- actual ---\n{}",
            second.stdout
        );
    }
}

/// A path that cannot be written is named in the complaint.
///
/// `/nonexistent-directory/session.md` names a directory that is not there, so
/// the write fails on every platform this runs on. The message has to carry the
/// path: "No such file or directory" on its own tells the user nothing about
/// which of the paths in the command was the one at fault.
#[test]
fn edge_export_to_a_path_that_cannot_be_written_names_the_path() {
    let unwritable = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/no-such-directory-for-export")
        .join("session.md");

    let s = session(&format!(
        "say \"one\"\n.export {}\n:quit\n",
        unwritable.display()
    ));

    s.assert_exited_ok()
        .assert_stdout_contains("Could not export")
        .assert_stdout_contains(&unwritable.display().to_string());
    assert!(
        !unwritable.exists(),
        "a failed export leaves nothing behind at the path it named"
    );
}

/// A session that has run nothing exports a document that says so, rather than a
/// file of nothing a reader has to interpret.
#[test]
fn edge_export_of_a_session_that_has_run_nothing_says_so() {
    let s = session(&format!(":prompt {EXPORT_PROMPT}\n.export\n:quit\n"));

    s.assert_exited_ok();
    let document = exported_document(&s.stdout);
    assert_eq!(
        document.matches(EXPORT_FENCE).count(),
        0,
        "nothing ran, so nothing is fenced:\n{document}"
    );
    assert!(
        document.contains("Nothing has been run"),
        "and the document says why it is empty:\n{document}"
    );
}

/// A document is somewhere else — an issue, another machine, a renderer that is
/// not this terminal — so text that only this terminal renders is exactly the
/// text that must survive being written down.
///
/// Four kinds, because they fail in different ways: an emoji outside the BMP
/// (four bytes in UTF-8, one `char`), a combining acute accent (a `char` that
/// renders onto the one before it and cannot be matched alone), right-to-left
/// Arabic, and CJK. Stripping escapes walks characters rather than bytes, so a
/// byte-indexed strip would leave a mangled character behind; this is the test
/// that says it does not.
#[test]
fn edge_a_session_of_unicode_exports_and_reads_back_unchanged() {
    // `e` + U+0301 is not `é`: one is two characters, the other one. If the
    // export rebuilt either of them, the two would stop comparing equal.
    let cases: Vec<(String, String)> = vec![
        (
            "say \"h\u{1F389} world\"".to_string(),
            "h\u{1F389} world".to_string(),
        ),
        // `e` + U+0301 is two characters, not the one character `é` is: an
        // export that rebuilt either of them would stop comparing equal to this.
        ("say \"e\u{301}llo\"".to_string(), "e\u{301}llo".to_string()),
        (
            "say \"\u{645}\u{631}\u{62D}\u{628}\u{627}\"".to_string(),
            "\u{645}\u{631}\u{62D}\u{628}\u{627}".to_string(),
        ),
        (
            "say \"\u{8A66}\u{9A57}\"".to_string(),
            "\u{8A66}\u{9A57}".to_string(),
        ),
    ];

    let script = cases
        .iter()
        .map(|(input, _)| format!("{input}\n"))
        .collect::<String>();
    let s = session(&format!(
        ":prompt {EXPORT_PROMPT}\n{script}.export\n:quit\n"
    ));

    s.assert_exited_ok();
    let document = exported_document(&s.stdout);

    assert_eq!(
        document.matches(EXPORT_FENCE).count(),
        cases.len(),
        "one fence per line, whatever the lines contain:\n{document}"
    );
    for (input, said) in &cases {
        assert!(
            document.contains(&format!("{EXPORT_FENCE}\n{input}\n```")),
            "the input is in the document exactly as it was typed:\n{document}"
        );
        // A newline is added because the session prints the document with its last
        // line unterminated (`trim_end` before `println!`), and the *last* output
        // is the one case a trailing-newline assertion would otherwise miss.
        let padded = format!("{document}\n");
        assert!(
            padded.contains(&format!("\n{said}\n")),
            "and what it said survives it unchanged, bytes and all:\n{document}"
        );
    }

    // And the fences read back as the lines that were typed: a stripped byte or a
    // dropped combining mark would still have produced a document, just a wrong one.
    let blocks = fenced_blocks(&plain(&document));
    let inputs: Vec<&str> = blocks
        .iter()
        .filter(|(language, _)| language == "redblue")
        .map(|(_, body)| body.as_str())
        .collect();
    assert_eq!(
        inputs,
        cases
            .iter()
            .map(|(input, _)| input.as_str())
            .collect::<Vec<_>>(),
        "every line reads back as itself:\n{document}"
    );
}

/// Exporting twice to one path leaves one session in the file, not two.
///
/// The file is a document, not a log: a reader who opens it should see the
/// session that was exported, whole. `fs::write` replaces, which is what makes a
/// re-export of a longer session correct rather than a document with two headings
/// and two of everything.
#[test]
fn edge_export_to_the_same_path_twice_replaces_the_document() {
    let path = scratch_path("exported-twice", "md");

    let first = session(&format!(
        "say \"first\"\n.export {}\n:quit\n",
        path.display()
    ));
    first
        .assert_exited_ok()
        .assert_stdout_contains("Exported 1 exchange(s)");
    let after_first = std::fs::read_to_string(&path).expect("the first export is readable");

    let second = session(&format!(
        "say \"second\"\nsay \"third\"\n.export {}\n:quit\n",
        path.display()
    ));
    second
        .assert_exited_ok()
        .assert_stdout_contains("Exported 2 exchange(s)");
    let after_second = std::fs::read_to_string(&path).expect("the second export is readable");
    let _ = std::fs::remove_file(&path);

    assert!(
        !after_second.contains("first"),
        "the second export replaced the first rather than being appended to it \
         (the first wrote {after_first:?})"
    );
    assert_eq!(
        after_second.matches(EXPORT_FENCE).count(),
        2,
        "the file holds the two exchanges of the second session and no more:\n{after_second}"
    );
    for said in ["second", "third"] {
        assert!(
            after_second.contains(said),
            "{said:?} is in the second session:\n{after_second}"
        );
    }
}

/// A file typed on Windows arrives with CRLF, and the export must not carry the
/// carriage returns into a document that reads them back.
///
/// The line a session runs is recorded verbatim, so the `\r` is in the input until
/// something removes it — and a document whose every line ends `\r\n` renders as
/// one long line in half the Markdown viewers, and reads back as source with
/// stray characters no lexer would accept.
#[test]
fn edge_a_session_that_ran_a_crlf_file_exports_and_reads_back() {
    let path = scratch_path("crlf-program", "rb");
    std::fs::write(&path, "say \"one\"\r\nsay \"two\"\r\n").expect("the crlf program is writable");

    let s = session(&format!(
        ":prompt {EXPORT_PROMPT}\n:load {}\n.export\n:quit\n",
        path.display()
    ));
    let _ = std::fs::remove_file(&path);

    s.assert_exited_ok()
        .assert_stdout_contains("one")
        .assert_stdout_contains("two");
    let document = exported_document(&s.stdout);

    assert!(
        !document.contains('\r'),
        "no carriage return reaches the document, so it renders as the lines it is \
         and not as one line:\n{document:?}"
    );
    let blocks = fenced_blocks(&plain(&document));
    assert_eq!(
        blocks
            .iter()
            .filter(|(language, _)| language == "redblue")
            .map(|(_, body)| body.as_str())
            .collect::<Vec<_>>(),
        vec!["say \"one\"\nsay \"two\""],
        "the file is one block however its lines were terminated:\n{document}"
    );
}

/// `.alias ll :vars` is a short name for a command, and running it produces the
/// same output as the command it names — diffed against a session that typed the
/// command itself, not eyeballed.
#[test]
fn alias_shortcut_matches_the_command_it_names() {
    let aliased = session(".alias ll :vars\nsay \"ALIAS-MARK\"\nll\nsay \"ALIAS-END\"\n:quit\n");
    let direct = session("say \"ALIAS-MARK\"\n:vars\nsay \"ALIAS-END\"\n:quit\n");

    aliased
        .assert_exited_ok()
        .assert_stdout_contains("No variables defined.");
    direct
        .assert_exited_ok()
        .assert_stdout_contains("No variables defined.");
    assert_eq!(
        between(&aliased.stdout, "ALIAS-MARK", "ALIAS-END"),
        between(&direct.stdout, "ALIAS-MARK", "ALIAS-END"),
        "an alias is the command it names, output for output\n--- aliased ---\n{}\n--- direct ---\n{}",
        aliased.stdout, direct.stdout
    );
}

/// The text between two markers in a transcript, used to compare what a command
/// said without comparing the prompts of the lines that set the comparison up.
fn between<'a>(transcript: &'a str, start: &str, end: &str) -> &'a str {
    let after = transcript
        .split_once(start)
        .map(|(_, rest)| rest)
        .unwrap_or("");
    after.split_once(end).map(|(body, _)| body).unwrap_or("")
}

/// A macro is a sequence recorded once and replayed by name. The replay is the
/// same three lines run again, so its transcript is byte-for-byte the transcript
/// of typing them.
#[test]
fn macro_replays_three_recorded_lines_with_identical_output() {
    let recorded = session(
        ".macro start trio\nsay \"MACRO-MARK\"\nsay \"ONE\"\nsay \"TWO\"\nsay \"THREE\"\nsay \"MACRO-END\"\n.macro\n.macro run trio\n:quit\n",
    );
    let direct = session(
        "say \"MACRO-MARK\"\nsay \"ONE\"\nsay \"TWO\"\nsay \"THREE\"\nsay \"MACRO-END\"\n:quit\n",
    );

    recorded.assert_exited_ok();
    direct.assert_exited_ok();
    assert_eq!(
        between(&recorded.stdout, "MACRO-MARK", "MACRO-END"),
        between(&direct.stdout, "MACRO-MARK", "MACRO-END"),
        "a macro replay is the lines it recorded, in order, with the same output\n--- recorded ---\n{}\n--- direct ---\n{}",
        recorded.stdout, direct.stdout
    );
}

/// Two aliases that name each other are a cycle, not a command. The definition
/// that would close the loop is refused, and the session never follows it.
#[test]
fn edge_alias_cycle_is_refused_without_looping() {
    let s = session(".alias a b\n.alias b a\na\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("cycle")
        .assert_stdout_lacks("stack overflow");
}

/// `.alias` with nothing after it asks what aliases exist. A session with none
/// says so by name rather than printing an empty list with no explanation, and
/// the filled listing keeps the heading the command has always used.
#[test]
fn edge_alias_with_no_arguments_lists_the_empty_table() {
    let empty = session(".alias\n:quit\n");
    empty
        .assert_exited_ok()
        .assert_stdout_contains("No aliases defined.");

    let filled = session(".alias ll :vars\n.alias\n:quit\n");
    filled
        .assert_exited_ok()
        .assert_stdout_contains("Aliases:")
        .assert_stdout_contains(":ll")
        .assert_stdout_contains(":vars");
}

/// A recording is a property of the session, not of the bindings: `:reset`
/// forgets what was bound but not that a macro was being recorded.
#[test]
fn edge_macro_recording_survives_reset_while_bindings_do_not() {
    let s = session(".macro start keep\nset x to 1\n:reset\n:vars\n.macro\n.macro list\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("REPL state reset.")
        .assert_stdout_contains("No variables defined.")
        .assert_stdout_contains("keep")
        .assert_stdout_contains("3 line(s)");
}

/// Stopping a macro when nothing is being recorded is a command typed
/// incompletely, and it says so instead of silently doing nothing.
#[test]
fn edge_macro_without_a_recording_is_a_usage_error() {
    let s = session(".macro\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Error:")
        .assert_stdout_contains("Usage: .macro");
}

/// `:save` writes the session, and the session includes the aliases and macros
/// the user defined. `:restore` brings both back in a session that never saw
/// them typed.
#[test]
fn edge_save_and_restore_round_trip_aliases_and_macros() {
    let saved = scratch_path("alias-macro-session", "txt");

    let first = session(&format!(
        ".alias ll :vars\n.macro start replay\nsay \"SAVED BY MACRO\"\n.macro\n:save {}\n:quit\n",
        saved.display()
    ));
    first
        .assert_exited_ok()
        .assert_stdout_contains("Session saved to");

    let second = session(&format!(
        ":restore {}\nll\n.macro run replay\n:help\n:quit\n",
        saved.display()
    ));
    let _ = std::fs::remove_file(&saved);

    second
        .assert_exited_ok()
        .assert_stdout_contains("No variables defined.")
        .assert_stdout_contains("SAVED BY MACRO")
        .assert_stdout_contains(":ll")
        .assert_stdout_contains("replay");
}

/// A saved session a user edited by hand can hold a record that no longer makes
/// sense. The restore says which record it skipped, instead of losing it in
/// silence, and still loads the records around it.
#[test]
fn edge_restore_warns_about_malformed_saved_state_and_loads_the_rest() {
    let saved = scratch_path("malformed-session-state", "txt");
    std::fs::write(
        &saved,
        "#!redblue-session-state\n\
         alias good :vars\n\
         alias broken\n\
         macro bad notanumber\n\
         macro short 2\n\
         only one line\n",
    )
    .expect("the malformed session file should be writable");

    let s = session(&format!(":restore {}\ngood\n:quit\n", saved.display()));
    let _ = std::fs::remove_file(&saved);

    s.assert_exited_ok()
        .assert_stdout_contains("Warning: saved alias 'broken' has no command; skipped.")
        .assert_stdout_contains(
            "Warning: saved macro 'bad' has a malformed line count 'notanumber'",
        )
        .assert_stdout_contains("Warning: saved macro 'short' is truncated")
        .assert_stdout_contains("No variables defined.");
}

/// The sigil is what lets an alias take arguments: `:ll extra` expands, while a
/// bare `ll extra` is Redblue source. The help text says so, and this pins both
/// halves of that rule.
#[test]
fn edge_bare_alias_with_an_argument_is_source_not_an_alias_call() {
    let s = session(".alias ll :vars\nll extra\n:ll extra\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Unknown variable 'll'")
        .assert_stdout_contains("No variables defined.");
}

/// An unknown `.macro` sub-command is a typo in the sub-command, not the name of
/// a macro to replay. The usage error names the word that was not understood.
#[test]
fn edge_unknown_macro_subcommand_is_a_usage_error_not_a_macro_name() {
    let s = session(".macro statr foo\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("unknown .macro subcommand 'statr'")
        .assert_stdout_lacks("no macro named 'statr foo'");
}

/// An alias may name another alias. The chain is followed to the command at the
/// end, and the output is that command's output.
#[test]
fn edge_alias_to_alias_resolves_to_the_command_at_the_end() {
    let chained = session(
        ".alias vv :vars\n.alias aa vv\nsay \"CHAIN-MARK\"\naa\nsay \"CHAIN-END\"\n:quit\n",
    );
    let direct = session("say \"CHAIN-MARK\"\n:vars\nsay \"CHAIN-END\"\n:quit\n");

    chained
        .assert_exited_ok()
        .assert_stdout_contains("No variables defined.");
    direct
        .assert_exited_ok()
        .assert_stdout_contains("No variables defined.");
    assert_eq!(
        between(&chained.stdout, "CHAIN-MARK", "CHAIN-END"),
        between(&direct.stdout, "CHAIN-MARK", "CHAIN-END"),
        "an alias of an alias reaches the command at the end of the chain\n--- chained ---\n{}\n--- direct ---\n{}",
        chained.stdout, direct.stdout
    );
}

/// A user alias may not take a built-in command's word. The refusal names the
/// collision, and the built-in still means what it did.
#[test]
fn edge_alias_colliding_with_a_builtin_is_refused() {
    let s = session(".alias :vars :help\n:vars\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("built-in command")
        .assert_stdout_contains("No variables defined.");
}

/// Running a macro that was never recorded is a clean error naming the missing
/// macro, not a panic or a silently empty replay.
#[test]
fn edge_macro_run_of_an_unknown_name_is_an_error() {
    let s = session(".macro run nosuchmacro\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("no macro named 'nosuchmacro'");
}

/// User names and recorded lines are text, and a non-ASCII alias name or a macro
/// line with an emoji is stored and replayed byte-for-byte.
#[test]
fn edge_unicode_alias_name_and_macro_line_round_trip() {
    let s = session(
        ".alias café :vars\ncafé\n.macro start unicode\nsay \"héllo 😀\"\n.macro\n.macro run unicode\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("No variables defined.");
    assert_eq!(
        s.count_stdout("héllo 😀"),
        2,
        "the macro line is replayed with its Unicode intact\n{}",
        s.stdout
    );
}

/// `.compare` is a command the prompt answers, and its verdict is the word, not
/// only the two values it shows.
///
/// The values alone could pass a session that printed one engine twice; the
/// `AGREE` line is printed only after both engines were asked and their answers
/// compared, so this asserts on the verdict as well as on what it compares.
#[test]
fn compare_runs_both_engines_and_reports_agreement() {
    let s = session(".compare 1 + 2\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("tree-walker: 3")
        .assert_stdout_contains("bytecode:")
        .assert_stdout_contains("AGREE")
        .assert_stdout_lacks("Unknown command 'compare'");
}

/// `!cmd` runs in the host shell, shows what the command said, and reports the
/// command's own exit status — including the failing one, which is not the
/// REPL's error format.
#[test]
fn shell_escape_shows_command_output_and_exit_code() {
    let s = session("!echo hi\n!exit 3\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("hi")
        .assert_stdout_contains("exit code: 0")
        .assert_stdout_contains("exit code: 3")
        .assert_stdout_lacks("AnalyzerError");
}

/// `:bind` runs a key as its command, and a bare `:bind` lists every binding in
/// name order rather than in whatever order the table happened to hold them.
/// Its heading is its own, so `:alias` keeps the wording it has always printed.
#[test]
fn bind_runs_a_key_and_lists_bindings_in_order() {
    let s = session(
        ":bind zebra :vars\n:bind alpha :functions\n:bind\n:bind show :vars\nset x to 41\nshow\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("Bindings:")
        .assert_stdout_contains(":alpha = :functions")
        .assert_stdout_contains(":zebra = :vars")
        .assert_stdout_contains("Variables:")
        .assert_stdout_contains("x");

    let alpha = s
        .stdout
        .find(":alpha = :functions")
        .expect("the first binding is listed");
    let zebra = s
        .stdout
        .find(":zebra = :vars")
        .expect("the second binding is listed");
    assert!(
        alpha < zebra,
        "the listing is in name order, not insertion order:\n{}",
        s.stdout
    );
}

/// A key reaches its command through the same dispatch a typed command does,
/// so the command's own colour path is the one its output is painted with.
#[test]
fn edge_a_bound_key_paints_its_command_output_like_any_other_command() {
    let s = session_with_env(
        ":bind hh :help\nhh\n:quit\n",
        &[("REDBLUE_COLOR", "always")],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("Redblue REPL Commands:");
    assert!(
        s.stdout.contains('\u{1b}'),
        "the bound key's command output is painted, not printed raw:\n{:?}",
        s.stdout
    );
}

/// A key is checked when it is bound: a mistyped target is named on that line,
/// and the session still runs the lines after it.
#[test]
fn edge_bind_refuses_an_unknown_command_before_the_key_is_used() {
    let s = session(":bind go :notacommand\nset after to 1\nafter\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("cannot bind 'go' to unknown command 'notacommand'")
        .assert_stdout_contains("= 1");
}

/// `!` starts the host-shell escape, so it cannot be a key. The refusal names
/// the key and leaves the shell escape untouched.
#[test]
fn edge_bind_refuses_a_key_that_is_the_shell_escape() {
    let s = session(":bind !ls :vars\n!echo still-the-shell\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("'!ls' is not a usable key")
        .assert_stdout_contains("still-the-shell");
}

/// A key with no command after it is missing the command, not the key, on the
/// real `:bind` dispatch path.
#[test]
fn edge_bind_with_a_key_but_no_command_names_the_missing_command() {
    let s = session(":bind lonely\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("needs the command the key runs")
        .assert_stdout_lacks("needs a key and the command it runs");
}

/// A key may name a command that carries its own argument, and the whole
/// remainder reaches the command when the key is pressed.
#[test]
fn edge_bind_runs_a_command_with_an_argument() {
    let s = session("set x to 7\n:bind show :inspect x\nshow\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("x: 7")
        .assert_stdout_contains("Type: number");
}

/// A key is a shortcut like any other, so one key can reach a command through
/// another key.
#[test]
fn edge_bind_follows_another_bound_key() {
    let s = session("set x to 7\n:bind first :vars\n:bind second first\nsecond\n:quit\n");

    s.assert_exited_ok().assert_stdout_contains("Variables:");
}

/// `:pipe <command>` sends the last result to the command, shows both output
/// streams, and reports the command's own exit.
#[cfg(unix)]
#[test]
fn edge_pipe_runs_a_command_and_reports_output_and_exit() {
    let s = session(
        "set payload to \"phase120\"\npayload\n:pipe sort\n:pipe sort >/dev/null; exit 3\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("phase120")
        .assert_stdout_contains("exit code: 0")
        .assert_stdout_contains("exit code: 3");
}

/// A command that does not exist is the shell's own failure: a non-zero status
/// and a message rather than an empty success. The exact status and wording
/// belong to the host shell, so this test asserts only the shape every shell
/// gives a missing command.
#[cfg(unix)]
#[test]
fn edge_pipe_to_a_missing_command_reports_its_nonzero_status_and_message() {
    let s = session(
        "set payload to \"phase120\"\npayload\n:pipe redblue-no-such-command-phase-120\n:quit\n",
    );

    s.assert_exited_ok();
    let status = s
        .stdout
        .lines()
        .find_map(|line| {
            line.split_once("exit code: ")
                .map(|(_, value)| value.trim())
        })
        .expect("the pipe prints the command's exit code");
    assert_ne!(status, "0", "a missing command is a non-zero status");
    assert!(
        !s.stderr.trim().is_empty(),
        "the shell's message is reported on stderr: {:?}",
        s.stderr
    );
}

/// A bare `:pipe` is a usage error naming the command it needs, not a process
/// started with an empty command line.
#[cfg(unix)]
#[test]
fn edge_pipe_with_no_argument_is_a_usage_error_not_an_empty_command() {
    let s = session(":pipe\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :pipe <command>");
}

/// The help text must scope `:pipe` to read-only inspection. A session that
/// checked a file or ran a build with it is not a shell, and the command that
/// is a shell (`!<command>`) is named separately in the same help.
#[test]
fn help_scopes_pipe_to_read_only_inspection() {
    let s = session(":help\n:quit\n");

    s.assert_exited_ok();
    let pipe_line = s
        .stdout
        .lines()
        .find(|line| line.contains(":pipe <command>"))
        .expect("the help lists the :pipe signature");
    assert!(
        pipe_line.contains("read-only") && pipe_line.contains("not as a shell replacement"),
        "the :pipe description itself carries its scope: {pipe_line}"
    );
    assert!(
        s.stdout.contains("!<command>") && s.stdout.contains("host shell"),
        "the help names !<command> as the general host-shell escape:\n{}",
        s.stdout
    );
}

/// A command that reads its standard input gets the session's last result on
/// it, through the real `:pipe` dispatch rather than the helper alone. The
/// transform makes the assertion depend on the child receiving the bytes: the
/// bare `payload` line prints the lowercase value, so only a pipe that delivered
/// stdin can produce the uppercase result.
#[cfg(unix)]
#[test]
fn edge_pipe_to_a_command_that_reads_stdin_returns_what_it_wrote() {
    let s = session("set payload to \"phase120-stdin\"\npayload\n:pipe tr a-z A-Z\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("PHASE120-STDIN")
        .assert_stdout_contains("exit code: 0");
}

/// A command that reads stdin still needs something to read: with no last
/// result `:pipe cat` is a named error, and the session keeps the lines after
/// it rather than starting a process with an empty payload.
#[cfg(unix)]
#[test]
fn edge_pipe_to_a_stdin_command_without_a_last_result_names_it() {
    let s = session(":pipe cat\nset after to 1\nafter\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("last result")
        .assert_stdout_contains("= 1");
}

/// `.pipe` sends `_` to a command's stdin, and `.cd`/`.pwd`/`.ls` move and show
/// one session directory that `:load` also resolves against.
///
/// `sort` is used as the receiving command because it exists on every host this
/// runs on (`cat` does not exist on Windows), so the test exercises the same
/// pipe path there rather than being skipped.
#[test]
fn edge_pipe_cd_and_ls_use_the_session_directory() {
    let dir = scratch_dir().join("phase068-cd");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory should be creatable");
    std::fs::write(dir.join("loaded.rb"), "set loaded_from_cd to 68\n")
        .expect("the scratch file should be writable");

    let input = format!(
        "set payload to \"through-the-pipe\"\npayload\n.pipe sort\n.cd {}\n.pwd\n.ls\n:load loaded.rb\n:inspect loaded_from_cd\n:quit\n",
        dir.display()
    );
    let s = session(&input);

    s.assert_exited_ok()
        .assert_stdout_contains("through-the-pipe")
        .assert_stdout_contains("phase068-cd")
        .assert_stdout_contains("loaded.rb")
        .assert_stdout_contains("loaded_from_cd");
}

/// `:themes` lists every shipped theme and `:theme <name>` switches at runtime:
/// the very next program runs under the new palette with no restart.
#[test]
fn edge_themes_command_lists_themes_and_theme_switches_at_runtime() {
    let s = session(":themes\n:theme light\nsay \"after switch\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("dark")
        .assert_stdout_contains("light")
        .assert_stdout_contains("none")
        .assert_stdout_contains("Theme set to light.")
        .assert_stdout_contains("after switch")
        .assert_stdout_lacks("Unknown command 'themes'")
        .assert_stdout_lacks("Unknown command 'theme'");
}

/// A no-colour switch and a rejected name both leave the session usable: the
/// programs after them still run and print, and the rejection names the themes
/// that do exist instead of keeping the old palette silently.
#[test]
fn edge_unknown_and_no_colour_theme_leave_the_session_usable() {
    let s = session(
        ":theme none\nsay \"plain after none\"\n:theme solarized\nsay \"after unknown\"\n:quit\n",
    );

    s.assert_exited_ok()
        .assert_stdout_contains("Theme set to none.")
        .assert_stdout_contains("plain after none")
        .assert_stdout_contains("unknown theme 'solarized'")
        .assert_stdout_contains("dark, light, none")
        .assert_stdout_contains("after unknown")
        .assert_stdout_lacks("panicked");
}

/// A bare `:theme` is a missing-argument failure, not a silent listing and not
/// a switch to some default: it says what it needs, keeps the palette it had,
/// and the next program still runs and prints.
#[test]
fn edge_bare_theme_reports_the_missing_name_and_keeps_the_session_usable() {
    let s = session(":theme\nsay \"after missing name\"\n:quit\n");

    s.assert_exited_ok()
        .assert_stdout_contains("Usage: :theme <name>")
        .assert_stdout_contains("after missing name")
        .assert_stdout_lacks("Theme set to")
        .assert_stdout_lacks("panicked");
}

/// `.help` draws its command table inside a box-drawing card, so the menu is a
/// panel rather than a wall of text. The frame is Unicode when the terminal can
/// draw it.
#[test]
fn edge_help_renders_inside_a_unicode_card() {
    let s = session_with_env(
        ":help\n:quit\n",
        &[("REDBLUE_ASCII", "0"), ("TERM", "xterm-256color")],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("╭")
        .assert_stdout_contains("╰")
        .assert_stdout_contains("│")
        .assert_stdout_contains("Redblue REPL Commands:");
}

/// The same card degrades to ASCII when the terminal cannot draw the box
/// glyphs: `+`, `-` and `|`, and no Unicode frame anywhere in the output.
#[test]
fn edge_help_falls_back_to_an_ascii_card() {
    let s = session_with_env(
        ":help\n:quit\n",
        &[("REDBLUE_ASCII", "1"), ("TERM", "xterm-256color")],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("+- Redblue REPL Commands:")
        .assert_stdout_contains("\n+- Redblue REPL Commands:")
        .assert_stdout_lacks(">>> +-")
        .assert_stdout_lacks("╭")
        .assert_stdout_lacks("│")
        .assert_stdout_lacks("╰");
}

/// A card in a piped session starts on a line of its own.
///
/// The prompt is written before the line is read and a pipe does not echo the
/// Enter that ended it, so a card printed straight after the prompt put its
/// top-left corner after `>>> ` while every following row began at column zero —
/// a frame whose left border did not line up. The whole card has to start where
/// the terminal's next line starts.
#[test]
fn edge_a_piped_card_starts_on_a_fresh_line() {
    let s = session_with_env(
        ":help\n:vars\n:quit\n",
        &[("REDBLUE_ASCII", "0"), ("TERM", "xterm-256color")],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("\n╭")
        .assert_stdout_lacks(">>> ╭")
        .assert_stdout_lacks(">>> │");
    assert_eq!(
        s.count_stdout("\n╭"),
        2,
        "both the help and the vars card begin a line of their own\nstdout:\n{}",
        s.stdout
    );
}

/// `.vars` draws its bindings inside the same card, and with `NO_COLOR=1` the
/// frame and its content carry no ANSI escape at all.
#[test]
fn edge_vars_renders_inside_a_card_without_ansi_when_no_color() {
    let s = session_with_env(
        "set x to 41\n:vars\n:quit\n",
        &[
            ("NO_COLOR", "1"),
            ("REDBLUE_ASCII", "0"),
            ("TERM", "xterm-256color"),
        ],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("╭")
        .assert_stdout_contains("╰")
        .assert_stdout_contains("│   x = 41")
        .assert_stdout_lacks("\u{1b}[");
}

/// A text binding with an embedded newline is split into separate bordered rows
/// instead of letting the raw newline punch an unframed line through the card.
#[test]
fn edge_vars_frames_a_multiline_value_inside_the_card() {
    let s = session_with_env(
        "set s to \"a\\nb\"\n:vars\n:quit\n",
        &[
            ("NO_COLOR", "1"),
            ("REDBLUE_ASCII", "0"),
            ("TERM", "xterm-256color"),
        ],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("│   s = a")
        .assert_stdout_contains("│ b")
        .assert_stdout_contains("╰");
}

/// A text binding holding a bidi override is escaped by the card rather than
/// written raw, so `.vars` cannot let the value reorder the frame around it.
#[test]
fn edge_vars_escapes_a_bidi_override_inside_the_card() {
    let s = session_with_env(
        "set s to \"a\\u202E b\"\n:vars\n:quit\n",
        &[
            ("NO_COLOR", "1"),
            ("REDBLUE_ASCII", "0"),
            ("TERM", "xterm-256color"),
        ],
    );

    s.assert_exited_ok()
        .assert_stdout_contains("│   s = a\\u{202e} b")
        .assert_stdout_lacks("\u{202e}")
        .assert_stdout_contains("╰");
}
