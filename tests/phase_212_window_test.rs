//! Phase 212 — deterministic headless window, RGBA surface and synthetic input.
//!
//! The `window` module is the runtime half of the rbl-gui contract: a window
//! owns a deterministic RGBA8 software surface with the same row-major layout
//! the `rbos` framebuffer uses, `window.present` copies a full frame onto it,
//! and `window.poll_event` drains a bounded FIFO of input events without ever
//! blocking. Like `ffi`, the whole module is opt-in: every call is refused
//! unless `rb run` was started with `--allow-window`, and the capability check
//! runs before argument validation.
//!
//! These tests drive the real `rb` binary because the capability comes from
//! the CLI and the observable contract is what a program prints or the clean
//! error it reports. Every path lives under `target/tmp/phase212_window`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long any one child `rb` run may take before the test fails loudly.
const RUN_LIMIT: Duration = Duration::from_secs(30);

struct CliRun {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Runs `rb <args...>` and answers what it printed.
fn run_rb(args: &[&str]) -> CliRun {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .stdin(Stdio::null())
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
                panic!("rb {:?} did not finish within {:?}", args, RUN_LIMIT);
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };

    CliRun {
        success: status.success(),
        stdout: stdout_reader.join().expect("the reader should not panic"),
        stderr: stderr_reader.join().expect("the reader should not panic"),
    }
}

/// One test's private directory under `target/tmp/phase212_window`.
fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/phase212_window")
        .join(tag);
    std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// Writes `source` to `<tag>/program.rb` and answers its path.
fn program(tag: &str, source: &str) -> String {
    let file = scratch(tag).join("program.rb");
    std::fs::write(&file, source).expect("the program should be written");
    file.to_string_lossy().into_owned()
}

/// Runs `source` with `flags` ahead of the file and asserts it printed
/// `expected`.
#[track_caller]
fn says(tag: &str, flags: &[&str], source: &str, expected: &str) {
    let file = program(tag, source);
    let mut args: Vec<&str> = vec!["run"];
    args.extend_from_slice(flags);
    args.push(&file);
    let run = run_rb(&args);
    assert!(
        run.success,
        "the program failed:\n{source}\n--- stderr\n{}",
        run.stderr
    );
    assert_eq!(run.stdout, expected, "--- stderr\n{}", run.stderr);
}

/// Runs `source` with `flags` ahead of the file and asserts it was refused
/// cleanly, answering stderr so the caller can assert what it named.
#[track_caller]
fn refused(tag: &str, flags: &[&str], source: &str) -> String {
    let file = program(tag, source);
    let mut args: Vec<&str> = vec!["run"];
    args.extend_from_slice(flags);
    args.push(&file);
    let run = run_rb(&args);
    assert!(
        !run.success,
        "the program should have been refused:\n{source}\n--- stdout\n{}",
        run.stdout
    );
    assert!(
        !run.stderr.contains("panicked at") && !run.stderr.contains("thread '"),
        "the refusal must be a clean error, not a panic:\n{}",
        run.stderr
    );
    run.stderr
}

/// Asserts `source` is refused under `--allow-window` with every `needle`
/// present in the clean error, returning the message.
#[track_caller]
fn refused_allowed(tag: &str, source: &str, needles: &[&str]) -> String {
    let message = refused(tag, &["--allow-window"], source);
    for needle in needles {
        assert!(
            message.contains(needle),
            "the refusal should mention `{needle}`:\n{message}\n--- program\n{source}"
        );
    }
    message
}

// ==================================================== denied unless asked for

#[test]
fn window_without_allow_window_is_a_permission_error() {
    let message = refused("denied_backend", &[], "say window.backend()");
    assert!(
        message.contains("PermissionError"),
        "a denied window call must say it is a permission error:\n{message}"
    );
    assert!(
        message.contains("window.backend") && message.contains("--allow-window"),
        "the refusal must name the call and the flag that would grant it:\n{message}"
    );
}

#[test]
fn edge_a_denied_window_call_with_no_arguments_is_still_a_permission_error() {
    // The capability check must run before argument extraction, so even a
    // zero-argument call is denied for the missing grant rather than reported
    // as an arity or type error.
    for (tag, call) in [
        ("open", "window.open()"),
        ("close", "window.close()"),
        ("size", "window.size()"),
        ("present", "window.present()"),
        ("pixels", "window.pixels()"),
        ("fill", "window.fill()"),
        ("poll_event", "window.poll_event()"),
        ("push_event", "window.push_event()"),
        ("backend", "window.backend()"),
    ] {
        let source = format!("say {call}");
        let message = refused(&format!("denied_no_args_{tag}"), &[], &source);
        assert!(
            message.contains("PermissionError") && message.contains("--allow-window"),
            "`{source}` must be denied for the capability before argument checks:\n{message}"
        );
        assert!(
            message.contains(call),
            "the denial must name the call `{call}`:\n{message}"
        );
    }
}

#[test]
fn edge_allow_read_alone_does_not_grant_window() {
    // Any capability flag installs a sandbox; granting `read` must not grant
    // the opt-in window capability.
    let message = refused(
        "denied_read_only",
        &["--allow-read"],
        "say window.backend()",
    );
    assert!(
        message.contains("PermissionError") && message.contains("--allow-window"),
        "a window call under a read-only sandbox must be denied for window:\n{message}"
    );
}

#[test]
fn edge_a_denied_window_call_is_catchable_and_does_not_abort() {
    says(
        "denied_caught",
        &[],
        r#"set answer to "allowed"
try
    window.backend()
catch error problem
    set answer to "denied"
end
say answer"#,
        "denied\n",
    );
}

#[test]
fn edge_allow_window_takes_no_path() {
    let file = program("scoped_flag_program", "say 1");
    let run = run_rb(&["run", "--allow-window=target/tmp", &file]);
    assert!(
        !run.success,
        "`--allow-window=<path>` must be refused: stdout={}",
        run.stdout
    );
    assert!(
        run.stderr.contains("--allow-window") && run.stderr.contains("no path"),
        "the refusal must explain that --allow-window takes no path:\n{}",
        run.stderr
    );
}

#[test]
fn edge_allow_window_after_the_program_path_is_refused() {
    let file = program("late_flag_program", "say 1");
    let run = run_rb(&["run", &file, "--allow-window"]);
    assert!(
        !run.success,
        "a capability flag after the file must not be silently ignored: stdout={}",
        run.stdout
    );
    assert!(
        run.stderr.contains("--allow-window") && run.stderr.contains("before the file"),
        "the refusal must explain where the flag belongs:\n{}",
        run.stderr
    );
}

// ==================================================== the opt-in path

#[test]
fn allow_window_opens_renders_presents_and_reports_backend() {
    says(
        "happy_path",
        &["--allow-window"],
        r#"set win to window.open("Demo", 2, 1)
say window.size(win)
window.fill(win, [255, 0, 0, 255])
say window.pixels(win)
window.present(win, [0, 0, 255, 128, 1, 2, 3, 4])
say window.pixels(win)
say window.backend()
window.close(win)"#,
        "{width: 2, height: 1}\n\
         [255, 0, 0, 255, 255, 0, 0, 255]\n\
         [0, 0, 255, 128, 1, 2, 3, 4]\n\
         {backend: headless, surface: rgba8, parity: rbos-framebuffer, gpu: no}\n",
    );
}

#[test]
fn edge_present_requires_the_full_surface_and_rgba_bytes() {
    for (tag, source, needle) in [
        (
            "short",
            r#"set w to window.open("P", 2, 1)
window.present(w, [0, 0, 0, 255])"#,
            "needs 8 bytes, but the list holds 4",
        ),
        (
            "long",
            r#"set w to window.open("P", 1, 1)
window.present(w, [0, 0, 0, 255, 0])"#,
            "needs 4 bytes, but the list holds 5",
        ),
        (
            "overflow_byte",
            r#"set w to window.open("P", 1, 1)
window.present(w, [0, 0, 0, 256])"#,
            "0 to 255",
        ),
        (
            "negative_byte",
            r#"set w to window.open("P", 1, 1)
window.present(w, [0, 0, 0, -1])"#,
            "0 to 255",
        ),
        (
            "fractional_byte",
            r#"set w to window.open("P", 1, 1)
window.present(w, [0, 0, 0, 1.5])"#,
            "0 to 255",
        ),
        (
            "not_a_list",
            r#"set w to window.open("P", 1, 1)
window.present(w, "red")"#,
            "pixel list",
        ),
    ] {
        refused_allowed(
            &format!("present_{tag}"),
            source,
            &["window.present", needle],
        );
    }
}

#[test]
fn edge_fill_requires_four_rgba_bytes() {
    for (tag, source, needle) in [
        (
            "short",
            r#"set w to window.open("F", 1, 1)
window.fill(w, [1, 2, 3])"#,
            "an RGBA colour has 4 entries, but the list holds 3",
        ),
        (
            "long",
            r#"set w to window.open("F", 1, 1)
window.fill(w, [1, 2, 3, 4, 5])"#,
            "an RGBA colour has 4 entries, but the list holds 5",
        ),
        (
            "range",
            r#"set w to window.open("F", 1, 1)
window.fill(w, [0, 0, 0, 300])"#,
            "0 to 255",
        ),
        (
            "not_a_list",
            r#"set w to window.open("F", 1, 1)
window.fill(w, 255)"#,
            "RGBA colour list",
        ),
    ] {
        refused_allowed(&format!("fill_{tag}"), source, &["window.fill", needle]);
    }
}

#[test]
fn edge_open_refuses_invalid_dimensions_titles_and_surface_size() {
    let long_title = "x".repeat(257);
    let cases: Vec<(String, String, String)> = vec![
        (
            "zero_width".to_string(),
            r#"window.open("bad", 0, 1)"#.to_string(),
            "at least 1".to_string(),
        ),
        (
            "zero_height".to_string(),
            r#"window.open("bad", 1, 0)"#.to_string(),
            "at least 1".to_string(),
        ),
        (
            "over_dimension".to_string(),
            r#"window.open("bad", 4097, 1)"#.to_string(),
            "no greater than 4096".to_string(),
        ),
        (
            "fractional_dimension".to_string(),
            r#"window.open("bad", 1.5, 1)"#.to_string(),
            "whole number".to_string(),
        ),
        (
            "non_number_dimension".to_string(),
            r#"window.open("bad", "wide", 1)"#.to_string(),
            "requires a number for a width".to_string(),
        ),
        (
            "non_text_title".to_string(),
            "window.open(1, 1, 1)".to_string(),
            "requires a title as text".to_string(),
        ),
        (
            "long_title".to_string(),
            format!(r#"window.open("{long_title}", 1, 1)"#),
            "at most 256".to_string(),
        ),
        (
            "surface_limit".to_string(),
            r#"window.open("huge", 4096, 4096)"#.to_string(),
            "16777216-byte limit".to_string(),
        ),
        (
            "missing_height".to_string(),
            r#"window.open("bad", 1)"#.to_string(),
            "requires a height at argument 3".to_string(),
        ),
    ];

    for (tag, source, needle) in cases {
        refused_allowed(&format!("open_{tag}"), &source, &["window.open", &needle]);
    }
}

#[test]
fn edge_open_refuses_beyond_the_live_window_limit() {
    let message = refused_allowed(
        "window_limit",
        r#"repeat 64 times
    window.open("w", 1, 1)
end
window.open("w", 1, 1)"#,
        &["window.open", "64 live windows"],
    );
    assert!(
        message.contains("close one"),
        "the refusal should suggest closing a window:\n{message}"
    );
}

#[test]
fn edge_total_surface_budget_refuses_open_and_close_frees_it() {
    refused_allowed(
        "surface_total_open",
        r#"repeat 4 times
    window.open("big", 2048, 2048)
end
window.open("overflow", 1, 1)"#,
        &["window.open", "67108864-byte total surface limit"],
    );

    says(
        "surface_total_close_frees",
        &["--allow-window"],
        r#"set first to window.open("a", 2048, 2048)
window.open("b", 2048, 2048)
window.open("c", 2048, 2048)
window.open("d", 2048, 2048)
window.close(first)
set replacement to window.open("e", 2048, 2048)
say window.size(replacement)"#,
        "{width: 2048, height: 2048}\n",
    );
}

#[test]
fn edge_total_surface_budget_refuses_a_resize_that_overflows_and_keeps_the_surface() {
    refused_allowed(
        "surface_total_resize",
        r#"set a to window.open("a", 2048, 2048)
set b to window.open("b", 2048, 2048)
set c to window.open("c", 2048, 2048)
set d to window.open("d", 2048, 1024)
set e to window.open("e", 2048, 1024)
window.push_event(d, {kind: "resize", width: 2048, height: 2048})"#,
        &[
            "window.push_event",
            "75497472 surface bytes",
            "67108864-byte total surface limit",
        ],
    );

    says(
        "surface_total_resize_keeps_surface",
        &["--allow-window"],
        r#"set a to window.open("a", 2048, 2048)
set b to window.open("b", 2048, 2048)
set c to window.open("c", 2048, 2048)
set d to window.open("d", 2048, 1024)
set e to window.open("e", 2048, 1024)
set answer to "unexpected"
try
    window.push_event(d, {kind: "resize", width: 2048, height: 2048})
catch error problem
    set answer to "refused"
end
say answer
say window.size(d)
say window.poll_event(d)"#,
        "refused\n{width: 2048, height: 1024}\nnothing\n",
    );
}

#[test]
fn edge_window_handle_display_is_deterministic_across_runs() {
    let source = r#"set w to window.open("Demo", 1, 1)
say w
say w.token"#;
    let expected = "{kind: window, id: 0, token: <object>}\n<object>\n";
    says(
        "deterministic_handle_first",
        &["--allow-window"],
        source,
        expected,
    );
    says(
        "deterministic_handle_second",
        &["--allow-window"],
        source,
        expected,
    );
}

#[test]
fn edge_window_handles_carry_opaque_distinct_serial_tokens() {
    let source = r#"set a to window.open("First", 1, 1)
set b to window.open("Second", 1, 1)
say [a, b]
say a.token is b.token
say a.token is "window_serial:00000000000000000000000000000000""#;
    says(
        "opaque_handle_sequence",
        &["--allow-window"],
        source,
        "[{kind: window, id: 0, token: <object>}, \
         {kind: window, id: 1, token: <object>}]\n\
         no\n\
         no\n",
    );
}

#[test]
fn edge_mismatched_window_token_is_refused_by_the_library_api() {
    let previous = redblue::capability::take();
    let mut sandbox = redblue::capability::Sandbox::new();
    sandbox
        .grant("--allow-window")
        .expect("--allow-window is a capability flag");
    redblue::capability::install(sandbox);

    let result = redblue::run_source_value(
        r#"set w to window.open("Forged", 1, 1)
set fake to {kind: "window", id: 0, token: "not-the-issued-serial"}
window.size(fake)"#,
    );

    redblue::capability::restore(previous);

    let error = result.expect_err("a forged window serial must be refused");
    assert!(
        error.to_string().contains("serial does not match"),
        "the refusal should name the mismatched serial:\n{error}"
    );
}

#[test]
fn edge_derived_window_serial_is_refused_by_the_library_api() {
    let previous = redblue::capability::take();
    let mut sandbox = redblue::capability::Sandbox::new();
    sandbox
        .grant("--allow-window")
        .expect("--allow-window is a capability flag");
    redblue::capability::install(sandbox);

    let result = redblue::run_source_value(
        r#"set w to window.open("Forged", 1, 1)
set fake to {kind: "window", id: 0, token: "0000000000000000"}
window.size(fake)"#,
    );

    redblue::capability::restore(previous);

    let error = result.expect_err("a serial derived from the open counter must be refused");
    assert!(
        error.to_string().contains("serial does not match"),
        "the refusal should reject the guessed serial:\n{error}"
    );
}

#[test]
fn edge_forged_opaque_window_tokens_reject_each_malformed_shape() {
    let previous = redblue::capability::take();
    let mut sandbox = redblue::capability::Sandbox::new();
    sandbox
        .grant("--allow-window")
        .expect("--allow-window is a capability flag");
    redblue::capability::install(sandbox);
    redblue::window::reset();

    let opened = redblue::window::builtin(
        redblue::Span::new(1, 1),
        "window_open",
        &[
            redblue::Value::Text("Live".to_string()),
            redblue::Value::Number(1.0),
            redblue::Value::Number(1.0),
        ],
    )
    .expect("window.open should be callable")
    .expect("window_open is a window builtin");
    let redblue::ValueKind::Record(handle_fields) = opened.kind() else {
        panic!("window.open must answer a record handle");
    };
    let id = handle_fields
        .get("id")
        .cloned()
        .expect("a handle record carries an id");
    let token_name = match handle_fields
        .get("token")
        .expect("a handle record carries a token")
        .kind()
    {
        redblue::ValueKind::Object(token) => token.name.clone(),
        other => panic!("a handle token must be an opaque object, got {other:?}"),
    };

    let short_name = token_name[..token_name.len() - 1].to_string();
    let mut non_hex = token_name.clone();
    non_hex.pop();
    non_hex.push('G');
    let wrong_prefix = format!("window_serial{}", &token_name["window_serial:".len()..]);
    let mut extra_fields = redblue::Fields::new();
    extra_fields.insert("extra".to_string(), redblue::Value::Number(1.0));

    let forged_tokens = [
        (
            "short",
            redblue::Value::object(short_name, redblue::Fields::new()),
        ),
        (
            "non_hex",
            redblue::Value::object(non_hex, redblue::Fields::new()),
        ),
        (
            "wrong_prefix",
            redblue::Value::object(wrong_prefix, redblue::Fields::new()),
        ),
        (
            "extra_field",
            redblue::Value::object(token_name, extra_fields),
        ),
    ];

    let mut results = Vec::new();
    for (label, token) in forged_tokens {
        let mut handle = redblue::Fields::new();
        handle.insert(
            "kind".to_string(),
            redblue::Value::Text("window".to_string()),
        );
        handle.insert("id".to_string(), id.clone());
        handle.insert("token".to_string(), token);
        let result = redblue::window::builtin(
            redblue::Span::new(1, 1),
            "window_size",
            &[redblue::Value::record(handle)],
        );
        results.push((label, result));
    }

    redblue::window::reset();
    redblue::capability::restore(previous);

    for (label, result) in results {
        let error = match result {
            Err(error) => error,
            Ok(other) => panic!("the `{label}` forged token must be refused, got {other:?}"),
        };
        assert!(
            error.to_string().contains("serial does not match"),
            "the `{label}` forged token should be refused as a mismatched serial:\n{error}"
        );
    }
}

#[test]
fn edge_a_separately_constructed_object_with_the_live_serial_name_is_refused() {
    // Even if a hostile value could learn the internal serial name, the
    // registry authenticates the token by its allocation identity: a fresh
    // object spelling the exact same prefix, hex serial and empty fields is
    // still refused.
    let previous = redblue::capability::take();
    let mut sandbox = redblue::capability::Sandbox::new();
    sandbox
        .grant("--allow-window")
        .expect("--allow-window is a capability flag");
    redblue::capability::install(sandbox);
    redblue::window::reset();

    let opened = redblue::window::builtin(
        redblue::Span::new(1, 1),
        "window_open",
        &[
            redblue::Value::Text("Live".to_string()),
            redblue::Value::Number(1.0),
            redblue::Value::Number(1.0),
        ],
    )
    .expect("window.open should be callable")
    .expect("window_open is a window builtin");
    let redblue::ValueKind::Record(handle_fields) = opened.kind() else {
        panic!("window.open must answer a record handle");
    };
    let id = handle_fields
        .get("id")
        .cloned()
        .expect("a handle record carries an id");
    let token_name = match handle_fields
        .get("token")
        .expect("a handle record carries a token")
        .kind()
    {
        redblue::ValueKind::Object(token) => token.name.clone(),
        other => panic!("a handle token must be an opaque object, got {other:?}"),
    };

    let mut forged = redblue::Fields::new();
    forged.insert(
        "kind".to_string(),
        redblue::Value::Text("window".to_string()),
    );
    forged.insert("id".to_string(), id);
    forged.insert(
        "token".to_string(),
        redblue::Value::object(token_name, redblue::Fields::new()),
    );
    let result = redblue::window::builtin(
        redblue::Span::new(1, 1),
        "window_size",
        &[redblue::Value::record(forged)],
    );

    redblue::window::reset();
    redblue::capability::restore(previous);

    let error = result.expect_err("a separately allocated token object must be refused");
    assert!(
        error.to_string().contains("serial does not match"),
        "the identity check must refuse a same-name forged token:\n{error}"
    );
}

#[test]
fn edge_channel_members_refuse_a_window_token_and_never_leak_its_name() {
    for (tag, call, needle) in [
        (
            "channel_send",
            "channel.send(w.token, 1)",
            "channel.send requires a channel handle",
        ),
        (
            "channel_receive",
            "channel.receive(w.token)",
            "channel.receive requires a channel handle",
        ),
        (
            "channel_close",
            "channel.close(w.token)",
            "channel.close requires a channel handle",
        ),
        (
            "window_size",
            "window.size(w.token)",
            "requires a window handle",
        ),
    ] {
        let source =
            format!("set w to window.open(\"Boundary\", 1, 1)\nset c to channel.create()\n{call}");
        let message = refused_allowed(&format!("token_boundary_{tag}"), &source, &[needle]);
        assert!(
            !message.contains("window_serial:"),
            "`{call}` must not reveal the token's internal name:\n{message}"
        );
    }

    says(
        "token_boundary_views",
        &["--allow-window"],
        r#"set w to window.open("Boundary", 1, 1)
say type_of(w.token)
say w.token
say json.stringify(w.token)"#,
        "object\n<object>\nnull\n",
    );
}

#[test]
fn edge_pixels_refuses_surfaces_over_the_list_boundary() {
    says(
        "pixels_at_limit",
        &["--allow-window"],
        r#"set w to window.open("Limit", 256, 256)
say length(window.pixels(w))"#,
        "262144\n",
    );

    let over = refused_allowed(
        "pixels_over_limit",
        r#"set w to window.open("Over", 257, 256)
window.pixels(w)"#,
        &["window.pixels", "262144-byte limit", "257x256"],
    );
    assert!(
        over.contains("263168 bytes"),
        "the refusal should name the size that was refused:\n{over}"
    );

    refused_allowed(
        "pixels_max_surface",
        r#"set w to window.open("Max", 2048, 2048)
window.pixels(w)"#,
        &["window.pixels", "262144-byte limit", "2048x2048"],
    );
}

#[test]
fn edge_forged_closed_and_wrong_kind_window_handles_are_refused() {
    let forged = refused_allowed(
        "forged_serial",
        r#"set w to window.open("Forged", 1, 1)
set fake to {kind: "window", id: 0, token: "not-the-issued-serial"}
window.size(fake)"#,
        &["window.size", "serial does not match"],
    );
    assert!(
        forged.contains("window handle"),
        "a forged serial must be refused as a handle:\n{forged}"
    );

    let missing = refused_allowed(
        "never_issued",
        r#"set fake to {kind: "window", id: 999999, token: "0"}
window.pixels(fake)"#,
        &["window.pixels", "closed or was never issued"],
    );
    assert!(
        missing.contains("window handle"),
        "an unknown handle must be refused as a handle:\n{missing}"
    );

    let wrong_kind = refused_allowed(
        "wrong_kind",
        r#"set fake to {kind: "library", id: 0, token: "0"}
window.close(fake)"#,
        &["window.close", "window handle from window.open"],
    );
    assert!(
        wrong_kind.contains("requires a window handle"),
        "a record of another kind must be refused by kind:\n{wrong_kind}"
    );

    let closed = refused_allowed(
        "closed_reuse",
        r#"set w to window.open("Closed", 1, 1)
window.close(w)
window.poll_event(w)"#,
        &["window.poll_event", "closed or was never issued"],
    );
    assert!(
        closed.contains("window handle"),
        "a closed handle must be refused as a handle:\n{closed}"
    );

    refused_allowed(
        "double_close",
        r#"set w to window.open("Closed", 1, 1)
window.close(w)
window.close(w)"#,
        &["window.close", "closed or was never issued"],
    );

    refused_allowed(
        "not_a_record",
        r#"window.close(5)"#,
        &["window.close", "requires a window handle", "number"],
    );
}

#[test]
fn edge_push_event_validates_and_polls_in_fifo_order() {
    says(
        "event_fifo",
        &["--allow-window"],
        r#"set w to window.open("Events", 4, 4)
say window.poll_event(w)
window.push_event(w, {kind: "key_down", key: "a"})
window.push_event(w, {kind: "key_up", key: "Enter"})
window.push_event(w, {kind: "pointer_move", x: 3, y: 4})
window.push_event(w, {kind: "pointer_down", x: -2, y: 1000000, button: "left"})
window.push_event(w, {kind: "pointer_up", x: 0, y: 0, button: "right"})
say window.poll_event(w)
say window.poll_event(w)
say window.poll_event(w)
say window.poll_event(w)
say window.poll_event(w)
say window.poll_event(w)"#,
        "nothing\n\
         {kind: key_down, key: a}\n\
         {kind: key_up, key: Enter}\n\
         {kind: pointer_move, x: 3, y: 4}\n\
         {kind: pointer_down, x: -2, y: 1000000, button: left}\n\
         {kind: pointer_up, x: 0, y: 0, button: right}\n\
         nothing\n",
    );
}

#[test]
fn edge_push_event_refuses_malformed_events() {
    let long_key = "k".repeat(65);
    let long_button = "b".repeat(33);
    let cases: Vec<(String, String, String)> = vec![
        (
            "unknown_kind".to_string(),
            r#"window.push_event(w, {kind: "hover"})"#.to_string(),
            "unknown event kind 'hover'".to_string(),
        ),
        (
            "kind_not_text".to_string(),
            r#"window.push_event(w, {kind: 1})"#.to_string(),
            "`kind` field must be text".to_string(),
        ),
        (
            "missing_kind".to_string(),
            "window.push_event(w, {})".to_string(),
            "requires a text `kind` field".to_string(),
        ),
        (
            "missing_key".to_string(),
            r#"window.push_event(w, {kind: "key_down"})"#.to_string(),
            "requires a text `key` field".to_string(),
        ),
        (
            "empty_key".to_string(),
            r#"window.push_event(w, {kind: "key_down", key: ""})"#.to_string(),
            "non-empty `key`".to_string(),
        ),
        (
            "long_key".to_string(),
            format!(r#"window.push_event(w, {{kind: "key_down", key: "{long_key}"}})"#),
            "limit is 64".to_string(),
        ),
        (
            "key_not_text".to_string(),
            r#"window.push_event(w, {kind: "key_up", key: 1})"#.to_string(),
            "`key` field must be text".to_string(),
        ),
        (
            "missing_y".to_string(),
            r#"window.push_event(w, {kind: "pointer_move", x: 1})"#.to_string(),
            "requires a number field `y`".to_string(),
        ),
        (
            "coordinate_limit".to_string(),
            r#"window.push_event(w, {kind: "pointer_move", x: 1, y: 1000001})"#.to_string(),
            "whole number between -1000000 and 1000000".to_string(),
        ),
        (
            "fractional_coordinate".to_string(),
            r#"window.push_event(w, {kind: "pointer_move", x: 1.5, y: 0})"#.to_string(),
            "whole number between -1000000 and 1000000".to_string(),
        ),
        (
            "missing_button".to_string(),
            r#"window.push_event(w, {kind: "pointer_down", x: 0, y: 0})"#.to_string(),
            "requires a text `button` field".to_string(),
        ),
        (
            "empty_button".to_string(),
            r#"window.push_event(w, {kind: "pointer_down", x: 0, y: 0, button: ""})"#.to_string(),
            "non-empty `button`".to_string(),
        ),
        (
            "long_button".to_string(),
            format!(
                r#"window.push_event(w, {{kind: "pointer_up", x: 0, y: 0, button: "{long_button}"}})"#
            ),
            "limit is 32".to_string(),
        ),
        (
            "resize_zero_width".to_string(),
            r#"window.push_event(w, {kind: "resize", width: 0, height: 1})"#.to_string(),
            "resize field `width` must be at least 1".to_string(),
        ),
        (
            "resize_over_dimension".to_string(),
            r#"window.push_event(w, {kind: "resize", width: 4097, height: 1})"#.to_string(),
            "no greater than 4096".to_string(),
        ),
        (
            "resize_surface_limit".to_string(),
            r#"window.push_event(w, {kind: "resize", width: 4096, height: 4096})"#.to_string(),
            "16777216-byte limit".to_string(),
        ),
        (
            "event_not_record".to_string(),
            "window.push_event(w, 5)".to_string(),
            "requires an event record".to_string(),
        ),
    ];

    for (index, (tag, call, needle)) in cases.into_iter().enumerate() {
        let source = format!("set w to window.open(\"Malformed\", 1, 1)\n{call}");
        refused_allowed(
            &format!("event_bad_{index}_{tag}"),
            &source,
            &["window.push_event", &needle],
        );
    }
}

#[test]
fn edge_event_queue_is_bounded_and_poll_never_blocks() {
    let message = refused_allowed(
        "event_capacity",
        r#"set w to window.open("Queue", 1, 1)
repeat 1024 times
    window.push_event(w, {kind: "key_down", key: "a"})
end
window.push_event(w, {kind: "key_down", key: "a"})"#,
        &["window.push_event", "1024 events"],
    );
    assert!(
        message.contains("poll before pushing more"),
        "the queue refusal should suggest polling:\n{message}"
    );

    // Filling the queue and draining it answers `nothing` immediately rather
    // than waiting for a real input device.
    says(
        "event_capacity_drain",
        &["--allow-window"],
        r#"set w to window.open("Queue", 1, 1)
repeat 1024 times
    window.push_event(w, {kind: "key_down", key: "a"})
end
say window.poll_event(w).key
say window.poll_event(w).key
repeat 1022 times
    window.poll_event(w)
end
say window.poll_event(w)"#,
        "a\na\nnothing\n",
    );
}

#[test]
fn edge_resize_event_reallocates_and_preserves_the_top_left_pixels() {
    says(
        "resize_surface",
        &["--allow-window"],
        r#"set w to window.open("Resize", 2, 2)
window.present(w, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
window.push_event(w, {kind: "resize", width: 3, height: 1})
say window.size(w)
say window.pixels(w)
window.push_event(w, {kind: "resize", width: 1, height: 1})
say window.size(w)
say window.pixels(w)
say window.poll_event(w)
say window.poll_event(w)
say window.poll_event(w)"#,
        "{width: 3, height: 1}\n\
         [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0]\n\
         {width: 1, height: 1}\n\
         [1, 2, 3, 4]\n\
         {kind: resize, width: 3, height: 1}\n\
         {kind: resize, width: 1, height: 1}\n\
         nothing\n",
    );
}

#[test]
fn window_surface_and_events_agree_between_the_tree_walker_and_bytecode_vm() {
    let source = r#"set w to window.open("VM", 2, 1)
window.fill(w, [9, 8, 7, 6])
window.push_event(w, {kind: "key_down", key: "z"})
[window.pixels(w), window.poll_event(w), window.size(w)]"#;

    let previous = redblue::capability::take();
    let mut sandbox = redblue::capability::Sandbox::new();
    sandbox
        .grant("--allow-window")
        .expect("--allow-window is a capability flag");
    redblue::capability::install(sandbox);

    let walked = redblue::run_source_value(source);
    let chunk = redblue::bytecode::compile_source(source);
    let compiled = chunk.and_then(|chunk| {
        let mut vm = redblue::bytecode::vm::BytecodeVm::new();
        vm.run(&chunk)
    });

    redblue::capability::restore(previous);

    let walked = walked.unwrap_or_else(|error| panic!("tree walker failed: {error}"));
    let compiled = compiled.unwrap_or_else(|error| panic!("bytecode VM failed: {error}"));
    assert_eq!(
        walked, compiled,
        "walking and bytecode engines disagreed on the window result"
    );
    assert_eq!(
        format!("{walked}"),
        "[[9, 8, 7, 6, 9, 8, 7, 6], {kind: key_down, key: z}, {width: 2, height: 1}]"
    );
}
