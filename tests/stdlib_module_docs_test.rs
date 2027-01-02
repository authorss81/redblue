//! Every builtin `src/stdlib.rs` registers is answerable.
//!
//! The finding these tests pin: `stdlib::builtins` inserted `abs`, `sqrt`,
//! `uppercase`, `trim`, `split`, `join` and thirty more as `Value::Builtin`, and
//! **nothing ever dispatched `Value::Builtin`**. Both VMs asked
//! `runtime::builtin`, which matched only `Value::Function`, so every one of
//! those names answered `Unknown function '<name>'` — the message for a name
//! nothing implements, applied to names the language documents. `text` and
//! `math` were not in `MODULES` either, so the dotted spellings died one step
//! earlier, in the analyzer, as `Unknown variable 'text'`.
//!
//! `stdlib::builtin_function` was the code that implemented several of them and
//! it was **dead**: its only callers were tests. A unit test calling a function
//! directly is green whether or not the language can reach it, which is how a
//! whole builtin surface stayed broken while the suite passed.
//!
//! So every test here goes through a real `run`, never through
//! `builtin_function`. That is the whole point of the file.

use std::io::{Read, Write};
use std::process::Command;

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{run_source_value, Error, Value, ValueKind};

/// The environment variables that decide whether `network` talks to a proxy.
///
/// Removed from every child, for the same reason
/// `tests/stdlib_module_names_test.rs` removes them: `reqwest`'s default client
/// builder reads them, so a runner with `HTTP_PROXY` set would send the loopback
/// request somewhere else and the `network` rows below would fail on the
/// environment rather than on the language.
const PROXY_ENV: &[&str] = &[
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// Runs `source` and returns `(exit success, stdout, stderr)`.
///
/// Each run gets its own file, named for the test that asked. A single shared
/// scratch path would be a race: `cargo test` runs these in parallel, and one
/// test's program would be another's when both reach the filesystem at once —
/// which shows up as a failure in a test that did nothing wrong.
///
/// Stdin is closed rather than inherited, so the `input` row reads end-of-input
/// immediately instead of waiting on a terminal nobody is sitting at.
fn run_named(tag: &str, source: &str) -> (bool, String, String) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/p32docs");
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let file = dir.join(format!("{tag}.rb"));
    std::fs::write(&file, source).expect("the program is written");

    let mut command = Command::new(env!("CARGO_BIN_EXE_rb"));
    command
        .arg("run")
        .arg(&file)
        .stdin(std::process::Stdio::null());
    for name in PROXY_ENV {
        command.env_remove(name);
    }
    let out = command.output().expect("rb runs");

    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Runs `source` under `tag` and asserts it printed `expected`.
fn says(tag: &str, source: &str, expected: &str) {
    let (ok, stdout, stderr) = run_named(tag, source);
    assert!(ok, "the program failed:\n{source}\n--- stderr\n{stderr}");
    assert_eq!(
        stdout.trim_end(),
        expected,
        "wrong output for:\n{source}\n--- stderr\n{stderr}"
    );
}

/// Runs `source` under `tag` and asserts it was refused, mentioning `needle`.
fn refuses(tag: &str, source: &str, needle: &str) {
    let (ok, _, stderr) = run_named(tag, source);
    assert!(
        !ok,
        "the program was accepted but should have been refused:\n{source}"
    );
    assert!(
        stderr.contains(needle),
        "the refusal does not mention '{needle}':\n{source}\n--- stderr\n{stderr}"
    );
}

// ============================================================ the flat spellings

/// The nine builtins `stdlib::builtin_function` implements and no VM called.
///
/// Each of these is a documented name that answered `Unknown function`. This
/// test fails on every one of them without the dispatch wired in, and the test
/// above it in the file history — `numeric_edge_test.rs` — passes, because it
/// calls `builtin_function` directly and so never asks whether the language can
/// reach it.
#[test]
fn edge_every_flat_builtin_the_stdlib_registers_answers() {
    says("abs", "say abs(-3)", "3");
    says("floor", "say floor(1.7)", "1");
    says("ceil", "say ceil(1.2)", "2");
    says("round", "say round(1.5)", "2");
    says("sqrt", "say sqrt(9)", "3");
    says("pow", "say pow(2, 10)", "1024");
    says("uppercase", r#"say uppercase("hi")"#, "HI");
    says("lowercase", r#"say lowercase("HI")"#, "hi");
    says("trim", r#"say trim("  x  ")"#, "x");
    says("length_text", r#"say length("abcd")"#, "4");
    says("contains", r#"say contains("hello", "ell")"#, "yes");
    says("starts_with", r#"say starts_with("hello", "he")"#, "yes");
    says("ends_with", r#"say ends_with("hello", "lo")"#, "yes");
    says("replace", r#"say replace("a-b", "-", "+")"#, "a+b");
    says("is_number", "say is_number(1)", "yes");
    says("is_text", r#"say is_text("a")"#, "yes");
    says("is_list", "say is_list([1])", "yes");
    says("pop", "say pop([1, 2, 3])", "3");
    says("shift", "say shift([1, 2, 3])", "1");
    says("to_list", r#"say to_list("a b")"#, "[a, b]");
}

/// `sqrt` of a negative has no real answer, and handing back `NaN` would put a
/// value into `Value::Number` that no comparison and no display can be trusted
/// on. It is refused by name rather than silently becoming `NaN`.
/// `sqrt` of a negative has no real answer, and a program that asks for one is
/// refused **by name** rather than handed `NaN` — a `Value::Number` no
/// comparison and no display can be trusted on.
///
/// Two existing tests meet here and they are worth reading together.
/// `numeric_edge_test.rs` asserts `builtin_function("sqrt", [-1])` is
/// `Some(Value::Nothing())` — the helper's own contract — and separately that
/// `set x to sqrt(-1)` is a `RuntimeError` at the language level. Both hold,
/// because the helper answers `nothing` and the language turns that into a
/// refusal naming `sqrt`. Before this phase neither was reachable from a
/// program at all, and the second test was green because `sqrt` answered
/// `Unknown function`, which is also a `RuntimeError`.
#[test]
fn edge_sqrt_of_a_negative_is_refused_by_name() {
    refuses("sqrt_neg", "say sqrt(-1)", "sqrt");
    // The boundary at zero is still an answer, so the guard is the sign and not
    // a blanket refusal of small roots.
    says("sqrt_zero", "say sqrt(0)", "0");
    says("sqrt_pos", "say sqrt(9)", "3");
}

/// A builtin called with arguments it cannot use is refused **by name**. It is
/// not `Unknown function`, which is the message for a name nothing implements:
/// `uppercase` exists, and a program that spelled it correctly deserves to be
/// told what was wrong with the call.
#[test]
fn edge_a_builtin_refuses_bad_arguments_by_name() {
    refuses("bad_args_upper", r#"say uppercase(1)"#, "uppercase");
    refuses("bad_args_split", r#"say text.split("a", 1)"#, "split");
}

// ============================================================ the module spellings

/// `text.uppercase("hi")` died in the analyzer as `Unknown variable 'text'`,
/// because `MODULES` listed eight names and none of them was `text`. The
/// receiver is a module, so the analyzer must accept it and the function must
/// be found behind it.
#[test]
fn edge_a_module_spelling_of_a_documented_builtin_runs() {
    says("mod_upper", r#"say text.uppercase("hi")"#, "HI");
    says("mod_trim", r#"say text.trim("  x  ")"#, "x");
    says("mod_abs", "say math.abs(-3)", "3");
    says("mod_sqrt", "say math.sqrt(9)", "3");
    says("mod_json", r#"say json.parse("{}")"#, "{}");
    says("mod_csv", r#"say csv.parse("a,b")"#, "[[a, b]]");
    says(
        "mod_list_map",
        "say list.map([1, 2], to (x) x + 1)",
        "[2, 3]",
    );
}

/// `math.PI` was in SPEC.md's Properties example, where a module is asked for a
/// *member*. A module has functions and no members, so the name is not in the
/// language and the analyzer is right to refuse it — `PI` is the global.
///
/// `formats` is the same class of error and is asserted here because it is the
/// one a reader is most likely to try: SPEC.md had a whole § formats for a
/// module that never existed. It stays a refusal rather than becoming a
/// namespace that answers nothing.
#[test]
fn edge_a_module_has_functions_and_not_members() {
    says("mod_pi", "say PI", "3.141592653589793");
    refuses("mod_pi_member", "say math.PI", "math");
    refuses("mod_formats", r#"say formats.parse_json("{}")"#, "formats");
}

/// `text.split` and `text.join` are in SPEC.md and README.md and were answered
/// by nothing at all. Both directions are pinned, because a `split` that
/// returns the whole string and a `join` that returns an empty one would each
/// pass a one-sided test.
#[test]
fn edge_text_split_and_join_round_trip() {
    says("split", r#"say text.split("a,b,c", ",")"#, "[a, b, c]");
    says("join", r#"say text.join(["a", "b"], "-")"#, "a-b");
    says(
        "roundtrip",
        r#"say text.join(text.split("x|y|z", "|"), "+")"#,
        "x+y+z",
    );
}

/// A module name that is not a module must say so in the spelling the program
/// wrote. The internal encoding is `module_function`, so an error built from
/// the qualified name alone leaks `nosuchmodule_read` instead of
/// `nosuchmodule.read`.
#[test]
fn edge_an_unknown_module_function_names_the_dotted_spelling() {
    refuses(
        "unknown_module",
        r#"say nosuchmodule.read("x")"#,
        "nosuchmodule.read",
    );
}

// ============================================================ both engines agree

/// The tree-walker and the bytecode VM are two implementations of one language,
/// so a builtin that answers in one and not the other is a language that
/// changes meaning with its execution strategy.
///
/// Reachability is not enough, and this test used to be reachability and nothing
/// else: it ran six builtins and failed only if one of them refused, so `sqrt`
/// answering `1` and `text.split` answering one element instead of two both
/// passed. So the answer is read, not merely its absence: each expected line is
/// written out **literally** below, because an expectation derived from the
/// interpreter passes whatever the interpreter did.
///
/// Both engines are held to the same literal. `take_output` is how an in-process
/// caller reads what a program said — `say` also writes to the process's real
/// stdout, which a test cannot read back — and reading it is not testing the
/// test's own plumbing, it is the only channel the language has for "what did you
/// answer".
#[test]
fn edge_the_bytecode_vm_answers_the_same_builtins_the_walker_does() {
    for (source, expected) in [
        ("say abs(-3)", "3"),
        (r#"say uppercase("hi")"#, "HI"),
        (r#"say trim("  x  ")"#, "x"),
        ("say sqrt(9)", "3"),
        (r#"say text.uppercase("hi")"#, "HI"),
        (r#"say text.split("a,b", ",")"#, "[a, b]"),
    ] {
        let tokens = redblue::lexer::Lexer::tokenize(source)
            .unwrap_or_else(|error| panic!("{source} should lex: {error:?}"));
        let program = redblue::parser::parse(tokens)
            .unwrap_or_else(|error| panic!("{source} should parse: {error:?}"));
        let chunk = redblue::bytecode::compile_program(&program)
            .unwrap_or_else(|error| panic!("{source} should compile: {error:?}"));

        let mut vm = BytecodeVm::new();
        // The lines are taken, not read off stdout, so a failure report is not
        // interleaved with the program's own output.
        vm.set_echo(false);
        vm.run(&chunk).unwrap_or_else(|error| {
            panic!("the bytecode VM refused `{source}` where the walker answers it: {error:?}")
        });
        assert_eq!(
            vm.take_output(),
            vec![expected.to_string()],
            "the bytecode VM must answer `{source}` with `{expected}`, not merely not fail"
        );

        let (mut walker, outcome) = redblue::run_isolated(&program);
        outcome.unwrap_or_else(|error| {
            panic!("the walker refused `{source}` where the bytecode VM answers it: {error:?}")
        });
        assert_eq!(
            walker.take_output(),
            vec![expected.to_string()],
            "the walker must answer `{source}` with `{expected}`, not merely not fail"
        );
    }
}

/// A builtin that answers the **wrong value** fails the suite on both engines.
///
/// This is the mutation the test above exists to catch, pinned on its own: an
/// `abs` that dropped its sign, a `sqrt` that answered `1` whatever it was
/// given, an `uppercase` that answered nothing at all. Each row is one builtin,
/// one literal expected line, and the empty-string row is here because "the
/// program said nothing" and "the program said the empty string" are the same
/// `Vec` to a test that only counts lines.
#[test]
fn edge_a_builtin_that_answers_the_wrong_value_fails_on_both_engines() {
    for (source, expected) in [
        // The value, not the name: `sqrt(9)` is `3` and not `9` or `1`.
        ("say sqrt(9)", "3"),
        // A sign.
        ("say abs(-3)", "3"),
        // A list of two, not one: a `split` that did not split would answer `[a, b]`
        // and this is the row that tells it from `[a]`.
        (r#"say text.split("a,b", ",")"#, "[a, b]"),
        // A non-empty line against an empty one: `uppercase("")` answers `""`,
        // which is one empty line, and `uppercase("hi")` answers `HI`.
        (r#"say uppercase("hi")"#, "HI"),
        (r#"say uppercase("")"#, ""),
        // Whitespace removed from both ends and nothing else removed.
        (r#"say trim("  x  ")"#, "x"),
        // …including when there is none to remove, and when what is left is not
        // ASCII: a `trim` that measured bytes would eat half a CJK character.
        (r#"say trim("日本語")"#, "日本語"),
    ] {
        let tokens = redblue::lexer::Lexer::tokenize(source)
            .unwrap_or_else(|error| panic!("{source} should lex: {error:?}"));
        let program = redblue::parser::parse(tokens)
            .unwrap_or_else(|error| panic!("{source} should parse: {error:?}"));
        let chunk = redblue::bytecode::compile_program(&program)
            .unwrap_or_else(|error| panic!("{source} should compile: {error:?}"));

        let (mut walker, outcome) = redblue::run_isolated(&program);
        outcome.unwrap_or_else(|error| panic!("the walker refused `{source}`: {error:?}"));
        assert_eq!(
            walker.take_output(),
            vec![expected.to_string()],
            "the walker must answer `{source}` with `{expected}`"
        );

        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        vm.run(&chunk)
            .unwrap_or_else(|error| panic!("the bytecode VM refused `{source}`: {error:?}"));
        assert_eq!(
            vm.take_output(),
            vec![expected.to_string()],
            "the bytecode VM must answer `{source}` with `{expected}`"
        );
    }
}

/// A builtin given the wrong type is refused by **name**, on both engines, and
/// says nothing first.
///
/// The counterpart to the two tests above: a builtin that answered a wrong value
/// for the wrong type would satisfy "produced a line" and fail this, so the pair
/// together is "the right answer, or a named refusal — never anything else".
#[test]
fn edge_a_builtin_given_a_text_says_nothing_and_names_the_refusal() {
    for (source, name) in [
        ("say sqrt(\"nine\")", "sqrt"),
        ("say abs(\"three\")", "abs"),
        ("say text.split(1, \",\")", "split"),
    ] {
        let tokens = redblue::lexer::Lexer::tokenize(source)
            .unwrap_or_else(|error| panic!("{source} should lex: {error:?}"));
        let program = redblue::parser::parse(tokens)
            .unwrap_or_else(|error| panic!("{source} should parse: {error:?}"));
        let chunk = redblue::bytecode::compile_program(&program)
            .unwrap_or_else(|error| panic!("{source} should compile: {error:?}"));

        let (mut walker, walked) = redblue::run_isolated(&program);
        assert!(
            walked.is_err(),
            "`{source}` must be refused by the walker: {walked:?}"
        );
        let walker_error = walked.expect_err(&format!("`{source}` must be refused by the walker"));
        let said_by_walker = walker.take_output();
        assert!(
            said_by_walker.is_empty(),
            "`{source}` said {said_by_walker:?} before refusing"
        );

        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let vm_result = vm.run(&chunk);
        assert!(
            vm_result.is_err(),
            "`{source}` must be refused by the bytecode VM: {vm_result:?}"
        );
        let vm_error =
            vm_result.expect_err(&format!("`{source}` must be refused by the bytecode VM"));
        let said_by_vm = vm.take_output();
        assert!(
            said_by_vm.is_empty(),
            "`{source}` said {said_by_vm:?} before refusing"
        );

        // Both engines refuse it, and both name it the same way: the refusal
        // says which builtin could not answer, not merely that something could
        // not.
        assert!(
            walker_error.message().contains(name),
            "`{source}` should name `{name}` in its refusal, got: {}",
            walker_error.message()
        );
        assert!(
            walker_error.message().contains("argument"),
            "`{source}` should say its arguments were the problem, got: {}",
            walker_error.message()
        );
        assert_eq!(
            vm_error.message(),
            walker_error.message(),
            "`{source}` must be refused the same way on both engines"
        );
    }
}

/// A builtin that cannot answer is refused **by the library**, and the refusal
/// is a `Result` a caller can act on — not a wrong answer and not a panic.
///
/// The test above asks the two VMs directly. This one asks
/// [`redblue::run_source`], the entry point an embedding application calls, and
/// requires three things of a bad argument:
///
/// 1. the call comes back `Err`, so a caller can branch on it;
/// 2. the error is a runtime error and names the builtin that could not answer,
///    so a reader of the message knows which one to look at;
/// 3. nothing was printed before the refusal, on either engine — a program that
///    printed a line and *then* failed has not answered the question.
///
/// Point 3 is the reachability point of this phase in the negative direction:
/// "it did not print the answer" and "it printed a wrong answer and then
/// complained" are the same observation to a test that only counts lines.
#[test]
fn edge_a_builtin_that_cannot_answer_is_refused_by_the_library_not_answered_wrongly() {
    for (source, name) in [
        ("say sqrt(\"nine\")", "sqrt"),
        ("say abs(\"three\")", "abs"),
        ("say text.split(1, \",\")", "split"),
        ("say nosuchfunction(1)", "nosuchfunction"),
    ] {
        let result = redblue::run_source(source);
        assert!(
            result.is_err(),
            "`{source}` must be refused, not answered: {result:?}"
        );
        let error = result.expect_err(&format!("`{source}` must be refused, not answered"));
        assert!(
            matches!(error, redblue::Error::Runtime(..)),
            "`{source}` should fail at runtime, got: {error:?}"
        );
        assert!(
            error.message().contains(name),
            "`{source}` should name `{name}` in its refusal, got: {}",
            error.message()
        );

        // The same program, asked of each engine directly, so the refusal is
        // read from the run rather than from the library's plumbing.
        let tokens = redblue::lexer::Lexer::tokenize(source)
            .unwrap_or_else(|error| panic!("{source} should lex: {error:?}"));
        let program = redblue::parser::parse(tokens)
            .unwrap_or_else(|error| panic!("{source} should parse: {error:?}"));
        let chunk = redblue::bytecode::compile_program(&program)
            .unwrap_or_else(|error| panic!("{source} should compile: {error:?}"));

        let (mut walker, walked) = redblue::run_isolated(&program);
        assert!(
            walked.is_err(),
            "`{source}` must be refused by the walker: {walked:?}"
        );
        let walker_error = walked.expect_err(&format!("`{source}` must be refused by the walker"));
        assert_eq!(
            walker_error.message(),
            error.message(),
            "`{source}` must be refused the same way by the library and by the walker"
        );
        let said_by_walker = walker.take_output();
        assert!(
            said_by_walker.is_empty(),
            "`{source}` said {said_by_walker:?} before refusing"
        );

        let mut vm = BytecodeVm::new();
        vm.set_echo(false);
        let vm_result = vm.run(&chunk);
        assert!(
            vm_result.is_err(),
            "`{source}` must be refused by the bytecode VM: {vm_result:?}"
        );
        let vm_error =
            vm_result.expect_err(&format!("`{source}` must be refused by the bytecode VM"));
        assert_eq!(
            vm_error.message(),
            error.message(),
            "`{source}` must be refused the same way by the library and by the bytecode VM"
        );
        let said_by_vm = vm.take_output();
        assert!(
            said_by_vm.is_empty(),
            "`{source}` said {said_by_vm:?} before refusing"
        );
    }
}

// ============================================================ the surface itself

/// A loopback HTTP server that answers `NETWORK_BODY` to two requests, and the
/// thread answering them.
///
/// `network_get` and `network_post` are the only two builtins whose answer is not
/// a function of their arguments, so they cannot be probed with a literal. They
/// are probed with a listener on `127.0.0.1:0` — an ephemeral port on the
/// loopback interface, from which no packet leaves the machine — which makes the
/// answer a constant the test owns instead of a thing it must not check.
///
/// `accept` is non-blocking with a deadline rather than blocking, so the thread
/// ends even if no program ever arrives.
fn loopback_http() -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    listener
        .set_nonblocking(true)
        .expect("the listener accepts without blocking");
    let address = format!(
        "http://{}",
        listener.local_addr().expect("the loopback address")
    );

    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        for _ in 0..2 {
            let mut stream = None;
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((accepted, _)) => {
                        stream = Some(accepted);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(error) => panic!("the loopback listener failed: {error}"),
                }
            }
            let Some(mut stream) = stream else { break };
            stream
                .set_nonblocking(false)
                .expect("accepted stream must be blocking");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .expect("a read deadline");

            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            let head_end = loop {
                if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break raw.len(),
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            };

            let head = String::from_utf8_lossy(&raw).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let mut payload = raw[head_end.min(raw.len())..].to_vec();
            while payload.len() < length {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => payload.extend_from_slice(&chunk[..read]),
                }
            }

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{NETWORK_BODY}",
                NETWORK_BODY.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("the response can be written");
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    (address, handle)
}

/// The body the loopback server answers, and the answer those two rows are
/// pinned against.
const NETWORK_BODY: &str = r#"{"ok":true}"#;

/// A working call for **every** name `stdlib::builtins()` registers as a
/// `Value::Builtin`, with the exact output the program has to print.
///
/// This table is the answer to the question `builtins() registers a name;
/// something has to answer it`, and it replaced a walk that asked the question
/// in a way almost nothing could fail. That walk ran `say <name>()` — no
/// arguments — and accepted any error that was not `Unknown function`, throwing
/// the exit status away with `let _ = ok;`. A builtin that refuses *every*
/// argument passed: `files_read()` is `files.read requires a text path`, which
/// is neither an unknown name nor a failure, so a `files.read` with no
/// implementation at all would have gone green. Nearly every row in the old walk
/// was that row.
///
/// So each name carries a program that *uses* it, and the output it must print.
/// A name whose program is refused fails; a name whose program answers something
/// else fails; and a name that is in neither this table nor [`known_gaps`] fails
/// the coverage assertion below, so the table cannot fall behind the registry
/// the way the skip-list did.
fn answerable_builtins(address: &str) -> Vec<(String, String, String)> {
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/p32docs");
    std::fs::create_dir_all(&scratch).expect("scratch directory");
    // Forward slashes, always. The path is interpolated into Redblue source,
    // where a backslash starts an escape — so on Windows a `\t` in the path
    // became a tab and `\r` a carriage return, and `files.write` was handed a
    // filename with the separators eaten out of it. The Windows API takes `/`
    // everywhere, so this is the same path on every platform and the test does
    // not need a branch for it.
    let path = |name: &str| scratch.join(name).to_string_lossy().replace('\\', "/");

    let listing = scratch.join("path_rows_listing");
    let _ = std::fs::remove_dir_all(&listing);
    std::fs::create_dir_all(&listing).expect("listing directory");
    std::fs::write(listing.join("b.txt"), "b").expect("listing file");
    std::fs::write(listing.join("a.txt"), "a").expect("listing file");

    let rows: Vec<(&str, String, String)> = vec![
        ("abs", "say abs(-3)".into(), "3\n".into()),
        ("floor", "say floor(1.7)".into(), "1\n".into()),
        ("ceil", "say ceil(1.2)".into(), "2\n".into()),
        ("round", "say round(1.5)".into(), "2\n".into()),
        ("sqrt", "say sqrt(9)".into(), "3\n".into()),
        ("pow", "say pow(2, 10)".into(), "1024\n".into()),
        // The trigonometric and logarithmic functions answer a number or nothing
        // at all, and `nothing` is a refusal by name — so the row asks whether
        // the answer is a number rather than pinning a value that would differ
        // by machine.
        ("sin", "say is_number(sin(0))".into(), "yes\n".into()),
        ("cos", "say is_number(cos(0))".into(), "yes\n".into()),
        ("tan", "say is_number(tan(0))".into(), "yes\n".into()),
        ("log", "say is_number(log(1))".into(), "yes\n".into()),
        ("exp", "say is_number(exp(1))".into(), "yes\n".into()),
        ("mean", "say mean([1, 2, 3, 4])".into(), "2.5\n".into()),
        ("median", "say median([1, 2, 3, 4])".into(), "2.5\n".into()),
        (
            "mode",
            "say mode([3, 1, 3, 1, 2])".into(),
            "[1, 3]\n".into(),
        ),
        (
            "variance",
            "say variance([2, 4, 4, 4, 5, 5, 7, 9])".into(),
            "4\n".into(),
        ),
        (
            "standard_deviation",
            "say standard_deviation([2, 4, 4, 4, 5, 5, 7, 9])".into(),
            "2\n".into(),
        ),
        (
            "percentile",
            "say percentile([1, 2, 3, 4], 25)".into(),
            "1.75\n".into(),
        ),
        (
            "correlation",
            "say correlation([1, 2, 3], [2, 4, 6]) > 0.999".into(),
            "yes\n".into(),
        ),
        (
            "covariance",
            "say covariance([1, 2, 3], [1, 1, 1])".into(),
            "0\n".into(),
        ),
        (
            "spearman",
            "say spearman([1, 2, 3], [1, 2, 3])".into(),
            "1\n".into(),
        ),
        (
            "z_scores",
            "say z_scores([0, 2])".into(),
            "[-1, 1]\n".into(),
        ),
        (
            "linear_regression",
            "say linear_regression([1, 2, 3], [3, 5, 7]).slope".into(),
            "2\n".into(),
        ),
        (
            "decimal_from_text",
            "say decimal.from_text(\"19.99\")".into(),
            "19.99\n".into(),
        ),
        (
            "decimal_from_number",
            "say decimal.from_number(19.99)".into(),
            "19.99\n".into(),
        ),
        (
            "decimal_to_text",
            "say decimal.to_text(decimal.from_text(\"0.30\"))".into(),
            "0.3\n".into(),
        ),
        (
            "decimal_to_number",
            "say decimal.to_number(decimal.from_text(\"19.99\"))".into(),
            "19.99\n".into(),
        ),
        (
            "decimal_sum",
            "say decimal.sum([decimal.from_text(\"0.1\"), decimal.from_text(\"0.2\")])".into(),
            "0.3\n".into(),
        ),
        (
            "decimal_sub",
            "say decimal.sub(decimal.from_text(\"5.5\"), decimal.from_text(\"2.25\"))".into(),
            "3.25\n".into(),
        ),
        (
            "decimal_mul",
            "say decimal.mul(decimal.from_text(\"1.25\"), decimal.from_text(\"4\"))".into(),
            "5\n".into(),
        ),
        (
            "decimal_div",
            "say decimal.div(decimal.from_text(\"1\"), decimal.from_text(\"8\"))".into(),
            "0.125\n".into(),
        ),
        (
            "decimal_rem",
            "say decimal.rem(decimal.from_text(\"7.5\"), decimal.from_text(\"2\"))".into(),
            "1.5\n".into(),
        ),
        (
            "decimal_abs",
            "say decimal.abs(decimal.from_text(\"-19.99\"))".into(),
            "19.99\n".into(),
        ),
        (
            "decimal_neg",
            "say decimal.neg(decimal.from_text(\"19.99\"))".into(),
            "-19.99\n".into(),
        ),
        (
            "decimal_cmp",
            "say decimal.cmp(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))".into(),
            "1\n".into(),
        ),
        (
            "decimal_min",
            "say decimal.min(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))".into(),
            "2.4\n".into(),
        ),
        (
            "decimal_max",
            "say decimal.max(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))".into(),
            "2.5\n".into(),
        ),
        (
            "decimal_round",
            "say decimal.round(decimal.from_text(\"2.5\"), 0, \"half_even\")".into(),
            "2\n".into(),
        ),
        (
            "decimal_floor",
            "say decimal.floor(decimal.from_text(\"-1.5\"))".into(),
            "-2\n".into(),
        ),
        (
            "decimal_ceil",
            "say decimal.ceil(decimal.from_text(\"-1.5\"))".into(),
            "-1\n".into(),
        ),
        (
            "decimal_quantize",
            "say decimal.quantize(decimal.from_text(\"1.005\"), 2, \"half_up\")".into(),
            "1.01\n".into(),
        ),
        (
            "decimal_div_with_mode",
            "say decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"524288\"), \"up\")".into(),
            "0.000001907348632813\n".into(),
        ),
        (
            "bigint_from_text",
            "say bigint.from_text(\"9007199254740993\")".into(),
            "9007199254740993\n".into(),
        ),
        (
            "bigint_from_number",
            "say bigint.from_number(42)".into(),
            "42\n".into(),
        ),
        (
            "bigint_to_text",
            "say bigint.to_text(bigint.from_text(\"-9007199254740993\"))".into(),
            "-9007199254740993\n".into(),
        ),
        (
            "bigint_to_number",
            "say bigint.to_number(bigint.from_text(\"42\"))".into(),
            "42\n".into(),
        ),
        (
            "bigint_abs",
            "say bigint.abs(bigint.from_text(\"-42\"))".into(),
            "42\n".into(),
        ),
        (
            "matrix_zeros",
            "say matrix.sum(matrix.zeros(2, 3))".into(),
            "0\n".into(),
        ),
        (
            "matrix_ones",
            "say matrix.sum(matrix.ones(2, 3))".into(),
            "6\n".into(),
        ),
        (
            "matrix_identity",
            "say matrix.sum(matrix.identity(2))".into(),
            "2\n".into(),
        ),
        (
            "matrix_from_lists",
            "say matrix.sum(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "10\n".into(),
        ),
        (
            "matrix_to_lists",
            "say matrix.to_lists(matrix.from_lists([[1, 2]]))".into(),
            "[[1, 2]]\n".into(),
        ),
        (
            "matrix_shape",
            "say matrix.shape(matrix.zeros(2, 3))".into(),
            "[2, 3]\n".into(),
        ),
        (
            "matrix_add",
            "say matrix.sum(matrix.add(matrix.ones(2, 2), matrix.ones(2, 2)))".into(),
            "8\n".into(),
        ),
        (
            "matrix_subtract",
            "say matrix.sum(matrix.subtract(matrix.ones(2, 2), matrix.ones(2, 2)))".into(),
            "0\n".into(),
        ),
        (
            "matrix_multiply",
            "say matrix.sum(matrix.multiply(matrix.ones(2, 2), matrix.ones(2, 2)))".into(),
            "4\n".into(),
        ),
        (
            "matrix_divide",
            "say matrix.sum(matrix.divide(matrix.ones(2, 2), matrix.ones(2, 2)))".into(),
            "4\n".into(),
        ),
        (
            "matrix_scale",
            "say matrix.sum(matrix.scale(matrix.ones(2, 2), 3))".into(),
            "12\n".into(),
        ),
        (
            "matrix_matmul",
            "say matrix.sum(matrix.matmul(matrix.identity(2), matrix.ones(2, 2)))".into(),
            "4\n".into(),
        ),
        (
            "matrix_transpose",
            "say matrix.to_lists(matrix.transpose(matrix.from_lists([[1, 2], [3, 4]])))".into(),
            "[[1, 3], [2, 4]]\n".into(),
        ),
        (
            "matrix_sum",
            "say matrix.sum(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "10\n".into(),
        ),
        (
            "matrix_mean",
            "say matrix.mean(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "2.5\n".into(),
        ),
        (
            "matrix_min",
            "say matrix.min(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "1\n".into(),
        ),
        (
            "matrix_max",
            "say matrix.max(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "4\n".into(),
        ),
        (
            "matrix_at",
            "say matrix.at(matrix.from_lists([[1, 2], [3, 4]]), 1, 0)".into(),
            "3\n".into(),
        ),
        (
            "matrix_row",
            "say matrix.row(matrix.from_lists([[1, 2], [3, 4]]), 1)".into(),
            "[3, 4]\n".into(),
        ),
        (
            "matrix_column",
            "say matrix.column(matrix.from_lists([[1, 2], [3, 4]]), 1)".into(),
            "[2, 4]\n".into(),
        ),
        (
            "matrix_dot",
            "say matrix.dot([1, 2, 3], [4, 5, 6])".into(),
            "32\n".into(),
        ),
        (
            "matrix_norm",
            "say matrix.norm([3, 4])".into(),
            "5\n".into(),
        ),
        (
            "matrix_rank",
            "say matrix.rank(matrix.from_lists([[1, 2], [2, 4]]))".into(),
            "1\n".into(),
        ),
        (
            "matrix_trace",
            "say matrix.trace(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "5\n".into(),
        ),
        (
            "matrix_det",
            "say matrix.det(matrix.from_lists([[1, 2], [3, 4]]))".into(),
            "-2\n".into(),
        ),
        (
            "matrix_inv",
            "say matrix.sum(matrix.inv(matrix.identity(2)))".into(),
            "2\n".into(),
        ),
        (
            "matrix_solve",
            "say matrix.solve(matrix.from_lists([[2, 0], [0, 4]]), [2, 8])".into(),
            "[1, 2]\n".into(),
        ),
        (
            "matrix_lu",
            "set factors to matrix.lu(matrix.from_lists([[2, 1], [1, 2]]))\n\
             say matrix.sum(matrix.matmul(factors.L, factors.U))"
                .into(),
            "6\n".into(),
        ),
        (
            "matrix_qr",
            "set factors to matrix.qr(matrix.from_lists([[1, 2], [3, 4]]))\n\
             say round(matrix.sum(matrix.matmul(factors.Q, factors.R)))"
                .into(),
            "10\n".into(),
        ),
        (
            "matrix_cholesky",
            "say matrix.to_lists(matrix.cholesky(matrix.from_lists([[4, 0], [0, 9]])))"
                .into(),
            "[[2, 0], [0, 3]]\n".into(),
        ),
        (
            "matrix_svd",
            "set factors to matrix.svd(matrix.identity(2))\n\
             say matrix.sum(matrix.matmul(factors.U, matrix.matmul(factors.S, factors.Vt)))"
                .into(),
            "2\n".into(),
        ),
        (
            "matrix_eigvals",
            "say matrix.eigvals(matrix.from_lists([[2, 0], [0, 3]]))".into(),
            "[2, 3]\n".into(),
        ),
        ("uppercase", r#"say uppercase("hi")"#.into(), "HI\n".into()),
        ("lowercase", r#"say lowercase("HI")"#.into(), "hi\n".into()),
        ("trim", r#"say trim("  x  ")"#.into(), "x\n".into()),
        (
            "split",
            r#"say split("a,b", ",")"#.into(),
            "[a, b]\n".into(),
        ),
        (
            "join",
            r#"say join(["a", "b"], "-")"#.into(),
            "a-b\n".into(),
        ),
        (
            "contains",
            r#"say contains("hello", "ell")"#.into(),
            "yes\n".into(),
        ),
        (
            "starts_with",
            r#"say starts_with("hello", "he")"#.into(),
            "yes\n".into(),
        ),
        (
            "ends_with",
            r#"say ends_with("hello", "lo")"#.into(),
            "yes\n".into(),
        ),
        (
            "replace",
            r#"say replace("a-b", "-", "+")"#.into(),
            "a+b\n".into(),
        ),
        (
            "text_slice",
            r#"say text.slice("a1b22c", 1, 2)"#.into(),
            "1b\n".into(),
        ),
        (
            "text_index_of",
            r#"say text.index_of("a1b22c", "b")"#.into(),
            "2\n".into(),
        ),
        (
            "text_last_index_of",
            r#"say text.last_index_of("a1b2b", "b")"#.into(),
            "4\n".into(),
        ),
        (
            "text_count",
            r#"say text.count("banana", "a")"#.into(),
            "3\n".into(),
        ),
        (
            "text_wrap",
            r#"say text.wrap("the quick brown fox", 9)"#.into(),
            "[the quick, brown fox]\n".into(),
        ),
        (
            "text_diff",
            r#"say contains(text.diff("a\nb\n", "a\nB\n"), "+B")"#.into(),
            "yes\n".into(),
        ),
        (
            "text_dedent",
            r#"say text.dedent("    a\n    b")"#.into(),
            "a\nb\n".into(),
        ),
        (
            "text_template",
            r#"say text.template("Hi <<name>>!", {name: "Ada"})"#.into(),
            "Hi Ada!\n".into(),
        ),
        (
            "text_pad",
            r#"say text.pad("x", 3, "-")"#.into(),
            "x--\n".into(),
        ),
        (
            "text_align",
            r#"say text.align("x", 5, "right")"#.into(),
            "    x\n".into(),
        ),
        (
            "length",
            r#"say length("abcd")
say length(bytes.from_text("héllo"))"#
                .into(),
            "4\n6\n".into(),
        ),
        // `push` answers the longer list rather than mutating the one it was
        // given — Redblue's lists are copy-on-write — so the row prints the
        // answer, not the binding it was handed.
        ("push", "say push([1], 2)".into(), "[1, 2]\n".into()),
        // `append` is the one builtin that takes a *name*: it has to bind.
        (
            "append",
            "set xs to [1]\nappend(\"xs\", 2)\nsay xs".into(),
            "[1, 2]\n".into(),
        ),
        ("pop", "say pop([1, 2, 3])".into(), "3\n".into()),
        ("shift", "say shift([1, 2, 3])".into(), "1\n".into()),
        ("keys", "say keys({b: 2, a: 1})".into(), "[b, a]\n".into()),
        (
            "values",
            "say values({b: 2, a: 1})".into(),
            "[2, 1]\n".into(),
        ),
        (
            "map",
            "say map([1, 2], to (x) give back x + 1 end)".into(),
            "[2, 3]\n".into(),
        ),
        (
            "list_map",
            "say list.map([1, 2], to (x) give back x + 1 end)".into(),
            "[2, 3]\n".into(),
        ),
        (
            "filter",
            "say filter([1, 2, 3], to (x) give back x > 1 end)".into(),
            "[2, 3]\n".into(),
        ),
        (
            "reduce",
            "say reduce([1, 2, 3], to (a, b) give back a + b end, 0)".into(),
            "6\n".into(),
        ),
        ("sort", "say sort([3, 1, 2])".into(), "[1, 2, 3]\n".into()),
        (
            "reverse",
            "say reverse([1, 2, 3])".into(),
            "[3, 2, 1]\n".into(),
        ),
        (
            "chain",
            "say chain([1, 2], [3])".into(),
            "[1, 2, 3]\n".into(),
        ),
        (
            "zip",
            r#"say zip([1, 2], ["a", "b"])"#.into(),
            "[[1, a], [2, b]]\n".into(),
        ),
        (
            "enumerate",
            r#"say enumerate(["a", "b"])"#.into(),
            "[[0, a], [1, b]]\n".into(),
        ),
        (
            "product",
            r#"say product([1, 2], ["a"])"#.into(),
            "[[1, a], [2, a]]\n".into(),
        ),
        (
            "groupby",
            "say groupby([2, 1, 2, 1])".into(),
            "[{key: 2, items: [2, 2]}, {key: 1, items: [1, 1]}]\n".into(),
        ),
        ("take", "say take([1, 2, 3], 2)".into(), "[1, 2]\n".into()),
        ("skip", "say skip([1, 2, 3], 2)".into(), "[3]\n".into()),
        (
            "collections_counter",
            r#"say collections.counter(["a", "a", "b"])"#.into(),
            "{counts: [[a, 2], [b, 1]], missing: 0}\n".into(),
        ),
        (
            "collections_count",
            "set c to collections.counter([1, 1])\nsay collections.count(c, 1)".into(),
            "2\n".into(),
        ),
        (
            "collections_most_common",
            r#"set c to collections.counter(["a", "b", "a"])
say collections.most_common(c)"#
                .into(),
            "[[a, 2], [b, 1]]\n".into(),
        ),
        (
            "collections_defaultdict",
            "say collections.defaultdict(0)".into(),
            "{entries: [], factory: 0}\n".into(),
        ),
        (
            "collections_get",
            r#"say collections.get(collections.defaultdict(0), "x")"#.into(),
            "{value: 0, dict: {entries: [[x, 0]], factory: 0}}\n".into(),
        ),
        (
            "collections_put",
            r#"say collections.put(collections.defaultdict(0), "x", 1)"#.into(),
            "{entries: [[x, 1]], factory: 0}\n".into(),
        ),
        (
            "collections_deque",
            "say collections.pop_left(collections.deque([1])).value".into(),
            "1\n".into(),
        ),
        (
            "collections_push_left",
            "say collections.pop_left(collections.push_left(collections.deque([]), 1)).value"
                .into(),
            "1\n".into(),
        ),
        (
            "collections_push_right",
            "say collections.pop_right(collections.push_right(collections.deque([]), 1)).value"
                .into(),
            "1\n".into(),
        ),
        (
            "collections_pop_left",
            "say collections.pop_left(collections.deque([1])).value".into(),
            "1\n".into(),
        ),
        (
            "collections_pop_right",
            "say collections.pop_right(collections.deque([1])).value".into(),
            "1\n".into(),
        ),
        (
            "collections_namedtuple",
            r#"say collections.namedtuple(["x"], [1])"#.into(),
            "{x: 1}\n".into(),
        ),
        (
            "collections_field",
            r#"say collections.field(collections.namedtuple(["x"], [1]), "x")"#.into(),
            "1\n".into(),
        ),
        ("is_number", "say is_number(1)".into(), "yes\n".into()),
        ("is_text", r#"say is_text("a")"#.into(), "yes\n".into()),
        ("is_list", "say is_list([1])".into(), "yes\n".into()),
        ("is_record", "say is_record({a: 1})".into(), "yes\n".into()),
        ("to_text", "say to_text(1)".into(), "1\n".into()),
        ("to_number", r#"say to_number("2")"#.into(), "2\n".into()),
        ("to_list", r#"say to_list("a b")"#.into(), "[a, b]\n".into()),
        ("type_of", "say type_of(1)".into(), "number\n".into()),
        ("weak", "say type_of(weak({a: 1}))".into(), "weak\n".into()),
        (
            "upgrade",
            "set r to {a: 7}\nsay upgrade(weak(r)).a".into(),
            "7\n".into(),
        ),
        (
            "is_alive",
            "set r to {a: 1}\nsay is_alive(weak(r))".into(),
            "yes\n".into(),
        ),
        (
            "files_read",
            format!(
                r#"files.write("{}", "written")
say files.read("{}")"#,
                path("rows_read.txt"),
                path("rows_read.txt")
            ),
            "written\n".into(),
        ),
        (
            "files_write",
            format!(
                r#"files.write("{}", "a")
say files.exists("{}")"#,
                path("rows_write.txt"),
                path("rows_write.txt")
            ),
            "yes\n".into(),
        ),
        (
            "files_append",
            format!(
                r#"files.write("{}", "a")
files.append("{}", "b")
say files.read("{}")"#,
                path("rows_append.txt"),
                path("rows_append.txt"),
                path("rows_append.txt")
            ),
            "ab\n".into(),
        ),
        (
            "files_exists",
            format!(r#"say files.exists("{}")"#, path("rows_absent.txt")),
            "no\n".into(),
        ),
        (
            "files_lines",
            format!(
                r#"files.write("{}", "a\nb")
say files.lines("{}")"#,
                path("rows_lines.txt"),
                path("rows_lines.txt")
            ),
            "[a, b]\n".into(),
        ),
        (
            "files_open_lines",
            format!(
                r#"files.write("{}", "a\nb")
set handle to files.open_lines("{}")
say files.next_line(handle)
files.close(handle)"#,
                path("rows_open_lines.txt"),
                path("rows_open_lines.txt")
            ),
            "a\n".into(),
        ),
        (
            "files_next_line",
            format!(
                r#"files.write("{}", "a\nb")
set handle to files.open_lines("{}")
say files.next_line(handle)
say files.next_line(handle)
say files.next_line(handle) is nothing
files.close(handle)"#,
                path("rows_next_line.txt"),
                path("rows_next_line.txt")
            ),
            "a\nb\nyes\n".into(),
        ),
        (
            "files_close",
            format!(
                r#"files.write("{}", "a")
set handle to files.open_lines("{}")
set line to files.next_line(handle)
files.close(handle)
say line"#,
                path("rows_close.txt"),
                path("rows_close.txt")
            ),
            "a\n".into(),
        ),
        (
            "files_delete",
            format!(
                r#"files.write("{}", "a")
files.delete("{}")
say files.exists("{}")"#,
                path("rows_delete.txt"),
                path("rows_delete.txt"),
                path("rows_delete.txt")
            ),
            "no\n".into(),
        ),
        (
            "files_copy",
            format!(
                r#"files.write("{}", "a")
files.copy("{}", "{}")
say files.exists("{}")"#,
                path("rows_copy.txt"),
                path("rows_copy.txt"),
                path("rows_copy_to.txt"),
                path("rows_copy_to.txt")
            ),
            "yes\n".into(),
        ),
        (
            "files_rename",
            format!(
                r#"files.write("{}", "a")
files.rename("{}", "{}")
say files.exists("{}")"#,
                path("rows_rename.txt"),
                path("rows_rename.txt"),
                path("rows_renamed.txt"),
                path("rows_renamed.txt")
            ),
            "yes\n".into(),
        ),
        (
            "path_join",
            r#"say path.join("a", "b")"#.into(),
            format!("a{}b\n", std::path::MAIN_SEPARATOR),
        ),
        (
            "path_parent",
            r#"say path.parent("data/records.rb")"#.into(),
            "data\n".into(),
        ),
        (
            "path_filename",
            r#"say path.filename("data/records.rb")"#.into(),
            "records.rb\n".into(),
        ),
        (
            "path_stem",
            r#"say path.stem("data/records.rb")"#.into(),
            "records\n".into(),
        ),
        (
            "path_extension",
            r#"say path.extension("data/records.rb")"#.into(),
            "rb\n".into(),
        ),
        (
            "path_is_absolute",
            format!(
                r#"say path.is_absolute("{}")"#,
                path("rows_exists_probe.rb")
            ),
            "yes\n".into(),
        ),
        (
            "path_resolve",
            r#"say path.is_absolute(path.resolve("data"))"#.into(),
            "yes\n".into(),
        ),
        (
            "path_normalize",
            r#"say path.normalize("data/./records/")"#.into(),
            format!("data{}records\n", std::path::MAIN_SEPARATOR),
        ),
        (
            "path_list",
            format!(
                r#"say path.list("{}")"#,
                listing.to_string_lossy().replace('\\', "/")
            ),
            "[a.txt, b.txt]\n".into(),
        ),
        // `time.now()` is a clock: the row asks what kind of answer it is, not
        // what the clock said.
        (
            "time_now",
            "say is_record(time.now())".into(),
            "yes\n".into(),
        ),
        (
            "time_sleep",
            r#"time.sleep(0)
say "slept""#
                .into(),
            "slept\n".into(),
        ),
        (
            "time_format",
            r#"say time.format(0, "%Y")"#.into(),
            "1970\n".into(),
        ),
        (
            "time_parse",
            r#"say to_text(time.parse("2024-02-29T23:59:58Z"))"#.into(),
            "2024-02-29 23:59:58\n".into(),
        ),
        (
            "time_unix",
            r#"say time.unix("2024-01-01 00:00:00")"#.into(),
            "1704067200\n".into(),
        ),
        (
            "time_from_unix",
            "say to_text(time.from_unix(1709164800))".into(),
            "2024-02-29 00:00:00\n".into(),
        ),
        (
            "time_date",
            "say to_text(time.date(2024, 2, 29))".into(),
            "2024-02-29 00:00:00\n".into(),
        ),
        (
            "time_datetime",
            "say to_text(time.datetime(2024, 2, 29, 13, 45, 59))".into(),
            "2024-02-29 13:45:59\n".into(),
        ),
        (
            "time_duration",
            "say to_text(time.duration(90000))".into(),
            "1 day, 1 hour\n".into(),
        ),
        (
            "time_add_years",
            "say to_text(time.add_years(time.date(2024, 2, 29), 1))".into(),
            "2025-02-28 00:00:00\n".into(),
        ),
        (
            "time_add_months",
            "say to_text(time.add_months(time.date(2024, 1, 31), 1))".into(),
            "2024-02-29 00:00:00\n".into(),
        ),
        (
            "time_add_days",
            "say to_text(time.add_days(time.date(2024, 1, 31), 1))".into(),
            "2024-02-01 00:00:00\n".into(),
        ),
        (
            "time_add_hours",
            "say to_text(time.add_hours(time.date(2024, 1, 31), 24))".into(),
            "2024-02-01 00:00:00\n".into(),
        ),
        (
            "time_add_minutes",
            "say to_text(time.add_minutes(time.date(2024, 1, 31), 60))".into(),
            "2024-01-31 01:00:00\n".into(),
        ),
        (
            "time_add_seconds",
            "say to_text(time.add_seconds(time.date(2024, 1, 31), 1))".into(),
            "2024-01-31 00:00:01\n".into(),
        ),
        (
            "time_monotonic_ns",
            "say is_number(time.monotonic_ns())".into(),
            "yes\n".into(),
        ),
        (
            "time_elapsed_ms",
            "say time.elapsed_ms() >= 0".into(),
            "yes\n".into(),
        ),
        (
            "time_in_zone",
            "say to_text(time.in_zone(0, \"UTC\"))".into(),
            "1970-01-01 00:00:00\n".into(),
        ),
        (
            "time_to_zone",
            "say to_text(time.to_zone(0, \"UTC\"))".into(),
            "1970-01-01 00:00:00\n".into(),
        ),
        (
            "time_offset_seconds",
            "say time.offset_seconds(0, \"America/New_York\")".into(),
            "-18000\n".into(),
        ),
        (
            "time_is_dst",
            "say time.is_dst(0, \"America/New_York\")".into(),
            "no\n".into(),
        ),
        (
            "time_zones",
            "say length(time.zones()) is greater than 20".into(),
            "yes\n".into(),
        ),
        (
            "json_parse",
            r#"say json.parse("{}")"#.into(),
            "{}\n".into(),
        ),
        (
            "json_stringify",
            "say json.stringify(1)".into(),
            "1\n".into(),
        ),
        (
            "csv_parse",
            r#"say csv.parse("a,b")"#.into(),
            "[[a, b]]\n".into(),
        ),
        (
            "csv_stringify",
            r#"say csv.stringify([["a", "b,c"]])"#.into(),
            "a,\"b,c\"\n".into(),
        ),
        (
            "json_parse_lines",
            "say json.parse_lines(\"{\\\"a\\\": 1}\\n{\\\"b\\\": 2}\")".into(),
            "[{a: 1}, {b: 2}]\n".into(),
        ),
        (
            "json_stringify_lines",
            "say json.stringify_lines([1, 2])".into(),
            "1\n2\n".into(),
        ),
        (
            "toml_parse",
            "say toml.parse(\"name = \\\"Ada\\\"\")".into(),
            "{name: Ada}\n".into(),
        ),
        (
            "csv_open_stream",
            format!(
                r#"files.write("{}", "a,b\n")
set handle to csv.open_stream("{}")
say csv.next_row(handle)
csv.close(handle)"#,
                path("rows_csv_open_stream.csv"),
                path("rows_csv_open_stream.csv")
            ),
            "[a, b]\n".into(),
        ),
        (
            "csv_next_row",
            format!(
                r#"files.write("{}", "a,b\n")
set handle to csv.open_stream("{}")
say csv.next_row(handle)
csv.close(handle)"#,
                path("rows_csv_next_row.csv"),
                path("rows_csv_next_row.csv")
            ),
            "[a, b]\n".into(),
        ),
        (
            "csv_close",
            format!(
                r#"files.write("{}", "a,b\n")
set handle to csv.open_stream("{}")
csv.close(handle)
say "closed""#,
                path("rows_csv_close.csv"),
                path("rows_csv_close.csv")
            ),
            "closed\n".into(),
        ),
        (
            "json_open_lines",
            format!(
                r#"files.write("{}", "{{\"a\": 1}}\n")
set handle to json.open_lines("{}")
say json.next_item(handle)
json.close(handle)"#,
                path("rows_json_open_lines.jsonl"),
                path("rows_json_open_lines.jsonl")
            ),
            "{a: 1}\n".into(),
        ),
        (
            "json_next_item",
            format!(
                r#"files.write("{}", "{{\"a\": 1}}\n")
set handle to json.open_lines("{}")
say json.next_item(handle)
json.close(handle)"#,
                path("rows_json_next_item.jsonl"),
                path("rows_json_next_item.jsonl")
            ),
            "{a: 1}\n".into(),
        ),
        (
            "json_close",
            format!(
                r#"files.write("{}", "{{}}")
set handle to json.open_lines("{}")
json.close(handle)
say "closed""#,
                path("rows_json_close.jsonl"),
                path("rows_json_close.jsonl")
            ),
            "closed\n".into(),
        ),
        (
            "toml_stringify",
            r#"say toml.stringify({name: "Ada"})"#.into(),
            "name = \"Ada\"\n".into(),
        ),
        (
            "yaml_parse",
            "set doc to yaml.parse(\"a: 1\")\nsay doc.a".into(),
            "1\n".into(),
        ),
        (
            "yaml_stringify",
            "say yaml.stringify({a: 1})".into(),
            "a: 1\n".into(),
        ),
        (
            "xml_parse",
            "set node to xml.parse(\"<a>hi</a>\")\nsay node.children[0]".into(),
            "hi\n".into(),
        ),
        (
            "xml_stringify",
            r#"say xml.stringify({name: "a", attributes: {}, children: []})"#.into(),
            "<a/>\n".into(),
        ),
        (
            "tui_frame",
            r#"say tui.frame("Hi", 4, 3)"#.into(),
            "+--+\n|Hi|\n+--+\n".into(),
        ),
        (
            "tui_hsplit",
            r#"say tui.hsplit("a", "b", 0)"#.into(),
            "ab\n".into(),
        ),
        (
            "tui_vsplit",
            r#"say tui.vsplit("a", "b")"#.into(),
            "a\nb\n".into(),
        ),
        (
            "tui_gauge",
            "say tui.gauge(0.5, 4)".into(),
            "[##--] 50%\n".into(),
        ),
        (
            "tui_list",
            r#"say tui.list(["a", "b"], 0)"#.into(),
            "> a\n  b\n".into(),
        ),
        (
            "tui_select",
            r#"say tui.select(["a", "b"], 0, "down")"#.into(),
            "1\n".into(),
        ),
        (
            "tui_poll_key",
            "say tui.poll_key([])".into(),
            "nothing\n".into(),
        ),
        (
            "zip_write",
            format!(
                "zip.write(\"{}\", {{a: \"alpha\"}})\nsay \"ok\"",
                path("rows_zip_write.zip")
            ),
            "ok\n".into(),
        ),
        (
            "zip_read",
            format!(
                "zip.write(\"{}\", {{a: \"alpha\"}})\nsay zip.read(\"{}\")",
                path("rows_zip_read.zip"),
                path("rows_zip_read.zip")
            ),
            "{a: alpha}\n".into(),
        ),
        (
            "tar_write",
            format!(
                "tar.write(\"{}\", {{a: \"alpha\"}})\nsay \"ok\"",
                path("rows_tar_write.tar")
            ),
            "ok\n".into(),
        ),
        (
            "tar_read",
            format!(
                "tar.write(\"{}\", {{a: \"alpha\"}})\nsay tar.read(\"{}\")",
                path("rows_tar_read.tar"),
                path("rows_tar_read.tar")
            ),
            "{a: alpha}\n".into(),
        ),
        (
            "network_get",
            format!(r#"say network.get("{address}/greeting")"#),
            format!("{NETWORK_BODY}\n"),
        ),
        (
            "network_post",
            format!(r#"say network.post("{address}/echo", "ping")"#),
            format!("{NETWORK_BODY}\n"),
        ),
        (
            "regex_match",
            r#"say regex.match("id=42", "id=([0-9]+)").groups[1]"#.into(),
            "42\n".into(),
        ),
        (
            "regex_is_match",
            r#"say regex.is_match("id=42", "^id")"#.into(),
            "yes\n".into(),
        ),
        (
            "regex_capture",
            r#"say regex.capture("id=42", "id=([0-9]+)", 1)"#.into(),
            "42\n".into(),
        ),
        (
            "regex_replace",
            r#"say regex.replace("id=42", "id=([0-9]+)", "user-$1")"#.into(),
            "user-42\n".into(),
        ),
        (
            "regex_split",
            r#"say regex.split("a1b22c", "[0-9]+")"#.into(),
            "[a, b, c]\n".into(),
        ),
        (
            "expect",
            "expect 1 to be 1\nsay \"expected\"".into(),
            "expected\n".into(),
        ),
        (
            "assert",
            "assert 1 is 1\nsay \"asserted\"".into(),
            "asserted\n".into(),
        ),
        ("console_log", r#"console.log("hi")"#.into(), "hi\n".into()),
        (
            "console_error",
            "console.error(\"e\")\nsay \"kept\"".into(),
            "kept\n".into(),
        ),
        (
            "console_clear",
            "console.clear()".into(),
            "\u{1b}[2J\u{1b}[1H".into(),
        ),
        (
            "logging_debug",
            "logging.set_level(\"debug\")\nlogging.set_timestamps(no)\n\
             logging.set_destination(\"stdout\")\nlogging.debug(\"d\")"
                .into(),
            "[DEBUG] d\n".into(),
        ),
        (
            "logging_info",
            "logging.set_level(\"info\")\nlogging.set_timestamps(no)\n\
             logging.set_destination(\"stdout\")\nlogging.info(\"i\")"
                .into(),
            "[INFO] i\n".into(),
        ),
        (
            "logging_warn",
            "logging.set_level(\"warn\")\nlogging.set_timestamps(no)\n\
             logging.set_destination(\"stdout\")\nlogging.warn(\"w\")"
                .into(),
            "[WARN] w\n".into(),
        ),
        (
            "logging_error",
            "logging.set_level(\"error\")\nlogging.set_timestamps(no)\n\
             logging.set_destination(\"stdout\")\nlogging.error(\"e\")"
                .into(),
            "[ERROR] e\n".into(),
        ),
        (
            "logging_set_level",
            "logging.set_level(\"warn\")\nsay logging.level()".into(),
            "warn\n".into(),
        ),
        (
            "logging_level",
            "say logging.level()".into(),
            "off\n".into(),
        ),
        (
            "logging_set_timestamps",
            "logging.set_level(\"info\")\nlogging.set_destination(\"stdout\")\n\
             logging.set_timestamps(no)\nlogging.info(\"x\")"
                .into(),
            "[INFO] x\n".into(),
        ),
        (
            "logging_set_destination",
            "logging.set_level(\"info\")\nlogging.set_timestamps(no)\n\
             logging.set_destination(\"stdout\")\nlogging.info(\"x\")"
                .into(),
            "[INFO] x\n".into(),
        ),
        (
            "logging_reset",
            "logging.set_level(\"debug\")\nlogging.reset()\nsay logging.level()".into(),
            "off\n".into(),
        ),
        // Seeding first makes each draw reproducible; what is pinned is the *kind*
        // of answer, because a whole number from 1 to 6 is not a constant.
        (
            "random",
            "random_seed(42)\nsay is_number(random(1, 6))".into(),
            "yes\n".into(),
        ),
        (
            "random_seed",
            "random_seed(42)\nsay \"seeded\"".into(),
            "seeded\n".into(),
        ),
        (
            "random_number",
            "random_seed(42)\nsay is_number(random_number(0, 1))".into(),
            "yes\n".into(),
        ),
        (
            "random_choice",
            "say random_choice([1])".into(),
            "1\n".into(),
        ),
        (
            "random_shuffle",
            "say length(random_shuffle([1, 2]))".into(),
            "2\n".into(),
        ),
        (
            "bytes_from_text",
            r#"say bytes.from_text("hi")"#.into(),
            "[104, 105]\n".into(),
        ),
        (
            "bytes_write",
            format!(
                r#"bytes.write("{}", [0, 255])
say files.exists("{}")"#,
                path("rows_write.bin"),
                path("rows_write.bin")
            ),
            "yes\n".into(),
        ),
        (
            "bytes_text",
            "say bytes.text([104, 105])".into(),
            "hi\n".into(),
        ),
        (
            "bytes_create",
            "say bytes.create(2)".into(),
            "[0, 0]\n".into(),
        ),
        (
            "bytes_read_u8",
            "say bytes.read_u8([7, 255], 1)".into(),
            "255\n".into(),
        ),
        (
            "bytes_read_u16_le",
            "say bytes.read_u16_le([52, 18], 0)".into(),
            "4660\n".into(),
        ),
        (
            "bytes_read_u16_be",
            "say bytes.read_u16_be([18, 52], 0)".into(),
            "4660\n".into(),
        ),
        (
            "bytes_read_u32_le",
            "say bytes.read_u32_le([120, 86, 52, 18], 0)".into(),
            "305419896\n".into(),
        ),
        (
            "bytes_read_u32_be",
            "say bytes.read_u32_be([18, 52, 86, 120], 0)".into(),
            "305419896\n".into(),
        ),
        (
            "bytes_read_u64_le",
            "say bytes.read_u64_le([119, 102, 85, 68, 51, 34, 17, 0], 0)".into(),
            "4822678189205111\n".into(),
        ),
        (
            "bytes_read_u64_be",
            "say bytes.read_u64_be([0, 17, 34, 51, 68, 85, 102, 119], 0)".into(),
            "4822678189205111\n".into(),
        ),
        (
            "bytes_write_u8",
            "say bytes.write_u8([1, 2], 1, 255)".into(),
            "[1, 255]\n".into(),
        ),
        (
            "bytes_write_u16_le",
            "say bytes.write_u16_le([0, 0], 0, 4660)".into(),
            "[52, 18]\n".into(),
        ),
        (
            "bytes_write_u16_be",
            "say bytes.write_u16_be([0, 0], 0, 4660)".into(),
            "[18, 52]\n".into(),
        ),
        (
            "bytes_write_u32_le",
            "say bytes.write_u32_le([0, 0, 0, 0], 0, 305419896)".into(),
            "[120, 86, 52, 18]\n".into(),
        ),
        (
            "bytes_write_u32_be",
            "say bytes.write_u32_be([0, 0, 0, 0], 0, 305419896)".into(),
            "[18, 52, 86, 120]\n".into(),
        ),
        (
            "bytes_write_u64_le",
            "say bytes.write_u64_le([0, 0, 0, 0, 0, 0, 0, 0], 0, 4822678189205111)".into(),
            "[119, 102, 85, 68, 51, 34, 17, 0]\n".into(),
        ),
        (
            "bytes_write_u64_be",
            "say bytes.write_u64_be([0, 0, 0, 0, 0, 0, 0, 0], 0, 4822678189205111)".into(),
            "[0, 17, 34, 51, 68, 85, 102, 119]\n".into(),
        ),
        (
            "base64_encode",
            r#"say base64.encode(bytes.from_text("hi"))"#.into(),
            "aGk=\n".into(),
        ),
        (
            "base64_decode",
            r#"say base64.decode("aGk=")"#.into(),
            "[104, 105]\n".into(),
        ),
        (
            "hex_encode",
            r#"say hex.encode(bytes.from_text("hi"))"#.into(),
            "6869\n".into(),
        ),
        (
            "hex_decode",
            r#"say hex.decode("6869")"#.into(),
            "[104, 105]\n".into(),
        ),
        (
            "hash_sha256",
            r#"say hash.sha256("abc")"#.into(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n".into(),
        ),
        (
            "hash_sha512",
            r#"say hash.sha512("abc")"#.into(),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f\n"
                .into(),
        ),
        (
            "uuid_generate",
            "say length(uuid.generate())".into(),
            "36\n".into(),
        ),
        (
            "uuid_parse",
            r#"say uuid.parse("550E8400-E29B-41D4-A716-446655440000")"#.into(),
            "550e8400-e29b-41d4-a716-446655440000\n".into(),
        ),
        ("sys_argv", "say length(sys.argv())".into(), "0\n".into()),
        // Standard input is closed for every child `run_named` starts, so this
        // row reads end-of-input and gets the empty text. That is an answer, and
        // answering is the claim: the alternative — refusing — would be a
        // `RuntimeError` and the row would fail.
        ("input", "say length(input())".into(), "0\n".into()),
    ];

    rows.into_iter()
        .map(|(name, source, expected)| (name.to_string(), source, expected))
        .collect()
}

/// Names `builtins()` registers that no program can call today, each with a
/// program that is the shape a caller would write.
///
/// The second half is the point. A name alone in a skip-list is a permission to
/// stop checking that never expires on its own, and this one did not expire:
/// eleven of its entries — `pop`, `shift`, `is_number`, `is_text`, `is_list`,
/// `is_record`, `to_list`, `csv_parse`, `network_get`, `network_post` and
/// `list_map` — had been implemented in `src/stdlib.rs` and were still listed,
/// while `edge_every_flat_builtin_the_stdlib_registers_answers` above was
/// asserting several of them by name. Carrying the program means
/// `edge_a_known_gap_is_still_a_gap` can run it, so an entry that starts
/// answering fails here instead of sitting in a list that reads as current.
///
/// It is now empty. The last two entries, `filter` and `reduce`, were the
/// higher-order pair: they needed a walker's captured scopes, which `map` had
/// already established, and phase-077 gave them the same driver on both engines.
/// They moved into [`answerable_builtins`] with the exact programs they must
/// answer, so the surface is checked rather than excused. Keeping the function
/// and its two tests is the point: the next unimplemented builtin has a place to
/// be listed, with the program that still fails, rather than being invisible.
fn known_gaps() -> &'static [(&'static str, &'static str)] {
    &[]
}

/// `builtins()` registers a name; something has to answer it.
///
/// The names are reconciled with the registry in **both** directions before any
/// of them is run: a name in the registry that appears in neither
/// [`answerable_builtins`] nor [`known_gaps`] is a builtin nothing checks, and a
/// row for a name the registry does not hold is a test of a name that is gone.
/// That is the property the old skip-list version could not have: adding a
/// builtin to `stdlib::builtins()` without a program here fails immediately.
#[test]
fn edge_no_registered_builtin_is_unreachable_from_a_program() {
    let (address, server) = loopback_http();
    let rows = answerable_builtins(&address);

    let registry = redblue::stdlib::builtins();
    let registered: Vec<&str> = registry
        .iter()
        .filter_map(|(name, value)| match value.kind() {
            redblue::ValueKind::Builtin(_) => Some(name.as_str()),
            _ => None,
        })
        .collect();

    for (name, _) in known_gaps() {
        assert!(
            redblue::stdlib::is_builtin(name),
            "KNOWN_GAPS lists `{name}` and stdlib::is_builtin does not know it, so \
             the skip has nothing to skip: either the builtin was renamed or the \
             entry is left over from a name that is gone."
        );
    }

    for name in &registered {
        let answered = rows.iter().any(|(row, _, _)| row == name);
        let skipped = known_gaps().iter().any(|(gap, _)| gap == name);
        assert!(
            answered || skipped,
            "`{name}` is registered in stdlib::builtins and nothing checks it: it \
             is neither in answerable_builtins() nor in known_gaps(). Add a program \
             it answers — with the output it must print — or, if it is deliberately \
             unimplemented, add it to known_gaps() with the program that still fails."
        );
    }

    for (name, _, _) in &rows {
        assert!(
            registered.contains(&name.as_str()) || redblue::stdlib::is_module_only_builtin(name),
            "answerable_builtins() has a row for `{name}` and stdlib::builtins does \
             not register it, so the table is testing a name that is gone. Drop the \
             row, or register the builtin. The module-only text utilities are the \
             one exception: their dotted spelling answers, but they are deliberately \
             kept out of the flat registry."
        );
    }

    for (name, source, expected) in &rows {
        assert!(
            !expected.is_empty(),
            "the row for `{name}` pins no output, so a builtin that answers something \
             other than nothing still passes it. Every row carries the exact stdout \
             the program has to print; there is no 'no expected output' case left."
        );
        let (ok, stdout, stderr) = run_named(&format!("surface_{name}"), source);
        assert!(
            ok,
            "`{name}` is registered in stdlib::builtins and its program was refused:\n\
             {source}\n--- stderr\n{stderr}\nEither implement it, or add it to \
             known_gaps() in this file with the program that still fails."
        );
        assert_eq!(
            stdout, *expected,
            "`{name}` answered something else than the output it is pinned to:\n\
             {source}\n--- stdout\n{stdout}--- stderr\n{stderr}"
        );
    }

    server.join().expect("the loopback server thread");
}

/// An entry that is deliberately *not* a gap.
///
/// [`known_gaps`] is empty today, so [`edge_a_known_gap_is_still_a_gap`] would
/// have an empty loop and could not fail. This fixture proves the guard still
/// bites: `pop` answers `3`, so the checker must report the entry as stale.
const ANSWERABLE_GAP_FIXTURE: (&str, &str) = ("pop", "say pop([1, 2, 3])");

/// Why `(name, source)` is not a gap, or `Ok(())` when it still is.
///
/// The three ways a gap entry goes stale: its program answers, its refusal
/// does not name the call, or the name was dropped instead of implemented.
fn gap_is_still_a_gap(name: &str, source: &str) -> Result<(), String> {
    let (ok, _, stderr) = run_named(&format!("gap_{name}"), source);
    if ok {
        return Err(format!(
            "`{name}` is listed as unreachable in KNOWN_GAPS and answered:\n{source}\n\
             It is implemented, so it must come out of the list rather than go on \
             skipping a builtin that works."
        ));
    }
    if !stderr.contains(name) {
        return Err(format!(
            "the refusal does not name '{name}', so it cannot say which call was \
             wrong:\n{source}\n--- stderr\n{stderr}"
        ));
    }
    if stderr.contains("Unknown function") {
        return Err(format!(
            "`{name}` was dropped rather than implemented — nothing implements it \
             any more, and its entry in stdlib::builtins should go with it.\n\
             --- stderr\n{stderr}"
        ));
    }
    Ok(())
}

/// Every name in [`known_gaps`] is still a gap.
///
/// Without this the skip-list is a claim rather than a check: `edge_no_registered_
/// builtin_is_unreachable_from_a_program` skips whatever it names and never asks
/// again, so an entry that begins answering is invisible. This runs each entry's
/// own program and fails if it succeeds — which is the moment the entry has to
/// come out of the list and into the table above.
///
/// The eleven names that came out of this list were not found answering during
/// this phase — they had been answering for some time, and the list had simply
/// stopped asking. Because the list is now empty, the test also feeds the
/// checker [`ANSWERABLE_GAP_FIXTURE`], an entry that answers, and requires the
/// staleness report: the guard can fail, rather than passing over an empty slice.
#[test]
fn edge_a_known_gap_is_still_a_gap() {
    for (name, source) in known_gaps() {
        if let Err(reason) = gap_is_still_a_gap(name, source) {
            panic!("{reason}");
        }
    }

    let (name, source) = ANSWERABLE_GAP_FIXTURE;
    let stale = gap_is_still_a_gap(name, source)
        .expect_err("the known-gap guard must flag an entry that answers as stale");
    assert!(
        stale.contains("answered"),
        "the staleness report should say the builtin answered, it said: {stale}"
    );
}

// ============================================================ regex spelling

/// `regex` was the rank-2 gap in `SURVEY.md`: the crate was linked and no
/// program could reach it. A match is now a record, and the record is ordinary
/// data — `groups[0]` is the whole match and `groups[1]` the first capture.
#[test]
fn edge_regex_module_answers_a_match_record_and_its_captures() {
    says(
        "docs_regex_match",
        r#"say regex.match("id=42", "id=([0-9]+)").groups[1]"#,
        "42",
    );
    says(
        "docs_regex_whole_match",
        r#"say regex.match("id=42", "id=([0-9]+)").groups[0]"#,
        "id=42",
    );
    says(
        "docs_regex_start",
        r#"say regex.match("id=42", "([0-9]+)").start"#,
        "3",
    );
}

/// The documented boolean and replacement spellings, and the separators that
/// are not reserved words. `regex.is_match` is the name because `test` belongs
/// to the test grammar, and `finish` is the field because `end` closes a block.
#[test]
fn edge_regex_module_answers_is_match_replace_and_split() {
    says(
        "docs_regex_is_match",
        r#"say regex.is_match("id=42", "^id")"#,
        "yes",
    );
    says(
        "docs_regex_replace",
        r#"say regex.replace("id=42", "id=([0-9]+)", "user-$1")"#,
        "user-42",
    );
    says(
        "docs_regex_split",
        r#"say regex.split("a1b22c", "[0-9]+")"#,
        "[a, b, c]",
    );
}

/// A program that asks regex for a pattern the crate cannot compile gets a
/// refusal that names the module, not `Unknown function` and not a panic.
#[test]
fn edge_regex_module_refuses_a_bad_pattern_by_name() {
    refuses(
        "docs_regex_bad_pattern",
        r#"say regex.match("x", "(")"#,
        "regex",
    );
}

// ============================================================ phase-098 iteration helpers

/// The tree-walking engine's value for `source`.
#[track_caller]
fn tree(source: &str) -> Value {
    run_source_value(source)
        .unwrap_or_else(|error| panic!("tree-walker should run:\n{source}\n{error:?}"))
}

/// The bytecode engine's value for `source`.
#[track_caller]
fn bytecode(source: &str) -> Value {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM should run:\n{source}\n{error:?}"))
}

/// Runs `source` on both engines and asserts they answer the same text, then
/// returns the tree-walker's value.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree(source);
    let compiled = bytecode(source);
    assert_eq!(
        walked.to_string(),
        compiled.to_string(),
        "the two engines disagree about the text of:\n{source}"
    );
    // The display agrees, and so must the value as data: two functions with the
    // same name and captures display alike even when their bodies differ, so a
    // string comparison alone cannot say the engines produced the same answer.
    assert_eq!(
        walked, compiled,
        "the two engines disagree about the value of:\n{source}"
    );
    walked
}

/// Asserts `source` answers `expected` on both engines.
#[track_caller]
fn yields(source: &str, expected: &str) {
    let value = both(source);
    assert_eq!(value.to_string(), expected, "wrong answer for:\n{source}");
}

/// The failure `source` produces, asserted on both engines.
///
/// A source the compiler rejects never reaches the bytecode VM, and both engines
/// answer the same compile error, so only the tree-walker is asked. A source
/// that compiles is also run on the bytecode VM, and the two refusals must name
/// the same thing: an error path that is right in one engine and wrong (or
/// absent) in the other cannot pass.
#[track_caller]
fn fails(source: &str) -> Error {
    let walked = run_source_value(source).expect_err("source should fail");
    if let Ok(chunk) = compile_source(source) {
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should fail on the same source");
        assert_eq!(
            walked.message(),
            compiled.message(),
            "the two engines disagree about the failure of:\n{source}"
        );
    }
    walked
}

fn message(error: &Error) -> String {
    error.message().to_string()
}

#[test]
fn iteration_helpers_cover_the_empty_list() {
    yields("chain([], [])", "[]");
    yields("zip([], [])", "[]");
    yields("zip([1], [])", "[]");
    yields("zip([], [1])", "[]");
    yields("enumerate([])", "[]");
    yields("product([], [])", "[]");
    yields("product([1], [])", "[]");
    yields("groupby([])", "[]");
    yields("take([], 3)", "[]");
    yields("skip([], 3)", "[]");
}

#[test]
fn iteration_helpers_cover_singletons_and_many_elements() {
    yields("chain([1], [2])", "[1, 2]");
    yields("zip([1], [2])", "[[1, 2]]");
    yields("enumerate([9])", "[[0, 9]]");
    yields("product([1], [2])", "[[1, 2]]");
    yields("groupby([7])", "[{key: 7, items: [7]}]");
    yields("take([7], 1)", "[7]");
    yields("skip([7], 0)", "[7]");

    yields("chain([1, 2], [3, 4])", "[1, 2, 3, 4]");
    yields("zip([1, 2, 3], [4, 5, 6])", "[[1, 4], [2, 5], [3, 6]]");
    yields("enumerate([\"a\", \"b\"])", "[[0, a], [1, b]]");
    yields(
        "product([1, 2], [3, 4])",
        "[[1, 3], [1, 4], [2, 3], [2, 4]]",
    );
    yields("take([1, 2, 3], 2)", "[1, 2]");
    yields("skip([1, 2, 3], 1)", "[2, 3]");
}

#[test]
fn edge_zip_stops_at_the_shorter_input() {
    yields("zip([1, 2, 3], [\"a\"])", "[[1, a]]");
    yields("zip([1], [\"a\", \"b\", \"c\"])", "[[1, a]]");
    // The rule is not padding with a missing value, so the answer is exactly
    // as long as the shorter side and no longer.
    assert_eq!(
        tree("length(zip([1, 2, 3, 4], [\"a\", \"b\"]))").to_string(),
        "2"
    );
}

#[test]
fn edge_groupby_keeps_first_appearance_order_and_groups_by_equality() {
    // 2 appears first, so its group is first even though 1 is smaller. The
    // two lists equal to ["a"] share a group instead of making separate ones.
    yields(
        "groupby([2, 1, 2, 1, 3])",
        "[{key: 2, items: [2, 2]}, {key: 1, items: [1, 1]}, {key: 3, items: [3]}]",
    );
    yields(
        "groupby([[\"a\"], [\"b\"], [\"a\"]])",
        "[{key: [a], items: [[a], [a]]}, {key: [b], items: [[b]]}]",
    );
}

#[test]
fn edge_take_and_skip_clamp_at_both_ends() {
    yields("take([1, 2, 3], 0)", "[]");
    yields("take([1, 2, 3], -2)", "[]");
    yields("take([1, 2, 3], 99)", "[1, 2, 3]");
    yields("skip([1, 2, 3], 0)", "[1, 2, 3]");
    yields("skip([1, 2, 3], -2)", "[1, 2, 3]");
    yields("skip([1, 2, 3], 99)", "[]");
}

/// A count is a number of whole items. A positive fraction has no meaning, so
/// it is refused rather than silently truncated: `take(xs, 1.9)` used to answer
/// one item, which makes the caller's arithmetic disappear without a word. A
/// negative count is still the empty/whole-list clamp, fraction or not.
#[test]
fn edge_take_and_skip_refuse_a_fractional_count() {
    for (source, name) in [
        ("take([1, 2, 3], 1.5)", "take"),
        ("skip([1, 2, 3], 2.5)", "skip"),
    ] {
        let walked = message(&fails(source));
        assert!(
            walked.contains(name) && walked.contains("whole number"),
            "the tree-walker should refuse `{source}` as a whole number, it said: {walked}"
        );

        let chunk = compile_source(source).expect("the failing program should compile");
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should refuse a fractional count");
        assert!(
            compiled.message().contains(name) && compiled.message().contains("whole number"),
            "the bytecode VM should refuse `{source}` as a whole number, it said: {}",
            compiled.message()
        );
    }

    // The negative clamp still wins over the whole-number rule, so the two
    // edges stay separate rather than one swallowing the other.
    yields("take([1, 2, 3], -1.5)", "[]");
    yields("skip([1, 2, 3], -1.5)", "[1, 2, 3]");
}

/// The helpers move values without inspecting them, so text of any script has
/// to survive unchanged. A byte-length or grapheme rewrite anywhere on the path
/// would mangle an emoji, a CJK word, an RTL word or a combining mark.
#[test]
fn edge_iteration_helpers_preserve_unicode_items() {
    yields("chain([\"日\", \"é\"], [\"🙂\"])", "[日, é, 🙂]");
    yields("zip([\"日\"], [\"é\"])", "[[日, é]]");
    yields("enumerate([\"🙂\", \"שלום\"])", "[[0, 🙂], [1, שלום]]");
    yields("product([\"é\"], [\"🙂\"])", "[[é, 🙂]]");
    yields(
        "groupby([\"日\", \"é\", \"日\"])",
        "[{key: 日, items: [日, 日]}, {key: é, items: [é]}]",
    );
    yields("take([\"日\", \"é\"], 1)", "[日]");
    yields("skip([\"日\", \"é\"], 1)", "[é]");
    yields("chain([], [\"e\u{301}\"])", "[e\u{301}]");
}

/// A key is compared with Redblue equality, so two records with the same fields
/// and values share a group even when they were built separately, while a
/// record with a different or missing field stays its own group.
#[test]
fn edge_groupby_groups_equal_records_and_keeps_missing_fields_distinct() {
    yields(
        "groupby([{a: 1}, {a: 2}, {a: 1}])",
        "[{key: {a: 1}, items: [{a: 1}, {a: 1}]}, {key: {a: 2}, items: [{a: 2}]}]",
    );
    yields(
        "groupby([{a: 1}, {b: 1}, {}])",
        "[{key: {a: 1}, items: [{a: 1}]}, {key: {b: 1}, items: [{b: 1}]}, \
         {key: {}, items: [{}]}]",
    );
}

/// A builtin is one step, so the step budget cannot bound a list whose length
/// is the product of its inputs. Two lists of 1,001 items are each well inside
/// the loop cap, but their product is past the materialised-output limit; both
/// engines must refuse it on the resource-limit channel rather than reserve
/// the whole product or abort.
#[test]
fn edge_product_refuses_a_product_past_the_materialised_limit() {
    let source = r#"
set xs to []
repeat 1001 times
    set xs to push(xs, 1)
end
set ys to []
repeat 1001 times
    set ys to push(ys, 1)
end
product(xs, ys)
"#;
    let walked = run_source_value(source).expect_err("the tree-walker should refuse the product");
    assert!(
        walked.is_resource_limit(),
        "the tree-walker should refuse `product` as a resource limit, it said: {walked:?}"
    );

    let chunk = compile_source(source).expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should refuse the product");
    assert!(
        compiled.is_resource_limit(),
        "the bytecode VM should refuse `product` as a resource limit, it said: {compiled:?}"
    );
}

/// Grouping must not compare every item with every earlier key. Fifty thousand
/// distinct keys would be more than a billion comparisons under a linear scan,
/// so this program would hang there; a keyed lookup answers in input order.
#[test]
fn edge_groupby_of_many_distinct_keys_keeps_first_appearance_order() {
    let source = r#"
set items to [0]
repeat 16 times
    set start to length(items)
    set items to chain(items, map(items, to (x) give back x + start end))
end
set groups to groupby(items)
[length(groups), groups[0].key, groups[65535].key]
"#;
    yields(source, "[65536, 0, 65535]");
}

/// Two list arguments with equal contents are one cache key, and two records
/// with equal fields are one key too; a different list or a record missing a
/// field is a different key. The call counts are literal, so identity-only or
/// never-hitting keys both fail.
#[test]
fn edge_lru_cache_keys_on_structural_argument_equality() {
    let source = r#"
set list_calls to 0
lru_cache(10) to same_list(xs)
    set list_calls to list_calls + 1
    give back xs
end
same_list([1, 2])
same_list([1, 2])
same_list([2, 1])
set record_calls to 0
lru_cache(10) to same_record(r)
    set record_calls to record_calls + 1
    give back r
end
same_record({a: 1, b: 2})
same_record({a: 1, b: 2})
same_record({a: 1})
[list_calls, record_calls]
"#;
    yields(source, "[2, 2]");
}

#[test]
fn edge_iteration_helpers_refuse_wrong_types() {
    for (source, name) in [
        ("chain([1], \"two\")", "chain"),
        ("zip([1], 2)", "zip"),
        ("enumerate(\"text\")", "enumerate"),
        ("product([1], {a: 1})", "product"),
        ("groupby(1)", "groupby"),
        ("take(\"text\", 1)", "take"),
        ("skip([1], \"one\")", "skip"),
    ] {
        let text = message(&fails(source));
        assert!(
            text.contains(name),
            "the refusal for `{source}` should name `{name}`, it said: {text}"
        );
    }
}

/// Two Fibonacci functions, one cached and one not: the same result, fewer
/// calls for the cached one. The call counts are asserted literally, so a cache
/// that never hits fails instead of passing on the result alone.
#[test]
fn lru_cache_makes_fewer_recursive_calls_than_uncached() {
    let source = r#"
set cached_calls to 0
lru_cache(50) to cached_fib(n)
    set cached_calls to cached_calls + 1
    set answer to n
    if n >= 2 then
        set answer to cached_fib(n - 1) + cached_fib(n - 2)
    end
    give back answer
end
set plain_calls to 0
to plain_fib(n)
    set plain_calls to plain_calls + 1
    set answer to n
    if n >= 2 then
        set answer to plain_fib(n - 1) + plain_fib(n - 2)
    end
    give back answer
end
set cached to cached_fib(10)
set plain to plain_fib(10)
[cached_calls < plain_calls, cached is plain, cached_calls, plain_calls]
"#;
    yields(source, "[yes, yes, 11, 177]");
}

/// At capacity two, the sequence visits three distinct arguments and then the
/// first one again. With no eviction the last call would be a hit and the count
/// would be 3; the answer 4 is the proof that the entry was evicted.
#[test]
fn edge_lru_cache_evicts_at_its_capacity() {
    let source = r#"
set calls to 0
lru_cache(2) to f(n)
    set calls to calls + 1
    give back n
end
f(1)
f(1)
f(2)
f(3)
f(1)
calls
"#;
    yields(source, "4");
}

#[test]
fn edge_lru_cache_requires_a_positive_capacity() {
    let zero = message(&fails("lru_cache(0) to f(n)\n    give back n\nend\nf(1)\n"));
    assert!(
        zero.contains("at least 1"),
        "a zero capacity should be refused, it said: {zero}"
    );

    let fractional = message(&fails(
        "lru_cache(1.5) to f(n)\n    give back n\nend\nf(1)\n",
    ));
    assert!(
        fractional.contains("whole number"),
        "a fractional capacity should be refused, it said: {fractional}"
    );

    let non_numeric = message(&fails(
        "lru_cache(\"x\") to f(n)\n    give back n\nend\nf(1)\n",
    ));
    assert!(
        non_numeric.contains("must be a number"),
        "a non-numeric capacity should be refused, it said: {non_numeric}"
    );
}

#[test]
fn lru_cache_defaults_to_a_capacity_of_128() {
    // 128 distinct arguments fit; the 129th evicts the least recently used
    // entry. Then asking for the first argument again is a miss, which is the
    // proof that the omitted capacity really was 128 and not unbounded.
    let source = r#"
set calls to 0
lru_cache to f(n)
    set calls to calls + 1
    give back n
end
for each i from 1 to 128
    f(i)
end
set filled to calls
f(129)
f(1)
[filled, calls]
"#;
    yields(source, "[128, 130]");
}

#[test]
fn edge_lru_cache_memoises_a_body_that_ends_in_an_expression() {
    // The body's last statement is an ordinary expression rather than `give
    // back`; the compiled engine finishes such a frame in `unwind_frame`, which
    // must record the answer too or only one engine memoises.
    let source = r#"
set calls to 0
lru_cache(10) to f(n)
    set calls to calls + 1
    n
end
f(1)
f(1)
calls
"#;
    yields(source, "1");
}

#[test]
fn edge_redeclaring_a_cached_function_undecorated_drops_its_memory() {
    // A cache belongs to the declaration that asked for it. Rebinding the name
    // with an ordinary `to` must not let the old declaration answer for the new
    // one on either engine.
    let source = r#"
lru_cache(10) to f(n)
    give back n
end
f(1)
to f(n)
    give back n + 100
end
f(1)
"#;
    yields(source, "101");
}

#[test]
fn edge_lru_cache_does_not_survive_a_bytecode_run() {
    let mut vm = BytecodeVm::new();
    let first = compile_source(
        "lru_cache(10) to f(n)\n\
             say \"called\"\n\
             give back n\n\
         end\n\
         f(1)",
    )
    .expect("the first program should compile");
    assert_eq!(
        vm.run(&first)
            .expect("the first run should work")
            .to_string(),
        "1"
    );
    assert_eq!(vm.take_output(), vec!["called".to_string()]);

    let second = compile_source("f(1)").expect("the second program should compile");
    assert_eq!(
        vm.run(&second)
            .expect("the second run should work")
            .to_string(),
        "1"
    );
    assert_eq!(
        vm.take_output(),
        vec!["called".to_string()],
        "a cache from the previous run must not skip this run's body"
    );
}

#[test]
fn edge_a_user_function_named_like_the_internal_cache_call_still_runs() {
    // The internal declaration call must be a name no source can spell, or a
    // legal identifier would run the user's body on one engine and be
    // intercepted on the other.
    let source =
        "to __lru_cache_declare(a, b)\n    give back a + b\nend\n__lru_cache_declare(2, 3)\n";
    yields(source, "5");
}

#[test]
fn edge_a_variable_named_lru_cache_still_works() {
    // `lru_cache` is not reserved: a variable of that name is an ordinary
    // binding, and only the decorator shape in front of `to` changes meaning.
    yields("set lru_cache to 5\nlru_cache + 1", "6");
}

#[test]
fn iteration_helpers_agree_across_both_engines() {
    for source in [
        "chain([1, 2], [3])",
        "zip([1, 2, 3], [4, 5])",
        "enumerate([\"a\", \"b\", \"c\"])",
        "product([1, 2], [3, 4])",
        "groupby([3, 1, 3, 2, 1])",
        "take([1, 2, 3], 2)",
        "skip([1, 2, 3], 1)",
    ] {
        both(source);
    }
}

/// SPEC.md is the language's contract, so the laziness statement has to be
/// there and has to name each helper. If a helper is later made lazy, this
/// fails until the document says so — which is the point of writing the answer
/// down rather than leaving it to be inferred.
#[test]
fn spec_says_each_iteration_helper_materialises() {
    let spec = include_str!("../SPEC.md");
    for name in [
        "chain",
        "zip",
        "enumerate",
        "product",
        "groupby",
        "take",
        "skip",
    ] {
        let needle = format!("| `{name}(");
        let line = spec
            .lines()
            .find(|line| line.contains(&needle))
            .unwrap_or_else(|| panic!("SPEC.md § Iteration helpers has no row for `{name}`"));
        assert!(
            line.contains("materialis"),
            "the row for `{name}` should say it materialises: {line}"
        );
    }
    assert!(
        spec.contains("zip") && spec.contains("stops at the shorter"),
        "SPEC.md should state that zip stops at the shorter input"
    );
}

/// A cache is a property of the declaration, not of one way of calling it. A
/// decorated function passed to `map` is still the same function, so repeated
/// arguments must be answered from memory on both engines. The bytecode VM
/// looked for a hit only on a direct `CALL`, so `map([1, 1], f)` ran the body
/// twice there while the tree-walker ran it once.
#[test]
fn edge_lru_cache_hits_inside_map_on_both_engines() {
    let source = r#"
set calls to 0
lru_cache(10) to doubled(n)
    set calls to calls + 1
    give back n * 2
end
set mapped to map([1, 1, 1], doubled)
[mapped, calls]
"#;
    yields(source, "[[2, 2, 2], 1]");
}

/// A `map` over one repeated value is all cache hits after the first element.
/// The bytecode VM used to route every hit through the next element's call, so
/// a large list recursed once per element in Rust and overflowed the host stack
/// instead of finishing. The count is literal so a map that stopped early — or
/// stopped answering from memory — is caught too.
#[test]
fn edge_lru_cache_map_of_a_large_repeated_value_does_not_recurse() {
    let count = 100_000;
    let repeated = std::iter::repeat_n("1", count)
        .collect::<Vec<_>>()
        .join(" ");
    let source = format!(
        "set calls to 0\n\
         lru_cache(1) to once(n)\n\
             set calls to calls + 1\n\
             give back n\n\
         end\n\
         set mapped to map(text.split(\"{repeated}\", \" \"), once)\n\
         [length(mapped), calls]\n"
    );
    yields(&source, &format!("[{count}, 1]"));
}

/// Cached declarations inside a loop create a new function value every turn.
/// A closure that escapes keeps its own memory, while the turns that did not
/// escape must not leave their caches behind. The call count is the observable
/// half: three escaped closures answer their second call from memory.
#[test]
fn edge_lru_cache_in_a_loop_keeps_only_escaped_closures_memory() {
    let source = r#"
set calls to 0
set saved to []
for each turn from 1 to 3
    lru_cache(10) to add(n)
        set calls to calls + 1
        give back n
    end
    set saved to push(saved, add)
end
set first to saved[0]
set second to saved[1]
set third to saved[2]
[first(1), first(1), second(1), second(1), third(1), third(1), calls]
"#;
    yields(source, "[1, 1, 1, 1, 1, 1, 3]");
}

/// A failed call is not an answer, so it must not enter the cache. Both engines
/// are asked directly for the failure first, then each attempt is caught and
/// counted: the body runs on every attempt, which is the observable proof that
/// nothing was remembered.
#[test]
fn edge_lru_cache_does_not_record_a_failed_call() {
    let bad = "lru_cache(2) to boom(n)\n    give back 1 / n\nend\nboom(0)\n";
    assert!(
        run_source_value(bad).is_err(),
        "the tree-walker should refuse a division by zero"
    );
    let chunk = compile_source(bad).expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    assert!(
        vm.run(&chunk).is_err(),
        "the bytecode VM should refuse a division by zero"
    );

    let source = r#"
set calls to 0
lru_cache(2) to boom(n)
    set calls to calls + 1
    give back 1 / n
end
try
    boom(0)
catch error
    set caught to yes
end
try
    boom(0)
catch error
    set caught to yes
end
calls
"#;
    yields(source, "2");
}

/// A count far past the end is still the whole list (or nothing, for `skip`),
/// not an overflow. The cast from the finite number saturates instead of
/// wrapping to a small count, so both ends keep the clamping rule the ordinary
/// bounds test states.
#[test]
fn edge_take_and_skip_saturate_a_count_far_past_the_end() {
    yields("take([1, 2, 3], 1e300)", "[1, 2, 3]");
    yields("skip([1, 2, 3], 1e300)", "[]");
    yields("take([1, 2, 3], -1e300)", "[]");
    yields("skip([1, 2, 3], -1e300)", "[1, 2, 3]");
}

/// A cache belongs to one function value, not to every declaration that shares
/// its name. Two calls of one factory build two `add` closures over different
/// offsets; a name-keyed memory answered the second closure with the first
/// closure's result.
#[test]
fn edge_lru_cache_is_not_shared_by_two_same_named_closures() {
    let source = r#"
to make(offset)
    lru_cache(10) to add(n)
        give back n + offset
    end
    give back add
end
set hundreds to make(100)
set ones to make(1)
[hundreds(5), hundreds(5), ones(5), ones(5)]
"#;
    yields(source, "[105, 105, 6, 6]");
}

/// The same collision, observed through the call count: each closure's first
/// call runs its body and its second call is a hit of *its own* memory. A shared
/// cache answers the second closure with the first one's label and count.
#[test]
fn edge_lru_cache_same_named_closures_fill_independently() {
    let source = r#"
to make(label, calls)
    lru_cache(10) to remember(n)
        set calls to calls + 1
        give back [label, calls]
    end
    give back remember
end
set first to make("first", 0)
set second to make("second", 0)
[first(1), first(1), second(1), second(1)]
"#;
    yields(source, "[[first, 1], [first, 1], [second, 1], [second, 1]]");
}

/// A cached value in one closure must never hide a failure in another closure
/// of the same name. The first declaration caches `n / 1`; the second divides by
/// zero, which is an error even though its argument equals the cached one.
#[test]
fn edge_lru_cache_does_not_let_one_closure_answer_for_another() {
    let failing = r#"
to make(divisor)
    lru_cache(10) to divide(n)
        give back n / divisor
    end
    give back divide
end
set safe to make(1)
set broken to make(0)
safe(7)
broken(7)
"#;
    assert!(
        run_source_value(failing).is_err(),
        "the tree-walker should refuse the second closure's division by zero"
    );

    let chunk = compile_source(failing).expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    assert!(
        vm.run(&chunk).is_err(),
        "the bytecode VM should refuse the second closure's division by zero"
    );

    let caught = r#"
to make(divisor)
    lru_cache(10) to divide(n)
        give back n / divisor
    end
    give back divide
end
set safe to make(1)
set broken to make(0)
set safe_answer to safe(7)
try
    set broken_answer to broken(7)
catch error
    set broken_answer to "refused"
end
[safe_answer, broken_answer]
"#;
    yields(caught, "[7, refused]");
}

/// A cache belongs to the closure value, so declaring a same-named closure in
/// a sibling call must not take the first closure's memory with it. The count
/// is the observable half: both closures compute once and answer from memory
/// after that, on both engines.
#[test]
fn edge_lru_cache_survives_sibling_closure_declarations() {
    let source = r#"
set calls to 0
to factory(offset)
    lru_cache(2) to add(n)
        set calls to calls + 1
        give back n + offset
    end
    give back add
end
set first to factory(10)
set second to factory(20)
[first(1), first(1), second(1), second(1), calls]
"#;
    yields(source, "[11, 11, 21, 21, 2]");
}

/// A hit is a use, so it refreshes the entry's place in the LRU order. With a
/// capacity of two, reading `1` again after adding `2` must make `2` the
/// eviction victim; the fourth call then recomputes `2` and the count says so.
#[test]
fn edge_lru_cache_hit_refreshes_recency() {
    let source = r#"
set calls to 0
lru_cache(2) to track(n)
    set calls to calls + 1
    give back n
end
[track(1), track(2), track(1), track(3), track(2), calls]
"#;
    yields(source, "[1, 2, 1, 3, 2, 4]");
}

/// A capacity beyond `usize::MAX` cannot index a cache, so the parser refuses
/// it instead of saturating the cast to a size the declaration never stated.
/// This is the numeric boundary of the decorator's capacity.
#[test]
fn edge_lru_cache_refuses_a_capacity_beyond_a_count_it_can_hold() {
    // 2^64 is exactly representable as an `f64` and rounds to itself from
    // `usize::MAX as f64` on a 64-bit target, so it is the boundary a `<=`
    // comparison with that conversion wrongly admitted. The largest count
    // below it is the last capacity a `usize` can hold.
    for capacity in ["1e300", "18446744073709551616"] {
        let too_large_source = format!(
            "lru_cache({capacity}) to f(n)
    give back n
end
f(1)
"
        );
        assert!(
            run_source_value(&too_large_source).is_err(),
            "the tree-walker should refuse a capacity of {capacity} past usize::MAX"
        );
        assert!(
            compile_source(&too_large_source).is_err(),
            "the compiler should refuse a capacity of {capacity} past usize::MAX"
        );
        let too_large = message(&fails(&too_large_source));
        assert!(
            too_large.contains("at least 1") && too_large.contains("whole number"),
            "a capacity of {capacity} past usize::MAX should be refused, it said: {too_large}"
        );
    }

    let negative = message(&fails(
        "lru_cache(-1) to f(n)
    give back n
end
f(1)
",
    ));
    assert!(
        negative.contains("lru_cache capacity"),
        "a negative capacity should be refused by name, it said: {negative}"
    );
}

/// SPEC.md must say what a function argument means as a cache key, because the
/// answer is deliberately different from the language's `is`.
#[test]
fn spec_says_a_cache_matches_function_arguments_by_identity() {
    let spec = include_str!("../SPEC.md");
    assert!(
        spec.contains("matched by identity"),
        "SPEC.md § Memoisation should say a function argument is matched by identity"
    );
}

/// `nothing` is a value the helpers cannot use as either a list or a count.
/// Each refusal names the helper rather than surfacing as `Unknown function` or
/// a panic, which is the same channel the wrong-type test uses for other kinds.
#[test]
fn edge_iteration_helpers_refuse_nothing() {
    for (source, name) in [
        ("chain(nothing, [1])", "chain"),
        ("zip([1], nothing)", "zip"),
        ("enumerate(nothing)", "enumerate"),
        ("product(nothing, [1])", "product"),
        ("groupby(nothing)", "groupby"),
        ("take([1], nothing)", "take"),
        ("skip(nothing, 1)", "skip"),
    ] {
        let text = message(&fails(source));
        assert!(
            text.contains(name),
            "the refusal for `{source}` should name `{name}`, it said: {text}"
        );
    }
}

/// Both helpers name what they cannot take, and neither engine truncates a
/// text into a count or panics on it. This is the failure channel for the
/// take/skip argument check.
#[test]
fn edge_take_and_skip_refuse_a_text_count() {
    for source in ["take([1, 2, 3], \"2\")", "skip([1, 2, 3], \"2\")"] {
        let walked = message(&fails(source));
        assert!(
            walked.contains("requires a list and a number"),
            "the tree-walker should refuse `{source}` by name, it said: {walked}"
        );

        let chunk = compile_source(source).expect("the failing program should compile");
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should refuse a text count");
        assert!(
            compiled.message().contains("requires a list and a number"),
            "the bytecode VM should refuse `{source}` by name, it said: {}",
            compiled.message()
        );
    }
}

/// A decorated `to can` method is memoised on both engines: the second call
/// with the same argument answers from the method's own memory instead of
/// running its body again.
#[test]
fn lru_cache_memoises_an_object_method_on_both_engines() {
    let source = r#"
set calls to 0
object Box
    has base default 10
    lru_cache(10) to can add(n)
        set calls to calls + 1
        give back this.base + n
    end
end
[Box.add(1), Box.add(1), calls]
"#;
    yields(source, "[11, 11, 1]");
}

/// The capacity on a decorated method is the same bound a decorated function
/// has, so a capacity of one evicts the previous argument and the second visit
/// to it runs the body again.
#[test]
fn edge_lru_cache_evicts_an_object_methods_entries() {
    let source = r#"
set calls to 0
object Track
    lru_cache(1) to can f(n)
        set calls to calls + 1
        give back n
    end
end
[Track.f(1), Track.f(2), Track.f(1), calls]
"#;
    yields(source, "[1, 2, 1, 3]");
}

/// The method decorator goes through the same capacity check as a function
/// decorator, so a cache that could never answer is refused rather than
/// accepted as a no-op.
#[test]
fn edge_lru_cache_refuses_a_bad_capacity_on_a_method() {
    for (source, expected) in [
        (
            "object Bad\n    lru_cache(0) to can f(n)\n        give back n\n    end\nend\nBad.f(1)\n",
            "at least 1",
        ),
        (
            "object Bad\n    lru_cache(1.5) to can f(n)\n        give back n\n    end\nend\nBad.f(1)\n",
            "whole number",
        ),
    ] {
        let walked = message(&fails(source));
        assert!(
            walked.contains(expected),
            "the tree-walker should refuse `{source}` with `{expected}`, it said: {walked}"
        );
        assert!(
            compile_source(source).is_err(),
            "the compiler should refuse `{source}` too"
        );
    }
}

/// A method's memory belongs to the run that filled it. A second program on the
/// same VM must run the body again rather than answering from the first run's
/// method cache.
#[test]
fn edge_a_method_cache_does_not_survive_a_bytecode_run() {
    let mut vm = BytecodeVm::new();
    let first = compile_source(
        "set calls to 0\n\
         object Box\n\
             has base default 0\n\
             lru_cache(10) to can tick(n)\n\
                 set calls to calls + 1\n\
                 give back n\n\
             end\n\
         end\n\
         Box.tick(1)\n\
         Box.tick(1)\n\
         calls\n",
    )
    .expect("the first program should compile");
    assert_eq!(
        vm.run(&first)
            .expect("the first run should work")
            .to_string(),
        "1"
    );

    // The second program is compiled on its own, so the analyzer cannot know
    // about the object the first run left registered. Binding `Box` here is
    // enough for the name to be known; the VM still resolves the method
    // against the type it registered in the first run.
    let second = compile_source("set calls to 0\nset Box to 0\nBox.tick(1)\ncalls\n")
        .expect("the second program should compile");
    assert_eq!(
        vm.run(&second)
            .expect("the second run should work")
            .to_string(),
        "1",
        "a method cache from the previous run must not skip this run's body"
    );
}

/// A `to can` declaration written outside an object is an ordinary binding, so
/// the decorator reaches it through the same name-based declaration a function
/// uses. Both engines must answer from that memory.
#[test]
fn lru_cache_memoises_a_top_level_can_declaration() {
    let source = r#"
set calls to 0
lru_cache(10) to can doubled(n)
    set calls to calls + 1
    give back n * 2
end
[doubled(2), doubled(2), calls]
"#;
    yields(source, "[4, 4, 1]");
}

/// `chain` joins sequences, so it takes any number of lists rather than
/// exactly two. No arguments is the empty list and one argument is a copy of
/// that list, which keeps the helper total at both ends of its arity.
#[test]
fn edge_chain_joins_any_number_of_lists() {
    yields("chain()", "[]");
    yields("chain([1])", "[1]");
    yields("chain([1], [2], [3])", "[1, 2, 3]");
    yields("chain([], [1], [], [2])", "[1, 2]");
    yields("chain([\"é\"], [\"日本\"], [\"🙂\"])", "[é, 日本, 🙂]");
}

/// The arity is open, not the item type: every argument must still be a list,
/// and a non-list names the helper instead of being skipped or coerced.
#[test]
fn edge_chain_refuses_a_non_list_among_its_arguments() {
    let walked = message(&fails("chain([1], 2, [3])"));
    assert!(
        walked.contains("chain requires lists"),
        "the tree-walker should refuse the middle argument by name, it said: {walked}"
    );

    let chunk = compile_source("chain([1], 2, [3])").expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should refuse a non-list argument");
    assert!(
        compiled.message().contains("chain requires lists"),
        "the bytecode VM should refuse the middle argument by name, it said: {}",
        compiled.message()
    );
}

/// A zero-argument chain is a real call and not an arity error, and a
/// one-argument chain answers the items in the order given on both engines.
#[test]
fn edge_chain_of_no_or_one_list_is_an_ordinary_answer() {
    yields("length(chain())", "0");
    yields("chain([3, 1, 2])", "[3, 1, 2]");
    both("chain()");
    both("chain([\"a\"])");
}

/// `zip` walks its inputs together rather than only pairing two, and the rule
/// that it stops at the shorter one holds for every input: the answer is as
/// long as the shortest list and each row has one item from each list.
#[test]
fn edge_zip_joins_more_than_two_lists_and_stops_at_the_shortest() {
    yields(
        "zip([1, 2], [\"a\", \"b\"], [yes, no])",
        "[[1, a, yes], [2, b, no]]",
    );
    yields(
        "zip([1, 2, 3], [\"a\"], [yes, no, yes], [10, 20, 30])",
        "[[1, a, yes, 10]]",
    );
    yields("zip([], [1], [2])", "[]");
    yields("zip([1], [], [2])", "[]");
    yields("zip([1], [2], [])", "[]");
}

/// The single-element and many-input shapes of a variadic `zip`, on both
/// engines and with a Unicode row, so the extension is pinned literally rather
/// than only by the three-list example.
#[test]
fn edge_zip_covers_singletons_and_many_inputs() {
    yields("zip([9], [\"x\"], [yes])", "[[9, x, yes]]");
    yields("zip([1], [2], [3], [4], [5])", "[[1, 2, 3, 4, 5]]");
    yields("zip([\"é\"], [\"日本\"], [\"🙂\"])", "[[é, 日本, 🙂]]");
    both("zip([1], [2], [3])");
}

/// A zip needs something to walk; fewer than two lists is refused by name on
/// both engines instead of answering a surprising row shape.
#[test]
fn edge_zip_refuses_fewer_than_two_lists() {
    for source in ["zip()", "zip([1])"] {
        let walked = message(&fails(source));
        assert!(
            walked.contains("zip"),
            "the tree-walker should refuse `{source}` by name, it said: {walked}"
        );

        let chunk = compile_source(source).expect("the failing program should compile");
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should refuse an under-arity zip");
        assert!(
            compiled.message().contains("zip"),
            "the bytecode VM should refuse `{source}` by name, it said: {}",
            compiled.message()
        );
    }
}

/// The arity is open, not the item type: one non-list among valid lists is
/// refused by name on both engines rather than being skipped or coerced.
#[test]
fn edge_zip_refuses_a_non_list_among_its_arguments() {
    for source in ["zip([1], 2, [3])", "zip([1], [2], nothing)"] {
        let walked = message(&fails(source));
        assert!(
            walked.contains("zip"),
            "the tree-walker should refuse `{source}` by name, it said: {walked}"
        );

        let chunk = compile_source(source).expect("the failing program should compile");
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should refuse a non-list argument");
        assert!(
            compiled.message().contains("zip"),
            "the bytecode VM should refuse `{source}` by name, it said: {}",
            compiled.message()
        );
    }
}

// ============================================================ documented surface

/// Whether `haystack` calls `name`: `name` as a whole identifier followed by `(`.
///
/// The dot before `decimal.to_number(` is not a call to the flat `to_number`, so
/// a dotted mention does not count. That distinction is the difference between
/// "the word appears in a sentence about something else" and "the builtin has a
/// documented call".
fn contains_call(haystack: &str, name: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(name) {
        let index = from + offset;
        let before = haystack[..index].chars().next_back();
        let rest = &haystack[index + name.len()..];
        let after = rest.chars().next();
        // Only spaces and tabs may sit between the name and the `(`. A newline
        // ends the line, so a name mentioned in prose followed by a
        // parenthetical on the next line is not a call spelling.
        let leading: String = rest
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let after_call = rest[leading.len()..].starts_with('(');
        if before != Some('.')
            && !before.is_some_and(is_word)
            && !after.is_some_and(is_word)
            && after_call
        {
            return true;
        }
        from = index + name.len();
    }
    false
}

/// The spellings a program may write for a registered builtin name.
///
/// A qualified name such as `files_read` is written `files.read`; a flat name is
/// written as itself. Both are added so the check asks about the spelling a
/// reader copies from a document rather than the internal registry key.
fn documented_spellings(name: &str) -> Vec<String> {
    let mut spellings = vec![name.to_string()];
    for module in redblue::stdlib::MODULES {
        let prefix = format!("{module}_");
        if let Some(member) = name.strip_prefix(&prefix) {
            spellings.push(format!("{module}.{member}"));
        }
    }
    // A flat builtin is also reachable under the dotted spelling of any module
    // that lists it as a member. A module with its own `<module>_<member>` entry
    // is a different function, though: `files.append` is not the flat `append`.
    for (module, members) in redblue::stdlib::MODULE_MEMBERS {
        let qualified = format!("{module}_{name}");
        if members.contains(&name) && !redblue::stdlib::BUILTIN_NAMES.contains(&qualified.as_str())
        {
            spellings.push(format!("{module}.{name}"));
        }
    }
    spellings
}

/// Every name the runtime registry registers has a documented call.
///
/// The registry this walks is `stdlib::builtins()`, the table both engines
/// actually dispatch: `BUILTIN_NAMES` is a parallel list, so a name inserted in
/// one and not the other would be invisible here. The two sets are also asserted
/// identical, so neither can grow a name the other does not have.
///
/// This is the check that found `is_number`, `is_text`, `is_list`, `is_record`
/// and `to_list` living only in `src/stdlib.rs`, and it is what keeps the next
/// registered name from doing the same: a builtin a program can call but no
/// document writes as a call is surface nobody agreed to. A qualified name is
/// looked for under its dotted spelling (`files_read` is `files.read`), which is
/// how the documents write it, and a dotted mention of a different module's
/// member does not count as a call to a flat name.
#[test]
fn edge_every_registered_builtin_name_is_documented() {
    let registry = redblue::stdlib::builtins();
    let mut registered: Vec<&str> = registry
        .iter()
        .filter_map(|(name, value)| match (value).kind() {
            ValueKind::Builtin(_) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    registered.sort_unstable();

    let mut declared: Vec<&str> = redblue::stdlib::BUILTIN_NAMES.to_vec();
    declared.sort_unstable();
    assert_eq!(
        declared, registered,
        "stdlib::builtins() and stdlib::BUILTIN_NAMES name different builtins, so \
         the completeness check would walk a registry that is not the one the \
         engines dispatch. Add the missing name to both, or remove it from both."
    );

    let documents = format!(
        "{}\n{}",
        include_str!("../SPEC.md"),
        include_str!("../README.md")
    );

    let mut missing = Vec::new();
    for name in &registered {
        let documented = documented_spellings(name)
            .iter()
            .any(|spelling| contains_call(&documents, spelling));
        if !documented {
            missing.push(*name);
        }
    }

    assert!(
        missing.is_empty(),
        "these builtins are registered in stdlib::builtins and no program \
         document writes them as a call: {missing:?}. Give each one a documented \
         call in SPEC.md or README.md, or remove it from the registry if it does \
         not answer."
    );
}

/// The nine builtins this phase found were documented as words but not as calls.
///
/// `pop`, `shift`, `is_number`, `is_text`, `is_list`, `is_record`, `to_text`,
/// `to_number` and `to_list` all answer, and before this phase several appeared
/// only inside sentences about something else (`A pop answers …`) or under a
/// different module (`decimal.to_number`). A call spelling is what a reader can
/// copy, so each of the nine must appear as a call in a document.
#[test]
fn edge_the_nine_builtins_are_documented_as_calls() {
    let documents = format!(
        "{}\n{}",
        include_str!("../SPEC.md"),
        include_str!("../README.md")
    );

    for name in [
        "pop",
        "shift",
        "is_number",
        "is_text",
        "is_list",
        "is_record",
        "to_text",
        "to_number",
        "to_list",
    ] {
        assert!(
            contains_call(&documents, name),
            "`{name}` answers but no document writes `{name}(…)`. Document the call, \
             its answer and what it refuses in SPEC.md or README.md."
        );
    }
}

// ============================================================ pop and shift

/// `pop` reads the last item and `shift` the first, and neither changes the
/// list it was given. The list is the observable half: a mutating `pop` would
/// leave `[1, 2]`, and the test pins `[1, 2, 3]` instead.
#[test]
fn edge_pop_and_shift_read_an_end_without_changing_the_list() {
    yields("pop([1, 2, 3])", "3");
    yields("shift([1, 2, 3])", "1");
    yields("pop([7])", "7");
    yields("shift([7])", "7");
    yields(
        "set xs to [1, 2, 3]\nset last to pop(xs)\n[xs, last]",
        "[[1, 2, 3], 3]",
    );
    yields(
        "set xs to [1, 2, 3]\nset first to shift(xs)\n[xs, first]",
        "[[1, 2, 3], 1]",
    );
    yields(r#"pop(["é", "日"])"#, "日");
    yields(r#"shift(["é", "日"])"#, "é");
}

/// `nothing` is a valid item, so reading it from an end is an answer and not a
/// refusal. `builtin_function` uses `Value::Nothing()` as its "no answer"
/// sentinel, so `pop`/`shift` must answer the list directly rather than let
/// that sentinel turn `pop([nothing])` into `pop has no answer for these
/// arguments`.
#[test]
fn edge_pop_and_shift_answer_a_nothing_item() {
    yields("pop([nothing])", "nothing");
    yields("shift([nothing])", "nothing");
    yields("pop([1, nothing])", "nothing");
    yields("shift([nothing, 1])", "nothing");
    yields("pop([nothing, 1])", "1");
    yields("shift([1, nothing])", "1");
}

/// A call spelling does not survive a line break. `pop` may be mentioned in a
/// sentence and a parenthetical may open the next line, but that is prose, not
/// `pop(`. Only spaces and tabs are allowed between the name and its `(`.
#[test]
fn edge_contains_call_requires_the_paren_on_the_same_line() {
    assert!(contains_call("pop([1, 2])", "pop"));
    assert!(contains_call("pop ([1, 2])", "pop"));
    assert!(contains_call("pop\t([1, 2])", "pop"));
    assert!(!contains_call(
        "a pop answers the last item\n(see the list section)",
        "pop"
    ));
    assert!(!contains_call("pop\n([1, 2])", "pop"));
    assert!(!contains_call("pop \n([1, 2])", "pop"));
    assert!(!contains_call("decimal.to_number(1)", "to_number"));
}

/// `pop` and `shift` have exactly one implementation, in [`builtin`]. The old
/// `builtin_function` arms were unreachable once the list case moved earlier,
/// and a second copy is how a valid `nothing` item was nearly lost.
#[test]
fn edge_pop_and_shift_have_one_implementation() {
    let list = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    assert!(
        redblue::stdlib::builtin_function("pop", vec![list.clone()]).is_none(),
        "pop must be answered by stdlib::builtin alone; a second arm in \
         builtin_function is unreachable and can disagree with it"
    );
    assert!(
        redblue::stdlib::builtin_function("shift", vec![list]).is_none(),
        "shift must be answered by stdlib::builtin alone"
    );
}

/// The single `builtin` path refuses an empty list by naming the reason, and a
/// value that is not a list by naming the function. Both are failures, not the
/// `Value::Nothing()` sentinel that means "no answer".
#[test]
fn edge_stdlib_builtin_refuses_an_empty_list_and_a_non_list() {
    let span = redblue::Span::new(1, 1);
    let empty = redblue::stdlib::builtin(span, "pop", &[Value::list(vec![])])
        .expect_err("an empty list has no item at the end being read");
    assert!(
        empty.message().contains("pop") && empty.message().contains("the list is empty"),
        "an empty list refusal should name pop and the reason, it said: {}",
        empty.message()
    );
    let non_list = redblue::stdlib::builtin(span, "shift", &[Value::Number(1.0)])
        .expect_err("a number has no first item");
    assert!(
        non_list.message().contains("shift")
            && non_list
                .message()
                .contains("was called with arguments it cannot use"),
        "a non-list refusal should name shift and the argument problem, it said: {}",
        non_list.message()
    );
}

/// An empty list has no item at either end, and a value that is not a list has
/// no end at all. Each refusal names the function on both engines, says why it
/// could not answer, and is never mistaken for `Unknown function` — which also
/// contains the function's name and would let an unregistered `pop` pass.
#[test]
fn edge_pop_and_shift_refuse_an_empty_list_and_a_non_list() {
    for (source, name, reason) in [
        ("pop([])", "pop", "has no item: the list is empty"),
        ("shift([])", "shift", "has no item: the list is empty"),
        (
            r#"pop("x")"#,
            "pop",
            "was called with arguments it cannot use",
        ),
        (
            "shift({a: 1})",
            "shift",
            "was called with arguments it cannot use",
        ),
    ] {
        let walked = message(&fails(source));
        assert!(
            walked.contains(name) && walked.contains(reason),
            "the tree-walker should refuse `{source}` with `{reason}`, it said: {walked}"
        );
        assert!(
            !walked.contains("Unknown function"),
            "`{source}` exists, so its refusal must not say `Unknown function`: {walked}"
        );

        let chunk = compile_source(source).expect("the failing program should compile");
        let mut vm = BytecodeVm::new();
        let compiled = vm
            .run(&chunk)
            .expect_err("the bytecode VM should refuse the same call");
        assert!(
            compiled.message().contains(name) && compiled.message().contains(reason),
            "the bytecode VM should refuse `{source}` with `{reason}`, it said: {}",
            compiled.message()
        );
        assert!(
            !compiled.message().contains("Unknown function"),
            "`{source}` exists, so its refusal must not say `Unknown function`: {}",
            compiled.message()
        );
    }
}

// ============================================================ append

/// `append` is the one list call that takes a name: `append("xs", value)` grows
/// the list bound to `xs` at its end and answers `nothing`. The binding and the
/// answer are both observable, so a call that answered a new list without
/// touching `xs`, or grew `xs` and answered the list, fails here.
#[test]
fn edge_append_grows_the_named_binding_and_answers_nothing() {
    yields(
        "set xs to [1, 2]\nset answer to append(\"xs\", 3)\n[xs, answer]",
        "[[1, 2, 3], nothing]",
    );
    yields("set xs to []\nappend(\"xs\", \"é\")\nxs", "[é]");
    yields("set xs to [1]\nappend(\"xs\", [2, 3])\nxs", "[1, [2, 3]]");
}

/// A name that is not bound to a list is refused by name rather than bound over,
/// and both engines say the same thing.
#[test]
fn edge_append_refuses_an_unbound_name_and_a_non_list() {
    let unbound = message(&fails("append(\"nope\", 1)"));
    assert!(
        unbound.contains("Cannot append to 'nope'") && unbound.contains("no name 'nope' is bound"),
        "an unbound name should be refused by name, it said: {unbound}"
    );

    let non_list = message(&fails("set n to 5\nappend(\"n\", 1)"));
    assert!(
        non_list.contains("Cannot append to 'n'")
            && non_list.contains("holds a number, not a list"),
        "a non-list should be refused rather than replaced, it said: {non_list}"
    );
}

// ============================================================ type predicates

/// Each predicate is asked about every kind, including the kind it is for and
/// `nothing`. A predicate that answered `yes` for everything would pass a
/// happy-path test and fail this one.
#[test]
fn edge_type_predicates_answer_each_kind_and_distinguish_record_from_object() {
    yields("is_number(1)", "yes");
    yields(r#"is_number("1")"#, "no");
    yields(r#"is_text("hi")"#, "yes");
    yields("is_text(1)", "no");
    yields("is_list([1])", "yes");
    yields(r#"is_list("hi")"#, "no");
    yields("is_record({a: 1})", "yes");
    yields("is_record([1])", "no");
    yields("is_number(nothing)", "no");
    yields("is_text(nothing)", "no");
    yields("is_list(nothing)", "no");
    yields("is_record(nothing)", "no");
}

/// A record and an object are different values, and `is_record` says so. The
/// object here is one the standard library makes, because a declared
/// `object … end` binds a record rather than an object.
#[test]
fn edge_is_record_is_no_for_an_object_and_yes_for_a_record() {
    yields("is_record({a: 1})", "yes");
    yields("is_record(collections.deque())", "no");
    yields(r#"is_record(path.join("a", "b"))"#, "no");
    yields("type_of(collections.deque())", "object");
    yields(r#"type_of(path.join("a", "b"))"#, "path");
    yields("object P\n    has n default 1\nend\nis_record(P)", "yes");
}

// ============================================================ to_text

/// `to_text` writes every kind in its usual form, including the empty text and
/// `nothing`, and a call with no argument is refused by name.
#[test]
fn edge_to_text_writes_every_kind_and_requires_an_argument() {
    yields("to_text(1)", "1");
    yields(r#"to_text("a")"#, "a");
    yields(r#"to_text("")"#, "");
    yields("to_text(nothing)", "nothing");
    yields("to_text([1, 2])", "[1, 2]");
    yields("to_text(yes)", "yes");

    let walked = message(&fails("to_text()"));
    assert!(
        walked.contains("to_text requires an argument"),
        "an argumentless to_text should be refused by name, it said: {walked}"
    );

    let chunk = compile_source("to_text()").expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should refuse an argumentless to_text");
    assert!(
        compiled.message().contains("to_text requires an argument"),
        "the bytecode VM should refuse an argumentless to_text by name, it said: {}",
        compiled.message()
    );
}

// ============================================================ to_number

/// `to_number` reads text, keeps a fraction, ignores surrounding whitespace, and
/// names the text it cannot read. The empty text and a text past the finite
/// range are boundaries, not exceptions to the rule.
#[test]
fn edge_to_number_reads_text_and_refuses_what_it_cannot() {
    yields(r#"to_number("3")"#, "3");
    yields(r#"to_number(" 3 ")"#, "3");
    yields(r#"to_number("3.5")"#, "3.5");
    yields(r#"to_number("-2")"#, "-2");

    let not_a_number = message(&fails(r#"to_number("x")"#));
    assert!(
        not_a_number.contains("Cannot read") && not_a_number.contains("'x'"),
        "to_number should name the text it could not read, it said: {not_a_number}"
    );

    let empty = message(&fails(r#"to_number("")"#));
    assert!(
        empty.contains("Cannot read ''"),
        "to_number of the empty text should name the empty text, it said: {empty}"
    );

    let non_text = message(&fails("to_number(3)"));
    assert!(
        non_text.contains("requires a text argument"),
        "to_number should require a text, it said: {non_text}"
    );

    let infinite = message(&fails(r#"to_number("1e999")"#));
    assert!(
        infinite.contains("finite"),
        "to_number should refuse a value past the finite range, it said: {infinite}"
    );

    let chunk = compile_source(r#"to_number("x")"#).expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should refuse text that is not a number");
    assert!(
        compiled.message().contains("Cannot read") && compiled.message().contains("'x'"),
        "the bytecode VM should name the text it could not read, it said: {}",
        compiled.message()
    );
}

// ============================================================ to_list

/// `to_list` splits text on whitespace: the empty text is the empty list, a
/// single word is a one-element list, and a list is answered unchanged. Another
/// kind is refused by name.
#[test]
fn edge_to_list_splits_text_and_refuses_other_kinds() {
    yields(r#"to_list("ab")"#, "[ab]");
    yields(r#"to_list("a b")"#, "[a, b]");
    yields(r#"to_list("")"#, "[]");
    yields(r#"to_list("   ")"#, "[]");
    yields("to_list([1, 2])", "[1, 2]");
    yields(r#"to_list(["é"])"#, "[é]");

    let walked = message(&fails("to_list({a: 1})"));
    assert!(
        walked.contains("to_list was called with arguments it cannot use"),
        "to_list should refuse a record by name and reason, it said: {walked}"
    );
    assert!(
        !walked.contains("Unknown function"),
        "to_list exists, so its refusal must not say `Unknown function`: {walked}"
    );

    let chunk = compile_source("to_list({a: 1})").expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should refuse a record");
    assert!(
        compiled
            .message()
            .contains("to_list was called with arguments it cannot use"),
        "the bytecode VM should refuse a record by name and reason, it said: {}",
        compiled.message()
    );
    assert!(
        !compiled.message().contains("Unknown function"),
        "to_list exists, so its refusal must not say `Unknown function`: {}",
        compiled.message()
    );
}

// ============================================================ conversion boundaries

/// `to_number` keeps a non-whole number, including scientific notation, and a
/// yes/no is not text it can read.
#[test]
fn edge_to_number_reads_a_non_whole_number_and_refuses_a_yes_no() {
    yields(r#"to_number("3.5")"#, "3.5");
    yields(r#"to_number("2.5e3")"#, "2500");
    yields(r#"to_number("0.0")"#, "0");
    let refusal = message(&fails("to_number(yes)"));
    assert!(
        refusal.contains("requires a text argument"),
        "to_number should refuse a yes/no by name, it said: {refusal}"
    );
}

/// `to_text` writes a non-whole number as its number, and a standard-library
/// object by its type, rather than failing or printing nothing.
#[test]
fn edge_to_text_writes_a_fraction_and_an_object() {
    yields("to_text(3.5)", "3.5");
    yields("to_text(-0.5)", "-0.5");
    yields("to_text({a: 1})", "{a: 1}");
    yields("to_text(collections.deque())", "<object>");
    let refusal = message(&fails("to_text()"));
    assert!(
        refusal.contains("to_text requires an argument"),
        "to_text should refuse an argumentless call by name, it said: {refusal}"
    );
}

/// `to_list` splits on every kind of whitespace, not only a space, and trims the
/// padding around a single word.
#[test]
fn edge_to_list_splits_on_tabs_and_newlines() {
    yields("to_list(\"a\\tb\\nc\")", "[a, b, c]");
    yields(r#"to_list("  ab  ")"#, "[ab]");
    yields(r#"to_list("\t")"#, "[]");
}

/// Each conversion refuses the kinds it cannot read; the refusal is an error,
/// never a fabricated value.
#[test]
fn edge_conversions_refuse_the_kinds_they_do_not_read() {
    for (source, expected) in [
        ("to_number([1, 2])", "requires a text argument"),
        ("to_number({a: 1})", "requires a text argument"),
        ("to_list(3)", "to_list"),
        ("to_list(yes)", "to_list"),
        (r#"pop("x")"#, "pop"),
        ("shift({a: 1})", "shift"),
    ] {
        let refusal = message(&fails(source));
        assert!(
            refusal.contains(expected),
            "`{source}` should be refused with `{expected}`, not answered, it said: {refusal}"
        );
    }
}

/// `to_number` reads a leading sign but refuses text with anything left over
/// after the number, naming the whole text rather than a truncated prefix. A
/// whitespace-only text is not the empty text and is refused the same way.
#[test]
fn edge_to_number_refuses_text_that_is_not_only_a_number() {
    yields(r#"to_number("+3")"#, "3");
    yields(r#"to_number("-0.5")"#, "-0.5");

    let trailing = message(&fails(r#"to_number("3x")"#));
    assert!(
        trailing.contains("Cannot read") && trailing.contains("'3x'"),
        "text with a trailing character must be refused whole and named, not \
         truncated, it said: {trailing}"
    );

    for text in ["3x", "3 4", "  "] {
        let source = format!("to_number(\"{text}\")");
        let refusal = message(&fails(&source));
        assert!(
            refusal.contains("Cannot read") && refusal.contains(&format!("'{text}'")),
            "to_number should name the whole text it could not read, `{source}` said: {refusal}"
        );
    }
}

/// The predicates never coerce: a number written as text is still text, and a
/// list is not a record. Each predicate is asked about a kind that is not its
/// own, so a predicate that answered `yes` for everything fails here.
#[test]
fn edge_type_predicates_do_not_coerce_a_text_into_a_number() {
    yields(r#"is_number("1")"#, "no");
    yields("is_text(1)", "no");
    yields(r#"is_list("a")"#, "no");
    yields("is_record([1])", "no");
    yields("is_number(-0.0)", "yes");
    yields("is_text(to_text(1))", "yes");
}

/// `to_list` of a single character is a one-element list, and padding around a
/// word does not add an empty item; a one-item list is answered unchanged.
#[test]
fn edge_to_list_of_a_single_character_is_a_one_element_list() {
    yields(r#"to_list("a")"#, "[a]");
    yields(r#"to_list(" a ")"#, "[a]");
    yields("to_list(\"a\\tb\")", "[a, b]");
    yields("to_list([7])", "[7]");
}

/// `to_number` reads a leading sign on a fraction, but it reads a decimal
/// number and nothing else: text written for another radix, or with separators,
/// is refused whole and named rather than read as a prefix.
#[test]
fn edge_to_number_reads_a_signed_fraction_and_refuses_radix_text() {
    yields(r#"to_number("+3")"#, "3");
    yields(r#"to_number(" +3 ")"#, "3");
    yields(r#"to_number("-3.5")"#, "-3.5");
    yields(r#"to_number("-0.0")"#, "0");

    for text in ["0x10", "1_000", "3x"] {
        let source = format!("to_number(\"{text}\")");
        let refusal = message(&fails(&source));
        assert!(
            refusal.contains("Cannot read") && refusal.contains(&format!("'{text}'")),
            "to_number should name the whole text it could not read, `{source}` said: {refusal}"
        );
    }

    // The failure is an error value, not a panic and not a fabricated number,
    // and it names the whole text it refused rather than a prefix.
    let result = redblue::run_source_value("to_number(\"0x10\")");
    assert!(
        result.is_err(),
        "to_number of a radix text should be an error"
    );
    let refusal = message(&result.unwrap_err());
    assert!(
        refusal.contains("Cannot read") && refusal.contains("'0x10'"),
        "to_number should name the whole text it could not read, it said: {refusal}"
    );
}

/// `to_list` splits on every whitespace character, including the carriage
/// return of a CRLF line ending; whitespace-only text is the empty list rather
/// than a list of empty words.
#[test]
fn edge_to_list_splits_crlf_and_a_lone_carriage_return() {
    yields("to_list(\"a\\r\\nb\")", "[a, b]");
    yields("to_list(\"a\\rb\")", "[a, b]");
    yields("to_list(\"a\\n\\nb\")", "[a, b]");
    yields("to_list(\"\\r\\n\")", "[]");
}

/// `to_text` keeps the text of a non-ASCII value and writes nested lists and
/// records in their usual form; `is_record` still says `no` for a nested list
/// and `yes` for a record whose fields are records.
#[test]
fn edge_to_text_and_is_record_keep_unicode_and_nested_values() {
    yields(r#"to_text("é日")"#, "é日");
    yields("to_text([[1], [2]])", "[[1], [2]]");
    yields("to_text({a: [1]})", "{a: [1]}");
    yields("is_record({a: {b: 1}})", "yes");
    yields("is_record([[1]])", "no");
}
