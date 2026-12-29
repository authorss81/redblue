//! Phase 210: AOT native machine-code backend behind `rb build --native`.
//!
//! Every built executable must run on its own and agree with `rb run` on
//! output, errors and exit status. Programs inside the verified native subset
//! must carry build-time emitted machine code (`Codegen: aot-native`), while
//! programs outside it still build and fall back to the bytecode VM.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use redblue::bytecode::compile_source;
use redblue::bytecode::jit::{
    compile_chunk, load_aot_chunk, AotRelocation, AotRelocationKind, AotSymbol,
};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root().join("target/tmp/phase-210-test").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn run_rb(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

fn run_binary(path: &Path) -> Output {
    let mut attempts = 0;
    loop {
        match Command::new(path).output() {
            Ok(output) => return output,
            Err(error) if error.raw_os_error() == Some(26) && attempts < 19 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("built native executable should run: {error}"),
        }
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn build_native(dir: &Path, name: &str, source_text: &str) -> (PathBuf, Output) {
    let source = dir.join(format!("{name}.rbl"));
    fs::write(&source, source_text).expect("source should be writable");
    let out = dir.join(format!("{name}.bin"));
    let built = run_rb(&[
        "build",
        "--native",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    (out, built)
}

fn assert_parity(dir: &Path, name: &str, source_text: &str, expect_native: bool) -> Output {
    let (out, built) = build_native(dir, name, source_text);
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let build_text = stdout_of(&built);
    assert!(
        build_text.contains("Format: native-executable"),
        "missing native metadata:\n{build_text}"
    );
    if expect_native {
        assert!(
            build_text.contains("Codegen: aot-native"),
            "expected AOT native codegen:\n{build_text}"
        );
        assert!(
            build_text.contains("Native code bytes:"),
            "missing emitted machine-code size:\n{build_text}"
        );
    } else {
        assert!(
            build_text.contains("Codegen: bytecode-fallback"),
            "expected bytecode fallback:\n{build_text}"
        );
    }

    let source = dir.join(format!("{name}.rbl"));
    let reference = run_rb(&["run", source.to_str().unwrap()]);
    let built_run = run_binary(&out);
    assert_eq!(
        stdout_of(&built_run),
        stdout_of(&reference),
        "AOT executable stdout must match rb run for {name}"
    );
    assert_eq!(
        built_run.status.code(),
        reference.status.code(),
        "AOT executable exit status must match rb run for {name}; stderr: {}",
        stderr_of(&built_run)
    );
    built_run
}

fn trailer_ranges(bytes: &[u8]) -> (usize, usize, usize) {
    let total = bytes.len();
    assert_eq!(&bytes[total - 8..], b"RBLDEXE1");
    let metadata_len =
        u32::from_le_bytes(bytes[total - 12..total - 8].try_into().unwrap()) as usize;
    let payload_len =
        u64::from_le_bytes(bytes[total - 20..total - 12].try_into().unwrap()) as usize;
    let metadata_end = total - 20;
    let metadata_start = metadata_end.checked_sub(metadata_len).unwrap();
    let payload_start = metadata_start.checked_sub(payload_len).unwrap();
    (payload_start, metadata_start, metadata_end)
}

fn loop_program() -> &'static str {
    "set total to 0\n\
     set i to 0\n\
     while i < 1000\n\
         set total to total + i\n\
         set i to i + 1\n\
     end\n\
     say total\n"
}

#[test]
fn aot_native_build_runs_integer_loop_and_matches_rb_run() {
    let dir = scratch_dir("int-loop");
    let ran = assert_parity(&dir, "loop", loop_program(), true);
    assert_eq!(stdout_of(&ran), "499500\n");
}

#[test]
fn aot_native_loaded_program_run_returns_ok_with_expected_output() {
    let chunk = compile_source(loop_program()).expect("source should compile");
    let native = compile_chunk(&chunk).expect("native compile should succeed");
    assert!(
        !native.machine_code().is_empty(),
        "native-subset program must emit machine code"
    );
    let loaded = load_aot_chunk(&chunk, native.machine_code(), native.aot_relocations())
        .expect("AOT machine code should load");
    let output = loaded
        .run(&[])
        .expect("native run must return Ok rather than being masked by a VM replay");
    assert_eq!(output.output, vec!["499500".to_string()]);
}

#[test]
fn edge_aot_native_direct_call_inlined_matches_rb_run() {
    let dir = scratch_dir("call-loop");
    let source = "to add_one(x)\n\
         give back x + 1\n\
     end\n\
     set total to 0\n\
     set i to 0\n\
     while i < 500\n\
         set total to add_one(total)\n\
         set i to i + 1\n\
     end\n\
     say total\n";
    let ran = assert_parity(&dir, "call_loop", source, true);
    assert_eq!(stdout_of(&ran), "500\n");
}

#[test]
fn edge_aot_native_float_loop_matches_rb_run() {
    let dir = scratch_dir("float-loop");
    let source = "set total to 0.5\n\
     set i to 0\n\
     while i < 200\n\
         set total to total + 1.25\n\
         set i to i + 1\n\
     end\n\
     say total\n";
    let ran = assert_parity(&dir, "float_loop", source, true);
    assert_eq!(stdout_of(&ran), "250.5\n");
}

#[test]
fn edge_aot_native_recycles_dynamic_float_slots_in_a_loop() {
    let dir = scratch_dir("float-recycle");
    let source = "set total to 0.5\n\
         set i to 0\n\
         while i < 70000\n\
             set total to total + 1.25\n\
             set i to i + 1\n\
         end\n\
         say total\n";
    let ran = assert_parity(&dir, "float_recycle", source, true);
    assert_eq!(stdout_of(&ran), "87500.5\n");
}

#[test]
fn edge_target_native_and_host_aliases_emit_identical_bytecode_payloads() {
    let dir = scratch_dir("target-alias");
    let program = loop_program();
    let source = dir.join("alias.rbl");
    fs::write(&source, program).expect("source should be writable");
    let expected = compile_source(program)
        .expect("source should compile")
        .encode();
    let mut payloads = Vec::new();
    for alias in ["host", "native"] {
        let out = dir.join(format!("{alias}.bin"));
        let built = run_rb(&[
            "build",
            "--target",
            alias,
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ]);
        assert!(
            built.status.success(),
            "rb build --target {alias} failed: {}",
            stderr_of(&built)
        );
        let build_text = stdout_of(&built);
        assert!(
            !build_text.contains("Codegen: aot-native"),
            "`--target {alias}` must not opt into AOT without --native:\n{build_text}"
        );
        let bytes = fs::read(&out).expect("artifact should be readable");
        let (payload_start, metadata_start, _) = trailer_ranges(&bytes);
        let payload = &bytes[payload_start..metadata_start];
        assert!(
            !payload.starts_with(b"RBAOT001"),
            "`--target {alias}` must not embed an AOT payload"
        );
        assert_eq!(
            payload,
            expected.as_slice(),
            "`--target {alias}` must embed the plain bytecode payload"
        );
        payloads.push(payload.to_vec());
        let ran = run_binary(&out);
        assert!(
            ran.status.success(),
            "artifact built with --target {alias} failed: {}",
            stderr_of(&ran)
        );
        assert_eq!(stdout_of(&ran), "499500\n");
    }
    assert_eq!(
        payloads[0], payloads[1],
        "--target host and --target native must emit the same payload"
    );
}

#[test]
fn edge_aot_native_empty_program_is_runnable() {
    let dir = scratch_dir("empty");
    let built_run = assert_parity(&dir, "empty", "", true);
    assert!(stdout_of(&built_run).is_empty());
}

#[test]
fn edge_aot_native_unsupported_list_program_falls_back_cleanly() {
    let dir = scratch_dir("fallback-list");
    let source = "set items to []\n\
     set i to 0\n\
     while i < 10\n\
         set items to push(items, i)\n\
         set i to i + 1\n\
     end\n\
     say length(items)\n";
    let ran = assert_parity(&dir, "list_fallback", source, false);
    assert_eq!(stdout_of(&ran), "10\n");
}

#[test]
fn edge_aot_native_runtime_error_matches_rb_run() {
    let dir = scratch_dir("runtime-error");
    let source = "say \"before\"\nset bad to 1 / 0\nsay bad\n";
    let ran = assert_parity(&dir, "fault", source, true);
    assert!(!ran.status.success(), "division by zero must fail");
    assert!(
        stderr_of(&ran).contains("Division by zero"),
        "failure must keep its message: {}",
        stderr_of(&ran)
    );
    assert_eq!(stdout_of(&ran), "before\n");
}

#[test]
fn edge_aot_native_corrupted_payload_reports_an_error() {
    let dir = scratch_dir("corrupt-payload");
    let (out, built) = build_native(&dir, "corrupt", loop_program());
    assert!(
        built.status.success(),
        "rb build --native failed: {}",
        stderr_of(&built)
    );
    let original = fs::read(&out).expect("artifact should be readable");
    let (payload_start, _metadata_start, _metadata_end) = trailer_ranges(&original);
    assert!(payload_start < original.len(), "payload must be present");

    let mut bad_magic = original.clone();
    bad_magic[payload_start] ^= 0xff;
    fs::write(&out, &bad_magic).expect("corrupted artifact should be writable");
    let ran = run_binary(&out);
    assert!(
        !ran.status.success(),
        "a corrupt AOT payload must fail rather than fall back to the CLI"
    );
    let message = stderr_of(&ran);
    assert!(
        message.contains("AOT payload"),
        "corrupt AOT payload must be named: {message}"
    );
    assert!(
        !stdout_of(&ran).contains("Usage"),
        "corrupt AOT payload must not fall back to CLI usage: {}",
        stdout_of(&ran)
    );

    // Flipping a byte of the machine code keeps the magic and lengths valid,
    // so this exercises the payload checksum rather than header validation.
    let chunk_len = u32::from_le_bytes(
        original[payload_start + 8..payload_start + 12]
            .try_into()
            .expect("chunk length header"),
    ) as usize;
    let mut bad_code = original.clone();
    let code_start = payload_start + 28 + chunk_len;
    assert!(code_start < original.len(), "machine code must be present");
    bad_code[code_start] ^= 0x01;
    fs::write(&out, &bad_code).expect("corrupted artifact should be writable");
    let ran = run_binary(&out);
    assert!(
        !ran.status.success(),
        "corrupted machine code must fail rather than execute or fall back"
    );
    let message = stderr_of(&ran);
    assert!(
        message.contains("checksum"),
        "corrupted machine code must report the checksum mismatch: {message}"
    );
}

#[test]
fn edge_aot_native_flag_conflicts_with_target_and_repeats() {
    let dir = scratch_dir("flag-conflict");
    let source = dir.join("main.rbl");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("main.bin");

    let conflict = run_rb(&[
        "build",
        "--native",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !conflict.status.success(),
        "conflicting --native and --target must be refused"
    );
    assert!(
        stderr_of(&conflict).contains("--native"),
        "conflict must name --native: {}",
        stderr_of(&conflict)
    );
    assert!(!out.exists(), "a refused build must write no artifact");

    let repeated = run_rb(&[
        "build",
        "--native",
        "--native",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !repeated.status.success(),
        "repeated --native must be refused"
    );
    assert!(!out.exists(), "a refused build must write no artifact");
}

#[test]
fn edge_aot_loader_rejects_bad_machine_code_and_relocations() {
    let chunk = compile_source("say 1\n").expect("source should compile");
    let empty = load_aot_chunk(&chunk, &[], &[]);
    assert!(
        empty.is_err(),
        "an empty AOT machine-code payload must be refused"
    );

    let relocations = [AotRelocation {
        offset: 0,
        kind: AotRelocationKind::Trampoline(AotSymbol::Say),
    }];
    let out_of_bounds = load_aot_chunk(&chunk, &[0x90, 0x90], &relocations);
    assert!(
        out_of_bounds.is_err(),
        "a relocation outside the machine-code buffer must be refused"
    );

    let bad_live = [AotRelocation {
        offset: 0,
        kind: AotRelocationKind::LiveList(99),
    }];
    let mut code = vec![0x90u8; 16];
    code.extend_from_slice(&[0xC3]);
    let bad_block = load_aot_chunk(&chunk, &code, &bad_live);
    assert!(
        bad_block.is_err(),
        "a live-list relocation naming a block without roots must be refused"
    );
}
