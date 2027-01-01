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
use std::process::Command;
use std::sync::Arc;

use redblue::project::{check_project_root, find_project_root, find_test_root};
use redblue::{CapturedScope, Error, FunctionBody, FunctionValue, Value};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-218")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// A scratch directory inside the system temp directory, so root discovery
/// sees only what the test writes inside it.
fn outside_scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join("rb-redblue-phase-218")
        .join(format!("{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("outside scratch directory should be creatable");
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

#[test]
fn edge_explicit_export_unlisted_helper_reaches_later_unlisted_sibling_on_both_engines() {
    let dir = scratch_dir("explicit-export-chained-helper");
    write(
        &dir.join("modules/Chain.rbl"),
        "module Chain\n\
         \x20   to entry(n)\n\
         \x20       give back helper(n)\n\
         \x20   end\n\
         \x20   to helper(n)\n\
         \x20       give back late(n) + OFFSET\n\
         \x20   end\n\
         \x20   to late(n)\n\
         \x20       give back n + 1\n\
         \x20   end\n\
         \x20   set OFFSET to 100\n\
         \x20   export entry\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import Chain\nChain.entry(4)", &dir),
        number(105.0),
        "an explicit-export entry must reach an unlisted helper that reaches a later unlisted sibling and hidden variable"
    );

    match both_engines("import Chain\nChain.helper(4)", &dir) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'Chain' has no function 'helper'"),
            "the unlisted intermediate helper must stay inside the module: {message}"
        ),
        other => panic!("calling the unlisted helper should fail at runtime, got {other:?}"),
    }
}

#[test]
fn edge_test_root_ignores_intermediate_unrelated_package_marker() {
    let base = scratch_dir("unrelated-package-marker");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    write(
        &base.join("modules/Tool.rbl"),
        "module Tool\n    to value()\n        give back 7\n    end\n    export all\nend\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    for marker in ["package.json", "rb.toml"] {
        let unrelated = base.join(marker.replace('.', "-"));
        write(
            &unrelated.join(marker),
            if marker == "rb.toml" {
                "[package]\nname = \"not-redblue\"\nversion = \"0.1.0\"\n"
            } else {
                "{\"name\":\"not-redblue\"}\n"
            },
        );
        let test_file = unrelated.join("suite.rbl");
        write(
            &test_file,
            "test \"module from enclosing manifest root\"\n    import Tool\n    expect Tool.value() to be 7\nend\n",
        );

        assert_eq!(
            find_test_root(&test_file),
            Some(expected.clone()),
            "a bare {marker} directory with no Redblue package layout must not become the test root"
        );
        assert_eq!(
            find_project_root(&test_file),
            Some(expected.clone()),
            "a bare {marker} directory must not hide the enclosing redblue.manifest"
        );

        let mut harness = redblue::testing::TestHarness::new();
        harness
            .run_file(&test_file)
            .expect("the harness should read the nested test file");
        let results = harness.results();
        assert_eq!(
            (results.passed, results.failed),
            (1, 0),
            "the test should import Tool from the enclosing manifest root despite an intermediate {marker}: {results:?}"
        );
    }
}

#[test]
fn edge_unrelated_js_package_with_src_does_not_shadow_enclosing_manifest() {
    let base = scratch_dir("unrelated-js-package-with-src");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    write(
        &base.join("modules/Tool.rbl"),
        "module Tool\n    to value()\n        give back 7\n    end\n    export all\nend\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    let web = base.join("web");
    write(
        &web.join("package.json"),
        "{\"name\":\"web\",\"version\":\"1.0.0\"}\n",
    );
    write(
        &web.join("src/index.ts"),
        "export const answer: number = 42;\n",
    );
    write(
        &web.join("src/nested/main.js"),
        "module.exports = { answer: 42 };\n",
    );
    let test_file = web.join("checks/suite.rbl");
    write(
        &test_file,
        "test \"module from enclosing manifest root\"\n    import Tool\n    expect Tool.value() to be 7\nend\n",
    );

    assert_eq!(
        find_test_root(&test_file),
        Some(expected.clone()),
        "a JavaScript package.json beside src/ must not become the test root over an enclosing redblue.manifest"
    );
    assert_eq!(
        find_project_root(&test_file),
        Some(expected.clone()),
        "a JavaScript package must not hide the enclosing redblue.manifest"
    );

    let mut harness = redblue::testing::TestHarness::new();
    harness
        .run_file(&test_file)
        .expect("the harness should read the nested test file");
    let results = harness.results();
    assert_eq!(
        (results.passed, results.failed),
        (1, 0),
        "the test should import Tool from the enclosing manifest root despite an intermediate JS package.json + src/: {results:?}"
    );
}

#[test]
fn edge_nested_package_marker_root_beats_enclosing_manifest() {
    let base = scratch_dir("nested-package-marker-vs-manifest");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let enclosing = fs::canonicalize(&base).expect("fixture base should canonicalise");

    for marker in ["rb.toml", "package.json"] {
        let pkg = base.join(marker.replace('.', "-"));
        write(
            &pkg.join(marker),
            if marker == "rb.toml" {
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
            } else {
                "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
            },
        );
        write(
            &pkg.join("src/tool.rbl"),
            "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
        );
        let test_file = pkg.join("tests/tool_test.rbl");
        write(
            &test_file,
            "test \"nested package root\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
        );
        let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

        assert_eq!(
            find_test_root(&test_file),
            Some(expected.clone()),
            "the nearest {marker} package root must win over an enclosing manifest"
        );
        assert_eq!(
            find_project_root(&test_file),
            Some(enclosing.clone()),
            "find_project_root stays manifest-only: a nested {marker} package root must not replace the enclosing redblue.manifest"
        );
    }
}

#[test]
fn edge_same_directory_manifest_takes_precedence_over_package_marker() {
    let dir = scratch_dir("manifest-precedence");
    write(&dir.join("package.json"), "{\"name\":\"tool\"}\n");
    write(&dir.join("src/tool.rbl"), "module tool\nend\n");
    write(&dir.join("redblue.manifest"), "name tool\nbogus line\n");

    let root = fs::canonicalize(&dir).expect("fixture should canonicalise");
    assert_eq!(find_project_root(&dir), Some(root.clone()));
    assert_eq!(find_test_root(&dir.join("src/tool.rbl")), Some(root));

    let error = check_project_root(&dir)
        .expect_err("a same-directory redblue.manifest must be validated even beside package.json");
    let message = error.to_string();
    assert!(
        message.contains("redblue.manifest"),
        "the refusal should name the manifest, got: {message}"
    );
}

#[test]
fn edge_find_project_root_and_bare_rb_test_resolve_package_marker_root() {
    for marker in ["rb.toml", "package.json"] {
        let pkg = outside_scratch_dir(&format!("bare-rb-test-{}", marker.replace('.', "-")));
        write(
            &pkg.join(marker),
            if marker == "rb.toml" {
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
            } else {
                "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
            },
        );
        write(
            &pkg.join("src/tool.rbl"),
            "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
        );
        write(
            &pkg.join("tests/tool_test.rbl"),
            "test \"bare rb test in package\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
        );

        let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");
        assert_eq!(
            find_test_root(&pkg),
            Some(expected.clone()),
            "find_test_root must resolve a {marker} package root without redblue.manifest"
        );
        assert_eq!(
            find_project_root(&pkg),
            None,
            "find_project_root must stay manifest-only and not treat a {marker} package root as a redblue project"
        );
        assert!(
            check_project_root(&pkg).is_ok(),
            "a valid {marker} package root must pass check_project_root"
        );

        let output = Command::new(env!("CARGO_BIN_EXE_rb"))
            .current_dir(&pkg)
            .arg("test")
            .output()
            .expect("rb should be runnable");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "bare `rb test` should run in a {marker} package root, stdout: {stdout} stderr: {stderr}"
        );
        assert!(
            stdout.contains("Passed: 1"),
            "bare `rb test` should run the package's imported-src test for {marker}, stdout: {stdout} stderr: {stderr}"
        );
        let _ = fs::remove_dir_all(&pkg);
    }
}

#[test]
fn edge_bundler_embeds_src_redblue_module_when_modules_is_absent() {
    let dir = scratch_dir("bundle-src-redblue-module");
    write(
        &dir.join("src/tool.redblue"),
        "module tool\n    to value()\n        give back 31\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.redblue");
    write(&entry, "import tool\nsay tool.value()\ntool.value() + 1\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve a package module under src/<name>.redblue");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");

    for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
        redblue::run_source_in_with_profile_engine(
            &bundled,
            &dir,
            redblue::stdlib::StdlibProfile::Full,
            engine,
        )
        .unwrap_or_else(|error| {
            panic!("the bundled src redblue module should run on {engine:?}: {error}")
        });
    }

    assert_eq!(
        both_engines(&bundled, &dir).expect("the bundled src redblue module should answer"),
        number(32.0),
        "the bundled src/<name>.redblue module must return what it computed after the source is gone"
    );
}

#[test]
fn edge_package_marker_that_is_not_a_regular_file_is_refused() {
    for marker in ["rb.toml", "package.json"] {
        let dir = outside_scratch_dir(&format!("non-regular-marker-{}", marker.replace('.', "-")));
        write(
            &dir.join("src/tool.rbl"),
            "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
        );
        write(
            &dir.join("tests/tool_test.rbl"),
            "test \"non-regular marker\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
        );
        fs::create_dir_all(dir.join(marker)).expect("marker directory fixture");
        let expected = fs::canonicalize(&dir).expect("fixture should canonicalise");
        assert_ne!(
            find_test_root(&dir).as_deref(),
            Some(expected.as_path()),
            "a directory named {marker} must not qualify as a package marker"
        );
        assert_eq!(
            find_test_root(&dir),
            None,
            "a directory named {marker} must not make the directory a test root"
        );
        assert!(
            check_project_root(&dir).is_err(),
            "check_project_root must refuse a directory whose {marker} is not a regular file"
        );
        let output = Command::new(env!("CARGO_BIN_EXE_rb"))
            .current_dir(&dir)
            .arg("test")
            .output()
            .expect("rb should be runnable");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "bare `rb test` must refuse a directory whose {marker} is a directory, not run it silently"
        );
        assert!(
            stderr.contains("No Redblue project found"),
            "the refusal must say no Redblue project was found, got: {stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        for marker in ["rb.toml", "package.json"] {
            let dir = outside_scratch_dir(&format!("dangling-marker-{}", marker.replace('.', "-")));
            write(&dir.join("src/tool.rbl"), "module tool\nend\n");
            symlink(dir.join("missing-marker-target"), dir.join(marker))
                .expect("dangling marker symlink fixture");
            assert_eq!(
                find_test_root(&dir),
                None,
                "a dangling {marker} symlink must not make the directory a test root"
            );
            assert!(
                check_project_root(&dir).is_err(),
                "check_project_root must refuse a directory whose {marker} is a dangling symlink"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn edge_package_command_refuses_marker_only_directory_without_manifest() {
    for marker in ["rb.toml", "package.json"] {
        let dir = outside_scratch_dir(&format!(
            "marker-only-package-command-{}",
            marker.replace('.', "-")
        ));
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
        let output = Command::new(env!("CARGO_BIN_EXE_rb"))
            .current_dir(&dir)
            .args(["add", "Foo"])
            .output()
            .expect("rb should be runnable");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "`rb add` in a {marker} marker-only directory must fail without redblue.manifest"
        );
        assert!(
            stderr.contains("No Redblue project found")
                && stderr.contains("redblue.manifest is required"),
            "`rb add` must report that redblue.manifest is required, got: {stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn edge_bundler_prefers_src_rbl_over_modules_rb_stub() {
    let dir = scratch_dir("bundle-src-rbl-over-modules-rb-stub");
    write(
        &dir.join("modules/tool.rb"),
        "module tool\n    to value()\n        give back 99\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 41\n    end\n    export all\nend\n",
    );
    let source = "import tool\ntool.value()";
    let entry = dir.join("main.rbl");
    write(&entry, source);

    let engine_answer =
        both_engines(source, &dir).expect("both engines should resolve src/<name>.rbl first");
    assert_eq!(
        engine_answer,
        number(41.0),
        "engines must prefer src/<name>.rbl over a modules/<name>.rb stub"
    );

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve src/<name>.rbl over a modules/<name>.rb stub");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");
    fs::remove_dir_all(dir.join("modules"))
        .expect("the published module directory should be removable");

    let bundled_answer =
        both_engines(&bundled, &dir).expect("the bundled src rbl module should answer");
    assert_eq!(
        bundled_answer, engine_answer,
        "the bundler must agree with the engines: src/<name>.rbl outranks a modules/<name>.rb stub"
    );
}

#[test]
fn edge_bundler_prefers_src_rbl_over_modules_redblue() {
    let dir = scratch_dir("bundle-src-rbl-over-modules-redblue");
    write(
        &dir.join("modules/tool.redblue"),
        "module tool\n    to value()\n        give back 99\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 42\n    end\n    export all\nend\n",
    );
    let source = "import tool\ntool.value()";
    let entry = dir.join("main.rbl");
    write(&entry, source);

    let engine_answer =
        both_engines(source, &dir).expect("both engines should resolve src/<name>.rbl first");
    assert_eq!(
        engine_answer,
        number(42.0),
        "engines must prefer src/<name>.rbl over modules/<name>.redblue"
    );

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve src/<name>.rbl over modules/<name>.redblue");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");
    fs::remove_dir_all(dir.join("modules"))
        .expect("the published module directory should be removable");

    let bundled_answer =
        both_engines(&bundled, &dir).expect("the bundled src rbl module should answer");
    assert_eq!(
        bundled_answer, engine_answer,
        "the bundler must agree with the engines: src/<name>.rbl outranks modules/<name>.redblue"
    );
}

#[test]
fn edge_bundler_prefers_modules_rbl_over_src_rbl() {
    let dir = scratch_dir("bundle-modules-rbl-over-src-rbl");
    write(
        &dir.join("modules/tool.rbl"),
        "module tool\n    to value()\n        give back 55\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.rbl"),
        "module tool\n    to value()\n        give back 42\n    end\n    export all\nend\n",
    );
    let source = "import tool\ntool.value()";
    let entry = dir.join("main.rbl");
    write(&entry, source);

    let engine_answer =
        both_engines(source, &dir).expect("both engines should resolve modules/<name>.rbl first");
    assert_eq!(
        engine_answer,
        number(55.0),
        "engines must prefer modules/<name>.rbl over src/<name>.rbl"
    );

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve modules/<name>.rbl over src/<name>.rbl");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");
    fs::remove_dir_all(dir.join("modules"))
        .expect("the published module directory should be removable");

    let bundled_answer =
        both_engines(&bundled, &dir).expect("the bundled published rbl module should answer");
    assert_eq!(
        bundled_answer, engine_answer,
        "the bundler must agree with the engines: modules/<name>.rbl outranks src/<name>.rbl"
    );
}

#[test]
fn edge_returned_module_helper_keeps_sibling_scope_on_both_engines() {
    let dir = scratch_dir("returned-helper-scope");
    write(
        &dir.join("modules/Returned.rbl"),
        "module Returned\n\
         \x20   to entry()\n\
         \x20       give back helper\n\
         \x20   end\n\
         \x20   to helper(n)\n\
         \x20       give back late(n) + OFFSET\n\
         \x20   end\n\
         \x20   to late(n)\n\
         \x20       give back n + 1\n\
         \x20   end\n\
         \x20   set OFFSET to 100\n\
         \x20   export entry\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines(
            "import Returned\nset h to Returned.entry()\nh(4)",
            &dir
        ),
        number(105.0),
        "a returned unlisted module helper must keep its later sibling and hidden variable after entry returns"
    );

    assert_eq!(
        analyzed_both_engines(
            "import Returned\nset h to Returned.entry()\nset mapped to map([1, 2], h)\nmapped[0] * 1000 + mapped[1]",
            &dir
        ),
        number(102103.0),
        "an unlisted module helper passed as a callback must keep its later sibling and hidden variable"
    );
}

#[test]
fn edge_src_redblue_module_outranks_modules_rb_stub_for_engines_and_bundler() {
    let dir = scratch_dir("src-redblue-outranks-modules-rb");
    write(
        &dir.join("modules/tool.rb"),
        "module tool\n    to value()\n        give back 99\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("src/tool.redblue"),
        "module tool\n    to value()\n        give back 43\n    end\n    export all\nend\n",
    );
    let source = "import tool\ntool.value()";
    let entry = dir.join("main.rbl");
    write(&entry, source);

    let engine_answer = both_engines(source, &dir)
        .expect("both engines should resolve src/<name>.redblue over modules/<name>.rb");
    assert_eq!(
        engine_answer,
        number(43.0),
        "engines must prefer src/<name>.redblue over a modules/<name>.rb stub"
    );

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the bundler should resolve src/<name>.redblue over a modules/<name>.rb stub");
    fs::remove_dir_all(dir.join("src")).expect("the source module directory should be removable");
    fs::remove_dir_all(dir.join("modules"))
        .expect("the published module directory should be removable");

    let bundled_answer =
        both_engines(&bundled, &dir).expect("the bundled src redblue module should answer");
    assert_eq!(
        bundled_answer, engine_answer,
        "the bundler must agree with the engines: src/<name>.redblue outranks a modules/<name>.rb stub"
    );
}

#[test]
fn edge_package_json_beside_ruby_rb_source_is_not_a_package_root() {
    let base = scratch_dir("ruby-rb-package-json");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    let ruby = base.join("ruby");
    write(
        &ruby.join("package.json"),
        "{\"name\":\"ruby\",\"version\":\"1.0.0\"}\n",
    );
    write(
        &ruby.join("src/tool.rb"),
        "class Tool\n  def answer\n    42\n  end\nend\n",
    );
    let test_file = ruby.join("checks/suite.rbl");
    write(
        &test_file,
        "test \"module from enclosing manifest root\"\n    import Tool\n    expect Tool.value() to be 7\nend\n",
    );

    assert_eq!(
        find_test_root(&test_file),
        Some(expected.clone()),
        "package.json beside a Ruby src/*.rb must not become the test root over an enclosing redblue.manifest"
    );
    assert_eq!(
        find_project_root(&test_file),
        Some(expected),
        "package.json beside a Ruby src/*.rb must not hide the enclosing redblue.manifest"
    );
}

#[test]
fn edge_rb_toml_package_with_legacy_rb_source_is_a_package_root() {
    let base = scratch_dir("rb-toml-legacy-rb-source");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let pkg = base.join("pkg");
    write(
        &pkg.join("rb.toml"),
        "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n",
    );
    write(
        &pkg.join("src/tool.rb"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"legacy rb package root\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );
    let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "an rb.toml [package] marker beside legacy src/*.rb sources must still root its tests"
    );
    assert!(
        check_project_root(&pkg).is_ok(),
        "an rb.toml [package] package with legacy .rb sources must pass check_project_root"
    );
    for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
        let mut harness = redblue::testing::TestHarness::new();
        harness.set_engine(engine);
        harness
            .run_file(&test_file)
            .expect("the harness should read the legacy-rb package test file");
        let results = harness.results();
        assert_eq!(
            (results.passed, results.failed),
            (1, 0),
            "a legacy .rb module in an rb.toml package must resolve on {engine:?}: {results:?}"
        );
    }
}

#[test]
fn edge_rb_toml_package_header_with_trailing_comment_is_accepted() {
    let base = scratch_dir("rb-toml-trailing-comment");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let pkg = base.join("pkg");
    write(
        &pkg.join("rb.toml"),
        "# generated package descriptor\n[package]  # paired with the package name\nname = \"tool\"\nversion = \"0.1.0\"\n",
    );
    write(
        &pkg.join("src/tool.rbl"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"package root with comment\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );
    let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "an rb.toml [package] header followed by a trailing comment must be recognized as a package marker"
    );
    assert!(
        check_project_root(&pkg).is_ok(),
        "a package root with a trailing comment on [package] must pass check_project_root"
    );
}

#[test]
fn edge_rb_toml_non_utf8_marker_is_refused_without_panicking() {
    let base = scratch_dir("rb-toml-non-utf8");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    let pkg = base.join("bad");
    fs::create_dir_all(pkg.join("src")).expect("fixture src directory");
    fs::write(
        pkg.join("rb.toml"),
        b"[package]\nname = \"\xff\"\nversion = \"0.1.0\"\n",
    )
    .expect("invalid UTF-8 marker fixture");
    write(
        &pkg.join("src/tool.rbl"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"invalid marker fallback\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "an rb.toml containing non-UTF-8 bytes must not be accepted as a package marker"
    );
    assert!(
        check_project_root(&pkg).is_err(),
        "check_project_root must refuse a package directory whose rb.toml is not valid UTF-8"
    );
}

#[test]
fn edge_nested_declared_module_keeps_inner_scope_when_reexported_on_both_engines() {
    let source = "module Outer\n\
                  \x20   module Inner\n\
                  \x20       to f()\n\
                  \x20           give back helper()\n\
                  \x20       end\n\
                  \x20       to helper()\n\
                  \x20           give back 7\n\
                  \x20       end\n\
                  \x20       to grab()\n\
                  \x20           give back f\n\
                  \x20       end\n\
                  \x20       export grab\n\
                  \x20   end\n\
                  \x20   set exposed to Inner.grab()\n\
                  \x20   to get()\n\
                  \x20       give back exposed\n\
                  \x20   end\n\
                  \x20   to helper()\n\
                  \x20       give back 99\n\
                  \x20   end\n\
                  \x20   export exposed, get\n\
                  end\n\
                  set h to Outer.get()\n\
                  h() * 1000 + Outer.exposed()";
    assert_eq!(
        both_engines(source, &scratch_dir("nested-declared-module-inner-scope"))
            .expect("a re-exported inner module function must keep its inner sibling scope"),
        number(7007.0),
        "Outer's own helper and scope must not overwrite Inner's scope on a re-exported function"
    );
}

#[test]
fn edge_declared_module_function_reads_later_hidden_set_on_both_engines() {
    let source = "module Ordering\n\
                  \x20   to get()\n\
                  \x20       give back hidden\n\
                  \x20   end\n\
                  \x20   set hidden to 7\n\
                  \x20   export get\n\
                  end\n\
                  Ordering.get()";
    assert_eq!(
        both_engines(
            source,
            &scratch_dir("declared-module-later-hidden-set")
        )
        .expect("a declared module function must read a later hidden set on both engines"),
        number(7.0),
        "declared-module functions must see later non-function module bindings like file modules do"
    );
}

#[test]
fn edge_module_function_scope_equality_matches_scope_identity() {
    let make = |scope: Option<Arc<CapturedScope>>| {
        let body = Arc::new(Vec::new());
        let function = FunctionValue::new(
            "f".to_string(),
            Vec::new(),
            FunctionBody::Statements(body),
            Arc::new(Vec::new()),
        );
        let function = match scope {
            Some(scope) => function.with_module_scope(scope),
            None => function,
        };
        Value::Function(Box::new(function))
    };

    let mut first_entries = CapturedScope::new();
    first_entries.insert("late".to_string(), number(7.0));
    first_entries.insert("helper".to_string(), number(1.0));
    let mut reversed_entries = CapturedScope::new();
    reversed_entries.insert("helper".to_string(), number(1.0));
    reversed_entries.insert("late".to_string(), number(7.0));
    let scope = Arc::new(first_entries);
    let reversed_scope = Arc::new(reversed_entries);

    let left = make(Some(Arc::clone(&scope)));
    let same = make(Some(Arc::clone(&scope)));
    let other_scope = make(Some(reversed_scope));
    let plain = make(None);

    assert_eq!(
        left, same,
        "module functions sharing one scope handle must compare equal regardless of map order"
    );
    assert_ne!(
        left, other_scope,
        "two distinct module scopes with equal-looking entries are not the same scope"
    );
    assert_ne!(
        left, plain,
        "a function with a module scope must not equal an otherwise identical unattached function"
    );
}

#[test]
fn edge_module_function_groupby_hash_agrees_with_equality_on_both_engines() {
    let source = "module Eq\n\
                  \x20   to f()\n\
                  \x20       give back 1\n\
                  \x20   end\n\
                  \x20   to get()\n\
                  \x20       give back f\n\
                  \x20   end\n\
                  \x20   export get\n\
                  end\n\
                  set f1 to Eq.get()\n\
                  set f2 to Eq.get()\n\
                  len(groupby([f1, f2]))";
    assert_eq!(
        analyzed_both_engines(source, &scratch_dir("module-function-groupby-hash")),
        number(1.0),
        "equal module functions must land in one groupby bucket, so their hashes must agree"
    );
}

#[test]
fn edge_module_list_held_function_literal_gains_module_scope_on_both_engines() {
    let source = "module Holder\n\
                  \x20   set handlers to [to (n) give back later(n) end]\n\
                  \x20   to later(n)\n\
                  \x20       give back n + 1\n\
                  \x20   end\n\
                  \x20   to get()\n\
                  \x20       give back handlers[0]\n\
                  \x20   end\n\
                  \x20   export get\n\
                  end\n\
                  set h to Holder.get()\n\
                  h(4)";
    assert_eq!(
        both_engines(source, &scratch_dir("module-list-held-literal"))
            .expect("a list-held module literal must receive the module scope"),
        number(5.0),
        "a function literal held in a module list must reach a later module sibling like a bound function"
    );
}

#[test]
fn edge_module_container_held_declared_helper_reaches_later_sibling_on_both_engines() {
    let source = "module Containers\n\
                  \x20   to entry()\n\
                  \x20       give back [helper]\n\
                  \x20   end\n\
                  \x20   to table()\n\
                  \x20       give back { run: helper }\n\
                  \x20   end\n\
                  \x20   to helper(n)\n\
                  \x20       give back later(n) + OFFSET\n\
                  \x20   end\n\
                  \x20   to later(n)\n\
                  \x20       give back n + 1\n\
                  \x20   end\n\
                  \x20   set OFFSET to 100\n\
                  \x20   export entry, table\n\
                  end\n\
                  set list_helper to Containers.entry()[0]\n\
                  set record_helper to Containers.table().run\n\
                  list_helper(4) * 1000 + record_helper(4)";
    assert_eq!(
        both_engines(
            source,
            &scratch_dir("module-container-held-declared-helper")
        )
        .expect("list- and record-held module helpers must keep the module scope"),
        number(105105.0),
        "list- and record-held module helpers must reach later siblings and hidden variables after the module frame is gone"
    );

    let export_source = "module ExportedTable\n\
                         \x20   to helper(n)\n\
                         \x20       give back later(n) + OFFSET\n\
                         \x20   end\n\
                         \x20   to later(n)\n\
                         \x20       give back n + 1\n\
                         \x20   end\n\
                         \x20   set OFFSET to 100\n\
                         \x20   set table to [helper]\n\
                         \x20   export table\n\
                         end\n\
                         set exported_helper to ExportedTable.table[0]\n\
                         exported_helper(4)";
    assert_eq!(
        both_engines(
            export_source,
            &scratch_dir("module-exported-list-helper")
        )
        .expect("an exported list holding a declared module helper must keep the module scope"),
        number(105.0),
        "exporting a list containing a declared helper must give it the same later-sibling scope as exporting the helper directly"
    );

    let nested_container_source = "module NestedContainers\n\
                                   \x20   to entry()\n\
                                   \x20       give back { list: [[helper]] }\n\
                                   \x20   end\n\
                                   \x20   to helper(n)\n\
                                   \x20       give back later(n)\n\
                                   \x20   end\n\
                                   \x20   to later(n)\n\
                                   \x20       give back n + 2\n\
                                   \x20   end\n\
                                   \x20   export entry\n\
                                   end\n\
                                   set nested_helper to NestedContainers.entry().list[0][0]\n\
                                   nested_helper(5)";
    assert_eq!(
        both_engines(
            nested_container_source,
            &scratch_dir("module-nested-container-helper")
        )
        .expect("a helper nested in several containers must keep the module scope"),
        number(7.0),
        "module scope attachment must recurse through nested lists and records"
    );
}

#[test]
fn edge_module_file_container_export_reaches_later_sibling_on_both_engines() {
    let dir = scratch_dir("module-file-container-export");
    write(
        &dir.join("modules/FileContainers.rbl"),
        "module FileContainers\n\
             to helper(n)\n\
                 give back later(n) + OFFSET\n\
             end\n\
             to later(n)\n\
                 give back n + 1\n\
             end\n\
             set OFFSET to 100\n\
             set base to 7\n\
             to read_base()\n\
                 give back base\n\
             end\n\
             set table to [helper]\n\
             set box to { run: helper }\n\
             export table, box, read_base, base\n\
         end\n",
    );
    let source = "import FileContainers\n\
                  set base to 999\n\
                  set from_list to table[0]\n\
                  set from_record to box.run\n\
                  from_list(4) * 1000 + from_record(4) + FileContainers.read_base()";
    assert_eq!(
        both_engines(
            source,
            &dir
        )
        .expect("module-file container exports must keep the module scope"),
        number(105112.0),
        "module-file exported lists and records holding helpers must reach later siblings, hidden variables and exported variables after the module frame is gone"
    );

    // SPEC.md § Modules says an import binds a module's `set` and `constant`
    // names into the importing program; its `to` functions are reached through
    // the module name or alias. Pin that refusal explicitly rather than
    // silently dropping the unqualified spelling.
    let unqualified = "import FileContainers\nset base to 999\nread_base()";
    let refused = both_engines(unqualified, &dir)
        .expect_err("an unqualified module function call must be refused");
    match refused {
        Error::Runtime(message, _) => assert_eq!(
            message, "Unknown function 'read_base'",
            "the refusal should name the unqualified module function"
        ),
        other => panic!(
            "an unqualified module function call should be a clean runtime refusal, got {other:?}"
        ),
    }

    write(
        &dir.join("modules/FileLiteral.rbl"),
        "module FileLiteral\n\
             set handlers to [to (n) give back n + 2 end]\n\
             export handlers\n\
         end\n",
    );
    // A direct call on an indexed expression is not part of the call grammar:
    // `parse_postfix` only accepts a variable or property receiver before `(`.
    let literal = "import FileLiteral\nhandlers[0](5)";
    let tokens =
        redblue::lexer::Lexer::tokenize(literal).expect("the indexed-call program should lex");
    match redblue::parser::parse(tokens) {
        Err(Error::Parser(message, _)) => assert_eq!(
            message, "Expected function name",
            "a direct call on an indexed list element must be refused by the parser"
        ),
        other => {
            panic!("a direct call on an indexed list element must be a parse error, got {other:?}")
        }
    }
    let bound = "import FileLiteral\nset handler to handlers[0]\nhandler(5)";
    assert_eq!(
        both_engines(bound, &dir)
            .expect("a module-file exported container holding a function literal must keep its scope"),
        number(7.0),
        "a module-file export with no top-level functions must still attach the module scope recursively"
    );
}

#[test]
fn edge_rb_toml_bom_package_header_is_accepted() {
    let base = scratch_dir("rb-toml-bom");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let pkg = base.join("pkg");
    write(
        &pkg.join("rb.toml"),
        "\u{feff}[package]\nname = \"tool\"\nversion = \"0.1.0\"\n",
    );
    write(
        &pkg.join("src/tool.rbl"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"package root with BOM\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );
    let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "a UTF-8 BOM before [package] in rb.toml must not hide the package root"
    );
    assert!(
        check_project_root(&pkg).is_ok(),
        "a package root whose rb.toml starts with a UTF-8 BOM must pass check_project_root"
    );
}

#[test]
fn edge_rb_toml_multiline_string_package_is_not_a_marker() {
    let base = scratch_dir("rb-toml-multiline-string");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    let pkg = base.join("pkg");
    write(
        &pkg.join("rb.toml"),
        "name = \"not-a-package\"\ndescription = \"\"\"\n[package]\n\"\"\"\n",
    );
    write(
        &pkg.join("src/tool.rbl"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"package root with string mention\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "a [package] line inside a multiline TOML string must not make the directory a package root"
    );
    assert!(
        check_project_root(&pkg).is_err(),
        "check_project_root must refuse an rb.toml whose [package] text is only inside a string"
    );
}

#[test]
fn edge_package_json_with_only_tests_source_is_a_package_root() {
    let base = scratch_dir("package-json-tests-only-source");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );

    for marker in ["package.json", "rb.toml"] {
        let pkg = base.join(marker.replace('.', "-"));
        write(
            &pkg.join(marker),
            if marker == "rb.toml" {
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
            } else {
                "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
            },
        );
        write(
            &pkg.join("tests/tool.rbl"),
            "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
        );
        let test_file = pkg.join("tests/tool_test.rbl");
        write(
            &test_file,
            "test \"tests-only package root\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
        );
        let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

        assert_eq!(
            find_test_root(&test_file),
            Some(expected.clone()),
            "a {marker} package whose Redblue sources live only under tests/ must be recognized as a root"
        );
        assert!(
            check_project_root(&pkg).is_ok(),
            "a tests-only {marker} package root must pass check_project_root"
        );
    }
}

#[test]
fn edge_deeply_nested_src_tree_is_bounded_and_falls_back_cleanly() {
    let base = scratch_dir("deep-src-tree");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let expected = fs::canonicalize(&base).expect("fixture base should canonicalise");

    let pkg = base.join("pkg");
    write(&pkg.join("package.json"), "{\"name\":\"tool\"}\n");
    let mut deep = pkg.join("src");
    for index in 0..90 {
        deep = deep.join(format!("d{index}"));
    }
    write(
        &deep.join("tool.rbl"),
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );

    assert_eq!(
        find_test_root(&deep.join("tool.rbl")),
        Some(expected),
        "an untrusted src tree deeper than the scan bound must be skipped cleanly rather than overflow the stack"
    );
}

#[cfg(unix)]
#[test]
fn edge_package_json_beside_symlinked_rbl_source_is_a_package_root() {
    use std::os::unix::fs::symlink;

    let base = scratch_dir("package-json-symlinked-source");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );
    let pkg = base.join("pkg");
    write(&pkg.join("package.json"), "{\"name\":\"tool\"}\n");
    fs::create_dir_all(pkg.join("src")).expect("fixture src directory");
    let real = base.join("tool.rbl");
    write(
        &real,
        "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    symlink(&real, pkg.join("src/tool.rbl")).expect("symlinked source fixture");
    let test_file = pkg.join("tests/tool_test.rbl");
    write(
        &test_file,
        "test \"symlinked source package root\"\n    import tool\n    expect tool.answer() to be 42\nend\n",
    );
    let expected = fs::canonicalize(&pkg).expect("fixture package should canonicalise");

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "a package.json package whose src/<name>.rbl is a symlink to a regular file must still be a root"
    );
}

#[test]
fn edge_declared_module_property_reads_exported_value_through_alias_on_both_engines() {
    let source = "module Bag\n\
                  \x20   set items to [3, 4]\n\
                  \x20   to sum()\n\
                  \x20       give back items[0] + items[1]\n\
                  \x20   end\n\
                  \x20   export all\n\
                  end\n\
                  import Bag as B\n\
                  B.items[0] * 10 + B.sum()";
    assert_eq!(
        analyzed_both_engines(source, &scratch_dir("declared-module-property-alias")),
        number(37.0),
        "a declared module's exported value must be readable as a property through its import alias"
    );
}

#[test]
fn edge_module_member_property_through_alias_on_both_engines() {
    let dir = scratch_dir("module-member-property-through-alias");
    write(
        &dir.join("modules/Tool.rbl"),
        "module Tool\n\
             set answer to 42\n\
             to value()\n\
                 give back answer\n\
             end\n\
             export all\n\
         end\n",
    );
    let source = "import Tool as T\n\
                  set reader to T.value\n\
                  reader() + T.value()\n";
    assert_eq!(
        analyzed_both_engines(source, &dir),
        number(84.0),
        "a module member must remain readable as a property through its import alias on both engines"
    );

    let declared = "module Box\n\
                    \x20   set answer to 13\n\
                    \x20   export all\n\
                    end\n\
                    import Box as B\n\
                    B.answer + Box.answer";
    assert_eq!(
        analyzed_both_engines(
            declared,
            &scratch_dir("declared-module-member-property-through-alias")
        ),
        number(26.0),
        "both the alias and canonical module spelling must resolve declared-module properties on both engines"
    );
}

#[test]
fn edge_local_shadowing_module_name_in_property_read_on_both_engines() {
    let source = "module Bag\n\
                  \x20   set value to 7\n\
                  \x20   export all\n\
                  end\n\
                  import Bag as B\n\
                  to read_shadowed(Bag, B)\n\
                  \x20   set Bag to { value: Bag.value + 1 }\n\
                  \x20   give back Bag.value * 10 + B.value\n\
                  end\n\
                  read_shadowed({ value: 4 }, { value: 2 })\n";
    assert_eq!(
        analyzed_both_engines(
            source,
            &scratch_dir("local-shadowing-module-property")
        ),
        number(52.0),
        "a local binding that shadows a module name or import alias must take precedence in a property read"
    );
}

#[test]
fn edge_declared_module_property_missing_member_answers_nothing_on_both_engines() {
    let source = "module Bag\n\
                  \x20   set items to [1]\n\
                  \x20   export items\n\
                  end\n\
                  import Bag\n\
                  Bag.missing is nothing";
    assert_eq!(
        analyzed_both_engines(source, &scratch_dir("declared-module-property-missing")),
        Value::YesNo(true),
        "a property read of an unpublished declared-module member must answer nothing on both engines"
    );
}

#[test]
fn edge_module_file_property_refuses_private_member_through_alias_on_both_engines() {
    let dir = scratch_dir("module-file-property-private-alias");
    write(
        &dir.join("modules/Secret.rb"),
        "module Secret\n\
             private to hidden()\n\
                 give back 1\n\
             end\n\
             to shown()\n\
                 give back 2\n\
             end\n\
             export all\n\
         end\n",
    );
    let source = "import Secret as S\nS.hidden";
    let refused = both_engines(source, &dir)
        .expect_err("reading a private module-file member as a property must be refused");
    assert!(
        refused
            .to_string()
            .contains("Module 'Secret' member 'hidden' is private"),
        "the refusal should name the module and private member, got {refused}"
    );
}

#[test]
fn edge_declared_module_property_does_not_shadow_bound_record_on_both_engines() {
    let source = "module Target\n\
                  \x20   set value to 1\n\
                  \x20   export all\n\
                  end\n\
                  set Target to { value: 9 }\n\
                  Target.value";
    assert_eq!(
        analyzed_both_engines(
            source,
            &scratch_dir("declared-module-property-shadowed-record")
        ),
        number(9.0),
        "an ordinary bound record must still win over a same-named module when reading a property"
    );
}

#[test]
fn edge_explicit_nothing_shadows_declared_module_property_on_both_engines() {
    let dir = scratch_dir("explicit-nothing-module-property");
    let module = "module Bag\n\
                  \x20   set value to 7\n\
                  \x20   export all\n\
                  end\n";
    let cases = [
        (
            "explicit set after import alias",
            format!("{module}import Bag as B\nset B to nothing\nB.value"),
        ),
        (
            "explicit set before import",
            format!("{module}set Bag to nothing\nimport Bag as B\nBag.value"),
        ),
        (
            "explicit constant to nothing",
            format!("{module}constant Bag to nothing\nBag.value"),
        ),
        (
            "local parameter bound to nothing",
            format!("{module}to read_bag(Bag)\n    give back Bag.value\nend\nread_bag(nothing)"),
        ),
    ];
    for (label, source) in cases {
        let refused = both_engines(&source, &dir).expect_err(&format!(
            "{label} must shadow the module property namespace"
        ));
        let message = refused.to_string();
        assert!(
            message.contains("Cannot access property on non-object"),
            "{label}: expected a non-object property failure, got {message}"
        );
    }
}

#[test]
fn edge_import_placeholder_still_resolves_declared_module_property_on_both_engines() {
    let source = "module Bag\n\
                  \x20   set value to 7\n\
                  \x20   export all\n\
                  end\n\
                  import Bag as B\n\
                  B.value + Bag.value";
    assert_eq!(
        analyzed_both_engines(source, &scratch_dir("import-placeholder-module-property")),
        number(14.0),
        "an unbound import alias placeholder must keep resolving the declared module's properties"
    );
}

#[test]
fn edge_unbound_import_receiver_property_errors_instead_of_answering_nothing_on_both_engines() {
    let dir = scratch_dir("unbound-import-receiver-property");
    let unexecuted_import = "if no then\n    import Missing\nend\nMissing.value";
    let refused = both_engines(unexecuted_import, &dir)
        .expect_err("an unbound import receiver must not resolve as a module namespace");
    match refused {
        Error::Runtime(message, _) => assert_eq!(
            message, "Unknown variable 'Missing'",
            "an unexecuted import must leave its receiver unbound"
        ),
        other => {
            panic!("an unbound module receiver should be a clean runtime error, got {other:?}")
        }
    }
}

#[test]
fn edge_unbound_existing_module_alias_property_errors_on_both_engines() {
    let dir = scratch_dir("unbound-existing-module-alias-property");
    write(
        &dir.join("modules/Present.rbl"),
        "module Present\n\
             set value to 1\n\
             export all\n\
         end\n",
    );
    let unexecuted_alias = "if no then\n    import Present as P\nend\nP.value";
    let refused = both_engines(unexecuted_alias, &dir)
        .expect_err("an unexecuted existing-module alias must stay unbound");
    match refused {
        Error::Runtime(message, _) => assert_eq!(
            message, "Unknown variable 'P'",
            "an import in a branch that did not run must not bind the file-backed alias"
        ),
        other => panic!(
            "an unbound existing-module alias should be a clean runtime error, got {other:?}"
        ),
    }
}

#[test]
fn edge_unbound_declared_module_receiver_property_errors_on_both_engines() {
    let dir = scratch_dir("unbound-declared-module-receiver-property");
    let unexecuted_module = "if no then\n    module Hidden\n        set value to 1\n        export all\n    end\nend\nHidden.value";
    let refused = both_engines(unexecuted_module, &dir)
        .expect_err("an unexecuted declared module must leave its receiver unbound");
    match refused {
        Error::Runtime(message, _) => assert_eq!(
            message, "Unknown variable 'Hidden'",
            "an unexecuted module declaration must leave its receiver unbound"
        ),
        other => panic!(
            "an unbound declared-module receiver should be a clean runtime error, got {other:?}"
        ),
    }
}

#[test]
fn edge_explicit_nothing_restored_after_failed_import_on_both_engines() {
    let dir = scratch_dir("explicit-nothing-failed-import");
    write(
        &dir.join("modules/FailingBag.rbl"),
        "module FailingBag\n\
             set Bag to 5\n\
             constant K to 1\n\
             constant K to 2\n\
         end\n",
    );
    let source = "module Bag\n\
                      set value to 7\n\
                      export all\n\
                  end\n\
                  set Bag to nothing\n\
                  try\n\
                      import FailingBag\n\
                  catch error\n\
                      set caught to yes\n\
                  end\n\
                  if Bag is nothing then\n\
                      Bag.value\n\
                  else\n\
                      999\n\
                  end\n";
    let refused = both_engines(source, &dir)
        .expect_err("the explicit nothing must shadow the module namespace after import rollback");
    assert!(
        refused
            .to_string()
            .contains("Cannot access property on non-object"),
        "import rollback must keep the explicit nothing binding, got: {refused}"
    );
}

#[test]
fn edge_explicit_nothing_restored_after_failed_multiple_assignment_on_both_engines() {
    let source = "module Bag\n\
                      set value to 7\n\
                      export all\n\
                  end\n\
                  set Bag to nothing\n\
                  constant K to 0\n\
                  try\n\
                      set K, Bag to 1, 5\n\
                  catch error\n\
                      set caught to yes\n\
                  end\n\
                  if Bag is nothing then\n\
                      Bag.value\n\
                  else\n\
                      999\n\
                  end\n";
    let refused = both_engines(
        source,
        &scratch_dir("explicit-nothing-failed-multiple-assignment"),
    )
    .expect_err(
        "a rolled-back multiple assignment must leave explicit nothing shadowing the module",
    );
    assert!(
        refused
            .to_string()
            .contains("Cannot access property on non-object"),
        "multiple-assignment rollback must restore both the value and explicit nothing state, got: {refused}"
    );
}

#[test]
fn edge_explicit_nothing_survives_fiber_fork_and_snapshot_on_both_engines() {
    let dir = scratch_dir("explicit-nothing-fiber");
    let fork_source = "module Bag\n\
                           set value to 7\n\
                           export all\n\
                       end\n\
                       set Bag to nothing\n\
                       set f to fiber.spawn(to ()\n\
                           give back Bag.value\n\
                       end)\n\
                       fiber.resume(f)\n";
    let fork_refused = both_engines(fork_source, &dir)
        .expect_err("a fiber must inherit the joiner's explicit nothing binding");
    assert!(
        fork_refused
            .to_string()
            .contains("Cannot access property on non-object"),
        "fiber fork must carry explicit nothing state, got: {fork_refused}"
    );

    let snapshot_source = "module Bag\n\
                               set value to 7\n\
                               export all\n\
                           end\n\
                           set Bag to 5\n\
                           set f to fiber.spawn(to ()\n\
                               set Bag to nothing\n\
                               give back fiber.yield(\"set\")\n\
                           end)\n\
                           fiber.resume(f)\n\
                           Bag.value\n";
    let snapshot_refused = both_engines(snapshot_source, &dir)
        .expect_err("a fiber setting explicit nothing must update the joiner after a yield");
    assert!(
        snapshot_refused
            .to_string()
            .contains("Cannot access property on non-object"),
        "fiber snapshot merge must carry explicit nothing state, got: {snapshot_refused}"
    );
}

fn collect_flagged_load_names(
    block: &redblue::bytecode::Block,
    constants: &[redblue::bytecode::Constant],
    names: &mut Vec<String>,
) {
    for instruction in &block.code {
        if instruction.opcode == redblue::bytecode::Opcode::Load
            && instruction.aux == redblue::bytecode::MODULE_PROPERTY_RECEIVER_LOAD
        {
            let name = match constants.get(instruction.arg as usize) {
                Some(redblue::bytecode::Constant::Text(text)) => text.clone(),
                other => panic!("flagged LOAD names no text constant: {other:?}"),
            };
            names.push(name);
        }
    }
    for child in &block.blocks {
        collect_flagged_load_names(child, constants, names);
    }
}

#[test]
fn edge_property_receiver_flag_is_scoped_to_module_and_import_names() {
    let source = "module Bag\n\
                  \x20   set items to [3, 4]\n\
                  \x20   export all\n\
                  end\n\
                  import Bag as B\n\
                  object Shape\n\
                  \x20   has label default \"shape\"\n\
                  \x20   to can describe()\n\
                  \x20       give back this.label\n\
                  \x20   end\n\
                  end\n\
                  set r to { x: 1 }\n\
                  set shape to Shape\n\
                  say r.x\n\
                  say shape.label\n\
                  say B.items[0] + Bag.items[1]\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut flagged = Vec::new();
    collect_flagged_load_names(&chunk.main, &chunk.constants, &mut flagged);
    flagged.sort();
    assert_eq!(
        flagged,
        vec!["B".to_string(), "Bag".to_string()],
        "only module/import receivers may carry MODULE_PROPERTY_RECEIVER_LOAD; ordinary record, object and this receivers must keep the plain load"
    );
}

#[test]
fn edge_native_declared_module_property_read_falls_back_to_bytecode() {
    let dir = scratch_dir("native-declared-module-property");
    let source = "module Bag\n\
                  \x20   set items to [3, 4]\n\
                  \x20   to sum()\n\
                  \x20       give back items[0] + items[1]\n\
                  \x20   end\n\
                  \x20   export all\n\
                  end\n\
                  import Bag as B\n\
                  say B.items[0] * 10 + B.sum()\n";
    let input = dir.join("module_property.rbl");
    write(&input, source);
    let artifact = dir.join("module_property.bin");
    let built = Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(&dir)
        .args([
            "build",
            "--native",
            input.to_str().unwrap(),
            "-o",
            artifact.to_str().unwrap(),
        ])
        .output()
        .expect("rb should be runnable");
    let build_stdout = String::from_utf8_lossy(&built.stdout);
    let build_stderr = String::from_utf8_lossy(&built.stderr);
    assert!(
        built.status.success(),
        "rb build --native failed: {build_stderr}"
    );
    assert!(
        build_stdout.contains("Format: native-executable"),
        "missing native execution metadata:\n{build_stdout}"
    );
    assert!(
        build_stdout.contains("Codegen: bytecode-fallback"),
        "a module-namespace property receiver must fall back to the bytecode VM instead of lowering as an ordinary variable load:\n{build_stdout}"
    );

    let reference = Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(&dir)
        .args(["run", input.to_str().unwrap()])
        .output()
        .expect("rb should be runnable");
    assert!(
        reference.status.success(),
        "rb run failed: {}",
        String::from_utf8_lossy(&reference.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&reference.stdout), "37\n");

    let mut attempts = 0;
    let ran = loop {
        match Command::new(&artifact).current_dir(&dir).output() {
            Ok(output) => break output,
            Err(error) if error.raw_os_error() == Some(26) && attempts < 19 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("built native executable should run: {error}"),
        }
    };
    assert!(
        ran.status.success(),
        "built executable failed: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&reference.stdout),
        "the bytecode-fallback artifact must print the same module property answer as rb run"
    );
    assert_eq!(ran.status.code(), reference.status.code());
}

fn stage2_bytes(name: &str, source: &str) -> Result<Vec<u8>, String> {
    let dir = scratch_dir(&format!("stage2-{name}"));
    let input = dir.join(format!("{name}.rb"));
    let output = dir.join(format!("{name}.rbc"));
    fs::write(&input, source).expect("stage2 source should be writable");
    let compiler = Path::new(env!("CARGO_MANIFEST_DIR")).join("bootstrap/compiler.rbl");
    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&compiler)
        .arg(&input)
        .arg(&output)
        .output()
        .expect("the rb binary should run");
    if !run.status.success() {
        return Err(String::from_utf8_lossy(&run.stderr).into_owned());
    }
    fs::read(&output).map_err(|error| format!("stage2 wrote no readable output: {error}"))
}

fn stage1_bytes(source: &str) -> Result<Vec<u8>, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| e.to_string())?;
    let ast = redblue::parser::parse(tokens).map_err(|e| e.to_string())?;
    let chunk = redblue::bytecode::compile_program(&ast).map_err(|e| e.to_string())?;
    Ok(chunk.encode())
}

#[test]
fn edge_stage2_agrees_on_variable_receiver_property_read() {
    let source = "object Shape\n\
                  \x20   has label default \"shape\"\n\
                  \x20   to can describe()\n\
                  \x20       give back this.label\n\
                  \x20   end\n\
                  end\n\
                  to show(Shape)\n\
                  \x20   set alias to Shape\n\
                  \x20   give back Shape.describe()\n\
                  end\n\
                  say show({ label: \"parameter\" })\n";
    let expected = stage1_bytes(source).expect("stage 1 should compile the property-read program");
    let actual = stage2_bytes("property_receiver", source).expect("stage 2 should compile it");
    assert!(!expected.is_empty(), "stage 1 must emit bytes");
    assert_eq!(
        actual, expected,
        "stage 2 must emit the same plain LOAD for an ordinary variable property receiver as stage 1"
    );
}

#[test]
fn edge_stage2_agrees_on_nested_property_and_member_read_chain() {
    let source = "module Bag\n\
                  \x20   set items to [3, 4]\n\
                  \x20   export all\n\
                  end\n\
                  set holder to { inside: { value: 7 } }\n\
                  say holder.inside.value + Bag.items[0]\n";
    let expected =
        stage1_bytes(source).expect("stage 1 should compile the nested property program");
    let actual = stage2_bytes("property_nested", source).expect("stage 2 should compile it");
    assert!(!expected.is_empty(), "stage 1 must emit bytes");
    assert_eq!(
        actual, expected,
        "stage 2 must agree with stage 1 on chained and indexed property receivers"
    );
}

#[test]
fn edge_stage2_refuses_malformed_property_read_with_a_clean_error() {
    let result = stage2_bytes(
        "property_malformed",
        "set holder to { value: 1 }\nholder.\n",
    );
    assert!(
        result.is_err(),
        "stage 2 must refuse a property read with no property name instead of emitting bytes"
    );
}

#[test]
fn edge_stage2_agrees_on_import_alias_property_reads_with_later_module() {
    let source = "say L.value + Later.value + P.value + Plain.value\n\
                  import Later as L\n\
                  import Plain as P\n\
                  module Later\n\
                      set value to 20\n\
                      export all\n\
                  end\n\
                  module Plain\n\
                      set value to 22\n\
                      export all\n\
                  end\n";
    let expected =
        stage1_bytes(source).expect("stage 1 should compile imported module property reads");
    let actual = stage2_bytes("property_import_alias", source)
        .expect("stage 2 should compile imported module property reads");
    assert!(!expected.is_empty(), "stage 1 must emit bytes");
    assert_eq!(
        actual, expected,
        "stage 2 must agree with stage 1 on imported module and alias property receivers declared later"
    );
}

#[test]
fn edge_exported_shared_dag_attaches_module_scope_without_exponential_walk() {
    let source = "module Dag\n\
                  \x20   to leaf(n)\n\
                  \x20       give back n + OFFSET\n\
                  \x20   end\n\
                  \x20   set OFFSET to 100\n\
                  \x20   set shared to leaf\n\
                  \x20   repeat 30 times\n\
                  \x20       set shared to [shared, shared]\n\
                  \x20   end\n\
                  \x20   export shared\n\
                  end\n\
                  set extracted to Dag.shared\n\
                  repeat 30 times\n\
                  \x20   set extracted to extracted[0]\n\
                  end\n\
                  extracted(4)";
    assert_eq!(
        both_engines(source, &scratch_dir("exported-shared-dag"))
            .expect("exporting a shared [x, x] DAG must finish and keep the leaf module scope"),
        number(104.0),
        "a shared DAG export must be visited once per node and its leaf helper must reach OFFSET"
    );
}

fn depth_module_source(depth: usize) -> String {
    format!(
        "module Depth\n\
         \x20   to helper(n)\n\
         \x20       give back later(n) + OFFSET\n\
         \x20   end\n\
         \x20   to later(n)\n\
         \x20       give back n + 1\n\
         \x20   end\n\
         \x20   set OFFSET to 100\n\
         \x20   set nested to helper\n\
         \x20   repeat {depth} times\n\
         \x20       set nested to [nested]\n\
         \x20   end\n\
         \x20   export nested\n\
         end\n\
         set extracted to Depth.nested\n\
         repeat {depth} times\n\
         \x20   set extracted to extracted[0]\n\
         end\n\
         extracted(4)\n"
    )
}

#[test]
fn edge_module_scope_attaches_beyond_128_containers_on_both_engines() {
    for depth in [127usize, 128, 129, 512] {
        assert_eq!(
            both_engines(
                &depth_module_source(depth),
                &scratch_dir(&format!("scope-depth-{depth}"))
            )
            .unwrap_or_else(|error| panic!("depth {depth} should keep module scope: {error}")),
            number(105.0),
            "a helper at container depth {depth} must still receive the module scope"
        );
    }
}
