//! Phase 203 — core primitives the downstream `sysmon` app needs: atomic
//! exclusive-create / lock files, symlink-aware path inspection, and an exit
//! status. Both engines must answer every one of them.

use redblue::bytecode::vm::BytecodeVm;

/// Runs `source` under the tree-walking engine and returns the lines it said.
fn walker_says(source: &str) -> Result<Vec<String>, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| format!("{e:?}"))?;
    let program = redblue::parser::parse(tokens).map_err(|e| format!("{e:?}"))?;
    let (mut walker, outcome) = redblue::run_isolated(&program);
    outcome.map_err(|e| e.to_string())?;
    Ok(walker.take_output())
}

/// Runs `source` under the bytecode engine and returns the lines it said.
fn vm_says(source: &str) -> Result<Vec<String>, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| format!("{e:?}"))?;
    let program = redblue::parser::parse(tokens).map_err(|e| format!("{e:?}"))?;
    let chunk = redblue::bytecode::compile_program(&program).map_err(|e| format!("{e:?}"))?;
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).map_err(|e| e.to_string())?;
    Ok(vm.take_output())
}

fn scratch(name: &str) -> String {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase203");
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir.join(name).to_string_lossy().replace('\\', "/")
}

#[test]
fn edge_exclusive_create_and_try_lock_are_atomic_on_both_engines() {
    for (tag, engine) in [("walker", 0u8), ("vm", 1u8)] {
        let path = scratch(&format!("create_exclusive_{tag}.lock"));
        let _ = std::fs::remove_file(&path);

        let source = format!(
            r#"say files.create_exclusive("{path}")
say files.create_exclusive("{path}", "owner")
say files.try_lock("{path}")
say files.read("{path}")"#
        );

        let lines = if engine == 0 {
            walker_says(&source)
        } else {
            vm_says(&source)
        }
        .unwrap_or_else(|error| panic!("{tag}: {error}"));

        assert_eq!(lines, vec!["yes", "no", "no", ""], "{tag}");
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn edge_create_exclusive_refuses_a_bad_path_or_content() {
    for engine in [walker_says, vm_says] {
        let empty = engine(r#"say files.create_exclusive("")"#)
            .expect_err("an empty path has no file to create");
        assert!(empty.contains("Failed to create"), "{empty}");

        let bad_content =
            engine(r#"say files.create_exclusive("x.lock", 5)"#).expect_err("content must be text");
        assert!(
            bad_content.contains("content must be text"),
            "{bad_content}"
        );

        let lock_without_path = engine("say files.try_lock()").expect_err("a lock needs a path");
        assert!(
            lock_without_path.contains("files.try_lock requires"),
            "{lock_without_path}"
        );
    }
}

#[cfg(unix)]
#[test]
fn edge_realpath_same_file_readlink_and_lstat_resolve_aliases_on_both_engines() {
    for (tag, engine) in [("walker", 0u8), ("vm", 1u8)] {
        let target = scratch(&format!("link_target_{tag}.txt"));
        let link = scratch(&format!("link_alias_{tag}.txt"));
        let other = scratch(&format!("link_other_{tag}.txt"));
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_file(&other);
        std::fs::write(&target, "x").expect("target");
        std::fs::write(&other, "x").expect("other");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let source = format!(
            r#"say path.realpath("{link}")
say path.realpath("{target}")
say path.same_file("{link}", "{target}")
say path.same_file("{target}", "{other}")
say path.readlink("{link}")
say path.lstat("{link}").kind
say path.lstat("{link}").is_symlink
say path.lstat("{target}").kind"#
        );
        let lines = if engine == 0 {
            walker_says(&source)
        } else {
            vm_says(&source)
        }
        .unwrap_or_else(|error| panic!("{tag}: {error}"));

        let canonical = std::fs::canonicalize(&target)
            .expect("canonical target")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            lines,
            vec![
                canonical.as_str(),
                canonical.as_str(),
                "yes",
                "no",
                target.as_str(),
                "symlink",
                "yes",
                "file",
            ],
            "{tag}"
        );

        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_file(&other);
    }
}

#[test]
fn edge_missing_path_metadata_is_a_clean_failure() {
    let missing = scratch("does_not_exist_203");
    let _ = std::fs::remove_file(&missing);
    for engine in [walker_says, vm_says] {
        let realpath = engine(&format!(r#"say path.realpath("{missing}")"#))
            .expect_err("realpath of a missing file fails");
        assert!(realpath.contains("Failed to resolve"), "{realpath}");
        let lstat = engine(&format!(r#"say path.lstat("{missing}")"#))
            .expect_err("lstat of a missing file fails");
        assert!(lstat.contains("Failed to inspect"), "{lstat}");
        let same = engine(&format!(r#"say path.same_file("{missing}", "{missing}")"#))
            .expect_err("same_file of a missing file fails");
        assert!(same.contains("Failed to compare"), "{same}");
    }
}

#[test]
fn edge_sys_exit_sets_the_process_status_and_refuses_a_bad_code() {
    let path = scratch("exit_status.rb");
    std::fs::write(&path, "say \"before\"\nsys.exit(7)\nsay \"after\"\n").expect("program");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("rb runs");
    assert_eq!(
        output.status.code(),
        Some(7),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "before\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).is_empty(),
        "a deliberate exit prints no diagnostic: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bytecode = std::path::Path::new(&path).with_extension("rbc");
    let compiled = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("compile")
        .arg(&path)
        .arg("-o")
        .arg(&bytecode)
        .output()
        .expect("rb compiles");
    assert!(
        compiled.status.success(),
        "compile stderr: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    let vm_output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(&bytecode)
        .output()
        .expect("rb vm runs");
    assert_eq!(
        vm_output.status.code(),
        Some(7),
        "vm stderr: {}",
        String::from_utf8_lossy(&vm_output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&vm_output.stdout), "before\n");
    assert!(
        String::from_utf8_lossy(&vm_output.stderr).is_empty(),
        "a deliberate exit prints no diagnostic from the bytecode engine: {}",
        String::from_utf8_lossy(&vm_output.stderr)
    );

    for engine in [walker_says, vm_says] {
        for source in [
            "sys.exit(1.5)",
            "sys.exit(1e300)",
            r#"sys.exit("3")"#,
            "sys.exit(2147483648)",
            "sys.exit(-2147483649)",
        ] {
            let error = engine(source).expect_err("a bad status is refused");
            assert!(error.contains("whole-number status"), "{source}: {error}");
        }
    }
}

#[test]
fn edge_sys_exit_negative_status_is_not_mistaken_for_no_exit() {
    // `-1` was once the "no exit requested" sentinel, so `sys.exit(-1)` printed
    // an `Error:` diagnostic and returned 1 instead of stopping with its status.
    // A deliberate negative exit must be silent here too.
    let path = scratch("exit_negative.rb");
    std::fs::write(&path, "say \"before\"\nsys.exit(-1)\nsay \"after\"\n").expect("program");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("rb runs");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "before\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).is_empty(),
        "a negative status is a deliberate exit, not a diagnostic: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "a negative status is not success");
    #[cfg(unix)]
    assert_eq!(output.status.code(), Some(255), "low byte of -1");

    // The whole i32 range is accepted; one past either end is refused cleanly.
    let path = scratch("exit_max.rb");
    std::fs::write(&path, "sys.exit(2147483647)\n").expect("program");
    let max = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("rb runs");
    assert!(
        String::from_utf8_lossy(&max.stderr).is_empty(),
        "the largest i32 status is a deliberate exit: {}",
        String::from_utf8_lossy(&max.stderr)
    );
}
