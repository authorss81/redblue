//! End-to-end tests for the `rb debug <file>` command.
//!
//! Each test runs the real binary with a program and a scripted terminal, then
//! asserts on what the command printed. The command is only real if a user can
//! set a breakpoint, stop, inspect and resume without a REPL around it.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SESSION_LIMIT: Duration = Duration::from_secs(20);

static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

struct Outcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn scratch_program(source: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/debug-cli");
    std::fs::create_dir_all(&dir).expect("the scratch directory should be creatable");
    let unique = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("probe-{}-{}.rb", std::process::id(), unique));
    std::fs::write(&path, source).expect("the scratch program should be writable");
    path
}

fn invoke(args: &[String], input: &str) -> Outcome {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the rb binary should start");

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
                let _ = errors.join();
                panic!(
                    "rb debug did not finish within {:?} for args {:?}",
                    SESSION_LIMIT, args
                );
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };

    writer.join().expect("the writer thread should not panic");
    Outcome {
        code: status.code(),
        stdout: reader.join().expect("the reader thread should not panic"),
        stderr: errors.join().expect("the error thread should not panic"),
    }
}

fn read_all(pipe: &mut impl Read) -> String {
    let mut buf = Vec::new();
    let _ = pipe.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn debug_stops_at_a_breakpoint_and_continues() {
    let path = scratch_program("set x to 1\nset y to x + 1\nsay y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "2".to_string(),
        ],
        "c\n",
    );

    assert_eq!(
        out.code,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "the breakpoint on line 2 should stop the program:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("x = 1"),
        "the stopped frame should show the local binding:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('2'),
        "continuing should run the rest of the program:\n{}",
        out.stdout
    );
}

#[test]
fn debug_short_break_flag_stops_the_program() {
    let path = scratch_program("set x to 1\nset y to x + 1\nsay y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "-b".to_string(),
            "2".to_string(),
        ],
        "c\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "`-b 2` should arm line 2:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('2'),
        "continuing should run the rest of the program:\n{}",
        out.stdout
    );
}

#[test]
fn debug_equals_break_spelling_stops_the_program() {
    let path = scratch_program("set x to 1\nset y to x + 1\nsay y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break=2".to_string(),
        ],
        "c\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "`--break=2` should arm line 2:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('2'),
        "continuing should run the rest of the program:\n{}",
        out.stdout
    );
}

#[test]
fn debug_next_steps_one_line_at_a_time() {
    let path = scratch_program("set a to 1\nset b to 2\nsay a + b\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "-b".to_string(),
            "1".to_string(),
        ],
        "n\nn\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert_eq!(
        count(&out.stdout, "Stopped at line"),
        3,
        "next should stop on all three lines:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('3'),
        "the program should still finish:\n{}",
        out.stdout
    );
}

#[test]
fn debug_evaluates_an_expression_at_a_pause_point() {
    let path = scratch_program("set x to 1\nset y to x + 1\nsay y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "2".to_string(),
        ],
        "p x + 10\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("= 11"),
        "`p x + 10` should evaluate against the stopped frame:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_with_zero_breakpoints_runs_to_completion() {
    let path = scratch_program("say \"finished\"\n");
    let out = invoke(
        &["debug".to_string(), path.to_string_lossy().into_owned()],
        "",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("finished"),
        "the program should run without a breakpoint:\n{}",
        out.stdout
    );
    assert_eq!(
        count(&out.stdout, "Stopped at line"),
        0,
        "no breakpoint means no stop:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_inspects_a_nested_call_stack() {
    let path = scratch_program(
        "to inner(n)\n    say n\n    give back n\nend\n\nto outer()\n    give back inner(5)\nend\n\nsay outer()\n",
    );
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "2".to_string(),
        ],
        "stack\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Call stack"),
        "`stack` should print the call stack:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("inner") && out.stdout.contains("outer"),
        "the stack should name the nested frames:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_rejects_an_invalid_breakpoint_cleanly() {
    let path = scratch_program("say \"never\"\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "0".to_string(),
        ],
        "",
    );

    assert_ne!(
        out.code,
        Some(0),
        "an invalid breakpoint must fail the command"
    );
    assert!(
        out.stderr.to_ascii_lowercase().contains("line"),
        "the diagnostic should name the line problem:\n{}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("panicked"),
        "an invalid breakpoint must not panic:\n{}",
        out.stderr
    );
}

#[test]
fn edge_debug_reports_an_unknown_command_without_panicking() {
    let path = scratch_program("set x to 1\nsay x\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "1".to_string(),
        ],
        "bogus\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Unknown debug command"),
        "an unknown command should be reported:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("panicked"),
        "an unknown command must not panic:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_reports_a_runtime_failure_inside_the_session() {
    let path = scratch_program("set items to [1]\nsay items[5]\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "1".to_string(),
        ],
        "c\n",
    );

    assert_ne!(
        out.code,
        Some(0),
        "the program's failure should reach the exit code"
    );
    assert!(
        out.stderr.contains("Error"),
        "the runtime failure should be reported:\n{}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("panicked"),
        "a runtime failure inside a debug session must not panic:\n{}",
        out.stderr
    );
}

#[test]
fn edge_debug_step_into_enters_a_nested_call() {
    let path = scratch_program(
        "to inner(n)\n    say n\n    give back n\nend\n\nto outer()\n    give back inner(5)\nend\n\nsay outer()\n",
    );
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "10".to_string(),
        ],
        "s\ns\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Stopped at line 7"),
        "the first step should enter outer:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "the second step should enter inner:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_rejects_a_breakpoint_past_the_end() {
    let path = scratch_program("say \"short\"\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "99".to_string(),
        ],
        "",
    );

    assert_ne!(out.code, Some(0), "a breakpoint past the file must fail");
    assert!(
        out.stderr.contains("past the end"),
        "the diagnostic should say the line is past the end:\n{}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("panicked"),
        "a breakpoint past the file must not panic:\n{}",
        out.stderr
    );
}

#[test]
fn edge_debug_rejects_an_unknown_flag() {
    let path = scratch_program("say \"x\"\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--bogus".to_string(),
        ],
        "",
    );

    assert_ne!(out.code, Some(0), "an unknown flag must fail the command");
    assert!(
        out.stderr.contains("does not take"),
        "the diagnostic should name the unknown flag:\n{}",
        out.stderr
    );
}

#[test]
fn edge_debug_empty_program_runs_cleanly() {
    let path = scratch_program("");
    let out = invoke(
        &["debug".to_string(), path.to_string_lossy().into_owned()],
        "",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.trim().is_empty(),
        "an empty program should print nothing:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_evaluates_a_type_mismatch_as_an_error() {
    let path = scratch_program("set x to 1\nsay x\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "2".to_string(),
        ],
        "p x[0]\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Error:"),
        "indexing a number should be a reported error:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("panicked"),
        "a type mismatch in an expression must not panic:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_break_and_delete_round_trip() {
    let path = scratch_program("set x to 1\nset y to 2\nsay x + y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "1".to_string(),
        ],
        "b 2\nc\nd 2\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Breakpoint set on line 2."),
        "`b 2` should report the breakpoint it set:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "the interactive breakpoint should stop the program:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Breakpoint removed from line 2."),
        "`d 2` should report the breakpoint it removed:\n{}",
        out.stdout
    );
    assert_eq!(
        count(&out.stdout, "Stopped at line"),
        2,
        "the removed breakpoint should not stop the program again:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('3'),
        "the program should still finish:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_quit_resumes_to_the_end() {
    let path = scratch_program("set x to 1\nsay x\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "1".to_string(),
        ],
        "q\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert_eq!(
        count(&out.stdout, "Stopped at line"),
        1,
        "`q` should stop at the breakpoint it was typed at:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('1'),
        "`q` should resume the program rather than abort it:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_print_evaluation_has_a_step_limit() {
    let path = scratch_program(
        "to spin()\n    while yes\n        set x to 1\n    end\nend\n\nsay \"start\"\n",
    );
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "7".to_string(),
        ],
        "p spin()\nc\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Step budget"),
        "a runaway `p` expression should hit the evaluation step cap:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with("start"),
        "the debug session should keep going after the capped evaluation:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_duplicate_breakpoint_spellings_keep_the_breakpoint() {
    let path = scratch_program("set x to 1\nset y to 2\nsay x + y\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "2".to_string(),
            "-b".to_string(),
            "2".to_string(),
        ],
        "c\n",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Stopped at line 2"),
        "naming the same line twice must leave it armed rather than toggle it off:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('3'),
        "the program should still finish:\n{}",
        out.stdout
    );
}

#[test]
fn edge_debug_matches_run_at_the_call_depth_limit() {
    let path =
        scratch_program("to recurse(n)\n    give back recurse(n + 1)\nend\n\nsay recurse(0)\n");
    let path_arg = path.to_string_lossy().into_owned();
    let run = invoke(&["run".to_string(), path_arg.clone()], "");
    let debug = invoke(&["debug".to_string(), path_arg], "");

    assert_ne!(
        run.code,
        Some(0),
        "rb run should stop at the call-depth limit rather than crash"
    );
    assert_eq!(
        debug.code, run.code,
        "rb debug should fail the same way rb run does\nrun stderr:\n{}\ndebug stderr:\n{}",
        run.stderr, debug.stderr
    );
    assert!(
        debug.stderr.contains("Maximum call depth"),
        "the depth-limit error should be reported by the debugger:\n{}",
        debug.stderr
    );
    assert!(
        !debug.stderr.contains("panicked")
            && !debug.stderr.to_ascii_lowercase().contains("overflow"),
        "reaching the limit must be a clean error, not a crash:\n{}",
        debug.stderr
    );
}

#[test]
fn edge_debug_eof_at_a_stop_reports_and_continues() {
    let path = scratch_program("set x to 1\nsay x\n");
    let out = invoke(
        &[
            "debug".to_string(),
            path.to_string_lossy().into_owned(),
            "--break".to_string(),
            "1".to_string(),
        ],
        "",
    );

    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("Input closed; continuing."),
        "losing input at a stop should be reported:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim_end().ends_with('1'),
        "the program should still run to its end after EOF:\n{}",
        out.stdout
    );
}
