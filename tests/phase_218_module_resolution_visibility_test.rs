//! Phase 218 — module resolution and visibility regression coverage.
//!
//! Nightly sweeps after v0.58.2 exposed three module regressions:
//! - a `.rb` path stub under `modules/` outranked a real `.rbl` module;
//! - a package whose only module copy lives in `src/` failed with
//!   `Cannot find module` when an explicit test file was run;
//! - module helper functions were not reachable from later-declared or
//!   unlisted siblings on the tree-walking engine.
//!
//! Every assertion runs both execution engines so the default Bytecode VM and
//! `--interpreter` cannot drift apart again.

use std::fs;
use std::path::{Path, PathBuf};

use redblue::{Error, Value};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-218")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent directory should be creatable");
    }
    fs::write(path, text).expect("fixture file should be writable");
}

fn number(value: f64) -> Value {
    Value::Number(value)
}

/// Runs `source` on both engines under `root`, without the analyzer, matching
/// the runtime-only checks used by `module_system_test`.
#[track_caller]
fn both_engines(source: &str, root: &Path) -> Result<Value, Error> {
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
        _ => {
            panic!("the engines disagreed on `{source}`: walker {walked:?}, bytecode {compiled:?}")
        }
    }
    walked
}

/// Runs `source` through analyzer and both engines, returning the value only
/// when all three accept it and both engines agree.
#[track_caller]
fn analyzed_both_engines(source: &str, root: &Path) -> Value {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, root).expect("the analyzer should accept the program");
    both_engines(source, root).expect("both engines should run the program")
}

#[test]
fn edge_rbl_module_outranks_rb_path_stub_on_both_engines() {
    let dir = scratch_dir("rbl-outranks-rb-stub");
    write(
        &dir.join("modules/gui_scroll_list.rb"),
        "module gui_scroll_list\nend\n",
    );
    write(
        &dir.join("src/gui_scroll_list.rbl"),
        "module gui_scroll_list\n    to new_viewport()\n        give back 1\n    end\n    export all\nend\n",
    );

    let source = "import gui_scroll_list as G\nG.new_viewport()";
    assert_eq!(
        analyzed_both_engines(source, &dir),
        number(1.0),
        "a real src/<name>.rbl module must outrank a modules/<name>.rb stub"
    );

    // A published `.rbl` copy still outranks both its `.rb` sibling and the
    // src/ fallback, preserving the existing modules/ precedence.
    write(
        &dir.join("modules/gui_scroll_list.rbl"),
        "module gui_scroll_list\n    to new_viewport()\n        give back 2\n    end\n    export all\nend\n",
    );
    assert_eq!(
        analyzed_both_engines(source, &dir),
        number(2.0),
        "modules/<name>.rbl must outrank both a modules/ .rb stub and src/<name>.rbl"
    );
}

#[test]
fn edge_package_src_module_resolves_for_explicit_test_file_on_both_engines() {
    for marker in ["rb.toml", "package.json"] {
        let dir = scratch_dir(&format!("package-src-{}", marker.replace('.', "-")));
        write(
            &dir.join(marker),
            if marker == "rb.toml" {
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
            } else {
                "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
            },
        );
        write(
            &dir.join("src/tool.rbl"),
            "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
        );
        let test_file = dir.join("tests/tool_test.rbl");
        write(
            &test_file,
            "test \"answer from src module\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
        );

        for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
            let mut harness = redblue::testing::TestHarness::new();
            harness.set_engine(engine);
            harness
                .run_file(&test_file)
                .expect("the harness should read the package test file");
            let results = harness.results();
            assert_eq!(
                results.passed, 1,
                "the package test should pass on {engine:?} with a {marker} marker: {results:?}"
            );
            assert_eq!(
                results.failed, 0,
                "the package test should not fail on {engine:?} with a {marker} marker: {results:?}"
            );
        }
    }
}

#[test]
fn edge_bundler_embeds_src_module_when_modules_is_absent() {
    let dir = scratch_dir("bundle-src-module");
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 7\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import tool\nsay tool.value()\ntool.value() + 1\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve a package module under src/");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");

    for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
        redblue::run_source_in_with_profile_engine(
            &bundled,
            &dir,
            redblue::stdlib::StdlibProfile::Full,
            engine,
        )
        .unwrap_or_else(|error| panic!("the bundled src module should run on {engine:?}: {error}"));
    }

    assert_eq!(
        both_engines(&bundled, &dir).expect("the bundled src module should answer"),
        number(8.0),
        "the bundled src module must return what it computed after the source is gone"
    );
}

#[test]
fn edge_module_functions_reach_later_sibling_helpers_on_both_engines() {
    let dir = scratch_dir("sibling-helpers");
    write(
        &dir.join("modules/Tool.rbl"),
        "module Tool\n\
         \x20   to answer(n)\n\
         \x20       give back helper(n)\n\
         \x20   end\n\
         \x20   to chain(n)\n\
         \x20       give back helper(helper(n))\n\
         \x20   end\n\
         \x20   to helper(n)\n\
         \x20       give back n + 1\n\
         \x20   end\n\
         \x20   export answer, chain\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import Tool\nTool.answer(4)", &dir),
        number(5.0),
        "a module function must reach an unlisted sibling helper declared after it"
    );
    assert_eq!(
        analyzed_both_engines("import Tool\nTool.chain(4)", &dir),
        number(6.0),
        "a helper called through a sibling must itself reach later module helpers"
    );

    match both_engines("import Tool\nTool.helper(4)", &dir) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'Tool' has no function 'helper'"),
            "an unlisted helper must stay inside the module: {message}"
        ),
        other => panic!("calling an unlisted helper should fail at runtime, got {other:?}"),
    }
}

#[test]
fn edge_declared_module_functions_reach_later_private_helpers_on_both_engines() {
    let source = "module Late\n\
                  \x20   to open(n)\n\
                  \x20       give back hidden(n)\n\
                  \x20   end\n\
                  \x20   private to hidden(n)\n\
                  \x20       give back n + 100\n\
                  \x20   end\n\
                  \x20   export all\n\
                  end\n\
                  Late.open(4)";
    assert_eq!(
        analyzed_both_engines(source, &scratch_dir("declared-sibling-helper")),
        number(104.0),
        "a declared module function must reach a later private sibling helper"
    );
}

#[test]
fn edge_module_top_level_set_can_call_declared_helper_on_both_engines() {
    let dir = scratch_dir("top-level-helper-call");
    write(
        &dir.join("modules/Top.rbl"),
        "module Top\n\
         \x20   to helper(n)\n\
         \x20       give back n + 1\n\
         \x20   end\n\
         \x20   set VALUE to helper(4)\n\
         \x20   export VALUE\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import Top\nVALUE", &dir),
        number(5.0),
        "a module's top-level declaration must run in source order like bytecode"
    );
}

#[test]
fn edge_missing_module_is_refused_cleanly_on_both_engines() {
    let dir = scratch_dir("missing-module");
    match both_engines("import definitely_missing_module\n1", &dir) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Cannot find module 'definitely_missing_module'"),
            "missing module should name the module: {message}"
        ),
        other => panic!("a missing module should be a clean runtime error, got {other:?}"),
    }
}

#[test]
fn edge_src_rbl_module_outranks_src_rb_sibling_on_both_engines() {
    let dir = scratch_dir("src-rbl-outranks-src-rb");
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 11\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.rb"),
        "module tool\n    to value()\n        give back 99\n    end\n    export all\nend\n",
    );

    assert_eq!(
        analyzed_both_engines("import tool\ntool.value()", &dir),
        number(11.0),
        "src/<name>.rbl must outrank a src/<name>.rb sibling on both engines"
    );
}

#[test]
fn edge_modules_redblue_is_outranked_by_src_rbl() {
    let dir = scratch_dir("src-rbl-outranks-modules-redblue");
    write(
        &dir.join("modules/tool.redblue"),
        "module tool\n    to value()\n        give back 99\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 12\n    end\n    export all\nend\n",
    );

    assert_eq!(
        analyzed_both_engines("import tool\ntool.value()", &dir),
        number(12.0),
        "src/<name>.rbl must outrank a modules/<name>.redblue copy on both engines"
    );
}

#[test]
fn edge_module_resolves_from_src_rb_on_both_engines() {
    let dir = scratch_dir("src-rb-module");
    write(
        &dir.join("src/tool.rb"),
        "module tool\n    to value()\n        give back 13\n    end\n    export all\nend\n",
    );

    assert_eq!(
        analyzed_both_engines("import tool\ntool.value()", &dir),
        number(13.0),
        "a module living only at src/<name>.rb must resolve on both engines"
    );
}

#[test]
fn edge_module_resolves_from_src_redblue_on_both_engines() {
    let dir = scratch_dir("src-redblue-module");
    write(
        &dir.join("src/tool.redblue"),
        "module tool\n    to value()\n        give back 14\n    end\n    export all\nend\n",
    );

    assert_eq!(
        analyzed_both_engines("import tool\ntool.value()", &dir),
        number(14.0),
        "a module living only at src/<name>.redblue must resolve on both engines"
    );
}

#[test]
fn edge_bundler_embeds_src_rb_module_when_modules_is_absent() {
    let dir = scratch_dir("bundle-src-rb-module");
    write(
        &dir.join("src/tool.rb"),
        "module tool\n    to value()\n        give back 21\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    write(&entry, "import tool\nsay tool.value()\ntool.value() + 1\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve a package module under src/<name>.rb");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");

    for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
        redblue::run_source_in_with_profile_engine(
            &bundled,
            &dir,
            redblue::stdlib::StdlibProfile::Full,
            engine,
        )
        .unwrap_or_else(|error| {
            panic!("the bundled src rb module should run on {engine:?}: {error}")
        });
    }

    assert_eq!(
        both_engines(&bundled, &dir).expect("the bundled src rb module should answer"),
        number(22.0),
        "the bundled src/<name>.rb module must return what it computed after the source is gone"
    );
}

#[test]
fn edge_private_helper_in_declared_module_is_not_exported() {
    let dir = scratch_dir("private-helper-not-exported");
    let source = "module Guard\n\
                  \x20   private to secret()\n\
                  \x20       give back 3\n\
                  \x20   end\n\
                  \x20   export all\n\
                  end\n\
                  Guard.secret()";
    let result = both_engines(source, &dir);
    assert!(
        result.is_err(),
        "a private helper must not be callable through the module alias, got {result:?}"
    );
    match result {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'Guard' has no function 'secret'"),
            "the refusal should name the private helper: {message}"
        ),
        other => panic!("a private helper call should fail at runtime, got {other:?}"),
    }
}

#[test]
fn edge_missing_module_import_is_an_error_on_both_engines() {
    let dir = scratch_dir("missing-import-err");
    let result = both_engines("import missing_for_error_check\n1", &dir);
    assert!(
        result.is_err(),
        "importing a missing module must be an error on both engines, got {result:?}"
    );
}
