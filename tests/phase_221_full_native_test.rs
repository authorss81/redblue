//! Phase 221: whole-program AOT native execution for list construction,
//! builtin list updates, iteration loops, range loops, recursion and records.
//!
//! Every built executable must run on its own and agree with `rb run` on
//! output, errors and exit status. Programs inside the expanded native subset
//! must carry build-time emitted machine code (`Codegen: aot-native`) with no
//! bytecode fallback.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root().join("target/tmp/phase-221-test").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn run_rb_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("rb should be runnable")
}

fn run_binary_in(dir: &Path, path: &Path) -> Output {
    Command::new(path)
        .current_dir(dir)
        .output()
        .expect("built executable should be runnable")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn build_native(dir: &Path, name: &str, source_text: &str) -> (PathBuf, PathBuf, Output) {
    let source = dir.join(format!("{name}.rbl"));
    fs::write(&source, source_text).expect("source should be writable");
    let out = dir.join(format!("{name}.bin"));
    let built = run_rb_in(
        dir,
        &[
            "build",
            "--native",
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
    );
    (source, out, built)
}

fn assert_parity(
    dir: &Path,
    name: &str,
    source_text: &str,
    expect_native: bool,
) -> (Output, String) {
    let (source, out, built) = build_native(dir, name, source_text);
    assert!(
        built.status.success(),
        "rb build --native failed for {name}: {}",
        stderr_of(&built)
    );
    let build_text = stdout_of(&built);
    assert!(
        build_text.contains("Format: native-executable"),
        "missing native metadata for {name}:\n{build_text}"
    );
    let needle = if expect_native {
        "Codegen: aot-native"
    } else {
        "Codegen: bytecode-fallback"
    };
    assert!(
        build_text.contains(needle),
        "expected {needle} for {name}:\n{build_text}"
    );

    let default = run_rb_in(dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(dir, &["run", "--interpreter", source.to_str().unwrap()]);
    let aot = run_binary_in(dir, &out);
    assert_eq!(
        stdout_of(&interpreter),
        stdout_of(&default),
        "{name}: interpreter stdout must match default engine"
    );
    assert_eq!(
        stdout_of(&aot),
        stdout_of(&default),
        "{name}: AOT stdout must match rb run; stderr: {}",
        stderr_of(&aot)
    );
    assert_eq!(
        aot.status.code(),
        default.status.code(),
        "{name}: AOT exit status must match rb run; AOT stderr: {} / rb stderr: {}",
        stderr_of(&aot),
        stderr_of(&default)
    );
    if default.status.success() {
        assert_eq!(
            stderr_of(&aot),
            stderr_of(&default),
            "{name}: AOT stderr must match rb run on success"
        );
    }
    (aot, build_text)
}

#[test]
fn aot_native_list_push_and_for_each_sum_runs_without_fallback() {
    let dir = scratch_dir("list-sum-aot");
    let source = "set items to []\n\
         set i to 0\n\
         while i < 50000\n\
             set items to push(items, i)\n\
             set i to i + 1\n\
         end\n\
         set total to 0\n\
         for each v in items\n\
             set total to total + v\n\
         end\n\
         say total\n";
    let (ran, build_text) = assert_parity(&dir, "list_sum", source, true);
    assert_eq!(stdout_of(&ran), "1249975000\n");
    assert!(
        build_text.contains("Native code bytes:"),
        "AOT native list program must report emitted machine code:\n{build_text}"
    );
}
