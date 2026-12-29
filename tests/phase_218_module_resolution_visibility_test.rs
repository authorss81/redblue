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

use redblue::project::{check_project_root, find_project_root, find_test_root};
use redblue::{Error, Value};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-218")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// A scratch directory with no `redblue.manifest` or package root at or above
/// it, so root discovery sees only what the test writes inside it.
fn outside_scratch_dir(name: &str) -> PathBuf {
    let mut base = std::env::temp_dir();
    while let Some(root) = find_test_root(&base) {
        let Some(parent) = root.parent() else {
            break;
        };
        base = parent.to_path_buf();
    }
    let dir = base
        .join("rb-redblue-phase-218")
        .join(format!("{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("outside scratch directory should be creatable");
    assert!(
        find_project_root(&dir).is_none() && find_test_root(&dir).is_none(),
        "{} must not be inside a Redblue project",
        dir.display()
    );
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
    let test_file = web.join("tests/suite.rbl");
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
