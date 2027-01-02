//! `rb build --target <triple>`: validated target selection and runnable
//! artifacts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use redblue::build::host_triple;
use redblue::bytecode::{compile_source, Chunk};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root()
        .join("target/tmp/build-target-test")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("rb should be runnable")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_trailer(artifact: &Path) {
    let bytes = fs::read(artifact).expect("native artifact should exist");
    assert!(
        bytes.len() >= 8,
        "native artifact is too small to be an executable"
    );
    assert_eq!(
        &bytes[bytes.len() - 8..],
        b"RBLDEXE1",
        "native artifact is missing its appended-program trailer"
    );
}

/// Returns `(payload_start, metadata_start, metadata_end)` for a built native
/// artifact whose `RBLDEXE1` trailer is intact.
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

fn run_built_executable(artifact: &Path) -> Output {
    // A concurrent test thread may fork while another test is writing an
    // executable, briefly holding a write descriptor into the child. Linux then
    // refuses the exec with ETXTBSY (26); retry instead of flaking.
    let mut attempts = 0;
    loop {
        match Command::new(artifact).output() {
            Ok(output) => return output,
            Err(error) if error.raw_os_error() == Some(26) && attempts < 19 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("the built native executable should run: {error}"),
        }
    }
}

#[test]
fn rb_build_bytecode_target_emits_runnable_artifact_and_metadata() {
    let dir = scratch_dir("bytecode-target");
    let source = dir.join("hello.rb");
    let program = "say \"Hello, build!\"\n";
    fs::write(&source, program).expect("source should be writable");
    let out = dir.join("hello.rbc");

    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target bytecode failed: {}",
        stderr_of(&built)
    );

    let bytes = fs::read(&out).expect("bytecode artifact should exist");
    assert_eq!(
        bytes,
        compile_source(program)
            .expect("source should compile")
            .encode(),
        "the bytecode target must emit ordinary bytecode bytes"
    );

    let text = stdout_of(&built);
    assert!(text.contains("Target: bytecode"), "missing target:\n{text}");
    assert!(
        text.contains("Format: redblue-bytecode"),
        "missing container format:\n{text}"
    );
    assert!(
        text.contains("Bytecode bytes:")
            && text.contains("Digest: fnv1a64:")
            && text.contains("Artifact:")
            && text.contains("Run it: rb vm"),
        "missing artifact metadata:\n{text}"
    );

    let ran = run(&["vm", out.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the built .rbc did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(stdout_of(&ran), "Hello, build!\n");
}

#[test]
fn edge_rb_build_wasm32_aliases_are_refused_with_a_reason_and_no_artifact() {
    let dir = scratch_dir("wasm32-target");
    let source = dir.join("hello.rb");
    fs::write(&source, "say 42\n").expect("source should be writable");

    for alias in ["wasm32", "wasm32-wasi", "WASM32-WASI", "wasm32-wasip2"] {
        let out = dir.join(format!("{alias}.wasm"));
        let built = run(&[
            "build",
            "--target",
            alias,
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ]);
        assert!(
            !built.status.success(),
            "rb build accepted wasm target {alias} although no wasm backend exists"
        );
        let message = stderr_of(&built);
        assert!(
            message.contains("WebAssembly"),
            "{alias} refusal must name the missing backend: {message}"
        );
        assert!(
            message.contains("bytecode"),
            "{alias} refusal must list what is supported: {message}"
        );
        assert!(!out.exists(), "{alias} refusal must write no artifact");
    }
}

#[test]
fn edge_rb_build_host_target_emits_a_runnable_native_executable() {
    let dir = scratch_dir("host-target");
    let source = dir.join("host.rb");
    fs::write(&source, "say \"host\"\n").expect("source should be writable");
    let triple = host_triple();
    let out = dir.join("host.rba");

    let built = run(&[
        "build",
        &format!("--target={triple}"),
        source.to_str().unwrap(),
        &format!("--output={}", out.display()),
    ]);
    assert!(
        built.status.success(),
        "rb build --target {triple} failed: {}",
        stderr_of(&built)
    );
    assert_trailer(&out);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&out)
            .expect("artifact metadata should be readable")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "the native artifact must be executable");
    }

    let ran = run_built_executable(&out);
    assert!(
        ran.status.success(),
        "the built native executable failed: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "host\n",
        "the native executable must run the compiled program"
    );

    let text = stdout_of(&built);
    assert!(
        text.contains(&format!("Target: {triple}"))
            && text.contains("Format: native-executable")
            && text.contains("Digest: fnv1a64:")
            && text.contains("Run it:"),
        "missing build metadata:\n{text}"
    );
}

#[test]
fn edge_rb_build_host_aliases_emit_runnable_executables() {
    let dir = scratch_dir("host-aliases");
    let source = dir.join("alias.rb");
    fs::write(&source, "say \"alias\"\n").expect("source should be writable");

    for alias in ["host", "native"] {
        let out = dir.join(format!("{alias}.rba"));
        let built = run(&[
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
        assert!(stdout_of(&built).contains(&format!("Target: {}", host_triple())));
        assert_trailer(&out);
        let ran = run_built_executable(&out);
        assert!(
            ran.status.success(),
            "artifact built from alias {alias} failed: {}",
            stderr_of(&ran)
        );
        assert_eq!(stdout_of(&ran), "alias\n");
    }
}

#[test]
fn edge_rb_build_executable_reports_a_runtime_error() {
    let dir = scratch_dir("runtime-error");
    let source = dir.join("faults.rb");
    fs::write(&source, "say 1 / 0\n").expect("source should be writable");
    let out = dir.join("faults.rba");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    assert_trailer(&out);

    // The built executable must report the program's fault and exit non-zero,
    // exactly as `rb vm` does. A regression that swallowed the runtime error
    // would leave a built program that fails silently and reports success.
    let ran = run_built_executable(&out);
    assert!(
        !ran.status.success(),
        "a built executable whose program faults must exit non-zero, got {:?}",
        ran.status.code()
    );
    let message = stderr_of(&ran);
    assert!(
        !message.trim().is_empty(),
        "a built executable whose program faults must explain itself on stderr"
    );
    assert!(
        message.contains("Division by zero"),
        "the runtime error must be reported verbatim: {message}"
    );
    assert!(
        stdout_of(&ran).is_empty(),
        "a faulting program must not print a result: {:?}",
        stdout_of(&ran)
    );

    // The same source under `rb vm` is the reference behaviour the artifact
    // must match, so a divergence in either direction is caught here.
    let reference = dir.join("faults.rbc");
    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        reference.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target bytecode failed: {}",
        stderr_of(&built)
    );
    let reference = run(&["vm", reference.to_str().unwrap()]);
    assert!(!reference.status.success());
    assert_eq!(
        ran.status.code(),
        reference.status.code(),
        "a built executable must exit with the same status as `rb vm` for the same fault"
    );
}

#[test]
fn edge_rb_build_refuses_a_foreign_triple_instead_of_writing_an_inert_artifact() {
    let dir = scratch_dir("foreign-target");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let host = host_triple();
    let foreign = if host.starts_with("aarch64") {
        "x86_64-unknown-linux-gnu"
    } else {
        "aarch64-unknown-linux-gnu"
    };
    let out = dir.join("out.rba");

    let built = run(&[
        "build",
        &format!("--target={foreign}"),
        source.to_str().unwrap(),
        &format!("--output={}", out.display()),
    ]);
    assert!(
        !built.status.success(),
        "rb build must refuse a foreign target on a {host} host"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains(foreign),
        "refusal must name the canonical target {foreign}: {message}"
    );
    assert!(
        message.to_lowercase().contains("backend"),
        "refusal must explain that no backend exists: {message}"
    );
    assert!(
        message.contains("wasm32-unknown-unknown") && message.contains("wasm32-wasip1"),
        "refusal must list the supported WebAssembly targets: {message}"
    );
    assert!(!out.exists(), "a refused target must write no artifact");
}

#[test]
fn edge_rb_build_empty_and_unicode_sources_build_cleanly() {
    let dir = scratch_dir("empty-unicode");
    let empty = dir.join("empty.rb");
    fs::write(&empty, "").expect("source should be writable");
    let empty_out = dir.join("empty.rbc");
    let built = run(&[
        "build",
        "--target",
        "bytecode",
        empty.to_str().unwrap(),
        "-o",
        empty_out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "empty source should build: {}",
        stderr_of(&built)
    );
    assert_eq!(
        fs::read(&empty_out).expect("artifact should exist"),
        compile_source("").expect("empty source compiles").encode()
    );

    let unicode = dir.join("unicode.rbc");
    let program = "say \"héllo 世界 🚀\"\n";
    let source = dir.join("unicode.rb");
    fs::write(&source, program).expect("source should be writable");
    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        unicode.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "unicode source should build: {}",
        stderr_of(&built)
    );
    let bytes = fs::read(&unicode).expect("artifact should exist");
    let decoded = Chunk::decode(&bytes).expect("built bytecode decodes");
    assert_eq!(
        decoded,
        compile_source(program).expect("unicode source compiles"),
        "unicode source bytecode must survive the build"
    );
}

#[test]
fn edge_rb_build_default_output_uses_the_target_extension() {
    let dir = scratch_dir("default-output");
    let source = dir.join("default_name.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");

    let built = run(&["build", "--target", "bytecode", source.to_str().unwrap()]);
    assert!(
        built.status.success(),
        "rb build failed: {}",
        stderr_of(&built)
    );
    assert!(dir.join("default_name.rbc").exists());

    let host = run(&["build", "--target", "host", source.to_str().unwrap()]);
    assert!(
        host.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&host)
    );
    let host_out = dir.join("default_name.rba");
    assert!(host_out.exists(), "host build must default to .rba");
    assert_trailer(&host_out);
}

#[test]
fn edge_rb_build_default_output_keeps_a_dotted_directory_and_dot_source() {
    let dir = scratch_dir("dotted-directory");
    let nested = dir.join("dir.with.dot");
    fs::create_dir_all(&nested).expect("nested dir should be creatable");
    let source = nested.join("prog");
    fs::write(&source, "say 5\n").expect("extensionless source should be writable");

    let built = run_in(
        &dir,
        &["build", "--target", "bytecode", "dir.with.dot/prog"],
    );
    assert!(
        built.status.success(),
        "rb build failed for a dotted directory: {}",
        stderr_of(&built)
    );
    assert!(
        nested.join("prog.rbc").exists(),
        "output must land next to the source, not in the dotted parent"
    );
    assert!(
        !dir.join("dir.with.rbc").exists(),
        "output path dropped the directory"
    );

    let dot_source = dir.join("./prog2");
    fs::write(&dot_source, "say 6\n").expect("source should be writable");
    let built = run_in(&dir, &["build", "--target", "bytecode", "./prog2"]);
    assert!(
        built.status.success(),
        "rb build failed for ./prog2: {}",
        stderr_of(&built)
    );
    assert!(
        dir.join("prog2.rbc").exists(),
        "./prog2 must produce ./prog2.rbc"
    );
    assert!(
        !dir.join(".rbc").exists(),
        "./prog2 must not produce a bare .rbc"
    );
}

#[test]
fn edge_rb_build_rejects_unsupported_target_with_valid_options() {
    let dir = scratch_dir("unsupported-target");
    let source = dir.join("hello.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("out.artifact");

    let built = run(&[
        "build",
        "--target",
        "plan9-x86_64",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "rb build accepted an unsupported target triple"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("plan9-x86_64"),
        "error must name target: {message}"
    );
    assert!(
        message.contains("bytecode"),
        "error must list bytecode: {message}"
    );
    assert!(
        message.contains(&host_triple()),
        "error must list the host triple {}: {message}",
        host_triple()
    );
    assert!(!out.exists(), "failed build must write no artifact");
}

#[test]
fn edge_rb_build_missing_source_file_names_path_and_writes_nothing() {
    let dir = scratch_dir("missing-source");
    let source = dir.join("does_not_exist.rb");
    let out = dir.join("out.rbc");

    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "rb build accepted a missing source"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("does_not_exist.rb"),
        "error must name the missing source path: {message}"
    );
    assert!(!message.trim().is_empty(), "failure must explain itself");
    assert!(!out.exists(), "failed build must write no artifact");
}

#[test]
fn edge_rb_build_conflicting_output_flags_are_refused() {
    let dir = scratch_dir("conflicting-output");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");

    for (first, second) in [
        ("-o", "--output"),
        ("--output", "-o"),
        ("-o", "-o"),
        ("--output", "--output"),
    ] {
        let a = dir.join("a.rbc");
        let b = dir.join("b.rbc");
        let built = run(&[
            "build",
            "--target",
            "bytecode",
            first,
            a.to_str().unwrap(),
            second,
            b.to_str().unwrap(),
            source.to_str().unwrap(),
        ]);
        assert!(
            !built.status.success(),
            "rb build accepted conflicting output flags ({first}, {second})"
        );
        let message = stderr_of(&built);
        assert!(
            message.to_lowercase().contains("output"),
            "error must name the conflicting output flags ({first}, {second}): {message}"
        );
        assert!(!a.exists(), "conflicting flags wrote the first output");
        assert!(!b.exists(), "conflicting flags wrote the second output");
    }

    // The inline `--output=<path>` spelling conflicts with `-o` too.
    let a = dir.join("c.rbc");
    let built = run(&[
        "build",
        "--target",
        "bytecode",
        "-o",
        a.to_str().unwrap(),
        &format!("--output={}", dir.join("d.rbc").display()),
        source.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "rb build accepted -o together with --output=<path>"
    );
    assert!(!a.exists(), "conflicting flags wrote the first output");
}

#[test]
fn edge_rb_build_missing_or_empty_target_and_source_are_refused() {
    let dir = scratch_dir("usage-errors");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");

    let missing_value = run(&["build", source.to_str().unwrap(), "--target"]);
    assert!(!missing_value.status.success());
    assert!(
        stderr_of(&missing_value).contains("bytecode"),
        "missing target value should list valid targets: {}",
        stdout_of(&missing_value)
    );

    let empty_target = run(&["build", "--target=", source.to_str().unwrap()]);
    assert!(!empty_target.status.success());
    assert!(
        stderr_of(&empty_target).contains(&host_triple()),
        "empty target should list valid targets: {}",
        stdout_of(&empty_target)
    );

    let missing_source = run(&["build", "--target", "bytecode"]);
    assert!(!missing_source.status.success());
    let message = stderr_of(&missing_source);
    assert!(
        message.to_lowercase().contains("source"),
        "missing source should be explained: {message}"
    );
    assert!(
        message.contains("default target is bytecode"),
        "missing source should state the default target instead of leaving it silent: {message}"
    );

    let help = run(&["help"]);
    assert!(help.status.success(), "rb help failed");
    assert!(
        stdout_of(&help).contains("default target: bytecode"),
        "rb help must state rb build's default target: {}",
        stdout_of(&help)
    );
}

#[cfg(unix)]
#[test]
fn edge_rb_build_over_a_restrictive_existing_output_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch_dir("preserve-output-mode");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let mode_of = |path: &Path| {
        fs::metadata(path)
            .expect("artifact metadata should be readable")
            .permissions()
            .mode()
            & 0o777
    };

    let bytecode_out = dir.join("existing.rbc");
    fs::write(&bytecode_out, b"old artifact").expect("existing output should be writable");
    fs::set_permissions(&bytecode_out, fs::Permissions::from_mode(0o600))
        .expect("a 0o600 file should be settable");
    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        bytecode_out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target bytecode failed: {}",
        stderr_of(&built)
    );
    assert_eq!(
        mode_of(&bytecode_out),
        0o600,
        "a bytecode build over a 0o600 output must not widen its permissions"
    );

    let host_out = dir.join("existing.rba");
    fs::write(&host_out, b"old artifact").expect("existing output should be writable");
    fs::set_permissions(&host_out, fs::Permissions::from_mode(0o600))
        .expect("a 0o600 file should be settable");
    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        host_out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    assert_eq!(
        mode_of(&host_out),
        0o711,
        "a host build over a 0o600 output must add only execute bits"
    );
}

#[test]
fn edge_rb_build_executable_without_root_metadata_reports_an_error() {
    let dir = scratch_dir("missing-root-metadata");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("no-root.rba");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    let bytes = fs::read(&out).expect("artifact should be readable");
    let (payload_start, metadata_start, metadata_end) = trailer_ranges(&bytes);
    let payload = &bytes[payload_start..metadata_start];
    let metadata = std::str::from_utf8(&bytes[metadata_start..metadata_end])
        .expect("trailer metadata should be utf-8");
    assert!(metadata.contains("root: "), "{metadata}");
    let mut stripped = String::new();
    for line in metadata.lines() {
        if !line.starts_with("root: ") {
            stripped.push_str(line);
            stripped.push('\n');
        }
    }
    assert!(!stripped.contains("root:"), "{stripped}");

    let mut rewritten = Vec::new();
    rewritten.extend_from_slice(&bytes[..payload_start]);
    rewritten.extend_from_slice(payload);
    rewritten.extend_from_slice(stripped.as_bytes());
    rewritten.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    rewritten.extend_from_slice(&(stripped.len() as u32).to_le_bytes());
    rewritten.extend_from_slice(b"RBLDEXE1");
    fs::write(&out, &rewritten).expect("rewritten artifact should be writable");

    let ran = run_built_executable(&out);
    assert!(
        !ran.status.success(),
        "an artifact without root metadata must exit non-zero, got {:?}",
        ran.status.code()
    );
    let message = stderr_of(&ran);
    assert!(
        message.contains("does not record the directory its program was built from"),
        "missing root metadata must be reported: {message}"
    );
    assert!(
        !stdout_of(&ran).contains("Usage"),
        "missing root metadata must not fall back to the CLI: {}",
        stdout_of(&ran)
    );
}

#[test]
fn edge_rb_build_executable_with_a_corrupted_payload_reports_an_error() {
    let dir = scratch_dir("corrupted-payload");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("bad-payload.rba");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    let mut bytes = fs::read(&out).expect("artifact should be readable");
    let (payload_start, metadata_start, metadata_end) = trailer_ranges(&bytes);
    assert!(payload_start < metadata_start, "payload must be non-empty");
    bytes[payload_start] ^= 0xff;
    assert_eq!(
        bytes.len() - 20,
        metadata_end,
        "rewriting the payload must keep the trailer intact"
    );
    assert_eq!(&bytes[bytes.len() - 8..], b"RBLDEXE1");
    fs::write(&out, &bytes).expect("corrupted artifact should be writable");

    let ran = run_built_executable(&out);
    assert!(
        !ran.status.success(),
        "an artifact with an undecodable payload must exit non-zero, got {:?}",
        ran.status.code()
    );
    let message = stderr_of(&ran);
    assert!(
        message.contains("carries bytecode it cannot decode"),
        "corrupted payload must be reported as undecodable bytecode: {message}"
    );
    assert!(
        !stdout_of(&ran).contains("Usage"),
        "corrupted payload must not fall back to the CLI: {}",
        stdout_of(&ran)
    );
}

#[test]
fn edge_rb_build_executable_with_a_corrupted_trailer_reports_an_error() {
    let dir = scratch_dir("corrupted-trailer");
    let source = dir.join("corrupt.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("corrupt.rba");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    assert_trailer(&out);

    let mut bytes = fs::read(&out).expect("artifact should be readable");
    let total = bytes.len();
    bytes[total - 12..total - 8].copy_from_slice(&u32::MAX.to_le_bytes());
    fs::write(&out, &bytes).expect("corrupted artifact should be writable");

    let ran = run_built_executable(&out);
    assert!(
        !ran.status.success(),
        "a corrupted-trailer artifact must exit non-zero, got {:?}",
        ran.status.code()
    );
    let message = stderr_of(&ran);
    assert!(
        message.contains("This Redblue executable carries metadata it cannot read"),
        "corrupted trailer must report the unreadable metadata: {message}"
    );
    assert!(
        !stdout_of(&ran).contains("Usage"),
        "corrupted trailer must not fall back to the CLI: {}",
        stdout_of(&ran)
    );
}

#[test]
fn edge_rb_build_missing_output_value_is_refused() {
    let dir = scratch_dir("missing-output-value");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");

    for tail in [vec!["-o"], vec!["--output"], vec!["--output="]] {
        let mut args = vec!["build", "--target", "bytecode", source.to_str().unwrap()];
        args.extend(tail.iter());
        let built = run(&args);
        assert!(
            !built.status.success(),
            "rb build accepted {tail:?} without an output path"
        );
        assert!(
            stderr_of(&built).to_lowercase().contains("output"),
            "error must name the missing output for {tail:?}: {}",
            stderr_of(&built)
        );
    }
}

#[test]
fn edge_rb_build_second_positional_is_refused_and_writes_nothing() {
    let dir = scratch_dir("second-positional");
    let first = dir.join("one.rb");
    let second = dir.join("two.rb");
    fs::write(&first, "say 1\n").expect("source should be writable");
    fs::write(&second, "say 2\n").expect("source should be writable");
    let out = dir.join("out.rbc");

    let built = run(&[
        "build",
        "--target",
        "bytecode",
        first.to_str().unwrap(),
        second.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "rb build accepted a second source file"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("two.rb") && message.to_lowercase().contains("second"),
        "error must name the second positional: {message}"
    );
    assert!(!out.exists(), "a refused build must write no artifact");

    let built = run(&[
        "build",
        "--target",
        "bytecode",
        "-o",
        out.to_str().unwrap(),
        first.to_str().unwrap(),
        "extra.rb",
    ]);
    assert!(
        !built.status.success(),
        "rb build accepted a trailing second positional"
    );
    assert!(!out.exists(), "a refused build must write no artifact");
}

#[test]
fn edge_rb_build_option_terminator_allows_a_source_named_like_a_flag() {
    let dir = scratch_dir("option-terminator");
    let source = dir.join("-dash.rb");
    fs::write(&source, "say 7\n").expect("source should be writable");

    let refused = run_in(
        &dir,
        &[
            "build", "--target", "bytecode", "-o", "nope.rbc", "-dash.rb",
        ],
    );
    assert!(
        !refused.status.success(),
        "a source named -dash.rb must need the -- terminator"
    );
    assert!(!dir.join("nope.rbc").exists());

    let built = run_in(
        &dir,
        &[
            "build", "--target", "bytecode", "-o", "dash.rbc", "--", "-dash.rb",
        ],
    );
    assert!(
        built.status.success(),
        "rb build -- -dash.rb failed: {}",
        stderr_of(&built)
    );
    let out = dir.join("dash.rbc");
    assert_eq!(
        fs::read(&out).expect("artifact should exist"),
        compile_source("say 7\n")
            .expect("source should compile")
            .encode()
    );
}

#[test]
fn edge_rb_build_compile_error_writes_nothing_and_conflicting_target_flags_fail() {
    let dir = scratch_dir("compile-error");
    let source = dir.join("broken.rb");
    fs::write(&source, "say \"unterminated\n").expect("source should be writable");
    let out = dir.join("broken.rbc");

    let built = run(&[
        "build",
        "--target",
        "bytecode",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(!built.status.success(), "rb build accepted invalid source");
    assert!(!out.exists(), "failed compile wrote an artifact");
    assert!(!stderr_of(&built).trim().is_empty());

    let valid = dir.join("valid.rb");
    fs::write(&valid, "say 1\n").expect("source should be writable");
    let conflicting = run(&[
        "build",
        "--target",
        "bytecode",
        "--target",
        "host",
        valid.to_str().unwrap(),
    ]);
    assert!(
        !conflicting.status.success(),
        "rb build accepted two conflicting --target flags"
    );
    assert!(
        stderr_of(&conflicting).to_lowercase().contains("target"),
        "conflict error should name target: {}",
        stderr_of(&conflicting)
    );
}

#[test]
fn edge_rb_build_host_artifact_resolves_imports_from_the_source_directory() {
    let dir = scratch_dir("host-import-root");
    let modules = dir.join("modules");
    fs::create_dir_all(&modules).expect("modules directory should be creatable");
    fs::copy(
        project_root().join("modules/MathUtils.rb"),
        modules.join("MathUtils.rb"),
    )
    .expect("the module file should be copyable");
    let source = dir.join("prog.rb");
    fs::write(&source, "import MathUtils\nsay MathUtils.circle_area(2)\n")
        .expect("source should be writable");
    let out = dir.join("prog.rba");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb build --target host failed: {}",
        stderr_of(&built)
    );
    assert_trailer(&out);

    let elsewhere = scratch_dir("host-import-elsewhere");
    let artifact = Command::new(&out)
        .current_dir(&elsewhere)
        .output()
        .expect("the built native executable should run from another directory");
    assert!(
        artifact.status.success(),
        "the artifact must resolve imports from the source directory, not its CWD: {}",
        stderr_of(&artifact)
    );
    let reference = run_in(&elsewhere, &["run", source.to_str().unwrap()]);
    assert!(
        reference.status.success(),
        "rb run failed: {}",
        stderr_of(&reference)
    );
    assert_eq!(
        stdout_of(&artifact),
        stdout_of(&reference),
        "the built artifact and rb run must produce the same output"
    );
    assert!(
        !stdout_of(&artifact).trim().is_empty(),
        "the imported module call must print a result"
    );
}

#[test]
fn edge_rb_build_post_write_failure_leaves_no_artifact_and_one_error_prefix() {
    let dir = scratch_dir("post-write-failure");
    let source = dir.join("main.rb");
    fs::write(&source, "say 1\n").expect("source should be writable");
    let out = dir.join("blocked.rba");
    fs::create_dir(&out).expect("a blocking directory should be creatable");

    let built = run(&[
        "build",
        "--target",
        "host",
        source.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a failed final rename must fail the build"
    );
    let message = stderr_of(&built);
    assert!(
        !message.contains("Error: Error:"),
        "the CLI must not duplicate the Error: prefix: {message}"
    );
    assert!(
        out.is_dir(),
        "a failed rename must leave the existing path untouched"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        message,
        format!(
            "Error: cannot write {}: Is a directory (os error 21)\n",
            out.display()
        ),
        "the exact stderr must carry one Error: prefix and the target path"
    );
    #[cfg(not(target_os = "linux"))]
    assert!(
        message.starts_with(&format!("Error: cannot write {}: ", out.display())),
        "the stderr must carry one Error: prefix and the target path: {message}"
    );

    let mut entries: Vec<String> = fs::read_dir(&dir)
        .expect("scratch directory should be readable")
        .map(|entry| {
            entry
                .expect("directory entry should be readable")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        vec!["blocked.rba".to_string(), "main.rb".to_string()],
        "a failed post-write step must clean up its temporary file"
    );
}
