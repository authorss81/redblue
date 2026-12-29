//! Phase 213 — the default CLI execution engine is the bytecode VM with
//! OSR/JIT tiering, and `--interpreter` selects the tree-walking fallback.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root()
        .join("target/tmp/phase-213-default-engine")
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

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("rb should be runnable")
}

#[test]
fn edge_run_accepts_interpreter_fallback_and_matches_default_output() {
    let dir = scratch_dir("interpreter-flag");
    let file = dir.join("program.rbl");
    fs::write(&file, "say 1 + 2\n").expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        default.status.success(),
        "default rb run failed: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        interpreter.status.success(),
        "rb run --interpreter must be accepted and succeed: {}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
    assert_eq!(default.stdout, b"3\n");
    assert_eq!(default.stdout, interpreter.stdout);
}

#[test]
fn edge_run_default_and_interpreter_flush_say_and_match_error_span() {
    let dir = scratch_dir("error-parity");
    let file = dir.join("failing.rbl");
    fs::write(&file, "say \"before\"\nset total to 1 + \"x\"\n")
        .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        !default.status.success(),
        "the default engine must exit non-zero on an uncaught runtime error"
    );
    assert!(
        !interpreter.status.success(),
        "the interpreter must exit non-zero on the same error"
    );
    assert_eq!(
        default.stdout, b"before\n",
        "the line said before the failure must flush on the default engine"
    );
    assert_eq!(default.stdout, interpreter.stdout);
    assert_eq!(
        String::from_utf8_lossy(&default.stderr),
        String::from_utf8_lossy(&interpreter.stderr),
        "bytecode and interpreter diagnostics must cite the same location"
    );
    let stderr = String::from_utf8_lossy(&default.stderr);
    assert!(
        stderr.contains("RuntimeError: Cannot add non-numbers")
            && stderr.contains("failing.rbl:2:1"),
        "the diagnostic must carry the source span, got: {stderr}"
    );
}

#[test]
fn edge_run_rejects_interpreter_after_file_and_passes_it_after_separator() {
    let dir = scratch_dir("argument-passthrough");
    let file = dir.join("args.rbl");
    fs::write(&file, "say sys.argv()\n").expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let refused = run(&["run", path, "--interpreter"], &dir);
    let passed = run(&["run", path, "--", "--interpreter"], &dir);
    cleanup(&dir);

    assert!(
        !refused.status.success(),
        "a misspelled flag after the file must be refused without --"
    );
    let refused_stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        refused_stderr.contains("--interpreter") && refused_stderr.contains("before the file"),
        "the refusal must explain where --interpreter belongs: {refused_stderr}"
    );
    assert!(
        passed.status.success(),
        "the program must receive --interpreter after --: {}",
        String::from_utf8_lossy(&passed.stderr)
    );
    assert_eq!(passed.stdout, b"[--interpreter]\n");
}

#[test]
fn edge_test_default_engine_reports_same_failure_as_interpreter() {
    let dir = scratch_dir("test-failure-parity");
    let file = dir.join("failing_test.rbl");
    fs::write(&file, "test \"fails\"\n    expect 1 to be 2\nend\n")
        .expect("test should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["test", path], &dir);
    let interpreter = run(&["test", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        !default.status.success(),
        "a failing test must exit non-zero on the default engine"
    );
    assert!(
        !interpreter.status.success(),
        "a failing test must exit non-zero on the interpreter"
    );
    let default_out = String::from_utf8_lossy(&default.stdout);
    let interpreter_out = String::from_utf8_lossy(&interpreter.stdout);
    assert!(
        default_out.contains("1 total, 0 passed, 1 failed")
            && default_out.contains("Values not equal"),
        "the default engine must report the failing assertion, got: {default_out}"
    );
    assert_eq!(default_out, interpreter_out);
}

#[test]
fn edge_run_default_engine_resolves_package_imports_and_sandbox() {
    let dir = scratch_dir("package-import");
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(dir.join("modules/Helper.rbl"), "set HELPER_VALUE to 42\n")
        .expect("module should be writable");
    let program = "import Helper\nsay HELPER_VALUE\n";
    let file = dir.join("main.rbl");
    fs::write(&file, program).expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    let denied = dir.join("denied.txt");
    let sandboxed = dir.join("sandbox.rbl");
    fs::write(
        &sandboxed,
        format!(
            "files.write(\"{}\", \"no\")\n",
            denied.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .expect("sandbox program should be writable");
    let sandbox_path = sandboxed.to_str().expect("utf-8 path");
    let refused = run(&["run", "--allow-read", sandbox_path], &dir);

    assert!(
        default.status.success(),
        "default rb run must resolve package modules: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert_eq!(default.stdout, b"42\n");
    assert_eq!(default.stdout, interpreter.stdout);
    assert!(
        !refused.status.success(),
        "--allow-read must deny writes on the default bytecode engine"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("PermissionError"),
        "the sandbox refusal must stay a PermissionError, got: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    cleanup(&dir);
}

#[test]
fn edge_unbound_set_property_is_noop_and_does_not_hide_value_failure() {
    let dir = scratch_dir("unbound-set-property");
    let noop = dir.join("noop.rbl");
    fs::write(
        &noop,
        "set Person.name to \"Alice\"\nset Person.age to 30\nsay \"ok\"\n",
    )
    .expect("program should be writable");
    let failing_value = dir.join("failing_value.rbl");
    fs::write(&failing_value, "set Missing.field to 1 + \"x\"\n")
        .expect("program should be writable");
    let bad_load = dir.join("bad_load.rbl");
    fs::write(&bad_load, "say Missing\n").expect("program should be writable");
    let noop_path = noop.to_str().expect("utf-8 path");
    let failing_path = failing_value.to_str().expect("utf-8 path");
    let bad_load_path = bad_load.to_str().expect("utf-8 path");

    let default_noop = run(&["run", noop_path], &dir);
    let interpreter_noop = run(&["run", "--interpreter", noop_path], &dir);
    let default_failing = run(&["run", failing_path], &dir);
    let interpreter_failing = run(&["run", "--interpreter", failing_path], &dir);
    let default_bad_load = run(&["run", bad_load_path], &dir);
    cleanup(&dir);

    assert!(
        default_noop.status.success(),
        "default engine must match the interpreter's no-op for an unbound property target: {}",
        String::from_utf8_lossy(&default_noop.stderr)
    );
    assert!(interpreter_noop.status.success());
    assert_eq!(default_noop.stdout, b"ok\n");
    assert_eq!(default_noop.stdout, interpreter_noop.stdout);

    assert!(
        !default_failing.status.success() && !interpreter_failing.status.success(),
        "the value expression must still fail on both engines"
    );
    let default_err = String::from_utf8_lossy(&default_failing.stderr);
    let interpreter_err = String::from_utf8_lossy(&interpreter_failing.stderr);
    assert!(
        default_err.contains("RuntimeError: Cannot add non-numbers")
            && interpreter_err.contains("RuntimeError: Cannot add non-numbers"),
        "the missing target must not hide the failing value: default={default_err:?}, interpreter={interpreter_err:?}"
    );
    assert!(
        !default_bad_load.status.success(),
        "a plain load of an unbound variable must still fail"
    );
    assert!(
        String::from_utf8_lossy(&default_bad_load.stderr).contains("Unknown variable 'Missing'"),
        "the receiver tolerance must not leak to ordinary loads: {}",
        String::from_utf8_lossy(&default_bad_load.stderr)
    );
}
