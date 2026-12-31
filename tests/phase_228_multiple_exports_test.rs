//! Phase 228 — a module with 2+ `export` statements must accumulate every
//! exported name, not keep only the last statement's list.
//!
//! Repro: a file module or declared module with `export f0` then `export f1`
//! published only `f1` and refused `Module '<name>' has no function 'f0'`.
//! Both engines, the analyzer and the bundler must see all exported members.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use redblue::{Error, Value};

fn case_root(case: &str, file: Option<&str>, source: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase-228-multiple-exports")
        .join(case);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    if let Some(file) = file {
        fs::write(dir.join("modules").join(file), source).expect("module file should be writable");
    }
    dir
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
fn both_refuse(source: &str, root: &Path, expected: &str) {
    match both_engines(source, root) {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains(expected),
            "the runtime should say `{expected}`, got: {message}"
        ),
        other => panic!("`{source}` should fail with a Runtime error, got {other:?}"),
    }
}

fn file_module_source(count: usize) -> (String, usize) {
    let mut source = String::new();
    for i in 0..count {
        source.push_str(&format!("export f{i}\n"));
    }
    for i in 0..count {
        source.push_str(&format!("to f{i}()\n  give {i}\nend\n"));
    }
    (source, count - 1)
}

fn declared_module_source(name: &str, count: usize) -> (String, usize) {
    let mut source = format!("module {name}\n");
    for i in 0..count {
        source.push_str(&format!("  export f{i}\n"));
    }
    for i in 0..count {
        source.push_str(&format!("  to f{i}()\n    give {i}\n  end\n"));
    }
    source.push_str("end\n");
    (source, count - 1)
}

#[test]
fn edge_file_module_multiple_exports_publish_first_and_last() {
    for count in [2usize, 10, 65] {
        let name = format!("MultiFile{count}");
        let (module, last) = file_module_source(count);
        let root = case_root(
            &format!("file-{count}"),
            Some(&format!("{name}.rb")),
            &module,
        );
        let program = format!("import {name} as M\nM.f0() * 1000 + M.f{last}()");
        let expected = Value::Number(last as f64);
        assert_eq!(
            both_engines(&program, &root).expect("all exported members must be callable"),
            expected,
            "file module with {count} export statements must publish f0 and f{last}"
        );
    }
}

#[test]
fn edge_declared_module_multiple_exports_publish_first_and_last() {
    for count in [2usize, 10, 65] {
        let name = format!("MultiDecl{count}");
        let (module, last) = declared_module_source(&name, count);
        let root = case_root(&format!("decl-{count}"), None, "");
        let program = format!("{module}import {name} as M\nM.f0() * 1000 + M.f{last}()");
        let expected = Value::Number(last as f64);
        assert_eq!(
            both_engines(&program, &root).expect("all exported members must be callable"),
            expected,
            "declared module with {count} export statements must publish f0 and f{last}"
        );
    }
}

#[test]
fn multiple_exports_still_refuse_unexported_helper() {
    let file_source = "export f0\nexport f1\n\
        to f0()\n  give 0\nend\n\
        to f1()\n  give 1\nend\n\
        to helper()\n  give 2\nend\n";
    let file_root = case_root("file-private", Some("PrivFile.rb"), file_source);
    both_refuse(
        "import PrivFile as P\nP.helper()",
        &file_root,
        "Module 'PrivFile' has no function 'helper'",
    );

    let declared = "module PrivDecl\n\
        to f0()\n  give 0\nend\n\
        to f1()\n  give 1\nend\n\
        to helper()\n  give 2\nend\n\
        export f0\n\
        export f1\n\
    end\n\
    import PrivDecl as P\n\
    P.helper()\n";
    let declared_root = case_root("decl-private", None, "");
    both_refuse(
        declared,
        &declared_root,
        "Module 'PrivDecl' has no function 'helper'",
    );
}

#[test]
fn edge_multiple_exports_bind_variables_for_the_analyzer() {
    let source = "module Vars\n\
        set first to 1\n\
        set second to 2\n\
        export first\n\
        export second\n\
    end\n";
    let root = case_root("analyzer-vars", Some("Vars.rb"), source);
    let program_source = "import Vars\nfirst + second\n";
    let tokens = redblue::lexer::Lexer::tokenize(program_source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze_in(&ast, &root)
        .expect("both variables named by separate exports must be visible to the analyzer");
    assert_eq!(
        both_engines(program_source, &root).expect("variables should be bound"),
        Value::Number(3.0),
        "variables from separate export statements must be bound in the importer"
    );
}

#[test]
fn edge_multiple_exports_export_all_widens_surface() {
    let source = "module MixedAll\n\
        to f0()\n  give 0\nend\n\
        to f1()\n  give 1\nend\n\
        export f0\n\
        export all\n\
    end\n";
    let root = case_root("decl-export-all", Some("MixedAll.rb"), source);
    let program = "import MixedAll as M\nM.f0() * 10 + M.f1()";
    assert_eq!(
        both_engines(program, &root)
            .expect("export all alongside explicit export must publish both"),
        Value::Number(1.0),
        "both the explicit export and export all must be honoured"
    );
}

#[test]
fn edge_multiple_exports_export_all_before_explicit_widens_surface() {
    let declared = "module AllFirst\n\
        to f0()\n  give 0\nend\n\
        to f1()\n  give 1\nend\n\
        export all\n\
        export f0\n\
    end\n";
    let decl_root = case_root("decl-all-before-explicit", None, "");
    let decl_program = format!("{declared}import AllFirst as M\nM.f0() * 10 + M.f1()");
    assert_eq!(
        both_engines(&decl_program, &decl_root)
            .expect("export all before an explicit export must still publish both"),
        Value::Number(1.0),
        "a later explicit export must not narrow an earlier export all"
    );

    let file_source = "export all\nexport f0\n\
        to f0()\n  give 0\nend\n\
        to f1()\n  give 1\nend\n";
    let file_root = case_root(
        "file-all-before-explicit",
        Some("AllFirstFile.rb"),
        file_source,
    );
    let file_program = "import AllFirstFile as M\nM.f0() * 10 + M.f1()";
    assert_eq!(
        both_engines(file_program, &file_root)
            .expect("file module export all before explicit export must publish both"),
        Value::Number(1.0),
        "a later explicit export in a file module must not narrow export all"
    );
}

#[test]
fn multiple_exports_export_all_still_validates_explicit_names() {
    let file_private = "export all\nexport hidden\n\
        to f0()\n  give 0\nend\n\
        private to hidden()\n  give 1\nend\n";
    let file_root = case_root("file-all-private", Some("AllPrivFile.rb"), file_private);
    both_refuse(
        "import AllPrivFile as P\nP.f0()",
        &file_root,
        "Module 'AllPrivFile' exports 'hidden', which is private",
    );

    let declared_private = "module AllPrivDecl\n\
        private to hidden()\n  give 1\nend\n\
        to f0()\n  give 0\nend\n\
        export all\n\
        export hidden\n\
    end\n\
    import AllPrivDecl as P\n\
    P.f0()\n";
    let decl_root = case_root("decl-all-private", None, "");
    let tokens = redblue::lexer::Lexer::tokenize(declared_private).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (mut walker, walked) = redblue::run_isolated_in(&ast, &decl_root);
    let _ = walker.take_output();
    match walked {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'AllPrivDecl' exports 'hidden', which is private"),
            "walking VM should refuse a private export after export all, got: {message}"
        ),
        other => panic!("walking VM should refuse the private export, got {other:?}"),
    }
    match redblue::bytecode::compile_program(&ast) {
        Err(error) => assert!(
            error
                .to_string()
                .contains("Module 'AllPrivDecl' exports 'hidden', which is private"),
            "compiler should refuse a private export after export all, got: {error}"
        ),
        Ok(_) => panic!("compiler should refuse the private export after export all"),
    }

    let declared_missing = "module AllMissing\n\
        to f0()\n  give 0\nend\n\
        export all\n\
        export ghost\n\
    end\n\
    import AllMissing as P\n\
    P.f0()\n";
    let missing_root = case_root("decl-all-missing", None, "");
    both_refuse(
        declared_missing,
        &missing_root,
        "Module 'AllMissing' exports 'ghost', which it does not define",
    );
}

#[test]
fn edge_lsp_accumulates_multiple_export_statements() {
    let all_then_explicit = concat!(
        "module SurfaceAll\n",
        "    to f0()\n",
        "        give back 0\n",
        "    end\n",
        "    to f1()\n",
        "        give back 1\n",
        "    end\n",
        "    export all\n",
        "    export f0\n",
        "end\n",
        "SurfaceAll.\n",
    );
    let offered = redblue::lsp::completions(all_then_explicit, 11, 12)
        .expect("the member slot is a valid position");
    for expected in ["f0", "f1"] {
        assert!(
            offered.contains(&expected.to_string()),
            "export all before explicit export must complete {expected:?}, got {offered:?}"
        );
    }

    let separate_exports = concat!(
        "module SurfaceNames\n",
        "    to f0()\n",
        "        give back 0\n",
        "    end\n",
        "    to f1()\n",
        "        give back 1\n",
        "    end\n",
        "    to hidden()\n",
        "        give back 2\n",
        "    end\n",
        "    export f0\n",
        "    export f1\n",
        "end\n",
        "SurfaceNames.\n",
    );
    let offered = redblue::lsp::completions(separate_exports, 14, 14)
        .expect("the member slot is a valid position");
    for expected in ["f0", "f1"] {
        assert!(
            offered.contains(&expected.to_string()),
            "separate export statements must complete {expected:?}, got {offered:?}"
        );
    }
    assert!(
        !offered.contains(&"hidden".to_string()),
        "a name left out of every export must stay hidden, got {offered:?}"
    );
}

#[test]
fn multiple_exports_validate_every_statement() {
    let missing = "module MissingEarly\n\
        to f0()\n  give 0\nend\n\
        export ghost\n\
        export f0\n\
    end\n\
    import MissingEarly as M\n\
    M.f0()\n";
    let root = case_root("decl-missing-early", None, "");
    both_refuse(
        missing,
        &root,
        "Module 'MissingEarly' exports 'ghost', which it does not define",
    );

    let private = "export f0\nexport hidden\n\
        to f0()\n  give 0\nend\n\
        private to hidden()\n  give 1\nend\n";
    let file_root = case_root("file-private-early", Some("PrivEarly.rb"), private);
    both_refuse(
        "import PrivEarly as P\nP.f0()",
        &file_root,
        "Module 'PrivEarly' exports 'hidden', which is private",
    );
    let private_decl = "module PrivEarly2\n\
        private to hidden()\n  give 1\nend\n\
        to f0()\n  give 0\nend\n\
        export f0\n\
        export hidden\n\
    end\n\
    import PrivEarly2 as P\n\
    P.f0()\n";
    let decl_root = case_root("decl-private-late", None, "");
    let tokens = redblue::lexer::Lexer::tokenize(private_decl).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let (mut walker, walked) = redblue::run_isolated_in(&ast, &decl_root);
    let _ = walker.take_output();
    match walked {
        Err(Error::Runtime(message, _)) => assert!(
            message.contains("Module 'PrivEarly2' exports 'hidden', which is private"),
            "walking VM should refuse the private export, got: {message}"
        ),
        other => panic!("walking VM should refuse the private export, got {other:?}"),
    }
    match redblue::bytecode::compile_program(&ast) {
        Err(error) => assert!(
            error
                .to_string()
                .contains("Module 'PrivEarly2' exports 'hidden', which is private"),
            "compiler should refuse the private export, got: {error}"
        ),
        Ok(_) => panic!("compiler should refuse the private export"),
    }

    let duplicate = "module DuplicateExport\n\
        to f0()\n  give 3\nend\n\
        export f0\n\
        export f0\n\
    end\n\
    import DuplicateExport as D\n\
    D.f0()\n";
    let dup_root = case_root("decl-duplicate", None, "");
    assert_eq!(
        both_engines(duplicate, &dup_root).expect("a name listed twice is still published once"),
        Value::Number(3.0),
        "duplicate exports across statements must publish the member once"
    );
}

#[test]
fn edge_bundle_preserves_multiple_exports() {
    let dir = case_root("bundle-multi", None, "");
    let modules = dir.join("modules");
    let mut source = String::new();
    for i in 0..3 {
        source.push_str(&format!("export f{i}\n"));
    }
    for i in 0..3 {
        source.push_str(&format!("to f{i}()\n  give {i}\nend\n"));
    }
    fs::write(modules.join("BundledMulti.rb"), source).expect("module writable");
    let entry = dir.join("main.rb");
    fs::write(&entry, "import BundledMulti as B\nsay B.f0()\nsay B.f2()\n")
        .expect("entry writable");
    let bundled = dir.join("bundle.rb");
    let built = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args([
            "bundle",
            entry.to_str().unwrap(),
            "-o",
            bundled.to_str().unwrap(),
        ])
        .current_dir(&dir)
        .output()
        .expect("rb should be runnable");
    assert!(
        built.status.success(),
        "rb bundle failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    fs::remove_dir_all(modules).expect("sibling modules removed");
    for args in [
        vec!["run", bundled.to_str().unwrap()],
        vec!["run", "--interpreter", bundled.to_str().unwrap()],
    ] {
        let ran = Command::new(env!("CARGO_BIN_EXE_rb"))
            .args(&args)
            .current_dir(&dir)
            .output()
            .expect("rb should be runnable");
        assert!(
            ran.status.success(),
            "bundle run failed: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&ran.stdout),
            "0\n2\n",
            "bundle must preserve all functions exported by separate export statements"
        );
    }
}
