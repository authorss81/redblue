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

#[test]
fn edge_run_default_engine_reports_statement_runtime_column() {
    let dir = scratch_dir("runtime-column-drift");
    let file = dir.join("indented.rbl");
    fs::write(
        &file,
        "to failing()\n    set total to 1 + \"x\"\nend\nfailing()\n",
    )
    .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        !default.status.success() && !interpreter.status.success(),
        "both engines must fail on the same runtime error"
    );
    let default_err = String::from_utf8_lossy(&default.stderr);
    let interpreter_err = String::from_utf8_lossy(&interpreter.stderr);
    assert!(
        default_err.contains("RuntimeError: Cannot add non-numbers")
            && default_err.contains("indented.rbl:2:5"),
        "the default bytecode engine reports the statement's start column, got: {default_err}"
    );
    assert!(
        interpreter_err.contains("RuntimeError: Cannot add non-numbers")
            && interpreter_err.contains("indented.rbl:2:5"),
        "the interpreter reports the statement's exact start column, got: {interpreter_err}"
    );
    assert_eq!(
        default_err, interpreter_err,
        "bytecode and interpreter diagnostics must cite the same location"
    );
}

#[test]
fn edge_bound_fieldless_receiver_write_matches_interpreter() {
    let dir = scratch_dir("bound-fieldless-receiver");
    let file = dir.join("fieldless.rbl");
    fs::write(
        &file,
        "set n to 5\nset n.field to 1\nsay n\nset xs to [1, 2]\nset xs.field to 3\nsay xs\nset s to \"hi\"\nset s.field to \"x\"\nsay s\n",
    )
    .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        default.status.success(),
        "the default engine must accept a field write to a number/list/text receiver: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        interpreter.status.success(),
        "the interpreter must accept the same program: {}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
    assert_eq!(default.stdout, interpreter.stdout);
    assert_eq!(
        String::from_utf8_lossy(&default.stdout),
        "5\n[1, 2]\nhi\n",
        "a receiver without writable fields must keep its value on both engines"
    );
}

#[test]
fn edge_unbound_set_property_noop_in_loop_branch_and_function_bodies() {
    let dir = scratch_dir("unbound-set-property-control-flow");
    let file = dir.join("control.rbl");
    fs::write(
        &file,
        "for each x in [1, 2]\n\
             set Missing.count to x + 1\n\
         end\n\
         if yes then\n\
             set Missing.flag to \"on\"\n\
         end\n\
         to update()\n\
             set Missing.done to yes\n\
         end\n\
         update()\n\
         say \"ok\"\n",
    )
    .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        default.status.success(),
        "default engine must treat unbound property targets as no-ops inside loop/if/function: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        interpreter.status.success(),
        "interpreter failed on the same control-flow program: {}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
    assert_eq!(default.stdout, b"ok\n");
    assert_eq!(default.stdout, interpreter.stdout);
}

#[test]
fn edge_unbound_set_property_value_expression_markers_still_noop() {
    let dir = scratch_dir("unbound-set-property-markers");
    let file = dir.join("might_fail.rbl");
    fs::write(
        &file,
        "to helper()\n    give back 1\nend\nset Missing.f to (might fail helper())\nsay \"ok\"\n",
    )
    .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        default.status.success(),
        "a `might fail` value expression must still reach SET_PROPERTY: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(interpreter.status.success());
    assert_eq!(default.stdout, b"ok\n");
    assert_eq!(default.stdout, interpreter.stdout);

    // A synthetic value expression carrying its own STATEMENT_MARKER must not
    // disturb the compiler's explicit receiver flag on the receiver `LOAD`.
    use redblue::bytecode::{
        Block, BlockKind, Chunk, Constant, Instruction, Opcode, SET_PROPERTY_RECEIVER_LOAD,
        STATEMENT_MARKER,
    };
    let instruction = |opcode, arg, aux, line| Instruction {
        opcode,
        arg,
        aux,
        line,
        column: 1,
    };
    let chunk = Chunk {
        constants: vec![
            Constant::Text("Missing".to_string()),
            Constant::Number(1.0),
            Constant::Text("Missing.f".to_string()),
            Constant::Text("ok".to_string()),
        ],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 1),
                instruction(Opcode::Load, 0, SET_PROPERTY_RECEIVER_LOAD, 1),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 1),
                instruction(Opcode::PushConst, 1, 0, 1),
                instruction(Opcode::SetProperty, 2, 0, 1),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 2),
                instruction(Opcode::PushConst, 3, 0, 2),
                instruction(Opcode::Say, 0, 0, 2),
            ],
            blocks: Vec::new(),
        },
    };
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let run = vm
        .run(&chunk)
        .expect("a nested statement marker inside the value expression must still no-op");
    assert_eq!(run, redblue::Value::Nothing());
    assert_eq!(vm.take_output(), vec!["ok".to_string()]);
}

#[test]
fn edge_unbound_set_property_rejects_nested_index_targets_and_property_reads() {
    let dir = scratch_dir("unbound-set-property-negative");
    let nested_property = dir.join("nested_property.rbl");
    let index_target = dir.join("index_target.rbl");
    let property_read = dir.join("property_read.rbl");
    fs::write(&nested_property, "set Missing.a.b to 1\n")
        .expect("nested property program should be writable");
    fs::write(&index_target, "set Missing[0] to 1\n")
        .expect("index target program should be writable");
    fs::write(&property_read, "say Missing.field\n")
        .expect("property read program should be writable");

    for (name, file, expected) in [
        (
            "nested property target",
            &nested_property,
            "ParserError: Expected 'to' but got Dot",
        ),
        (
            "index target",
            &index_target,
            "ParserError: Expected 'to' but got LeftBracket",
        ),
        (
            "property read",
            &property_read,
            "AnalyzerError: Unknown variable 'Missing'",
        ),
    ] {
        let path = file.to_str().expect("utf-8 path");
        let default = run(&["run", path], &dir);
        let interpreter = run(&["run", "--interpreter", path], &dir);
        let default_err = String::from_utf8_lossy(&default.stderr);
        let interpreter_err = String::from_utf8_lossy(&interpreter.stderr);
        assert!(
            !default.status.success(),
            "{name} must still be refused on the default engine, got: {default_err}"
        );
        assert!(
            !interpreter.status.success(),
            "{name} must still be refused on the interpreter, got: {interpreter_err}"
        );
        assert!(
            default_err.contains(expected) && interpreter_err.contains(expected),
            "{name} must report {expected:?}: default={default_err:?}, interpreter={interpreter_err:?}"
        );
    }
    cleanup(&dir);
}

#[test]
fn edge_bytecode_default_engine_reports_missing_module_as_error() {
    let dir = scratch_dir("missing-module-error");
    let result = redblue::run_source_in_with_profile_engine(
        "import DefinitelyMissingModule\n",
        &dir,
        redblue::stdlib::StdlibProfile::Full,
        redblue::Engine::Bytecode,
    );
    cleanup(&dir);
    assert!(
        result.is_err(),
        "importing a module that does not exist must fail cleanly"
    );
    let error = result.expect_err("missing module must be an error");
    assert!(
        error
            .to_string()
            .contains("Cannot find module 'DefinitelyMissingModule'"),
        "the failure must name the missing module, got: {error}"
    );
}

#[test]
fn edge_unbound_statement_starts_are_not_receiver_noops() {
    let dir = scratch_dir("unbound-statement-starts");
    let cases = [
        (
            "set_value",
            "set x to Missing\n",
            "AnalyzerError: Unknown variable 'Missing'",
        ),
        (
            "if_condition",
            "if Missing then\n    say \"yes\"\nend\n",
            "AnalyzerError: Unknown variable 'Missing'",
        ),
        (
            "for_iterable",
            "for each x in Missing\n    say x\nend\n",
            "AnalyzerError: Unknown variable 'Missing'",
        ),
        (
            "give_back",
            "to f()\n    give back Missing\nend\nsay f()\n",
            "AnalyzerError: Unknown variable 'Missing'",
        ),
        (
            "expect_actual",
            "expect Missing to be 1\n",
            "AnalyzerError: Unknown variable 'Missing'",
        ),
        (
            "call_expression",
            "Missing()\n",
            "RuntimeError: Unknown function 'Missing'",
        ),
    ];
    for (name, source, expected) in cases {
        let file = dir.join(format!("{name}.rbl"));
        fs::write(&file, source).expect("program should be writable");
        let path = file.to_str().expect("utf-8 path");
        let default = run(&["run", path], &dir);
        let interpreter = run(&["run", "--interpreter", path], &dir);
        let default_err = String::from_utf8_lossy(&default.stderr);
        let interpreter_err = String::from_utf8_lossy(&interpreter.stderr);
        assert!(
            !default.status.success(),
            "{name} must fail on the default engine, got: {default_err}"
        );
        assert!(
            !interpreter.status.success(),
            "{name} must fail on the interpreter, got: {interpreter_err}"
        );
        assert!(
            default_err.contains(expected) && interpreter_err.contains(expected),
            "{name} must report {expected:?}: default={default_err:?}, interpreter={interpreter_err:?}"
        );
    }
    cleanup(&dir);
}

#[test]
fn edge_unbound_set_property_evaluates_value_expression_forms_then_noops() {
    let dir = scratch_dir("unbound-set-property-value-forms");
    let file = dir.join("value_forms.rbl");
    fs::write(
        &file,
        "set xs to [10, 20]\n\
         set Missing.indexed to xs[0]\n\
         set Missing.lambda to to (x)\n\
             give back x + 1\n\
         end\n\
         set Missing.both to yes and no\n\
         set Missing.either to no or yes\n\
         set Missing.negated to not yes\n\
         set Missing.list to [1, 2]\n\
         set Missing.record to {a: 1}\n\
         set Missing.text to \"n={xs[0]}\"\n\
         set Missing.call to length(xs)\n\
         say \"ok\"\n",
    )
    .expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");

    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);

    assert!(
        default.status.success(),
        "default engine must evaluate every value form then no-op the unbound target: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        interpreter.status.success(),
        "interpreter failed on the same value-form program: {}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
    assert_eq!(default.stdout, b"ok\n");
    assert_eq!(default.stdout, interpreter.stdout);
}

#[test]
fn edge_unbound_set_property_requires_explicit_receiver_flag() {
    use redblue::bytecode::{
        Block, BlockKind, Chunk, Constant, Instruction, Opcode, SET_PROPERTY_RECEIVER_LOAD,
        STATEMENT_MARKER,
    };
    let instruction = |opcode, arg, aux, line| Instruction {
        opcode,
        arg,
        aux,
        line,
        column: 1,
    };
    let constants = || {
        vec![
            Constant::Text("Missing".to_string()),
            Constant::Number(1.0),
            Constant::Text("Missing.f".to_string()),
            Constant::Text("ok".to_string()),
        ]
    };

    // An unflagged LOAD immediately before SET_PROPERTY is still an ordinary
    // load, not a receiver: the old shape scan would have accepted this.
    let unflagged = Chunk {
        constants: constants(),
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 1),
                instruction(Opcode::Load, 0, 0, 1),
                instruction(Opcode::PushConst, 1, 0, 1),
                instruction(Opcode::SetProperty, 2, 0, 1),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 2),
                instruction(Opcode::PushConst, 3, 0, 2),
                instruction(Opcode::Say, 0, 0, 2),
            ],
            blocks: Vec::new(),
        },
    };
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let error = vm
        .run(&unflagged)
        .expect_err("an unflagged unbound LOAD before SET_PROPERTY must still fail");
    assert!(
        error.to_string().contains("Unknown variable 'Missing'"),
        "the failure must name the unbound load, got: {error}"
    );

    // An unflagged load in one statement must not be rescued by a flagged
    // SET_PROPERTY receiver in a later statement either.
    let cross_statement = Chunk {
        constants: constants(),
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 1),
                instruction(Opcode::Load, 0, 0, 1),
                instruction(Opcode::Pop, 0, 0, 1),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 2),
                instruction(Opcode::Load, 0, SET_PROPERTY_RECEIVER_LOAD, 2),
                instruction(Opcode::PushConst, 1, 0, 2),
                instruction(Opcode::SetProperty, 2, 0, 2),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 3),
                instruction(Opcode::PushConst, 3, 0, 3),
                instruction(Opcode::Say, 0, 0, 3),
            ],
            blocks: Vec::new(),
        },
    };
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.set_echo(false);
    let error = vm
        .run(&cross_statement)
        .expect_err("an unflagged load must fail even when a later statement sets a property");
    assert!(
        error.to_string().contains("Unknown variable 'Missing'"),
        "the failure must name the unbound load, got: {error}"
    );
}

#[test]
fn edge_unbound_receiver_load_tiers_through_ir_without_unknown_variable() {
    use redblue::bytecode::{
        Block, BlockKind, Chunk, Constant, Instruction, Opcode, SET_PROPERTY_RECEIVER_LOAD,
        STATEMENT_MARKER,
    };
    let instruction = |opcode, arg, aux, line| Instruction {
        opcode,
        arg,
        aux,
        line,
        column: 1,
    };
    // A loop whose body carries the compiler's flagged receiver LOAD for an
    // unbound name. OSR lowers and executes the loop through the SSA IR/JIT
    // path, so a dropped receiver flag would surface as `Unknown variable`.
    let chunk = Chunk {
        constants: vec![
            Constant::Text("i".to_string()),
            Constant::Text("Missing".to_string()),
            Constant::Number(0.0),
            Constant::Number(3.0),
            Constant::Number(1.0),
            Constant::Text("ok".to_string()),
        ],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 1),
                instruction(Opcode::PushConst, 2, 0, 1),
                instruction(Opcode::Store, 0, 0, 1),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 2),
                instruction(Opcode::Load, 0, 0, 2),
                instruction(Opcode::PushConst, 3, 0, 2),
                instruction(Opcode::Less, 0, 0, 2),
                instruction(Opcode::JumpIfFalse, 17, 0, 2),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 3),
                instruction(Opcode::Load, 1, SET_PROPERTY_RECEIVER_LOAD, 3),
                instruction(Opcode::Pop, 0, 0, 3),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 4),
                instruction(Opcode::Load, 0, 0, 4),
                instruction(Opcode::PushConst, 4, 0, 4),
                instruction(Opcode::Add, 0, 0, 4),
                instruction(Opcode::Store, 0, 0, 4),
                instruction(Opcode::Jump, 4, 0, 4),
                instruction(Opcode::Nop, STATEMENT_MARKER, 0, 5),
                instruction(Opcode::PushConst, 5, 0, 5),
                instruction(Opcode::Say, 0, 0, 5),
            ],
            blocks: Vec::new(),
        },
    };
    let mut vm = redblue::bytecode::vm::BytecodeVm::with_hot_loop_threshold(1);
    vm.set_echo(false);
    vm.set_osr_enabled(true);
    let result = vm.run(&chunk);
    assert!(
        result.is_ok(),
        "tiered OSR must treat a flagged unbound receiver LOAD as nothing: {result:?}"
    );
    assert_eq!(vm.take_output(), vec!["ok".to_string()]);
    assert!(
        vm.osr_entries() >= 1,
        "the hot loop must enter tiered IR execution"
    );
    assert_eq!(
        vm.osr_bailouts(),
        0,
        "the flagged receiver LOAD must execute in IR without deoptimizing"
    );
}

#[test]
fn edge_unbound_receiver_load_ir_returns_nothing_on_every_jit_backend() {
    use redblue::bytecode::ir::{IrBlock, IrFunction, IrInstruction, IrOp, IrTerminator};
    use redblue::bytecode::jit::{compile_function_with_backend, BackendKind};
    let function = IrFunction {
        name: "receiver".to_string(),
        blocks: vec![IrBlock {
            id: 0,
            offset: 0,
            stack_depth: 0,
            phis: Vec::new(),
            instructions: vec![IrInstruction {
                offset: 0,
                result: Some(0),
                op: IrOp::Load {
                    name: 0,
                    receiver: true,
                },
            }],
            terminator: IrTerminator::Return(Some(0)),
        }],
        value_count: 1,
    };
    let constants = vec![redblue::bytecode::Constant::Text("Missing".to_string())];
    let mut backends = vec![BackendKind::Portable];
    if BackendKind::native_supported() {
        backends.insert(0, BackendKind::X86_64Native);
    }
    for backend in backends {
        let program = compile_function_with_backend(&function, &constants, backend)
            .unwrap_or_else(|error| panic!("{backend:?} must compile the receiver load: {error}"));
        let output = program
            .run(&[])
            .unwrap_or_else(|error| panic!("{backend:?} must run the receiver load: {error}"));
        assert_eq!(output.value, redblue::Value::Nothing(), "{backend:?}");
        assert!(output.output.is_empty(), "{backend:?}");
    }
}

#[test]
fn edge_default_engine_frontend_error_column_is_exact() {
    use redblue::{run_source_in_with_profile_engine, Engine};
    let root = project_root();
    let source = "set value to 1 +\n";
    let bytecode = run_source_in_with_profile_engine(
        source,
        &root,
        redblue::stdlib::StdlibProfile::Full,
        Engine::Bytecode,
    );
    let interpreter = run_source_in_with_profile_engine(
        source,
        &root,
        redblue::stdlib::StdlibProfile::Full,
        Engine::Interpreter,
    );
    assert!(bytecode.is_err(), "malformed expression must be rejected");
    assert!(
        interpreter.is_err(),
        "malformed expression must be rejected on the interpreter too"
    );
    assert_eq!(
        bytecode.unwrap_err().to_string(),
        interpreter.unwrap_err().to_string(),
        "frontend diagnostics must be column-exact and identical on both engines"
    );
}

#[test]
fn edge_default_engine_and_interpreter_agree_on_runtime_failure_span() {
    use redblue::{run_source_in_with_profile_engine, Engine};
    let root = project_root();
    let source = "set total to 1 + \"x\"\n";
    let bytecode = run_source_in_with_profile_engine(
        source,
        &root,
        redblue::stdlib::StdlibProfile::Full,
        Engine::Bytecode,
    );
    let interpreter = run_source_in_with_profile_engine(
        source,
        &root,
        redblue::stdlib::StdlibProfile::Full,
        Engine::Interpreter,
    );
    let bytecode_error = bytecode.expect_err("runtime type error must be returned");
    let interpreter_error = interpreter.expect_err("runtime type error must be returned");
    assert_eq!(bytecode_error.to_string(), interpreter_error.to_string());
}

#[test]
fn edge_default_engine_runs_empty_and_unicode_programs() {
    let dir = scratch_dir("empty-unicode");
    for (name, source, expected) in [
        ("empty.rbl", "", ""),
        ("unicode.rbl", "say \"héllo 世界 🚀\"\n", "héllo 世界 🚀\n"),
    ] {
        let file = dir.join(name);
        fs::write(&file, source).expect("program should be writable");
        let path = file.to_str().expect("utf-8 path");
        let default = run(&["run", path], &dir);
        let interpreter = run(&["run", "--interpreter", path], &dir);
        assert!(
            default.status.success(),
            "default engine must accept {source:?}: {}",
            String::from_utf8_lossy(&default.stderr)
        );
        assert!(
            interpreter.status.success(),
            "interpreter must accept {source:?}: {}",
            String::from_utf8_lossy(&interpreter.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&default.stdout), expected, "{name}");
        assert_eq!(
            default.stdout, interpreter.stdout,
            "{name}: engines must agree on the output"
        );
    }
    cleanup(&dir);
}

#[test]
fn edge_default_engine_missing_file_is_a_clean_error() {
    let dir = scratch_dir("missing-file");
    let missing = dir.join("does-not-exist.rbl");
    let path = missing.to_str().expect("utf-8 path");
    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);
    assert!(
        !default.status.success(),
        "a missing file must exit non-zero on the default engine"
    );
    assert!(
        !interpreter.status.success(),
        "a missing file must exit non-zero on the interpreter"
    );
    let default_err = String::from_utf8_lossy(&default.stderr);
    assert!(
        default_err.contains("IoError: No such file or directory"),
        "the error must be a clean IO error, got: {default_err}"
    );
}

#[test]
fn edge_default_engine_utf8_text_round_trip_matches_interpreter() {
    let dir = scratch_dir("utf8-round-trip");
    let file = dir.join("utf8.rbl");
    let source = "set greeting to \"héllo 世界 🚀\"\nsay greeting + \" — ok\"\n";
    fs::write(&file, source).expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");
    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);
    assert_eq!(
        String::from_utf8_lossy(&default.stdout),
        "héllo 世界 🚀 — ok\n"
    );
    assert_eq!(default.stdout, interpreter.stdout);
    assert_eq!(default.stderr, interpreter.stderr);
}

#[test]
fn edge_default_engine_rejects_unterminated_unicode_string_identically() {
    let dir = scratch_dir("unterminated-unicode");
    let file = dir.join("broken.rbl");
    fs::write(&file, "say \"héllo 世界\n").expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");
    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);
    assert!(
        !default.status.success(),
        "an unterminated string must be rejected on the default engine"
    );
    assert!(
        !interpreter.status.success(),
        "an unterminated string must be rejected on the interpreter"
    );
    assert_eq!(
        String::from_utf8_lossy(&default.stderr),
        String::from_utf8_lossy(&interpreter.stderr)
    );
}

#[test]
fn edge_default_engine_comment_only_program_prints_nothing_like_interpreter() {
    let dir = scratch_dir("comment-only");
    let file = dir.join("comments.rbl");
    fs::write(&file, "// 注释 🚀\n").expect("program should be writable");
    let path = file.to_str().expect("utf-8 path");
    let default = run(&["run", path], &dir);
    let interpreter = run(&["run", "--interpreter", path], &dir);
    cleanup(&dir);
    assert_eq!(String::from_utf8_lossy(&default.stdout), "");
    assert_eq!(default.stdout, interpreter.stdout);
    assert_eq!(default.stderr, interpreter.stderr);
}

#[test]
fn edge_default_engine_rejects_malformed_program_as_error() {
    use redblue::{run_source_in_with_profile_engine, Engine};
    let root = project_root();
    let result = run_source_in_with_profile_engine(
        "set value to 1 +\n",
        &root,
        redblue::stdlib::StdlibProfile::Full,
        Engine::Bytecode,
    );
    assert!(
        result.is_err(),
        "the default bytecode engine must return a clean error for malformed input"
    );
}

#[test]
fn edge_test_harness_inline_root_forwards_selected_features() {
    use redblue::testing::TestHarness;

    let feature = "missing-inline-feature";
    let mut harness = TestHarness::new();
    harness.set_features(vec![feature.to_string()]);
    harness
        .run_source("// test \"inline feature pin\"\nimport files\n// end\n")
        .expect("the harness should record the test rather than fail the source scan");
    let results = harness.results();
    assert_eq!(
        results.failed, 1,
        "an unknown selected feature must fail the inline test: {:?}",
        results.errors
    );
    let message = results.errors[0].message.as_str();
    assert!(
        message.contains(&format!("Unknown feature '{feature}'")),
        "the inline bytecode VM must receive the harness's selected features, got: {message}"
    );
}

#[test]
fn edge_packaged_module_capability_diagnostic_names_package_not_import_name() {
    let dir = scratch_dir("module-package-diagnostic");
    fs::write(
        dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Fixture =1.0.0\n",
    )
    .expect("manifest should be writable");
    let module_dir = dir.join("modules/Fixture/1.0.0");
    fs::create_dir_all(&module_dir).expect("module directory should be creatable");
    fs::write(
        module_dir.join("Fixture.rb"),
        "module Fixture\n    to attempt()\n        files.write(\"from-module.txt\", \"x\")\n        give back \"ok\"\n    end\n    export all\nend\n",
    )
    .expect("module source should be writable");
    fs::write(
        module_dir.join("redblue.manifest"),
        "name FixturePkg\nversion 1.0.0\ncapabilities none\n",
    )
    .expect("module manifest should be writable");
    let program = dir.join("main.rbl");
    fs::write(
        &program,
        "import Fixture\nset caught to \"no\"\ntry\n    Fixture.attempt()\ncatch error of Runtime failure\n    set caught to failure.message\nend\nsay caught\n",
    )
    .expect("program should be writable");
    let path = program.to_str().expect("utf-8 path");

    let default = run(&["run", "--allow-read", "--allow-write", path], &dir);
    let interpreter = run(
        &[
            "run",
            "--interpreter",
            "--allow-read",
            "--allow-write",
            path,
        ],
        &dir,
    );

    assert!(
        default.status.success(),
        "the capability refusal must be catchable on the default engine: {}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        interpreter.status.success(),
        "the capability refusal must be catchable on the interpreter: {}",
        String::from_utf8_lossy(&interpreter.stderr)
    );
    assert_eq!(
        default.stdout, interpreter.stdout,
        "both engines must attribute the module refusal to the same package"
    );
    let output = String::from_utf8_lossy(&default.stdout);
    assert!(
        output.contains("PermissionError")
            && output.contains("\"write\"")
            && output.contains("package \"FixturePkg\""),
        "the refusal must name the manifest package FixturePkg, got: {output}"
    );
    assert!(
        !output.contains("package \"Fixture\""),
        "the refusal must not attribute the module to its import name, got: {output}"
    );
    assert!(
        !dir.join("from-module.txt").exists(),
        "the undeclared module write must not create a file"
    );
    cleanup(&dir);
}
