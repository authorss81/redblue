//! Tiered standard-library profiles: `core` is the small, stable surface and
//! `full` is the default every existing program gets.
//!
//! The profile is selected per run. A call into an optional module under `core`
//! must fail with a message naming the module and the profile, not with a
//! generic missing-function error, and an unknown profile flag must be refused
//! rather than silently selecting the default.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::stdlib::{self, StdlibProfile};
use redblue::Error;

fn core_contains(name: &str) -> bool {
    stdlib::builtins_for(StdlibProfile::Core).contains_key(name)
}

#[test]
fn core_profile_binds_core_modules_and_omits_optional_ones() {
    for name in [
        "files_read",
        "files_write",
        "json_parse",
        "json_stringify",
        "uppercase",
        "sqrt",
    ] {
        assert!(core_contains(name), "core profile should bind {name}");
    }
    for name in [
        "regex_match",
        "network_get",
        "time_now",
        "csv_parse",
        "matrix_zeros",
        "uuid_generate",
    ] {
        assert!(
            !core_contains(name),
            "core profile must not bind optional {name}"
        );
    }
}

#[test]
fn full_profile_is_the_default_and_keeps_every_module() {
    let full = stdlib::builtins();
    let explicit = stdlib::builtins_for(StdlibProfile::Full);
    assert_eq!(full.len(), explicit.len());
    for name in ["regex_match", "network_get", "time_now", "csv_parse"] {
        assert!(
            full.contains_key(name),
            "default profile should bind {name}"
        );
    }
}

#[test]
fn core_profile_runs_its_core_surface_cleanly() {
    for (source, expected) in [
        ("uppercase(\"hello\")", "HELLO"),
        ("sqrt(9)", "3"),
        ("json.stringify(1)", "1"),
        ("files.exists(\"definitely-not-here\")", "no"),
    ] {
        let value =
            redblue::run_source_value_in_with_profile(source, Path::new("."), StdlibProfile::Core)
                .unwrap_or_else(|error| panic!("core profile failed on {source}: {error:?}"));
        assert_eq!(
            value.to_string(),
            expected,
            "core profile computed the wrong value for {source}"
        );
    }
}

#[test]
fn edge_core_profile_reports_a_disabled_optional_module_by_name() {
    let result = redblue::run_source_in_with_profile(
        "say regex.is_match(\"abc\", \"a\")",
        Path::new("."),
        StdlibProfile::Core,
    );
    match result {
        Err(Error::Runtime(message, _)) => {
            let message = message.to_lowercase();
            assert!(
                message.contains("regex"),
                "message should name regex: {message}"
            );
            assert!(
                message.contains("core"),
                "message should name core: {message}"
            );
        }
        other => panic!("expected a runtime profile error, got {other:?}"),
    }
}

#[test]
fn edge_unknown_profile_flag_is_refused_with_the_valid_names() {
    for flag in ["", "turbo", "CORE ", "--core"] {
        let error = StdlibProfile::parse(flag).expect_err("unknown profile must be refused");
        assert!(
            error.contains("core") && error.contains("full"),
            "error should list the valid profiles: {error}"
        );
    }
}

#[test]
fn edge_profile_names_parse_case_insensitively() {
    assert_eq!(StdlibProfile::parse("core").unwrap(), StdlibProfile::Core);
    assert_eq!(StdlibProfile::parse("FULL").unwrap(), StdlibProfile::Full);
}

#[test]
fn edge_core_profile_lets_a_user_function_shadow_a_disabled_module_name() {
    let source =
        "to csv_parse(text)\n    give back \"user:\" + text\nend\ngive back csv_parse(\"x\")\n";
    let value =
        redblue::run_source_value_in_with_profile(source, Path::new("."), StdlibProfile::Core)
            .expect("a user function named like an omitted module member must run");
    assert_eq!(value.to_string(), "user:x");
}

#[test]
fn edge_core_profile_lets_a_declared_module_use_a_disabled_module_name() {
    let source = "module csv\n    to parse(text)\n        give back \"local:\" + text\n    end\n    export all\nend\ngive back csv.parse(\"x\")\n";
    let value =
        redblue::run_source_value_in_with_profile(source, Path::new("."), StdlibProfile::Core)
            .expect("a module the program declares may use a stdlib module's name under core");
    assert_eq!(value.to_string(), "local:x");
}

#[test]
fn edge_core_profile_lets_an_imported_module_use_a_disabled_module_name() {
    let root = scratch_module_root(
        "tree-import-csv",
        "csv",
        "to parse(text)\n    give back \"local:\" + text\nend\n",
    );
    let value = redblue::run_source_value_in_with_profile(
        "import csv\ngive back csv.parse(\"x\")\n",
        &root,
        StdlibProfile::Core,
    );
    let _ = fs::remove_dir_all(&root);
    let value = value.expect(
        "an imported module the program supplies may use a stdlib module's name under core",
    );
    assert_eq!(value.to_string(), "local:x");
}

#[test]
fn core_profile_bytecode_vm_binds_core_and_refuses_optional_modules() {
    let chunk = compile_source("give back sqrt(9)\n").expect("core program should compile");
    let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
    let value = vm
        .run(&chunk)
        .expect("core program should run on the bytecode VM");
    assert_eq!(value.to_string(), "3");

    let chunk = compile_source("say regex.is_match(\"abc\", \"a\")\n")
        .expect("the disabled-module call should compile");
    let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
    match vm.run(&chunk) {
        Err(Error::Runtime(message, _)) => {
            let message = message.to_lowercase();
            assert!(
                message.contains("regex"),
                "message should name regex: {message}"
            );
            assert!(
                message.contains("core"),
                "message should name core: {message}"
            );
        }
        other => panic!("expected a runtime profile error, got {other:?}"),
    }
}

#[test]
fn edge_core_profile_bytecode_vm_lets_a_user_function_shadow_a_disabled_module_name() {
    let source =
        "to csv_parse(text)\n    give back \"user:\" + text\nend\ngive back csv_parse(\"x\")\n";
    let chunk = compile_source(source).expect("the user function should compile");
    let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
    let value = vm
        .run(&chunk)
        .expect("a user function named like an omitted module member must run on the bytecode VM");
    assert_eq!(value.to_string(), "user:x");
}

#[test]
fn edge_core_profile_bytecode_vm_lets_an_imported_module_use_a_disabled_module_name() {
    let root = scratch_module_root(
        "vm-import-csv",
        "csv",
        "to parse(text)\n    give back \"local:\" + text\nend\n",
    );
    let source = "import csv\ngive back csv.parse(\"x\")\n";
    let chunk = compile_source(source).expect("the import should compile");
    let mut vm = BytecodeVm::new_in_with_profile(&root, StdlibProfile::Core);
    let value = vm
        .run(&chunk)
        .expect("an imported module on the bytecode VM may use a disabled module's name");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(value.to_string(), "local:x");
}

/// What a child run of the `rb` binary produced.
struct CliRun {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs the real binary with `args` (without the program name), so the
/// `rb run --profile` dispatch in `run_cli` is exercised end to end.
fn run_rb(args: &[&str]) -> CliRun {
    let out = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("the rb binary should run");
    CliRun {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// A scratch program under `target/tmp/`, unique per process and call.
fn scratch_program(tag: &str, source: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/stdlib-profile");
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    let path = dir.join(format!("{tag}-{}-{serial}.rb", std::process::id()));
    fs::write(&path, source).expect("scratch program should be writable");
    path
}

/// A scratch module tree under `target/tmp/`, unique per process and call, with
/// `modules/<module>.rbl` holding `source`.
fn scratch_module_root(tag: &str, module: &str, source: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/stdlib-profile")
        .join(format!("{tag}-{}-{serial}", std::process::id()));
    let modules = root.join("modules");
    fs::create_dir_all(&modules).expect("scratch module directory should be creatable");
    fs::write(modules.join(format!("{module}.rbl")), source)
        .expect("scratch module should be writable");
    root
}

#[test]
fn edge_cli_profile_flag_without_a_file_is_refused() {
    let run = run_rb(&["run", "--profile", "core"]);
    assert!(
        !run.success,
        "`rb run --profile core` with no file should exit non-zero"
    );
    assert!(
        run.stderr.contains("needs a profile and a file"),
        "the refusal should explain what is missing: {}",
        run.stderr
    );
}

#[test]
fn edge_cli_empty_profile_value_is_refused() {
    let program = scratch_program("empty-profile", "say \"should not run\"\n");
    let run = run_rb(&["run", "--profile", "", program.to_str().unwrap()]);
    let _ = fs::remove_file(&program);
    assert!(!run.success, "an empty profile must not select a default");
    assert!(
        run.stderr.contains("core") && run.stderr.contains("full"),
        "the refusal should list the valid profiles: {}",
        run.stderr
    );
}

#[test]
fn edge_cli_equals_profile_flag_runs_the_file() {
    let program = scratch_program("equals-profile", "say uppercase(\"hello\")\n");
    let flag = "--profile=core";
    let run = run_rb(&["run", flag, program.to_str().unwrap()]);
    let _ = fs::remove_file(&program);
    assert!(run.success, "`{flag}` should run the file: {}", run.stderr);
    assert_eq!(run.stdout, "HELLO\n");
}

#[test]
fn edge_cli_profile_flag_accepts_arguments_after_the_file() {
    let program = scratch_program("profile-args", "say uppercase(\"hello\")\n");
    let run = run_rb(&[
        "run",
        "--profile",
        "core",
        program.to_str().unwrap(),
        "arg-one",
    ]);
    let _ = fs::remove_file(&program);
    assert!(
        run.success,
        "`rb run --profile core <file> <arg>` should run: {}",
        run.stderr
    );
    assert_eq!(
        run.stdout, "HELLO\n",
        "the file must still be read from the argument after the profile"
    );
}

#[test]
fn edge_cli_profile_flag_passes_program_arguments() {
    let program = scratch_program("profile-argv", "say sys.argv()[0]\n");
    let run = run_rb(&[
        "run",
        "--profile",
        "full",
        program.to_str().unwrap(),
        "arg-one",
    ]);
    let _ = fs::remove_file(&program);
    assert!(
        run.success,
        "`rb run --profile full <file> <arg>` should run: {}",
        run.stderr
    );
    assert_eq!(
        run.stdout, "arg-one\n",
        "arguments after the file should reach the program"
    );
}

#[test]
fn edge_cli_profile_flag_after_the_file_is_refused() {
    for flag in [
        vec!["--profile", "core"],
        vec!["--profile=core"],
        vec!["arg-one", "--profile", "core"],
    ] {
        let program = scratch_program("late-profile", "say uppercase(\"hello\")\n");
        let mut args = vec!["run", program.to_str().unwrap()];
        args.extend(flag.iter().copied());
        let run = run_rb(&args);
        let _ = fs::remove_file(&program);
        assert!(
            !run.success,
            "a `--profile` after the file must be refused: {flag:?} -> {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("before the file"),
            "the refusal should say where `--profile` belongs: {}",
            run.stderr
        );
        assert!(
            !run.stdout.contains("HELLO"),
            "the file must not run under a latched profile: {}",
            run.stdout
        );
    }
}

#[test]
fn edge_cli_unknown_profile_flag_is_refused() {
    let program = scratch_program("unknown-profile", "say \"should not run\"\n");
    let run = run_rb(&["run", "--profile", "turbo", program.to_str().unwrap()]);
    let _ = fs::remove_file(&program);
    assert!(
        !run.success,
        "an unknown profile must exit non-zero rather than run the file"
    );
    assert!(
        run.stderr.contains("core") && run.stderr.contains("full"),
        "the refusal should list the valid profiles: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("should not run"),
        "the file must not run under an unknown profile: {}",
        run.stdout
    );
}
