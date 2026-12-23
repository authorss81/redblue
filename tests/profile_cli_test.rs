//! `rb profile <file.rb>`: deterministic function call counts, self/inclusive
//! work totals, ordered hotspot table and folded-stack export.
//!
//! The profiler reports ticks (statements executed) rather than wall-clock
//! nanoseconds, so two runs of the same program always produce the same table.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root()
        .join("target/tmp/profile-cli-test")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn write_program(dir: &Path, name: &str, source: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, source).expect("scratch source should be writable");
    path
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

fn run_with_env(args: &[&str], key: &str, value: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .env(key, value)
        .output()
        .expect("rb should be runnable")
}

fn table_row<'a>(stdout: &'a str, function: &str) -> Option<Vec<&'a str>> {
    stdout.lines().find_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        (columns.first() == Some(&function)).then_some(columns)
    })
}

#[test]
fn profile_prints_ordered_hotspot_table_with_self_and_inclusive_totals() {
    let dir = scratch_dir("table");
    let source = "\
to inner()
    set a to 1
    set b to a + 1
end
to outer()
    inner()
    inner()
end
outer()
";
    let path = write_program(&dir, "simple.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let first = run(&["profile", path]);
    assert!(
        first.status.success(),
        "rb profile refused a valid program: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_stderr = first.stderr.clone();
    let out = String::from_utf8(first.stderr).expect("profile output is text");
    assert!(
        first.stdout.is_empty(),
        "the report must not pollute the program's stdout: {}",
        String::from_utf8_lossy(&first.stdout)
    );
    assert!(
        out.contains("Profile:")
            && out.contains("Calls")
            && out.contains("Self")
            && out.contains("Inclusive"),
        "the heading and column labels should be printed:\n{out}"
    );

    let main = table_row(&out, "(root)").unwrap_or_else(|| panic!("no (root) row:\n{out}"));
    let outer = table_row(&out, "outer").unwrap_or_else(|| panic!("no outer row:\n{out}"));
    let inner = table_row(&out, "inner").unwrap_or_else(|| panic!("no inner row:\n{out}"));

    // Columns: name calls self inclusive
    assert_eq!(outer[1], "1", "outer was called once: {outer:?}");
    assert_eq!(inner[1], "2", "inner was called twice: {inner:?}");
    assert_eq!(
        main[2], "3",
        "(root) self time is its three top-level statements"
    );
    assert_eq!(outer[2], "2", "outer self time excludes inner");
    assert_eq!(inner[2], "4", "inner self time is two statements per call");
    assert_eq!(inner[3], "4", "inner inclusive equals self with no callees");
    assert_eq!(
        outer[3], "6",
        "outer inclusive is self plus both inner calls"
    );
    assert_eq!(
        main[3], "9",
        "(root) inclusive covers the whole run's statement work"
    );

    let outer_pos = out.find("outer ").expect("outer row");
    let inner_pos = out.find("inner ").expect("inner row");
    let main_pos = out.find("(root) ").expect("(root) row");
    assert!(
        main_pos < outer_pos && outer_pos < inner_pos,
        "rows must be ordered hottest inclusive first:\n{out}"
    );

    let second = run(&["profile", path]);
    assert!(second.status.success());
    assert_eq!(
        first_stderr, second.stderr,
        "profiling the same program twice must be byte-for-byte deterministic"
    );
}

#[test]
fn profile_folded_flag_exports_folded_stacks() {
    let dir = scratch_dir("folded");
    let source = "\
to inner()
    set a to 1
end
to outer()
    inner()
end
outer()
";
    let path = write_program(&dir, "nested.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let folded = run(&["profile", "--folded", path]);
    assert!(
        folded.status.success(),
        "rb profile --folded failed: {}",
        String::from_utf8_lossy(&folded.stderr)
    );
    let out = String::from_utf8(folded.stderr).expect("folded output is text");
    assert!(
        folded.stdout.is_empty(),
        "folded stacks must not be written to the program's stdout: {}",
        String::from_utf8_lossy(&folded.stdout)
    );
    assert!(
        out.lines().all(|line| {
            let Some((stack, count)) = line.rsplit_once(' ') else {
                return false;
            };
            !stack.is_empty()
                && stack.split(';').all(|frame| !frame.is_empty())
                && count.parse::<u64>().is_ok()
        }),
        "every folded line must be `frame;frame count`:\n{out}"
    );
    assert!(
        out.contains("(root);outer;inner "),
        "folded stacks must retain the nested call path:\n{out}"
    );
    assert!(
        out.contains("(root);outer "),
        "the caller's own work is a separate stack:\n{out}"
    );
    assert!(
        !out.contains("Profile:"),
        "folded mode is machine-readable stacks only:\n{out}"
    );
}

#[test]
fn edge_recursive_calls_are_counted_and_keep_the_recursion_stack() {
    let dir = scratch_dir("recursive");
    let source = "\
to fib(n)
    if n is less than 2 then
        give back n
    end
    give back fib(n - 1) + fib(n - 2)
end
say fib(5)
";
    let path = write_program(&dir, "fib.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let table = run(&["profile", path]);
    assert!(
        table.status.success(),
        "rb profile failed on recursion: {}",
        String::from_utf8_lossy(&table.stderr)
    );
    let out = String::from_utf8(table.stderr).expect("profile output is text");
    let fib = table_row(&out, "fib").unwrap_or_else(|| panic!("no fib row:\n{out}"));
    assert_eq!(
        fib[1], "15",
        "fib(5) executes 15 calls including the two base cases: {fib:?}"
    );
    let self_ticks: u64 = fib[2].parse().expect("self is an integer");
    let inclusive: u64 = fib[3].parse().expect("inclusive is an integer");
    assert!(
        inclusive > self_ticks,
        "nested recursive calls are included in inclusive time but not self time: {fib:?}"
    );

    let folded = run(&["profile", "--folded", path]);
    assert!(folded.status.success());
    let folded_out = String::from_utf8(folded.stderr).expect("folded output is text");
    assert!(
        folded_out
            .lines()
            .any(|line| line.starts_with("(root);fib;fib;fib ")),
        "recursive calls must appear as repeated frames in folded stacks:\n{folded_out}"
    );
    let folded_total: u64 = folded_out
        .lines()
        .filter(|line| line.starts_with("(root)"))
        .map(|line| {
            line.rsplit_once(' ')
                .and_then(|(_, count)| count.parse::<u64>().ok())
                .expect("each folded line ends with a count")
        })
        .sum();
    let main = table_row(&out, "(root)").unwrap_or_else(|| panic!("no (root) row:\n{out}"));
    let main_inclusive: u64 = main[3].parse().expect("(root) inclusive is an integer");
    assert_eq!(
        folded_total, main_inclusive,
        "folded counts must sum to the root inclusive total"
    );
}

#[test]
fn edge_zero_work_script_profiles_cleanly() {
    let dir = scratch_dir("zero");
    let path = write_program(&dir, "empty.rb", "// nothing to do\n");
    let path = path.to_str().expect("path is UTF-8");

    let table = run(&["profile", path]);
    assert!(
        table.status.success(),
        "rb profile must accept a zero-work script: {}",
        String::from_utf8_lossy(&table.stderr)
    );
    let out = String::from_utf8(table.stderr).expect("profile output is text");
    let main = table_row(&out, "(root)").unwrap_or_else(|| panic!("no (root) row:\n{out}"));
    assert_eq!(main[1], "1", "the root is entered once: {main:?}");
    assert_eq!(
        main[2], "0",
        "no statements ran so self work is zero: {main:?}"
    );
    assert_eq!(
        main[3], "0",
        "no statements ran so inclusive work is zero: {main:?}"
    );

    let folded = run(&["profile", "--folded", path]);
    assert!(
        folded.status.success(),
        "folded export must accept a zero-work script: {}",
        String::from_utf8_lossy(&folded.stderr)
    );
    assert!(
        String::from_utf8_lossy(&folded.stderr).trim().is_empty(),
        "a zero-work run has no stacks to emit: {}",
        String::from_utf8_lossy(&folded.stderr)
    );
    assert!(
        folded.stdout.is_empty(),
        "the program's stdout must stay empty: {}",
        String::from_utf8_lossy(&folded.stdout)
    );
}

#[test]
fn failing_program_exits_non_zero_after_flushing_partial_profile() {
    let dir = scratch_dir("failing");
    let source = "\
to boom()
    set x to 1 / 0
end
boom()
";
    let path = write_program(&dir, "failing.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run(&["profile", path]);
    assert!(
        !out.status.success(),
        "rb profile must exit non-zero for a failing program"
    );
    let stdout = String::from_utf8(out.stdout).expect("program output is text");
    let stderr = String::from_utf8(out.stderr).expect("profile output is text");

    assert!(
        stdout.is_empty(),
        "a failed program that printed nothing must leave stdout empty:\n{stdout}"
    );
    assert!(
        stderr.contains("Profile:") && table_row(&stderr, "boom").is_some(),
        "partial profile diagnostics must be flushed before exiting:\n{stderr}"
    );
    let boom = table_row(&stderr, "boom").expect("boom row");
    assert_eq!(boom[1], "1", "the call that failed still counts: {boom:?}");
    assert!(
        stderr.contains("Error"),
        "the program's failure must still be reported:\n{stderr}"
    );
}

#[test]
fn edge_profile_rejects_unknown_flag_and_missing_file() {
    let dir = scratch_dir("bad-args");
    let path = write_program(&dir, "ok.rb", "say 1\n");
    let path = path.to_str().expect("path is UTF-8");

    let unknown = run(&["profile", "--bogus", path]);
    assert!(
        !unknown.status.success(),
        "an unknown profile flag must be refused"
    );
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        stderr.contains("profile") && stderr.contains("--bogus"),
        "the refusal should name the command and the flag:\n{stderr}"
    );

    let missing = run(&["profile"]);
    assert!(
        !missing.status.success(),
        "rb profile with no file must be refused"
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("profile") && stderr.contains("file"),
        "the refusal should say a file is needed:\n{stderr}"
    );
}

#[test]
fn edge_user_function_named_main_stays_a_separate_row() {
    let dir = scratch_dir("user-main");
    let source = "\
to main()
    set a to 1
end
main()
";
    let path = write_program(&dir, "user-main.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run(&["profile", path]);
    assert!(
        out.status.success(),
        "rb profile failed on a user function named main: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = String::from_utf8(out.stderr).expect("profile output is text");
    let root = table_row(&out, "(root)").unwrap_or_else(|| panic!("no (root) row:\n{out}"));
    let user = table_row(&out, "main").unwrap_or_else(|| panic!("no user main row:\n{out}"));

    assert_eq!(root[1], "1", "the synthetic root is entered once: {root:?}");
    assert_eq!(
        user[1], "1",
        "the user function is a distinct row with its own call: {user:?}"
    );
    assert_eq!(
        user[2], "1",
        "the user main body runs one statement: {user:?}"
    );
    assert_eq!(
        root[2], "2",
        "the declaration and the call are the root's own work: {root:?}"
    );

    let folded = run(&["profile", "--folded", path]);
    assert!(folded.status.success());
    let folded_out = String::from_utf8(folded.stderr).expect("folded output is text");
    assert!(
        folded_out.contains("(root) 2\n"),
        "root work has its own stack line:\n{folded_out}"
    );
    assert!(
        folded_out.contains("(root);main 1\n"),
        "the user function's stack is not merged into the root:\n{folded_out}"
    );
    assert!(
        !folded_out.contains("main;main"),
        "a user main must not produce an ambiguous doubled frame:\n{folded_out}"
    );
}

#[test]
fn edge_cached_function_calls_are_counted_and_visible() {
    let dir = scratch_dir("cached");
    let source = "\
lru_cache(10) to double(n)
    give back n * 2
end
say double(2)
say double(2)
";
    let path = write_program(&dir, "cached.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let table = run(&["profile", path]);
    assert!(
        table.status.success(),
        "rb profile failed on a cached function: {}",
        String::from_utf8_lossy(&table.stderr)
    );
    let out = String::from_utf8(table.stderr).expect("profile output is text");
    let double = table_row(&out, "double").unwrap_or_else(|| panic!("no double row:\n{out}"));
    assert_eq!(
        double[1], "2",
        "both the body run and the cache hit count as calls: {double:?}"
    );
    assert_eq!(
        double[2], "2",
        "the cache hit is charged one work unit instead of zero: {double:?}"
    );
    assert_eq!(
        double[3], "2",
        "the cache hit is a leaf with no callees: {double:?}"
    );

    let folded = run(&["profile", "--folded", path]);
    assert!(folded.status.success());
    let folded_out = String::from_utf8(folded.stderr).expect("folded output is text");
    assert!(
        folded_out.contains("(root);double 2\n"),
        "cached ticks must appear on the folded path, not vanish:\n{folded_out}"
    );
}

#[test]
fn edge_cached_contract_function_calls_are_counted_and_visible() {
    let dir = scratch_dir("cached-contract");
    let source = "\
lru_cache(10) to bounded(n)
    needs n >= 0
    give back n * 2
    guarantees result >= 0
end
say bounded(2)
say bounded(2)
";
    let path = write_program(&dir, "cached_contract.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let table = run(&["profile", path]);
    assert!(
        table.status.success(),
        "rb profile failed on a cached contract function: {}",
        String::from_utf8_lossy(&table.stderr)
    );
    let out = String::from_utf8(table.stderr).expect("profile output is text");
    let bounded = table_row(&out, "bounded").unwrap_or_else(|| panic!("no bounded row:\n{out}"));
    assert_eq!(
        bounded[1], "2",
        "both the body run and the contract cache hit count as calls: {bounded:?}"
    );
    assert_eq!(
        bounded[2], "2",
        "the contract cache hit is charged one work unit instead of zero: {bounded:?}"
    );
    assert_eq!(
        bounded[3], "2",
        "the contract cache hit is a leaf with no callees: {bounded:?}"
    );

    let folded = run(&["profile", "--folded", path]);
    assert!(folded.status.success());
    let folded_out = String::from_utf8(folded.stderr).expect("folded output is text");
    assert!(
        folded_out.contains("(root);bounded 2\n"),
        "contract cache-hit ticks must appear on the folded path, not vanish:\n{folded_out}"
    );
}

#[test]
fn profile_passes_arguments_to_the_program() {
    let dir = scratch_dir("args");
    let source = "say sys.argv()[0]\n";
    let path = write_program(&dir, "args.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let separated = run(&["profile", path, "--", "after-separator"]);
    assert!(
        separated.status.success(),
        "rb profile with `--` arguments failed: {}",
        String::from_utf8_lossy(&separated.stderr)
    );
    let stdout = String::from_utf8(separated.stdout).expect("program output is text");
    let stderr = String::from_utf8(separated.stderr).expect("profile output is text");
    assert!(
        stdout.contains("after-separator\n"),
        "the profiled program must receive arguments after `--`:\n{stdout}"
    );
    assert!(
        !stdout.contains("Profile:"),
        "the report must not mix into the program's stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("Profile:"),
        "the profile must still be printed on stderr:\n{stderr}"
    );

    let positional = run(&["profile", path, "positional"]);
    assert!(
        positional.status.success(),
        "rb profile with a positional argument failed: {}",
        String::from_utf8_lossy(&positional.stderr)
    );
    let stdout = String::from_utf8(positional.stdout).expect("program output is text");
    let stderr = String::from_utf8(positional.stderr).expect("profile output is text");
    assert!(
        stdout.contains("positional\n"),
        "the profiled program must receive arguments after the file:\n{stdout}"
    );
    assert!(
        stderr.contains("Profile:"),
        "the profile must still be printed on stderr:\n{stderr}"
    );
}

#[test]
fn edge_flamegraph_alias_exports_folded_stacks() {
    let dir = scratch_dir("flamegraph-alias");
    let source = "\
to outer()
    set a to 1
end
outer()
";
    let path = write_program(&dir, "alias.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run(&["profile", "--flamegraph", path]);
    assert!(
        out.status.success(),
        "rb profile --flamegraph failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8(out.stderr).expect("folded output is text");
    assert!(
        out.stdout.is_empty(),
        "the alias must not write stacks to stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("(root);outer "),
        "the alias must select folded stacks:\n{stderr}"
    );
    assert!(
        !stderr.contains("Profile:"),
        "the alias must not print the hotspot table:\n{stderr}"
    );
}

#[test]
fn edge_profile_help_is_answered_without_a_file() {
    for flag in ["--help", "-h"] {
        let out = run(&["profile", flag]);
        assert!(
            out.status.success(),
            "rb profile {flag} should succeed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).expect("help output is text");
        assert!(
            stdout.contains("rb profile"),
            "rb profile {flag} should print the usage line:\n{stdout}"
        );
    }
}

#[test]
fn edge_deep_recursion_profiles_within_a_large_call_depth() {
    let dir = scratch_dir("deep-recursion");
    let source = "\
to down(n)
    if n is greater than 0 then
        down(n - 1)
    end
    give back n
end
down(400)
";
    let path = write_program(&dir, "deep.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run_with_env(
        &["profile", "--folded", path],
        "REDBLUE_MAX_CALL_DEPTH",
        "2000",
    );
    assert!(
        out.status.success(),
        "profiling a deep recursion failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let folded_out = String::from_utf8(out.stderr).expect("folded output is text");
    assert!(
        folded_out.contains("(root);down;down "),
        "the recursion must still produce nested folded stacks:\n{folded_out}"
    );
    assert!(
        folded_out.lines().count() > 100,
        "deep recursion should emit many distinct stacks, got {} lines",
        folded_out.lines().count()
    );
}

/// A folded line is exactly `stack count`, the format flamegraph parsers read.
fn assert_folded_line(line: &str) -> Result<u64, String> {
    let Some((stack, count)) = line.rsplit_once(' ') else {
        return Err(format!("folded line has no count: {line:?}"));
    };
    if stack.is_empty() || stack.split(';').any(|frame| frame.is_empty()) {
        return Err(format!("folded line has an empty frame: {line:?}"));
    }
    count
        .parse::<u64>()
        .map_err(|_| format!("folded line count is not a number: {line:?}"))
}

#[test]
fn edge_folded_output_parses_when_the_program_prints() {
    let dir = scratch_dir("folded-printing");
    let source = "\
to greet(name)
    say \"Hello, \" + name
end
greet(\"world\")
";
    let path = write_program(&dir, "greet.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run(&["profile", "--folded", path]);
    assert!(
        out.status.success(),
        "rb profile --folded failed on a printing program: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("program output is text");
    let stderr = String::from_utf8(out.stderr).expect("folded output is text");

    assert_eq!(
        stdout, "Hello, world\n",
        "the program's own say output stays on stdout untouched"
    );
    assert!(
        !stderr.contains("Hello"),
        "program output must not leak into the folded stack stream:\n{stderr}"
    );
    let first = stderr
        .lines()
        .next()
        .unwrap_or_else(|| panic!("a printing program still produces folded stacks"));
    let first_count = assert_folded_line(first)
        .unwrap_or_else(|error| panic!("the first folded line must parse: {error}\n{stderr}"));
    assert!(
        first_count >= 1,
        "the first folded stack must have a positive count: {first:?}"
    );
    for line in stderr.lines() {
        assert_folded_line(line)
            .unwrap_or_else(|error| panic!("every folded line must parse: {error}\n{stderr}"));
    }
    assert!(
        stderr.contains("(root);greet "),
        "the user function's folded path must survive:\n{stderr}"
    );
}

#[test]
fn edge_profile_honors_capability_flags_and_scoped_reads() {
    let dir = scratch_dir("capability");
    let probe = dir.join("probe.rb");
    let absolute = probe.to_str().expect("path is UTF-8").to_string();
    // Point the probe at itself so the existence check has a real file to see.
    write_program(
        &dir,
        "probe.rb",
        &format!("say files.exists(\"{}\")\n", absolute.replace('\\', "\\\\")),
    );

    let grant = format!("--allow-read={}", dir.to_str().expect("dir is UTF-8"));
    let out = run(&["profile", grant.as_str(), absolute.as_str()]);
    assert!(
        out.status.success(),
        "rb profile with --allow-read failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("program output is text");
    let stderr = String::from_utf8(out.stderr).expect("profile output is text");
    assert!(
        stdout.contains("yes\n"),
        "the profile run must carry the granted read authority:\n{stdout}"
    );
    let row = table_row(&stderr, "files_exists")
        .unwrap_or_else(|| panic!("the builtin that ran needs a hotspot row:\n{stderr}"));
    assert_eq!(row[1], "1", "files.exists was called once: {row:?}");
    assert_eq!(row[2], "1", "the builtin is charged one work unit: {row:?}");

    let other = scratch_dir("capability-other");
    let refusal_scope = format!("--allow-read={}", other.to_str().expect("dir is UTF-8"));
    let refusal = run(&["profile", refusal_scope.as_str(), absolute.as_str()]);
    assert!(
        !refusal.status.success(),
        "a read outside the granted scope must be refused, not silently allowed"
    );
    let refusal_stderr = String::from_utf8_lossy(&refusal.stderr);
    assert!(
        refusal_stderr.contains("PermissionError:") && refusal_stderr.contains("--allow-read"),
        "the denial must name the missing capability and its flag:\n{refusal_stderr}"
    );
}

#[test]
fn edge_after_file_help_is_a_program_argument_not_cli_help() {
    let dir = scratch_dir("after-file-help");
    let source = "say sys.argv()[0]\n";
    let path = write_program(&dir, "args.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    for flag in ["--help", "-h"] {
        let out = run(&["profile", path, flag]);
        assert!(
            out.status.success(),
            "rb profile {path} {flag} should profile the program: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).expect("program output is text");
        let stderr = String::from_utf8(out.stderr).expect("profile output is text");
        assert!(
            stdout.contains(&format!("{flag}\n")),
            "{flag} after the file must reach the program's sys.argv:\n{stdout}"
        );
        assert!(
            !stdout.contains("Usage:"),
            "a help flag after the file must not print CLI help:\n{stdout}"
        );
        assert!(
            stderr.contains("Profile:"),
            "the file must still be profiled:\n{stderr}"
        );
    }
}

#[test]
fn edge_builtin_work_gets_its_own_hotspot_row() {
    let dir = scratch_dir("builtin-heavy");
    let source = "\
say uppercase(\"hello\")
say join([\"a\", \"b\"], \"-\")
say length([1, 2, 3])
";
    let path = write_program(&dir, "builtins.rb", source);
    let path = path.to_str().expect("path is UTF-8");

    let out = run(&["profile", path]);
    assert!(
        out.status.success(),
        "rb profile failed on a builtin-heavy program: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8(out.stderr).expect("profile output is text");
    for builtin in ["uppercase", "join", "length"] {
        let row = table_row(&stderr, builtin)
            .unwrap_or_else(|| panic!("builtin {builtin} has no hotspot row:\n{stderr}"));
        assert_eq!(row[1], "1", "{builtin} was called once: {row:?}");
        assert_eq!(
            row[2], "1",
            "{builtin}'s work is attributed to its own row: {row:?}"
        );
        assert_eq!(row[3], "1", "{builtin} is a leaf with no callees: {row:?}");
    }

    let folded = run(&["profile", "--folded", path]);
    assert!(folded.status.success());
    let folded_out = String::from_utf8(folded.stderr).expect("folded output is text");
    for builtin in ["uppercase", "join", "length"] {
        assert!(
            folded_out.contains(&format!("(root);{builtin} 1\n")),
            "builtin {builtin} must appear on the caller's folded stack:\n{folded_out}"
        );
    }
}
