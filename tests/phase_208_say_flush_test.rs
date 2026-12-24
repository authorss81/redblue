//! Phase 208 — flush already-executed `say` output before an uncaught failure.
//!
//! Both engines buffer `say` lines and emit them at the end of a run. A failure
//! must not discard the lines that ran before it, and the exit status must stay
//! non-zero.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use redblue::bytecode::vm::BytecodeVm;

fn parse_program(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should tokenize");
    redblue::parser::parse(tokens).expect("source should parse")
}

fn run_repl(input: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("rb REPL should start");
    {
        let mut stdin = child.stdin.take().expect("REPL stdin should be piped");
        stdin
            .write_all(input.as_bytes())
            .expect("REPL input should be writable");
    }
    child.wait_with_output().expect("rb REPL should finish")
}

fn project_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root()
        .join("target/tmp/phase-208-say-flush")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).expect("scratch dir should be removable");
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
    }
}

fn run_with_merged_output(mut command: Command, dir: &Path, name: &str) -> (ExitStatus, String) {
    let merged = dir.join(name);
    let file = fs::File::create(&merged).expect("merged output file should be creatable");
    let stderr_file = file
        .try_clone()
        .expect("merged output file should be clonable");
    let status = command
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(stderr_file))
        .status()
        .expect("rb should be runnable");
    let text = fs::read_to_string(&merged).expect("merged output should be UTF-8");
    (status, text)
}

fn run_tree_walker(dir: &Path, source: &str) -> std::process::Output {
    let file = dir.join("program.rbl");
    fs::write(&file, source).expect("source should be writable");
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&file)
        .output()
        .expect("rb should be runnable")
}

fn run_tree_walker_merged(dir: &Path, source: &str) -> (ExitStatus, String) {
    let file = dir.join("program.rbl");
    fs::write(&file, source).expect("source should be writable");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rb"));
    command.arg("run").arg(&file);
    run_with_merged_output(command, dir, "merged-tree-walker.out")
}

fn run_bytecode(dir: &Path, source: &str) -> std::process::Output {
    let file = dir.join("program.rbl");
    let compiled = dir.join("program.rbc");
    fs::write(&file, source).expect("source should be writable");
    let compile = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("compile")
        .arg(&file)
        .arg("-o")
        .arg(&compiled)
        .output()
        .expect("rb should be runnable");
    assert!(
        compile.status.success(),
        "rb compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(&compiled)
        .output()
        .expect("rb should be runnable")
}

fn run_bytecode_merged(dir: &Path, source: &str) -> (ExitStatus, String) {
    let file = dir.join("program.rbl");
    let compiled = dir.join("program.rbc");
    fs::write(&file, source).expect("source should be writable");
    let compile = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("compile")
        .arg(&file)
        .arg("-o")
        .arg(&compiled)
        .output()
        .expect("rb should be runnable");
    assert!(
        compile.status.success(),
        "rb compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_rb"));
    command.arg("vm").arg(&compiled);
    run_with_merged_output(command, dir, "merged-bytecode.out")
}

#[test]
fn edge_failure_after_one_said_line_flushes_output_before_diagnostic_on_both_engines() {
    let dir = scratch_dir("one-line");
    let source = "say \"x\"\nset y to 1 + \"a\"\n";

    let tree_output = run_tree_walker_merged(&dir, source);
    let bytecode_output = run_bytecode_merged(&dir, source);
    cleanup(&dir);

    for (engine, (status, merged)) in [("tree-walker", tree_output), ("bytecode", bytecode_output)]
    {
        let diagnostic = merged
            .find("RuntimeError: Cannot add non-numbers")
            .unwrap_or_else(|| {
                panic!("{engine}: the failure diagnostic must still be reported, got: {merged:?}")
            });
        assert!(
            diagnostic > "x\n".len() && merged.starts_with("x\n"),
            "{engine}: the said line must be flushed before the diagnostic, got: {merged:?}"
        );
        assert!(
            !status.success(),
            "{engine}: the failure must stay non-zero"
        );
    }
}

#[test]
fn edge_failure_after_several_said_lines_flushes_all_of_them_on_both_engines() {
    let dir = scratch_dir("several-lines");
    let source = "say \"a\"\nsay \"b\"\nsay \"c\"\nset y to 1 + \"a\"\n";

    let outputs = [
        ("tree-walker", run_tree_walker(&dir, source)),
        ("bytecode", run_bytecode(&dir, source)),
    ];
    cleanup(&dir);

    for (engine, out) in outputs {
        let stdout = String::from_utf8(out.stdout).expect("stdout is UTF-8");
        let stderr = String::from_utf8(out.stderr).expect("stderr is UTF-8");
        assert_eq!(
            stdout, "a\nb\nc\n",
            "{engine}: every prior line must be flushed"
        );
        assert!(
            stderr.contains("RuntimeError: Cannot add non-numbers"),
            "{engine}: the failure diagnostic must still be reported, got: {stderr}"
        );
        assert!(
            !out.status.success(),
            "{engine}: the failure must stay non-zero"
        );
    }
}

#[test]
fn edge_failure_before_any_say_prints_no_extra_blank_line_on_both_engines() {
    let dir = scratch_dir("no-output");
    let source = "set y to 1 + \"a\"\n";

    let outputs = [
        ("tree-walker", run_tree_walker(&dir, source)),
        ("bytecode", run_bytecode(&dir, source)),
    ];
    cleanup(&dir);

    for (engine, out) in outputs {
        let stdout = String::from_utf8(out.stdout).expect("stdout is UTF-8");
        let stderr = String::from_utf8(out.stderr).expect("stderr is UTF-8");
        assert_eq!(stdout, "", "{engine}: no prior output means no blank line");
        assert!(
            stderr.contains("RuntimeError: Cannot add non-numbers"),
            "{engine}: the failure diagnostic must still be reported, got: {stderr}"
        );
        assert!(
            !out.status.success(),
            "{engine}: the failure must stay non-zero"
        );
    }
}

#[test]
fn edge_uncaught_failure_is_produced_on_both_engines() {
    let source = "say \"x\"\nset y to 1 + \"a\"\n";

    let walked = redblue::run_source(source);
    assert!(
        walked.is_err(),
        "tree-walker must report the uncaught failure, got: {walked:?}"
    );

    let chunk = redblue::compile_source(source).expect("the program compiles");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let bytecode = vm.run(&chunk);
    assert!(
        bytecode.is_err(),
        "bytecode engine must report the uncaught failure, got: {bytecode:?}"
    );
}

const ECHO_PROBE_ENV: &str = "RB_PHASE_208_ECHO_PROBE";
const ECHO_PROBE_BEGIN: &str = "RB-PHASE-208-ECHO-PROBE-BEGIN";
const ECHO_PROBE_END: &str = "RB-PHASE-208-ECHO-PROBE-END";
const ECHO_TEST_NAME: &str = "edge_echo_off_silences_host_but_keeps_buffered_say_lines_on_failure";

#[test]
fn edge_echo_off_silences_host_but_keeps_buffered_say_lines_on_failure() {
    if std::env::var_os(ECHO_PROBE_ENV).is_some() {
        let source = "say \"x\"\nset y to 1 + \"a\"\n";
        let chunk = redblue::compile_source(source).expect("the program compiles");
        let mut vm = BytecodeVm::new();
        vm.set_echo(false);

        println!("\n{ECHO_PROBE_BEGIN}");
        let result = vm.run(&chunk);
        assert!(
            result.is_err(),
            "the failure must still be reported, got: {result:?}"
        );
        assert_eq!(
            vm.take_output(),
            vec!["x".to_string()],
            "echo off must still retain the buffered say line"
        );
        println!("{ECHO_PROBE_END}");
        return;
    }

    let output = Command::new(std::env::current_exe().expect("test binary should have a path"))
        .args(["--exact", "--nocapture", "--test-threads=1", ECHO_TEST_NAME])
        .env(ECHO_PROBE_ENV, "1")
        .output()
        .expect("echo probe child should be runnable");
    assert!(
        output.status.success(),
        "echo probe child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let said = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = said.lines().collect();
    let begin = lines
        .iter()
        .position(|line| *line == ECHO_PROBE_BEGIN)
        .unwrap_or_else(|| panic!("echo probe never reached its begin marker: {said:?}"));
    let end = lines[begin..]
        .iter()
        .position(|line| *line == ECHO_PROBE_END)
        .map(|offset| begin + offset)
        .unwrap_or_else(|| panic!("echo probe never reached its end marker: {said:?}"));
    assert!(
        lines[begin + 1..end].is_empty(),
        "echo off must write no bytes to the host, got: {:?}",
        &lines[begin + 1..end]
    );
}

const QUIET_PROBE_ENV: &str = "RB_PHASE_208_QUIET_PROBE";
const QUIET_PROBE_BEGIN: &str = "RB-PHASE-208-QUIET-PROBE-BEGIN";
const QUIET_PROBE_END: &str = "RB-PHASE-208-QUIET-PROBE-END";
const QUIET_TEST_NAME: &str =
    "edge_run_quietly_silences_host_but_keeps_buffered_say_lines_on_failure";

#[test]
fn edge_run_quietly_silences_host_but_keeps_buffered_say_lines_on_failure() {
    let source = "say \"x\"\nset y to 1 + \"a\"\n";

    if std::env::var_os(QUIET_PROBE_ENV).is_some() {
        let program = parse_program(source);
        let mut vm = redblue::Vm::new();

        println!("\n{QUIET_PROBE_BEGIN}");
        let result = vm.run_quietly(&program);
        println!("{QUIET_PROBE_END}");
        assert!(
            result.is_err(),
            "run_quietly must still report the failure, got: {result:?}"
        );
        assert_eq!(
            vm.take_output(),
            vec!["x".to_string()],
            "run_quietly must still retain the buffered say line"
        );
        return;
    }

    let program = parse_program(source);
    let mut vm = redblue::Vm::new();
    let result = vm.run_quietly(&program);
    assert!(
        result.is_err(),
        "the tree-walker must report the uncaught failure, got: {result:?}"
    );
    assert_eq!(
        vm.take_output(),
        vec!["x".to_string()],
        "the tree-walker must retain the buffered say line"
    );

    let output = Command::new(std::env::current_exe().expect("test binary should have a path"))
        .args([
            "--exact",
            "--nocapture",
            "--test-threads=1",
            QUIET_TEST_NAME,
        ])
        .env(QUIET_PROBE_ENV, "1")
        .output()
        .expect("quiet probe child should be runnable");
    assert!(
        output.status.success(),
        "quiet probe child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let said = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = said.lines().collect();
    let begin = lines
        .iter()
        .position(|line| *line == QUIET_PROBE_BEGIN)
        .unwrap_or_else(|| panic!("quiet probe never reached its begin marker: {said:?}"));
    let end = lines[begin..]
        .iter()
        .position(|line| *line == QUIET_PROBE_END)
        .map(|offset| begin + offset)
        .unwrap_or_else(|| panic!("quiet probe never reached its end marker: {said:?}"));
    assert!(
        lines[begin + 1..end].is_empty(),
        "run_quietly must write no bytes to the host, got: {:?}",
        &lines[begin + 1..end]
    );
}

#[test]
fn edge_repl_reports_an_errored_lines_say_output_once_on_both_engines() {
    let source = "say \"x\"\nset y to 1 + \"a\"\n";
    let outputs = [
        ("tree-walker", run_repl(&format!("{source}:quit\n"))),
        (
            "bytecode",
            run_repl(&format!(".vm bytecode\n{source}:quit\n")),
        ),
    ];

    for (engine, output) in outputs {
        let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
        let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
        let said_lines = stdout
            .lines()
            .filter(|line| {
                let trimmed = line.trim_end();
                trimmed == "x" || trimmed.ends_with(">>> x")
            })
            .count();
        assert_eq!(
            said_lines, 1,
            "{engine}: an errored line's say output must appear exactly once \
             in the REPL\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains("RuntimeError: Cannot add non-numbers"),
            "{engine}: the REPL must still report the failure\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}
