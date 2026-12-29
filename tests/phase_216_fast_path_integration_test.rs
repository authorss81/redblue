//! Phase 216: full-language fast-path integration across the default tiered
//! bytecode/JIT engine (`rb run`), the tree-walker (`rb run --interpreter`),
//! and the AOT artifact (`rb build --native`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root().join("target/tmp/phase-216-test").join(name);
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

/// Returns `(payload_start, metadata_start, metadata_end)` for a built native
/// artifact whose `RBLDEXE1` trailer is intact.
fn trailer_ranges(bytes: &[u8]) -> (usize, usize, usize) {
    let total = bytes.len();
    assert_eq!(
        &bytes[total - 8..],
        b"RBLDEXE1",
        "artifact must carry an appended program trailer"
    );
    let metadata_len = u32::from_le_bytes(
        bytes[total - 12..total - 8]
            .try_into()
            .expect("metadata length"),
    ) as usize;
    let payload_len = u64::from_le_bytes(
        bytes[total - 20..total - 12]
            .try_into()
            .expect("payload length"),
    ) as usize;
    let metadata_end = total - 20;
    let metadata_start = metadata_end
        .checked_sub(metadata_len)
        .expect("metadata start should be inside the artifact");
    let payload_start = metadata_start
        .checked_sub(payload_len)
        .expect("payload start should be inside the artifact");
    (payload_start, metadata_start, metadata_end)
}

fn trailer_metadata(artifact: &Path) -> String {
    let bytes = fs::read(artifact).expect("artifact should be readable");
    let (_, metadata_start, metadata_end) = trailer_ranges(&bytes);
    String::from_utf8(bytes[metadata_start..metadata_end].to_vec())
        .expect("artifact metadata should be utf-8")
}

/// Rewrites an artifact's trailer without any metadata line starting with
/// `prefix`, simulating an artifact produced before that field existed.
fn strip_metadata_field(artifact: &Path, prefix: &str) {
    let bytes = fs::read(artifact).expect("artifact should be readable");
    let (payload_start, metadata_start, metadata_end) = trailer_ranges(&bytes);
    let payload = &bytes[payload_start..metadata_start];
    let metadata = std::str::from_utf8(&bytes[metadata_start..metadata_end])
        .expect("metadata should be utf-8");
    let mut stripped = String::new();
    let mut removed = false;
    for line in metadata.lines() {
        if line.starts_with(prefix) {
            removed = true;
        } else {
            stripped.push_str(line);
            stripped.push('\n');
        }
    }
    assert!(
        removed,
        "metadata did not contain a {prefix:?} line: {metadata}"
    );

    let mut rewritten = Vec::new();
    rewritten.extend_from_slice(&bytes[..payload_start]);
    rewritten.extend_from_slice(payload);
    rewritten.extend_from_slice(stripped.as_bytes());
    rewritten.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    rewritten.extend_from_slice(&(stripped.len() as u32).to_le_bytes());
    rewritten.extend_from_slice(b"RBLDEXE1");
    fs::write(artifact, &rewritten).expect("rewritten artifact should be writable");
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

#[test]
fn edge_legacy_artifact_without_source_text_keeps_old_error_formatting() {
    let dir = scratch_dir("legacy-no-source-text");
    let source_text = "say \"before\"\nset bad to 1 / 0\nsay bad\n";
    let (source, out, built) = build_native(&dir, "legacy_fault", source_text);
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let reference = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    assert!(!reference.status.success());
    assert!(
        stderr_of(&reference).contains(source.to_str().unwrap()),
        "rb run must render the source path: {}",
        stderr_of(&reference)
    );

    strip_metadata_field(&out, "source-text: ");
    let legacy = run_binary_in(&dir, &out);
    assert!(
        !legacy.status.success(),
        "a legacy artifact must still fail on division by zero"
    );
    assert_eq!(legacy.status.code(), reference.status.code());
    assert_eq!(stdout_of(&legacy), stdout_of(&reference));
    let stderr = stderr_of(&legacy);
    assert!(
        stderr.contains("RuntimeError: "),
        "legacy formatting must keep the runtime label: {stderr}"
    );
    assert!(
        stderr.contains("  --> 2:"),
        "legacy formatting must keep the bare line:column position: {stderr}"
    );
    assert!(
        !stderr.contains(source.to_str().unwrap()),
        "legacy formatting must not name the source path: {stderr}"
    );
    assert!(
        !stderr.contains("1 / 0"),
        "legacy formatting must not render the source line: {stderr}"
    );
}

#[test]
fn edge_build_no_embed_source_omits_source_text_and_uses_legacy_diagnostics() {
    let dir = scratch_dir("no-embed-source");
    let source_text = "say \"before\"\nset bad to 1 / 0\nsay bad\n";
    let source = dir.join("no_embed.rbl");
    fs::write(&source, source_text).expect("source should be writable");
    let out = dir.join("no_embed.bin");
    let built = run_rb_in(
        &dir,
        &[
            "build",
            "--target",
            "host",
            "--no-embed-source",
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
    );
    assert!(
        built.status.success(),
        "rb build --target host --no-embed-source failed: {}",
        stderr_of(&built)
    );
    let metadata = trailer_metadata(&out);
    assert!(
        !metadata
            .lines()
            .any(|line| line.starts_with("source-text: ")),
        "--no-embed-source must omit the source-text metadata field: {metadata}"
    );

    let reference = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let ran = run_binary_in(&dir, &out);
    assert!(!ran.status.success(), "the artifact must fail on 1 / 0");
    assert_eq!(ran.status.code(), reference.status.code());
    assert_eq!(ran.stdout, reference.stdout);
    let stderr = stderr_of(&ran);
    assert!(stderr.contains("  --> 2:"), "{stderr}");
    assert!(
        !stderr.contains(source.to_str().unwrap()),
        "--no-embed-source artifacts must use the legacy diagnostic: {stderr}"
    );
}

#[test]
fn edge_source_text_with_backslash_crlf_and_unicode_round_trips_in_artifact_diagnostics() {
    let dir = scratch_dir("source-text-escape-unicode");
    let source_text =
        "say \"before\"\r\nsay \"naïve\\\\path 世界\"\r\nset café to 5\r\nsay café / 0\r\n";
    let (source, out, built) = build_native(&dir, "escape_unicode", source_text);
    assert!(
        built.status.success(),
        "rb build --native failed for CRLF/backslash/unicode source: {}",
        stderr_of(&built)
    );
    let reference = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let ran = run_binary_in(&dir, &out);
    assert!(
        !ran.status.success(),
        "division by zero must fail on both engines"
    );
    assert_eq!(
        ran.status.code(),
        reference.status.code(),
        "exit status must match rb run"
    );
    assert_eq!(ran.stdout, reference.stdout, "stdout must match rb run");
    assert_eq!(
        ran.stderr, reference.stderr,
        "source-text with backslash, CRLF and non-ASCII must round-trip byte-identically:\nartifact: {}\nrb run: {}",
        stderr_of(&ran),
        stderr_of(&reference)
    );
    let diagnostic = stderr_of(&ran);
    assert!(
        diagnostic.contains("RuntimeError: "),
        "runtime label missing: {diagnostic}"
    );
    assert!(
        diagnostic.contains(source.to_str().unwrap()),
        "artifact diagnostic must render the original source path: {diagnostic}"
    );
    assert!(
        diagnostic.contains("café"),
        "rendered source line must retain the non-ASCII identifier: {diagnostic}"
    );
}

#[test]
fn edge_aot_native_runtime_error_renders_full_source_diagnostic_matching_rb_run() {
    let dir = scratch_dir("aot-diagnostic-parity");
    let source_text = "say \"before\"\nset bad to 1 / 0\nsay bad\n";
    let (source, out, built) = build_native(&dir, "fault", source_text);
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let build_text = stdout_of(&built);
    assert!(
        build_text.contains("Codegen: aot-native"),
        "expected AOT-native codegen so the native runtime-error replay path is exercised:\n{build_text}"
    );
    let reference = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let ran = run_binary_in(&dir, &out);
    assert!(
        !ran.status.success(),
        "the built executable must fail on division by zero"
    );
    assert_eq!(
        ran.status.code(),
        reference.status.code(),
        "AOT exit status must match rb run"
    );
    assert_eq!(stdout_of(&ran), stdout_of(&reference));
    assert_eq!(
        stderr_of(&ran),
        stderr_of(&reference),
        "AOT runtime diagnostics must include the source path, source line and caret exactly like rb run"
    );
}

fn assert_feature_parity(
    dir: &Path,
    name: &str,
    source_text: &str,
    expect_native: Option<bool>,
) -> Output {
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
    if let Some(native) = expect_native {
        let needle = if native {
            "Codegen: aot-native"
        } else {
            "Codegen: bytecode-fallback"
        };
        assert!(
            build_text.contains(needle),
            "expected {needle} for {name}:\n{build_text}"
        );
    }
    let default = run_rb_in(dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(dir, &["run", "--interpreter", source.to_str().unwrap()]);
    let aot = run_binary_in(dir, &out);
    assert_eq!(
        interpreter.stdout, default.stdout,
        "{name}: interpreter stdout must match default bytecode/JIT engine"
    );
    assert_eq!(
        interpreter.stderr, default.stderr,
        "{name}: interpreter stderr must match default bytecode/JIT engine"
    );
    assert_eq!(
        interpreter.status.code(),
        default.status.code(),
        "{name}: interpreter exit status must match default engine"
    );
    assert_eq!(
        aot.stdout, default.stdout,
        "{name}: AOT stdout must match default engine"
    );
    assert_eq!(
        aot.stderr, default.stderr,
        "{name}: AOT stderr must match default engine"
    );
    assert_eq!(
        aot.status.code(),
        default.status.code(),
        "{name}: AOT exit status must match default engine"
    );
    default
}

#[test]
fn edge_when_closures_and_numeric_lists_match_on_all_engines() {
    let dir = scratch_dir("when-closures-lists");
    let source = r#"
to make_adder(n)
    to add(x)
        give back x + n
    end
    give back add
end

set add to make_adder(2)
set total to 0
set values to []
set i to 0
while i < 1200
    set values to push(values, i)
    when [i, 1, 2] matches [a, b, c] then
        set total to total + add(a + b + c)
    otherwise
        set total to total + 1
    end
    set i to i + 1
end
for each v in values
    when v matches 1199 then
        set total to total + v
    otherwise
        set total to total
    end
end
say total
"#;
    let ran = assert_feature_parity(&dir, "when_closures", source, Some(false));
    assert!(ran.status.success(), "{}", stderr_of(&ran));
    assert_eq!(stdout_of(&ran), "726599\n");
}

#[test]
fn edge_packages_modules_and_async_match_on_all_engines() {
    let dir = scratch_dir("packages-modules-async");
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/helper.rbl"),
        "module helper\n\
         \x20   to classify(v)\n\
         \x20       when v matches [a, b] then\n\
         \x20           give back a + b\n\
         \x20       otherwise\n\
         \x20           give back v\n\
         \x20       end\n\
         \x20   end\n\
         \x20   async to twice_async(x)\n\
         \x20       give back x * 2\n\
         \x20   end\n\
         \x20   export all\n\
         end\n",
    )
    .expect("module should be writable");
    let source_text = r#"
import helper
module Local
    to triple(x)
        give back x * 3
    end
    export triple
end

set total to 0
set i to 0
while i < 1200
    set total to total + helper.classify([i, 1]) + Local.triple(1)
    set i to i + 1
end
say total
set task to spawn helper.twice_async(21)
say await task
"#;
    let source = dir.join("main.rbl");
    fs::write(&source, source_text).expect("main should be writable");
    let out = dir.join("main.bin");
    let built = run_rb_in(
        &dir,
        &[
            "build",
            "--native",
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ],
    );
    assert!(built.status.success(), "{}", stderr_of(&built));
    assert!(stdout_of(&built).contains("Codegen: bytecode-fallback"));
    let default = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(&dir, &["run", "--interpreter", source.to_str().unwrap()]);
    let aot = run_binary_in(&dir, &out);
    assert_eq!(default.stdout, interpreter.stdout);
    assert_eq!(default.stderr, interpreter.stderr);
    assert_eq!(default.status.code(), interpreter.status.code());
    assert_eq!(default.stdout, aot.stdout);
    assert_eq!(default.stderr, aot.stderr);
    assert_eq!(default.status.code(), aot.status.code());
    assert!(default.status.success(), "{}", stderr_of(&default));
    assert_eq!(stdout_of(&default), "724200\n42\n");
}

#[test]
fn edge_error_handling_and_buffers_match_on_all_engines() {
    let dir = scratch_dir("errors-buffers");
    let source = r#"
set b to bytes.create(16)
set total to 0
set i to 0
while i < 1200
    set b to bytes.write_u32_le(b, 0, i)
    set total to total + bytes.read_u32_le(b, 0)
    try
        if i is equal to 7 then
            set total to total + 1 / 0
        end
        set total to total + 1
    catch err
        set total to total + 10
    finally
        set total to total + 1
    end
    set i to i + 1
end
say total
say might fail uppercase(1)
"#;
    let ran = assert_feature_parity(&dir, "errors_buffers", source, Some(false));
    assert!(ran.status.success(), "{}", stderr_of(&ran));
    assert_eq!(stdout_of(&ran), "721809\nnothing\n");
}

#[test]
fn edge_aot_native_loop_and_recursion_emit_native_and_match() {
    let dir = scratch_dir("aot-native-loop-recursion");
    let source = r#"
to fib(n)
    if n <= 1 then
        give back n
    end
    give back fib(n - 1) + fib(n - 2)
end

set total to 0
set i to 0
while i < 1000
    set total to total + i
    set i to i + 1
end
say total
say fib(20)
"#;
    let ran = assert_feature_parity(&dir, "aot_native", source, Some(true));
    assert!(ran.status.success(), "{}", stderr_of(&ran));
    assert_eq!(stdout_of(&ran), "499500\n6765\n");
}

#[test]
fn edge_feature_failure_diagnostics_match_on_all_engines() {
    let dir = scratch_dir("feature-failure-parity");
    let source = r#"
set b to bytes.create(4)
say "ready"
say bytes.read_u32_le(b, 2)
"#;
    assert!(
        redblue::run_source_value("set b to bytes.create(4)\nset x to bytes.read_u32_le(b, 2)\n")
            .is_err(),
        "the invalid buffer read must be refused by the tree-walker too"
    );
    let ran = assert_feature_parity(&dir, "feature_fault", source, Some(false));
    assert!(
        !ran.status.success(),
        "the out-of-bounds buffer read must fail"
    );
    assert_eq!(stdout_of(&ran), "ready\n");
    assert!(
        stderr_of(&ran).contains("RuntimeError"),
        "failure must keep its runtime label: {}",
        stderr_of(&ran)
    );
}

#[test]
fn edge_non_finite_literal_diagnostics_match_across_engines_and_aot() {
    let dir = scratch_dir("non-finite-literal");
    let source_text = "say \"before\"\nset x to 1e400\nsay x\n";
    let (source, out, built) = build_native(&dir, "non_finite", source_text);
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let default = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(&dir, &["run", "--interpreter", source.to_str().unwrap()]);
    let aot = run_binary_in(&dir, &out);
    assert!(
        !default.status.success(),
        "the default bytecode/JIT engine must refuse the non-finite literal"
    );
    assert_eq!(
        default.stdout, interpreter.stdout,
        "default engine stdout must match the interpreter"
    );
    assert_eq!(
        default.stderr, interpreter.stderr,
        "default engine diagnostic must match the interpreter"
    );
    assert_eq!(
        default.status.code(),
        interpreter.status.code(),
        "default engine exit status must match the interpreter"
    );
    assert_eq!(aot.stdout, interpreter.stdout, "AOT stdout must match");
    assert_eq!(aot.stderr, interpreter.stderr, "AOT stderr must match");
    assert_eq!(
        aot.status.code(),
        interpreter.status.code(),
        "AOT exit status must match"
    );
    assert!(
        stderr_of(&interpreter).contains("infinity is not a finite number"),
        "unexpected interpreter diagnostic: {}",
        stderr_of(&interpreter)
    );
}

#[test]
fn edge_non_finite_literal_in_unused_branch_still_lets_fast_path_fall_back_cleanly() {
    let dir = scratch_dir("non-finite-unused-branch");
    let source_text = r#"
if no then
    set x to 1e400
end
set total to 0
set i to 0
while i < 2000
    set total to total + i
    set i to i + 1
end
say total
"#;
    let (source, out, built) = build_native(&dir, "unused_branch", source_text);
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let default = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(&dir, &["run", "--interpreter", source.to_str().unwrap()]);
    let aot = run_binary_in(&dir, &out);
    assert!(
        default.status.success() && interpreter.status.success() && aot.status.success(),
        "an unexecuted non-finite literal must not fail the program: default={} interp={} aot={}",
        stderr_of(&default),
        stderr_of(&interpreter),
        stderr_of(&aot)
    );
    assert_eq!(stdout_of(&default), "1999000\n");
    assert_eq!(stdout_of(&default), stdout_of(&interpreter));
    assert_eq!(stdout_of(&default), stdout_of(&aot));
}

#[test]
fn edge_negative_and_nested_non_finite_literals_are_refused_on_default_engine() {
    assert!(
        redblue::run_source_value("set x to -1e400\nsay x\n").is_err(),
        "a negated non-finite literal must be a runtime error"
    );
    let dir = scratch_dir("non-finite-nested");
    let source_text = "say \"pre\"\nset xs to [1, 1e400]\n";
    let ran = assert_feature_parity(&dir, "non_finite_nested", source_text, Some(false));
    assert!(
        !ran.status.success(),
        "a non-finite literal inside a list literal must fail"
    );
    assert_eq!(stdout_of(&ran), "pre\n");
    assert!(
        stderr_of(&ran).contains("infinity is not a finite number"),
        "unexpected diagnostic: {}",
        stderr_of(&ran)
    );
}

#[test]
fn edge_native_trap_partway_emits_pre_trap_output_once_and_matches_interpreter() {
    let dir = scratch_dir("native-trap-once");
    let source_text = "say \"before\"\nset x to 1 / 0\nsay \"after\"\n";
    let source = dir.join("native_trap.rbl");
    fs::write(&source, source_text).expect("source should be writable");
    let chunk = redblue::compile_source(source_text).expect("source should compile");
    let native = redblue::bytecode::jit::compile_chunk(&chunk)
        .expect("division-by-zero program must fit the verified native subset");
    assert!(
        !native.machine_code().is_empty(),
        "the native whole-program path must actually emit machine code for this test"
    );
    let default = run_rb_in(&dir, &["run", source.to_str().unwrap()]);
    let interpreter = run_rb_in(&dir, &["run", "--interpreter", source.to_str().unwrap()]);
    assert!(
        !default.status.success() && !interpreter.status.success(),
        "the trapping program must fail on both engines"
    );
    assert_eq!(
        stdout_of(&default),
        "before\n",
        "the pre-trap line must be emitted exactly once after native replay"
    );
    assert_eq!(
        default.stdout, interpreter.stdout,
        "default engine stdout must match the interpreter"
    );
    assert_eq!(
        default.stderr, interpreter.stderr,
        "default engine diagnostic must match the interpreter"
    );
    assert_eq!(
        default.status.code(),
        interpreter.status.code(),
        "default engine exit status must match the interpreter"
    );
    assert!(
        stderr_of(&default).contains("RuntimeError: Division by zero"),
        "unexpected diagnostic: {}",
        stderr_of(&default)
    );
}

#[test]
fn edge_push_fast_path_is_bound_and_runs_under_every_stdlib_profile() {
    for profile in [
        redblue::stdlib::StdlibProfile::Core,
        redblue::stdlib::StdlibProfile::Full,
    ] {
        assert_eq!(
            redblue::stdlib::builtin_module("push"),
            None,
            "push must remain a flat builtin with no profile-gated module"
        );
        let bound = redblue::stdlib::builtins_for(profile)
            .get("push")
            .cloned()
            .expect("every stdlib profile must bind push");
        assert!(
            matches!(
                bound.kind(),
                redblue::ValueKind::Builtin(name) if name.as_str() == "push"
            ),
            "profile {} did not bind push to the push builtin",
            profile.name()
        );
        let source = "set xs to []\n\
                      set i to 0\n\
                      while i < 25\n\
                          set xs to push(xs, i)\n\
                          set i to i + 1\n\
                      end\n\
                      [length(xs), xs[0], xs[24]]\n";
        let chunk = redblue::compile_source(source).expect("push loop should compile");
        let mut vm =
            redblue::bytecode::vm::BytecodeVm::new_in_with_profile(Path::new("."), profile);
        let value = vm
            .run(&chunk)
            .expect("push loop fast path must run under every profile");
        assert_eq!(
            value.to_string(),
            "[25, 0, 24]",
            "profile {} push loop produced the wrong list",
            profile.name()
        );
        assert_eq!(
            vm.fast_push_stores(),
            25,
            "profile {} must take the in-place push store fast path on every iteration",
            profile.name()
        );
    }
}
