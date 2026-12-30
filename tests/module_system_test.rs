//! `module Name ... export ... end`, and `import Name as Alias`.
//!
//! Both halves of the module system had a keyword (`module` at
//! `src/lexer.rs`, `import` with an alias slot) and no behaviour behind it:
//! `module M ... end` was a `ParserError: Unexpected token Module`, and the
//! alias an import parsed was bound to `nothing`, so nothing could be called
//! through it. `docs/GRAMMAR.md` § 3.1 and `SPEC.md` § Modules describe the
//! system these tests pin.
//!
//! The rules:
//!
//! - `import Name as Alias` binds `Alias` as a name for the module `Name`, and
//!   `Alias.member(...)` runs the same function `Name.member(...)` does.
//! - A module namespace with no file behind it — `json`, `files`, `time` — is
//!   importable under any alias; only a name that is neither a module file nor
//!   a builtin namespace is `Cannot find module 'X'`.
//! - `module Name ... export ... end` declares a module. Its body runs in a
//!   scope of its own, so a module's functions are not the program's names.
//! - `export a, b` names what the module publishes; `export all` publishes
//!   everything the module defines. A name an `export` lists that the module
//!   does not define is a clean error naming it, not a silent omission.
//! - A module declared twice in one file is refused, and a module that imports
//!   itself is a caught `Runtime` error rather than a hang.
//!
//! Every test runs the whole pipeline — lexer, parser, analyzer, VM — as
//! `rb run` does, through [`redblue::run_source_value`].

use redblue::{Error, Value, ValueKind};

/// Runs the whole pipeline on `source` and returns the value of its last
/// statement.
#[track_caller]
fn eval(source: &str) -> Value {
    redblue::run_source_value(source)
        .unwrap_or_else(|error| panic!("`{}` should have run, failed with {:?}", source, error))
}

/// Runs the whole pipeline on `source` and returns the error it produced.
#[track_caller]
fn eval_err(source: &str) -> Error {
    redblue::run_source_value(source).expect_err("`source` should have failed")
}

/// [`Value::Number`] for a decimal written as text.
#[track_caller]
fn number(decimal: &str) -> Value {
    Value::Number(
        decimal
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("`{}` should be a decimal number", decimal)),
    )
}

/// Asserts `source` fails at runtime with exactly `expected` as its message.
#[track_caller]
fn assert_runtime_error(source: &str, expected: &str) {
    match eval_err(source) {
        Error::Runtime(message, span) => {
            assert_eq!(
                message, expected,
                "`{}` failed with the wrong message",
                source
            );
            assert!(span.is_known(), "`{}` failed without a source span", source);
        }
        other => panic!(
            "`{}` should fail with a Runtime error, got {:?}",
            source, other
        ),
    }
}

/// The whole of the phase's headline claim: an import of a builtin namespace
/// under an alias, and a call through that alias.
#[test]
fn import_alias_binds_the_module_name() {
    assert_eq!(
        eval("import json as J\nJ.stringify(1)"),
        Value::Text("1".to_string()),
        "an alias should name the module it imported"
    );
    assert_eq!(
        eval("import json\njson.stringify(1)"),
        Value::Text("1".to_string()),
        "the module's own name should still work alongside its alias"
    );
}

/// A module file's functions are reachable through the name its import binds,
/// which is what `SPEC.md` § Modules writes: `import MathUtils as M` then
/// `M.circle_area(5)`.
#[test]
fn import_alias_reaches_a_module_files_function() {
    assert_eq!(
        eval("import MathUtils as M\nM.circle_area(2)"),
        number("12.56636"),
        "the alias should reach the function the module file declares"
    );
    assert_eq!(
        eval("import MathUtils\nMathUtils.degrees_to_radians(180)"),
        number("3.14159"),
        "the module's own name should reach the same function"
    );
}

/// A module the program declares owns its name: an `import` of that name uses
/// the declaration even when a same-named file sits under `modules/`.
///
/// This is the rule a bundle relies on to run its embedded declarations beside
/// a leftover sibling `modules/` directory, so both engines must make it
/// directly, without going through the bundler.
#[test]
fn edge_a_declared_module_owns_its_name_over_a_same_named_file() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("declared-shadows-file");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/Name.rb"),
        "module Name\n    to which()\n        give back \"file\"\n    end\n    export all\nend\n",
    )
    .expect("module file should be writable");

    let source = "module Name\n    to which()\n        give back \"declared\"\n    end\n    export all\nend\nimport Name\nsay Name.which()\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &dir).expect("source should analyze");

    let (mut walked, walked_result) = redblue::run_isolated_in(&ast, &dir);
    let walked_output = walked.take_output();
    walked_result.expect("the tree-walking VM should run the program");
    assert_eq!(
        walked_output,
        vec!["declared".to_string()],
        "the tree-walking VM must use the declaration, not the same-named file"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let compiled_result = vm.run(&chunk);
    let compiled_output = vm.take_output();
    compiled_result.expect("the bytecode VM should run the program");
    assert_eq!(
        compiled_output,
        vec!["declared".to_string()],
        "the bytecode VM must use the declaration, not the same-named file"
    );
}

/// A package's own `src/` is a module root.
///
/// `rb test tests/foo_test.rbl` runs with the package directory as the root,
/// and a package's module lives at `src/<name>.rbl` — the `main` its `rb.toml`
/// names. The registry's tests import that module by name, so a package that
/// kept its only copy in `src/` answered every test with
/// `Cannot find module '<name>'` even though the file was right there. Two
/// delivered packages did exactly that.
#[test]
fn edge_a_package_src_module_is_importable_from_the_package_root() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("src-module-root");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).expect("src dir should be creatable");
    fs::write(
        dir.join("src/tool.rbl"),
        "module tool\n    to double(n)\n        give back n * 2\n    end\n    export all\nend\n",
    )
    .expect("module file should be writable");

    let source = "import tool as t\nt.double(21)";
    assert_eq!(
        redblue::run_source_value_in(source, &dir)
            .expect("the tree-walking VM should find src/tool.rbl"),
        number("42"),
        "an import should resolve the package's own src/ module"
    );

    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &dir).expect("the analyzer should see the src/ module");
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    assert_eq!(
        vm.run(&chunk)
            .expect("the bytecode VM should find src/tool.rbl"),
        number("42"),
        "the bytecode VM should resolve the same src/ module"
    );
}

/// `modules/` still wins over `src/`, so a package that publishes a module
/// directory resolves exactly as it did before `src/` was a candidate.
#[test]
fn edge_a_published_modules_file_outranks_the_src_copy() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("modules-outranks-src");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::create_dir_all(dir.join("src")).expect("src dir should be creatable");
    let body = |answer: &str| {
        format!(
            "module tool\n    to which()\n        give back \"{answer}\"\n    end\n    export all\nend\n"
        )
    };
    fs::write(dir.join("modules/tool.rbl"), body("modules"))
        .expect("modules file should be writable");
    fs::write(dir.join("src/tool.rbl"), body("src")).expect("src file should be writable");

    let actual = redblue::run_source_value_in("import tool as t\nt.which()", &dir)
        .expect("the import should resolve");
    assert_eq!(
        actual,
        Value::Text("modules".to_string()),
        "a published modules/ copy must stay ahead of the src/ fallback"
    );
}

/// A module function keeps its name when the standard library publishes a
/// function of the same spelling.
///
/// The registry's `math_matrix` declares `matrix_multiply` inside its module
/// and its `multiply` alias calls it. `matrix_multiply` is also a builtin (the
/// member behind `matrix.multiply`), and the builtin was asked first, so the
/// alias handed a list of rows to the object-based matrix function and failed
/// with `Expected a matrix, got list`. A read of the name already resolved to
/// the module's function; a call has to agree.
#[test]
fn edge_a_module_function_outranks_a_builtin_of_the_same_name() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("module-name-beats-builtin");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/mm.rbl"),
        "module mm\n\
         \x20   to matrix_multiply(left, right)\n\
         \x20       give back \"module-function\"\n\
         \x20   end\n\
         \x20   to multiply(left, right)\n\
         \x20       give back matrix_multiply(left, right)\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    )
    .expect("module file should be writable");

    let source = "import mm as M\nM.multiply([1], [2])";
    assert_eq!(
        redblue::run_source_value_in(source, &dir)
            .expect("the tree-walking VM should call the module's own function"),
        Value::Text("module-function".to_string()),
        "a module function must outrank a same-named builtin"
    );

    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &dir).expect("the analyzer should accept the call");
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    assert_eq!(
        vm.run(&chunk)
            .expect("the bytecode VM should call the module's own function"),
        Value::Text("module-function".to_string()),
        "the bytecode VM must agree with the tree-walking VM about the name"
    );
}

/// A declared module owns its name, so an import of it must not bind the
/// `set`/`constant` names of a same-named file. The file may be present beside a
/// bundle, but neither VM loads it once the declaration has run, and the
/// analyzer has to agree or it accepts a read the runtime cannot answer.
#[test]
fn edge_a_declared_module_does_not_bind_a_same_named_files_members() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("declared-does-not-bind-file-members");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(dir.join("modules/Name.rb"), "set FILE_ONLY to 2\n")
        .expect("module file should be writable");

    let source =
        "module Name\n    set ANSWER to 1\n    export all\nend\nimport Name\nsay FILE_ONLY\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let error = redblue::analyzer::analyze_in(&ast, &dir)
        .expect_err("the analyzer must not bind a file the declaration shadows");
    assert!(
        matches!(&error, Error::Analyzer(message, _) if message.contains("Unknown variable 'FILE_ONLY'")),
        "the analyzer should report the file-only name as unknown, got {error:?}"
    );
}

/// A module declaration inside a branch that does not run does not own the
/// name: the later import loads the same-named file, whose `set` names the
/// program then binds. The analyzer must model the declaration as may-run and
/// keep declaring the file's names, or it rejects a program both VMs run.
#[test]
fn edge_a_conditional_module_does_not_hide_a_same_named_files_members() {
    use std::fs;
    use std::path::PathBuf;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/module-system-test")
        .join("conditional-declared-does-not-hide-file-members");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(dir.join("modules/Foo.rb"), "set X to 5\n").expect("module file should be writable");

    let source = "if no then\n    module Foo\n        set FROM_DECLARATION to 1\n        export all\n    end\nend\nimport Foo\nsay X\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &dir)
        .expect("a skipped declaration must not hide the file's names from analysis");

    let (mut walked, walked_result) = redblue::run_isolated_in(&ast, &dir);
    let walked_output = walked.take_output();
    walked_result.expect("the tree-walking VM should run the program");
    assert_eq!(
        walked_output,
        vec!["5".to_string()],
        "the file's name must be bound when the conditional declaration did not run"
    );

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    vm.set_echo(false);
    let compiled_result = vm.run(&chunk);
    let compiled_output = vm.take_output();
    compiled_result.expect("the bytecode VM should run the program");
    assert_eq!(
        compiled_output,
        vec!["5".to_string()],
        "the bytecode VM must load the file when the conditional declaration did not run"
    );
}

/// A module declaration is a statement the VM runs: the body's bindings stay
/// inside it, and the program's own names are untouched.
#[test]
fn module_declaration_parses_and_runs() {
    assert_eq!(
        eval("set outside to 1\nmodule M\n    set inside to 2\n    export all\nend\ngive back outside"),
        number("1"),
        "a module declaration should not disturb the surrounding program"
    );
}

/// `module M ... export ... end` with no `export` at all declares nothing the
/// program can use, and is not an error.
#[test]
fn edge_module_with_nothing_exported_binds_nothing() {
    assert_eq!(
        eval("module M\n    set hidden to 1\nend\ngive back 0"),
        number("0"),
        "a module that exports nothing should leave the program alone"
    );
    let leaked = eval_err("module M\n    set hidden to 1\nend\ngive back hidden");
    assert!(
        matches!(leaked, Error::Analyzer(_, _) | Error::Runtime(_, _)),
        "a module's own name must not leak into the importing program, got {:?}",
        leaked
    );
}

/// An alias that is already a local stays the local: the import names a module,
/// it does not overwrite a variable the program already has.
#[test]
fn edge_import_alias_shadowing_a_local_is_the_local() {
    assert_eq!(
        eval("set J to 5\nimport json as J\nJ"),
        number("5"),
        "an import must not rebind a local that already holds the name"
    );
}

/// `export` naming something the module does not define is refused, with the
/// name in the message — a silent omission would publish a member that can
/// never be called.
#[test]
fn edge_export_of_an_undefined_name_is_refused() {
    assert_runtime_error(
        "module M\n    export missing\nend",
        "Module 'M' exports 'missing', which it does not define",
    );
}

/// Two declarations of one module name in one file: the second is refused
/// rather than shadowing the first.
#[test]
fn edge_module_redeclared_in_the_same_file_is_refused() {
    assert_runtime_error(
        "module M\n    export all\nend\nmodule M\n    export all\nend",
        "Module 'M' is already declared",
    );
    let caught = "\
set after to 0
try
    module Twice
        export all
    end
    module Twice
        export all
    end
catch error
    set after to 1
end
give back after";
    assert_eq!(
        eval(caught),
        number("1"),
        "a redeclared module should be catchable and the program should finish"
    );
}

/// A module that imports itself is a caught error, not a hang: the program
/// runs to the end after the catch, which is what "not a hang" means.
#[test]
fn edge_circular_import_is_a_caught_runtime_error() {
    assert_runtime_error(
        "module M\n    import M\n    export all\nend",
        "Circular import of module 'M'",
    );
    let caught = "\
set after to 0
try
    module Loop
        import Loop
        export all
    end
catch error
    set after to 1
end
give back after";
    assert_eq!(
        eval(caught),
        number("1"),
        "a circular import should be catchable and the program should finish"
    );
}

/// A name that is neither a module file nor a builtin namespace is an error
/// that names it, and it stays catchable so a program can carry on.
#[test]
fn edge_unknown_import_name_is_an_error_that_names_it() {
    assert_runtime_error(
        "import NoSuchModuleAnywhere",
        "Cannot find module 'NoSuchModuleAnywhere'",
    );
    let source = "\
set caught to no
try
    import NoSuchModuleAnywhere as N
catch error
    set caught to yes
end
give back caught";
    assert_eq!(
        eval(source),
        Value::YesNo(true),
        "an unknown module should be catchable and the program should continue"
    );
}

/// Calling through an alias for a member the module does not have names the
/// module and the member, instead of reporting an unknown variable.
#[test]
fn edge_alias_call_of_an_unknown_member_names_it() {
    assert_runtime_error(
        "import MathUtils as M\nM.not_a_function(1)",
        "Module 'MathUtils' has no function 'not_a_function'",
    );
}

/// `export all` publishes every function the module defines, and each is
/// callable through the module's name.
#[test]
fn export_all_publishes_the_modules_functions() {
    assert_eq!(
        eval(
            "module M\n    to twice(n)\n        give back n * 2\n    end\n    export all\nend\nM.twice(4)"
        ),
        number("8"),
        "`export all` should publish the module's functions"
    );
    assert_eq!(
        eval(
            "module M\n    to twice(n)\n        give back n * 2\n    end\n    export twice\nend\nM.twice(5)"
        ),
        number("10"),
        "`export name` should publish that one function"
    );
}

/// A module's `set` is a member it publishes; a `constant` is a program global
/// whatever block declares it, so the module has no member of that name.
#[test]
fn edge_a_module_constant_is_a_global_and_not_a_published_member() {
    let source = "module M\n    set count to 1\n    constant label to \"n\"\n    export all\nend\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let program = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze(&program).expect("source should analyze");

    let (vm, result) = redblue::run_isolated(&program);
    result.expect("the module declaration should run");

    let members: Vec<String> = vm
        .module_member_values("M")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        members,
        vec!["count".to_string()],
        "the module publishes its `set` but not its `constant`"
    );
}

/// A module declaration with no body at all is the empty boundary: it declares
/// nothing and faults on nothing.
#[test]
fn edge_empty_module_declaration_is_accepted() {
    assert_eq!(
        eval("module M\nend\ngive back 0"),
        number("0"),
        "`module M` with an empty body should be accepted"
    );
}

/// Two modules, one calling the other's published function: a call reaches
/// through the module name and the module name is still live while the second
/// module's body runs.
#[test]
fn module_membership_reaches_across_two_modules() {
    assert_eq!(
        eval(
            "module A\n    to twice(n)\n        give back n * 2\n    end\n    export all\nend\n\
             module B\n    to quad(n)\n        give back A.twice(A.twice(n))\n    end\n    export quad\nend\n\
             B.quad(3)"
        ),
        number("12"),
        "a module's function should call another module's published function"
    );
}

/// The member a module publishes is a call, and the builtin it reaches checks
/// its own arguments: a number where the module wants text is the builtin type
/// error, not a silent coercion.
#[test]
fn edge_module_member_argument_type_mismatch_is_the_builtin_error() {
    assert_runtime_error("import json as J\nJ.parse(5)", "json.parse requires text");
}

/// Malformed declarations are refused by the parser, with a span, rather than
/// swallowing the rest of the file: an unclosed module, and an `export` with
/// nothing to export.
#[test]
fn edge_malformed_module_declarations_are_parser_errors() {
    match eval_err("module M\n    set x to 1") {
        Error::Parser(message, span) => {
            assert_eq!(
                message, "Expected 'end' but got Eof",
                "an unclosed module should say what it wanted"
            );
            assert!(span.is_known(), "an unclosed module failed without a span");
        }
        other => panic!(
            "an unclosed module should be a Parser error, got {:?}",
            other
        ),
    }
    match eval_err("module M\n    export\nend") {
        Error::Parser(message, span) => {
            assert_eq!(
                message, "Expected a name to export after 'export'",
                "an empty export should say what it wanted"
            );
            assert!(span.is_known(), "an empty export failed without a span");
        }
        other => panic!("an empty export should be a Parser error, got {:?}", other),
    }
}

/// A module name that is not an identifier is refused where it is written: the
/// declaration is what names the module, so it cannot start without one.
#[test]
fn edge_module_declaration_without_a_name_is_refused() {
    match eval_err("module 123\nend") {
        Error::Parser(message, span) => {
            assert_eq!(
                message, "Expected module name",
                "a nameless module should say what it wanted"
            );
            assert!(span.is_known(), "a nameless module failed without a span");
        }
        other => panic!(
            "a nameless module should be a Parser error, got {:?}",
            other
        ),
    }
}

/// The same name exported twice is published once: the list is a set of members
/// even though it is written with commas, and a module that exports a name it
/// does not define is still refused before anything runs.
#[test]
fn edge_duplicate_export_names_publish_once() {
    assert_eq!(
        eval(
            "module M\n    to twice(n)\n        give back n * 2\n    end\n    export twice, twice\nend\n\
             M.twice(6)"
        ),
        number("12"),
        "a name listed twice should still publish once"
    );
    assert_runtime_error(
        "module M\n    to twice(n)\n        give back n * 2\n    end\n    export missing, twice\nend",
        "Module 'M' exports 'missing', which it does not define",
    );
}

/// The old `to` spelling of the alias is still accepted, so a program written
/// before `as` existed keeps running.
#[test]
fn import_alias_accepts_the_older_to_spelling() {
    assert_eq!(
        eval("import json to J\nJ.stringify(2)"),
        Value::Text("2".to_string()),
        "`import json to J` should still bind the alias"
    );
    assert_eq!(
        eval("import files, json as J\nJ.stringify(3)"),
        Value::Text("3".to_string()),
        "a multi-import with an alias on the second name should resolve both"
    );
}

/// Module visibility: `public` and `private` mark a module's declarations.
///
/// The finding: an imported `.rb` module exposed every top-level helper
/// binding, so a module had no way to hide an implementation detail. These
/// tests pin the visibility boundary, the backward-compatible default for
/// legacy modules, and the refusal a caller outside the module gets.
mod visibility {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// Writes `modules/<file>` holding `source` under a fresh root for `case`,
    /// and returns the root. Nothing from an earlier run is left behind.
    #[track_caller]
    fn module_root(case: &str, file: &str, source: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/module-system-test")
            .join(case);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
        fs::write(dir.join("modules").join(file), source).expect("module file should be writable");
        dir
    }

    /// The analyzer's error for `source` under `root`, or `None` when it
    /// accepts the program.
    #[track_caller]
    fn analyze_failure(source: &str, root: &std::path::Path) -> Option<String> {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        redblue::analyzer::analyze_in(&ast, root)
            .err()
            .map(|e| e.to_string())
    }

    /// Runs `source` under `root` on both VMs, which must agree on the value or
    /// the failure. The analyzer is not run here, so a runtime refusal is the
    /// VM's own rather than the analyzer's.
    #[track_caller]
    fn both_engines(source: &str, root: &std::path::Path) -> Result<Value, Error> {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");

        let (mut walker, walked) = redblue::run_isolated_in(&ast, root);
        let _ = walker.take_output();

        let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
        let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
        vm.set_echo(false);
        let compiled = vm.run(&chunk);
        let _ = vm.take_output();

        match (&walked, &compiled) {
            (Ok(left), Ok(right)) => assert_eq!(left, right, "the two engines disagreed"),
            (Err(left), Err(right)) => assert_eq!(
                left.to_string(),
                right.to_string(),
                "the two engines refused `{source}` differently"
            ),
            _ => panic!(
                "the engines disagreed on `{source}`: walker {walked:?}, bytecode {compiled:?}"
            ),
        }
        walked
    }

    #[track_caller]
    fn analysis_refusal(source: &str, root: &std::path::Path, expected: &str) {
        let refusal = analyze_failure(source, root)
            .unwrap_or_else(|| panic!("`{source}` should have been refused by the analyzer"));
        assert!(
            refusal.contains(expected),
            "the analyzer should say `{expected}`, got: {refusal}"
        );
    }

    #[track_caller]
    fn runtime_refusal(source: &str, root: &std::path::Path, expected: &str) {
        match both_engines(source, root) {
            Err(Error::Runtime(message, _)) => assert!(
                message.contains(expected),
                "the runtime should say `{expected}`, got: {message}"
            ),
            other => panic!("`{source}` should fail with a Runtime error, got {other:?}"),
        }
    }

    /// Both engines must refuse with exactly `expected` at a known span. Unlike
    /// `both_engines`, this does not require the two engines' error spans to be
    /// textually identical: a runtime error inside a module file is located at
    /// the module line by the walker and at the import by the bytecode VM.
    #[track_caller]
    fn both_refuse_with(source: &str, root: &std::path::Path, expected: &str) {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");

        let (mut walker, walked) = redblue::run_isolated_in(&ast, root);
        let _ = walker.take_output();
        match walked {
            Err(Error::Runtime(message, span)) => {
                assert_eq!(message, expected, "walker message for `{source}`");
                assert!(span.is_known(), "walker should report a known span");
            }
            other => panic!("walker should refuse `{source}`, got {other:?}"),
        }

        let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
        let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
        vm.set_echo(false);
        let compiled = vm.run(&chunk);
        let _ = vm.take_output();
        match compiled {
            Err(Error::Runtime(message, span)) => {
                assert_eq!(message, expected, "bytecode message for `{source}`");
                assert!(span.is_known(), "bytecode should report a known span");
            }
            other => panic!("bytecode should refuse `{source}`, got {other:?}"),
        }
    }

    #[test]
    fn edge_a_private_module_helper_is_refused_from_outside() {
        let root = module_root(
            "private-helper",
            "Calc.rb",
            "module Calc\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 export all\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Calc as C\nC.square(4)", &root).expect("Calc.square is public"),
            number("16"),
            "a public member must still be callable through the alias"
        );
        analysis_refusal(
            "import Calc as C\nC.hidden_helper(1)",
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
        runtime_refusal(
            "import Calc as C\nC.hidden_helper(1)",
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
    }

    /// A binding that spells an imported module or alias shadows it: a nested
    /// declaration, parameter or local of that name is its own value, so a
    /// member call on it must not be refused for matching a private member of
    /// the module the nearer binding shadows.
    #[test]
    fn edge_a_shadowed_module_alias_is_the_local_not_the_module() {
        let root = module_root(
            "shadowed-alias",
            "Calc.rb",
            "module Calc\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let source = "import Calc as C\n\
                      to local_call()\n\
                          object C\n\
                              to can hidden_helper(n)\n\
                                  give back n + 1\n\
                              end\n\
                          end\n\
                          give back C.hidden_helper(1)\n\
                      end\n\
                      local_call()";
        assert!(
            analyze_failure(source, &root).is_none(),
            "the analyzer must not mistake a shadowing local for the module: {:?}",
            analyze_failure(source, &root)
        );
        assert_eq!(
            both_engines(source, &root).expect("the local object should answer"),
            number("2"),
            "a shadowed alias must reach the local's member, not the module's private one"
        );
        // The module itself is still refused when the receiver is not shadowed.
        analysis_refusal(
            "import Calc as C\nC.hidden_helper(1)",
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
    }

    /// A nested module is a boundary of its own: its body cannot reach the
    /// enclosing module's private member, and neither can a dotted self-call
    /// from the declaring module's own body — the private declaration is
    /// reached by its bare name there, not through the module's namespace.
    #[test]
    fn edge_a_nested_module_cannot_reach_the_enclosing_modules_private_member() {
        let nested = "module Outer\n\
                          private to secret()\n\
                              give back 1\n\
                          end\n\
                          module Inner\n\
                              set leaked to Outer.secret()\n\
                          end\n\
                          export all\n\
                      end\n\
                      import Outer";
        analysis_refusal(
            nested,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Outer' member 'secret' is private",
        );
        runtime_refusal(
            nested,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Outer' has no function 'secret'",
        );
        let own = "module Own\n\
                       private to hidden()\n\
                           give back 1\n\
                       end\n\
                       to open()\n\
                           give back Own.hidden()\n\
                       end\n\
                       export all\n\
                   end\n\
                   import Own\n\
                   Own.open()";
        analysis_refusal(
            own,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Own' member 'hidden' is private",
        );
        runtime_refusal(
            own,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Own' has no function 'hidden'",
        );
    }

    /// The module itself reaches its private helper: a private declaration is
    /// hidden from importers, not deleted from the module that wrote it.
    #[test]
    fn edge_a_module_reaches_its_own_private_helper() {
        let root = module_root(
            "private-own-call",
            "Calc.rb",
            "module Calc\n\
                 private to helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square_plus(n)\n\
                     give back n * n + helper(n)\n\
                 end\n\
                 export all\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Calc as C\nC.square_plus(4)", &root).expect("public wrapper"),
            number("120"),
            "the module's own public function should still call its private helper"
        );
        // The mangled name an importer never writes is unbound as well: the
        // helper is not published at all, not merely guarded on one spelling.
        runtime_refusal(
            "import Calc as C\nCalc_helper(1)",
            &root,
            "Unknown function 'Calc_helper'",
        );
    }

    /// A module written before visibility existed — no modifiers anywhere —
    /// keeps publishing what it always did.
    #[test]
    fn edge_legacy_module_without_modifiers_stays_public() {
        let root = module_root(
            "legacy-module",
            "Legacy.rb",
            "module Legacy\n\
                 to helper(n)\n\
                     give back n + 1\n\
                 end\n\
                 export all\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Legacy as L\nL.helper(1)", &root).expect("legacy helper"),
            number("2"),
            "a legacy module without visibility modifiers must stay callable"
        );
        // And a bare file module with no `module ... end` wrapper at all.
        let bare = module_root(
            "legacy-bare",
            "Bare.rb",
            "to helper(n)\n    give back n + 2\nend\n",
        );
        assert_eq!(
            both_engines("import Bare as B\nB.helper(1)", &bare).expect("bare helper"),
            number("3"),
            "a bare file module without modifiers must stay callable"
        );
    }

    /// `public` is the explicit spelling of the default, and a private helper
    /// in a declared module is kept out of `export all` while the module's own
    /// body still calls it.
    #[test]
    fn edge_declared_module_private_is_hidden_from_export_all() {
        // A function reaches the declarations written before it, so the
        // private helper comes first and the public wrapper above it.
        let source = "module Vault\n\
                          private to unlock()\n\
                              give back 42\n\
                          end\n\
                          public to open()\n\
                              give back unlock()\n\
                          end\n\
                          export all\n\
                      end\n\
                      import Vault\n\
                      Vault.open()";
        assert_eq!(
            both_engines(source, std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
                .expect("Vault.open is public"),
            number("42"),
            "a declared module's public member should reach its private helper"
        );
        let leak = "module Vault\n\
                        private to unlock()\n\
                            give back 42\n\
                        end\n\
                        to open()\n\
                            give back 1\n\
                        end\n\
                        export all\n\
                    end\n\
                    import Vault\n\
                    Vault.unlock()";
        analysis_refusal(
            leak,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Vault' member 'unlock' is private",
        );
        runtime_refusal(
            leak,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            "Module 'Vault' has no function 'unlock'",
        );
    }

    /// Transitive reach: a facade module that re-exports work done by another
    /// module reaches the inner module's public functions and never its private
    /// helper — neither directly nor through the facade.
    #[test]
    fn edge_transitive_reexport_does_not_leak_a_private_helper() {
        let root = module_root(
            "transitive-reexport",
            "Layer.rb",
            "module Layer\n\
                 private to hidden(n)\n\
                     give back n * 10\n\
                 end\n\
                 to work(n)\n\
                     give back hidden(n) + 1\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let source = "module Facade\n\
                          import Layer\n\
                          public to through(n)\n\
                              give back Layer.work(n)\n\
                          end\n\
                          private to sneak(n)\n\
                              give back Layer.hidden(n)\n\
                          end\n\
                          export all\n\
                      end\n\
                      import Facade\n\
                      Facade.through(2)";
        assert_eq!(
            both_engines(source, &root).expect("Facade.through should run"),
            number("21"),
            "a public facade should reach the inner module's public member"
        );
        let direct = "import Layer\nLayer.hidden(2)";
        analysis_refusal(direct, &root, "Module 'Layer' member 'hidden' is private");
        runtime_refusal(direct, &root, "Module 'Layer' member 'hidden' is private");
        // The facade's own private wrapper cannot carry the inner helper out
        // either, whether called as a module member or inside the facade.
        let through_facade = "module Facade\n\
                                  import Layer\n\
                                  to sneak(n)\n\
                                      give back Layer.hidden(n)\n\
                                  end\n\
                                  export all\n\
                              end\n\
                              import Facade\n\
                              Facade.sneak(2)";
        analysis_refusal(
            through_facade,
            &root,
            "Module 'Layer' member 'hidden' is private",
        );
        runtime_refusal(
            through_facade,
            &root,
            "Module 'Layer' member 'hidden' is private",
        );
        let facade_private = "module Facade\n\
                                  import Layer\n\
                                  private to sneak(n)\n\
                                      give back Layer.work(n)\n\
                                  end\n\
                                  to through(n)\n\
                                      give back Layer.work(n)\n\
                                  end\n\
                                  export all\n\
                              end\n\
                              import Facade\n\
                              Facade.sneak(2)";
        analysis_refusal(
            facade_private,
            &root,
            "Module 'Facade' member 'sneak' is private",
        );
        runtime_refusal(
            facade_private,
            &root,
            "Module 'Facade' has no function 'sneak'",
        );
    }

    /// `export` naming a private declaration is refused by name, and a module
    /// cannot export a private helper through a list either.
    #[test]
    fn edge_exporting_a_private_declaration_is_refused() {
        let source = "module M\n\
                          private to hidden()\n\
                              give back 1\n\
                          end\n\
                          export hidden\n\
                      end";
        assert_runtime_error(source, "Module 'M' exports 'hidden', which is private");
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        let compiled = redblue::bytecode::compile_program(&ast);
        match compiled {
            Err(Error::Runtime(message, _)) => assert_eq!(
                message, "Module 'M' exports 'hidden', which is private",
                "the compiler should refuse the same export with the same words"
            ),
            other => panic!("the compiler should refuse exporting a private member, got {other:?}"),
        }
    }

    /// A declaration may carry one visibility modifier, and only on `to`.
    #[test]
    fn edge_duplicate_and_misplaced_visibility_modifiers_are_parser_errors() {
        let parse = |source: &str| {
            let tokens = redblue::lexer::Lexer::tokenize(source)
                .unwrap_or_else(|error| panic!("`{source}` should lex: {error}"));
            redblue::parser::parse(tokens)
                .err()
                .map(|error| error.to_string())
        };

        let duplicate =
            parse("module M\n    public private to f()\n        give back 1\n    end\nend\n")
                .expect("two modifiers on one declaration must be refused");
        assert!(
            duplicate.contains("only one visibility modifier"),
            "the duplicate modifier should be named, got: {duplicate}"
        );
        assert!(
            !duplicate.contains("TokenKind::"),
            "the refusal must not name an internal token kind: {duplicate}"
        );

        for source in [
            "module M\n    private set x to 1\nend\n",
            "module M\n    public constant Y to 2\nend\n",
            "module M\n    private\nend\n",
        ] {
            let message =
                parse(source).unwrap_or_else(|| panic!("`{}` should be refused", source.trim()));
            assert!(
                message.contains("`to` declaration"),
                "the refusal of `{}` should say the modifier marks a `to` declaration, got: {message}",
                source.trim()
            );
        }

        // A modifier on its own at the top level is the same refusal, so the
        // word cannot be left as an ignored expression the way it was before
        // it was a keyword.
        let stray = parse("private\n").expect("a stray `private` is not an expression");
        assert!(
            stray.contains("`to` declaration"),
            "a stray modifier should be refused as one, got: {stray}"
        );
    }

    /// `rb format` must not drop the modifier: a formatted module that lost
    /// `private` would silently publish a helper the writer hid.
    #[test]
    fn edge_private_modifier_survives_formatting() {
        let source = "module M\n\
                          to open()\n\
                              give back 1\n\
                          end\n\
                          private to hidden()\n\
                              give back 2\n\
                          end\n\
                          export all\n\
                      end\n";
        let formatted = redblue::formatter::format(source).expect("formatting should succeed");
        assert!(
            formatted.contains("private to hidden()"),
            "the formatter dropped the private modifier:\n{formatted}"
        );
        assert_eq!(
            redblue::formatter::format(&formatted).expect("formatting a second time"),
            formatted,
            "formatting a private declaration must be stable"
        );

        let root = module_root(
            "formatted-private",
            "Mine.rb",
            &formatted.replace("module M", "module Mine"),
        );
        runtime_refusal(
            "import Mine as M\nM.hidden()",
            &root,
            "Module 'Mine' member 'hidden' is private",
        );
    }

    /// An explicit `public` is the default marker, so formatting
    /// `public to open()` canonicalizes it to `to open()` deterministically.
    #[test]
    fn edge_explicit_public_modifier_formats_to_the_default() {
        let source = "module M\n\
                          public to open()\n\
                              give back 1\n\
                          end\n\
                          export all\n\
                      end\n";
        let formatted = redblue::formatter::format(source).expect("formatting should succeed");
        assert!(
            formatted.contains("to open()"),
            "the public declaration should remain: {formatted}"
        );
        assert!(
            !formatted.contains("public to open()"),
            "an explicit `public` should canonicalize to the default: {formatted}"
        );
        assert_eq!(
            redblue::formatter::format(&formatted).expect("formatting a second time"),
            formatted,
            "formatting an explicit public declaration must be stable"
        );
    }

    /// A declaration marked `public` explicitly is published, and a shorthand
    /// alongside private helpers keeps the module's whole public surface.
    #[test]
    fn edge_public_marker_publishes_the_declaration() {
        let root = module_root(
            "public-marker",
            "Shop.rb",
            "module Shop\n\
                 public to price(n)\n\
                     give back n * 2\n\
                 end\n\
                 private to margin(n)\n\
                     give back n + 5\n\
                 end\n\
                 export all\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Shop as S\nS.price(4)", &root).expect("public declaration"),
            number("8"),
            "an explicit `public` should be published"
        );
        runtime_refusal(
            "import Shop as S\nS.margin(4)",
            &root,
            "Module 'Shop' member 'margin' is private",
        );
    }

    /// `public` and `private` are keywords now, so neither can name a variable
    /// or a declaration: the parser must refuse them rather than let a module
    /// spell a binding that looks like a visibility marker.
    #[test]
    fn edge_visibility_keywords_are_reserved_from_identifier_positions() {
        let parse = |source: &str| {
            let tokens = redblue::lexer::Lexer::tokenize(source)
                .unwrap_or_else(|error| panic!("`{source}` should lex: {error}"));
            redblue::parser::parse(tokens)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| panic!("`{}` should be a parser error", source.trim()))
        };

        let tokens = redblue::lexer::Lexer::tokenize("set public to 1\n")
            .expect("the reserved word should still lex");
        let parsed = redblue::parser::parse(tokens);
        assert!(
            parsed.is_err(),
            "a declaration named `public` must be refused by the parser"
        );
        let assignment = parsed.expect_err("checked above").to_string();
        assert!(
            assignment.contains("public") && assignment.contains("reserved word"),
            "a declaration named `public` should name the reserved word, got: {assignment}"
        );
        let declaration = parse("to private()\n    give back 1\nend\n");
        assert!(
            declaration.contains("private") && declaration.contains("reserved word"),
            "a declaration named `private` should name the reserved word, got: {declaration}"
        );
    }

    /// A bare module file — no `module ... end` wrapper — still honours a
    /// `private` helper, keeping it callable inside the file and hiding it
    /// from importers exactly like a wrapped module.
    #[test]
    fn edge_bare_module_file_honors_private_modifier() {
        let root = module_root(
            "bare-private",
            "BareHidden.rb",
            "private to hidden(n)\n\
                 give back n + 10\n\
             end\n\
             to open(n)\n\
                 give back hidden(n) + 1\n\
             end\n",
        );
        assert_eq!(
            both_engines("import BareHidden as B\nB.open(1)", &root)
                .expect("the bare module's public wrapper should run"),
            number("12"),
            "a bare module file should reach its own private helper by bare name"
        );
        analysis_refusal(
            "import BareHidden as B\nB.hidden(1)",
            &root,
            "Module 'BareHidden' member 'hidden' is private",
        );
        runtime_refusal(
            "import BareHidden as B\nB.hidden(1)",
            &root,
            "Module 'BareHidden' member 'hidden' is private",
        );
    }

    /// An explicit export list that mixes public and private names is refused
    /// for the private member; the public name beside it does not excuse it.
    #[test]
    fn edge_export_list_mixing_public_and_private_refuses_the_private_name() {
        let source = "module M\n\
                          private to hidden()\n\
                              give back 1\n\
                          end\n\
                          to open()\n\
                              give back 2\n\
                          end\n\
                          export open, hidden\n\
                      end";
        assert_runtime_error(source, "Module 'M' exports 'hidden', which is private");
    }

    /// A bare module file whose only declaration is `private` publishes
    /// nothing: the refusal is a failure, not a silently missing member.
    #[test]
    fn edge_private_only_bare_module_hides_its_only_member() {
        let root = module_root(
            "bare-private-only",
            "OnlyHidden.rb",
            "private to hidden()\n\
                 give back 7\n\
             end\n",
        );
        analysis_refusal(
            "import OnlyHidden as H\nH.hidden()",
            &root,
            "Module 'OnlyHidden' member 'hidden' is private",
        );
        runtime_refusal(
            "import OnlyHidden as H\nH.hidden()",
            &root,
            "Module 'OnlyHidden' member 'hidden' is private",
        );
        let tokens = redblue::lexer::Lexer::tokenize("import OnlyHidden as H\nH.hidden()\n")
            .expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        assert!(
            redblue::analyzer::analyze_in(&ast, &root).is_err(),
            "the analyzer must refuse the private-only module's member"
        );
    }

    /// Importing the same module under two spellings must not let the second
    /// alias reach a private member that the first alias is refused.
    #[test]
    fn edge_private_member_is_refused_through_every_alias() {
        let root = module_root(
            "private-two-aliases",
            "Twice.rb",
            "module Twice\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 to open()\n\
                     give back 2\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let source = "import Twice as A\n\
                      import Twice as B\n\
                      A.open()\n\
                      B.hidden()";
        analysis_refusal(source, &root, "Module 'Twice' member 'hidden' is private");
        assert!(
            both_engines(source, &root).is_err(),
            "neither alias may reach the module's private member"
        );
    }

    /// An empty declared module exports no members, so a call on it is a clean
    /// refusal rather than a panic in either engine.
    #[test]
    fn edge_empty_visibility_module_exports_no_members() {
        let root = module_root(
            "empty-module",
            "Empty.rb",
            "module Empty\n\
                 export all\n\
             end\n",
        );
        assert!(
            both_engines("import Empty as E\nE.missing()", &root).is_err(),
            "both engines must refuse a member of an empty module"
        );
        runtime_refusal(
            "import Empty as E\nE.missing()",
            &root,
            "Module 'Empty' has no function 'missing'",
        );
    }

    /// A module file's explicit export list decides what it publishes: a
    /// public declaration left off the list stays inside the module on both
    /// VMs, while the listed one remains callable.
    #[test]
    fn edge_module_file_explicit_export_list_publishes_only_listed_members() {
        let root = module_root(
            "file-explicit-export-list",
            "Listed.rb",
            "module Listed\n\
                 to listed()\n\
                     give back 1\n\
                 end\n\
                 to unlisted()\n\
                     give back 2\n\
                 end\n\
                 export listed\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Listed as L\nL.listed()", &root).expect("listed member"),
            number("1"),
            "a member named by the export list must stay callable"
        );
        runtime_refusal(
            "import Listed as L\nL.unlisted()",
            &root,
            "Module 'Listed' has no function 'unlisted'",
        );
    }

    /// A module file's explicit export list also hides its `set`, `constant`
    /// and multiple-assignment variables that are left off the list: the listed
    /// variable stays readable, while an unlisted one is unknown to the importer
    /// on the analyzer and both VMs even though the module's own functions read
    /// it.
    #[test]
    fn edge_module_file_export_list_hides_unlisted_variables() {
        let root = module_root(
            "file-export-list-variables",
            "Internal.rb",
            "module Internal\n\
                 set listed to 42\n\
                 set hidden to 7\n\
                 constant SECRET to 99\n\
                 set left, right to 1, 2\n\
                 to summarize()\n\
                     give back hidden + SECRET + left + right\n\
                 end\n\
                 export listed, summarize\n\
             end\n",
        );
        assert!(
            analyze_failure("import Internal\nsay listed", &root).is_none(),
            "a listed module-file variable stays visible to the analyzer"
        );
        assert_eq!(
            both_engines("import Internal\nlisted", &root).expect("listed variable"),
            number("42"),
            "a listed module-file variable must stay bound in the importer"
        );
        assert_eq!(
            both_engines("import Internal as I\nI.summarize()", &root)
                .expect("module function reads its hidden variables"),
            number("109"),
            "the module's own function must still read its unlisted variables"
        );
        for hidden in ["hidden", "SECRET", "left", "right"] {
            let read = format!("import Internal\nsay {hidden}");
            analysis_refusal(&read, &root, &format!("Unknown variable '{hidden}'"));
            runtime_refusal(&read, &root, &format!("Unknown variable '{hidden}'"));
        }
        assert_eq!(
            both_engines(
                "import Internal\nset hidden to 5\nset SECRET to 6\nhidden + SECRET",
                &root,
            )
            .expect("hidden names stay free in the importer"),
            number("11"),
            "an unlisted variable must not reserve a global or constant name"
        );
    }

    /// A module file's explicit export list must be validated as well: naming
    /// a private helper is refused rather than silently omitting it.
    #[test]
    fn edge_module_file_export_list_naming_private_is_refused() {
        let root = module_root(
            "file-export-private",
            "Guarded.rb",
            "module Guarded\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 to open()\n\
                     give back 2\n\
                 end\n\
                 export open, hidden\n\
             end\n",
        );
        runtime_refusal(
            "import Guarded as G\nG.open()",
            &root,
            "Module 'Guarded' exports 'hidden', which is private",
        );
    }

    /// A module file that declares an object and exports it by name is refused
    /// as non-exportable rather than falsely told the object is undefined.
    #[test]
    fn edge_module_file_export_list_naming_an_object_is_refused() {
        let root = module_root(
            "file-export-object",
            "Shapes.rb",
            "object Shape\n\
                 has sides default 4\n\
             end\n\
             export Shape\n",
        );
        runtime_refusal(
            "import Shapes as S\n1",
            &root,
            "Module 'Shapes' exports 'Shape', which is an object declaration and cannot be exported",
        );

        let declared = "module M\n\
                        object Box\n\
                            has width default 1\n\
                        end\n\
                        export Box\n\
                    end\n";
        let expected =
            "Module 'M' exports 'Box', which is an object declaration and cannot be exported";
        assert_runtime_error(declared, expected);
        let tokens = redblue::lexer::Lexer::tokenize(declared).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        match redblue::bytecode::compile_program(&ast) {
            Err(Error::Runtime(message, _)) => assert_eq!(
                message, expected,
                "the compiler should refuse exporting an object with the same words"
            ),
            other => panic!("the compiler should refuse exporting an object, got {other:?}"),
        }
    }

    /// A same-scope `set`, `set ... , ...` or `constant` of an imported
    /// alias replaces that spelling's binding, so later member calls and reads
    /// on it are the new value's rather than the module's private boundary.
    #[test]
    fn edge_a_same_scope_rebinding_of_a_module_alias_is_the_value() {
        let root = module_root(
            "same-scope-module-rebinding",
            "Calc.rb",
            "module Calc\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let set_source = "import Calc as C\n\
                          set C to { hidden_helper: to (x) give back x end }\n\
                          say C.hidden_helper(1)\n\
                          set f to C.hidden_helper\n";
        assert!(
            analyze_failure(set_source, &root).is_none(),
            "a same-scope set rebinding the alias must not be refused as the module's private member: {:?}",
            analyze_failure(set_source, &root)
        );

        let multiple_source = "import Calc as C\n\
                               set other, C to 0, { hidden_helper: to (x) give back x end }\n\
                               say C.hidden_helper(1)\n";
        assert!(
            analyze_failure(multiple_source, &root).is_none(),
            "a same-scope multiple assignment rebinding the alias must not be refused: {:?}",
            analyze_failure(multiple_source, &root)
        );

        let constant_source = "import Calc as C\n\
                               constant C to { hidden_helper: to (x) give back x end }\n\
                               say C.hidden_helper(1)\n";
        assert!(
            analyze_failure(constant_source, &root).is_none(),
            "a same-scope constant rebinding the alias must not be refused: {:?}",
            analyze_failure(constant_source, &root)
        );

        // The module spelling is still refused when nothing rebinds it.
        analysis_refusal(
            "import Calc as C\nC.hidden_helper(1)",
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
    }

    /// A rebinding that supersedes a module alias before a conditional or loop
    /// stays in force after it: restoring the branch's speculative writes must
    /// not put the stale import token back and make the receiver look like the
    /// module again. This also holds for a conditional inside a deferred body.
    #[test]
    fn edge_a_rebinding_before_a_conditional_stays_shadowed_after_it() {
        let root = module_root(
            "rebinding-before-conditional",
            "Calc.rb",
            "module Calc\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let conditional = "import Calc as C\n\
                           set C to { hidden_helper: to (x) give back x end }\n\
                           if yes then\n\
                               set scratch to 1\n\
                           end\n\
                           C.hidden_helper(1)\n";
        assert!(
            analyze_failure(conditional, &root).is_none(),
            "a rebinding before a conditional must remain the receiver after it: {:?}",
            analyze_failure(conditional, &root)
        );

        let deferred = "import Calc as C\n\
                        set C to { hidden_helper: to (x) give back x end }\n\
                        to f()\n\
                            if yes then\n\
                                set scratch to 1\n\
                            end\n\
                            give back C.hidden_helper(1)\n\
                        end\n\
                        f()";
        assert!(
            analyze_failure(deferred, &root).is_none(),
            "a rebinding before a conditional inside a deferred body must remain shadowed: {:?}",
            analyze_failure(deferred, &root)
        );
    }

    /// A reassignment written inside a deferred or conditional body may never
    /// run, so it must not permanently shadow a module alias for statements
    /// after the body; a private call after one is still refused.
    #[test]
    fn edge_a_rebinding_inside_a_deferred_or_conditional_body_does_not_shadow_the_alias() {
        let root = module_root(
            "deferred-module-rebinding",
            "Calc.rb",
            "module Calc\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let deferred_set = "import Calc as C\n\
                            to f()\n\
                                set C to 5\n\
                            end\n\
                            say C.hidden_helper(1)\n";
        analysis_refusal(
            deferred_set,
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
        let deferred_constant = "import Calc as C\n\
                                 to f()\n\
                                     constant C to 5\n\
                                 end\n\
                                 say C.hidden_helper(1)\n";
        analysis_refusal(
            deferred_constant,
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
        let conditional = "import Calc as C\n\
                           if yes then\n\
                               set C to 5\n\
                           end\n\
                           say C.hidden_helper(1)\n";
        analysis_refusal(
            conditional,
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );

        // Inside the deferred body itself the write is still that binding's
        // value, so the body may call a member of the record it assigned.
        let inside = "import Calc as C\n\
                      to f()\n\
                          set C to { hidden_helper: to (x) give back x end }\n\
                          give back C.hidden_helper(1)\n\
                      end\n\
                      f()";
        assert!(
            analyze_failure(inside, &root).is_none(),
            "a write inside a deferred body still shadows the alias there: {:?}",
            analyze_failure(inside, &root)
        );
    }

    /// A bare property read of a private module member is refused by the
    /// analyzer too, not only a dotted call: the member is out of reach in
    /// either spelling.
    #[test]
    fn edge_property_access_to_a_private_module_member_is_refused() {
        let root = module_root(
            "private-property-access",
            "Calc.rb",
            "module Calc\n\
                 private to hidden_helper(n)\n\
                     give back n + 100\n\
                 end\n\
                 to square(n)\n\
                     give back n * n\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let source = "import Calc as C\nset f to C.hidden_helper\n";
        analysis_refusal(
            source,
            &root,
            "Module 'Calc' member 'hidden_helper' is private",
        );
        assert!(
            both_engines(source, &root).is_err(),
            "both VMs must refuse reading a private module member"
        );
        // A public member remains readable as a property.
        assert!(
            analyze_failure("import Calc as C\nset f to C.square\n", &root).is_none(),
            "a public module member must remain readable"
        );
    }

    /// A conditional `module` declaration that introduces its name — even one
    /// also bound by an ordinary variable earlier — still owns that spelling
    /// after the branch: a later dotted call to its private member is refused
    /// by the analyzer and both VMs instead of the alias scope pointing at the
    /// branch scope that was popped.
    #[test]
    fn edge_a_conditional_module_declaration_reusing_a_variable_name_refuses_private() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let source = "set M to nothing\n\
                      if yes then\n\
                          module M\n\
                              private to hidden()\n\
                                  give back 1\n\
                              end\n\
                              export all\n\
                          end\n\
                      end\n\
                      M.hidden()\n";
        analysis_refusal(source, root, "Module 'M' member 'hidden' is private");
        assert!(
            both_engines(source, root).is_err(),
            "both VMs must refuse the conditional module's private member"
        );
    }

    /// A module declared inside a block does not make a same-named parameter
    /// in a later sibling block look like the module, so its dotted call is
    /// not refused against that earlier module's private member table.
    #[test]
    fn edge_a_module_in_a_block_does_not_shadow_a_later_same_named_parameter() {
        let source = "if yes then\n\
                          module M\n\
                              private to hidden()\n\
                                  give back 1\n\
                              end\n\
                          end\n\
                      end\n\
                      to B(M)\n\
                          give back M.hidden()\n\
                      end\n\
                      say B(1)\n";
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        let outcome = redblue::analyzer::analyze(&ast);
        assert!(
            outcome.is_ok(),
            "a parameter in a later scope is not the block-scoped module: {outcome:?}"
        );
    }

    /// A visibility modifier on a `to` declaration that is not a module member
    /// (an object method, a nested function, a block-local function) is refused
    /// rather than accepted and silently discarded.
    #[test]
    fn edge_visibility_modifier_outside_a_module_is_refused() {
        let parse = |source: &str| {
            let tokens = redblue::lexer::Lexer::tokenize(source)
                .unwrap_or_else(|error| panic!("`{source}` should lex: {error}"));
            redblue::parser::parse(tokens)
                .err()
                .map(|error| error.to_string())
        };
        for (source, label) in [
            (
                "object Box\n    private to secret()\n        give back 1\n    end\nend\n",
                "an object method",
            ),
            (
                "object Box\n    public to open()\n        give back 1\n    end\nend\n",
                "an explicit public object method",
            ),
            (
                "to outer()\n    private to inner()\n        give back 1\n    end\n    give back inner()\nend\n",
                "a nested function",
            ),
            (
                "if yes then\n    private to hidden()\n        give back 1\n    end\nend\n",
                "a function inside an if block",
            ),
        ] {
            let message = parse(source)
                .unwrap_or_else(|| panic!("`{label}` must not accept a visibility modifier"));
            assert!(
                message.contains("`to` declaration") && message.contains("module member"),
                "the refusal of `{label}` should name a module member's `to` declaration, got: {message}"
            );
        }

        let tokens = redblue::lexer::Lexer::tokenize(
            "module M\n    private to helper()\n        give back 1\n    end\n    export all\nend\n",
        )
        .expect("module member source should lex");
        assert!(
            redblue::parser::parse(tokens).is_ok(),
            "a private helper directly in a module body remains a valid declaration"
        );
    }

    /// An explicit export list that names only public members is valid when a
    /// private helper also exists: the helper is not rejected just for being
    /// unlisted, and it stays unreachable from outside.
    #[test]
    fn edge_explicit_export_list_omitting_private_member_stays_valid() {
        let root = module_root(
            "explicit-export-omits-private",
            "Selective.rb",
            "module Selective\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 to open()\n\
                     give back hidden() + 1\n\
                 end\n\
                 export open\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Selective as S\nS.open()", &root).expect("public export"),
            number("2"),
            "an explicit export list naming only public members should keep working"
        );
        analysis_refusal(
            "import Selective as S\nS.hidden()",
            &root,
            "Module 'Selective' member 'hidden' is private",
        );
        runtime_refusal(
            "import Selective as S\nS.hidden()",
            &root,
            "Module 'Selective' member 'hidden' is private",
        );
    }

    /// A private helper may recurse inside its own module — the boundary is
    /// crossed by external callers only — and the external call is still
    /// refused by the analyzer and both VMs.
    #[test]
    fn edge_a_private_recursive_helper_is_callable_inside_but_not_outside() {
        let root = module_root(
            "private-recursive-helper",
            "Recursive.rb",
            "module Recursive\n\
                 private to countdown(n)\n\
                     if n <= 0 then\n\
                         give back 0\n\
                     end\n\
                     give back countdown(n - 1) + 1\n\
                 end\n\
                 to run(n)\n\
                     give back countdown(n)\n\
                 end\n\
                 export all\n\
             end\n",
        );
        assert_eq!(
            both_engines("import Recursive as R\nR.run(3)", &root).expect("private recursion"),
            number("3"),
            "a private recursive helper should stay callable from its own module"
        );
        analysis_refusal(
            "import Recursive as R\nR.countdown(3)",
            &root,
            "Module 'Recursive' member 'countdown' is private",
        );
        runtime_refusal(
            "import Recursive as R\nR.countdown(3)",
            &root,
            "Module 'Recursive' member 'countdown' is private",
        );
    }

    /// Private metadata belongs to one module: another module's public member
    /// with the same name remains callable while the first module's private
    /// helper stays hidden.
    #[test]
    fn edge_private_names_do_not_leak_between_modules() {
        let root = module_root(
            "private-name-isolation",
            "PrivateOne.rb",
            "module PrivateOne\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 to open()\n\
                     give back 2\n\
                 end\n\
                 export all\n\
             end\n",
        );
        fs::write(
            root.join("modules").join("PublicOther.rb"),
            "module PublicOther\n\
                 to hidden()\n\
                     give back 3\n\
                 end\n\
                 export all\n\
             end\n",
        )
        .expect("second module file should be writable");
        assert_eq!(
            both_engines("import PublicOther as P\nP.hidden()", &root).expect("public hidden"),
            number("3"),
            "another module's public member with the same name must stay callable"
        );
        let hidden_call = "import PrivateOne as Q\nQ.hidden()";
        analysis_refusal(
            hidden_call,
            &root,
            "Module 'PrivateOne' member 'hidden' is private",
        );
        let tokens = redblue::lexer::Lexer::tokenize(hidden_call).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        assert!(
            redblue::analyzer::analyze_in(&ast, &root).is_err(),
            "the analyzer must refuse the private member of the module that hid it"
        );
        runtime_refusal(
            hidden_call,
            &root,
            "Module 'PrivateOne' member 'hidden' is private",
        );
    }

    /// A `module` or `import` written in a branch or body must not rewrite an
    /// outer module's privacy boundary. Before the fix, the branch body
    /// overwrote `module_privates["Calc"]` and the analyzer stopped seeing
    /// `hidden` as private even though the runtime still refused the call.
    /// A conditional `import Other as X` does rebind `X` when its branch runs,
    /// so the analyzer and both VMs must agree that `X.hidden()` reaches
    /// `Other`'s public member; a deferred `import` may never run at all, so
    /// the outer alias remains `Calc` after the definition.
    #[test]
    fn edge_a_module_metadata_mutation_inside_a_deferred_or_conditional_body_does_not_leak() {
        let root = module_root(
            "module-metadata-branch-leak",
            "Calc.rb",
            "module Calc\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 export all\n\
             end\n",
        );
        fs::write(
            root.join("modules").join("Other.rb"),
            "module Other\n\
                 to hidden()\n\
                     give back 2\n\
                 end\n\
                 export all\n\
             end\n",
        )
        .expect("second module file should be writable");
        let expected = "Module 'Calc' member 'hidden' is private";

        let conditional_module = "import Calc as X\n\
                                  if yes then\n\
                                      module Calc\n\
                                          export all\n\
                                      end\n\
                                  end\n\
                                  X.hidden()\n";
        analysis_refusal(conditional_module, &root, expected);

        // The module's own name, without an alias, is the spelling the branch
        // declaration used to break by leaving its alias scope pointing at a
        // popped branch scope.
        let conditional_module_direct = "import Calc\n\
                                         if no then\n\
                                             module Calc\n\
                                                 export all\n\
                                             end\n\
                                         end\n\
                                         Calc.hidden()\n";
        analysis_refusal(conditional_module_direct, &root, expected);
        runtime_refusal(conditional_module_direct, &root, expected);

        let deferred_module_direct = "import Calc\n\
                                      to f()\n\
                                          module Calc\n\
                                              export all\n\
                                          end\n\
                                      end\n\
                                      Calc.hidden()\n";
        analysis_refusal(deferred_module_direct, &root, expected);
        runtime_refusal(deferred_module_direct, &root, expected);

        let deferred_module = "import Calc as X\n\
                               to f()\n\
                                   module Calc\n\
                                       export all\n\
                                   end\n\
                               end\n\
                               X.hidden()\n";
        analysis_refusal(deferred_module, &root, expected);

        let conditional_import = "import Calc as X\n\
                                  if yes then\n\
                                      import Other as X\n\
                                  end\n\
                                  X.hidden()\n";
        let refusal = analyze_failure(conditional_import, &root);
        assert!(
            refusal.is_none(),
            "a conditional import that runs rebinds the alias the VMs use: {refusal:?}"
        );
        assert_eq!(
            both_engines(conditional_import, &root)
                .expect("the VMs should run the rebinding conditional import"),
            number("2"),
            "both VMs should reach Other's public hidden after the branch"
        );

        let deferred_import = "import Calc as X\n\
                               to f()\n\
                                   import Other as X\n\
                               end\n\
                               X.hidden()\n";
        analysis_refusal(deferred_import, &root, expected);
    }

    /// The first import of a module inside a conditional branch still records
    /// that module's private boundary. Restoring the module metadata after the
    /// branch must not erase what a branch-local import learned: when the
    /// branch runs, both VMs execute the import and refuse the private call.
    #[test]
    fn edge_first_import_inside_conditional_still_refuses_private() {
        let root = module_root(
            "first-import-inside-conditional",
            "Calc.rb",
            "module Calc\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 export all\n\
             end\n",
        );
        let expected = "Module 'Calc' member 'hidden' is private";
        let source = "if yes then\n\
                          import Calc as X\n\
                      end\n\
                      X.hidden()\n";
        analysis_refusal(source, &root, expected);
        runtime_refusal(source, &root, expected);
    }

    /// An unlisted module-file variable follows the same constant rules as a
    /// published one: a second `constant` is a duplicate declaration and a
    /// `set` after a `constant` is refused, rather than the module's own scope
    /// silently overwriting the first value.
    #[test]
    fn edge_unlisted_module_file_variables_keep_constant_refusals() {
        for (case, body, expected) in [
            (
                "unlisted-duplicate-constant",
                "constant x to 1\n\
                 constant x to 2",
                "Constant 'x' is already declared",
            ),
            (
                "unlisted-set-after-constant",
                "constant x to 1\n\
                 set x to 2",
                "Cannot assign to constant 'x'",
            ),
        ] {
            let root = module_root(
                case,
                "Hidden.rb",
                &format!(
                    "module Hidden\n\
                         {body}\n\
                         to read_x()\n\
                             give back x\n\
                         end\n\
                         export read_x\n\
                     end\n"
                ),
            );
            both_refuse_with("import Hidden as H\nH.read_x()", &root, expected);
        }

        // Exporting the same name must not change the declaration from an
        // error into a silent overwrite: the published spelling refuses the
        // same two bodies with the same messages.
        for (case, body, expected) in [
            (
                "exported-duplicate-constant",
                "constant x to 1\n\
                 constant x to 2",
                "Constant 'x' is already declared",
            ),
            (
                "exported-set-after-constant",
                "constant x to 1\n\
                 set x to 2",
                "Cannot assign to constant 'x'",
            ),
        ] {
            let root = module_root(
                case,
                "Shown.rb",
                &format!(
                    "module Shown\n\
                         {body}\n\
                         export x\n\
                     end\n"
                ),
            );
            both_refuse_with("import Shown\nsay x", &root, expected);
        }

        // `set` followed by `constant` is allowed in both spellings, matching
        // a plain program, and the constant's value is what the module reads.
        for (case, name) in [
            ("unlisted-set-then-constant", "Hidden2"),
            ("exported-set-then-constant", "Shown2"),
        ] {
            let unlisted = case.starts_with("unlisted");
            let export = if unlisted { "read_x" } else { "x" };
            let root = module_root(
                case,
                &format!("{name}.rb"),
                &format!(
                    "module {name}\n\
                         set x to 1\n\
                         constant x to 2\n\
                         to read_x()\n\
                             give back x\n\
                         end\n\
                         export {export}\n\
                     end\n"
                ),
            );
            let source = if unlisted {
                "import Hidden2 as H\nH.read_x()"
            } else {
                "import Shown2\nx"
            };
            assert_eq!(
                both_engines(source, &root).expect("set then constant should run"),
                number("2"),
                "both engines should keep the constant's value in `{case}`"
            );
        }
    }

    /// A multiple assignment is checked before any target is written, so an
    /// unlisted module-file constant refuses a later `set x, y to ...` with the
    /// published path's message on both engines instead of silently replacing
    /// the constant through `bind_checked`.
    #[test]
    fn edge_unlisted_module_file_constant_refuses_multiple_assignment_rebind() {
        for (case, name, export, source) in [
            (
                "unlisted-multiple-rebind",
                "HiddenMulti",
                "read_x",
                "import HiddenMulti as H\nH.read_x()",
            ),
            (
                "exported-multiple-rebind",
                "ShownMulti",
                "x",
                "import ShownMulti\nx",
            ),
        ] {
            let root = module_root(
                case,
                &format!("{name}.rb"),
                &format!(
                    "module {name}\n\
                         constant x to 1\n\
                         set x, y to 2, 3\n\
                         to read_x()\n\
                             give back x\n\
                         end\n\
                         export {export}\n\
                     end\n"
                ),
            );
            both_refuse_with(source, &root, "Cannot assign to constant 'x'");
        }
    }

    /// A top-level `private to` is accepted because a bare file may be imported
    /// as a module; in a script with no importer the modifier has no observable
    /// effect, and the function remains callable inside its own file.
    #[test]
    fn edge_top_level_private_declaration_is_accepted_and_inert() {
        let source = "private to hidden()\n\
                          give back 7\n\
                      end\n\
                      hidden()\n";
        assert_eq!(
            eval(source),
            number("7"),
            "a top-level private declaration in a standalone script should still run"
        );

        let tokens = redblue::lexer::Lexer::tokenize("private to helper()\n    give back 1\nend\n")
            .expect("top-level private source should lex");
        assert!(
            redblue::parser::parse(tokens).is_ok(),
            "a top-level private declaration is a valid bare-module declaration"
        );
    }
}

/// Declared command-line flags: `sys.parse` and the `Cli` module.
///
/// `sys.argv()` was the whole of the command-line surface, so every program
/// that wanted a flag wrote the same loop and its own usage text. `sys.parse`
/// takes a list of flag records, reads `sys.argv()` (or an explicit argument
/// list), and answers a record of typed fields. The declaration is the only
/// place a flag is named, so the parser and the usage text cannot disagree.
mod cli_flags {
    use std::path::Path;

    use super::*;

    fn cli_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// What both engines made of a program: the value or failure, and the lines
    /// printed. Every CLI case runs through this, so a tree-walking answer that
    /// the bytecode VM does not share fails the test rather than passing half
    /// the contract.
    struct CliRun {
        result: Result<Value, Error>,
        output: Vec<String>,
    }

    #[track_caller]
    fn cli_ran(source: &str) -> CliRun {
        let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
        let ast = redblue::parser::parse(tokens).expect("source should parse");
        redblue::analyzer::analyze_in(&ast, cli_root()).expect("source should analyze");

        let (mut walker, walked) = redblue::run_isolated_in(&ast, cli_root());
        let walked_output = walker.take_output();

        let chunk = redblue::bytecode::compile_program(&ast)
            .unwrap_or_else(|error| panic!("`{source}` should compile, failed with {error:?}"));
        let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(cli_root());
        vm.set_echo(false);
        let compiled = vm.run(&chunk);
        let compiled_output = vm.take_output();

        match (&walked, &compiled) {
            (Ok(walked_value), Ok(compiled_value)) => assert_eq!(
                walked_value, compiled_value,
                "the two engines answered differently for `{source}`"
            ),
            (Err(walked_error), Err(compiled_error)) => {
                assert_eq!(
                    format!("{}: {}", walked_error.label(), walked_error.message()),
                    format!("{}: {}", compiled_error.label(), compiled_error.message()),
                    "the two engines failed differently for `{source}`"
                );
                assert_eq!(
                    walked_error.span(),
                    compiled_error.span(),
                    "the two engines failed at different source spans for `{source}`"
                );
            }
            _ => panic!(
                "the two engines disagree about `{source}`: walked {walked:?}, compiled {compiled:?}"
            ),
        }
        assert_eq!(
            walked_output, compiled_output,
            "the two engines printed different lines for `{source}`"
        );

        CliRun {
            result: walked,
            output: walked_output,
        }
    }

    #[track_caller]
    fn cli_eval(source: &str) -> Value {
        cli_ran(source)
            .result
            .unwrap_or_else(|error| panic!("`{source}` should have run, failed with {error:?}"))
    }

    #[track_caller]
    fn cli_eval_err(source: &str) -> Error {
        cli_ran(source)
            .result
            .expect_err("`source` should have failed")
    }

    #[track_caller]
    fn cli_assert_runtime_error(source: &str, expected: &str) {
        match cli_eval_err(source) {
            Error::Runtime(message, span) => {
                assert_eq!(
                    message, expected,
                    "`{source}` failed with the wrong message"
                );
                assert!(span.is_known(), "`{source}` failed without a source span");
            }
            other => panic!("`{source}` should fail with a Runtime error, got {other:?}"),
        }
    }

    /// Runs `source` and answers the lines it printed, asserting the run succeeded.
    #[track_caller]
    fn cli_output(source: &str) -> Vec<String> {
        let run = cli_ran(source);
        run.result
            .unwrap_or_else(|error| panic!("`{source}` should have run, failed with {error:?}"));
        run.output
    }

    #[track_caller]
    fn cli_field<'a>(record: &'a Value, name: &str) -> &'a Value {
        let ValueKind::Record(fields) = record.kind() else {
            panic!("expected a record, got {}", record.type_name());
        };
        // The cloned handle only borrows the map storage that `record` owns;
        // the test never mutates the record while the borrow is live.
        let map: &redblue::Fields = unsafe { &*redblue::intrusive::Shared::as_ptr(&fields) };
        map.get(name)
            .unwrap_or_else(|| panic!("the record should have a `{name}` field"))
    }

    /// The headline claim: one declaration gives typed, defaulted fields, and
    /// the parser handles a repeated flag (last wins) and a flag after a
    /// positional.
    #[test]
    fn declared_flags_parse_into_a_typed_record() {
        let parsed = cli_eval(
            "set options to [{name: \"output\", type: \"text\", default: \"out.txt\"}, {name: \"count\", type: \"number\", required: yes}, {name: \"verbose\", type: \"yes/no\"}]\n\
             set parsed to sys.parse(options, [\"first\", \"--count\", \"1\", \"--verbose\", \"--count=3\", \"--output\", \"x\"])\n\
             give back parsed",
        );

        assert_eq!(cli_field(&parsed, "count"), &Value::Number(3.0));
        assert_eq!(cli_field(&parsed, "verbose"), &Value::YesNo(true));
        assert_eq!(cli_field(&parsed, "output"), &Value::Text("x".to_string()));
        assert_eq!(cli_field(&parsed, "help"), &Value::YesNo(false));
        assert_eq!(
            cli_field(&parsed, "arguments"),
            &Value::list(vec![Value::Text("first".to_string())]),
            "a flag after a positional and the positional itself should both survive"
        );
        assert!(
            cli_field(&parsed, "usage")
                .to_string()
                .contains("--count <number> (required)"),
            "usage should be generated from the declaration"
        );
    }

    /// A path flag is a path value, not merely the text a path is made of.
    #[test]
    fn edge_path_flags_are_path_values_and_defaults_fill_in() {
        let parsed = cli_eval(
            "set options to [{name: \"where\", type: \"path\", default: \"out.txt\"}, {name: \"flag\", type: \"yes/no\"}]\n\
             set parsed to sys.parse(options)\n\
             give back parsed",
        );

        let where_value = cli_field(&parsed, "where");
        assert_eq!(where_value.type_name(), "path");
        assert_eq!(
            redblue::path::text_of(where_value),
            Some("out.txt"),
            "the default path should carry its text"
        );
        assert_eq!(
            cli_field(&parsed, "flag"),
            &Value::YesNo(false),
            "an absent boolean flag is no, not nothing"
        );
    }

    /// The empty string is a value, `--flag=value` is a spelling, and no
    /// arguments at all still produces the record.
    #[test]
    fn edge_flag_value_forms_cover_equals_empty_and_no_arguments() {
        let parsed = cli_eval(
            "set options to [{name: \"name\", type: \"text\"}]\n\
             give back sys.parse(options, [\"--name=\", \"--name\", \"value\"])",
        );
        assert_eq!(
            cli_field(&parsed, "name"),
            &Value::Text("value".to_string())
        );

        let empty = cli_eval(
            "set options to [{name: \"name\", type: \"text\"}]\n\
             give back sys.parse(options, [\"--name=\", \"after\"])",
        );
        assert_eq!(
            cli_field(&empty, "name"),
            &Value::Text(String::default()),
            "an explicitly empty value is a value, not a missing one"
        );
        assert_eq!(
            cli_field(&empty, "arguments"),
            &Value::list(vec![Value::Text("after".to_string())])
        );

        let none = cli_eval(
            "set options to [{name: \"name\", type: \"text\", default: \"fallback\"}]\n\
             give back sys.parse(options, [])",
        );
        assert_eq!(
            cli_field(&none, "name"),
            &Value::Text("fallback".to_string()),
            "no arguments should leave the default in place"
        );
    }

    /// A `yes/no` flag without `takes_value`, so a switch, refuses an inline
    /// value rather than silently discarding it. That includes `=false`: the
    /// way to spell an explicit boolean is `takes_value: yes` and a separate
    /// value, not an inline value on a switch.
    #[test]
    fn edge_inline_value_on_a_value_less_flag_is_refused() {
        cli_assert_runtime_error(
            "sys.parse([{name: \"verbose\", type: \"yes/no\"}], [\"--verbose=yes\"])",
            "Flag '--verbose' does not take a value",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"verbose\", type: \"yes/no\"}], [\"--verbose=false\"])",
            "Flag '--verbose' does not take a value",
        );
    }

    /// Help is a request about the declaration, not a run with it: a required
    /// flag that was not given is not an error, and `--` ends flag parsing.
    #[test]
    fn edge_help_skips_required_flags_and_double_dash_ends_flags() {
        let parsed = cli_eval(
            "set options to [{name: \"count\", type: \"number\", required: yes}]\n\
             give back sys.parse(options, [\"--help\"])",
        );
        assert_eq!(cli_field(&parsed, "help"), &Value::YesNo(true));
        assert_eq!(
            cli_field(&parsed, "count"),
            &Value::Nothing(),
            "help answers the declaration with no required-flag failure"
        );

        let after = cli_eval(
            "set options to [{name: \"count\", type: \"number\"}]\n\
             give back sys.parse(options, [\"--\", \"--count\", \"3\"])",
        );
        assert_eq!(
            cli_field(&after, "arguments"),
            &Value::list(vec![
                Value::Text("--count".to_string()),
                Value::Text("3".to_string())
            ]),
            "everything after `--` is positional, even text that looks like a flag"
        );
    }

    /// Unknown, missing and wrongly typed values are catchable failures naming
    /// the flag, rather than a silent `nothing` that travels on as a value.
    #[test]
    fn failures_name_the_flag_that_was_wrong() {
        cli_assert_runtime_error(
            "set options to [{name: \"count\", type: \"number\", required: yes}]\n\
             sys.parse(options, [\"--count\", \"three\"])",
            "Flag '--count' expects a number, but 'three' is not a number",
        );
        cli_assert_runtime_error(
            "set options to [{name: \"count\", type: \"number\", required: yes}]\n\
             sys.parse(options, [])",
            "Missing required flag '--count'",
        );
        cli_assert_runtime_error(
            "set options to [{name: \"count\", type: \"number\"}]\n\
             sys.parse(options, [\"--nope\", \"1\"])",
            "Unknown flag '--nope'",
        );
        cli_assert_runtime_error(
            "set options to [{name: \"name\"}]\n\
             sys.parse(options, [])",
            "Flag '--name' has no type",
        );
    }

    /// The `Cli` module prints the generated usage and does not call the body
    /// when help was asked for; without help the body is called.
    #[test]
    fn cli_module_prints_usage_and_skips_the_body_for_help() {
        let help = "import Cli\n\
                    set options to [{name: \"count\", type: \"number\", required: yes}]\n\
                    Cli.run_with(options, to(parsed)\n\
                        say \"body ran\"\n\
                    end, [\"--help\"])";
        let lines = cli_output(help);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("--count <number> (required)")),
            "help should print the declaration's usage, got {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("--help, -h")),
            "help should mention the help flag itself, got {lines:?}"
        );

        let run = "import Cli\n\
                   set options to [{name: \"count\", type: \"number\", required: yes}]\n\
                   Cli.run_with(options, to(parsed)\n\
                       say \"body ran\"\n\
                   end, [\"--count\", \"1\"])";
        assert_eq!(
            cli_output(run),
            vec!["body ran".to_string()],
            "without help the body is called"
        );

        let through_argv = "import Cli\n\
                            set options to [{name: \"count\", type: \"number\", default: 2}]\n\
                            Cli.run(options, to(parsed)\n\
                                say parsed.count\n\
                            end)";
        assert_eq!(
            cli_output(through_argv),
            vec!["2".to_string()],
            "the two-argument form reads sys.argv(), empty in this harness"
        );
    }

    /// A value-taking flag followed by another flag is a missing value, not a
    /// wrong-type value that quotes the other flag's spelling back at the user.
    #[test]
    fn edge_missing_value_before_another_flag_names_the_flag_and_type() {
        let source = "set options to [{name: \"count\", type: \"number\"}, {name: \"verbose\", type: \"yes/no\"}]\n\
                      sys.parse(options, [\"--count\", \"--verbose\"])";
        match cli_eval_err(source) {
            Error::Runtime(message, span) => {
                assert_eq!(
                    message, "Flag '--count' needs a value of type number",
                    "the failure should name the flag and its type"
                );
                assert!(span.is_known(), "the failure should carry a source span");
            }
            other => panic!("expected a Runtime error, got {other:?}"),
        }

        let ended = "set options to [{name: \"count\", type: \"number\"}]\n\
                     sys.parse(options, [\"--count\", \"--\"])";
        match cli_eval_err(ended) {
            Error::Runtime(message, span) => {
                assert_eq!(
                    message, "Flag '--count' needs a value of type number",
                    "`--` is not a value for `--count`"
                );
                assert!(span.is_known(), "the failure should carry a source span");
            }
            other => panic!("expected a Runtime error, got {other:?}"),
        }

        let unknown = "set options to [{name: \"count\", type: \"number\"}]\n\
                       sys.parse(options, [\"--count\", \"--bogus\"])";
        match cli_eval_err(unknown) {
            Error::Runtime(message, span) => {
                assert_eq!(
                    message, "Unknown flag '--bogus'",
                    "an undeclared flag in value position should name itself, not be swallowed"
                );
                assert!(span.is_known(), "the failure should carry a source span");
            }
            other => panic!("expected a Runtime error, got {other:?}"),
        }

        let unknown_text = "set options to [{name: \"name\", type: \"text\"}]\n\
                            sys.parse(options, [\"--name\", \"--bogus\"])";
        match cli_eval_err(unknown_text) {
            Error::Runtime(message, span) => {
                assert_eq!(
                    message, "Unknown flag '--bogus'",
                    "a text flag must not silently store an undeclared flag as its value"
                );
                assert!(span.is_known(), "the failure should carry a source span");
            }
            other => panic!("expected a Runtime error, got {other:?}"),
        }
    }

    /// The usage text is derived from the declaration, so adding a flag to the
    /// declaration is enough to add it to help.
    #[test]
    fn edge_usage_lists_a_flag_added_to_the_declaration() {
        let before = cli_eval(
            "set options to [{name: \"output\", type: \"text\", help: \"where to write\"}]\n\
             give back sys.parse(options, []).usage",
        );
        let after = cli_eval(
            "set options to [{name: \"output\", type: \"text\", help: \"where to write\"}, \
             {name: \"colour\", type: \"text\", default: \"auto\", help: \"when to colour\"}]\n\
             give back sys.parse(options, []).usage",
        );

        let before_text = match (before).kind() {
            ValueKind::Text(text) => text,
            other => panic!("usage should be text, got {}", other.type_name()),
        };
        let after_text = match (after).kind() {
            ValueKind::Text(text) => text,
            other => panic!("usage should be text, got {}", other.type_name()),
        };

        assert!(
            before_text.contains("--output <text>"),
            "the original declaration should be in help, got {before_text:?}"
        );
        assert!(
            !before_text.contains("--colour"),
            "the flag was not declared yet, so help should not invent it"
        );
        assert!(
            after_text.contains("--colour <text> (default: auto)  when to colour"),
            "a newly declared flag should appear in help with its value type, default and help text, got {after_text:?}"
        );
        assert!(
            after_text.contains("--help, -h"),
            "help should always describe its own flag, got {after_text:?}"
        );
    }

    /// A boolean flag may take an explicit yes/no value, and Unicode text and
    /// path values survive unchanged.
    #[test]
    fn edge_boolean_values_and_unicode_survive_the_parse() {
        let parsed = cli_eval(
            "set options to [{name: \"enabled\", type: \"yes/no\", takes_value: yes}, \
             {name: \"name\", type: \"text\"}, {name: \"where\", type: \"path\"}]\n\
             give back sys.parse(options, [\"--enabled\", \"false\", \"--name\", \"héllo 🌍\", \"--where\", \"dír/文件\"])",
        );

        assert_eq!(cli_field(&parsed, "enabled"), &Value::YesNo(false));
        assert_eq!(
            cli_field(&parsed, "name"),
            &Value::Text("héllo 🌍".to_string())
        );
        assert_eq!(
            redblue::path::text_of(cli_field(&parsed, "where")),
            Some("dír/文件"),
            "a path flag should keep its Unicode text"
        );

        let yes = cli_eval(
            "set options to [{name: \"enabled\", type: \"yes/no\", takes_value: yes}]\n\
             give back sys.parse(options, [\"--enabled=yes\"])",
        );
        assert_eq!(cli_field(&yes, "enabled"), &Value::YesNo(true));
    }

    /// The parse failures are ordinary catchable failures in Redblue, not a
    /// process abort, so a program can print its own message and carry on.
    #[test]
    fn edge_parse_failures_are_catchable_in_redblue() {
        let lines = cli_output(
            "set options to [{name: \"count\", type: \"number\", required: yes}]\n\
             set caught to no\n\
             try\n\
                 sys.parse(options, [\"--count\", \"three\"])\n\
             catch error problem\n\
                 set caught to yes\n\
             end\n\
             say caught\n\
             say \"after\"",
        );
        assert_eq!(
            lines,
            vec!["yes".to_string(), "after".to_string()],
            "the wrong-type failure should be caught and execution should continue"
        );
    }

    /// A declaration is a list of records with known fields, and a shape that
    /// is not one is refused before any argument is read.
    #[test]
    fn declaration_shape_failures_name_the_declaration() {
        cli_assert_runtime_error(
            "sys.parse(\"not a list\", [])",
            "sys.parse expects a list of flag declarations, but was given text",
        );
        cli_assert_runtime_error(
            "sys.parse([\"not a record\"], [])",
            "flag declaration 1 must be a record, but was given text",
        );
        cli_assert_runtime_error(
            "sys.parse([{type: \"text\"}], [])",
            "flag declaration 1 has no name",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: 5, type: \"text\"}], [])",
            "flag declaration 1 has a number name where text belongs",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\"}], [])",
            "Flag '--count' has no type",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: 5}], [])",
            "Flag '--count' has a number type where text belongs",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"integer\"}], [])",
            "Flag '--count' has unknown type 'integer'; expected text, number, yes/no or path",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"enabled\", type: \"boolean\"}], [])",
            "Flag '--enabled' has unknown type 'boolean'; expected text, number, yes/no or path",
        );
    }

    /// The field values of a declaration have types too, and a flag may not
    /// both require a value and supply one.
    #[test]
    fn malformed_declarations_are_refused() {
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\", bogus: yes}], [])",
            "Flag '--count' has an unknown field 'bogus'",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"text\", takes_value: no}], [])",
            "Flag '--count' is text and takes no value, but only a yes/no flag may take no value",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\", required: yes, default: 1}], [])",
            "Flag '--count' cannot be required and have a default",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\", takes_value: \"yes\"}], [])",
            "Flag '--count' has a text takes_value where yes/no belongs",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\", required: \"yes\"}], [])",
            "Flag '--count' has a text required where yes/no belongs",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\", help: 5}], [])",
            "Flag '--count' has a number help where text belongs",
        );
    }

    /// A default must already have the flag's type, because it is handed to the
    /// program without going through the text conversion.
    #[test]
    fn defaults_must_have_the_declared_type() {
        for (declaration, expected) in [
            (
                "{name: \"name\", type: \"text\", default: 1}",
                "Flag '--name' has a number default where text belongs",
            ),
            (
                "{name: \"count\", type: \"number\", default: \"three\"}",
                "Flag '--count' has a text default where number belongs",
            ),
            (
                "{name: \"enabled\", type: \"yes/no\", default: 1}",
                "Flag '--enabled' has a number default where yes/no belongs",
            ),
            (
                "{name: \"where\", type: \"path\", default: 1}",
                "Flag '--where' has a number default where path belongs",
            ),
        ] {
            let source = format!("sys.parse([{declaration}], [])");
            cli_assert_runtime_error(&source, expected);
        }
    }

    /// A name written twice would silently overwrite the first declaration, and
    /// a name the parser reserves would collide with the record it answers.
    #[test]
    fn duplicate_reserved_and_unusable_names_are_refused() {
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\"}, {name: \"count\", type: \"text\"}], [])",
            "Flag '--count' is declared twice",
        );
        for reserved in ["arguments", "help", "usage"] {
            let source = format!("sys.parse([{{name: \"{reserved}\", type: \"text\"}}], [])");
            cli_assert_runtime_error(
                &source,
                &format!("'{reserved}' is a field sys.parse reserves, so it cannot name a flag"),
            );
        }
        cli_assert_runtime_error(
            "sys.parse([{name: \"\", type: \"text\"}], [])",
            "a flag name cannot be empty",
        );
        for unusable in ["-count", "two words", "a=b"] {
            let source = format!("sys.parse([{{name: \"{unusable}\", type: \"text\"}}], [])");
            cli_assert_runtime_error(&source, &format!("'{unusable}' is not a usable flag name"));
        }
    }

    /// The explicit argument list is a list of text, and one item that is not
    /// text names its position rather than being coerced.
    #[test]
    fn argument_list_failures_name_the_item() {
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\"}], [1])",
            "sys.parse expects a list of text arguments, but item 1 is number",
        );
        cli_assert_runtime_error(
            "sys.parse([{name: \"count\", type: \"number\"}], 5)",
            "sys.parse expects its arguments as a list of text, but was given number",
        );
    }

    /// Numbers that parse as a float but are not finite are refused just as
    /// text that is not a number is; negative values are still values because
    /// only another flag ends one.
    #[test]
    fn numeric_boundary_refuses_non_finite_text_and_keeps_negatives() {
        for text in ["NaN", "inf", "-inf", "1e400"] {
            let source = format!(
                "sys.parse([{{name: \"count\", type: \"number\"}}], [\"--count\", \"{text}\"])"
            );
            cli_assert_runtime_error(
                &source,
                &format!("Flag '--count' expects a number, but '{text}' is not a finite number"),
            );
        }

        let negative = cli_eval(
            "give back sys.parse([{name: \"count\", type: \"number\"}], [\"--count\", \"-3\"]).count",
        );
        assert_eq!(negative, Value::Number(-3.0));

        let finite = cli_eval(
            "give back sys.parse([{name: \"count\", type: \"number\"}], [\"--count\", \"1.5\"]).count",
        );
        assert_eq!(finite, Value::Number(1.5));
    }

    /// A negative number is a positional value, not an unknown short flag, so
    /// a command-line tool can be given `-5`; a real unknown short flag is
    /// still refused and names itself.
    #[test]
    fn edge_negative_positionals_are_values_not_unknown_flags() {
        let parsed = cli_eval(
            "set options to [{name: \"count\", type: \"number\"}]\n\
             give back sys.parse(options, [\"-5\", \"--count\", \"-2\", \"-0.5\"])",
        );
        assert_eq!(
            cli_field(&parsed, "arguments"),
            &Value::list(vec![
                Value::Text("-5".to_string()),
                Value::Text("-0.5".to_string())
            ]),
            "negative numbers are positional values, not short flags"
        );
        assert_eq!(cli_field(&parsed, "count"), &Value::Number(-2.0));

        let failed = cli_ran("sys.parse([], [\"-x\"])");
        assert!(
            failed.result.is_err(),
            "an unknown short flag must still be refused, got {:?}",
            failed.result
        );
        match failed.result {
            Err(Error::Runtime(message, span)) => {
                assert_eq!(message, "Unknown flag '-x'");
                assert!(span.is_known(), "the failure should carry a source span");
            }
            other => panic!("expected a Runtime error for `-x`, got {other:?}"),
        }
    }

    /// A repeated flag uses its last value, and a flag after a positional is
    /// still parsed rather than being swallowed into the positionals.
    #[test]
    fn repeated_flags_last_wins_after_a_positional() {
        let parsed = cli_eval(
            "set options to [{name: \"name\", type: \"text\", default: \"fallback\"}]\n\
             give back sys.parse(options, [\"first\", \"--name=one\", \"second\", \"--name\", \"two\"])",
        );
        assert_eq!(
            cli_field(&parsed, "name"),
            &Value::Text("two".to_string()),
            "a repeated flag should keep its last value"
        );
        assert_eq!(
            cli_field(&parsed, "arguments"),
            &Value::list(vec![
                Value::Text("first".to_string()),
                Value::Text("second".to_string())
            ]),
            "flags between positionals should not become positionals"
        );
    }

    /// Help must not run a body that would fail loudly, because help is a
    /// request about the declaration rather than a run with it.
    #[test]
    fn edge_help_does_not_run_a_body_that_would_fail() {
        let lines = cli_output(
            "import Cli\n\
             set options to [{name: \"count\", type: \"number\", required: yes}]\n\
             Cli.run_with(options, to(parsed)\n\
                 sys.parse(\"the body must not run\")\n\
             end, [\"--help\"])",
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("--count <number> (required)")),
            "help should print the generated usage, got {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("--help, -h")),
            "help should mention itself, got {lines:?}"
        );
    }

    /// An empty declaration is legal: no flags, no arguments, and usage that
    /// still describes help itself.
    #[test]
    fn edge_empty_declaration_and_no_arguments() {
        let parsed = cli_eval("give back sys.parse([], [])");
        assert_eq!(
            cli_field(&parsed, "arguments"),
            &Value::list(Vec::new()),
            "no arguments means an empty positional list"
        );
        assert_eq!(cli_field(&parsed, "help"), &Value::YesNo(false));
        let usage = cli_field(&parsed, "usage").to_string();
        assert!(
            usage.contains("Options:") && usage.contains("--help, -h"),
            "usage should still describe help, got {usage:?}"
        );
    }

    /// Help is a request about the declaration even when it stands where a
    /// value was expected, so it does not become a missing-value error.
    #[test]
    fn edge_help_in_value_position_answers_usage() {
        for help in ["--help", "-h"] {
            let source = format!(
                "set options to [{{name: \"count\", type: \"number\", required: yes}}]\n\
                 give back sys.parse(options, [\"--count\", \"{help}\"])"
            );
            let parsed = cli_eval(&source);
            assert_eq!(cli_field(&parsed, "help"), &Value::YesNo(true));
            assert_eq!(
                cli_field(&parsed, "count"),
                &Value::Nothing(),
                "help should skip the required flag even in value position"
            );
        }
    }
}
