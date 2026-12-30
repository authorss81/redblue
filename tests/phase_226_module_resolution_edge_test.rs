//! Phase 226 — remaining F-NIGHTLY-01 module resolution edge cases.
//!
//! Covers imported files that declare a module after leading imports, `[app]`
//! package roots, and PascalCase imports falling back to snake_case files on
//! both the Bytecode VM and the tree-walking interpreter.

use std::fs;
use std::path::{Path, PathBuf};

use redblue::project::find_test_root;
use redblue::{Error, Value};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-226")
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

#[track_caller]
fn analyzed_both_engines_result(source: &str, root: &Path) -> Result<Value, Error> {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, root).expect("the analyzer should accept the program");
    both_engines(source, root)
}

#[track_caller]
fn analyzed_both_engines(source: &str, root: &Path) -> Value {
    analyzed_both_engines_result(source, root).expect("both engines should run the program")
}

#[test]
fn edge_imported_file_with_leading_import_and_matching_module_exposes_exports() {
    let dir = scratch_dir("leading-import-matching-module");
    write(
        &dir.join("modules/gui_scroll_list.rbl"),
        "import text\n\
         \n\
         module helper_module\n\
         \x20   to unused()\n\
         \x20       give back 0\n\
         \x20   end\n\
         \x20   export unused\n\
         end\n\
         \n\
         module gui_scroll_list\n\
         \x20   to new_viewport()\n\
         \x20       give back text.uppercase(\"viewport\")\n\
         \x20   end\n\
         \x20   export new_viewport\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines(
            "import gui_scroll_list as sl\nsl.new_viewport()",
            &dir
        ),
        Value::Text("VIEWPORT".to_string()),
        "the matching declared module after leading imports must expose its exports on both engines"
    );
}

#[test]
fn edge_bundler_inlines_declared_module_after_leading_import() {
    let dir = scratch_dir("bundle-leading-import-module");
    write(
        &dir.join("modules/single_mod.rbl"),
        "import text\n\
         \n\
         module single_mod\n\
         \x20   to value()\n\
         \x20       give back text.uppercase(\"ok\")\n\
         \x20   end\n\
         \x20   export value\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import single_mod as S\nS.value()\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a module declared after leading imports should bundle");
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");

    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("bundled module should run on both engines"),
        Value::Text("OK".to_string()),
        "the bundled module must preserve the leading import and exported function"
    );
}

#[test]
fn edge_app_toml_and_manifest_are_recognized_test_roots() {
    let base = scratch_dir("app-root-discovery");
    write(
        &base.join("redblue.manifest"),
        "name enclosing\nversion 0.1.0\n",
    );

    let app = base.join("todo_cli");
    write(
        &app.join("rb.toml"),
        "[app]\nname = \"todo_cli\"\nversion = \"0.1.0\"\n",
    );
    write(
        &app.join("src/todo_cli.rb"),
        "module todo_cli\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    let test_file = app.join("tests/todo_cli_slice3_test.rbl");
    write(
        &test_file,
        "test \"app root\"\n    import TodoCli\n    expect TodoCli.answer() to be 42\nend\n",
    );
    let expected = fs::canonicalize(&app).expect("app root should canonicalise");

    assert_eq!(
        find_test_root(&test_file),
        Some(expected),
        "rb.toml [app] must root the app's tests"
    );

    for engine in [redblue::Engine::Bytecode, redblue::Engine::Interpreter] {
        let mut harness = redblue::testing::TestHarness::new();
        harness.set_engine(engine);
        harness
            .run_file(&test_file)
            .expect("the harness should read the app test file");
        let results = harness.results();
        assert_eq!(
            (results.passed, results.failed),
            (1, 0),
            "the app test should pass on {engine:?}: {results:?}"
        );
    }

    let manifest_app = base.join("manifest_app");
    write(
        &manifest_app.join("redblue.manifest"),
        "name manifest_app\nversion 0.1.0\n",
    );
    write(
        &manifest_app.join("src/manifest_app.rbl"),
        "module manifest_app\n    to answer()\n        give back 7\n    end\n    export all\nend\n",
    );
    let manifest_test = manifest_app.join("tests/manifest_app_test.rbl");
    write(
        &manifest_test,
        "test \"manifest root\"\n    import manifest_app\n    expect manifest_app.answer() to be 7\nend\n",
    );
    assert_eq!(
        find_test_root(&manifest_test),
        Some(fs::canonicalize(&manifest_app).expect("manifest app root should canonicalise")),
        "redblue.manifest must continue to root its tests"
    );
}

#[test]
fn edge_pascal_case_import_falls_back_to_snake_case_module_on_both_engines() {
    let dir = scratch_dir("pascal-case-snake-fallback");
    write(
        &dir.join("src/todo_cli.rb"),
        "module todo_cli\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("modules/TodoCli.rbl"),
        "module TodoCli\n    to answer()\n        give back 1\n    end\n    export all\nend\n",
    );

    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.answer()", &dir),
        number(1.0),
        "an exact-case module must still win over the snake_case fallback"
    );

    fs::remove_file(dir.join("modules/TodoCli.rbl"))
        .expect("exact-case module should be removable");
    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.answer()", &dir),
        number(42.0),
        "import PascalCase must fall back to src/<snake_case>.rb on both engines"
    );
}

#[test]
fn edge_pascal_case_import_snake_file_with_two_modules_binds_selected_module() {
    let dir = scratch_dir("pascal-snake-two-modules");
    write(
        &dir.join("src/todo_cli.rb"),
        "module helper_module\n\
         \x20   to helper()\n\
         \x20       give back 1\n\
         \x20   end\n\
         \x20   export all\n\
         end\n\
         \n\
         module todo_cli\n\
         \x20   set answer to 42\n\
         \x20   to value()\n\
         \x20       give back answer\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.value()", &dir),
        number(42.0),
        "a snake_case file with several modules must bind the selected declaration"
    );
}

#[test]
fn edge_bundler_inlines_snake_case_module_for_pascal_case_import() {
    let dir = scratch_dir("bundle-pascal-snake");
    write(
        &dir.join("src/todo_cli.rb"),
        "module todo_cli\n\
         \x20   set answer to 42\n\
         \x20   to value()\n\
         \x20       give back answer\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import TodoCli\nTodoCli.value()\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a PascalCase import should bundle its snake_case module file");
    fs::remove_dir_all(dir.join("src")).expect("source module directory should be removable");

    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("bundled snake_case module should run on both engines"),
        number(42.0),
        "bundling must accept a snake_case declaration for a PascalCase import"
    );
}

#[test]
fn edge_bundler_inlines_selected_module_from_multi_module_file() {
    let dir = scratch_dir("bundle-multi-module");
    write(
        &dir.join("modules/gui_scroll_list.rbl"),
        "module helper_module\n\
         \x20   to unused()\n\
         \x20       give back 0\n\
         \x20   end\n\
         \x20   export unused\n\
         end\n\
         \n\
         module gui_scroll_list\n\
         \x20   to viewport()\n\
         \x20       give back 9\n\
         \x20   end\n\
         \x20   export viewport\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import gui_scroll_list as sl\nsl.viewport()\n");

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a multi-module file should bundle its matching declaration");
    assert!(
        !bundled.contains("helper_module"),
        "the bundle must not leak an unselected sibling module declaration:\n{bundled}"
    );
    assert!(
        !bundled.contains("unused"),
        "the bundle must not leak declarations from an unselected sibling:\n{bundled}"
    );
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");

    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("bundled multi-module file should run on both engines"),
        number(9.0),
        "bundling must select the matching declaration from a multi-module file"
    );
}

#[test]
fn edge_bundler_drops_unselected_siblings_and_top_level_imports() {
    let dir = scratch_dir("bundle-multi-sibling-collision");
    write(
        &dir.join("modules/helper_dep.rbl"),
        "module helper_dep\n\
         \x20   to leaked_marker()\n\
         \x20       give back 99\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    write(
        &dir.join("modules/helper_module.rbl"),
        "module helper_module\n\
         \x20   to real()\n\
         \x20       give back 5\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    write(
        &dir.join("modules/gui_scroll_list.rbl"),
        "import helper_dep\n\
         \n\
         module helper_module\n\
         \x20   to unused()\n\
         \x20       give back 0\n\
         \x20   end\n\
         \x20   export unused\n\
         end\n\
         \n\
         module gui_scroll_list\n\
         \x20   to viewport()\n\
         \x20       give back 9\n\
         \x20   end\n\
         \x20   export viewport\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(
        &entry,
        "import gui_scroll_list as sl\nimport helper_module\nsl.viewport() + helper_module.real()\n",
    );

    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the selected declaration should bundle without its sibling or leading import");
    assert!(
        !bundled.contains("helper_dep") && !bundled.contains("leaked_marker"),
        "a top-level import in the module file must not be bundled:\n{bundled}"
    );
    assert!(
        !bundled.contains("unused"),
        "an unselected sibling declaration must not leak or hide the real module:\n{bundled}"
    );
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the selected module and independently imported sibling should run"),
        number(14.0),
        "the bundle must emit only the selected declaration and resolve siblings normally"
    );
}

#[test]
fn edge_exact_case_root_file_wins_over_snake_case_fallback_everywhere() {
    let dir = scratch_dir("exact-root-precedence");
    write(
        &dir.join("TodoCli"),
        "module TodoCli\n\
         \x20   to answer()\n\
         \x20       give back 7\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    write(
        &dir.join("src/todo_cli.rb"),
        "module todo_cli\n\
         \x20   to answer()\n\
         \x20       give back 42\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import TodoCli\nTodoCli.answer()\n");

    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.answer()", &dir),
        number(7.0),
        "the root-level exact-case file must win over the snake_case fallback on both engines"
    );
    let bundled =
        redblue::bundle::bundle_source(&entry).expect("root-level exact-case module should bundle");
    fs::remove_file(dir.join("TodoCli")).expect("root-level module should be removable");
    fs::remove_dir_all(dir.join("src")).expect("snake module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("bundled exact module should run on both engines"),
        number(7.0),
        "the bundler must select the same exact-case file the engines select"
    );
}

#[test]
fn edge_missing_module_and_private_helper_fail_cleanly_on_both_engines() {
    let dir = scratch_dir("failure-edges");
    match analyzed_both_engines_result("import MissingThing\n1", &dir) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Cannot find module 'MissingThing'"),
            "missing PascalCase module should be named: {message}"
        ),
        other => panic!("missing module should fail cleanly, got {other:?}"),
    }

    write(
        &dir.join("modules/private_mod.rbl"),
        "module private_mod\n\
         \x20   to public_api()\n\
         \x20       give back helper()\n\
         \x20   end\n\
         \x20   to helper()\n\
         \x20       give back 5\n\
         \x20   end\n\
         \x20   export public_api\n\
         end\n",
    );
    assert_eq!(
        analyzed_both_engines("import private_mod\nprivate_mod.public_api()", &dir),
        number(5.0),
        "the exported entry should reach its unlisted helper"
    );
    match both_engines("import private_mod\nprivate_mod.helper()", &dir) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'private_mod' has no function 'helper'"),
            "unlisted helper should stay private: {message}"
        ),
        other => panic!("unlisted helper call should fail cleanly, got {other:?}"),
    }
}

#[test]
fn edge_exact_case_declaration_wins_over_snake_case_declaration_in_same_file() {
    let dir = scratch_dir("same-file-exact-precedence");
    write(
        &dir.join("modules/TodoCli.rbl"),
        "module todo_cli\n\
         \x20   to answer()\n\
         \x20       give back 1\n\
         \x20   end\n\
         \x20   export all\n\
         end\n\
         \n\
         module TodoCli\n\
         \x20   to answer()\n\
         \x20       give back 2\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.answer()", &dir),
        number(2.0),
        "an exact-case declaration must win over an earlier snake_case declaration in the same file"
    );

    let entry = dir.join("main.rbl");
    write(&entry, "import TodoCli\nTodoCli.answer()\n");
    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("the exact-case declaration should bundle from a same-file pair");
    assert!(
        !bundled.contains("module todo_cli"),
        "the unselected snake_case declaration must not leak into the bundle:\n{bundled}"
    );
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the bundled exact-case declaration should run"),
        number(2.0),
        "the bundler must also select the exact-case declaration from a same-file pair"
    );
}

#[test]
fn edge_acronym_import_falls_back_to_snake_case_file() {
    let dir = scratch_dir("acronym-snake-fallback");
    write(
        &dir.join("modules/http_server.rbl"),
        "module http_server\n\
         \x20   to status()\n\
         \x20       give back 200\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import HTTPServer\nHTTPServer.status()", &dir),
        number(200.0),
        "an acronym PascalCase import must resolve its snake_case file on both engines"
    );

    let entry = dir.join("main.rbl");
    write(&entry, "import HTTPServer\nHTTPServer.status()\n");
    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("an acronym PascalCase import should bundle its snake_case file");
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the bundled acronym module should run"),
        number(200.0),
        "the bundler must resolve an acronym import to the same snake_case file"
    );
}

#[test]
fn edge_digit_import_falls_back_to_snake_case_file() {
    let dir = scratch_dir("digit-snake-fallback");
    write(
        &dir.join("modules/v2_client.rbl"),
        "module v2_client\n\
         \x20   to version()\n\
         \x20       give back 2\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import V2Client\nV2Client.version()", &dir),
        number(2.0),
        "a digit PascalCase import must resolve its snake_case file on both engines"
    );
}

#[test]
fn edge_mismatched_multi_module_file_is_refused_by_engines_and_bundler() {
    let dir = scratch_dir("mismatched-multi-module");
    write(
        &dir.join("modules/c.rbl"),
        "module a\n\
         \x20   set answer to 1\n\
         \x20   to one()\n\
         \x20       give back 1\n\
         \x20   end\n\
         \x20   export all\n\
         end\n\
         \n\
         module b\n\
         \x20   to two()\n\
         \x20       give back 2\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );
    let source = "import c\n1";
    let expected =
        "Module file for 'c' declares module 'a', so it cannot be imported as 'c'".to_string();

    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &dir)
        .expect("the analyzer must leave the mismatch to the catchable runtime refusal");

    match analyzed_both_engines_result(source, &dir) {
        Err(Error::Runtime(message, _)) => assert_eq!(
            message, expected,
            "both engines must refuse a misnamed multi-module file with the shared message"
        ),
        other => panic!("both engines should refuse a misnamed multi-module file, got {other:?}"),
    }

    let caught_source = "set result to \"missed\"\n\
         try\n\
         \x20   import c\n\
         \x20   say answer\n\
         catch error\n\
         \x20   set result to \"caught\"\n\
         end\n\
         result";
    assert_eq!(
        analyzed_both_engines(caught_source, &dir),
        Value::Text("caught".to_string()),
        "the analyzed runtime mismatch must stay catchable by try/catch"
    );

    let entry = dir.join("main.rbl");
    write(&entry, source);
    let error = redblue::bundle::bundle_source(&entry)
        .expect_err("the bundler must refuse the same misnamed multi-module file");
    assert_eq!(
        error, expected,
        "the bundler and both engines must agree on the refusal"
    );
}

#[test]
fn edge_single_module_with_different_declared_name_is_still_accepted() {
    let dir = scratch_dir("single-module-mismatched-name");
    write(
        &dir.join("modules/welcome.rbl"),
        "module Greeting\n\
         \x20   to hi()\n\
         \x20       give back \"hi\"\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    let source = "import welcome\nwelcome.hi()";
    assert_eq!(
        analyzed_both_engines(source, &dir),
        Value::Text("hi".to_string()),
        "a single declared module must keep loading regardless of its declared name"
    );

    let entry = dir.join("main.rbl");
    write(&entry, source);
    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a single module with a different declared name should bundle");
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the bundled single-module file should run on both engines"),
        Value::Text("hi".to_string()),
        "the bundler must keep the single-module fallback behavior"
    );
}

#[test]
fn edge_single_module_without_export_imported_under_another_name_bundles_members() {
    let dir = scratch_dir("single-module-mismatched-name-no-export");
    write(
        &dir.join("modules/welcome.rbl"),
        "module Greeting\n\
         \x20   to hi()\n\
         \x20       give back \"hi\"\n\
         \x20   end\n\
         end\n",
    );

    let source = "import welcome\nwelcome.hi()";
    assert_eq!(
        analyzed_both_engines(source, &dir),
        Value::Text("hi".to_string()),
        "a single declared module without export publishes every declaration when loaded"
    );

    let entry = dir.join("main.rbl");
    write(&entry, source);
    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a single module with a different name and no export should bundle");
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the bundled single-module file without export should run on both engines"),
        Value::Text("hi".to_string()),
        "the bundler must widen a sole mismatched declaration with no export to publish its members"
    );
}

#[test]
fn edge_pascal_case_import_snake_case_fallback_covers_every_candidate_path() {
    let variants = [
        "modules/todo_cli.rbl",
        "src/todo_cli.rbl",
        "modules/todo_cli.redblue",
        "src/todo_cli.redblue",
        "modules/todo_cli.rb",
        "src/todo_cli.rb",
        "./modules/todo_cli",
        "todo_cli",
    ];
    let source = "import TodoCli\nTodoCli.answer()";
    for (index, relative) in variants.iter().enumerate() {
        let dir = scratch_dir(&format!("snake-candidate-{index}"));
        write(
            &dir.join(relative),
            "module todo_cli\n\
             \x20   to answer()\n\
             \x20       give back 42\n\
             \x20   end\n\
             \x20   export all\n\
             end\n",
        );

        assert_eq!(
            analyzed_both_engines(source, &dir),
            number(42.0),
            "snake_case fallback path `{relative}` must resolve on both engines"
        );

        let entry = dir.join("main.rbl");
        write(&entry, source);
        let bundled = redblue::bundle::bundle_source(&entry)
            .unwrap_or_else(|error| panic!("bundling via `{relative}` should succeed: {error}"));
        fs::remove_file(dir.join(relative))
            .unwrap_or_else(|error| panic!("module at `{relative}` should be removable: {error}"));
        assert_eq!(
            analyzed_both_engines_result(&bundled, &dir)
                .unwrap_or_else(|error| panic!("bundle via `{relative}` should run: {error}")),
            number(42.0),
            "the bundler must resolve the same snake_case fallback path `{relative}`"
        );
    }
}

#[test]
fn edge_bundler_refuses_multi_module_mismatch_without_export() {
    let dir = scratch_dir("mismatched-multi-module-no-export");
    write(
        &dir.join("modules/c.rbl"),
        "module a\n\
         \x20   to one()\n\
         \x20       give back 1\n\
         \x20   end\n\
         end\n\
         \n\
         module b\n\
         \x20   to two()\n\
         \x20       give back 2\n\
         \x20   end\n\
         end\n",
    );
    let entry = dir.join("main.rbl");
    write(&entry, "import c\n1");

    let error = redblue::bundle::bundle_source(&entry)
        .expect_err("a mismatched multi-module file without export must still be refused");
    assert_eq!(
        error,
        "Module file for 'c' declares module 'a', so it cannot be imported as 'c'"
    );
}

#[test]
fn edge_snake_case_import_selects_pascal_case_declaration_in_multi_module_file() {
    let dir = scratch_dir("snake-import-pascal-declaration");
    write(
        &dir.join("modules/todo_cli.rbl"),
        "module HelperModule\n\
         \x20   to helper()\n\
         \x20       give back 1\n\
         \x20   end\n\
         \x20   export all\n\
         end\n\
         \n\
         module TodoCli\n\
         \x20   to answer()\n\
         \x20       give back 42\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    let source = "import todo_cli\ntodo_cli.answer()";
    assert_eq!(
        analyzed_both_engines(source, &dir),
        number(42.0),
        "a snake_case import must select its PascalCase declaration in a multi-module file"
    );

    let entry = dir.join("main.rbl");
    write(&entry, source);
    let bundled = redblue::bundle::bundle_source(&entry)
        .expect("a snake_case import should bundle its PascalCase declaration");
    fs::remove_dir_all(dir.join("modules")).expect("source module directory should be removable");
    assert_eq!(
        analyzed_both_engines_result(&bundled, &dir)
            .expect("the bundled PascalCase declaration should run on both engines"),
        number(42.0),
        "the bundler must accept the snake_case-to-PascalCase direction too"
    );
}

#[test]
fn edge_extensionless_snake_case_module_falls_back_for_pascal_case_import() {
    let dir = scratch_dir("extensionless-snake-fallback");
    write(
        &dir.join("modules/todo_cli"),
        "module todo_cli\n\
         \x20   to answer()\n\
         \x20       give back 42\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    );

    assert_eq!(
        analyzed_both_engines("import TodoCli\nTodoCli.answer()", &dir),
        number(42.0),
        "an extensionless snake_case module must be reachable by a PascalCase import"
    );
}
