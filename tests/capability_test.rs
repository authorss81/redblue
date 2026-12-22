//! Capability-based sandboxing for `rb run`.
//!
//! `rb run` accepts `--allow-read`, `--allow-write`, `--allow-net` and
//! `--allow-env`, the first two optionally scoped to a directory with
//! `=<path>`. With no capability flag at all the sandbox is inactive and every
//! existing program keeps the ambient authority it always had; with one, a call
//! outside what was granted fails with a catchable `Runtime` error whose message
//! begins `PermissionError:` and names the capability and the flag that would
//! grant it.
//!
//! These tests drive the real `rb` binary end to end, because the sandbox is
//! installed from the CLI flags and the behaviour under test *is* the CLI
//! contract. Every path lives under `target/tmp/` inside the checkout.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long any one child `rb` run may take before the test fails loudly
/// instead of hanging the suite.
const RUN_LIMIT: Duration = Duration::from_secs(30);

struct CliRun {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_rb(args: &[&str]) -> CliRun {
    run_rb_in(Path::new("."), args)
}

fn run_rb_in(dir: &Path, args: &[&str]) -> CliRun {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the rb binary should start");

    let mut stdout_pipe = child.stdout.take().expect("stdout should be piped");
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let mut stderr_pipe = child.stderr.take().expect("stderr should be piped");
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });

    let deadline = Instant::now() + RUN_LIMIT;
    let status = loop {
        match child.try_wait().expect("child status should be readable") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = stdout_reader
                    .join()
                    .expect("the stdout reader should not panic");
                let stderr = stderr_reader
                    .join()
                    .expect("the stderr reader should not panic");
                panic!(
                    "rb {:?} did not finish within {:?}; stderr: {stderr}; stdout: {stdout}",
                    args, RUN_LIMIT
                );
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    let stdout = stdout_reader
        .join()
        .expect("the stdout reader should not panic");
    let stderr = stderr_reader
        .join()
        .expect("the stderr reader should not panic");
    CliRun {
        success: status.success(),
        stdout,
        stderr,
    }
}

/// A unique scratch directory under `target/tmp/capability`.
fn scratch_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/capability")
        .join(format!("{tag}-{}-{serial}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// Writes `source` to `<dir>/<name>` and answers the path as text.
fn program(dir: &Path, name: &str, source: &str) -> String {
    let path = dir.join(name);
    fs::write(&path, source).expect("scratch program should be writable");
    path.to_string_lossy().into_owned()
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn rbl_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}

#[test]
fn edge_default_compatibility_mode_keeps_files_and_imports_working() {
    let dir = scratch_dir("compat");
    let out = dir.join("out.txt");
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(dir.join("modules/Fixture.rbl"), "set VALUE to 42\n")
        .expect("module should be writable");
    let source = format!(
        "import Fixture\n\
         files.write(\"{}\", \"hello\")\n\
         say files.read(\"{}\")\n\
         say VALUE\n",
        rbl_path(&out),
        rbl_path(&out)
    );
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", &file]);
    assert!(
        run.success,
        "no capability flag must keep the ambient authority: {}",
        run.stderr
    );
    assert_eq!(run.stdout, "hello\n42\n");
    assert_eq!(fs::read_to_string(&out).unwrap(), "hello");
}

#[test]
fn edge_allow_read_denies_files_write_and_names_the_capability() {
    let dir = scratch_dir("deny-write");
    let out = dir.join("forbidden.txt");
    let source = format!(
        "files.write(\"{}\", \"should not be written\")\nsay \"wrote\"\n",
        rbl_path(&out)
    );
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", "--allow-read", &file]);
    assert!(!run.success, "writing without --allow-write must fail");
    assert!(
        run.stderr.contains("PermissionError"),
        "the refusal must be a PermissionError: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("\"write\"") && run.stderr.contains("--allow-write"),
        "the refusal must name the denied capability and its flag: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("wrote"),
        "the write must not run: {}",
        run.stdout
    );
    assert!(
        !out.exists(),
        "the denied write must not have created the file"
    );
}

#[test]
fn edge_allow_write_denies_files_read() {
    let dir = scratch_dir("deny-read");
    let secret = dir.join("secret.txt");
    fs::write(&secret, "classified").expect("secret should be writable");
    let source = format!("say files.read(\"{}\")\n", rbl_path(&secret));
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", "--allow-write", &file]);
    assert!(!run.success, "reading without --allow-read must fail");
    assert!(
        run.stderr.contains("PermissionError")
            && run.stderr.contains("\"read\"")
            && run.stderr.contains("--allow-read"),
        "the refusal must name the read capability: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("classified"),
        "the secret must not be read: {}",
        run.stdout
    );
}

#[test]
fn edge_scoped_read_allows_inside_and_denies_outside() {
    let dir = scratch_dir("scoped-read");
    let inside = dir.join("inside.txt");
    let outside = dir.join("outside.txt");
    fs::write(&inside, "inside").expect("inside should be writable");
    fs::write(&outside, "outside").expect("outside should be writable");
    let scope = format!("--allow-read={}", path_text(&dir.join("allowed")));
    fs::create_dir_all(dir.join("allowed")).expect("allowed dir should be creatable");
    let inside_allowed = dir.join("allowed/inside.txt");
    fs::write(&inside_allowed, "allowed").expect("allowed file should be writable");

    let ok_source = format!("say files.read(\"{}\")\n", rbl_path(&inside_allowed));
    let ok_file = program(&dir, "ok.rb", &ok_source);
    let ok_run = run_rb(&["run", &scope, &ok_file]);
    assert!(
        ok_run.success,
        "a path inside the granted root must be readable: {}",
        ok_run.stderr
    );
    assert_eq!(ok_run.stdout, "allowed\n");

    let denied_source = format!("say files.read(\"{}\")\n", rbl_path(&outside));
    let denied_file = program(&dir, "denied.rb", &denied_source);
    let denied_run = run_rb(&["run", &scope, &denied_file]);
    assert!(
        !denied_run.success,
        "a path outside the granted root must be refused"
    );
    assert!(
        denied_run.stderr.contains("PermissionError")
            && denied_run.stderr.contains("outside the paths granted"),
        "the refusal must explain the scope: {}",
        denied_run.stderr
    );
    assert!(
        !denied_run.stdout.contains("outside"),
        "the outside file must not be read: {}",
        denied_run.stdout
    );
}

#[test]
fn edge_scoped_read_rejects_a_parent_dir_escape() {
    let dir = scratch_dir("escape");
    let allowed = dir.join("allowed");
    fs::create_dir_all(&allowed).expect("allowed dir should be creatable");
    fs::write(dir.join("secret.txt"), "leaked").expect("secret should be writable");
    let escaping = format!("{}/../secret.txt", rbl_path(&allowed));
    let source = format!("say files.read(\"{escaping}\")\n");
    let file = program(&dir, "main.rb", &source);
    let scope = format!("--allow-read={}", path_text(&allowed));
    let run = run_rb(&["run", &scope, &file]);
    assert!(
        !run.success,
        "a `..` path escaping the granted root must be refused"
    );
    assert!(
        run.stderr.contains("PermissionError") && run.stderr.contains(".."),
        "the refusal must name the escaping segment: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("leaked"),
        "the escaping read must not happen: {}",
        run.stdout
    );
}

#[test]
fn edge_allow_net_absent_denies_network_get() {
    let dir = scratch_dir("deny-net");
    // Nothing listens on this port: the test proves the sandbox refused the
    // call rather than the connection failing, by the message being a
    // PermissionError that names `net`.
    let source = "network.get(\"http://127.0.0.1:9/\")\nsay \"ok\"\n";
    let file = program(&dir, "main.rb", source);
    let run = run_rb(&["run", "--allow-read", &file]);
    assert!(
        !run.success,
        "network.get without --allow-net must fail regardless of the network"
    );
    assert!(
        run.stderr.contains("PermissionError")
            && run.stderr.contains("\"net\"")
            && run.stderr.contains("--allow-net"),
        "the refusal must name the network capability: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("ok"),
        "the program must not continue past the denied call: {}",
        run.stdout
    );
}

#[test]
fn edge_allow_net_grants_network_get() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener should bind");
    listener
        .set_nonblocking(true)
        .expect("the listener should accept without blocking");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let server = thread::spawn(move || {
        // The accept loop is non-blocking with a deadline, so the server thread
        // always ends even if the child never connects: a test must not hang
        // waiting on a loopback socket a constrained runner may refuse.
        let deadline = Instant::now() + Duration::from_secs(10);
        let accepted = loop {
            match listener.accept() {
                Ok((stream, _)) => break Some(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break None;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break None,
            }
        };
        if let Some(mut stream) = accepted {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = "{\"ok\": true}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let dir = scratch_dir("allow-net");
    let source = format!("say network.get(\"http://{address}/\")\n");
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", "--allow-net", &file]);
    let _ = server.join();
    assert!(
        run.success,
        "--allow-net must let network.get reach a loopback server: {}",
        run.stderr
    );
    assert_eq!(run.stdout, "{\"ok\": true}\n");
}

#[test]
fn edge_import_requires_the_read_capability() {
    let dir = scratch_dir("import");
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(dir.join("modules/Fixture.rbl"), "set VALUE to 7\n")
        .expect("module should be writable");
    let file = program(&dir, "main.rb", "import Fixture\nsay VALUE\n");

    let denied = run_rb(&["run", "--allow-write", &file]);
    assert!(
        !denied.success,
        "an import must need the read capability, not ambient authority"
    );
    assert!(
        denied.stderr.contains("PermissionError")
            && denied.stderr.contains("\"read\"")
            && denied.stderr.contains("--allow-read"),
        "the refusal must name the read capability: {}",
        denied.stderr
    );
    assert!(
        denied.stderr.contains("import Fixture") && denied.stderr.contains("--> "),
        "the refusal must point at the import statement: {}",
        denied.stderr
    );
    assert!(
        !denied.stdout.contains('7'),
        "the module must not be evaluated: {}",
        denied.stdout
    );

    let scope = format!("--allow-read={}", path_text(&dir));
    let allowed = run_rb(&["run", &scope, &file]);
    assert!(
        allowed.success,
        "--allow-read=<program dir> must let the import load: {}",
        allowed.stderr
    );
    assert_eq!(allowed.stdout, "7\n");
}

#[test]
fn edge_unknown_capability_flag_is_refused() {
    let dir = scratch_dir("unknown-flag");
    let file = program(&dir, "main.rb", "say \"should not run\"\n");
    let run = run_rb(&["run", "--allow-everything", &file]);
    assert!(
        !run.success,
        "an unknown capability flag must exit non-zero"
    );
    assert!(
        run.stderr.contains("--allow-read")
            && run.stderr.contains("--allow-net")
            && run.stderr.contains("--allow-env"),
        "the refusal must list the capability flags that exist: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("should not run"),
        "the program must not run under an unknown flag: {}",
        run.stdout
    );
}

#[test]
fn edge_capability_flag_after_the_file_is_refused() {
    let dir = scratch_dir("late-flag");
    let file = program(&dir, "main.rb", "say \"should not run\"\n");
    for flag in [
        "--allow-read",
        "--allow-net",
        "--allow-read=.",
        "--allow-env",
    ] {
        let run = run_rb(&["run", &file, flag]);
        assert!(
            !run.success,
            "`{flag}` after the file must be refused: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("before the file"),
            "the refusal must say where the flag belongs: {}",
            run.stderr
        );
        assert!(
            !run.stdout.contains("should not run"),
            "the file must not run with a flag after it: {}",
            run.stdout
        );
    }
}

#[test]
fn edge_profile_and_capability_flags_combine_in_either_order() {
    let dir = scratch_dir("combine");
    let data = dir.join("data.txt");
    fs::write(&data, "combined").expect("data should be writable");
    let source = format!("say files.read(\"{}\")\n", rbl_path(&data));
    let file = program(&dir, "main.rb", &source);
    let scope = format!("--allow-read={}", path_text(&dir));
    for args in [
        vec!["--allow-read", "--profile", "core"],
        vec!["--profile", "core", "--allow-read"],
        vec!["--profile=core", "--allow-read"],
    ] {
        let mut run_args = vec!["run"];
        run_args.extend(args.iter().copied());
        run_args.push(&file);
        let run = run_rb(&run_args);
        assert!(
            run.success,
            "{args:?} should run the file under the sandbox: {}",
            run.stderr
        );
        assert_eq!(run.stdout, "combined\n");
    }
    let scoped = run_rb(&["run", "--profile", "core", &scope, &file]);
    assert!(
        scoped.success,
        "a scoped flag after --profile should compose: {}",
        scoped.stderr
    );
    assert_eq!(scoped.stdout, "combined\n");
}

#[test]
fn edge_allow_env_flag_is_accepted() {
    // The language ships no builtin that reads the process environment, so
    // `--allow-env` guards nothing yet. It must still be accepted, take no
    // path, and leave a program that touches no restricted authority runnable.
    let dir = scratch_dir("env");
    let file = program(&dir, "main.rb", "say \"ran\"\n");
    let run = run_rb(&["run", "--allow-env", &file]);
    assert!(
        run.success,
        "--allow-env is a known flag and must run the program: {}",
        run.stderr
    );
    assert_eq!(run.stdout, "ran\n");

    let scoped = run_rb(&["run", "--allow-env=/tmp", &file]);
    assert!(
        !scoped.success,
        "--allow-env takes no path and must be refused with one"
    );
    assert!(
        scoped.stderr.contains("--allow-env") && scoped.stderr.contains("no path"),
        "the refusal must explain that --allow-env takes no path: {}",
        scoped.stderr
    );
}

#[test]
fn edge_allow_env_alone_denies_files() {
    // No shipped builtin reads the process environment, but `--allow-env` is
    // still a request for a sandbox: it must switch the run into
    // deny-by-default mode and refuse filesystem access, not silently keep the
    // host's ambient authority. A flag whose only effect is to turn off the
    // security is a fail-open.
    let dir = scratch_dir("env-alone");
    let out = dir.join("out.txt");
    let source = format!(
        "files.write(\"{}\", \"should not be written\")\nsay files.read(\"{}\")\n",
        rbl_path(&out),
        rbl_path(&out)
    );
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", "--allow-env", &file]);
    assert!(
        !run.success,
        "--allow-env alone must deny filesystem access: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("PermissionError")
            && run.stderr.contains("\"write\"")
            && run.stderr.contains("--allow-write"),
        "the refusal must name the write capability and its flag: {}",
        run.stderr
    );
    assert!(
        !out.exists(),
        "the denied write must not have created the file"
    );
}

#[test]
fn edge_scoped_read_refuses_logging_destination_write() {
    let dir = scratch_dir("logging-destination");
    let out = dir.join("leak.log");
    let source = format!(
        "logging.set_destination(\"{}\")\nlogging.error(\"leak\")\nsay \"after\"\n",
        rbl_path(&out)
    );
    let file = program(&dir, "main.rb", &source);
    let run = run_rb(&["run", "--allow-read", &file]);
    assert!(
        !run.success,
        "logging.set_destination naming a file without --allow-write must fail"
    );
    assert!(
        run.stderr.contains("PermissionError")
            && run.stderr.contains("\"write\"")
            && run.stderr.contains("--allow-write"),
        "the refusal must name the write capability and its flag: {}",
        run.stderr
    );
    assert!(
        !run.stdout.contains("after"),
        "the program must not continue past the denied logging destination: {}",
        run.stdout
    );
    assert!(
        !out.exists(),
        "the denied logging destination must not create the log file"
    );
}

#[cfg(unix)]
#[test]
fn edge_scoped_symlink_escape_is_refused_for_read_and_write() {
    use std::os::unix::fs::symlink;

    let dir = scratch_dir("symlink-escape");
    let allowed = dir.join("allowed");
    fs::create_dir_all(&allowed).expect("allowed dir should be creatable");
    let secret = dir.join("secret.txt");
    fs::write(&secret, "leaked").expect("secret should be writable");

    let link_dir = allowed.join("escape");
    symlink(&dir, &link_dir).expect("a directory symlink should be creatable");
    let via_dir = link_dir.join("secret.txt");
    let read_source = format!("say files.read(\"{}\")\n", rbl_path(&via_dir));
    let read_file = program(&dir, "read-main.rb", &read_source);
    let read_scope = format!("--allow-read={}", path_text(&allowed));
    let read_run = run_rb(&["run", &read_scope, &read_file]);
    assert!(
        !read_run.success,
        "reading through a symlink out of the granted root must be refused: {}",
        read_run.stderr
    );
    assert!(
        read_run.stderr.contains("PermissionError")
            && read_run.stderr.contains("outside the paths granted"),
        "the refusal must name the escaped scope: {}",
        read_run.stderr
    );
    assert!(
        !read_run.stdout.contains("leaked"),
        "the linked secret must not be read: {}",
        read_run.stdout
    );

    let link_file = allowed.join("leak.txt");
    symlink(&secret, &link_file).expect("a file symlink should be creatable");
    let via_file = format!("say files.read(\"{}\")\n", rbl_path(&link_file));
    let file_run = run_rb(&[
        "run",
        &read_scope,
        &program(&dir, "file-main.rb", &via_file),
    ]);
    assert!(
        !file_run.success,
        "reading a file symlink out of the granted root must be refused: {}",
        file_run.stderr
    );

    let dangling = allowed.join("dangling.txt");
    let escaped_out = dir.join("escaped.txt");
    symlink(&escaped_out, &dangling).expect("a dangling symlink should be creatable");
    let write_source = format!("files.write(\"{}\", \"escaped\")\n", rbl_path(&dangling));
    let write_file = program(&dir, "write-main.rb", &write_source);
    let write_scope = format!("--allow-write={}", path_text(&allowed));
    let write_run = run_rb(&["run", &write_scope, &write_file]);
    assert!(
        !write_run.success,
        "writing through a symlink out of the granted root must be refused: {}",
        write_run.stderr
    );
    assert!(
        write_run.stderr.contains("PermissionError"),
        "the denial must be a PermissionError: {}",
        write_run.stderr
    );
    assert!(
        !escaped_out.exists(),
        "the denied write must not create the linked target"
    );
}

#[test]
fn edge_archive_write_under_a_write_only_grant_never_reads_a_source_path() {
    // `zip.write` and `tar.write` take a record of entry names to *contents*,
    // not a list of source paths. A run granted only `--allow-write=<dir>`
    // must not be able to pack a host file into that directory by naming the
    // file as an archive entry: the entry stores the literal value supplied,
    // never the bytes of a file with the same name in the working directory.
    let dir = scratch_dir("archive-write-only");
    let allowed = dir.join("allowed");
    fs::create_dir_all(&allowed).expect("allowed dir should be creatable");
    let secret_text = "SECRET-HOST-VALUE";
    // An identifier-compatible name, so the Redblue record literal can name it;
    // the child runs with `dir` as its working directory, making `secret` a
    // real host file outside the granted write root.
    fs::write(dir.join("secret"), secret_text).expect("secret should be writable");
    let scope = format!("--allow-write={}", path_text(&allowed));
    for (module, extension) in [("zip", "zip"), ("tar", "tar")] {
        let archive = allowed.join(format!("packed.{extension}"));
        let source = format!(
            "{module}.write(\"{}\", {{secret: \"packed-literal\"}})\nsay \"packed\"\n",
            rbl_path(&archive)
        );
        let file = program(&dir, &format!("{module}-main.rb"), &source);
        let run = run_rb_in(&dir, &["run", &scope, &file]);
        assert!(
            run.success,
            "{module}.write under a write-only grant must succeed: {}",
            run.stderr
        );
        assert_eq!(run.stdout, "packed\n");
        let bytes = fs::read(&archive).expect("the archive should exist");
        assert!(
            bytes
                .windows("packed-literal".len())
                .any(|window| window == b"packed-literal"),
            "{module}.write must store the entry contents the program supplied"
        );
        assert!(
            !bytes
                .windows(secret_text.len())
                .any(|window| window == secret_text.as_bytes()),
            "{module}.write must not read a path named by an entry: it captured the host secret"
        );
    }
}

#[test]
fn edge_program_arguments_after_a_double_dash_pass_through_verbatim() {
    let dir = scratch_dir("double-dash");
    let source = "set args to sys.argv()\n\
                  say args[0]\n\
                  say args[1]\n\
                  say args[2]\n";
    let file = program(&dir, "main.rb", source);
    let run = run_rb(&["run", &file, "--", "--allow-read", "--profile", "core"]);
    assert!(
        run.success,
        "arguments after `--` must reach the program verbatim: {}",
        run.stderr
    );
    assert_eq!(run.stdout, "--allow-read\n--profile\ncore\n");
}

#[test]
fn edge_unknown_allow_spelling_after_the_file_reaches_the_program() {
    let dir = scratch_dir("user-allow-flag");
    let file = program(&dir, "main.rb", "say sys.argv()[0]\n");
    let run = run_rb(&["run", &file, "--allow-colour"]);
    assert!(
        run.success,
        "a program argument that is not an exact capability flag must pass through: {}",
        run.stderr
    );
    assert_eq!(run.stdout, "--allow-colour\n");
}

#[test]
fn edge_bytecode_vm_import_requires_the_read_capability() {
    let dir = scratch_dir("bytecode-import");
    fs::create_dir_all(dir.join("modules")).expect("modules dir should be creatable");
    fs::write(
        dir.join("modules/Fixture.rbl"),
        "set VALUE to 7\nsay VALUE\n",
    )
    .expect("module should be writable");
    let allowed = dir.join("allowed");
    fs::create_dir_all(&allowed).expect("allowed dir should be creatable");

    let source = "import Fixture\nsay VALUE\n";
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");

    let mut denied_sandbox = redblue::capability::Sandbox::new();
    denied_sandbox
        .grant(&format!("--allow-read={}", path_text(&allowed)))
        .expect("a scoped read grant is accepted");
    let previous = redblue::capability::take();
    redblue::capability::install(denied_sandbox);
    let mut denied_vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    denied_vm.set_echo(false);
    let denied = denied_vm.run(&chunk);
    let denied_output = denied_vm.take_output();
    redblue::capability::restore(previous);
    let refusal = denied.expect_err("the bytecode VM must deny an unreadable import");
    assert!(
        refusal.to_string().contains("PermissionError"),
        "the bytecode refusal must be a PermissionError: {refusal}"
    );
    assert!(
        !denied_output.iter().any(|line| line.contains('7')),
        "the denied module must not run: {denied_output:?}"
    );

    let mut allowed_sandbox = redblue::capability::Sandbox::new();
    allowed_sandbox
        .grant(&format!("--allow-read={}", path_text(&dir)))
        .expect("a scoped read grant is accepted");
    let previous = redblue::capability::take();
    redblue::capability::install(allowed_sandbox);
    let mut allowed_vm = redblue::bytecode::vm::BytecodeVm::new_in(&dir);
    allowed_vm.set_echo(false);
    let allowed_result = allowed_vm.run(&chunk);
    let allowed_output = allowed_vm.take_output();
    redblue::capability::restore(previous);
    allowed_result.expect("a scoped read grant must let the bytecode VM import the module");
    assert_eq!(allowed_output, vec!["7".to_string()]);
}
