pub mod analyzer;
pub mod bigint;
pub mod bootstrap;
pub mod build;
pub mod bundle;
pub mod bytecode;
pub mod capability;
mod channel;
pub mod cli;
pub mod debug_cli;
pub mod debugger;
pub mod decimal;
pub mod dialect;
pub mod doc;
pub mod doc_server;
mod error;
pub mod failure;
pub mod ffi;
mod fiber;
mod formats;
pub mod formatter;
mod interpreter;
pub mod intrusive;
pub mod lexer;
pub mod linter;
pub mod logging;
pub mod lsp;
pub mod lsp_server;
pub mod manifest;
mod matrix;
pub mod package;
mod parallel;
pub mod parser;
pub mod path;
mod pattern;
pub mod profiler;
pub mod project;
mod random;
pub mod reactor;
pub mod registry;
pub mod repl;
mod runtime;
pub mod scheduler;
pub mod shape;
pub mod statistics;
pub mod stdlib;
mod stream;
pub mod suggest;
pub mod testing;
pub mod tui;
pub mod tz;
pub mod upgrade;
mod value;
pub mod vfs;
pub mod wasm;
pub mod window;

use std::env;
use std::fs;
use std::path::Path;
use std::process;

use crate::lexer::Lexer;
use testing::reporter::Reporter;

pub use error::{Error, LimitKind, Span};
pub use failure::{value_of as failure_value, FailureKind};
pub use lsp::{
    completions, completions_json, diagnostics, diagnostics_in, diagnostics_json,
    diagnostics_to_json, find_references, find_references_json, goto_definition,
    goto_definition_json, textmate_grammar, Definition, DefinitionKind, Diagnostic, Location,
    Severity, GRAMMAR_PATH, LANGUAGE_CONFIG_PATH,
};
// `FunctionValue` is re-exported because it is the payload of the public
// `Value::Function` variant: a caller that matches that variant has to be able
// to name the type it binds.
pub use bytecode::{compile_source, Chunk, Opcode};
pub use interpreter::{
    resolve_max_iterations, resolve_max_iterations_from, resolve_max_steps, resolve_max_steps_from,
    run_isolated, run_isolated_in, run_isolated_in_with_features, run_isolated_with_depth,
    run_isolated_with_depth_in, run_isolated_with_depth_in_hook, run_isolated_with_limits,
    CallContext, Vm, MAX_CALL_DEPTH, MAX_CALL_DEPTH_ENV, MAX_ITERATIONS, MAX_ITERATIONS_ENV,
    MAX_STEPS, MAX_STEPS_ENV, NETWORK_CONNECT_TIMEOUT_SECS, NETWORK_TIMEOUT_SECS,
};
pub use runtime::{ArenaScope, ArenaSlice, RegionArena};
pub use shape::ShapeId;
pub use value::{
    expect_repeat_count, CapturedScope, Fields, FunctionBody, FunctionValue, Shared, Value,
    ValueKind, ValueKindOption, WeakValue,
};

/// Runs the program at `path`.
///
/// The directory holding the program is where its imports are resolved from: its
/// `redblue.manifest` is the one that pins them, and a path an `import` returns
/// is read against it. So `rb run subdir/prog.rb` consults
/// `subdir/redblue.manifest` and opens `subdir/modules/Foo.rb` — the same pins
/// `analyze_in(&program, "subdir")` and `BytecodeVm::new_in("subdir")` are
/// given, so all three agree about one program rather than the first two
/// consulting the program's own manifest and the rest consulting the working
/// directory's.
pub fn run_file(path: &str) -> Result<(), Error> {
    run_file_with_profile(path, stdlib::StdlibProfile::Full)
}

/// [`run_file`] binding `profile`'s standard library.
pub fn run_file_with_profile(path: &str, profile: stdlib::StdlibProfile) -> Result<(), Error> {
    let source = fs::read_to_string(path).map_err(|e| Error::Io(e.to_string()))?;

    run_source_in_with_profile(&source, root_of(path), profile)
}

/// `rb doc --serve [--root <dir>] [--port <n>]` — serves the generated
/// documentation over HTTP until the process is interrupted.
///
/// `--port 0` asks the operating system for a free port and the chosen one is
/// printed, which is what lets a caller run several servers or a test bind an
/// ephemeral port instead of guessing one.
fn doc_serve_args(args: &[String]) -> std::result::Result<(), String> {
    let mut root = std::path::PathBuf::from(".");
    let mut port = 8000u16;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--root" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "`rb doc --serve --root` needs a directory, as in `--root docs`".to_string()
                })?;
                root = std::path::PathBuf::from(value);
                index += 2;
            }
            "--port" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "`rb doc --serve --port` needs a port number, as in `--port 0`".to_string()
                })?;
                port = value.parse::<u16>().map_err(|_| {
                    format!("`--port {value}` is not a port number between 0 and 65535")
                })?;
                index += 2;
            }
            other => {
                return Err(format!(
                    "`rb doc --serve` does not understand `{other}`; \
                     use `--root <dir>` and `--port <n>`"
                ));
            }
        }
    }

    let server = doc_server::DocServer::start(&root, port).map_err(|error| error.to_string())?;
    println!(
        "Serving Redblue documentation for {} at {}",
        root.display(),
        server.url()
    );
    println!("Press Ctrl-C to stop.");
    // SIGINT's default action ends the process; polling keeps `main` from
    // returning and dropping the server while a browser is still reading it,
    // and reports an accept loop that died instead of parking forever on a
    // listener that no longer answers.
    loop {
        if let Some(error) = server.failure() {
            return Err(format!("the documentation server stopped: {error}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The directory a program at `path` resolves its dependencies from: the one
/// holding it.
///
/// `Path::parent` answers `""` for a bare `prog.rb`, which is the working
/// directory written as nothing; `.` is the same answer spelled as a path, and
/// is what everything downstream compares against.
fn root_of(path: &str) -> &Path {
    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Which execution engine runs a program.
///
/// The bytecode VM is the default: it tiers hot loops through OSR/JIT.
/// [`Engine::Interpreter`] is the tree-walking fallback used by
/// `--interpreter` for differential checks and for features that rely on the
/// tree-walker's instrumentation (such as `rb test --coverage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Bytecode,
    Interpreter,
}

/// What `rb run` was asked to do, parsed from the arguments after `run`.
///
/// Every flag has to come ahead of the file: once the path is reached the rest
/// belongs to the program, and `sys.argv()` is how it reads it.
#[derive(Debug)]
struct RunOptions {
    profile: stdlib::StdlibProfile,
    sandbox: capability::Sandbox,
    file: String,
    arguments: Vec<String>,
    engine: Engine,
    leak_verify: bool,
}

/// Environment switch that turns on the exit leak verifier for file runs.
pub const LEAK_VERIFY_ENV: &str = "REDBLUE_LEAK_VERIFY";

fn leak_verify_env_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn leak_verify_requested_from_env() -> bool {
    env::var(LEAK_VERIFY_ENV)
        .map(|value| leak_verify_env_value(&value))
        .unwrap_or(false)
}

/// Parses `rb run`'s arguments.
///
/// Recognises `--profile <core|full>`, `--profile=<core|full>`, `--interpreter`,
/// `--leak-verify` and the six capability flags (`--allow-read`, `--allow-write`,
/// `--allow-net`, `--allow-env`, `--allow-ffi`, `--allow-window`, the first two
/// optionally scoped with `=<path>`). Anything
/// else ahead of the file is refused rather than read as a file path. A known
/// capability spelling written after the file is refused unless the program
/// arguments are introduced by `--`, so a typo cannot silently grant or drop a
/// capability while a program that really takes such an argument can still
/// receive it verbatim.
fn run_options(tokens: &[String]) -> std::result::Result<RunOptions, String> {
    let mut profile = stdlib::StdlibProfile::Full;
    let mut sandbox = capability::Sandbox::default();
    let mut engine = Engine::Bytecode;
    let mut leak_verify = false;
    let mut saw_profile = false;
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if token == "--" {
            index += 1;
            break;
        }
        if !token.starts_with("--") {
            break;
        }
        if token == "--profile" {
            saw_profile = true;
            let Some(value) = tokens.get(index + 1) else {
                return Err("`rb run --profile` needs a profile and a file".to_string());
            };
            profile = stdlib::StdlibProfile::parse(value)?;
            index += 2;
        } else if let Some(value) = token.strip_prefix("--profile=") {
            saw_profile = true;
            profile = stdlib::StdlibProfile::parse(value)?;
            index += 1;
        } else if token == "--interpreter" {
            engine = Engine::Interpreter;
            index += 1;
        } else if token == "--leak-verify" {
            leak_verify = true;
            index += 1;
        } else if token.starts_with("--allow-") {
            sandbox.grant(token)?;
            index += 1;
        } else {
            return Err(format!(
                "`{token}` is not a flag `rb run` knows; it accepts --profile, \
                 --interpreter, --leak-verify, --allow-read, --allow-write, \
                 --allow-net, --allow-env, --allow-ffi and --allow-window"
            ));
        }
    }
    if index >= tokens.len() {
        return Err(if saw_profile {
            "`rb run --profile` needs a profile and a file".to_string()
        } else {
            "`rb run` needs a file to run".to_string()
        });
    }
    let file = tokens[index].clone();
    let mut arguments: Vec<String> = tokens[index + 1..].to_vec();
    let separator = arguments.iter().position(|argument| argument == "--");
    let checked = separator.unwrap_or(arguments.len());
    for argument in &arguments[..checked] {
        if argument == "--profile" || argument.starts_with("--profile=") {
            return Err("`--profile` must come before the file: \
                 rb run --profile <core|full> <file> [args...]"
                .to_string());
        }
        if argument == "--interpreter" {
            return Err("`--interpreter` must come before the file: \
                 rb run --interpreter <file> [args...]"
                .to_string());
        }
        if argument == "--leak-verify" {
            return Err("`--leak-verify` must come before the file: \
                 rb run --leak-verify <file> [args...]"
                .to_string());
        }
        if let Some(flag) = capability_spelling(argument) {
            return Err(format!(
                "`{flag}` must come before the file: rb run {flag} <file> [args...]"
            ));
        }
    }
    if let Some(position) = separator {
        arguments.remove(position);
    }
    Ok(RunOptions {
        profile,
        sandbox,
        file,
        arguments,
        engine,
        leak_verify,
    })
}

/// What `rb test` was asked to do, parsed from the arguments after `test`.
#[derive(Debug)]
struct TestOptions {
    path: Option<String>,
    coverage: bool,
    engine: Engine,
}

/// Parses `rb test`'s arguments.
///
/// Supports `--coverage`, `--interpreter` and an optional path in any order.
/// Unknown flags are refused rather than read as a file path, and a second
/// path is refused so the command never silently drops an argument.
fn test_options(tokens: &[String]) -> std::result::Result<TestOptions, String> {
    let mut path: Option<String> = None;
    let mut coverage = false;
    let mut engine = Engine::Bytecode;
    let mut options_ended = false;
    for token in tokens {
        if !options_ended && token == "--" {
            options_ended = true;
            continue;
        }
        if !options_ended && token == "--coverage" {
            coverage = true;
        } else if !options_ended && token == "--interpreter" {
            engine = Engine::Interpreter;
        } else if !options_ended && token.starts_with('-') && token != "-" {
            return Err(format!(
                "`{token}` is not a flag `rb test` knows; it accepts --coverage and --interpreter"
            ));
        } else if path.is_some() {
            return Err("`rb test` accepts at most one file path".to_string());
        } else {
            path = Some(token.clone());
        }
    }
    Ok(TestOptions {
        path,
        coverage,
        engine,
    })
}

/// `rb profile <file>`'s options.
#[derive(Debug)]
struct ProfileOptions {
    file: String,
    folded: bool,
    sandbox: capability::Sandbox,
    arguments: Vec<String>,
    help: bool,
}

/// Parses `rb profile [--folded] [--allow-*...] <file> [args...]`.
///
/// Every flag has to come ahead of the file, exactly as `rb run` requires:
/// once the path is reached the rest belongs to the program, and `sys.argv()`
/// is how it reads it. `--folded` (or its alias `--flamegraph`) selects
/// folded-stack export instead of the hotspot table, and the six capability
/// flags are parsed into the same [`capability::Sandbox`] `rb run` builds, so a
/// profiled program runs under exactly the authority it was granted. `--`
/// introduces program arguments, and `-h` / `--help` ahead of the file asks for
/// the CLI help rather than a profile.
fn profile_args(rest: &[String]) -> std::result::Result<ProfileOptions, String> {
    let mut folded = false;
    let mut sandbox = capability::Sandbox::default();
    let mut help = false;
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token == "--" {
            index += 1;
            break;
        }
        if !token.starts_with('-') || token == "-" {
            break;
        }
        if token == "-h" || token == "--help" {
            help = true;
            index += 1;
            continue;
        }
        if token == "--folded" || token == "--flamegraph" {
            folded = true;
            index += 1;
            continue;
        }
        if token.starts_with("--allow-") {
            sandbox.grant(token)?;
            index += 1;
            continue;
        }
        return Err(format!("rb profile does not take {token}"));
    }

    // `--help` needs no file: it answers the same help every other command
    // does instead of being refused as a flag `rb profile` does not take.
    if help {
        return Ok(ProfileOptions {
            file: String::new(),
            folded,
            sandbox,
            arguments: Vec::new(),
            help,
        });
    }

    if index >= rest.len() {
        return Err("rb profile needs a file to profile".to_string());
    }
    let file = rest[index].clone();
    let mut arguments: Vec<String> = rest[index + 1..].to_vec();
    // A profile or capability flag written after the file is refused rather
    // than silently handed to the program, exactly as `rb run` refuses
    // `--profile` there. A program that really takes such an argument can
    // still receive it after `--`.
    let separator = arguments.iter().position(|argument| argument == "--");
    let checked = separator.unwrap_or(arguments.len());
    for argument in &arguments[..checked] {
        if argument == "--folded" || argument == "--flamegraph" {
            return Err("`--folded` must come before the file: \
                 rb profile [--folded] <file> [args...]"
                .to_string());
        }
        if let Some(flag) = capability_spelling(argument) {
            return Err(format!(
                "`{flag}` must come before the file: rb profile {flag} <file> [args...]"
            ));
        }
    }
    if let Some(position) = separator {
        arguments.remove(position);
    }
    Ok(ProfileOptions {
        file,
        folded,
        sandbox,
        arguments,
        help,
    })
}

/// Renders the finished report in the requested format, or `None` when the
/// profiler was never started.
///
/// A missing profiler is not a zero-work run: the two are distinct so a failed
/// interpreter start cannot print a fabricated all-zero table in its place.
fn render_profile(report: Option<&crate::profiler::ProfileReport>, folded: bool) -> Option<String> {
    report.map(|report| {
        if folded {
            report.render_folded()
        } else {
            report.render_table()
        }
    })
}

/// Runs the program at `path` under deterministic profiling, always writes the
/// requested profile output to stderr (even when the target fails part way), and
/// returns the target's failure so the caller can report it and exit non-zero.
///
/// The report goes to stderr, never stdout. The profiled program owns stdout
/// with its own `say` output, and a folded stack is only usable by a
/// flamegraph tool if every line of the stream it is read from is
/// `stack count` — mixing the program's text into that stream breaks the
/// parser on any program that prints.
fn profile_command(path: &str, folded: bool) -> std::result::Result<(), String> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(e) => return Err(Error::Io(e.to_string()).to_string()),
    };

    let root = root_of(path);
    logging::reset();
    let tokens = match Lexer::tokenize(&source) {
        Ok(tokens) => tokens,
        Err(e) => return Err(e.render(&source, Some(path))),
    };
    let program = match parser::parse(tokens) {
        Ok(program) => program,
        Err(e) => return Err(e.render(&source, Some(path))),
    };
    if let Err(e) = analyzer::analyze_in(&program, root) {
        return Err(e.render(&source, Some(path)));
    }

    let (mut vm, result) = interpreter::run_isolated_in_with_profile_profiled(
        &program,
        root,
        stdlib::StdlibProfile::Full,
    );
    // No profiler means the interpreter never started (the sized thread could
    // not be reserved). Printing an all-zero report there would be a fabricated
    // result indistinguishable from a genuine zero-work run, so say why the
    // profile is missing instead.
    match render_profile(vm.take_profile_report().as_ref(), folded) {
        Some(text) => eprint!("{text}"),
        None => eprintln!("Profiling unavailable: the interpreter did not start"),
    }

    match result {
        Ok(_) => Ok(()),
        Err(e) => Err(e.render(&source, Some(path))),
    }
}

#[cfg(test)]
mod run_engine_tests {
    use super::*;

    fn tokens(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn edge_run_options_default_to_bytecode_and_accept_interpreter() {
        let default = run_options(&tokens(&["program.rbl"])).expect("a plain file should parse");
        assert_eq!(
            default.engine,
            Engine::Bytecode,
            "rb run must default to the tiered bytecode VM"
        );
        let fallback = run_options(&tokens(&["--interpreter", "program.rbl"]))
            .expect("--interpreter before the file should parse");
        assert_eq!(
            fallback.engine,
            Engine::Interpreter,
            "--interpreter must select the tree-walking VM"
        );
        assert_eq!(fallback.file, "program.rbl");
    }

    #[test]
    fn edge_run_options_refuse_interpreter_after_file_unless_separated() {
        let error = run_options(&tokens(&["program.rbl", "--interpreter"]))
            .expect_err("an engine flag after the file must be refused");
        assert!(
            error.contains("--interpreter") && error.contains("before the file"),
            "the refusal must name the flag and its position: {error}"
        );
        let passed = run_options(&tokens(&["program.rbl", "--", "--interpreter"]))
            .expect("a separator must pass the flag to the program");
        assert_eq!(passed.arguments, vec!["--interpreter".to_string()]);
        let missing = run_options(&tokens(&["--interpreter"]))
            .expect_err("--interpreter without a file must be refused");
        assert!(
            missing.contains("needs a file"),
            "missing file refusal should mention the file: {missing}"
        );
    }

    #[test]
    fn edge_run_options_accepts_leak_verify_before_file_and_refuses_it_after() {
        let parsed = run_options(&tokens(&["--leak-verify", "program.rbl"]))
            .expect("--leak-verify before the file should parse");
        assert!(
            parsed.leak_verify,
            "--leak-verify must opt into the verifier"
        );
        let default = run_options(&tokens(&["program.rbl"])).expect("a plain file should parse");
        assert!(!default.leak_verify, "the verifier must stay opt-in");

        let error = run_options(&tokens(&["program.rbl", "--leak-verify"]))
            .expect_err("--leak-verify after the file must be refused");
        assert!(
            error.contains("--leak-verify") && error.contains("before the file"),
            "the refusal must name the flag and its position: {error}"
        );
        let passed = run_options(&tokens(&["program.rbl", "--", "--leak-verify"]))
            .expect("a separator must pass the flag to the program");
        assert_eq!(passed.arguments, vec!["--leak-verify".to_string()]);
        assert!(!passed.leak_verify);
    }

    #[test]
    fn edge_leak_verify_env_value_accepts_only_truthy_spellings() {
        for truthy in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(leak_verify_env_value(truthy), "{truthy:?} must enable");
        }
        for falsey in ["", "0", "false", "no", "off", "maybe"] {
            assert!(!leak_verify_env_value(falsey), "{falsey:?} must not enable");
        }
    }

    #[test]
    fn edge_file_run_propagates_concurrent_leak_verifier_refusal() {
        // Opening a leak window snapshots the indirect side table; serialize
        // with unit tests that deliberately imbalance it while holding the
        // indirect-table lock, so the baseline cannot observe a test fixture.
        let _indirect_table = value::lock_indirect_table_tests();
        let dir = std::path::Path::new("target/tmp/phase341");
        std::fs::create_dir_all(dir).expect("scratch directory");
        let path = dir.join("concurrent_leak_window.rbl");
        std::fs::write(&path, "say 1\n").expect("write scratch program");
        let path = path.to_string_lossy().into_owned();

        let owner = value::LeakVerification::start().expect("owner window should open");
        let outcome = std::thread::spawn(move || {
            run_file_with_diagnostic_and_profile_with_leak(
                &path,
                stdlib::StdlibProfile::Full,
                Engine::Interpreter,
                true,
            )
        })
        .join()
        .expect("runner thread should finish");
        drop(owner);

        let error = outcome.expect_err("a concurrent verifier window must be refused");
        assert!(
            error.contains("leak verifier:") && error.contains("LeakVerification window"),
            "the concurrent-window refusal must be surfaced by the file-run helper: {error}"
        );
    }

    #[test]
    fn edge_test_options_default_to_bytecode_and_parse_coverage_and_interpreter() {
        let default = test_options(&tokens(&[])).expect("bare rb test options should parse");
        assert_eq!(default.engine, Engine::Bytecode);
        assert_eq!(default.path, None);
        assert!(!default.coverage);

        let both = test_options(&tokens(&["--coverage", "suite.rbl", "--interpreter"]))
            .expect("flags in any order should parse");
        assert_eq!(both.engine, Engine::Interpreter);
        assert_eq!(both.path.as_deref(), Some("suite.rbl"));
        assert!(both.coverage);
    }

    #[test]
    fn edge_test_options_refuse_unknown_flags_and_extra_paths() {
        let unknown =
            test_options(&tokens(&["--bogus"])).expect_err("an unknown flag must be refused");
        assert!(
            unknown.contains("--bogus") && unknown.contains("--coverage"),
            "the refusal should name the flag and accepted flags: {unknown}"
        );
        let extra = test_options(&tokens(&["first.rbl", "second.rbl"]))
            .expect_err("a second path must be refused");
        assert!(
            extra.contains("at most one file path"),
            "the refusal should explain the extra path: {extra}"
        );
    }
}

#[cfg(test)]
mod profile_cli_tests {
    use super::*;

    #[test]
    fn edge_profile_args_rejects_unknown_flag_and_missing_file() {
        let unknown = vec!["--bogus".to_string(), "program.rb".to_string()];
        let missing = Vec::new();
        assert!(
            profile_args(&unknown).is_err(),
            "an unknown profile flag must be refused"
        );
        assert!(
            profile_args(&missing).is_err(),
            "rb profile without a file must be refused"
        );
    }

    #[test]
    fn profile_args_accepts_folded_before_the_file_and_refuses_it_after() {
        let before = vec!["--folded".to_string(), "program.rb".to_string()];
        let after = vec!["program.rb".to_string(), "--folded".to_string()];
        let from_before = profile_args(&before).expect("folded before file should parse");
        assert!(
            from_before.folded,
            "a leading --folded selects folded stacks"
        );
        assert_eq!(from_before.file, "program.rb");

        let error = profile_args(&after)
            .expect_err("a profile flag after the file must be refused, not read as an argument");
        assert!(
            error.contains("--folded") && error.contains("before the file"),
            "the refusal must name the flag and where it belongs: {error}"
        );
    }

    #[test]
    fn edge_profile_args_parses_capability_flags_like_run() {
        let tokens = vec![
            "--allow-read".to_string(),
            "--allow-write=data".to_string(),
            "program.rb".to_string(),
        ];
        let options = profile_args(&tokens).expect("capability flags should parse");
        assert!(
            !options.sandbox.is_empty(),
            "naming a capability must engage the sandbox"
        );
        assert_eq!(options.file, "program.rb");

        let after = vec!["program.rb".to_string(), "--allow-read".to_string()];
        let error =
            profile_args(&after).expect_err("a capability flag after the file must be refused");
        assert!(
            error.contains("--allow-read") && error.contains("before the file"),
            "the refusal must name the capability and where it belongs: {error}"
        );
    }

    #[test]
    fn edge_profile_args_keeps_help_after_the_file_for_the_program() {
        for flag in ["--help", "-h"] {
            let tokens = vec!["program.rb".to_string(), flag.to_string()];
            let options = profile_args(&tokens)
                .unwrap_or_else(|e| panic!("`program.rb {flag}` should parse, got {e}"));
            assert!(
                !options.help,
                "a help flag after the file belongs to the program, not the CLI"
            );
            assert_eq!(
                options.arguments,
                vec![flag.to_string()],
                "the program must receive {flag} in sys.argv()"
            );
        }
    }

    #[test]
    fn profile_args_accepts_the_flamegraph_alias() {
        let alias = vec!["--flamegraph".to_string(), "program.rb".to_string()];
        let options = profile_args(&alias).expect("the documented alias should parse");
        assert!(options.folded, "--flamegraph must select folded stacks");
        assert_eq!(options.file, "program.rb");
    }

    #[test]
    fn edge_profile_args_passes_program_arguments_with_and_without_separator() {
        let separated = vec![
            "program.rb".to_string(),
            "--".to_string(),
            "a".to_string(),
            "--b".to_string(),
        ];
        let positional = vec!["program.rb".to_string(), "a".to_string(), "b".to_string()];
        let separated = profile_args(&separated).expect("`file -- a --b` should parse");
        let positional = profile_args(&positional).expect("`file a b` should parse");

        assert_eq!(separated.file, "program.rb");
        assert_eq!(
            separated.arguments,
            vec!["a".to_string(), "--b".to_string()],
            "every token after `--` goes to the program, even flag-shaped ones"
        );
        assert_eq!(positional.file, "program.rb");
        assert_eq!(
            positional.arguments,
            vec!["a".to_string(), "b".to_string()],
            "tokens after the file are program arguments too"
        );
    }

    #[test]
    fn edge_profile_args_help_needs_no_file_and_is_not_an_error() {
        for flag in ["--help", "-h"] {
            let options = profile_args(&[flag.to_string()])
                .unwrap_or_else(|e| panic!("{flag} should be accepted, got {e}"));
            assert!(options.help, "{flag} must ask for the help text");
        }
    }

    #[test]
    fn edge_render_profile_does_not_fabricate_a_report_when_absent() {
        assert_eq!(
            render_profile(None, false),
            None,
            "a missing profiler must not become an all-zero hotspot table"
        );
        assert_eq!(
            render_profile(None, true),
            None,
            "a missing profiler must not become empty folded output"
        );

        let zero = crate::profiler::Profiler::new().report();
        let table = render_profile(Some(&zero), false).expect("a real zero-work report renders");
        assert!(
            table.starts_with("Profile:"),
            "a genuine zero-work run still prints its header:\n{table}"
        );
    }
}

/// The capability flag `argument` spells, if it is one `rb run` itself parses.
///
/// Only the exact capability names are reserved after the file: an ordinary
/// program argument that merely begins `--allow-` (a user flag such as
/// `--allow-colour`) is passed through to `sys.argv()` untouched.
fn capability_spelling(argument: &str) -> Option<&str> {
    let name = argument
        .split_once('=')
        .map_or(argument, |(name, _value)| name);
    matches!(
        name,
        "--allow-read"
            | "--allow-write"
            | "--allow-net"
            | "--allow-env"
            | "--allow-ffi"
            | "--allow-window"
    )
    .then_some(name)
}

/// Runs `path` and, when it fails, renders the source line and caret for the
/// failure next to the message. This is the default CLI path: the bytecode VM
/// with OSR/JIT tiering.
fn run_file_with_diagnostic(path: &str) -> std::result::Result<(), String> {
    run_file_with_diagnostic_and_profile(path, stdlib::StdlibProfile::Full, Engine::Bytecode)
}

fn run_file_with_diagnostic_and_profile(
    path: &str,
    profile: stdlib::StdlibProfile,
    engine: Engine,
) -> std::result::Result<(), String> {
    run_file_with_diagnostic_and_profile_with_leak(
        path,
        profile,
        engine,
        leak_verify_requested_from_env(),
    )
}

fn run_file_with_diagnostic_and_profile_with_leak(
    path: &str,
    profile: stdlib::StdlibProfile,
    engine: Engine,
    leak_verify: bool,
) -> std::result::Result<(), String> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(e) => return Err(Error::Io(e.to_string()).to_string()),
    };

    if !leak_verify {
        return run_source_in_with_profile_engine(&source, root_of(path), profile, engine)
            .map_err(|e| e.render(&source, Some(path)));
    }
    let verification = match value::LeakVerification::start() {
        Ok(verification) => verification,
        Err(error) => return Err(format!("leak verifier: {error}")),
    };
    let outcome = run_source_in_with_profile_engine(&source, root_of(path), profile, engine)
        .map_err(|e| e.render(&source, Some(path)));
    value::collect_cycles();
    let report = verification.finish();
    match (outcome, report) {
        (Ok(()), Ok(_)) => Ok(()),
        (Ok(()), Err(report)) => {
            // A detected leak is a verifier failure, so it must not be
            // swallowed even if the program asked for a clean exit status.
            runtime::take_requested_exit();
            Err(report
                .failure_message()
                .unwrap_or_else(|| "Memory leak detected at exit".to_string()))
        }
        (Err(rendered), Ok(_)) => Err(rendered),
        (Err(rendered), Err(report)) => {
            runtime::take_requested_exit();
            let leak = report
                .failure_message()
                .unwrap_or_else(|| "Memory leak detected at exit".to_string());
            Err(format!("{rendered}\n{leak}"))
        }
    }
}

fn report(rendered: &str) -> ! {
    // `sys.exit` requests a process status rather than a diagnostic, so the
    // code the program named is what the process exits with — including `0`.
    // Checking before the message is what keeps a deliberate exit from printing
    // an `Error:` line and being reported as a failure.
    if let Some(code) = runtime::take_requested_exit() {
        process::exit(code);
    }
    eprintln!("Error: {}", rendered);
    process::exit(1);
}

pub fn run_source(source: &str) -> Result<(), Error> {
    run_source_in(source, Path::new("."))
}

/// The whole pipeline on `source`, resolved from `root`.
///
/// [`run_source`] is this against the working directory. `root` is the directory
/// the program lives in, so a program given as text — a REPL line, a snippet in
/// a test, a host embedding the interpreter — can still be resolved against the
/// manifest that belongs to it rather than against wherever the process is.
pub fn run_source_in(source: &str, root: &Path) -> Result<(), Error> {
    run_source_in_with_profile(source, root, stdlib::StdlibProfile::Full)
}

/// [`run_source_in`] binding `profile`'s standard library.
///
/// The analyzer still knows every name the language publishes, so a call into a
/// module the profile omits reaches the VM and is refused there by the module's
/// name. That is the clearer failure: `Unknown variable 'csv'` would blame the
/// program for a name the language has, and leave the profile selection that
/// took it away unmentioned.
pub fn run_source_in_with_profile(
    source: &str,
    root: &Path,
    profile: stdlib::StdlibProfile,
) -> Result<(), Error> {
    run_source_in_with_profile_engine(source, root, profile, Engine::Interpreter)
}

/// [`run_source_in_with_profile`] selecting the execution engine.
///
/// The CLI uses [`Engine::Bytecode`] by default and `--interpreter` selects the
/// tree-walking VM. Both paths share the same lexer, parser and analyzer, and
/// a diagnostics-producing failure is returned as the same [`Error`] so the
/// caller renders identical spans and messages.
pub fn run_source_in_with_profile_engine(
    source: &str,
    root: &Path,
    profile: stdlib::StdlibProfile,
    engine: Engine,
) -> Result<(), Error> {
    logging::reset();
    let tokens = Lexer::tokenize(source)?;
    let ast = parser::parse(tokens)?;
    analyzer::analyze_in(&ast, root)?;

    match engine {
        Engine::Interpreter => {
            let (_vm, result) = interpreter::run_isolated_in_with_profile(&ast, root, profile);
            result.map(|_| ())
        }
        Engine::Bytecode => {
            let chunk = bytecode::compile_program(&ast)?;
            // A program wholly inside the verified native subset runs in one
            // native image, including recursive helpers that have no loop for
            // OSR to tier. The native image has no profile dispatch, so only
            // the full profile may take it; a restricted profile goes straight
            // to the bytecode VM that enforces its module refusals. The native
            // subset is pure except for buffered `say` lines: it cannot call
            // module builtins, and a runtime failure or trap discards the
            // buffered output, so replaying the program through the tiered
            // bytecode VM after a failed native attempt cannot duplicate an
            // effect or emit a pre-trap line twice. On success the native path
            // owns the output budget check and flush; when it declines or fails,
            // the bytecode VM owns diagnostics and limits on the fallback path.
            if profile == stdlib::StdlibProfile::Full {
                if let Ok(program) = bytecode::jit::compile_chunk(&chunk) {
                    if !program.machine_code().is_empty() {
                        if let Ok(output) = program.run(&[]) {
                            if bytecode::vm::buffered_output_within_limit(&output.output) {
                                for line in output.output {
                                    crate::wasm::emit(&format!("{line}\n"));
                                }
                                return Ok(());
                            }
                        }
                    }
                }
            }
            let mut vm = bytecode::vm::BytecodeVm::new_tiered_in_with_profile(root, profile);
            vm.run(&chunk).map(|_| ())
        }
    }
}

/// The whole pipeline on `source` — lexer, parser, analyzer, then the VM — and
/// the value of its last statement.
///
/// [`run_source`] is the same pipeline and reports only whether it succeeded.
/// This returns what the program evaluated to, so a caller can assert on a run
/// that went through the analyzer rather than around it: a test that skips the
/// analyzer cannot fail on what the analyzer refuses.
pub fn run_source_value(source: &str) -> Result<Value, Error> {
    run_source_value_in(source, Path::new("."))
}

/// [`run_source_value`] against `root` — see [`run_source_in`].
pub fn run_source_value_in(source: &str, root: &Path) -> Result<Value, Error> {
    run_source_value_in_with_profile(source, root, stdlib::StdlibProfile::Full)
}

/// [`run_source_value_in`] binding `profile`'s standard library.
///
/// The value-returning counterpart of [`run_source_in_with_profile`]: it runs
/// through the analyzer, so a call into a module the profile omits is refused,
/// and returns what the program evaluated to rather than only whether it ran.
pub fn run_source_value_in_with_profile(
    source: &str,
    root: &Path,
    profile: stdlib::StdlibProfile,
) -> Result<Value, Error> {
    // A program starts from the documented defaults. The configuration is
    // thread-local: this reset reaches the inline wasm path, and the interpreter
    // resets again on the thread it actually runs the program on, so a native
    // run cannot inherit an earlier program's threshold, destination or
    // timestamp mode.
    logging::reset();
    let tokens = Lexer::tokenize(source)?;
    let ast = parser::parse(tokens)?;
    analyzer::analyze_in(&ast, root)?;

    let (_vm, result) = interpreter::run_isolated_in_with_profile(&ast, root, profile);
    result
}

pub fn run_repl() {
    let mut repl = repl::Repl::new();
    repl.run();
}

/// Rejects a run that executed nothing, whichever form of `rb test` asked for
/// it. A file or project that defines no `test` blocks — or whose only markers
/// are skips — has verified nothing, so it must not exit 0. A skip increments
/// `total`, so the count of tests that actually ran is `passed + failed`.
fn reject_zero_test_run(results: &testing::TestResults, location: &str) -> Result<(), Error> {
    if results.passed + results.failed == 0 {
        // A skip still increments `total`, so "nothing was defined" is the
        // wrong story when the suite did define tests and skipped all of them.
        if results.total > 0 && results.skipped == results.total {
            return Err(Error::Io(format!(
                "No tests were run in '{}' ({} skipped)",
                location, results.skipped
            )));
        }
        return Err(Error::Io(format!(
            "No tests were defined in '{}'",
            location
        )));
    }
    Ok(())
}

pub fn run_test(path: Option<&str>) -> Result<(), Error> {
    run_test_with_coverage(path, false)
}

/// Runs a test file or project, optionally collecting statement and branch
/// coverage and printing a per-file summary.
pub fn run_test_with_coverage(path: Option<&str>, coverage: bool) -> Result<(), Error> {
    run_test_with_options(path, coverage, Engine::Bytecode)
}

/// Runs a test file or project with an explicit coverage flag and execution
/// engine. `rb test` defaults to the tiered bytecode VM; `--interpreter`
/// selects the tree-walker, and coverage collection uses the tree-walker's
/// instrumentation regardless of engine.
pub fn run_test_with_options(
    path: Option<&str>,
    coverage: bool,
    engine: Engine,
) -> Result<(), Error> {
    match path {
        Some(p) => {
            let mut harness = testing::TestHarness::new();
            harness.set_engine(engine);
            if coverage {
                harness.enable_coverage();
            }
            harness.run_file(p)?;
            let results = harness.results();
            if coverage {
                print_coverage(harness.coverage_reports());
            }
            // The explicit-path form shares the zero-execution guard with the
            // project form: a file with no `test` blocks is not a passing suite.
            // Coverage is printed first so `--coverage` still reports what it
            // measured before the guard turns the run into an error.
            reject_zero_test_run(&results, p)?;
            // Report the failures and exit non-zero. Without this a failing
            // `expect` printed only a dot/F and still exited 0.
            testing::PrettyReporter::new().report(&results);
        }
        None => {
            // Bare `rb test` is about the project the caller is standing in,
            // not about whichever `tests/` happens to be in the working
            // directory. Test-root discovery finds the nearest manifest or
            // package root at or above the working directory, so `rb test`
            // from `src/` still runs the project's own suite and a package
            // rooted by `rb.toml`/`package.json` runs without a manifest.
            let cwd = env::current_dir().map_err(|error| {
                Error::Io(format!("Cannot read the working directory: {error}"))
            })?;
            let root = project::find_test_root(&cwd).ok_or_else(|| {
                Error::Runtime(
                    "No Redblue project found here: run `rb new <name>` to create one".to_string(),
                    Span::unknown(),
                )
            })?;
            project::check_project_root(&root)?;

            let tests = project::tests_dir(&root);
            let test_files = testing::find_test_files(&tests)?;
            if test_files.is_empty() {
                return Err(Error::Io(format!(
                    "No Redblue test files found in '{}'",
                    tests.display()
                )));
            }

            // Run the listing this command already collected. Calling
            // `run_tests_in` here would walk the whole tree again and could even
            // disagree with the emptiness check if a file changed between walks.
            let (results, reports) =
                testing::run_test_files_with_options(&test_files, engine, coverage)?;
            if coverage {
                print_coverage(&reports);
            }
            // A run that executed nothing is not a passing suite. A `tests/`
            // holding only comment-only or empty `.rb` files passes the
            // file-count check above but defines no `test` blocks, and a zero
            // failure count would otherwise let the process exit 0 having
            // verified nothing. Coverage is printed first so `--coverage` still
            // reports what it measured before the guard turns the run into an
            // error, matching the explicit-path form.
            reject_zero_test_run(&results, &tests.display().to_string())?;
            println!("Tests run: {}", results.total);
            println!("Passed: {}", results.passed);
            println!("Failed: {}", results.failed);
            if results.failed > 0 {
                // The counts alone do not say which test failed or why. The
                // same reporter the explicit-path form uses prints the failure
                // detail and exits non-zero.
                testing::PrettyReporter::new().report(&results);
            }
        }
    }

    Ok(())
}

/// Prints the per-file coverage summary. A run that measured no files says so
/// rather than printing an empty heading.
fn print_coverage(reports: &[testing::CoverageReport]) {
    println!();
    if reports.is_empty() {
        println!("Coverage: no test files were measured");
        return;
    }
    println!("Coverage:");
    for report in reports {
        print!("{}", report);
    }
}

/// Whether an `rb update ...` invocation is the package command rather than
/// the self-updater alias.
///
/// `--check`, `--version`, `--help` and any unknown flag stay on the
/// self-updater path so a typo is refused by the updater's parser and the
/// documented `rb update` alias for `rb upgrade` keeps working. Package flags
/// select the package path; a bare `rb update` does so only inside a Redblue
/// project so running it outside one still self-updates. A positional argument
/// on its own stays on the self-updater path as well, while once package flags
/// are present it is left for the package parser's named argument-shape error.
/// A bare `--` selects the package path only when an argument follows it, and
/// `--registry`/`--cache` do so only when their directory value is present and
/// does not itself look like a flag.
fn update_is_package_invocation(rest: &[String], in_project: impl FnOnce() -> bool) -> bool {
    let mut explicit_package = false;
    let mut index = 0;
    while index < rest.len() {
        let argument = &rest[index];
        if argument == "--" {
            return index + 1 < rest.len();
        }
        if matches!(
            argument.as_str(),
            "--registry"
                | "--cache"
                | "--trusted-key"
                | "--trust-key"
                | "--trusted-keys"
                | "--trusted-keys-file"
        ) {
            if index + 1 < rest.len() && !rest[index + 1].starts_with('-') {
                explicit_package = true;
                index += 2;
                continue;
            }
            return false;
        }
        if argument.starts_with("--registry=")
            || argument.starts_with("--cache=")
            || argument.starts_with("--trusted-key=")
            || argument.starts_with("--trust-key=")
            || argument.starts_with("--trusted-keys=")
            || argument.starts_with("--trusted-keys-file=")
        {
            explicit_package = true;
            index += 1;
            continue;
        }
        if argument == "--offline" || argument == "--frozen" {
            explicit_package = true;
            index += 1;
            continue;
        }
        if matches!(argument.as_str(), "--check" | "--help" | "-h" | "--version")
            || argument.starts_with("--version=")
        {
            return false;
        }
        if argument.starts_with('-') && argument != "-" {
            return false;
        }
        if !explicit_package {
            return false;
        }
        index += 1;
    }
    explicit_package || in_project()
}

pub fn run_cli() {
    let args: Vec<String> = env::args().collect();
    // A `rb build --target <host>` executable is this binary with a compiled
    // program appended to it. Running it must run that program rather than the
    // CLI, so the trailer is checked before any command dispatch.
    if let Some(outcome) = build::run_embedded_program() {
        if let Err(rendered) = outcome {
            report(&rendered);
        }
        return;
    }

    // Only a bare interactive start (the REPL) checks for a newer release,
    // at most once per TTL. `rb run file.rb`, `rb test` and every other
    // subcommand stay silent so a script or CI job never pays the network
    // check or sees the notice.
    if args.len() == 1 {
        upgrade::maybe_notify();
    }

    // Package lifecycle commands are matched on the command word rather than
    // on an argument count, because `--registry`, `--cache` and an optional
    // version make the count arbitrary. `rb update` stays the self-updater
    // outside a project and for `--check`/`--version`/`--help` or any unknown
    // flag; inside a Redblue project (or with package flags) it re-resolves the
    // project's package dependencies.
    let update_rest = args.get(2..).unwrap_or(&[]);
    let update_in_project = || {
        env::current_dir()
            .ok()
            .and_then(|cwd| project::find_project_root(&cwd))
            .is_some()
    };
    let package_command: Option<&[String]> = match args.get(1).map(String::as_str) {
        Some("install" | "add" | "remove" | "search" | "tree" | "publish" | "audit") => {
            Some(&args[1..])
        }
        Some("pkg") => Some(&args[2..]),
        Some("update") if update_is_package_invocation(update_rest, update_in_project) => {
            Some(&args[1..])
        }
        _ => None,
    };
    if let Some(package_args) = package_command {
        match package::run(package_args) {
            Ok(output) => {
                if !output.is_empty() {
                    print!("{output}");
                }
            }
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        return;
    }

    // `rb test [--coverage] [--interpreter] [<file>]` — one parser handles
    // every flag order. It must run before the plain `3` arm, which would read
    // `--coverage` or `--interpreter` as a file name.
    if args.get(1).map(String::as_str) == Some("test") {
        match test_options(&args[2..]) {
            Ok(options) => {
                if let Err(e) =
                    run_test_with_options(options.path.as_deref(), options.coverage, options.engine)
                {
                    eprintln!("Error: {}", e);
                    process::exit(1);
                }
            }
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        return;
    }

    match args.len() {
        1 => run_repl(),
        n if n >= 2 && (args[1] == "upgrade" || args[1] == "update") => {
            if let Err(message) = upgrade::run(&args[2..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        n if n >= 2 && args[1] == "profile" => match profile_args(&args[2..]) {
            Ok(options) => {
                if options.help {
                    print_help();
                } else {
                    runtime::set_program_args(options.arguments);
                    // `rb profile` grants the same authority `rb run` does:
                    // install the parsed sandbox before the program starts and
                    // put back whatever was there afterwards, so profiling a
                    // program that reads a file behaves exactly like running it.
                    let previous = capability::take();
                    if !options.sandbox.is_empty() {
                        capability::install(options.sandbox);
                    }
                    let outcome = profile_command(&options.file, options.folded);
                    capability::restore(previous);
                    if let Err(rendered) = outcome {
                        report(&rendered);
                    }
                }
            }
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        },
        2 => {
            let cmd = &args[1];
            match cmd.as_str() {
                "help" | "--help" | "-h" => print_help(),
                "version" | "--version" | "-v" => print_version(),
                // Bare `rb new` names no project, and guessing one would create
                // a directory the caller did not ask for.
                "new" => {
                    eprintln!("Error: `rb new` needs a project name, as in `rb new hello`");
                    process::exit(1);
                }
                "grammar" => print!("{}", textmate_grammar()),
                "lsp" => {
                    if let Err(message) = lsp_server::run_stdio() {
                        eprintln!("Error: {}", message);
                        process::exit(1);
                    }
                }
                "keywords" => {
                    for keyword in Lexer::keywords() {
                        println!("{}", keyword);
                    }
                }
                // The ecosystem asks "does this build support the capabilities
                // my package needs?" before it dispatches work. Answering with
                // one stable identifier per line is cheap and machine-readable;
                // before this arm the word fell through to the file-runner and
                // exited 1 with an Io error about a file named `features`.
                "features" => {
                    for feature in cli::wave1_features() {
                        println!("{}", feature);
                    }
                }
                // `rb doc` with no file cannot guess which API to document, and
                // reading a file literally named `doc` would report an Io error
                // about the wrong thing. Say what the command needs instead.
                "doc" => {
                    eprintln!("Error: `rb doc` needs a file, as in `rb doc modules/MathUtils.rb`");
                    process::exit(1);
                }
                // `rb bootstrap` with no output directory. It has to be named
                // here, in the arm that treats an unknown name as a file to
                // run: without this arm it fell through to the file-runner,
                // tried to read `bootstrap` — a directory in a checkout — and
                // exited 1 with `Is a directory`, which is the exact failure the
                // command exists to remove. The `3 if` arm below handles the
                // one-positional form; this is the same command with the
                // output directory defaulted to `target/bootstrap`.
                "bootstrap" => {
                    if let Err(message) = bootstrap_args(&[]) {
                        eprintln!("Error: {}", message);
                        process::exit(1);
                    }
                }
                // `rb build` with no source. Without this arm the name falls
                // through to the file-runner and reports an Io error about a
                // file literally named `build`.
                "build" => {
                    if let Err(message) = build::build_command(&[]) {
                        eprintln!("Error: {}", message);
                        process::exit(1);
                    }
                }
                // `rb bundle` with no entry. Without this arm the name falls
                // through to the file-runner and tries to run a file literally
                // named `bundle`, reporting an Io error instead of the usage.
                "bundle" => {
                    eprintln!(
                        "Error: `rb bundle` needs an entry file, as in `rb bundle main.rb -o bundle.rb`"
                    );
                    process::exit(1);
                }
                // `rb disasm` with no path. Without this arm the name falls
                // through to the file-runner and tries to execute a file
                // literally named `disasm`, reporting an Io error instead of
                // the usage. The `3` arm below handles the file form.
                "dis" => {
                    eprintln!("Error: `rb dis` needs a bytecode file, as in `rb dis hello.rbc`");
                    process::exit(1);
                }
                "disasm" => {
                    eprintln!(
                        "Error: `rb disasm` needs a .rb or .rbc file, as in `rb disasm hello.rb`"
                    );
                    process::exit(1);
                }
                _ => {
                    if let Err(rendered) = run_file_with_diagnostic(cmd) {
                        report(&rendered);
                    }
                }
            }
        }
        // `rb debug <file> [--break <line>]...` — matched before the `3` arm,
        // which would otherwise read `debug` as the file to run and print the
        // help text for `rb debug foo.rb`.
        n if n >= 3 && args[1] == "debug" => match debug_args(&args[2..]) {
            Ok((path, breakpoints)) => {
                if let Err(rendered) = debug_cli::run(&path, &breakpoints) {
                    eprintln!("Error: {}", rendered);
                    process::exit(1);
                }
            }
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        },
        // `rb bundle <entry> [-o <out>]` — matched on the command name alone
        // rather than on an argument count, because `-o` makes the count
        // arbitrary. It comes before the `3` arm, which would otherwise read
        // the entry as the file to run.
        n if n >= 3 && args[1] == "bundle" => {
            if let Err(message) = bundle_args(&args[2..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        // `rb format [--style=english|terse] [--check] <file>` — one parser
        // for every flag combination, so `--style=terse --check` works in any
        // order. Matched before the `3` and `4` arms, which could only spell
        // one fixed argument list each.
        n if n >= 3 && args[1] == "format" => match format_args(&args[2..]) {
            Ok(options) => match fs::read_to_string(&options.path) {
                Ok(source) => {
                    let formatted = format_command(&source, &options);
                    match formatted {
                        Ok(formatted) => {
                            if options.check {
                                if formatter::needs_reformat(&source, &formatted) {
                                    println!("File would be reformatted");
                                    process::exit(1);
                                }
                            } else {
                                print!("{}", formatted);
                            }
                        }
                        Err(e) => {
                            eprintln!("Format error: {}", e);
                            process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("Error reading file: {}", e);
                    process::exit(1);
                }
            },
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        },
        // `rb build [--target <triple>] [-o <out>] <source.rb>` — matched on
        // the command name alone rather than on an argument count, because its
        // flags make the count arbitrary. It comes before the `3` arm, which
        // would otherwise read `--target` as the name of a file to run.
        n if n >= 3 && args[1] == "build" => {
            if let Err(message) = build::build_command(&args[2..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        // `rb bootstrap <out-dir>` — before the `3` arm, which would read the
        // directory as a file to run. Bare `rb bootstrap` is the `bootstrap`
        // arm in the `2` match above.
        3 if args[1] == "bootstrap" => {
            if let Err(message) = bootstrap_args(&args[2..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        // `rb doc --serve [--root <dir>] [--port <n>]` — the local
        // documentation server. It is matched before the `3` arm, which would
        // otherwise read `--serve` as the name of a file to document and fail
        // with an Io error about a file that does not exist.
        n if n >= 3 && args[1] == "doc" && args[2] == "--serve" => {
            if let Err(message) = doc_serve_args(&args[3..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        3 => {
            let cmd = &args[1];
            let path = &args[2];
            match cmd.as_str() {
                "new" => {
                    let cwd = match env::current_dir() {
                        Ok(cwd) => cwd,
                        Err(error) => {
                            eprintln!("Error: Cannot read the working directory: {}", error);
                            process::exit(1);
                        }
                    };
                    match project::create_project(&cwd, path) {
                        Ok(root) => println!("Created project {} at {}", path, root.display()),
                        Err(error) => {
                            eprintln!("Error: {}", error);
                            process::exit(1);
                        }
                    }
                }
                "run" => {
                    if let Err(rendered) = run_file_with_diagnostic(path) {
                        report(&rendered);
                    }
                }
                "compile" => {
                    if let Err(message) = compile_command(path, None) {
                        eprintln!("{}", message);
                        process::exit(1);
                    }
                }
                "dis" | "disasm" => {
                    if let Err(message) = dis_or_disasm(cmd, path) {
                        eprintln!("{}", message);
                        process::exit(1);
                    }
                }
                "vm" => {
                    if let Err(message) = vm_command(path) {
                        report(&message);
                    }
                }
                "doc" => match fs::read_to_string(path) {
                    Ok(source) => match doc::generate(&source) {
                        Ok(markdown) => print!("{}", markdown),
                        Err(e) => {
                            eprintln!("Doc error: {}", e);
                            process::exit(1);
                        }
                    },
                    Err(e) => {
                        eprintln!("Error reading file {}: {}", path, e);
                        process::exit(1);
                    }
                },
                "lint" => match fs::read_to_string(path) {
                    Ok(source) => {
                        let (errors, warnings) = linter::lint_in(&source, root_of(path));
                        // The line is printed with every finding: a file with
                        // five unused variables says nothing about which `set`
                        // each one names, and a reader cannot act on that. The
                        // path is not repeated — the reader named the file.
                        for warning in &warnings {
                            eprintln!("Warning: line {}: {}", warning.line, warning.message);
                        }
                        for error in &errors {
                            eprintln!("Error: line {}: {}", error.line, error.message);
                        }
                        if !errors.is_empty() {
                            process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("Error reading file: {}", e);
                        process::exit(1);
                    }
                },
                "diagnostics" => match fs::read_to_string(path) {
                    Ok(source) => {
                        let found = diagnostics_in(&source, root_of(path));
                        // Rendered from the findings just computed: re-running
                        // the frontend to format them would lex, parse and
                        // analyze the file a second time.
                        println!("{}", diagnostics_to_json(&found));
                        // Exit non-zero when anything is an error, the way
                        // `rb lint` does, so this is usable as a CI check.
                        if found.iter().any(|d| d.severity == Severity::Error) {
                            process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("Error reading file: {}", e);
                        process::exit(1);
                    }
                },
                _ => {
                    print_help();
                    process::exit(1);
                }
            }
        }
        5 if args[1] == "compile" && args[3] == "-o" => {
            if let Err(message) = compile_command(&args[2], Some(&args[4])) {
                eprintln!("{}", message);
                process::exit(1);
            }
        }
        // `rb bootstrap [out-dir] [--compiler <file>] [--rollback]` — matched
        // on the command name alone rather than on an argument count, because
        // its flags make the count arbitrary. A fixed `4` arm used to claim
        // four-argument invocations for `format --check` and print help for
        // the rest, so `rb bootstrap out --rollback` exited 1 having said
        // nothing useful. Both failures were silent — the help text goes to
        // stdout — which is the worst way for a release command to fail.
        n if n >= 3 && args[1] == "bootstrap" => {
            if let Err(message) = bootstrap_args(&args[2..]) {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        }
        // `rb run [--profile <core|full>] [--allow-*...] <file> [--] [args...]`
        // — one parser for every flag that must come ahead of the file. It
        // replaces the three separate `run` arms so that `--profile` and the
        // capability flags can be combined in any order, and so that a
        // capability spelling written after the file is refused rather than
        // silently handed to the program (use `--` to pass such an argument on
        // purpose). `vm` keeps its own arm: it takes a compiled file, and the
        // capability flags are `rb run`'s.
        n if n >= 3 && args[1] == "run" => match run_options(&args[2..]) {
            Ok(options) => {
                runtime::set_program_args(options.arguments);
                let previous = capability::take();
                // Any capability flag — including `--allow-env`, which grants no
                // path or network authority — engages the sandbox, so a run that
                // names only it denies everything else instead of falling back to
                // the host's ambient authority.
                if !options.sandbox.is_empty() {
                    capability::install(options.sandbox);
                }
                let outcome = run_file_with_diagnostic_and_profile_with_leak(
                    &options.file,
                    options.profile,
                    options.engine,
                    options.leak_verify || leak_verify_requested_from_env(),
                );
                capability::restore(previous);
                if let Err(rendered) = outcome {
                    report(&rendered);
                }
            }
            Err(message) => {
                eprintln!("Error: {}", message);
                process::exit(1);
            }
        },
        // `rb run <file> [args...]` — whatever follows the path belongs to the
        // program, and `sys.argv()` is how the program reads it. Without this a
        // Redblue program had no way to be told what to do: `rb run` took a path
        // and nothing else, so a compiler written in Redblue could not be given
        // a file to compile. A program that asks for no arguments is unaffected
        // — `sys.argv()` is then an empty list, as it is everywhere else.
        // `rb vm` takes its arguments the same way, for the same reason: the
        // next rung of the ladder is `rb vm stage1.rbc in.rb out.rbc`, and a
        // `rb vm` that dropped the arguments could not reach it. Before this
        // arm existed `rb vm a.rbc b c d` matched nothing, fell through to
        // `_ => print_help()` and exited 0 having run nothing at all.
        n if n >= 3 && args[1] == "vm" => {
            let path = args[2].clone();
            runtime::set_program_args(args[3..].to_vec());
            if let Err(rendered) = vm_command(&path) {
                report(&rendered);
            }
        }
        // Reaching here is a usage error — a command with arguments no arm
        // claimed — and it exits non-zero. It used to return normally, so the
        // help text was printed and the shell was told the command succeeded.
        _ => {
            print_help();
            process::exit(1);
        }
    }
}

/// The parsed arguments of `rb format`.
struct FormatOptions {
    path: String,
    style: formatter::FormatStyle,
    /// The dialect the formatted output is written in.
    to: dialect::Dialect,
    /// The dialect the input file is written in, when the writer gave one.
    /// Without it the input's dialect is detected: canonical English first,
    /// then each supported dialect in a fixed order.
    from: Option<dialect::Dialect>,
    check: bool,
}

/// `rb format [--style=<alternatives>] [--to=<dialect>] [--from=<dialect>] [--check] [--] <file>`
/// — parses the format flags in any order, defaulting to the canonical English
/// style and dialect.
fn format_args(rest: &[String]) -> Result<FormatOptions, String> {
    let mut path: Option<String> = None;
    let mut style = formatter::FormatStyle::English;
    let mut to = dialect::Dialect::English;
    let mut from: Option<dialect::Dialect> = None;
    let mut check = false;
    let mut index = 0;
    let mut options_ended = false;

    while index < rest.len() {
        let argument = &rest[index];
        if !options_ended && argument == "--" {
            options_ended = true;
        } else if !options_ended && argument == "--check" {
            check = true;
        } else if !options_ended {
            if let Some(value) = argument.strip_prefix("--style=") {
                style = parse_format_style(value)?;
            } else if argument == "--style" {
                let value = rest.get(index + 1).ok_or_else(|| {
                    format!(
                        "--style needs a value: {}",
                        formatter::FormatStyle::accepted_alternatives()
                    )
                })?;
                style = parse_format_style(value)?;
                index += 1;
            } else if let Some(value) = argument.strip_prefix("--to=") {
                to = parse_dialect(value)?;
            } else if argument == "--to" {
                let value = rest.get(index + 1).ok_or_else(|| {
                    format!(
                        "--to needs a value: {}",
                        dialect::Dialect::accepted_alternatives()
                    )
                })?;
                to = parse_dialect(value)?;
                index += 1;
            } else if let Some(value) = argument.strip_prefix("--from=") {
                from = Some(parse_dialect(value)?);
            } else if argument == "--from" {
                let value = rest.get(index + 1).ok_or_else(|| {
                    format!(
                        "--from needs a value: {}",
                        dialect::Dialect::accepted_alternatives()
                    )
                })?;
                from = Some(parse_dialect(value)?);
                index += 1;
            } else if argument.starts_with('-') && argument != "-" {
                return Err(format!("rb format does not take {argument}"));
            } else if path.is_some() {
                return Err(format!(
                    "rb format takes one file, and {argument} is a second"
                ));
            } else {
                path = Some(argument.clone());
            }
        } else if path.is_some() {
            return Err(format!(
                "rb format takes one file, and {argument} is a second"
            ));
        } else {
            path = Some(argument.clone());
        }
        index += 1;
    }

    let path = path.ok_or_else(|| {
        format!(
            "rb format needs a file, as in `rb format [--style={}] [--to={}] file.rb`",
            formatter::FormatStyle::accepted_alternatives(),
            dialect::Dialect::accepted_alternatives()
        )
    })?;
    Ok(FormatOptions {
        path,
        style,
        to,
        from,
        check,
    })
}

/// Formats `source` under the parsed `options`.
///
/// The input dialect is the one `--from` named, or else the dialect
/// [`dialect::detect`] finds. When nothing detects, canonical English is used
/// so the failure is the interpreter's own lex/parse error.
fn format_command(source: &str, options: &FormatOptions) -> Result<String, String> {
    let from = match options.from {
        Some(from) => from,
        None => dialect::detect(source).unwrap_or(dialect::Dialect::English),
    };
    dialect::translate(source, from, options.to, options.style)
}

fn parse_dialect(value: &str) -> Result<dialect::Dialect, String> {
    dialect::Dialect::parse(value).ok_or_else(|| {
        format!(
            "Unknown dialect '{}'; expected one of: {}",
            value,
            dialect::Dialect::accepted_spellings()
        )
    })
}

fn parse_format_style(value: &str) -> Result<formatter::FormatStyle, String> {
    formatter::FormatStyle::parse(value).ok_or_else(|| {
        format!(
            "Unknown format style '{}'; expected one of: {}",
            value,
            formatter::FormatStyle::accepted_spellings()
        )
    })
}

/// `rb debug <file> [--break <line>]...` — the file to debug and the
/// breakpoints to set before it starts.
///
/// A breakpoint is named with `--break`/`-b`, either as the next argument or as
/// `--break=<line>`. The file is the one positional; a second positional is a
/// mistake rather than a second program.
fn debug_args(rest: &[String]) -> Result<(String, Vec<usize>), String> {
    let mut path: Option<String> = None;
    let mut breakpoints = Vec::new();
    let mut index = 0;

    while index < rest.len() {
        let argument = &rest[index];
        if argument == "--break" || argument == "-b" {
            index += 1;
            let line = rest
                .get(index)
                .ok_or_else(|| "--break needs a line number".to_string())?;
            breakpoints.push(debug_break_line(line)?);
        } else if let Some(line) = argument.strip_prefix("--break=") {
            breakpoints.push(debug_break_line(line)?);
        } else if argument.starts_with('-') && argument != "-" {
            return Err(format!("rb debug does not take {argument}"));
        } else if path.is_some() {
            return Err(format!(
                "rb debug takes one file to debug, and {argument} is a second"
            ));
        } else {
            path = Some(argument.clone());
        }
        index += 1;
    }

    let path = path.ok_or_else(|| "rb debug needs a file to debug".to_string())?;
    Ok((path, breakpoints))
}

/// A `--break` line number, or the reason the text is not one.
fn debug_break_line(text: &str) -> Result<usize, String> {
    let trimmed = text.trim();
    let line: usize = trimmed
        .parse()
        .map_err(|_| format!("'{trimmed}' is not a line number"))?;
    if line == 0 {
        return Err("lines are counted from 1, so there is no line 0".to_string());
    }
    Ok(line)
}

/// `rb bundle <entry> [-o <out>]` — fold local module imports into one file.
///
/// The entry is one positional. The output is named with `-o` (or `--output`),
/// either as the next argument or as `--output=<path>`; with none, the bundle
/// is written beside the entry as `<stem>.bundle.rb`. A second positional is a
/// mistake rather than a second entry.
fn bundle_args(rest: &[String]) -> Result<(), String> {
    let mut entry: Option<String> = None;
    let mut output: Option<String> = None;
    let mut index = 0;

    while index < rest.len() {
        let argument = &rest[index];
        if argument == "-o" || argument == "--output" {
            index += 1;
            output = Some(
                rest.get(index)
                    .ok_or_else(|| format!("{argument} needs an output file"))?
                    .clone(),
            );
        } else if let Some(path) = argument.strip_prefix("--output=") {
            if path.is_empty() {
                return Err("--output needs an output file".to_string());
            }
            output = Some(path.to_string());
        } else if argument.starts_with('-') && argument != "-" {
            return Err(format!("rb bundle does not take {argument}"));
        } else if entry.is_some() {
            return Err(format!(
                "rb bundle takes one entry file, and {argument} is a second"
            ));
        } else {
            entry = Some(argument.clone());
        }
        index += 1;
    }

    let entry = entry.ok_or_else(|| {
        "rb bundle needs an entry file, as in `rb bundle main.rb -o bundle.rb`".to_string()
    })?;
    bundle::bundle_command(&entry, output.as_deref())
}

/// `rb bootstrap [out-dir] [--compiler <file>] [--rollback]` — the S4 release
/// build.
///
/// The positional is the output directory and the compiler is a flag, which is
/// the same shape as `rb compile <file> -o <out>`: what is produced is named
/// last. With a positional in the compiler's place a user typing
/// `rb bootstrap target/out` — the natural spelling — had the directory read as
/// the compiler and the build died with "cannot read the compiler
/// target/out".
///
/// Three paths, and they are the whole of the ladder's operational story:
///
/// - the default builds stage 1 with the Rust frontend, stage 2 by running
///   stage 1 on the compiler's own source, checks the fixed point and writes
///   stage 2's bytes as the compiler the release carries. A stage 2 that is not
///   the fixed point is a non-zero exit and nothing shipped;
/// - `--rollback` cuts the release from the Rust frontend instead — `rb compile`
///   and nothing else — for a machine that cannot afford the self-compilation.
///   It writes the same bytes, so it is a rollback and not a second compiler.
/// - `--rollback` alone does *not* skip the self-compilation, because the
///   rollback path has to know the file it is rolling back to. The self-hosted
///   build runs first, and the frontend's bytes overwrite the shipped file only
///   once they are found to be the bytes that build verified; if the fixed point
///   does not hold, the build has already failed and there is nothing to roll
///   back to. That is the conservative order: a rollback that could be reached
///   from a broken fixed point would be a way to ship the broken thing quietly,
///   and one that wrote bytes the ladder never verified would be a way to ship
///   a second compiler under the first one's name.
fn bootstrap_args(rest: &[String]) -> Result<(), String> {
    let mut rollback = false;
    let mut compiler: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--rollback" | "-r" => rollback = true,
            "--compiler" | "-c" => {
                index += 1;
                compiler = Some(
                    rest.get(index)
                        .ok_or_else(|| "--compiler needs a file".to_string())?
                        .clone(),
                );
            }
            other if other.starts_with("--compiler=") => {
                compiler = Some(other["--compiler=".len()..].to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("rb bootstrap does not take {other}"));
            }
            other => {
                if out_dir.is_some() {
                    return Err(format!(
                        "rb bootstrap takes one output directory, and {other} is a second"
                    ));
                }
                out_dir = Some(other.to_string());
            }
        }
        index += 1;
    }

    let compiler = compiler.unwrap_or_else(|| "bootstrap/compiler.rbl".to_string());
    let out_dir = out_dir.unwrap_or_else(|| "target/bootstrap".to_string());
    let built = bootstrap_command(&compiler, &out_dir)?;

    if rollback {
        // The frontend's bytes, written only if `bootstrap::rollback_onto` finds
        // them to be the file the ladder just verified. Without that comparison
        // the write is unconditional: a `--rollback` whose bytes differ from the
        // fixed point — a frontend that has changed since the build, or one
        // that is not deterministic — would overwrite the shipped compiler and
        // print "Rolled back", so a release cut from it would carry a compiler
        // the ladder never approved. `bootstrap/build.sh` catches that with a
        // later `cmp`, but the CLI is what a person runs and it has to refuse
        // rather than ship and let a script find out.
        let bytes = bootstrap::rollback(Path::new(&compiler)).map_err(|e| e.to_string())?;
        bootstrap::rollback_onto(&built, Path::new(&out_dir), &bytes)
            .map_err(|error| error.to_string())?;
        let target = bootstrap::Build::shipped_path(Path::new(&out_dir));
        println!(
            "Rolled back to the Rust frontend: {} bytes written to {}",
            bytes.len(),
            target.display()
        );
    }
    Ok(())
}

/// The build itself, shared by `rb bootstrap` and the flag handling above.
///
/// Returns the [`bootstrap::Build`] so a caller that has more to do with the
/// result — the rollback path compares the frontend's bytes against it — is
/// working from the build's own bytes rather than from the file it wrote.
fn bootstrap_command(compiler: &str, out_dir: &str) -> Result<bootstrap::Build, String> {
    let built = bootstrap::build(Path::new(compiler), Path::new(out_dir))
        .map_err(|error| error.to_string())?;

    println!(
        "Fixed point holds: stage 1 and stage 2 are one file ({} bytes)",
        built.stage1.len()
    );
    println!(
        "Shipped compiler: {}",
        bootstrap::Build::shipped_path(Path::new(out_dir)).display()
    );
    Ok(built)
}

/// The `.rbc` path `rb compile <file>` writes when no `-o` is given: the
/// source path with its extension replaced.
fn bytecode_path_for(source: &str) -> String {
    match source.rfind('.') {
        Some(dot) if dot + 1 < source.len() => format!("{}.rbc", &source[..dot]),
        _ => format!("{source}.rbc"),
    }
}

/// `rb compile <file> [-o <out.rbc>]` — the frontend, then the encoder.
fn compile_command(source: &str, out: Option<&str>) -> Result<(), String> {
    let text = fs::read_to_string(source).map_err(|e| Error::Io(e.to_string()).to_string())?;
    let chunk = bytecode::compile_source(&text).map_err(|e| e.render(&text, Some(source)))?;
    let target = out
        .map(str::to_string)
        .unwrap_or_else(|| bytecode_path_for(source));

    fs::write(&target, chunk.encode()).map_err(|e| format!("Error: cannot write {target}: {e}"))?;

    println!("Compiled {source} -> {target}");
    Ok(())
}

/// `rb dis <file.rbc>` — the disassembler.
fn dis_command(path: &str) -> Result<(), String> {
    if !path.ends_with(".rbc") {
        return Err(format!(
            "Error: {path} is not a bytecode file; compile it first and disassemble the .rbc"
        ));
    }
    let bytes = fs::read(path).map_err(|e| Error::Io(e.to_string()).to_string())?;
    let chunk = bytecode::Chunk::decode(&bytes).map_err(|e| e.to_string())?;

    print!("{}", bytecode::disassemble(&chunk));
    Ok(())
}

/// `rb vm <file.rbc>` — the bytecode VM, which is bootstrap stage S1b.
///
/// A `.rbc` carries no source text, so a failure is reported with the same kind,
/// message and line the tree-walking VM gives, but without the source line and
/// caret `rb run` draws: a bytecode file has no text to draw them from. The
/// gap is in `phases/phase-019/FINDINGS.md`.
fn vm_command(path: &str) -> Result<(), String> {
    // The message carries no `Error: ` prefix of its own: both callers of this
    // function put one there, and one of them is now `report`, which adds it.
    if !path.ends_with(".rbc") {
        return Err(format!("{path} is not a bytecode file; compile it first"));
    }
    let bytes = fs::read(path).map_err(|e| Error::Io(e.to_string()).to_string())?;
    let chunk = bytecode::Chunk::decode(&bytes).map_err(|e| e.to_string())?;

    bytecode::vm::run(&chunk)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `rb disasm <file.rb|file.rbc>` — annotated disassembly with labeled jumps.
///
/// A `.rb` source file is compiled in memory first, so the listing can be read
/// without writing a `.rbc` beside it. A `.rbc` file is decoded as-is. Either
/// way the same [`Chunk`] is handed to the annotated renderer, so the two
/// inputs print the same text for the same program.
fn disasm_command(path: &str) -> Result<(), String> {
    let chunk = if path.ends_with(".rbc") {
        let bytes = fs::read(path).map_err(|e| Error::Io(e.to_string()).to_string())?;
        bytecode::Chunk::decode(&bytes).map_err(|e| e.to_string())?
    } else if path.ends_with(".rbl") || path.ends_with(".redblue") || path.ends_with(".rb") {
        let text = fs::read_to_string(path).map_err(|e| Error::Io(e.to_string()).to_string())?;
        bytecode::compile_source(&text).map_err(|e| e.render(&text, Some(path)))?
    } else {
        return Err(format!(
            "Error: {path} is neither Redblue source (.rbl/.redblue/.rb) nor bytecode (.rbc)"
        ));
    };

    print!("{}", bytecode::disassemble_annotated(&chunk));
    Ok(())
}

/// Dispatches the two disassembly spellings to their renderer.
fn dis_or_disasm(command: &str, path: &str) -> Result<(), String> {
    if command == "dis" {
        dis_command(path)
    } else {
        disasm_command(path)
    }
}

/// The version heading every CLI surface prints, read from the crate.
///
/// `--version`, `version` and the first line of `help` all go through this one
/// string, so a bump in `Cargo.toml` cannot leave one of them behind. It is a
/// compile-time constant rather than a `format!` so the heading cannot be
/// assembled from a second, hand-written version somewhere else.
pub(crate) const VERSION_HEADING: &str = concat!("Redblue v", env!("CARGO_PKG_VERSION"));

/// The version heading as an owned `String` for the printing surfaces.
pub(crate) fn version_heading() -> String {
    VERSION_HEADING.to_string()
}

fn print_help() {
    println!(
        "{} - A programming language as readable as plain English",
        version_heading()
    );
    println!();
    println!("Usage:");
    println!("  rb              Start interactive REPL");
    println!("  rb <file>      Run a Redblue file");
    println!(
        "  rb run <file>  Run a Redblue file on the tiered bytecode VM (exact source line and column in runtime errors)"
    );
    println!(
        "  rb run [--profile <core|full>] [--interpreter] <file> [args...]  Run with a profile or tree-walking fallback (--interpreter selects the tree-walking engine)"
    );
    println!(
        "  rb run [--leak-verify] <file> [args...]  Verify no CycleCell, indirect side-table or detached registry leaks at exit (or set REDBLUE_LEAK_VERIFY=1)"
    );
    println!(
        "  rb profile [--folded|--flamegraph] [--allow-*] <file> [args...]  Profile function calls (report on stderr)"
    );
    println!("  rb new <name>  Create a project with src/, tests/ and a manifest");
    println!("  rb test [--coverage] [--interpreter]  Run the current project's tests");
    println!("  rb test [--coverage] [--interpreter] <file>  Run a specific test file");
    println!("  rb doc <file>  Generate Markdown API reference from /// doc-comments");
    println!(
        "  rb doc --serve [--root <dir>] [--port <n>]  Serve generated documentation over HTTP"
    );
    println!(
        "  rb format [--style={}] [--to=<dialect>] [--from=<dialect>] <file>  Format a Redblue file",
        formatter::FormatStyle::accepted_alternatives()
    );
    println!(
        "  rb format [--style={}] [--to=<dialect>] [--from=<dialect>] --check <file>  Check formatting",
        formatter::FormatStyle::accepted_alternatives()
    );
    println!("  rb lint <file>  Lint a Redblue file");
    println!(
        "  rb debug <file> [--break <line>] [-b <line>] [--break=<line>]  Debug a Redblue file"
    );
    println!("  rb compile <file> [-o out.rbc]  Compile to bytecode");
    println!(
        "  rb build [--native] [--no-embed-source] [--target <triple>] [-o <out>] <file>  Build a runnable artifact (default target: bytecode; `--native` / `--target host` builds a native executable; host artifacts embed source for diagnostics unless `--no-embed-source`)"
    );
    println!("  rb dis <file.rbc>  Disassemble bytecode");
    println!("  rb disasm <file.rb|file.rbc>  Annotated disassembly with labeled jumps");
    println!("  rb vm <file.rbc>  Run bytecode");
    println!("  rb bundle <entry.rb> [-o out]  Bundle local module imports into one runnable file");
    println!("  rb bootstrap [out-dir]  Build the release compiler with the self-hosted compiler");
    println!("  rb bootstrap [out-dir] --compiler <file>  Build a compiler other than bootstrap/compiler.rbl");
    println!("  rb bootstrap [out-dir] --rollback  Cut the release from the Rust frontend instead");
    println!("  rb diagnostics <file>  Report errors as JSON for editors");
    println!("  rb lsp  Run the Language Server Protocol server on stdin/stdout");
    println!("  rb grammar  Print the TextMate grammar for .rbl/.rb files");
    println!("  rb keywords  Print the keyword list");
    println!("  rb features  Print the Wave 1 ecosystem features this build supports");
    println!("  rb install <name> [version]  Add and install a package dependency");
    println!(
        "  rb add <name> [version]      Add a dependency to redblue.manifest and redblue.lock"
    );
    println!("  rb remove <name>             Remove a dependency and re-resolve the lock");
    println!(
        "  rb update [--check] [--version <tag>]  Update rb from GitHub Releases (alias: rb upgrade; inside a project, re-resolves package dependencies)"
    );
    println!("  rb search <term>             Search the local package registry directory");
    println!("  rb tree                      Print the current project's dependency tree");
    println!("  rb publish                   Publish this project to the local registry directory");
    println!(
        "  rb pkg update                Re-resolve package dependencies against the local registry"
    );
    println!(
        "  rb pkg <command>             Alias for install/add/remove/update/search/tree/publish"
    );
    println!("  rb upgrade [--check] [--version <tag>]  Update rb from GitHub Releases");
    println!("  rb help        Show this help");
    println!("  rb version     Show version");
    println!();
    println!("Example:");
    println!("  rb examples/hello.rb");
    println!("  rb format examples/hello.rb");
    println!("  rb lint examples/hello.rb");
    println!("  rb compile examples/hello.rb -o hello.rbc");
    println!("  rb dis hello.rbc");
    println!("  rb disasm hello.rb");
    println!("  rb vm hello.rbc");
}

fn print_version() {
    println!("{}", version_heading());
}

pub use value::{
    collect_cycles, collect_cycles_step, leak_verification_rc_operations,
    leak_verification_snapshot, purple_roots_buffered, try_collect_cycles_step, CycleSweepError,
    LeakReport, LeakSnapshot, LeakVerification, LeakVerificationError, PurpleSweepReport,
    PURPLE_SWEEP_BUDGET, PURPLE_SWEEP_NODE_BUDGET,
};

/// Test-only handoff guard and cycle-buffer inspection helpers shared by unit
/// and integration tests.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use value::{
    buffered_purple_addresses, cycle_test_lock, purple_root_address, thread_purple_roots_buffered,
    CycleTestLock,
};

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn version_heading_names_the_crate_version() {
        assert_eq!(
            version_heading(),
            format!("Redblue v{}", env!("CARGO_PKG_VERSION")),
            "the CLI heading must name the version in Cargo.toml"
        );
        assert_eq!(
            VERSION_HEADING,
            version_heading(),
            "the constant and the owned heading must be the same string"
        );
    }

    #[test]
    fn edge_version_heading_is_non_empty_and_has_no_trailing_whitespace() {
        let heading = version_heading();
        assert!(!heading.is_empty(), "the version heading must not be empty");
        assert_eq!(
            heading,
            heading.trim_end(),
            "the version heading must not carry trailing whitespace"
        );
        assert!(
            heading.starts_with("Redblue v") && heading.len() > "Redblue v".len(),
            "the heading must name a non-empty version, got:\n{heading}"
        );
    }

    #[test]
    fn edge_version_heading_rejects_a_stale_literal() {
        fn stale_check(heading: &str) -> Result<(), String> {
            if heading.contains("v0.1.0") {
                Err(format!("stale version heading: {heading}"))
            } else {
                Ok(())
            }
        }

        assert!(
            stale_check(VERSION_HEADING).is_ok(),
            "the real heading must not carry the old literal, got:\n{VERSION_HEADING}"
        );
        // Built from two pieces so this file itself never carries a
        // `Redblue v<digit>` literal, which is what the guard forbids.
        let stale = concat!("Redblue v", "0.1.0");
        assert!(
            stale_check(stale).is_err(),
            "the checker must reject a stale literal"
        );
    }
}

#[cfg(test)]
mod update_dispatch_tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn edge_update_dispatch_preserves_upgrade_alias_outside_projects() {
        assert!(
            !update_is_package_invocation(&[], || false),
            "a bare `rb update` outside a project must stay the self-updater alias"
        );
        assert!(
            update_is_package_invocation(&[], || true),
            "a bare `rb update` inside a project re-resolves package dependencies"
        );
        for upgrade_args in [
            args(&["--check"]),
            args(&["--version", "v0.16.0"]),
            args(&["--version=v0.16.0"]),
            args(&["--help"]),
            args(&["-h"]),
            args(&["--bogus"]),
        ] {
            assert!(
                !update_is_package_invocation(&upgrade_args, || true),
                "`rb update {}` must stay on the self-updater path",
                upgrade_args.join(" ")
            );
        }
        for package_args in [
            args(&["--registry", "reg"]),
            args(&["--registry=reg"]),
            args(&["--cache", "cache"]),
            args(&["--cache=cache"]),
            args(&["--registry", "reg", "Foo"]),
            args(&["--", "Foo"]),
        ] {
            assert!(
                update_is_package_invocation(&package_args, || false),
                "`rb update {}` must route to the package command",
                package_args.join(" ")
            );
        }
        for positional in [args(&["Foo"]), args(&["Foo", "--registry", "reg"])] {
            for inside in [false, true] {
                assert!(
                    !update_is_package_invocation(&positional, || inside),
                    "a bare positional argument must stay on the self-updater path \
                     (in_project={inside})"
                );
            }
        }
    }

    #[test]
    fn edge_update_dispatch_refuses_bare_separator_and_missing_flag_values() {
        for malformed in [
            args(&["--"]),
            args(&["--registry"]),
            args(&["--cache"]),
            args(&["--registry", "--check"]),
            args(&["--cache", "--help"]),
            args(&["--registry", "--cache", "reg"]),
        ] {
            for inside in [false, true] {
                assert!(
                    !update_is_package_invocation(&malformed, || inside),
                    "`rb update {}` must stay on the self-updater path (in_project={inside}) \
                     so the argument error is reported",
                    malformed.join(" ")
                );
            }
        }
    }

    /// A directory carrying only a package marker (`rb.toml`/`package.json`)
    /// beside `src/`/`tests/` is not a Redblue project root for the updater
    /// switch: without a `redblue.manifest` a bare `rb update` must stay on the
    /// self-updater path instead of routing into `package::run(["update"])`.
    #[test]
    fn edge_update_dispatch_ignores_package_marker_only_directory() {
        use std::fs;
        use std::path::PathBuf;

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn marker_only_dir(name: &str, marker: &str) -> (PathBuf, Cleanup) {
            let dir = std::env::temp_dir().join(format!(
                "rb-redblue-update-dispatch-{}-{name}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("src")).expect("marker-only src dir");
            fs::create_dir_all(dir.join("tests")).expect("marker-only tests dir");
            fs::write(
                dir.join("src/tool.rbl"),
                "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
            )
            .expect("marker-only module");
            fs::write(
                dir.join(marker),
                if marker == "rb.toml" {
                    "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
                } else {
                    "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
                },
            )
            .expect("marker-only descriptor");
            let canonical = fs::canonicalize(&dir).expect("fixture should canonicalise");
            assert_eq!(
                project::find_test_root(&dir),
                Some(canonical.clone()),
                "the fixture should resolve as its own nearest test root"
            );
            assert!(
                project::find_project_root(&dir).as_deref() != Some(canonical.as_path()),
                "a marker-only directory must not be a redblue.manifest project root"
            );
            (dir.clone(), Cleanup(dir))
        }

        for marker in ["rb.toml", "package.json"] {
            let (dir, _cleanup) = marker_only_dir(&marker.replace('.', "-"), marker);
            let canonical = fs::canonicalize(&dir).expect("fixture should canonicalise");
            let project_root = project::find_project_root(&dir);
            assert_ne!(
                project_root.as_deref(),
                Some(canonical.as_path()),
                "a {marker} marker-only directory must not resolve as its own project root"
            );
            if let Some(root) = &project_root {
                assert!(
                    dir.starts_with(root),
                    "any manifest root above a {marker} fixture must be an ancestor, got {}",
                    root.display()
                );
            }
            let in_project = || project::find_project_root(&dir).is_some();
            assert_eq!(
                update_is_package_invocation(&[], in_project),
                project_root.is_some(),
                "a bare `rb update` in a {marker} marker-only directory must route by the enclosing manifest only"
            );
        }
    }
}

#[cfg(test)]
mod doc_link_tests {
    //! Guards the rustdoc contract for this crate.
    //!
    //! `cargo doc --no-deps` must be warning-free, which means every intra-doc
    //! link written in a `///` or `//!` comment under `src/` has to name an item
    //! that is actually `pub` and reachable. The four build gates (fmt, clippy,
    //! test, verify.sh) cannot see a rustdoc warning, so this module is the only
    //! thing that does.
    //!
    //! The positive gate runs two passes, because rustdoc hides one class of
    //! problem when the other is enabled: without `--document-private-items` it
    //! reports a public doc comment that links to a private item, but it never
    //! documents private items; with the flag it documents private items but
    //! suppresses the private-link lint. Only the pair covers the crate.
    //!
    //! The `edge_*` tests are the checked-in negative cases: they prove that the
    //! same rustdoc invocation this module trusts really does refuse a link to a
    //! private item and a link to a name that does not exist. One fixture also
    //! proves that a broken link inside a private item is only visible when
    //! `--document-private-items` is passed, so the gate cannot silently drop
    //! that flag. Without them a broken fixture path could make the positive
    //! test pass for the wrong reason.

    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// Extra rustdoc flags the private-items pass of the crate gate runs with.
    /// The fixture tests below read this same constant, so removing
    /// `--document-private-items` makes
    /// `edge_private_item_link_requires_document_private_items` fail instead of
    /// silently narrowing coverage.
    const DOC_GATE_EXTRA_ARGS: &[&str] = &["--document-private-items"];

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn cargo() -> String {
        std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
    }

    fn rustdoc() -> String {
        std::env::var("RUSTDOC").unwrap_or_else(|_| "rustdoc".to_string())
    }

    fn text(output: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    /// True when rustdoc reported `lint`. The human-readable sentence changes
    /// between rustdoc releases, but the lint name does not. rustdoc prints the
    /// name with hyphens in its note (`rustdoc::private-intra-doc-links`) and
    /// with underscores in the `allow` hint, so normalise both spellings.
    fn reports_lint(report: &str, lint: &str) -> bool {
        report
            .replace('-', "_")
            .contains(&format!("rustdoc::{lint}"))
    }

    /// Run one `cargo doc --no-deps` pass over this crate with warnings promoted
    /// to errors, plus any extra rustdoc flags.
    ///
    /// A spawn failure is returned as an error string rather than panicking
    /// inside an `.expect`, so the caller can report the missing environment
    /// precondition (a working cargo/rustdoc and a writable target directory)
    /// instead of aborting with a bare OS error.
    fn crate_doc_outcome(extra_args: &[&str], target_dir: &Path) -> Result<String, String> {
        let mut flags = extra_args.join(" ");
        if !flags.is_empty() {
            flags.push(' ');
        }
        flags.push_str("-D warnings");
        let output = Command::new(cargo())
            .args(["doc", "--no-deps", "--quiet"])
            .current_dir(root())
            .env("CARGO_TARGET_DIR", target_dir)
            .env("RUSTDOCFLAGS", &flags)
            .output();
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                return Err(format!(
                    "could not run `{} doc` with RUSTDOCFLAGS={flags:?}: {error}\n\
                     The doc gate needs a working cargo/rustdoc and a writable target \
                     directory at {}.",
                    cargo(),
                    target_dir.display()
                ));
            }
        };
        let report = text(&output);
        if output.status.success() {
            Ok(report)
        } else {
            Err(report)
        }
    }

    /// Assert that one crate-wide `cargo doc` pass was warning-free and named no
    /// doc-link lint.
    fn assert_crate_docs_clean(outcome: Result<String, String>, pass: &str) {
        let report = match outcome {
            Ok(report) => report,
            Err(report) => panic!("cargo doc {pass} must produce no warnings:\n{report}"),
        };
        assert!(
            !report.contains("warning:"),
            "cargo doc {pass} must not emit any warning:\n{report}"
        );
        assert!(
            !reports_lint(&report, "private_intra_doc_links"),
            "a doc comment links to a private item:\n{report}"
        );
        assert!(
            !reports_lint(&report, "broken_intra_doc_links"),
            "a doc comment links to a name that does not resolve:\n{report}"
        );
    }

    /// The real check: the crate documents cleanly with warnings promoted to
    /// errors, in both passes the two failure modes require.
    ///
    /// rustdoc suppresses `private_intra_doc_links` when
    /// `--document-private-items` is set, so no single pass can see everything:
    ///
    /// 1. Without the flag, a public doc comment that links to a private item is
    ///    reported (`private_intra_doc_links`), as is an unresolved link in a
    ///    public item (`broken_intra_doc_links`). Private items are not
    ///    documented, so their links are invisible here.
    /// 2. With the flag, a link anywhere in `src/` (including private items)
    ///    that resolves to nothing is reported, but the private-link lint is
    ///    suppressed.
    ///
    /// Each child gets its own `CARGO_TARGET_DIR` under `target/tmp`, so a
    /// nested cargo invocation can never contend with the outer build's
    /// directory lock and the two passes cannot reuse each other's stale
    /// rustdoc output.
    #[test]
    fn doc_links_resolve_to_public_items() {
        let public = crate_doc_outcome(&[], &root().join("target/tmp/doc-links-public"));
        assert_crate_docs_clean(public, "without --document-private-items");

        let private = crate_doc_outcome(
            DOC_GATE_EXTRA_ARGS,
            &root().join("target/tmp/doc-links-private"),
        );
        assert_crate_docs_clean(private, "with --document-private-items");
    }

    fn rustdoc_outcome_with(fixture: &str, extra_args: &[&str]) -> Result<String, String> {
        let source = root().join("tests/fixtures").join(fixture);
        let out = root().join("target/tmp/doc-links-fixtures").join(fixture);
        let _ = std::fs::remove_dir_all(&out);
        let output = Command::new(rustdoc())
            .arg(&source)
            .arg("--edition")
            .arg("2021")
            .arg("-D")
            .arg("warnings")
            .args(extra_args)
            .arg("-o")
            .arg(&out)
            .output()
            .expect("rustdoc should run on the fixture");
        let report = text(&output);
        if output.status.success() {
            Ok(report)
        } else {
            Err(report)
        }
    }

    fn rustdoc_outcome(fixture: &str) -> Result<String, String> {
        rustdoc_outcome_with(fixture, &[])
    }

    #[test]
    fn edge_private_intra_doc_link_is_rejected() {
        let outcome = rustdoc_outcome("private_doc_link.rs");
        assert!(
            outcome.is_err(),
            "rustdoc should refuse a link to a private item, but it passed"
        );
        let report = outcome.unwrap_err();
        assert!(
            reports_lint(&report, "private_intra_doc_links"),
            "expected the private-intra-doc-links lint, got:\n{report}"
        );
        assert!(
            report.contains("Hidden"),
            "the warning must name the private target, got:\n{report}"
        );
    }

    #[test]
    fn edge_unresolved_intra_doc_link_is_rejected() {
        let outcome = rustdoc_outcome("unresolved_doc_link.rs");
        assert!(
            outcome.is_err(),
            "rustdoc should refuse a link to a name that does not exist, but it passed"
        );
        let report = outcome.unwrap_err();
        assert!(
            reports_lint(&report, "broken_intra_doc_links"),
            "expected the broken-intra-doc-links lint, got:\n{report}"
        );
        assert!(
            report.contains("NotDefinedAnywhere"),
            "the warning must name the unresolved target, got:\n{report}"
        );
    }

    #[test]
    fn edge_private_item_link_requires_document_private_items() {
        // A link inside a private item is not documented by default, so its
        // broken target is invisible until `--document-private-items` is set.
        // This is the fixture that makes the gate's flag load-bearing.
        let without = rustdoc_outcome("private_item_unresolved_doc_link.rs");
        assert!(
            without.is_ok(),
            "rustdoc without private items should skip the private item, but it failed:\n{}",
            without.unwrap_err()
        );

        let with = rustdoc_outcome_with("private_item_unresolved_doc_link.rs", DOC_GATE_EXTRA_ARGS);
        assert!(
            with.is_err(),
            "rustdoc with private items should refuse a broken link in a private item, but it passed"
        );
        let report = with.unwrap_err();
        assert!(
            reports_lint(&report, "broken_intra_doc_links"),
            "expected the broken-intra-doc-links lint, got:\n{report}"
        );
        assert!(
            report.contains("NotDefinedAnywhere"),
            "the warning must name the unresolved target, got:\n{report}"
        );
    }

    #[test]
    fn edge_single_public_intra_doc_link_is_accepted() {
        let outcome = rustdoc_outcome("public_doc_link.rs");
        assert!(
            outcome.is_ok(),
            "rustdoc should accept a link to a public item, but it failed:\n{}",
            outcome.unwrap_err()
        );
    }

    #[test]
    fn edge_document_with_no_links_is_accepted() {
        let outcome = rustdoc_outcome("empty_doc.rs");
        assert!(
            outcome.is_ok(),
            "rustdoc should accept a document with no links, but it failed:\n{}",
            outcome.unwrap_err()
        );
    }
}

pub use value::{SmallList, SmallString, SMALL_LIST_CAPACITY, SMALL_STRING_CAPACITY};
