//! `bootstrap/compiler.rbl` — the compiler written in Redblue (ladder stage S2).
//!
//! Stage 1 is the Rust `rb compile`: `src/lexer.rs` -> `src/parser.rs` ->
//! `src/bytecode/codegen.rs` -> `Chunk::encode`. Stage 2 is
//! `bootstrap/compiler.rbl`: the same four stages, written in Redblue and run by
//! the Rust `rb`. The ladder's rule is that stage 2 is not a *second* compiler
//! but the *same* one, and the only evidence that says so is the bytes: for a
//! program both engines accept, the two must produce one file, byte for byte.
//!
//! So every test here compares `fs::read(stage2.rbc)` against
//! `compile_source(source).encode()` and nothing else. A stage-2 compiler that
//! runs, emits a plausible file and differs in one byte fails every test here.
//!
//! Nothing in `bootstrap/` is reachable from `rb compile`, and nothing in `src/`
//! special-cases a path: the tests would notice, because a shim would make the
//! two byte-identical without the Redblue source doing the work.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The self-hosted compiler under test.
fn compiler() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("bootstrap/compiler.rbl")
}

/// A path under `target/tmp/`. Nothing is ever written to `corpus/` or
/// `bootstrap/`: a test that rewrote what it is checking proves nothing.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/bootstrap");
    fs::create_dir_all(&dir).expect("scratch directory");
    dir.join(name)
}

/// What one stage-2 run did.
struct Stage2 {
    bytes: Vec<u8>,
    stderr: String,
    succeeded: bool,
}

/// Reads a stage-2 output file, treating *absent* as "wrote nothing" and every
/// other failure as the failure it is.
///
/// A stage 2 that refuses a program writes no file, and "no file" is a result
/// several tests here assert. But that is the *only* absence these runs are
/// allowed to have: `unwrap_or_default()` also turned an unreadable path — a
/// directory where the file should be, a permissions failure, a full disk — into
/// the same empty `Vec`, so a run whose output could not be read at all was
/// reported as a compile that wrote nothing. That is the wrong diagnosis for the
/// wrong cause, and on the byte-equality tests it hid behind a length mismatch
/// rather than naming the IO error.
///
/// So: `NotFound` is the one answer that means "wrote nothing", and everything
/// else stops the test by naming the file and the cause.
fn read_output(path: &Path) -> Vec<u8> {
    match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!(
            "stage 2's output {} could not be read, so there is nothing to compare: {error}",
            path.display()
        ),
    }
}

/// Removes a stale output file, so a run that writes nothing cannot be read as a
/// run that wrote something.
///
/// This was `let _ = fs::remove_file(...)`, which discards every failure and not
/// only the expected one. Several tests below assert "stage 2 wrote no file",
/// and if the stale file could not be removed then the assertion would be
/// reading the previous run's bytes and reporting them as this one's.
///
/// `NotFound` is the expected answer — there is nothing stale. Anything else is
/// stopped here, by name and by cause.
fn clear_output(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "the stale output {} could not be removed, so a run that writes nothing \
             would be read as a run that did: {error}",
            path.display()
        ),
    }
}

/// Compiles `source` by running `bootstrap/compiler.rbl` under the Rust `rb`.
fn stage2(name: &str, source: &str) -> Stage2 {
    let input = scratch(&format!("{name}.rb"));
    let output = scratch(&format!("{name}.rbc"));
    fs::write(&input, source).expect("write the program to compile");
    clear_output(&output);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(compiler())
        .arg(&input)
        .arg(&output)
        .output()
        .expect("the rb binary runs");

    Stage2 {
        bytes: read_output(&output),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        succeeded: run.status.success(),
    }
}

/// The same run with the interpreter's call-depth limit lowered to `call_depth`.
/// This lets a test put a flat generated input past the limit without building
/// a thousand-element fixture on the tree-walking interpreter.
fn stage2_with_call_depth(name: &str, source: &str, call_depth: usize) -> Stage2 {
    let input = scratch(&format!("{name}.rb"));
    let output = scratch(&format!("{name}.rbc"));
    fs::write(&input, source).expect("write the program to compile");
    clear_output(&output);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(compiler())
        .arg(&input)
        .arg(&output)
        .env("REDBLUE_MAX_CALL_DEPTH", call_depth.to_string())
        .output()
        .expect("the rb binary runs");

    Stage2 {
        bytes: read_output(&output),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        succeeded: run.status.success(),
    }
}

/// The bytes stage 1 writes for `source`.
fn stage1(name: &str, source: &str) -> Vec<u8> {
    match redblue::compile_source(source) {
        Ok(chunk) => chunk.encode(),
        Err(error) => {
            panic!("stage 1 refuses {name}, so there are no bytes to compare:\n{error:?}\n{source}")
        }
    }
}

/// Runs stage 2 with its optional fold-count argument and reads the count it
/// wrote, alongside the bytes it compiled.
///
/// The count is how many times `fold_num` was entered. It is the only way to
/// see the folder's work directly: at `MAX_NESTING_DEPTH` the tree-walking
/// interpreter that runs stage 2 dominates wall-clock time, so a difference
/// between a linear and a quadratic fold walk is too small to time reliably.
fn stage2_fold_calls(name: &str, source: &str) -> (u64, Vec<u8>) {
    let input = scratch(&format!("{name}.rb"));
    let output = scratch(&format!("{name}.rbc"));
    let counts = scratch(&format!("{name}.fold"));
    fs::write(&input, source).expect("write the program to compile");
    clear_output(&output);
    clear_output(&counts);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(compiler())
        .arg(&input)
        .arg(&output)
        .arg(&counts)
        .output()
        .expect("the rb binary runs");

    assert!(
        run.status.success(),
        "stage 2 failed on {name}:\n{}\nsource:\n{source}",
        String::from_utf8_lossy(&run.stderr)
    );
    let text = fs::read_to_string(&counts).expect("stage 2 writes the fold count");
    let calls = text
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("stage 2's fold count {text:?} is not a number"));
    (calls, read_output(&output))
}

/// The one comparison this file makes: stage 2 wrote exactly what stage 1 did.
fn assert_identical(name: &str, source: &str) {
    let expected = stage1(name, source);
    let actual = stage2(name, source);

    assert!(
        actual.succeeded,
        "stage 2 failed on {name}:\n{}\nsource:\n{source}",
        actual.stderr
    );
    assert_eq!(
        actual.bytes.len(),
        expected.len(),
        "stage 2 wrote {} bytes where stage 1 wrote {} for {name}",
        actual.bytes.len(),
        expected.len()
    );
    assert!(
        !actual.bytes.is_empty(),
        "stage 2 wrote no file for {name}, so it cannot agree with stage 1"
    );
    assert!(
        actual.bytes.starts_with(b"RED\x1a"),
        "stage 2's file for {name} is not a Redblue bytecode file"
    );
    assert_eq!(
        actual.bytes, expected,
        "stage 2's bytes differ from stage 1's for {name}\nsource:\n{source}"
    );
}

/// The statement kinds a corpus family is made of, compiled one per family, so
/// a regression in any of them is named rather than counted.
#[test]
fn stage2_is_byte_identical_for_each_statement_kind() {
    let programs = [
        ("say", "say \"Hello, World!\"\n"),
        ("set", "set a to 10\nset b to 20\nsay a + b\n"),
        (
            "print",
            "print \"no newline\"\nset a to 1\nsay a\n",
        ),
        (
            "if_else",
            "set a to 3\nif a is greater than 2 then\n    say \"big\"\nelse\n    say \"small\"\nend\n",
        ),
        (
            "if_without_else",
            "set a to 1\nif a is greater than 2 then\n    say \"big\"\nend\nsay \"after\"\n",
        ),
        (
            "unless",
            "set a to 1\nunless a is greater than 2 then\n    say \"small\"\nend\n",
        ),
        (
            "for_each",
            "for each x in [1, 2, 3]\n    say x\nend\n",
        ),
        (
            "for_range",
            "for each i from 1 to 3\n    say i\nend\n",
        ),
        (
            "for_range_by",
            "for each i from 10 to 1 by 3\n    say i\nend\n",
        ),
        ("repeat", "repeat 3 times\n    say \"tick\"\nend\n"),
        (
            "while",
            "set i to 0\nwhile i is less than 3\n    say i\n    set i to i + 1\nend\n",
        ),
        (
            "break_skip",
            "for each x in [1, 2, 3]\n    if x is 2 then\n        skip\n    end\n    if x is 3 then\n        break\n    end\n    say x\nend\n",
        ),
        (
            "function",
            "to add(a, b)\n    give back a + b\nend\nsay add(1, 2)\n",
        ),
        (
            "give_back_nothing",
            "to nothing_at_all()\n    give back\nend\nsay nothing_at_all()\n",
        ),
        (
            "try_catch",
            "try\n    say 1 / 0\ncatch error\n    say \"caught\"\nend\n",
        ),
        (
            // The spelled-out binder: stage 2 has to read the word `error` as the
            // handler keyword when a second name follows it on the same line, or
            // it would emit a different program than stage 1 does.
            "try_catch_error_name",
            "try\n    say 1 / 0\ncatch error problem\n    say problem\nend\n",
        ),
        (
            // The typed catch. Stage 2 has to read `of <Type>` where the catch
            // line is read and write the kind into the catch block's parameter
            // list: without that arm it binds the name `of`, leaves the kind an
            // orphan statement of its own, and emits a `.rbc` that differs from
            // stage 1's in bytes and fails at run time. Both spellings are here
            // — a name after the kind, and the default binder — with a `finally`
            // the handler is owed either way.
            "try_catch_typed",
            "try\n    say 1 / 0\ncatch error of Runtime problem\n    say problem.kind\nfinally\n    say \"cleanup\"\nend\ntry\n    say 1 / 0\ncatch error of Error\n    say error.kind\nend\n",
        ),
        (
            "try_finally",
            "try\n    say \"body\"\nfinally\n    say \"finally\"\nend\n",
        ),
        (
            "list_and_index",
            "set xs to [10, 20, 30]\nsay xs[1]\nsay length(xs)\n",
        ),
        (
            "record",
            "set r to {name: \"Ada\", age: 36}\nsay r.name\nsay r.age\n",
        ),
        (
            "nested_lists",
            "set grid to [[1, 2], [3, 4]]\nsay grid[0][1]\n",
        ),
        (
            "operators",
            "say 1 + 2 - 3 * 4 / 5 mod 6\nsay -7 + 8\nsay not yes\nsay 1 < 2\nsay 3 is greater than 2\nsay 2 is not 3\nsay 4 is greater than or equal to 4\n",
        ),
        (
            "index_bounds_error_is_compiled_too",
            "set xs to [1]\nsay xs[5]\n",
        ),
    ];

    for (name, source) in programs {
        assert_identical(name, source);
    }
}

/// The edge cases of the *source* a compiler has to read, not of the program it
/// compiles: the shapes most likely to make the two lexers disagree.
#[test]
fn edge_source_shapes_are_byte_identical() {
    // An empty file: the smallest program there is.
    assert_identical("edge_empty", "");

    // A file that is nothing but a comment and a blank line: no statements,
    // and a lexer that disagrees about `Newline` tokens still shows here.
    assert_identical("edge_comment_only", "// nothing at all\n\n   \n");

    // A trailing comment on the last line, and no newline after it.
    assert_identical("edge_no_trailing_newline", "set a to 1 // done");

    // CRLF line endings: one `Newline` token, not two.
    assert_identical("edge_crlf", "set a to 1\r\nset b to 2\r\nsay a + b\r\n");

    // A keyword inside a string is text, and a `//` inside a string is text.
    assert_identical(
        "edge_keywords_in_text",
        "say \"set to end if then\"\nsay \"a // b\"\n",
    );

    // Escapes: every one the lexer translates, and the quote and backslash
    // that have to survive the round trip into a text constant.
    assert_identical(
        "edge_escapes",
        "say \"tab:\\tnl:\\nquote:\\\"backslash:\\\\cr:\\r\"\n",
    );

    // An empty text constant: a zero-length string in the constant pool, which
    // is the one entry whose length field is 0.
    assert_identical("edge_empty_text", "say \"\"\n");

    // Text whose bytes are not ASCII, so a compiler that assumes one byte per
    // character writes a different file.
    assert_identical(
        "edge_unicode_text",
        "say \"héllo wörld\"\nsay \"日本語\"\nsay \"emoji 🐉 and 🇬🇧\"\nsay \"combining é vs é\"\n",
    );

    // A number at each end of the range, and the ones that cannot be written
    // back as their decimal text: the constant pool holds their bits.
    assert_identical(
        "edge_number_boundaries",
        "say 0\nsay -0.0\nsay 1\nsay 0.1\nsay 0.2\nsay 0.3\nsay 1e308\nsay 5e-324\nsay 2.2250738585072014e-308\nsay 9007199254740993\nsay 123456789012345678\nsay 1e-300\nsay 3.14159265358979\n",
    );

    // Nesting: an `if` inside a loop inside a function inside a loop.
    assert_identical(
        "edge_nesting",
        "to classify(xs)\n    for each x in xs\n        if x is greater than 10 then\n            say \"big\"\n        else\n            if x is greater than 5 then\n                say \"mid\"\n            else\n                say \"small\"\n            end\n        end\n    end\nend\nclassify([11, 6, 1])\n",
    );

    // A record with a repeated key, and a field that is missing.
    assert_identical(
        "edge_duplicate_and_missing_keys",
        "set r to {a: 1, a: 2}\nsay r.a\nsay r.missing\n",
    );

    // The longest chain of binary operators, which is where two precedence
    // tables disagree.
    assert_identical(
        "edge_operator_chain",
        "say 1 + 2 * 3 - 4 / 2 mod 3 + 1\nsay 1 < 2 and 3 > 4 or 5 < 6\n",
    );

    // Constant folding must make the same keep/drop decision in both compilers:
    // a division or remainder by zero and an overflowed product stay run-time
    // operations rather than becoming constants.
    assert_identical(
        "edge_unfoldable_literal_arithmetic",
        "say 1 / 0\nsay 1 mod 0\nsay 1e308 * 10\nsay 2 + 3\n",
    );

    // Literal-branch pruning where the kept branch is empty. A dangling jump
    // or a mis-patched target on the empty-branch shape shows up here as a
    // byte difference between the two compilers.
    assert_identical(
        "edge_literal_if_branches",
        "if yes then end\nif no then say \"dead\" end\nif yes then else say \"dead\" end\nif no then else say \"live\" end\nif no then say \"dead\" else say \"live\" end\nif yes then say \"live\" else say \"dead\" end\n",
    );

    // Negative and fractional remainders: the folded `MOD` must agree with the
    // live one, including the dividend's sign, so this pins the stage-2
    // folder's `%` against stage 1 for the same operands.
    assert_identical(
        "edge_negative_fractional_modulo",
        "say (0 - 7) mod 3\nsay 7 mod (0 - 3)\nsay (0 - 7.5) mod 2\nsay 7.5 mod (0 - 2)\n",
    );

    // The deepest left-deep literal chain the parser accepts. The stage-2
    // folder walks that chain by mutual recursion, so this pins that it does
    // not run out of call depth where stage 1 still compiles.
    let mut deep_chain = String::from("say 1 / 0");
    for _ in 0..redblue::parser::MAX_NESTING_DEPTH {
        deep_chain.push_str(" + 1");
    }
    deep_chain.push('\n');
    assert_identical("edge_deep_literal_chain", &deep_chain);

    // A line with no trailing newline *inside* a block, and a blank line
    // between every pair of statements: both are places two statement readers
    // can disagree about what a statement is.
    assert_identical(
        "edge_blank_lines",
        "if yes then\n\n    say 1\n\n    say 2\n\nend\n",
    );
}

/// The stage-2 folder must walk a left-deep chain once, not once per ancestor.
///
/// `1 / 0 + 1 + 1 …` is the worst case: the deepest node cannot fold, so every
/// ancestor inherits a non-literal left side. Before the folder kept each side's
/// result, the fallback re-folded the whole left subtree at each of the
/// `MAX_NESTING_DEPTH` levels, making stage 2 quadratic in the chain length
/// while the memoized Rust pass stayed linear. A byte comparison cannot see
/// that cost — at 64 levels both walks still produce the right file — so this
/// measures the walk itself through the compiler's optional fold-count output.
#[test]
fn stage2_walks_a_deep_unfoldable_chain_once() {
    let mut source = String::from("say 1 / 0");
    for _ in 0..redblue::parser::MAX_NESTING_DEPTH {
        source.push_str(" + 1");
    }
    source.push('\n');

    let started = std::time::Instant::now();
    let (calls, bytes) = stage2_fold_calls("edge_deep_literal_chain_fold_calls", &source);
    let elapsed = started.elapsed();

    assert_eq!(
        bytes,
        stage1("edge_deep_literal_chain_fold_calls", &source),
        "the counted run must still write exactly stage 1's bytes"
    );

    // One fold per binary node is `depth + 1` for this chain (the additions plus
    // the bottom division). The old walk re-folded ancestors and was quadratic —
    // 2,145 binary-node folds at `MAX_NESTING_DEPTH` — so a bound well below
    // that is the gate.
    let linear_upper = 4 * (redblue::parser::MAX_NESTING_DEPTH as u64 + 1);
    assert!(
        calls <= linear_upper,
        "stage 2 folded the maximum-depth chain {calls} times, above the linear \
         bound {linear_upper}: a fold result was recomputed at an ancestor"
    );

    // A wall-clock ceiling as well, so a future change that is linear in calls
    // but pathological in time cannot run unbounded. It is deliberately generous
    // because the debug tree-walking interpreter, not the folder, dominates this
    // run.
    assert!(
        elapsed < std::time::Duration::from_secs(120),
        "stage 2 took {elapsed:?} on the maximum-depth chain"
    );
}

/// The `else if` chain, in the compiler that is written in Redblue.
///
/// `bootstrap/compiler.rbl` had the same defect the Rust parser had: it read an
/// `if` after `else` as a nested statement, so the inner block consumed the one
/// `end` the chain shares and the outer `if` failed at end of input. The three
/// corpus programs that write the form now exercise the single-arm case; these
/// pin the rest — a middle arm, three arms with a trailing `else`, an `else if`
/// as the last arm, an empty arm, and the newline form that is still a nested
/// statement — by comparing the Redblue compiler's bytes with stage 1's.
#[test]
fn stage2_is_byte_identical_for_an_else_if_chain() {
    assert_identical(
        "edge_else_if_middle_arm",
        "set n to 2\nif n is 1 then\n    say \"one\"\nelse if n is 2 then\n    say \"two\"\nelse\n    say \"other\"\nend\n",
    );
    assert_identical(
        "edge_else_if_three_arms",
        "set n to 3\nif n is 1 then\n    say \"one\"\nelse if n is 2 then\n    say \"two\"\nelse if n is 3 then\n    say \"three\"\nelse\n    say \"other\"\nend\n",
    );
    assert_identical(
        "edge_else_if_last_arm",
        "set n to 4\nif n is 1 then\n    say \"one\"\nelse if n is 4 then\n    say \"last\"\nend\n",
    );
    assert_identical(
        "edge_else_if_empty_arm",
        "set hit to \"none\"\nif no then\n    set hit to \"first\"\nelse if yes then\nelse\n    set hit to \"else\"\nend\nsay hit\n",
    );
    assert_identical(
        "edge_else_newline_nested_if",
        "set hit to \"none\"\nif no then\n    set hit to \"first\"\nelse\n    if yes then\n        set hit to \"nested\"\n    end\nend\nsay hit\n",
    );

    // Every arm costs one block, so an outer `if` plus 63 `else if` arms sits
    // exactly on the 64-level budget. Stage 2 used to charge the arm's else
    // body and then add a level again for the arm, so it refused this chain
    // around arm 32 while stage 1 accepted it.
    let mut at_budget = String::from("set n to 63\nif n is 0 then\n    say \"0\"\n");
    for arm in 1..=63 {
        at_budget.push_str(&format!("else if n is {arm} then\n    say \"{arm}\"\n"));
    }
    at_budget.push_str("end\n");
    assert_identical("edge_else_if_chain_at_the_block_budget", &at_budget);
}

/// `nothing` heads an expression, and a stage-2 table that forgets it writes a
/// *different program* rather than reporting a difference.
///
/// `Parser::kind_starts_expression` (`src/parser.rs`) and `is_expression_start`
/// (`bootstrap/compiler.rbl`) are the same table and have to be answered by the
/// same entries. `Nothing` was in the Rust one and missing from the Redblue one,
/// and the result was silence on both sides: `say xs at nothing` was one `say`
/// of one `index` under stage 1 — 213 bytes — and a `say xs` followed by two
/// stray statements under stage 2 — 246 bytes. Neither run reported anything,
/// because each engine produced a file, and no corpus program wrote `at nothing`
/// in it, so nothing compared them.
///
/// That is why these are named rather than left to the corpus walk. A token the
/// table omits does not fail a compilation; it compiles to another program, and
/// the only evidence that says so is the bytes.
///
/// Every program below was written to fail on the pre-fix stage 2: the first two
/// emitted a different file, the third was refused outright. The last two are the
/// controls — the bracketed and pre-bound spellings, which never consult the
/// table and were already byte-identical. They are here so that a future change
/// to `nothing`'s handling is caught in the arm it actually moved.
#[test]
fn edge_nothing_heads_an_expression_on_both_engines() {
    // The worded index, the line the finding names: `at` followed by `nothing`.
    // Stage 1 parses it as one `index` whose operand is `nothing`; the pre-fix
    // stage 2 stopped the postfix loop at `at` and made two statements of the
    // rest.
    assert_identical(
        "edge_nothing_as_a_worded_index_operand",
        "set xs to [1, 2, 3]\nsay xs at nothing\n",
    );

    // The same operand behind a `give back`. This is the second use of the table
    // and it was wrong in the same way: without `nothing`, `give back` read as
    // the valueless form, left `nothing` to the statement loop, and the function
    // gained a statement it was never written with.
    assert_identical(
        "edge_nothing_as_a_give_back_value",
        "to nothing_at_all()\n    give back nothing\nend\nsay nothing_at_all()\n",
    );

    // The third use: the operand check behind `length of`. Here the pre-fix
    // stage 2 refused the program rather than compiling it differently, which is
    // the better of the two failures and still a disagreement about whether an
    // expression starts there.
    assert_identical(
        "edge_nothing_as_a_worded_length_operand",
        "say length of nothing\n",
    );

    // Control: the bracketed index reads its operand through `parse_expression`
    // and never asked the table, so it was identical before the fix and must stay
    // identical. If this one ever differs, the change is somewhere else.
    assert_identical(
        "edge_nothing_as_a_bracketed_index_operand",
        "set xs to [1, 2, 3]\nsay xs[nothing]\n",
    );

    // Control: the same operand through a name bound by `set`, which is a
    // `parse_expression` call that also never asks the table.
    assert_identical(
        "edge_nothing_through_a_name_bound_by_set",
        "set xs to [1, 2, 3]\nsay length of xs\nset n to nothing\nsay xs at n\n",
    );
}

/// **The worded index and the worded length do not swallow a comparison, and
/// both engines agree about that.**
///
/// This is the round-2 blocker. `xs at 0 is 10` and `length of xs is 3` are
/// ordinary programs, and both engines used to read them as `xs at (0 is 10)`
/// and `length(xs is 3)` — an index by a boolean and a measurement of a
/// comparison, so both failed at run time while `xs[0] is 10` and `length(xs) is
/// 3` answered. Stage 1 and stage 2 agreed about *that*, so this class of defect
/// is invisible to a byte-identity test: two engines making the same mistake
/// still produce the same bytes.
///
/// So the property is pinned directly — the worded spelling and the spelling it
/// stands for must be one program — and the operand level is pinned on both
/// sides: the comparison must fall *outside* the operand, and the arithmetic must
/// stay inside it. The arithmetic rows were byte-identical before the fix and are
/// here so that tightening the level cannot quietly take `at n + 1` with it.
#[test]
fn edge_a_comparison_after_a_worded_index_is_the_same_program_on_both_engines() {
    // The defect: the comparison belongs to the statement, not to the operand.
    assert_identical(
        "edge_worded_index_then_a_comparison",
        "set xs to [10, 20, 30]\nsay xs at 0 is 10\n",
    );
    assert_identical(
        "edge_worded_index_then_a_worded_comparison",
        "set xs to [10, 20, 30]\nsay xs at 0 is greater than 5\n",
    );
    assert_identical(
        "edge_worded_index_then_a_conjunction",
        "set xs to [10, 20, 30]\nsay xs at 1 is 20 and xs at 2 is 30\n",
    );
    assert_identical(
        "edge_worded_index_then_a_disjunction",
        "set xs to [10, 20, 30]\nsay xs at 0 is 99 or xs at 2 is 30\n",
    );
    assert_identical(
        "edge_worded_length_then_a_comparison",
        "set xs to [1, 2, 3]\nsay length of xs is 3\n",
    );

    // The controls: arithmetic stays in the operand, and the bracket and call
    // spellings never consulted the level at all.
    assert_identical(
        "edge_worded_index_with_an_arithmetic_operand",
        "set xs to [10, 20, 30]\nset n to 1\nsay xs at n + 1\n",
    );
    assert_identical(
        "edge_worded_length_with_an_arithmetic_operand",
        "say length of \"ab\" + \"cd\"\n",
    );
    assert_identical(
        "edge_worded_index_against_the_bracket_spelling",
        "set xs to [10, 20, 30]\nsay xs[0] is 10\n",
    );

    // And the disagreement has to be *run-time* about the comparison rather than
    // about the index, so the operand is pinned as the element and not as the
    // answer to a question. Run stage 1's file: `yes` is the only answer that
    // says `xs[0]` was read and compared.
    let name = "edge_worded_index_then_a_comparison";
    let run = stage2(name, "set xs to [10, 20, 30]\nsay xs at 0 is 10\n");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(scratch(&format!("{name}.rbc")))
        .output()
        .expect("the rb binary runs the compiled file");
    assert!(
        output.status.success(),
        "stage 2's own file does not run: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "yes",
        "`xs at 0 is 10` must read the element and compare it, not index by the answer"
    );
    assert!(run.succeeded, "stage 2 refused the program: {}", run.stderr);
}

/// **A construct stage 2 cannot compile is refused, never silently mistranslated.
///
/// `might fail <call>` is compiled by stage 1 and refused by stage 2 — a
/// pre-existing gap (FINDINGS.md § 4) — and the tables that decide whether a
/// token may head an expression touched it. The table said yes while
/// `parse_primary` had no arm for it, so `xs at might fail f()` became an index
/// whose operand was a guard under stage 1 and fell off the end of the primary
/// chain under stage 2.
///
/// The property worth pinning is not that stage 2 supports the guard — it does
/// not — but that the disagreement is a **refusal**, and that neither engine
/// invents a program out of a token it cannot read. The failure this test exists
/// to prevent is a stage 2 that sees a token it cannot compile and carries on,
/// writing a file that differs from stage 1's in bytes nobody looks at.
#[test]
fn edge_a_construct_stage_two_cannot_compile_is_refused_rather_than_mistranslated() {
    let source =
        "to f()\n    give back might fail g()\nend\nto g()\n    give back 1\nend\nsay f()\n";

    // Stage 1 compiles and runs it: the guard is a language construct.
    assert!(
        redblue::compile_source(source).is_ok(),
        "stage 1 must compile `might fail`, or the disagreement this test pins is not there"
    );

    // Stage 2 refuses it, and says which construct it cannot read. `parse_primary`
    // has a deliberate arm for the guard rather than letting it fall through to
    // `unexpected token mightfail`, which names the symptom rather than the gap.
    let run = stage2("edge_might_fail_behind_a_give_back", source);
    assert!(
        !run.succeeded,
        "stage 2 compiled `might fail`, which parse_primary refuses to read; a \
         compiler that carries on past a token it does not understand writes a file \
         that differs from stage 1's in bytes nobody looks at"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 left a {} byte .rbc for the program it refused",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("might fail"),
        "stage 2 refused the program without naming the construct:\n{}",
        run.stderr
    );

    // And the *worded* form, where the two tables used to be consulted by code
    // this phase added. `xs at might fail f()` is not an index: a worded operand
    // is read at level 3 and `might fail` is not a primary at that level, so `at`
    // is the name it has always been — and both engines agree on that, stage 1 by
    // refusing the unbound `at` and stage 2 by refusing the guard. Neither one
    // compiles it, which is the honest answer and the one a reader can act on.
    let worded = "to f()\n    give back 1\nend\nset xs to [1, 2, 3]\nsay xs at might fail f()\n";
    match redblue::run_source(worded) {
        Err(redblue::Error::Analyzer(message, _)) => assert!(
            message.contains("'at'"),
            "`at` is an ordinary name again, so this is the unbound-name refusal: {}",
            message
        ),
        other => panic!(
            "a worded operand is read at level 3, so `at` is the variable it has always been; \
             stage 1 gave {:?}",
            other
        ),
    }
    let run = stage2("edge_might_fail_as_a_worded_index_operand", worded);
    assert!(
        !run.succeeded && run.bytes.is_empty(),
        "stage 2 must refuse `xs at might fail f()` rather than compile an index: \
         succeeded={} bytes={}",
        run.succeeded,
        run.bytes.len()
    );
}

/// The source files under `directory`, recursively.
///
/// `.rb` is not the only extension a stage-2 input can carry: `.rbl` is the
/// canonical one and `.redblue` is still accepted, so a walk that only opened
/// `.rb` would let a terse alias in through a file it never read. The walk is
/// recursive for the same reason — a corpus subdirectory is still corpus.
fn source_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let entries = fs::read_dir(directory)
        .unwrap_or_else(|e| panic!("{} is readable: {e}", directory.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            files.extend(source_files(&path));
        } else if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("rb") | Some("rbl") | Some("redblue")
        ) {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// Whether `relative` (from the repository root) is a source the frontend is
/// expected to refuse to lex or parse: a `corpus/malformed-*` fixture, or one
/// of the known malformed corpus members in another family (`nesting-0015.rb`
/// uses a mixed assignment delimiter and `text-ops-0006.rb` has an unterminated
/// string, both listed in `phases/phase-021/FINDINGS.md` section 2).
///
/// Any other source that fails to lex or parse is a regression in the
/// frontend, not a fixture: the stage-2 corpus guard must report it rather than
/// skip it as "stage 2 refuses it whole".
fn is_known_frontend_refused_source(relative: &Path) -> bool {
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if relative.parent() == Some(Path::new("corpus")) && name.starts_with("malformed-") {
        return true;
    }
    matches!(
        relative.to_str(),
        Some("corpus/nesting-0015.rb" | "corpus/text-ops-0006.rb")
    )
}

/// The lines of `source` the parser read through the terse `let`/`ret` arms, or
/// `None` when the frontend refuses the program.
///
/// The first word of a line is not the question: `ret at 0` and `let + 1` are
/// ordinary English statements about variables named `ret` and `let`, so a
/// guard that flagged the bare word would fail on a legitimate source file.
/// Asking the parser is exact, because it is the same lookahead the compiler
/// makes. A program the frontend refuses is skipped rather than reported —
/// stage 2 refuses it whole, so it can never reach the fixed-point corpus.
fn terse_alias_lines(source: &str) -> Option<Vec<usize>> {
    let tokens = redblue::lexer::Lexer::tokenize(source).ok()?;
    let mut parser = redblue::parser::Parser::new(tokens);
    parser.parse().ok()?;
    Some(parser.terse_alias_lines().to_vec())
}

/// Terse `let … =` and `ret` programs compile identically in stage 1 and stage 2.
///
/// The Rust frontend accepts the terse aliases (phase 163) and the
/// self-hosted compiler has the same statement arms, building the same
/// `Set`/`SetMultiple`/`SetProperty`/`GiveBack` nodes and the same bytecode.
/// The property pinned here is byte-identity between the two engines on every
/// terse shape, plus clean refusal of the malformed forms the Rust parser
/// refuses (mixed delimiters, `==`, arity mismatch, duplicate targets).
#[test]
fn edge_terse_alias_programs_compile_identically_in_stage2() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // Every non-malformed stage-2 source (corpus, examples, modules and
    // `bootstrap/` itself) must still parse; the walk also guards the corpus
    // count so a broken read cannot quietly check nothing.
    let mut checked = 0usize;
    let mut skipped: Vec<PathBuf> = Vec::new();
    for directory in ["corpus", "examples", "modules", "bootstrap"] {
        let files = source_files(&root.join(directory));
        assert!(
            !files.is_empty(),
            "{directory}/ holds no source files, so this guard checked nothing"
        );
        for path in files {
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{} is readable: {e}", path.display()));
            if terse_alias_lines(&source).is_none() {
                skipped.push(path);
                continue;
            }
            checked += 1;
        }
    }
    for path in &skipped {
        let relative = path.strip_prefix(root).unwrap_or(path);
        assert!(
            is_known_frontend_refused_source(relative),
            "{} is refused by the frontend but is not a known malformed fixture; \
             a valid stage-2 source must not stop parsing (skipped: {:?})",
            relative.display(),
            skipped
                .iter()
                .map(|path| path.strip_prefix(root).unwrap_or(path))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(
        skipped.len(),
        45,
        "the guard skipped {} stage-2 sources as frontend-refused; only the 43 \
         malformed lexer/parser fixtures and the 2 known refused corpus programs \
         may be skipped (skipped: {:?})",
        skipped.len(),
        skipped
            .iter()
            .map(|path| path.strip_prefix(root).unwrap_or(path))
            .collect::<Vec<_>>()
    );
    assert!(
        checked > 300,
        "the guard checked only {checked} stage-2 sources, so the walk missed the corpus"
    );

    let terse_programs = [
        (
            "terse_let_and_ret",
            "to answer()\n    let x = 5\n    ret x\nend\nsay answer()\n",
        ),
        (
            "terse_bare_ret",
            "to answer()\n    ret\nend\nsay answer()\n",
        ),
        (
            "terse_negative_ret",
            "to f()\n    ret -1\nend\nsay f()\n",
        ),
        (
            "terse_ret_of_at_guarded",
            "to f()\n    let at = [5]\n    ret (at[0])\nend\nsay f()\n",
        ),
        (
            "terse_ret_of_expect",
            "to f()\n    ret expect 1 to be 1\nend\nsay f()\n",
        ),
        (
            "terse_multi_let",
            "let a, b = 1, 2\nsay a + b\n",
        ),
        (
            "terse_property_let",
            "set r to { a: 1 }\nlet r.b = 7\nsay r.a + r.b\n",
        ),
        (
            "terse_this_let",
            "object Box\n    has x default 0\n    to can set_x()\n        let this.x = 9\n        ret this.x\n    end\nend\nsay Box.set_x()\n",
        ),
        (
            "terse_this_plain_let",
            "let this = 1\nsay this\n",
        ),
        (
            "terse_english_variable_names",
            "to f()\n    set ret to 3\n    set let to 4\n    give back ret - 1 + let\nend\nsay f()\n",
        ),
        (
            "terse_fn_declaration",
            "fn add(a, b)\n    let total = a + b\n    ret total\nend\nsay add(2, 3)\n",
        ),
        (
            "terse_fn_zero_params_and_recursion",
            "fn zero()\n    ret 0\nend\nfn fact(n)\n    if n <= 1 then\n        ret 1\n    end\n    ret n * fact(n - 1)\nend\nsay zero()\nsay fact(5)\n",
        ),
        (
            "terse_fn_nested_declaration",
            "fn outer()\n    fn inner(x)\n        ret x + 1\n    end\n    ret inner(4)\nend\nsay outer()\n",
        ),
        (
            "terse_fn_identifier_usage",
            "to probe()\n    set fn to [10, 20]\n    set first to fn at 0\n    set second to fn[1]\n    give back first + second\nend\nsay probe()\n",
        ),
    ];
    for (name, source) in terse_programs {
        assert!(
            redblue::compile_source(source).is_ok(),
            "stage 1 must accept {name}:\n{source}"
        );
        assert_identical(name, source);
    }

    let malformed = [
        (
            "terse_double_equal",
            "let x == 1\nsay x\n",
            "A `let` assignment uses one '='; '==' compares for equality",
        ),
        (
            "terse_mixed_to",
            "let x to 1\nsay x\n",
            "A `let` assignment uses '=' not 'to'; `set ... to` is the English form, \
             and the two styles cannot be mixed",
        ),
        (
            "terse_english_equals",
            "set x = 1\nsay x\n",
            "expected to but got eq",
        ),
        (
            "terse_this_multi",
            "let this, b = 1, 2\n",
            "`let this` cannot be one of several targets; `let this = value` takes a single value",
        ),
        (
            "terse_duplicate_target",
            "let a, a = 1, 2\n",
            "Multiple assignment declares 'a' more than once",
        ),
        (
            "terse_is_delimiter",
            "let x is 1\nsay x\n",
            "A `let` assignment uses '=' not 'is'; `set ... to` is the English form, \
             and the two styles cannot be mixed",
        ),
        (
            "terse_ne_delimiter",
            "let x != 1\nsay x\n",
            "A `let` assignment uses '=' not '!='; `set ... to` is the English form, \
             and the two styles cannot be mixed",
        ),
        (
            "terse_property_mixed_to",
            "let r.a to 7\n",
            "A `let` assignment uses '=' not 'to'; `set ... to` is the English form, \
             and the two styles cannot be mixed",
        ),
        (
            "terse_generic_punctuation",
            "let x + 1\nsay x\n",
            "Expected '=' after the name in a `let` assignment, found '+'",
        ),
        (
            "terse_generic_comma",
            "let r.a, 1\n",
            "Expected '=' after the name in a `let` assignment, found ','",
        ),
        (
            "terse_generic_end_of_input",
            "let x",
            "Expected '=' after the name in a `let` assignment, found 'end of input'",
        ),
        (
            "terse_arity_mismatch",
            "let a, b = 1\n",
            "Multiple assignment has 2 names but 1 values",
        ),
        (
            "terse_extra_value",
            "let x = 1, 2\n",
            "A let with 1 name cannot take 2 values",
        ),
        ("terse_missing_value", "let x =\n", "unexpected token nl"),
        (
            "terse_fn_unclosed_header",
            "fn add(a, 1)\nend\n",
            "expected rparen but got num",
        ),
        (
            "terse_fn_missing_end",
            "fn add(a)\n    ret a\n",
            "expected end but got eof",
        ),
        (
            "terse_fn_literal_name",
            "fn 5()\nend\n",
            "expected a function name",
        ),
    ];
    for (name, source, expected) in malformed {
        assert!(
            redblue::compile_source(source).is_err(),
            "stage 1 must refuse {name}, so it is not a test:\n{source}"
        );
        let run = stage2(&format!("edge_{name}"), source);
        assert!(
            !run.succeeded,
            "stage 2 accepted malformed {name}:\n{source}"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 left a {} byte .rbc for the refused {name}",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains(expected),
            "stage 2 failed on {name} without the expected refusal {expected:?}:\n{}",
            run.stderr
        );
    }
}

/// The stage-2 corpus guard must read the parser's lookahead, not the first
/// word of a line.
///
/// `ret`, `let` and `at` are ordinary names, so an English program can begin a
/// statement with `ret` or `let` without using the terse aliases (`ret at 0`,
/// `let + 1`, a `ret` that is returned or printed). A guard that flagged the
/// bare word would reject such a program and push a writer to rename a variable
/// to satisfy a test. Asking the parser cannot: the guard is the same
/// lookahead the compiler uses. This pins both directions.
#[test]
fn edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word() {
    let english = [
        "to f()\n    set ret to 5\n    set let to 6\n    give back ret + let\nend\nsay f()\n",
        "to f()\n    set ret to [5]\n    give back ret at 0\nend\nsay f()\n",
        "to f()\n    set let to 1\n    give back let + 1\nend\nsay f()\n",
        "to f()\n    set ret to 3\n    give back ret - 1\nend\nsay f()\n",
        "to f()\n    let at 0\nend\n",
        "to f()\n    set fn to [5]\n    fn at 0\n    give back fn at 0\nend\nsay f()\n",
        "to f()\n    set fn to 1\n    give back fn + 1\nend\nsay f()\n",
        "to f()\n    set fn to [5]\n    give back fn at (0)\nend\nsay f()\n",
        "to fn(x)\n    give back x * 2\nend\nfn(3)\n",
    ];
    for source in english {
        assert_eq!(
            terse_alias_lines(source),
            Some(Vec::new()),
            "an English statement about a variable named `let`/`ret`/`fn` is not a \
             terse alias:\n{source}"
        );
    }
    assert_eq!(
        terse_alias_lines("to f()\n    let x = 5\n    ret x\nend\nsay f()\n"),
        Some(vec![2, 3]),
        "the terse `let` and `ret` statements are what this guard exists to find"
    );
    assert_eq!(
        terse_alias_lines("fn add(a)\n    give back a + 1\nend\nsay add(1)\n"),
        Some(vec![1]),
        "a terse `fn` declaration records its line"
    );
    assert_eq!(
        terse_alias_lines("fn at(x)\n    ret x + 1\nend\nsay at(4)\n"),
        Some(vec![1, 2]),
        "a terse `fn` declaration named `at` records its line alongside its `ret`"
    );
    // A refused program is skipped rather than reported: stage 2 refuses it
    // whole, so it cannot reach the fixed-point corpus.
    assert_eq!(terse_alias_lines("to f(\n"), None);
}

/// Post-135 language features compile to the same bytes in stage 2 as stage 1.
#[test]
fn edge_post_135_features_compile_identically_in_stage2() {
    assert_identical(
        "repeat_until",
        "set i to 0\nrepeat\n    set i to i + 1\nuntil i is 3\nsay i\n",
    );
    assert_identical(
        "when_literals",
        "set x to 2\nwhen x matches 1 then\n    say \"one\"\nmatches 2 then\n    say \"two\"\notherwise\n    say \"other\"\nend\n",
    );
    assert_identical(
        "when_patterns",
        "set xs to [1, 2, {a: \"x\", b: yes}]\nwhen xs matches [1, 2, {a: name, b: yes}] then\n    say name\nend\n",
    );
    assert_identical(
        "when_guard",
        "set x to 4\nwhen x matches n if n > 3 then\n    say n\notherwise\n    say 0\nend\n",
    );
}

/// A stage-2 compiler that cannot fail is not a compiler: it writes a file for
/// every input, and the file is wrong for the inputs it did not understand.
///
/// Each program here is one the frontend refuses. Stage 1 refuses them too —
/// that is the shared specification — and the test asserts both halves: the
/// Redblue compiler exits non-zero, says why, and leaves **no** `.rbc` behind.
#[test]
fn edge_malformed_source_is_reported_rather_than_compiled() {
    let malformed = [
        ("unterminated_string", "say \"never closed\n"),
        ("unclosed_block", "if yes then\n    say 1\n"),
        ("stray_end", "say 1\nend\n"),
        ("missing_value", "set a to\n"),
        ("bad_number", "say 1.2.3\n"),
        ("unclosed_string_bracket", "set xs to [1, 2\n"),
        ("bad_keyword_order", "to then\nend\n"),
        ("missing_colon_in_record", "set r to {a 1}\n"),
    ];

    for (name, source) in malformed {
        let run = stage2(name, source);
        assert!(
            redblue::compile_source(source).is_err(),
            "{name} is not a program stage 1 refuses either, so it is not a test"
        );
        assert!(
            !run.succeeded,
            "stage 2 accepted {name}, which the frontend refuses"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 left a {} byte .rbc for the refused {name}",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains("Error"),
            "stage 2 failed on {name} without saying so:\n{}",
            run.stderr
        );
    }
}

/// The corpus on disk, walked family by family.
///
/// `corpus/` is the language's specification by example, so "byte-identical on
/// the corpus" is the ladder's own acceptance gate. The families listed here are
/// the ones stage 2 compiles today; the ones it does not are named in
/// `UNSUPPORTED` below, so a gap is a constant a reader can see rather than a
/// sentence in a report, and adding a family is a one-word change.
#[test]
fn stage2_is_byte_identical_on_its_corpus_families() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let families = [
        "arithmetic",
        "text-ops",
        "lists",
        "records",
        "control-flow",
        "loop-forms",
        "functions",
        "nesting",
        "objects",
        "stdlib",
        "unicode",
        "value-tails",
        "numeric-boundary",
        "runtime-errors",
        "faults",
    ];

    let mut checked = 0usize;
    let mut refused = 0usize;
    for family in families {
        let mut entries: Vec<PathBuf> = fs::read_dir(&root)
            .unwrap_or_else(|e| panic!("the corpus is readable: {e}"))
            .map(|entry| entry.expect("a corpus entry").path())
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(family) && n.ends_with(".rb"))
            })
            .collect();
        entries.sort();

        assert!(
            !entries.is_empty(),
            "corpus family {family} has no programs to compare"
        );

        for path in entries {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let source = fs::read_to_string(&path).expect("a corpus program is UTF-8");
            if redblue::compile_source(&source).is_err() {
                // A family member the frontend refuses has no bytes to match;
                // that refusal is what `edge_malformed_source_is_reported`
                // covers, and a refused program is not a byte-identity case.
                refused += 1;
                continue;
            }
            assert_identical(&name, &source);
            checked += 1;
        }
    }

    // Exact counts, not floors. A floor is a gate that decays: `checked >= 300`
    // still passes with six corpus programs deleted, which is the whole claim
    // this test makes — that stage 2 is byte-identical on *every* program the
    // frontend accepts. And a total that is never asserted is how six files go
    // missing without anything noticing, because `refused == 6` and
    // `checked >= 300` are both still true afterwards.
    assert_eq!(
        checked, 318,
        "only {checked} corpus programs were compared; stage 2 is byte-identical on \
         every program of the corpus the frontend accepts, which is 318 of the 324 in \
         the families above — the other 6 are refused by the frontend, and the 46 in \
         `malformed` are refused too"
    );
    assert_eq!(
        checked + refused,
        324,
        "the 15 families above hold 324 programs between them; this walk saw \
         {checked} compared and {refused} refused, which is not all of them — a file \
         has been added or removed and the counts below still hold"
    );
    assert_eq!(
        refused, 6,
        "{refused} corpus programs in the families above are refused by the frontend; \
         there were 6 when phase-112 gave `else if` a parser arm, and each is listed \
         in phases/phase-021/FINDINGS.md section 2"
    );
    for family in UNSUPPORTED {
        assert!(
            !families.contains(family),
            "{family} is listed as unsupported and as compared"
        );
    }
}

/// The corpus families stage 2 does not compile yet.
///
/// `malformed` is here because the frontend refuses those programs: there are no
/// bytes to agree about. Their refusals are what
/// `edge_malformed_source_is_reported_rather_than_compiled` covers, one shape at a
/// time.
const UNSUPPORTED: &[&str] = &["malformed"];

/// `examples/*.rb` and `modules/*.rb` are the language's specification by
/// example, so stage 2 has to agree with stage 1 about every one of them.
///
/// They are whole programs that use the standard library — `files`, `time`,
/// `formats`, a module import — rather than one construct each, and they are the
/// only Redblue source in the repository that is both large and written by
/// somebody who was not thinking about this compiler. Until this test existed the
/// claim was made in a report and checked by hand; now the gate checks it.
#[test]
fn stage2_is_byte_identical_on_the_examples_and_the_modules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut checked = 0usize;

    for directory in ["examples", "modules"] {
        let dir = root.join(directory);
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{directory}/ is readable: {e}"))
            .map(|entry| entry.expect("a directory entry").path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("rb"))
            .collect();
        entries.sort();

        assert!(
            !entries.is_empty(),
            "{directory}/ has no .rb programs, so the specification by example is not being checked"
        );

        for path in entries {
            let relative = path
                .strip_prefix(env!("CARGO_MANIFEST_DIR"))
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(&path).expect("an example is UTF-8");
            assert!(
                redblue::compile_source(&source).is_ok(),
                "stage 1 refuses {relative}, so there are no bytes to compare"
            );
            // Flat, because a `name` carrying the directory would name a
            // subdirectory of the scratch directory that nothing creates.
            let name = format!(
                "{directory}-{}",
                path.file_stem().unwrap().to_string_lossy()
            );
            assert_identical(&name, &source);
            checked += 1;
        }
    }

    assert_eq!(
        checked, 10,
        "{checked} of the examples and modules were compared, not all 10; the language's \
         specification by example is what this test exists to check"
    );
}

/// The three defects below were all the same shape of mistake in different
/// places, so each is pinned by name rather than left to be counted by the
/// corpus walk that found it.
///
/// 1. An `if ... else` whose `else` holds another `if ... else`: the nested
///    parse reused the outer one's body name, so the outer `if` compiled the
///    *inner* branch as its own `then`. The two files were the same length and
///    differed in the constant pool and in one line number.
/// 2. The same `if ... else` with an empty `then`: the jump over the `else`
///    pointed at the end of the block, so the `else` ran and the `then` never
///    did, on any condition.
/// 3. `for each i from 1 to 3`: the absent step was compiled as if it were
///    present, and stage 2 died with a runtime error on `nothing`.
#[test]
fn edge_each_branch_compiles_the_statements_it_was_given() {
    // (1) A doubly-nested `else`. Each level's `then` has to survive the parse
    // of the level below it: the outer `then` is `say "A"`, and a compiler that
    // lost it produced the inner `then` twice and no `A` at all.
    assert_identical(
        "edge_if_else_nested_in_else",
        "set a to 1\n\
         if a is 1 then\n\
         \x20   say \"A\"\n\
         else\n\
         \x20   if a is 2 then\n\
         \x20       say \"B\"\n\
         \x20   else\n\
         \x20       if a is 3 then\n\
         \x20           say \"C\"\n\
         \x20       else\n\
         \x20           say \"D\"\n\
         \x20       end\n\
         \x20   end\n\
         end\n",
    );

    // (1 again) The nested `if` is only the *first* statement of the `else`, so
    // the statements after it have to be kept as well — the branch is a list,
    // and losing its head is not the only way to get it wrong.
    assert_identical(
        "edge_if_else_then_statements_after_a_nested_if",
        "set a to 1\n\
         if a is 1 then\n\
         \x20   say \"A\"\n\
         else\n\
         \x20   if a is 2 then\n\
         \x20       say \"B\"\n\
         \x20   end\n\
         \x20   say \"C\"\n\
         end\n",
    );

    // (1 a third time) The nesting on the `then` side, where the body is parsed
    // before the `else` is even looked for.
    assert_identical(
        "edge_if_else_nested_in_then",
        "set a to 1\n\
         if a is 1 then\n\
         \x20   if a is 2 then\n\
         \x20       say \"B\"\n\
         \x20   else\n\
         \x20       say \"C\"\n\
         \x20   end\n\
         else\n\
         \x20   say \"A\"\n\
         end\n",
    );

    // (2) A `then` the size of a single instruction. Nothing about it is
    // unusual except that there is nothing of it to notice a lost patch by, so
    // it is the shape that made the jump bug invisible in a disassembly read.
    assert_identical(
        "edge_if_else_empty_then",
        "set a to 1\nif a is 1 then\nelse\n    say \"two\"\nend\n",
    );
}

/// Byte equality is the ladder's rule, but two engines that agree on a wrong
/// jump would satisfy it, so the strongest statement available is also made
/// here: the two files produce the same output when the bytecode VM runs them.
///
/// This is what turns "the bytes agree" into "the bytes are right", and it is
/// the only check here that would notice a stage-2 bug that stage 1 shares.
#[test]
fn edge_the_two_engines_run_a_branching_program_the_same() {
    // Every branch of the `if` is taken at least once across the four calls, so
    // a jump that lands one instruction early or late shows up as output that
    // differs rather than as output that stops.
    let source = "\
to classify(n)\n\
\x20   if n is greater than 10 then\n\
\x20       say \"big\"\n\
\x20   else\n\
\x20       if n is greater than 5 then\n\
\x20           say \"mid\"\n\
\x20       else\n\
\x20           say \"small\"\n\
\x20       end\n\
\x20   end\n\
end\n\
classify(1)\n\
classify(7)\n\
classify(11)\n\
classify(20)\n";

    assert_identical("edge_run_same", source);

    // `assert_identical` has already left stage 2's file in the scratch
    // directory, so stage 1's is written beside it under its own name. Neither
    // run reads the other's output, and nothing here compares the two files —
    // that is what the byte test above is for. This test only runs them.
    let name = "edge_run_same";
    let stage1_file = scratch(&format!("{name}.stage1.rbc"));
    let stage2_file = scratch(&format!("{name}.rbc"));
    fs::write(
        &stage1_file,
        redblue::compile_source(source)
            .expect("stage 1 compiles the program")
            .encode(),
    )
    .expect("write stage 1's file");

    let printed = |path: &Path| -> String {
        let run = Command::new(env!("CARGO_BIN_EXE_rb"))
            .arg("vm")
            .arg(path)
            .output()
            .expect("the rb binary runs a compiled file");
        assert!(
            run.status.success(),
            "{} does not run:\n{}",
            path.display(),
            String::from_utf8_lossy(&run.stderr)
        );
        String::from_utf8_lossy(&run.stdout).into_owned()
    };

    let stage1_out = printed(&stage1_file);
    let stage2_out = printed(&stage2_file);

    assert_eq!(
        stage1_out, "small\nmid\nbig\nbig\n",
        "stage 1's file does not print what the source says, so this test proves nothing"
    );
    assert_eq!(
        stage2_out, stage1_out,
        "the two files print different things"
    );
}

/// The bounds of a range: with a step, without one, and a step that is itself
/// an expression rather than a literal.
///
/// A missing step is the case stage 2 got wrong, and it got it wrong by dying:
/// `for each i from 1 to 3` left no step to compile and stage 2 read a property
/// off `nothing`, so it produced no file at all.
#[test]
fn edge_for_range_pushes_only_the_bounds_it_was_given() {
    // No step: two bounds, and `GET_RANGE`'s arity is 2.
    assert_identical(
        "edge_for_range_no_step",
        "for each i from 1 to 3\n    say i\nend\n",
    );

    // A step: three bounds, arity 3.
    assert_identical(
        "edge_for_range_with_step",
        "for each i from 10 to 1 by 3\n    say i\nend\n",
    );

    // A step written as an expression rather than a literal, so the branch that
    // compiles it is entered because of what the parse produced, not because a
    // token was spelled `by`.
    assert_identical(
        "edge_for_range_step_is_an_expression",
        "set step to 4\nfor each i from 12 to 1 by step - 3\n    say i\nend\n",
    );

    // A descending range with no step: the step stage 1 defaults to is 1, and
    // the file must not carry a step operand the source never wrote.
    assert_identical(
        "edge_for_range_descending_no_step",
        "for each i from 1 to 3\n    say i\nend\nfor each j from 3 to 1\n    say j\nend\n",
    );
}

/// The failure channel: stage 2 must refuse what stage 1 refuses, and must
/// refuse it for the same reason rather than by accident.
///
/// The shapes here are the *branch* forms, because the three defects above were
/// all in branch handling — a compiler that walks a branch wrongly is exactly
/// the compiler most likely to walk an unterminated one wrongly too.
#[test]
fn edge_a_broken_branch_is_refused_and_writes_nothing() {
    let broken = [
        // An `else` with no `if` in front of it.
        ("edge_stray_else", "set a to 1\nelse\n    say \"two\"\nend\n"),
        // An `if` whose `else` is never closed.
        (
            "edge_unclosed_else",
            "set a to 1\nif a is 1 then\n    say \"one\"\nelse\n    say \"two\"\n",
        ),
        // An `if` with a second `else`.
        (
            "edge_two_elses",
            "set a to 1\nif a is 1 then\n    say \"one\"\nelse\n    say \"two\"\nelse\n    say \"three\"\nend\n",
        ),
        // An `if` with no `then` at all.
        (
            "edge_if_without_then",
            "set a to 1\nif a is 1\n    say \"one\"\nend\n",
        ),
        // `unless` with an `else` arm, which the grammar has no production for.
        (
            "edge_unless_with_else",
            "set a to 1\nunless a is 1 then\n    say \"one\"\nelse\n    say \"two\"\nend\n",
        ),
        // A `for each ... from ... to` with no upper bound.
        (
            "edge_for_range_no_upper_bound",
            "for each i from 1\n    say i\nend\n",
        ),
        // A `for each ... by` with no step after it.
        (
            "edge_for_range_no_step_after_by",
            "for each i from 1 to 3 by\n    say i\nend\n",
        ),
    ];

    for (name, source) in broken {
        let run = stage2(name, source);
        assert!(
            redblue::compile_source(source).is_err(),
            "{name} is not a program stage 1 refuses either, so it is not a test"
        );
        assert!(
            !run.succeeded,
            "stage 2 accepted {name}, which the frontend refuses"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 left a {} byte .rbc for the refused {name}",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains("Error"),
            "stage 2 failed on {name} without saying so:\n{}",
            run.stderr
        );
    }
}

/// Runs `rb vm <file.rbc> [args...]` and reports what it did.
struct VmRun {
    stdout: String,
    stderr: String,
    succeeded: bool,
}

/// `rb vm` over a compiled program, with the arguments after the path handed to
/// the program itself.
fn vm(args: &[&str]) -> VmRun {
    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .args(args)
        .output()
        .expect("the rb binary runs");
    VmRun {
        stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        succeeded: run.status.success(),
    }
}

/// Compiles `source` with stage 1 and returns the `.rbc` path, so a test can
/// hand a real bytecode file to `rb vm`.
fn stage1_file(name: &str, source: &str) -> PathBuf {
    let path = scratch(&format!("{name}.rbc"));
    fs::write(&path, stage1(name, source)).expect("stage 1 writes its .rbc");
    path
}

/// The next ladder rung is `rb vm stage1.rbc in.rb out.rbc`, and the only thing
/// standing in front of it is that `rb vm` took no arguments: `rb run` hands
/// everything after the path to `sys.argv()`, and `rb vm` fell through to the
/// usage arm instead. So the arguments a program run as bytecode could not be
/// read were dropped on the floor, and `rb vm` reported success having run
/// nothing at all.
///
/// This pins the argument channel and nothing else. It does not claim S3: the
/// program below is small enough to compile in test time, and it is the *shape*
/// of the S3 invocation, not the self-compilation that rung would need.
#[test]
fn edge_the_bytecode_vm_hands_arguments_to_the_program_it_runs() {
    // A program that reports exactly what it was given, so the assertion is
    // about the channel and not about the bytecode VM's own output. It reads
    // index 0 only when the list is non-empty, so the empty case is a report
    // rather than an out-of-bounds error.
    let source = "set vm_args to sys.argv()\n\
                  say length(vm_args)\n\
                  if length(vm_args) is 0 then\n\
                  \x20   say \"no arguments\"\n\
                  else\n\
                  \x20   say vm_args[0]\n\
                  end\n";
    let program = stage1_file("edge_vm_args", source);
    let path = program.to_string_lossy().into_owned();

    // Empty: a program that asks for nothing is unaffected by the arm that
    // hands arguments over — the boundary between "no arguments" and "some".
    let none = vm(&[&path]);
    assert!(
        none.succeeded,
        "rb vm on a program that asks for no arguments failed:\n{}",
        none.stderr
    );
    assert_eq!(
        none.stdout, "0\nno arguments\n",
        "a program run with no arguments should see an empty list"
    );

    // Singleton: exactly one argument, which is the shape `rb run` already had
    // and `rb vm` did not.
    let one = vm(&[&path, "first"]);
    assert!(
        one.succeeded,
        "rb vm dropped the program's own arguments and failed:\n{}",
        one.stderr
    );
    assert_eq!(
        one.stdout, "1\nfirst\n",
        "rb vm did not hand 'first' to the program; it ran it with no arguments"
    );

    // More than one, so a partial read — taking only the first — is caught too.
    let three = vm(&[&path, "in.rb", "out.rbc", "extra"]);
    assert!(
        three.succeeded,
        "rb vm failed with three arguments:\n{}",
        three.stderr
    );
    assert_eq!(
        three.stdout, "3\nin.rb\n",
        "rb vm did not hand every argument after the path to the program"
    );
}

/// `rb vm` reaching the usage arm is a refusal, and a refusal has to be visible:
/// it printed the help text and exited **0**, so a shell checking `$?` could
/// not tell "ran the program" from "understood nothing of what you asked".
#[test]
fn edge_the_bytecode_vm_reports_a_bad_invocation_as_a_failure() {
    // A path with no `.rbc` extension: `rb vm` refuses it by extension, so the
    // refusal has to arrive before anything is read.
    let not_bytecode = vm(&["edge_vm_not_a_file.txt"]);
    assert!(
        !not_bytecode.succeeded,
        "rb vm on a file that is not bytecode exited 0"
    );
    assert!(
        not_bytecode.stderr.contains("not a bytecode file"),
        "rb vm did not say why it refused:\n{}",
        not_bytecode.stderr
    );

    // A missing file: an `IoError` has to reach the shell as a non-zero status.
    let missing = vm(&["edge_vm_absent.rbc"]);
    assert!(
        !missing.succeeded,
        "rb vm on a missing file exited 0, having printed:\n{}",
        missing.stdout
    );
    assert!(
        missing.stderr.contains("Error"),
        "rb vm on a missing file did not report the failure:\n{}",
        missing.stderr
    );

    // Four arguments. This is the invocation S3 needs — `rb vm stage1.rbc in.rb
    // out.rbc` — and it matched neither the `compile -o` arm nor the `run` arm
    // nor the bare-`4` arm, so it fell through to `_ => print_help()`, which
    // returns normally. It printed the help text and exited **0**: a shell
    // could not tell it had done nothing.
    let too_many = vm(&["edge_vm_extra.rbc", "in.rb", "out.rbc", "four"]);
    assert!(
        !too_many.succeeded,
        "rb vm with arguments exited 0, having printed:\n{}",
        too_many.stdout
    );
}

/// Ladder stage **S3**: the compiler, compiled by itself, still emits the same
/// bytes.
///
/// `stage1.rbc` is `bootstrap/compiler.rbl` compiled by stage 1. Running that
/// `.rbc` under `rb vm` makes it stage 2 the long way round — no Rust fast path,
/// no tree-walker, nothing but the bytecode VM executing Redblue that compiles
/// Redblue. Its output for a program must equal what stage 1 wrote for the same
/// program, byte for byte.
///
/// This could not run at all before `push_loop` recorded a loop's `stack_base`
/// one below the height its body ran at: leaving a `for each` truncated a value
/// the enclosing frame had pushed, so `apply_patches` — a `while` containing a
/// `for each`, with a call after them — lost an operand and died with `bytecode
/// asked for 2 values its frame never pushed`.
///
/// The corpus here is a *sample* of each family, so that the shapes a stage-2
/// run is most likely to get wrong are named one by one.
/// `edge_stage3_is_byte_identical_on_every_corpus_program` is the same comparison
/// over all 314, and `edge_stage3_is_byte_identical_on_the_awkward_shapes` is it
/// over the statement shapes the corpus families do not all reach.
///
/// `name` is the scratch file's stem, so it must be flat — a name carrying the
/// `corpus/` prefix would name a directory under `target/tmp/` that nothing
/// creates, and stage 2 would fail for the wrong reason.
fn stage3(name: &str, path: &Path) -> Stage2 {
    let output = scratch(&format!("stage3-{name}.rbc"));
    clear_output(&output);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(stage1_of_the_compiler())
        .arg(path)
        .arg(&output)
        .output()
        .expect("the rb binary runs");

    Stage2 {
        bytes: read_output(&output),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        succeeded: run.status.success(),
    }
}

/// `bootstrap/compiler.rbl` compiled by stage 1 — the self-hosted compiler, built
/// once per test process so the S3 tests do not each pay for it.
fn stage1_of_the_compiler() -> PathBuf {
    use std::sync::OnceLock;
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = scratch("stage1.rbc");
        let bytes = stage1("bootstrap/compiler.rbl", &compiler_contents());
        fs::write(&path, bytes).expect("stage 1 writes the compiler's .rbc");
        path
    })
    .clone()
}

/// The source of `bootstrap/compiler.rbl`.
fn compiler_contents() -> String {
    fs::read_to_string(compiler()).expect("bootstrap/compiler.rbl is UTF-8")
}

/// One program per corpus family, named. A fixed sample rather than a slice, so
/// a change to which files exist cannot silently change what this covers.
///
/// `-0001` is the first member of every family — the corpus counts from 1, so a
/// `-0000` name names nothing. The assertion below is what says so: a sample
/// naming a file that is not there fails by naming it, rather than passing on a
/// family it never looked at.
const STAGE3_SAMPLE: &[(&str, &str)] = &[
    ("arithmetic", "corpus/arithmetic-0001.rb"),
    ("control-flow", "corpus/control-flow-0001.rb"),
    ("functions", "corpus/functions-0001.rb"),
    ("lists", "corpus/lists-0001.rb"),
    ("loop-forms", "corpus/loop-forms-0001.rb"),
    ("nesting", "corpus/nesting-0001.rb"),
    ("numeric-boundary", "corpus/numeric-boundary-0001.rb"),
    ("objects", "corpus/objects-0001.rb"),
    ("records", "corpus/records-0001.rb"),
    ("stdlib", "corpus/stdlib-0001.rb"),
    ("text-ops", "corpus/text-ops-0001.rb"),
    ("unicode", "corpus/unicode-0001.rb"),
    ("value-tails", "corpus/value-tails-0001.rb"),
];

/// The S3 fixed point, over one program from every corpus family stage 2
/// compares.
///
/// Byte-identical output is the only claim this makes. A stage 2 that runs,
/// writes a plausible `.rbc` and differs in one byte fails it.
#[test]
fn edge_stage3_is_byte_identical_on_a_sample_of_every_family() {
    let mut checked = 0usize;
    for (family, relative) in STAGE3_SAMPLE {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        assert!(
            path.is_file(),
            "the {family} sample {} is missing, so the S3 sample no longer \
             covers the family it names",
            relative
        );
        let source = fs::read_to_string(&path).expect("a corpus program is UTF-8");
        if redblue::compile_source(&source).is_err() {
            panic!("{relative} is refused by the frontend, so it has no bytes to compare");
        }

        let expected = stage1(relative, &source);
        let actual = stage3(family, &path);
        assert!(
            actual.succeeded,
            "stage 2 did not compile {relative} when run as bytecode:\n{}",
            actual.stderr
        );
        assert!(
            !actual.bytes.is_empty(),
            "stage 2 wrote no output for {relative}"
        );
        assert_eq!(
            actual.bytes, expected,
            "the self-hosted compiler emitted different bytes than stage 1 for {relative}"
        );
        checked += 1;
    }
    assert_eq!(
        checked,
        STAGE3_SAMPLE.len(),
        "the S3 sample did not run every family it names"
    );
}

/// The statement shapes that decide whether the compiler, *run as bytecode*,
/// emits the same bytes as the compiler run by the tree-walker.
///
/// The corpus families above are one program each, and each of them is a handful
/// of statements. These are the shapes whose *opcodes* differ from one another —
/// a loop, a call, a closure, a record, an object, a `try` — because the risk on
/// this path is not the compiler's lexer but the bytecode VM mis-executing one
/// construct and the compiler encoding the wrong result. A stage 2 that ran the
/// `for each` of `bootstrap/compiler.rbl` wrongly wrote bytes here too, which is
/// what the sample test above caught.
#[test]
fn edge_stage3_is_byte_identical_on_the_awkward_shapes() {
    let shapes: &[(&str, &str)] = &[
        // An empty file and one that is only a comment: no tokens, one `.rbc`.
        ("empty", ""),
        ("comment_only", "// nothing\n"),
        // A loop with a step, and one without, and a `while` with a `skip`: the
        // three shapes that have to agree on where the operand stack is.
        (
            "for_range_with_step",
            "for each i from 1 to 10 by 2\n    say i\nend\n",
        ),
        ("while_with_skip", "set i to 0\nwhile i is less than 5\n    set i to i + 1\n    if i is 3 then\n        skip\n    end\nend\nsay i\n"),
        // A call with several arguments, so the arguments have to survive being
        // pushed and then read back by the callee.
        (
            "call_with_many_arguments",
            "to total(a, b, c)\n    give back a + b + c\nend\nsay total(1, 2, 3)\n",
        ),
        // A closure over a captured variable, and a nested call chain.
        (
            "closure_and_nesting",
            "to adder(n)\n    to add(x)\n        give back x + n\n    end\n    give back add\nend\nset add5 to adder(5)\nsay add5(2)\n",
        ),
        // A record, a list and an object: three different constant-pool shapes.
        (
            "record_list_object",
            "set r to {a: 1, b: \"two\"}\nset xs to [1, 2, 3]\nsay r.a\nsay length(xs)\n",
        ),
        // A `try`/`catch`/`finally`, and an `unless`: both compile to jumps whose
        // targets have to land where the tree-walker's do. The failure is a
        // division at *run* time, so the program itself is a program.
        (
            "try_catch_finally",
            "to risky()\n    give back 1 / 0\nend\ntry\n    say risky()\ncatch failure\n    say \"caught\"\nfinally\n    say \"done\"\nend\nunless yes then\n    say \"no\"\nend\n",
        ),
        // A string with every escape, and non-ASCII text: the constant pool's
        // length fields and UTF-8 bytes.
        (
            "text_and_escapes",
            "say \"tab:\\tnl:\\nquote:\\\"backslash:\\\\\"\nsay \"héllo 日本語 🐉\"\n",
        ),
        // Every number spelling that has to survive as bits, not as text.
        (
            "number_boundaries",
            "say 0\nsay -0.0\nsay 1e308\nsay 5e-324\nsay 9007199254740993\nsay 123456789012345678\n",
        ),
        // Nested patterns: the recursive pattern parse runs inside the outer
        // list/record parser, so a program-wide name overwritten by the inner
        // parse would corrupt the outer pattern on the VM path.
        (
            "when_nested_list_pattern",
            "set xs to [[1, 2]]\nwhen xs matches [[1, 2]] then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
        ),
        (
            "when_nested_record_pattern",
            "set x to {a: {b: 1}}\nwhen x matches {a: {b: 1}} then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
        ),
    ];

    for (name, source) in shapes {
        assert!(
            redblue::compile_source(source).is_ok(),
            "{name} is refused by stage 1, so there are no bytes to compare"
        );
        let expected = stage1(name, source);

        let input = scratch(&format!("s3shape-{name}.rb"));
        fs::write(&input, source).expect("write the program for stage 3 to compile");
        let actual = stage3(&format!("s3shape-{name}"), &input);

        assert!(
            actual.succeeded,
            "stage 2 run as bytecode did not compile {name}:\n{}\nsource:\n{source}",
            actual.stderr
        );
        assert!(
            !actual.bytes.is_empty(),
            "stage 2 wrote no file for {name} when run as bytecode"
        );
        assert_eq!(
            actual.bytes.len(),
            expected.len(),
            "stage 2 wrote {} bytes where stage 1 wrote {} for {name} run as bytecode",
            actual.bytes.len(),
            expected.len()
        );
        assert_eq!(
            actual.bytes, expected,
            "stage 2 run as bytecode emitted different bytes than stage 1 for {name}\n\
             source:\n{source}"
        );
    }
}

/// The S3 comparison over the **whole** corpus, not a sample of it.
///
/// `stage2_is_byte_identical_on_its_corpus_families` makes this comparison with
/// the tree-walker executing the compiler. This one makes it with the bytecode VM
/// executing the compiler, which is the only execution path S3 has: a stage 2
/// that is byte-identical under one engine and wrong under the other is not a
/// compiler, it is a coincidence. 318 programs, about a minute.
#[test]
fn edge_stage3_is_byte_identical_on_every_corpus_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let mut checked = 0usize;
    let mut refused = 0usize;

    let mut entries: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("the corpus is readable: {e}"))
        .map(|entry| entry.expect("a corpus entry").path())
        .filter(|path| {
            path.extension().and_then(|e| e.to_str()) == Some("rb")
                && !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("malformed-"))
        })
        .collect();
    entries.sort();
    // Read before the loop consumes the vector: the total is what says the walk
    // saw the whole corpus rather than a subset of it.
    let total = entries.len();
    assert_eq!(
        total, 324,
        "the corpus holds 324 programs outside `malformed`, and this walk found {total}; \
         a family has been added or removed and the counts below are not the whole \
         corpus any more"
    );

    for path in entries {
        let relative = path
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let source = fs::read_to_string(&path).expect("a corpus program is UTF-8");

        if redblue::compile_source(&source).is_err() {
            // No bytes to agree about. `edge_malformed_source_is_reported` and
            // `edge_stage3_refuses_every_malformed_corpus_program` are where the
            // refusals are asserted.
            refused += 1;
            continue;
        }

        let expected = stage1(&name, &source);
        let actual = stage3(&name, &path);
        assert!(
            actual.succeeded,
            "stage 2 run as bytecode did not compile {relative}:\n{}\nsource:\n{source}",
            actual.stderr
        );
        assert!(
            !actual.bytes.is_empty(),
            "stage 2 run as bytecode wrote no file for {relative}"
        );
        assert_eq!(
            actual.bytes, expected,
            "stage 2 run as bytecode emitted different bytes than stage 1 for {relative}"
        );
        checked += 1;
    }

    // Exact, for the reason `stage2_is_byte_identical_on_its_corpus_families`
    // says it: `checked >= 300` and `refused == 6` are both still true after six
    // corpus programs are deleted, and this test's whole claim is that *every*
    // program the frontend accepts is byte-identical through the bytecode path.
    // A floor cannot carry that claim — only the count itself can.
    assert_eq!(
        checked, 318,
        "{checked} corpus programs were compared through the bytecode path, not the \
         318 of the 324 outside `malformed` that the frontend accepts; stage 2 run \
         as bytecode is byte-identical on every one of them"
    );
    assert_eq!(
        refused, 6,
        "{refused} corpus programs outside `malformed` were refused by the frontend; \
         there were 6 when phase-112 gave `else if` a parser arm"
    );
    assert_eq!(
        checked + refused,
        total,
        "{checked} compared and {refused} refused is not every program this walk read, \
         so a program fell through without being either"
    );
}

/// Every program of the `malformed` family, through the bytecode path, held to
/// what stage 1 does with it.
///
/// `edge_malformed_source_is_reported_rather_than_compiled` covers eight shapes by
/// hand, with the tree-walker running the compiler. This walks all 46 the corpus
/// actually holds, with the bytecode VM running it, which is the path whose
/// operand-stack bookkeeping was wrong: a refusal that arrives through a
/// half-executed block has to be a refusal, not a file.
///
/// The family is not homogeneous, and saying so is the point of walking it:
///
/// - **43** are refused by the frontend's lexer or parser. Stage 2 *is* a lexer
///   and a parser, so it refuses them, exits non-zero and writes nothing.
/// - **1** is refused by the frontend's analyzer alone — an unbound name. Stage 2
///   implements no analyzer and compiles it. That is a gap, counted here so a new
///   one is noticed rather than absorbed.
/// - **2** are programs the frontend accepts. They are misfiled, and they are held
///   to the ordinary rule instead: stage 2 must agree with stage 1, byte for byte.
#[test]
fn edge_stage3_refuses_every_malformed_corpus_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let mut entries: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("the corpus is readable: {e}"))
        .map(|entry| entry.expect("a corpus entry").path())
        .filter(|path| {
            path.extension().and_then(|e| e.to_str()) == Some("rb")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("malformed-"))
        })
        .collect();
    entries.sort();

    // Exact, not a floor: the three counts below only add up to the family if
    // this one is right, and a floor here is what let `checked >= 40` stand in
    // for "all 46" while the comment above already claimed all 46.
    assert_eq!(
        entries.len(),
        46,
        "the malformed family holds {} programs, and this walk is written to cover \
         all of them; it is the only place the refusals of this family are asserted",
        entries.len()
    );

    let mut refusals = 0usize;
    let mut analyzer_only = 0usize;
    let mut accepted = 0usize;

    for path in entries {
        let relative = path
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let source = fs::read_to_string(&path).expect("a corpus program is UTF-8");

        let output = scratch("stage3-malformed.rbc");
        clear_output(&output);

        let run = Command::new(env!("CARGO_BIN_EXE_rb"))
            .arg("vm")
            .arg(stage1_of_the_compiler())
            .arg(&path)
            .arg(&output)
            .output()
            .expect("the rb binary runs");

        match redblue::compile_source(&source) {
            // A lexer or parser refusal is the compiler's own business: stage 2
            // is a lexer and a parser, so it has to refuse these too, and to
            // refuse them by failing.
            Err(redblue::Error::Lexer(_, _) | redblue::Error::Parser(_, _)) => {
                assert!(
                    !run.status.success(),
                    "stage 2 run as bytecode accepted {relative}, whose source the \
                     frontend's own lexer or parser refuses"
                );
                assert!(
                    !output.exists(),
                    "stage 2 run as bytecode left a {} byte .rbc for the refused {relative}",
                    output.metadata().map(|m| m.len()).unwrap_or(0)
                );
                refusals += 1;
            }
            // An analyzer refusal is a *name* rule — an unbound variable, a parent
            // that does not exist — and `bootstrap/compiler.rbl` implements no
            // analyzer, so it compiles these. That is a gap, not a disagreement.
            //
            // It used to be counted and nothing else, which threw away the run
            // that had just happened: stage 2 could crash on this file, exit
            // non-zero, or write bytes that were not a bytecode file at all and
            // the arm still answered `analyzer_only += 1`. What stage 2 writes
            // for a program stage 1 refuses to compile is exactly the case where
            // nobody is looking, so it is held here to the rule every other arm
            // is held to.
            //
            // Stage 1 has no bytes for this file — it refuses before codegen — so
            // byte-equality is reached by running stage 1's *codegen* on the parse
            // the analyzer refused, which is public (`Lexer` -> `parser::parse` ->
            // `bytecode::compile_program`) and is the whole of stage 1 minus the
            // analyzer stage 2 does not have. The arms then agree about the
            // program, and the only disagreement left is the one being recorded.
            Err(redblue::Error::Analyzer(_, _)) => {
                let tokens = redblue::lexer::Lexer::tokenize(&source)
                    .expect("the lexer accepts a program the analyzer refused");
                let program = redblue::parser::parse(tokens)
                    .expect("the parser accepts a program the analyzer refused");
                let expected = redblue::bytecode::compile_program(&program)
                    .expect("codegen accepts a program the analyzer refused")
                    .encode();

                assert!(
                    run.status.success(),
                    "stage 2 run as bytecode failed on {relative}, whose only frontend \
                     refusal is the analyzer's, and it has no analyzer:\n{}",
                    String::from_utf8_lossy(&run.stderr)
                );
                let actual = read_output(&output);
                assert!(
                    !actual.is_empty(),
                    "stage 2 run as bytecode wrote no file for {relative}, which it \
                     compiles because it has no analyzer"
                );
                assert!(
                    actual.starts_with(b"RED\x1a"),
                    "stage 2 run as bytecode wrote a file for {relative} that is not a \
                     Redblue bytecode file"
                );
                assert_eq!(
                    actual, expected,
                    "stage 2 run as bytecode emitted different bytes than stage 1's \
                     codegen for {relative}, which the analyzer alone refuses"
                );
                // And the file is one this build reads back to itself, so the bytes
                // that were compared are a file rather than something shaped like
                // one.
                let decoded = redblue::Chunk::decode(&actual).unwrap_or_else(|error| {
                    panic!("stage 2's file for {relative} does not decode: {error:?}")
                });
                assert_eq!(
                    decoded.encode(),
                    expected,
                    "stage 2's file for {relative} decodes to a different chunk than \
                     stage 1's codegen emits for it"
                );
                analyzer_only += 1;
            }
            // Two programs of this family are programs the frontend accepts, so
            // they are not refusals at all. They are held to the ordinary rule:
            // stage 2 has to agree with stage 1 about them, byte for byte.
            Ok(chunk) => {
                let expected = chunk.encode();
                assert!(
                    run.status.success(),
                    "stage 2 run as bytecode refused {relative}, which the frontend accepts:\n{}",
                    String::from_utf8_lossy(&run.stderr)
                );
                assert_eq!(
                    read_output(&output),
                    expected,
                    "stage 2 run as bytecode emitted different bytes than stage 1 for {relative}, \
                     which the frontend accepts"
                );
                accepted += 1;
            }
            Err(other) => {
                panic!("{relative} is refused in a way this test does not name: {other:?}")
            }
        }
    }

    assert_eq!(
        refusals, 43,
        "the malformed family holds 43 programs the frontend's lexer or parser refuses; \
         this walk refused {refusals} of them through the bytecode path"
    );
    assert_eq!(
        analyzer_only, 1,
        "{analyzer_only} programs of the malformed family are refused by the frontend's \
         analyzer alone, and stage 2 has no analyzer — there was 1"
    );
    assert_eq!(
        accepted, 2,
        "{accepted} programs of the malformed family are programs the frontend accepts, \
         so they are compared rather than refused; there were 2"
    );
}

/// A stage-2 run that fails has to say so, and has to write nothing.
///
/// The fixed point above is a comparison of bytes; a stage 2 that exits non-zero
/// after writing a plausible file would satisfy nothing, and one that exits zero
/// after failing would report a compiler that works. So both halves are pinned:
/// a refused program produces no `.rbc` at all, and a bad invocation to the
/// self-hosted compiler is a non-zero exit rather than a silent success.
#[test]
fn edge_stage3_reports_a_failure_rather_than_writing_a_file() {
    // A program the frontend refuses. Stage 2 must not invent bytes for it.
    let broken = scratch("stage3-broken.rb");
    fs::write(&broken, "say \"unterminated\n").expect("the broken program is written");
    let output = scratch("stage3-broken.rbc");
    clear_output(&output);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(stage1_of_the_compiler())
        .arg(&broken)
        .arg(&output)
        .output()
        .expect("the rb binary runs");

    assert!(
        !run.status.success(),
        "compiling an unterminated string must be a failure, not an exit 0"
    );
    assert!(
        !output.exists(),
        "a refused program must leave no output file behind, so a stale one \
         cannot be mistaken for a fresh compile"
    );

    // And a path that is not Redblue source at all — a bytecode file — must be
    // refused by the same invocation, rather than being read as text.
    let not_source = scratch("stage3-not-source.rb");
    fs::write(&not_source, stage1("tiny", "say 1\n")).expect("the .rbc is written");
    clear_output(&output);

    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(stage1_of_the_compiler())
        .arg(&not_source)
        .arg(&output)
        .output()
        .expect("the rb binary runs");

    assert!(
        !run.status.success(),
        "handing the compiler a .rbc must be a failure"
    );
    assert!(
        !output.exists(),
        "a refused input must leave no output file behind"
    );
}

// ---------------------------------------------------------------------------
// S3 — the fixed point
// ---------------------------------------------------------------------------

/// Three self-compilations, made once per test process and read by the two tests
/// below.
///
/// The definition of done asks for the fixed point *and* for three consecutive
/// runs, and those are three runs of the same expensive thing, so they are made
/// once here and read twice. A `OnceLock` rather than a file: the bytes are in
/// memory, and two tests in one process must not race for them.
///
/// They run at the same time rather than one after another, because one
/// self-compilation is minutes in a test build and three of them in series is a
/// gate nobody reads. Nothing is shared but the already-written `stage1.rbc`,
/// which no run writes, and each run writes a file of its own — so what runs
/// beside what cannot change a byte, which is exactly the claim
/// `edge_three_consecutive_self_compilations_are_byte_identical` makes about them.
fn self_compilations() -> &'static [Stage2; 3] {
    static RUNS: std::sync::OnceLock<[Stage2; 3]> = std::sync::OnceLock::new();
    RUNS.get_or_init(|| {
        let running: Vec<std::process::Child> = (0..3)
            .map(|run| self_compile(run).expect("the rb binary starts"))
            .collect();

        let runs: Vec<Stage2> = running
            .into_iter()
            .zip(0..3)
            .map(|(child, run)| {
                let executed = child.wait_with_output().unwrap_or_else(|error| {
                    panic!("self-compilation {run} could not be waited on: {error}")
                });
                Stage2 {
                    bytes: read_output(&scratch(&format!("stage3-self-{run}.rbc"))),
                    stderr: String::from_utf8_lossy(&executed.stderr).into_owned(),
                    succeeded: executed.status.success(),
                }
            })
            .collect();

        let mut runs = runs.into_iter();
        [
            runs.next().expect("three runs were made"),
            runs.next().expect("three runs were made"),
            runs.next().expect("three runs were made"),
        ]
    })
}

/// Starts one self-compilation and leaves it running.
///
/// `bootstrap/compiler.rbl`, compiled by itself, run as bytecode. Stage 1 is the
/// Rust `rb compile`. This is stage 2 obtained the long way round: the *same*
/// Redblue compiler, but its `.rbc` executed by the bytecode VM instead of its
/// source executed by the tree-walker. Nothing here reads
/// `stage1_of_the_compiler()`'s own output — the input and the output are two
/// different files, and the run writes only the output.
///
/// It returns the child rather than a result because the point is to have three
/// of these running at once; `self_compilations` waits for them.
fn self_compile(run: usize) -> io::Result<std::process::Child> {
    let output = scratch(&format!("stage3-self-{run}.rbc"));
    clear_output(&output);

    Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(stage1_of_the_compiler())
        .arg(compiler())
        .arg(&output)
        // Piped, not inherited: `spawn` inherits both by default, and a run that
        // fails then says why to the test log instead of to the assertion that
        // reports which of the three runs it was.
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
}

/// Ladder stage **S3**: `stage1.rbc == stage2.rbc`.
///
/// `stage1.rbc` is `bootstrap/compiler.rbl` compiled by the Rust frontend.
/// `stage2.rbc` is the same source compiled by that very file, running as
/// bytecode. The two must be one file, byte for byte — which is the only
/// statement the ladder makes about stage 3, and the only one that cannot be
/// faked by a compiler that happens to be right about small programs.
#[test]
fn edge_the_self_hosted_compiler_compiles_itself_byte_identically() {
    let stage1_bytes = fs::read(stage1_of_the_compiler()).expect("stage 1's file is readable");
    let stage2 = &self_compilations()[0];

    assert!(
        stage2.succeeded,
        "the self-hosted compiler did not compile itself when run as bytecode:\n{}",
        stage2.stderr
    );
    assert!(
        !stage2.bytes.is_empty(),
        "the self-hosted compiler wrote no file for itself"
    );

    // The file that came back has to be a bytecode file this build reads, not
    // merely something the right length: `stage2.rbc == stage1.rbc` is a
    // statement about two `.rbc` files.
    let decoded = redblue::Chunk::decode(&stage2.bytes).unwrap_or_else(|error| {
        panic!(
            "stage 2's file for the compiler does not decode, so it is not a \
             bytecode file: {error:?}"
        )
    });
    assert_eq!(
        decoded.encode(),
        stage1_bytes,
        "stage 2's file for the compiler decodes to a different chunk than stage 1 wrote"
    );

    // And the bytes themselves, which is the claim.
    assert_eq!(
        stage2.bytes.len(),
        stage1_bytes.len(),
        "stage 2 wrote {} bytes for the compiler where stage 1 wrote {}",
        stage2.bytes.len(),
        stage1_bytes.len()
    );
    assert_eq!(
        stage2.bytes, stage1_bytes,
        "the compiler compiled by itself is not the compiler: stage 1 and stage 2 \
         disagree about its bytecode"
    );
}

/// Three consecutive self-compilations, byte for byte.
///
/// Determinism is a separate claim from the fixed point: a compiler that is
/// self-consistent but reads a hash map in whatever order it happens to hold,
/// or a pool that a run fills in a different order from the last, agrees with
/// itself only sometimes. Three runs is the definition of done's number.
///
/// The first is the run `edge_the_self_hosted_compiler_compiles_itself_byte_identically`
/// already made, so this test makes the other two and compares all three.
#[test]
fn edge_three_consecutive_self_compilations_are_byte_identical() {
    let runs = self_compilations();
    let first = &runs[0];
    assert!(
        first.succeeded,
        "the first self-compilation did not finish:\n{}",
        first.stderr
    );
    assert!(
        !first.bytes.is_empty(),
        "the first self-compilation wrote no file, so nothing was compared"
    );

    for (index, run) in runs.iter().enumerate().skip(1) {
        assert!(
            run.succeeded,
            "self-compilation {index} did not finish:\n{}",
            run.stderr
        );
        assert_eq!(
            run.bytes.len(),
            first.bytes.len(),
            "self-compilation {index} wrote {} bytes where run 0 wrote {}",
            run.bytes.len(),
            first.bytes.len()
        );
        assert_eq!(
            run.bytes, first.bytes,
            "self-compilation {index} emitted different bytes than run 0, so the \
             compiler is not deterministic"
        );
    }
}

/// The step budget is a real guard, and the fixed point is a real program run
/// under it.
///
/// Ladder stage S3 needs one self-compilation to finish inside the published
/// per-program step budget, which is why `MAX_STEPS` had to be measured against
/// it. This pins the other half: the budget still refuses a program that
/// outlasts it, and it refuses it by failing rather than by writing a truncated
/// `.rbc` that a later run could mistake for a compile.
#[test]
fn edge_the_self_compilation_still_obeys_the_step_budget() {
    let output = scratch("stage3-starved.rbc");
    clear_output(&output);

    // A budget the compiler cannot possibly finish inside. It is set on the
    // child process only: the point is what `rb vm` does when a run is starved,
    // not what this process's own limits are.
    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("vm")
        .arg(stage1_of_the_compiler())
        .arg(compiler())
        .arg(&output)
        .env("REDBLUE_MAX_STEPS", "1000")
        .output()
        .expect("the rb binary runs");

    assert!(
        !run.status.success(),
        "a run starved of steps exited 0, so the step budget is not a bound"
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("Step budget"),
        "a starved run failed without naming the budget:\n{stderr}"
    );
    assert!(
        !output.exists(),
        "a run stopped by the step budget left a {} byte .rbc behind, which a \
         later run could read as a finished compile",
        output.metadata().map(|m| m.len()).unwrap_or(0)
    );
}

/// The shape stage 2 gets wrong: a `while` loop whose body holds another one.
///
/// `compile_while` used to keep the slot of its own `JumpIfFalse` in a name
/// across the call that compiles its body — and a name a Redblue function
/// assigns is one program-wide name, so the inner loop's `compile_while` took
/// the outer loop's slot and patched the wrong jump. The compiler's own lexer
/// has exactly this shape, which is why nothing but compiling the compiler
/// found it: the outer loop then pointed at the end of its block instead of the
/// instruction after itself, and `bootstrap/compiler.rbl` came back 15 bytes
/// longer than stage 1 wrote for it.
///
/// Each `while` is one statement, so the shape is reproduced here with nested
/// `while`s of different lengths, and the assertion is the whole `.rbc`.
#[test]
fn edge_a_while_loop_nested_in_another_patches_its_own_jump() {
    let shapes: &[(&str, &str)] = &[
        // The smallest shape that has the defect: an outer loop whose body ends
        // in an inner loop, and a statement after the outer `end` so that "one
        // past the loop" and "end of the block" are different offsets.
        (
            "nested_while",
            "to count(n)\n\
             \x20   set total to 0\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set j to 0\n\
             \x20       while j < i\n\
             \x20           set total to total + j\n\
             \x20           set j to j + 1\n\
             \x20       end\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back total\n\
             end\n\
             say count(4)\n",
        ),
        // Three deep, because the third loop's slot is the one the second took
        // and the second's is the one the first took.
        (
            "three_nested_while",
            "to count(n)\n\
             \x20   set total to 0\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set j to 0\n\
             \x20       while j < i\n\
             \x20           set k to 0\n\
             \x20           while k < j\n\
             \x20               set total to total + k\n\
             \x20               set k to k + 1\n\
             \x20           end\n\
             \x20           set j to j + 1\n\
             \x20       end\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back total\n\
             end\n\
             say count(4)\n",
        ),
        // An `if` inside the inner loop: the branch's own jump is patched too,
        // so a body that is not only a loop is covered as well.
        (
            "while_with_if_inside",
            "to count(n)\n\
             \x20   set total to 0\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set j to 0\n\
             \x20       while j < i\n\
             \x20           if j is 1 then\n\
             \x20               set total to total + 10\n\
             \x20           else\n\
             \x20               set total to total + j\n\
             \x20           end\n\
             \x20           set j to j + 1\n\
             \x20       end\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back total\n\
             end\n\
             say count(4)\n",
        ),
        // A `while` inside a `for each`: the other loop form, whose body is
        // compiled by `compile_loop_body` and reaches the same `compile_while`.
        (
            "while_inside_for_each",
            "set total to 0\n\
             for each n in [1, 2, 3]\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set total to total + i\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             end\n\
             say total\n",
        ),
        // The boundary the fix turns on: "the instruction after this loop" and
        // "the end of the block" are the same offset only when nothing follows
        // the loop. An *empty* body puts the condition's `JumpIfFalse` one
        // instruction from the jump back to the top, so a patch that is off by
        // one instruction is visible here and nowhere else.
        (
            "nested_while_with_empty_bodies",
            "to count(n)\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set j to 0\n\
             \x20       while j < 0\n\
             \x20       end\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back i\n\
             end\n\
             say count(3)\n",
        ),
        // The same shape reached through a branch rather than straight down: the
        // inner loop is inside the `else` of an `if`, so two jumps and one loop
        // exit are patched in the order they were recorded.
        (
            "while_in_else_containing_while",
            "to count(n)\n\
             \x20   set total to 0\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       if i is 0 then\n\
             \x20           set total to total + 1\n\
             \x20       else\n\
             \x20           set j to 0\n\
             \x20           while j < i\n\
             \x20               set total to total + j\n\
             \x20               set j to j + 1\n\
             \x20           end\n\
             \x20       end\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back total\n\
             end\n\
             say count(4)\n",
        ),
        // A `while` whose body holds no loop, so the slot survives: the case
        // that already worked, pinned so the fix cannot be "always take the
        // end of the block".
        (
            "while_with_plain_body",
            "to count(n)\n\
             \x20   set total to 0\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set total to total + i\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   give back total\n\
             end\n\
             say count(4)\n",
        ),
        // One loop, in a block that is nothing but that loop: the exit offset
        // and the end of the block are then the same number, so the two answers
        // the patch could give are indistinguishable. It is here so that a fix
        // which *always* used one of them would still be caught by the cases
        // above rather than passing because of this one.
        (
            "lone_while_filling_its_block",
            "to count(n)\n\
             \x20   set i to 0\n\
             \x20   while i < n\n\
             \x20       set i to i + 1\n\
             \x20   end\n\
             \x20   set i to 0\n\
             end\n\
             say count(3)\n",
        ),
    ];

    for (name, source) in shapes {
        assert_identical(name, source);
    }
}

// Phase 074: the compiler's intern table is internal to
// `bootstrap/compiler.rbl`, so the direct tests build the compiler's own source
// with the fragment in `bootstrap/intern_selftest.rbl` appended in place of its
// final `main()` call. The probe runs the same `intern` and `intern_hash` the
// normal compile path runs; it only gives a test a way to call them without a
// source file that happens to use every shape needed. The probe stays out of
// `bootstrap/compiler.rbl` so the self-compilation fixed point does not include
// test-only code, and the compiler keeps its unmodified usage check.
//
// The byte-equality test is the real gate: a hash table that answers a name
// with the wrong index changes the constant pool, and the pool is part of the
// bytes. `edge_name_heavy_fixture_is_byte_identical_in_both_stages` compiles a
// program with many distinct names in both stages and requires the files to be
// one file.

struct InternOutput {
    stdout: String,
    stderr: String,
    succeeded: bool,
}

/// The compiler source with its `main()` call replaced by `entry`, after
/// `fragment`. `compiler.rbl` ends with `main()`, so cutting at the last one
/// leaves every declaration and no call.
fn compiler_probe_source(entry: &str, fragment: &str) -> String {
    let source = compiler_contents();
    let main_call = "\nmain()\n";
    let cut = source.rfind(main_call).unwrap_or_else(|| {
        panic!("bootstrap/compiler.rbl no longer ends with a main() call:\n{source}")
    });

    let fixture = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(fragment))
        .unwrap_or_else(|error| panic!("probe fragment {fragment} is readable: {error}"));

    let mut combined = String::with_capacity(source.len() + fixture.len() + entry.len() + 16);
    combined.push_str(&source[..cut]);
    combined.push_str("\n\n");
    combined.push_str(&fixture);
    combined.push_str("\n\n");
    combined.push_str(entry);
    combined.push('\n');
    combined
}

fn intern_probe_source(entry: &str) -> String {
    compiler_probe_source(entry, "bootstrap/intern_selftest.rbl")
}

fn run_intern_probe(entry: &str, name: &str) -> InternOutput {
    let path = scratch(name);
    fs::write(&path, intern_probe_source(entry)).expect("write the compiler and probe");

    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("the rb binary runs");
    InternOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        succeeded: output.status.success(),
    }
}

/// The probe is minutes of loops, and the assertions below read overlapping
/// keys from it. It runs once per test process; the tests read the same output.
fn intern_selftest() -> &'static InternOutput {
    static RUN: std::sync::OnceLock<InternOutput> = std::sync::OnceLock::new();
    RUN.get_or_init(|| {
        let run = run_intern_probe("intern_selftest()", "intern_selftest.rbl");
        assert!(
            run.succeeded,
            "the intern self-test failed:\n{}",
            run.stderr
        );
        run
    })
}

/// The value printed for `key`, which the self-test prints as `key value`.
fn intern_report<'a>(stdout: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key} ");
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("the self-test printed no '{key}' line:\n{stdout}"))
}

fn intern_number(stdout: &str, key: &str) -> i64 {
    intern_report(stdout, key)
        .parse::<i64>()
        .unwrap_or_else(|error| panic!("'{key}' is not an integer: {error}\n{stdout}"))
}

fn intern_selftest_type_error() -> Result<(), String> {
    let run = run_intern_probe(
        "intern_selftest_type_error()",
        "intern_selftest_type_error.rb",
    );
    if run.succeeded {
        Ok(())
    } else {
        Err(run.stderr)
    }
}

#[test]
fn edge_interning_the_same_name_1000_times_grows_the_table_once() {
    let run = intern_selftest();
    assert!(
        run.succeeded,
        "the intern self-test failed:\n{}",
        run.stderr
    );
    assert_eq!(
        intern_number(&run.stdout, "repeat_growth"),
        1,
        "1000 repetitions of one name grew the table by more than the one distinct name:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_number(&run.stdout, "other_growth"),
        2,
        "a second distinct name did not grow the table to exactly two entries:\n{}",
        run.stdout
    );
}

#[test]
fn edge_engineered_collision_resolves_each_name_to_its_own_index() {
    let run = intern_selftest();
    assert!(
        run.succeeded,
        "the intern self-test failed:\n{}",
        run.stderr
    );
    assert_eq!(
        intern_report(&run.stdout, "collision_found"),
        "yes",
        "the self-test failed to construct a collision:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_report(&run.stdout, "collision_distinct"),
        "yes",
        "two colliding names were given the same index:\n{}",
        run.stdout
    );

    // Both names really are in the bucket the self-test engineered, rather than
    // merely being distinct names that happened to take different buckets.
    let bucket = intern_number(&run.stdout, "collision_bucket");
    assert!(
        (0..256).contains(&bucket),
        "the self-test's collision bucket is not a bucket index:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_number(&run.stdout, "collision_a_bucket"),
        bucket,
        "the first colliding name is not in the reported bucket:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_number(&run.stdout, "collision_b_bucket"),
        bucket,
        "the second colliding name is not in the same bucket:\n{}",
        run.stdout
    );

    // Each colliding name must still resolve to the index it was given, after
    // the other one was added to the same bucket.
    for name in ["collision_a", "collision_b"] {
        let index = intern_number(&run.stdout, &format!("{name}_index"));
        let lookup = intern_number(&run.stdout, &format!("{name}_lookup"));
        assert_eq!(
            lookup, index,
            "{name} did not resolve to its own index after the collision:\n{}",
            run.stdout
        );
    }
}

#[test]
fn edge_intern_hash_spreads_many_names_across_buckets() {
    let run = intern_selftest();
    assert!(
        run.succeeded,
        "the intern self-test failed:\n{}",
        run.stderr
    );
    assert_eq!(
        intern_number(&run.stdout, "spread_growth"),
        300,
        "the probe did not intern 300 distinct spread names:\n{}",
        run.stdout
    );

    // A constant hash would leave every name in one bucket and still satisfy
    // the deduplication tests. These counts are what notice that the lookup is
    // not walking the whole table: 300 names over 256 buckets should fill well
    // over half the buckets and keep every chain short.
    let distinct = intern_number(&run.stdout, "distinct_buckets");
    assert!(
        distinct >= 150,
        "the hash left the 300 spread names in only {distinct} distinct buckets, so lookups would walk most of the table:\n{}",
        run.stdout
    );
    let max_chain = intern_number(&run.stdout, "max_chain");
    assert!(
        max_chain <= 5,
        "the longest bucket chain is {max_chain} entries, so a lookup can still walk far past its bucket:\n{}",
        run.stdout
    );

    // Two ordinary names that were not engineered to collide must land in
    // different buckets, which a hash that ignores its input cannot do.
    let ordinary_a = intern_report(&run.stdout, "ordinary_a_bucket");
    let ordinary_b = intern_report(&run.stdout, "ordinary_b_bucket");
    assert_ne!(
        ordinary_a, ordinary_b,
        "two ordinary names chose the same bucket, so the hash does not discriminate:\n{}",
        run.stdout
    );
}

#[test]
fn edge_empty_and_ten_kilobyte_names_are_interned_exactly() {
    let run = intern_selftest();
    assert!(
        run.succeeded,
        "the intern self-test failed:\n{}",
        run.stderr
    );
    assert_eq!(
        intern_report(&run.stdout, "empty_same"),
        "yes",
        "the empty name was not interned to one index:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_number(&run.stdout, "empty_growth"),
        1,
        "the empty name grew the table by more than one:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_report(&run.stdout, "long_same"),
        "yes",
        "the same 10KB name did not intern to one index:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_report(&run.stdout, "long_distinct"),
        "yes",
        "a 10KB name that differs only in its last byte reused the first index, so the name was truncated:\n{}",
        run.stdout
    );
    assert_eq!(
        intern_number(&run.stdout, "long_growth"),
        2,
        "the two 10KB names did not grow the table to exactly two entries:\n{}",
        run.stdout
    );
}

#[test]
fn edge_intern_refuses_a_name_that_is_not_a_byte_list() {
    let result = intern_selftest_type_error();
    assert!(
        result.is_err(),
        "the compiler interned a number as if it were a name"
    );
    let stderr = result.unwrap_err();
    assert!(
        stderr.contains("length requires a list or text"),
        "the failure was not the clean length error:\n{}",
        stderr
    );
    assert!(
        !stderr.contains("usage:"),
        "the run fell through to a usage error instead of reaching the intern table:\n{}",
        stderr
    );
    assert!(
        !stderr.contains("panicked"),
        "the run panicked instead of reporting a runtime error:\n{}",
        stderr
    );
}

#[test]
fn edge_name_heavy_fixture_is_byte_identical_in_both_stages() {
    let mut source = String::new();
    for index in 0..120 {
        source.push_str(&format!("set name{index} to {index}\n"));
    }
    for index in 0..120 {
        source.push_str(&format!("say name{index}\n"));
    }
    // One name emitted far more often than the others: the table must still
    // hold it once and answer every occurrence with the same index. The
    // statement count is kept well below the compiler's parser call-depth
    // limit, since the contract here is byte equality rather than size.
    for _ in 0..30 {
        source.push_str("say name0\n");
    }
    // A name is bytes, so a non-ASCII name is one name and not one entry per
    // byte. Both stages have to intern the same UTF-8 sequence.
    for name in ["naïve", "日本語", "café"] {
        source.push_str(&format!("set {name} to 1\nsay {name}\n"));
    }

    let expected = stage1("name-heavy", &source);
    let actual = stage2("name-heavy", &source);
    assert!(
        actual.succeeded,
        "stage 2 failed on the name-heavy fixture:\n{}",
        actual.stderr
    );
    assert_eq!(
        actual.bytes, expected,
        "the name-heavy fixture is not byte-identical in both stages"
    );

    let decoded = redblue::Chunk::decode(&actual.bytes).expect("stage 2's file decodes");
    let names: Vec<&str> = decoded
        .constants
        .iter()
        .filter_map(|constant| match constant {
            redblue::bytecode::Constant::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    for index in 0..120 {
        let name = format!("name{index}");
        assert_eq!(
            names.iter().filter(|candidate| **candidate == name).count(),
            1,
            "'{name}' is not in the constant pool exactly once, so the intern table did not deduplicate it"
        );
    }
    for name in ["naïve", "日本語", "café"] {
        assert_eq!(
            names.iter().filter(|candidate| **candidate == name).count(),
            1,
            "the UTF-8 name '{name}' is not in the constant pool exactly once"
        );
    }
}

/// The self-hosted lexer counts statement columns in characters, not bytes, both
/// on the first line and after a newline. A continuation byte must not advance
/// the column, or a failing statement after multi-byte text gets a byte offset
/// in its bytecode and diagnostic instead of the character column stage 1
/// reports.
#[test]
fn edge_stage2_utf8_statement_columns_match_stage1() {
    for (name, source, expected) in [
        (
            "utf8_column_inline",
            "if \"aé世🚀\" is \"aé世🚀\" then set total to 1 + \"x\" end\n",
            "1:26",
        ),
        (
            "utf8_column_after_newline",
            "say \"aé世🚀\"\nif \"aé世🚀\" is \"aé世🚀\" then set total to 1 + \"x\" end\n",
            "2:26",
        ),
    ] {
        let expected_bytes = stage1(name, source);
        let actual = stage2(name, source);
        assert!(
            actual.succeeded,
            "stage 2 failed on {name}:\n{}",
            actual.stderr
        );
        assert_eq!(
            actual.bytes, expected_bytes,
            "{name}: stage 2's UTF-8 statement column is not byte-identical to stage 1"
        );

        let stage1_path = stage1_file(&format!("{name}_stage1"), source);
        let stage2_path = scratch(&format!("{name}.rbc"));
        let stage1_run = vm(&[stage1_path
            .to_str()
            .expect("the stage 1 scratch path is UTF-8")]);
        let stage2_run = vm(&[stage2_path
            .to_str()
            .expect("the stage 2 scratch path is UTF-8")]);

        assert!(
            !stage1_run.succeeded && !stage2_run.succeeded,
            "{name}: both engines must reject the failing statement; stage1={:?}, stage2={:?}",
            stage1_run.stderr,
            stage2_run.stderr
        );
        for (stage, run) in [("stage 1", &stage1_run), ("stage 2", &stage2_run)] {
            assert!(
                run.stderr.contains("Cannot add non-numbers") && run.stderr.contains(expected),
                "{name}: {stage} must report the exact character column {expected}, got:\n{}",
                run.stderr
            );
        }
        assert_eq!(
            stage2_run.stderr, stage1_run.stderr,
            "{name}: stage 2 and stage 1 diagnostics must cite the same UTF-8 position"
        );

        let source_path = scratch(&format!("{name}.rbl"));
        fs::write(&source_path, source).expect("write the UTF-8 source file");
        let source_arg = source_path
            .to_str()
            .expect("the UTF-8 source path is UTF-8");
        let run_source = |args: &[&str]| {
            let run = Command::new(env!("CARGO_BIN_EXE_rb"))
                .args(args)
                .output()
                .expect("the rb binary runs");
            (
                run.status.success(),
                String::from_utf8_lossy(&run.stderr).into_owned(),
            )
        };
        let (default_ok, default_stderr) = run_source(&["run", source_arg]);
        let (interpreter_ok, interpreter_stderr) =
            run_source(&["run", "--interpreter", source_arg]);
        assert!(
            !default_ok && !interpreter_ok,
            "{name}: both rb run engines must reject the failing statement; default={default_stderr:?}, interpreter={interpreter_stderr:?}"
        );
        for (engine, stderr) in [
            ("rb run", &default_stderr),
            ("rb run --interpreter", &interpreter_stderr),
        ] {
            assert!(
                stderr.contains("Cannot add non-numbers") && stderr.contains(expected),
                "{name}: {engine} must report the exact character column {expected}, got:\n{stderr}"
            );
        }
    }
}

/// `this` as the operand of a worded form, on both compilers.
///
/// `this` is a primary in both `parse_primary` implementations, but each engine
/// also has a separate operand table for what may follow `at` and `of`. Both
/// tables omitted `this`, so `length of this` was refused and `this.xs at this`
/// became two statements — in stage 1 *and* stage 2. A test that only compared
/// the two engines could not see it: two compilers making the same mistake write
/// the same bytes. These cases are therefore compared to each other only after
/// the behaviour itself is pinned in `tests/index_words_test.rs`; here they
/// prove the stage-2 table was moved with the stage-1 table rather than after it.
#[test]
fn edge_this_is_a_worded_operand_on_both_compilers() {
    assert_identical(
        "edge_this_as_a_worded_length_operand",
        "object Thing\n    has xs default [1, 2, 3]\n    to can measure()\n        give back length of this\n    end\nend\nsay Thing.measure()\n",
    );
    assert_identical(
        "edge_this_as_a_worded_index_operand",
        "object Thing\n    has xs default [1, 2, 3]\n    to can pick()\n        give back this.xs at this\n    end\nend\nsay Thing.pick()\n",
    );

    // Controls: the spellings that never consulted the operand table.
    assert_identical(
        "edge_this_property_index_is_unchanged",
        "object Thing\n    has xs default [1, 2, 3]\n    to can pick()\n        give back this.xs at 0\n    end\nend\nsay Thing.pick()\n",
    );
    assert_identical(
        "edge_plain_worded_index_is_unchanged",
        "set xs to [1, 2, 3]\nsay xs at 0\n",
    );
    assert_identical(
        "edge_plain_bracketed_index_is_unchanged",
        "set xs to [1, 2, 3]\nsay xs[0]\n",
    );
}

/// `this` heads an expression on both engines, not just a worded operand.
///
/// The operand table and the expression table are separate lists in both
/// engines. Adding `this` to the first without the second still left `give back
/// this.xs at this` split into a valueless `give back` plus a separate
/// expression statement — the same shape the `nothing` cases above pin. These
/// programs never consult the operand table, so byte identity here proves the
/// expression table moved with it.
#[test]
fn edge_this_heads_an_expression_on_both_engines() {
    assert_identical(
        "edge_this_as_a_give_back_value",
        "object Thing\n    has x default 7\n    to can self_ref()\n        give back this\n    end\nend\nsay Thing.self_ref()\n",
    );
    assert_identical(
        "edge_this_as_a_return_value",
        "object Thing\n    has x default 7\n    to can self_ref()\n        return this\n    end\nend\nsay Thing.self_ref()\n",
    );
    assert_identical(
        "edge_this_as_a_give_back_worded_index",
        "object Thing\n    has xs default [1, 2, 3]\n    to can pick()\n        give back this.xs at this\n    end\nend\nsay Thing.pick()\n",
    );
    // Control: the bracketed spelling reads its operand through
    // `parse_expression`, never through either table, and must stay identical.
    assert_identical(
        "edge_this_through_a_bracketed_index",
        "object Thing\n    has xs default [1, 2, 3]\n    to can pick()\n        give back this.xs[0]\n    end\nend\nsay Thing.pick()\n",
    );
}

/// A flat program whose statement count is past the compiler VM's call-depth
/// limit.
///
/// `parse_statements` used to tail-recurse once per statement, so a program with
/// more statements than `MAX_CALL_DEPTH` made the self-hosted compiler die with
/// `Maximum call depth ... while calling 'token_kind'` instead of compiling.
/// The limit is unchanged; the parser no longer consumes a call frame per
/// statement.
#[test]
fn edge_a_flat_program_above_the_call_depth_limit_compiles_and_runs() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }

    let run = stage2("edge_flat_above_call_depth", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile {count} flat statements above the call-depth \
         limit:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote an empty .rbc for {count} flat statements"
    );
    assert!(
        run.bytes.starts_with(b"RED\x1a"),
        "stage 2's output for {count} flat statements is not a bytecode file"
    );

    let path = scratch("edge_flat_above_call_depth.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run the {count}-statement program:\n{}",
        ran.stderr
    );
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        count,
        "the {count}-statement program printed {} lines instead of {count}",
        lines.len()
    );
    assert!(
        lines.iter().all(|line| *line == "1"),
        "the {count}-statement program did not print only 1s"
    );
}

/// A generated program can be empty; the statement loop must stop at `eof`
/// without needing a statement to stop on.
#[test]
fn edge_an_empty_program_compiles_to_a_runnable_file() {
    let run = stage2("edge_empty_program", "");
    assert!(
        run.succeeded,
        "stage 2 refused an empty program:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for an empty program"
    );
    assert!(
        run.bytes.starts_with(b"RED\x1a"),
        "stage 2's output for an empty program is not a bytecode file"
    );

    let path = scratch("edge_empty_program.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run the empty program:\n{}",
        ran.stderr
    );
    assert_eq!(
        ran.stdout, "",
        "an empty program printed something:\n{}",
        ran.stdout
    );
}

/// Exactly as many statements as the compiler VM's call-depth limit. The parser
/// may use frames for nesting, but not one per statement.
#[test]
fn edge_a_flat_program_at_the_call_depth_limit_compiles() {
    let count = redblue::MAX_CALL_DEPTH;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }

    let run = stage2("edge_flat_at_call_depth", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile {count} flat statements, one per call-depth \
         limit:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for {count} flat statements"
    );
}

/// Exactly one statement past the compiler VM's call-depth limit: the smallest
/// flat program that used to reach the limit. The parser may use frames for
/// nesting, but the boundary must not be one statement wide.
#[test]
fn edge_a_flat_program_one_past_the_call_depth_limit_compiles() {
    let count = redblue::MAX_CALL_DEPTH + 1;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }

    let run = stage2("edge_flat_one_past_call_depth", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile {count} flat statements, one past the \
         call-depth limit:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for {count} flat statements"
    );
    assert!(
        run.bytes.starts_with(b"RED\x1a"),
        "stage 2's output for {count} flat statements is not a bytecode file"
    );
}

/// A nested block whose body is exactly one statement past the call-depth
/// limit. The block loop carries its own state, so the program loop's boundary
/// must not be the only one that is independent of statement count.
#[test]
fn edge_a_nested_block_one_statement_past_the_limit_compiles() {
    let count = redblue::MAX_CALL_DEPTH + 1;
    let mut source = String::from("if yes then\n");
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("end\n");

    let run = stage2("edge_nested_one_past_limit", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile a nested block holding {count} statements, \
         one past the call-depth limit:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for a nested block holding {count} statements"
    );
    assert!(
        run.bytes.starts_with(b"RED\x1a"),
        "stage 2's output for a nested block is not a bytecode file"
    );
}

/// A valid flat prefix exactly at the call-depth limit followed by a malformed
/// statement must be refused as a whole. The loop must not reach a stopping
/// rule that accepts a bad tail merely because the prefix filled the limit.
#[test]
fn edge_a_flat_program_with_a_malformed_tail_at_the_limit_is_refused() {
    let count = redblue::MAX_CALL_DEPTH;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("say \"unterminated\n");

    assert!(
        redblue::compile_source(&source).is_err(),
        "stage 1 accepted an unterminated string after {count} statements"
    );

    let run = stage2("edge_malformed_tail_at_limit", &source);
    assert!(
        !run.succeeded,
        "stage 2 accepted a malformed statement after {count} valid ones"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote a {} byte .rbc for a refused program",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the program without saying so:\n{}",
        run.stderr
    );
}

/// The last statement is inside a nested block, and the block body is itself
/// longer than the call-depth limit. This is the block-body loop, not the
/// program loop, so both have to be independent of statement count.
#[test]
fn edge_last_statement_inside_a_nested_block_compiles() {
    let count = 1_100usize;
    let mut source = String::from("if yes then\n");
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("end\n");

    let run = stage2("edge_nested_last_statement", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile a nested block holding {count} statements:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for a nested block holding {count} statements"
    );

    let path = scratch("edge_nested_last_statement.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run the nested-block program:\n{}",
        ran.stderr
    );
    assert_eq!(
        ran.stdout.lines().count(),
        count,
        "the nested-block program printed the wrong number of lines"
    );
}

/// The iterative block loop still stops at a closing token, so a block with no
/// `end` is refused rather than read to the end of the file as if it were a
/// program.
#[test]
fn edge_an_unclosed_nested_block_is_refused() {
    let source = "if yes then\nsay 1\n";
    let frontend = redblue::compile_source(source);
    assert!(
        frontend.is_err(),
        "stage 1 accepted a block with no `end`, so the refusal below is not shared"
    );

    let run = stage2("edge_unclosed_nested_block", source);
    assert!(!run.succeeded, "stage 2 accepted a block with no `end`");
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote a {} byte .rbc for a refused block",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the block without saying so:\n{}",
        run.stderr
    );
}

/// Compiling a flat program above the call-depth limit must not merely produce
/// *a* file: it must produce the Rust frontend's file, statement for statement.
/// A loop that dropped or reordered a statement would still pass a smoke test.
#[test]
fn edge_a_flat_program_above_the_limit_is_byte_identical_to_stage_one() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }

    assert_identical("edge_flat_byte_identical", &source);
}

/// The smallest non-empty program: one statement must still take the loop path
/// once and stop cleanly at `eof`, not spin or skip the body.
#[test]
fn edge_a_single_statement_program_compiles() {
    assert_identical("edge_single_statement", "say 1\n");
}

/// Skipped newlines and comments are not statements, so the loop must advance
/// past them without consuming a statement or losing the ones around them.
#[test]
fn edge_a_flat_program_with_comments_and_blank_lines_compiles() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("// generated statement\n\nsay 1\n\n");
    }

    assert_identical("edge_flat_with_comments", &source);
}

/// A flat program that starts well and then goes wrong must still be refused as
/// a whole; the loop may not write a partial `.rbc` for the valid prefix.
#[test]
fn edge_a_flat_program_with_a_malformed_tail_is_refused() {
    let mut source = String::new();
    for _ in 0..50 {
        source.push_str("say 1\n");
    }
    source.push_str("say \"unterminated\n");

    assert!(
        redblue::compile_source(&source).is_err(),
        "stage 1 accepted an unterminated string, so the refusal below is not shared"
    );

    let run = stage2("edge_flat_malformed_tail", &source);
    assert!(
        !run.succeeded,
        "stage 2 accepted a flat program with an unterminated string"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote a {} byte .rbc for a refused program",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the program without saying so:\n{}",
        run.stderr
    );
}

/// Past the call-depth limit, a loop that advanced by the wrong amount could
/// drop a statement or emit two in the wrong order and still produce a file of
/// the right shape. Each statement here prints its own index, so the output
/// pins both the count and the order across the boundary.
#[test]
fn edge_a_flat_program_above_the_limit_keeps_every_statement_in_order() {
    let count = 1_100usize;
    let mut source = String::new();
    for i in 0..count {
        source.push_str(&format!("say {i}\n"));
    }

    let run = stage2("edge_flat_statement_order", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile {count} numbered statements:\n{}",
        run.stderr
    );

    let path = scratch("edge_flat_statement_order.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run the {count}-statement program:\n{}",
        ran.stderr
    );
    let actual: Vec<String> = ran.stdout.lines().map(str::to_owned).collect();
    let expected: Vec<String> = (0..count).map(|i| i.to_string()).collect();
    assert_eq!(
        actual, expected,
        "the {count}-statement program did not print every index in order"
    );
}

/// The last statement is itself a block. A loop that stopped after a block's
/// closing token, instead of after `eof`, would lose nothing before the block
/// but would still have to keep going past its many preceding statements.
#[test]
fn edge_a_flat_program_above_the_limit_ending_in_a_nested_block_compiles() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("if yes then\nsay 2\nend\n");

    let run = stage2("edge_flat_ends_with_block", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile {count} statements ending in a block:\n{}",
        run.stderr
    );
    assert!(
        !run.bytes.is_empty(),
        "stage 2 wrote no .rbc for {count} statements ending in a block"
    );

    let path = scratch("edge_flat_ends_with_block.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run the program ending in a block:\n{}",
        ran.stderr
    );
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        count + 1,
        "the program ending in a block printed the wrong number of lines"
    );
    assert_eq!(
        lines.last().copied(),
        Some("2"),
        "the block after {count} statements did not run"
    );
}

/// A long valid prefix followed by an unclosed block must still be refused as a
/// whole. The iterative loop may not accept the prefix and then treat `eof` as
/// the block's missing `end`, and it may not write a partial `.rbc`.
#[test]
fn edge_a_flat_program_above_the_limit_with_an_unclosed_tail_block_is_refused() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("if yes then\nsay 2\n");

    assert!(
        redblue::compile_source(&source).is_err(),
        "stage 1 accepted an unclosed block after {count} statements"
    );

    let run = stage2("edge_flat_unclosed_tail_block", &source);
    assert!(
        !run.succeeded,
        "stage 2 accepted an unclosed block after {count} statements"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote a {} byte .rbc for a refused program",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the program without saying so:\n{}",
        run.stderr
    );
}

/// A block before a long flat tail must not truncate the program. The program
/// loop resumes after a nested parse returns, so statements after the block are
/// still parsed even when the tail is longer than the call-depth limit.
#[test]
fn edge_a_block_before_the_flat_tail_does_not_truncate_the_program() {
    let count = 1_100usize;
    let mut source = String::from("if yes then\nsay 0\nend\n");
    for _ in 0..count {
        source.push_str("say 1\n");
    }

    let run = stage2("edge_block_before_flat_tail", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile a block followed by {count} statements:\n{}",
        run.stderr
    );

    let path = scratch("edge_block_before_flat_tail.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run a block followed by {count} statements:\n{}",
        ran.stderr
    );
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        count + 1,
        "the block before the flat tail printed the wrong number of lines"
    );
    assert_eq!(
        lines.first().copied(),
        Some("0"),
        "the block before the flat tail did not run first"
    );
    assert!(
        lines[1..].iter().all(|line| *line == "1"),
        "the flat tail after the block did not print only 1s"
    );
}

/// Two sibling blocks after a flat prefix longer than the call-depth limit must
/// each keep their own loop state. A rewrite that reused a program-wide `done`
/// or `body` name would let the first block's exit stop the second.
#[test]
fn edge_two_sibling_blocks_after_the_limit_keep_each_body() {
    let count = 1_100usize;
    let mut source = String::new();
    for _ in 0..count {
        source.push_str("say 1\n");
    }
    source.push_str("if yes then\nsay 2\nend\n");
    source.push_str("if yes then\nsay 3\nend\n");

    let run = stage2("edge_sibling_blocks_after_limit", &source);
    assert!(
        run.succeeded,
        "stage 2 could not compile two sibling blocks after {count} statements:\n{}",
        run.stderr
    );

    let path = scratch("edge_sibling_blocks_after_limit.rbc");
    let path = path.to_str().expect("the scratch path is UTF-8");
    let ran = vm(&[path]);
    assert!(
        ran.succeeded,
        "rb vm could not run two sibling blocks after {count} statements:\n{}",
        ran.stderr
    );
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        count + 2,
        "two sibling blocks after {count} statements printed the wrong number of lines"
    );
    assert_eq!(
        &lines[count..],
        ["2", "3"],
        "the sibling blocks after {count} statements did not both run in order"
    );
}

/// A stray `end` after otherwise valid statements is malformed and must be
/// refused. The iterative loop must not mistake a closing token for the end of
/// the program and silently drop it.
#[test]
fn edge_a_stray_end_after_statements_is_refused() {
    let source = "say 1\nsay 2\nsay 3\nend\n";

    assert!(
        redblue::compile_source(source).is_err(),
        "stage 1 accepted a stray `end`, so the refusal below is not shared"
    );

    let run = stage2("edge_stray_end", source);
    assert!(!run.succeeded, "stage 2 accepted a stray `end`");
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote a {} byte .rbc for a refused program",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the stray `end` without saying so:\n{}",
        run.stderr
    );
}

/// Post-135 constructs combined in one program still compile to the same bytes.
#[test]
fn edge_post_135_nested_when_inside_repeat_until_compiles_identically() {
    assert_identical(
        "when_inside_repeat_until",
        "set i to 0\nset out to []\nrepeat\n    set i to i + 1\n    when i matches 1 then\n        append(out, \"one\")\n    matches 2 if i < 3 then\n        append(out, \"two\")\n    matches n if n > 2 then\n        append(out, n)\n    otherwise\n        append(out, 0)\n    end\nuntil i is 4\nsay out\n",
    );
}

/// A `repeat ... until` nested inside another `repeat ... until` must keep the
/// outer loop's back-edge target: a program-wide name for it would be
/// overwritten by the inner loop and patch the outer jump to the inner top.
#[test]
fn edge_post_135_nested_repeat_until_compiles_and_runs_identically() {
    let source = "set i to 0\n\
                  set total to 0\n\
                  repeat\n\
                      set i to i + 1\n\
                      set j to 0\n\
                      repeat\n\
                          set j to j + 1\n\
                          set total to total + 1\n\
                      until j >= 2\n\
                  until i >= 3\n\
                  say total\n";
    assert_identical("nested_repeat_until", source);
    let path = scratch("nested_repeat_until.rbc");
    let ran = vm(&[path.to_str().expect("scratch path is UTF-8")]);
    assert!(
        ran.succeeded,
        "nested `repeat ... until` compiled by stage 2 did not run:\n{}",
        ran.stderr
    );
    assert_eq!(
        ran.stdout, "6\n",
        "nested `repeat ... until` did not run its inner loop twice in each of three outer rounds"
    );
}

/// A pattern with more items or fields than the active call-depth limit must
/// compile in both stages: per-item binding checks and byte encoding walk the
/// items iteratively rather than spending one call frame per item. The limit
/// is lowered here so the generated pattern stays small; its depth is still
/// constant with respect to item count when the loops are iterative.
#[test]
fn edge_post_135_long_patterns_do_not_exhaust_call_depth() {
    let call_depth = 64usize;
    let count = call_depth + 1;

    let list_items = vec!["1"; count];
    let record_fields: Vec<String> = (0..count).map(|i| format!("f{i}: 1")).collect();
    let list_source = format!(
        "set xs to []\nwhen xs matches [{}] then\n    say 1\nend\n",
        list_items.join(", ")
    );
    let record_source = format!(
        "set x to nothing\nwhen x matches {{{}}} then\n    say 1\nend\n",
        record_fields.join(", ")
    );

    for (name, source) in [
        ("long_list_pattern", list_source),
        ("long_record_pattern", record_source),
    ] {
        let expected = stage1(name, &source);
        let run = stage2_with_call_depth(name, &source, call_depth);
        assert!(
            run.succeeded,
            "stage 2 failed on {name} under call-depth limit {call_depth}:\n{}\nsource:\n{source}",
            run.stderr
        );
        assert_eq!(
            run.bytes, expected,
            "stage 2's bytes differ from stage 1's for {name} under call-depth limit {call_depth}"
        );
    }
}

/// A wide `when` with more arms than the call-depth limit must compile in both
/// stages: arm parsing walks the arm list in a loop whose state travels in
/// parameters, rather than spending a call frame per arm.
#[test]
fn edge_post_135_wide_when_arms_do_not_exhaust_call_depth() {
    let call_depth = 64usize;
    let arm_count = call_depth + 1;
    let mut source = String::from("set x to 0\nwhen x matches 1 then\n    say 0\n");
    for i in 1..arm_count {
        source.push_str(&format!("matches {} then\n    say {}\n", i + 1, i));
    }
    source.push_str("otherwise\n    say -1\nend\n");

    let expected = stage1("wide_when", &source);
    let run = stage2_with_call_depth("wide_when", &source, call_depth);
    assert!(
        run.succeeded,
        "stage 2 failed on wide_when under call-depth limit {call_depth}:\n{}\nsource:\n{source}",
        run.stderr
    );
    assert_eq!(
        run.bytes, expected,
        "stage 2's bytes differ from stage 1's for wide_when under call-depth limit {call_depth}"
    );
}

/// Malformed post-135 syntax is refused by both stages rather than miscompiled.
#[test]
fn edge_post_135_malformed_repeat_and_when_are_refused() {
    let malformed = [
        ("repeat_without_until", "repeat\n    say 1\nend\n"),
        ("when_without_end", "when 1 matches 1 then\n    say 1\n"),
        (
            "when_duplicate_binding",
            "when 1 matches [a, a] then\n    say a\nend\n",
        ),
        (
            "when_duplicate_rest_binding",
            "when [1, 2] matches [a, ...a] then\n    say a\nend\n",
        ),
        ("when_missing_pattern_at_eof", "when 1 matches"),
    ];

    for (name, source) in malformed {
        assert!(
            redblue::compile_source(source).is_err(),
            "stage 1 accepted malformed {name}, so it is not a valid refusal test"
        );
        let run = stage2(name, source);
        assert!(
            !run.succeeded,
            "stage 2 accepted malformed {name}, which the frontend refuses"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 left a {} byte .rbc for malformed {name}",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains("Error"),
            "stage 2 refused malformed {name} without saying so:\n{}",
            run.stderr
        );
    }

    // A missing pattern at end of input is named identically by both stages.
    let eof_source = "when 1 matches";
    let stage1_message = redblue::compile_source(eof_source)
        .expect_err("stage 1 accepted a missing pattern at EOF")
        .to_string();
    let stage2_run = stage2("when_missing_pattern_at_eof_message", eof_source);
    assert!(
        stage1_message.contains("Expected a pattern but got Eof"),
        "stage 1 did not name the missing pattern at EOF as expected: {stage1_message}"
    );
    assert!(
        stage2_run.stderr.contains("Expected a pattern but got Eof"),
        "stage 2 did not name the missing pattern at EOF the way stage 1 does:\n{}",
        stage2_run.stderr
    );
}

/// Guarded `when` arms and a single-iteration `repeat ... until` stay identical.
#[test]
fn edge_post_135_guarded_when_arms_and_repeat_until_compile_identically() {
    assert_identical(
        "when_guard_arm_order",
        "set x to 5\nwhen x matches n if n > 10 then\n    say \"high\"\nmatches n if n >= 5 then\n    say n\notherwise\n    say \"low\"\nend\n",
    );
    assert_identical(
        "repeat_until_single_body",
        "set i to 0\nrepeat\n    set i to i + 1\nuntil i >= 1\nsay i\n",
    );
}

/// The remaining `when` pattern forms — a list rest binding, a negative number
/// literal and a `nothing` literal — compile to the same bytes in both stages.
#[test]
fn edge_post_135_when_pattern_forms_compile_identically() {
    assert_identical(
        "when_list_rest_pattern",
        "set xs to [1, 2, 3]\nwhen xs matches [1, ...tail] then\n    say tail\notherwise\n    say \"none\"\nend\n",
    );
    assert_identical(
        "when_negative_number_pattern",
        "set x to -1\nwhen x matches -1 then\n    say \"minus one\"\notherwise\n    say \"other\"\nend\n",
    );
    assert_identical(
        "when_nothing_literal_pattern",
        "set x to nothing\nwhen x matches nothing then\n    say \"empty\"\notherwise\n    say \"filled\"\nend\n",
    );
    assert_identical(
        "when_nested_when_arm",
        "when 1 matches 1 then\n    when 1 matches 1 then\n        say 1\n    end\nmatches 2 then\n    say 2\notherwise\n    say 3\nend\n",
    );
    assert_identical(
        "when_nested_list_pattern",
        "set xs to [[1, 2]]\nwhen xs matches [[1, 2]] then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
    );
    assert_identical(
        "when_nested_record_pattern",
        "set x to {a: {b: 1}}\nwhen x matches {a: {b: 1}} then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
    );
    assert_identical(
        "when_nested_mixed_pattern",
        "set x to [{a: [1]}, [2]]\nwhen x matches [{a: [one]}, [two]] then\n    say one\n    say two\notherwise\n    say \"miss\"\nend\n",
    );
}

/// Negative-zero number patterns keep the sign bit stage 1's unary negation
/// gives them. `0 - 0` in Redblue evaluates to positive zero, so the parser
/// must carry the negation explicitly for `-0` and `-0.0` in every pattern
/// position instead of losing it before constant encoding.
#[test]
fn edge_post_135_negative_zero_patterns_compile_identically() {
    assert_identical(
        "when_negative_zero_integer_pattern",
        "when 1 matches -0 then\n    say \"zero\"\notherwise\n    say \"other\"\nend\n",
    );
    assert_identical(
        "when_negative_zero_float_pattern",
        "when 1 matches -0.0 then\n    say \"zero\"\notherwise\n    say \"other\"\nend\n",
    );
    assert_identical(
        "when_negative_zero_nested_patterns",
        "set x to [0, -0.0, {a: -0}]\nwhen x matches [0, -0.0, {a: -0}] then\n    say \"zero\"\notherwise\n    say \"other\"\nend\n",
    );
}

/// Folded literal arithmetic that produces zero keeps its sign bit too:
/// `0 * (0 - 1)` folds to negative zero in stage 1, and the remainder and
/// quotient signs follow the operand signs the same way in stage 2.
#[test]
fn edge_post_135_negative_zero_folding_compiles_identically() {
    assert_identical(
        "negative_zero_folded_multiplication",
        "say 0 * (0 - 1)\nsay (0 - 1) * 0\n",
    );
    assert_identical(
        "negative_zero_folded_division_and_mod",
        "say 0 / (0 - 1)\nsay (0 - 4) mod 2\nsay 4 mod (0 - 2)\n",
    );
    assert_identical(
        "negative_zero_folded_addition_and_subtraction",
        "say (0 * (0 - 1)) + (0 * (0 - 1))\nsay (0 * (0 - 1)) - 0.0\nsay 0.0 - (0 * (0 - 1))\n",
    );
}

/// A `when` with no `otherwise` compiles in both stages, takes a matching arm
/// when one fits, and fails cleanly at runtime when every arm misses.
#[test]
fn edge_post_135_when_without_otherwise_matches_or_fails_identically() {
    let hit = "set x to 1\nwhen x matches 1 then\n    say \"one\"\nend\n";
    assert_identical("when_no_otherwise_hit", hit);
    let hit_path = scratch("when_no_otherwise_hit.rbc");
    let hit_run = vm(&[hit_path.to_str().expect("scratch path is UTF-8")]);
    assert!(
        hit_run.succeeded,
        "a matching `when` with no `otherwise` failed at runtime:\n{}",
        hit_run.stderr
    );
    assert_eq!(
        hit_run.stdout, "one\n",
        "a matching `when` with no `otherwise` printed the wrong output"
    );

    let miss = "set x to 2\nwhen x matches 1 then\n    say \"one\"\nend\n";
    assert_identical("when_no_otherwise_miss", miss);
    let stage1_path = scratch("when_no_otherwise_miss.stage1.rbc");
    fs::write(
        &stage1_path,
        redblue::compile_source(miss)
            .expect("stage 1 compiles the missing-otherwise program")
            .encode(),
    )
    .expect("write stage 1's missing-otherwise file");
    let stage2_path = scratch("when_no_otherwise_miss.rbc");
    for (engine, path) in [("stage 1", &stage1_path), ("stage 2", &stage2_path)] {
        let run = vm(&[path.to_str().expect("scratch path is UTF-8")]);
        assert!(
            !run.succeeded,
            "{engine} silently completed a `when` whose every arm missed and had no `otherwise`"
        );
        assert!(
            run.stderr
                .contains("when statement matched no pattern and has no otherwise"),
            "{engine} failed a missing-`otherwise` `when` with the wrong message:\n{}",
            run.stderr
        );
    }
}

/// Nested `when` statements spend the shared 64-level block budget: the
/// frontend reaches the boundary, and 65 is refused by both stages.
#[test]
fn edge_post_135_when_nesting_shares_the_block_budget() {
    let nested_when = |depth: usize| -> String {
        let mut source = String::new();
        for _ in 0..depth {
            source.push_str("when 1 matches 1 then\n");
        }
        source.push_str("    say 1\n");
        for _ in 0..depth {
            source.push_str("end\n");
        }
        source
    };

    let at_budget = nested_when(redblue::parser::MAX_BLOCK_DEPTH);
    assert!(
        redblue::compile_source(&at_budget).is_ok(),
        "stage 1 refused {} nested `when` statements, which are at the block budget",
        redblue::parser::MAX_BLOCK_DEPTH
    );
    assert_identical("when_nested_at_block_budget", &at_budget);

    let past = nested_when(redblue::parser::MAX_BLOCK_DEPTH + 1);
    let stage1_error = redblue::compile_source(&past).expect_err(
        "stage 1 accepted 65 nested `when` statements; it must refuse past the block budget",
    );
    assert!(
        stage1_error
            .to_string()
            .contains("Blocks nest more than 64 levels deep"),
        "stage 1 refused nested `when` statements for some reason other than the block budget: {stage1_error}"
    );
    let stage1_line = stage1_error
        .span()
        .expect("stage 1's block-budget error carries a span")
        .line;

    let run = stage2("when_nested_past_block_budget", &past);
    assert!(
        !run.succeeded,
        "stage 2 accepted {} nested `when` statements that stage 1 refuses",
        redblue::parser::MAX_BLOCK_DEPTH + 1
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 left a {} byte .rbc for nested `when` statements past the budget",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error") && run.stderr.contains("blocks nest more than 64 levels deep"),
        "stage 2 refused nested `when` statements without naming the block budget:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.contains(&format!(
            "bootstrap/compiler.rbl: {stage1_line}: blocks nest more than 64 levels deep"
        )),
        "stage 2 reported the block budget on a different line than stage 1 (line {stage1_line}):\n{}",
        run.stderr
    );
}

/// A nested list or record pattern spends the pattern depth budget one level
/// per list/record shape: 64 levels compile identically in both stages, and
/// 65 layers are refused by both with no `.rbc` written.
#[test]
fn edge_post_135_nested_pattern_depth_boundary_is_identical_and_refused() {
    let patterns = |depth: usize| -> Vec<(&'static str, String)> {
        vec![
            (
                "nested_list_pattern",
                format!("{}1{}", "[".repeat(depth), "]".repeat(depth)),
            ),
            (
                "nested_record_pattern",
                format!("{}1{}", "{a: ".repeat(depth), "}".repeat(depth)),
            ),
        ]
    };
    let source_with = |pattern: &str| {
        format!("set x to nothing\nwhen x matches {pattern} then\n    say 1\nend\n")
    };

    for (name, pattern) in patterns(redblue::parser::MAX_PATTERN_DEPTH) {
        let source = source_with(&pattern);
        let expected = stage1(&format!("{name}_at_budget"), &source);
        let run = stage2(&format!("{name}_at_budget"), &source);
        assert!(
            run.succeeded,
            "stage 2 failed on {name} at MAX_PATTERN_DEPTH:\n{}\nsource:\n{source}",
            run.stderr
        );
        assert_eq!(
            run.bytes, expected,
            "stage 2 differs from stage 1 on {name} at MAX_PATTERN_DEPTH"
        );
    }

    for (name, pattern) in patterns(redblue::parser::MAX_PATTERN_DEPTH + 1) {
        let source = source_with(&pattern);
        let stage1_error = redblue::compile_source(&source)
            .expect_err("stage 1 accepted a pattern past MAX_PATTERN_DEPTH; it must refuse it");
        assert!(
            stage1_error
                .to_string()
                .contains("pattern nests more than 64 levels deep"),
            "stage 1 refused {name} past the budget for some other reason: {stage1_error}"
        );
        let stage1_line = stage1_error
            .span()
            .expect("stage 1's pattern-depth error carries a span")
            .line;

        let run = stage2(&format!("{name}_past_budget"), &source);
        assert!(
            !run.succeeded,
            "stage 2 accepted {name} past MAX_PATTERN_DEPTH that stage 1 refuses"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 left a {} byte .rbc for {name} past the pattern budget",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains("Error")
                && run
                    .stderr
                    .contains("pattern nests more than 64 levels deep"),
            "stage 2 refused {name} without naming the pattern budget:\n{}",
            run.stderr
        );
        assert!(
            run.stderr.contains(&format!(
                "bootstrap/compiler.rbl: {stage1_line}: pattern nests more than 64 levels deep"
            )),
            "stage 2 reported {name}'s pattern budget on a different line than stage 1 (line {stage1_line}):\n{}",
            run.stderr
        );
    }
}

/// The nine words freed from `Lexer::KEYWORDS` (`tests/keyword_reservation_test.rs`)
/// are ordinary identifiers in stage 1, and stage 2's keyword table mirrors
/// that table so they stay identifiers there too.
#[test]
fn edge_post_135_freed_words_stay_identifiers_in_stage2() {
    let source = "set are to 1\n\
                  set ask to 2\n\
                  set async to 3\n\
                  set done to 4\n\
                  set new to 5\n\
                  set parallel to 6\n\
                  set that to 7\n\
                  set wait to 8\n\
                  set when to 9\n\
                  say are + ask + async + done + new + parallel + that + wait + when\n";
    assert_identical("freed_keywords_as_identifiers", source);
    let path = scratch("freed_keywords_as_identifiers.rbc");
    let run = vm(&[path.to_str().expect("scratch path is UTF-8")]);
    assert!(
        run.succeeded,
        "the freed-word program stage 2 produced did not run:\n{}",
        run.stderr
    );
    assert_eq!(
        run.stdout, "45\n",
        "the freed words did not act as ordinary bindings"
    );
}

/// Each freed word is exercised in the shape its old construct would have used
/// (`ask(...)`, `new Person()`, `wait ...`, `parallel`/`done`, and the plain
/// bindings for `are`/`that`/`when`). Stage 1 has no construct branch for any
/// of them: every fixture below is ordinary identifier/call syntax, and stage
/// 2 must compile each to the same bytes rather than resurrecting a keyword.
#[test]
fn edge_post_135_freed_words_in_former_construct_shapes_compile_identically() {
    let fixtures = [
        (
            "ask_construct_call",
            "to ask(prompt)\n    give back prompt\nend\nsay ask(\"n\")\n",
        ),
        (
            "new_construct_call",
            "to new(x)\n    give back x\nend\nto Person()\n    give back \"p\"\nend\nnew Person()\n",
        ),
        (
            "wait_construct_call",
            "to wait(x)\n    give back x\nend\nsay wait(1)\n",
        ),
        (
            "parallel_construct_statements",
            "set parallel to 1\nset wait to 2\nset done to 3\nparallel\nwait\ndone\n",
        ),
        (
            "async_construct_call",
            "to async(x)\n    give back x\nend\nsay async(1)\n",
        ),
        (
            "done_construct_loop",
            "set done to 0\nrepeat 2 times\n    set done to done + 1\nend\nsay done\n",
        ),
        (
            "are_construct_call",
            "to are(a, b)\n    give back a and b\nend\nsay are(yes, no)\n",
        ),
        (
            "that_construct_call",
            "to that(x)\n    give back x\nend\nsay that(1)\n",
        ),
        (
            "when_construct_contextual",
            "set when to 1\nsay when\nwhen 1 matches 1 then\n    say 2\nend\n",
        ),
    ];

    for (name, source) in fixtures {
        assert_identical(name, source);
    }
}

/// The compiler compiled by itself, executed by the bytecode VM, compiles
/// nested `when` list and record patterns to the same bytes as stage 1 and the
/// tree-walking stage 2. The VM's program-wide binding rules expose nested-parse
/// state clobbering that the tree-walker does not.
#[test]
fn self_compiled_compiler_compiles_nested_patterns_identically_on_the_bytecode_vm() {
    let fixtures = [
        (
            "nested_list_pattern_vm",
            "set xs to [[1, 2]]\nwhen xs matches [[1, 2]] then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
        ),
        (
            "nested_record_pattern_vm",
            "set x to {a: {b: 1}}\nwhen x matches {a: {b: 1}} then\n    say \"hit\"\notherwise\n    say \"miss\"\nend\n",
        ),
        (
            "nested_mixed_pattern_vm",
            "set x to [{a: [1]}, [2]]\nwhen x matches [{a: [one]}, [two]] then\n    say one\n    say two\notherwise\n    say \"miss\"\nend\n",
        ),
        (
            "nested_when_in_arm_vm",
            "set x to 2\nwhen x matches 2 then\n    when x matches 2 then\n        say \"inner\"\n    otherwise\n        say \"miss\"\n    end\nmatches 3 then\n    say \"outer three\"\notherwise\n    say \"outer miss\"\nend\n",
        ),
        (
            "nested_when_in_otherwise_vm",
            "set x to 4\nwhen x matches 1 then\n    say \"one\"\notherwise\n    when x matches 4 then\n        say \"four\"\n    end\nend\n",
        ),
    ];

    let self_runs = self_compilations();
    let self_compiled = &self_runs[0];
    assert!(
        self_compiled.succeeded,
        "the self-compiled compiler did not compile itself:\n{}",
        self_compiled.stderr
    );
    assert!(
        !self_compiled.bytes.is_empty(),
        "the self-compiled compiler wrote no bytecode file"
    );
    let self_compiled_path = scratch("self-compiled-nested.rbc");
    fs::write(&self_compiled_path, &self_compiled.bytes)
        .expect("write the self-compiled compiler's bytecode");

    for (name, source) in fixtures {
        assert!(
            redblue::compile_source(source).is_ok(),
            "stage 1 refuses {name}, so there are no bytes to compare:\n{source}"
        );
        let expected = stage1(name, source);

        let tree = stage2(name, source);
        assert!(
            tree.succeeded,
            "stage 2 (tree-walker) failed on {name}:\n{}\nsource:\n{source}",
            tree.stderr
        );
        assert_eq!(
            tree.bytes, expected,
            "stage 2 (tree-walker) differs from stage 1 on {name}:\nsource:\n{source}"
        );

        let input = scratch(&format!("selfnested-{name}.rb"));
        let output = scratch(&format!("selfnested-{name}.rbc"));
        fs::write(&input, source).expect("write nested pattern program");
        clear_output(&output);
        let run = Command::new(env!("CARGO_BIN_EXE_rb"))
            .arg("vm")
            .arg(&self_compiled_path)
            .arg(&input)
            .arg(&output)
            .output()
            .expect("the rb binary runs");
        let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
        assert!(
            run.status.success(),
            "the self-compiled compiler run on the VM failed on {name}:\n{stderr}\nsource:\n{source}"
        );
        assert_eq!(
            read_output(&output),
            expected,
            "the self-compiled compiler run on the VM differs from stage 1 on {name}:\nsource:\n{source}"
        );
    }
}

/// The ladder's own refusal check, called directly: two stage files that are
/// not one file must be rejected, never treated as a fixed point.
///
/// This pins the exact byte-identity contract `rb bootstrap` relies on, naming
/// both the differing-offset cases and the length-only mismatch that a naive
/// zip comparison misses.
#[test]
fn edge_bootstrap_verify_refuses_mismatched_stage2_bytes() {
    let cases: &[(&str, &[u8], &[u8], &str)] = &[
        ("different first byte", b"stage1", b"Xtages", "byte 0"),
        ("different last byte", b"stage1", b"stage2", "byte 5"),
        ("stage2 shorter", b"stage1x", b"stage1", "byte 6"),
        ("stage2 longer", b"stage1", b"stage1x", "byte 6"),
    ];
    for (why, stage1, stage2, offset) in cases {
        let error = redblue::bootstrap::verify(stage1, stage2)
            .expect_err("mismatched stage2 bytes must be refused");
        assert!(
            error.to_string().contains(offset),
            "{why}: refusal must name {offset}, got: {error}"
        );
    }
}

/// Malformed post-135 `when` pattern: an empty rest target is not a pattern,
/// and both the Rust frontend and the self-hosted compiler must refuse it
/// cleanly without leaving an output file behind.
#[test]
fn edge_post_135_when_empty_rest_pattern_is_refused() {
    let source = "when 1 matches [1, ...] then\n    say 1\nend\n";
    assert!(
        redblue::compile_source(source).is_err(),
        "stage 1 accepted an empty rest pattern"
    );
    let run = stage2("post135_empty_rest", source);
    assert!(!run.succeeded, "stage 2 accepted an empty rest pattern");
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote {} bytes for an empty rest pattern",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused without an error message:\n{}",
        run.stderr
    );
}

/// Malformed post-135 `repeat ... until`: a missing condition after `until`
/// must be rejected by both stages with no `.rbc` written.
#[test]
fn edge_post_135_repeat_until_missing_condition_is_refused() {
    let source = "repeat\n    say 1\nuntil\n";
    assert!(
        redblue::compile_source(source).is_err(),
        "stage 1 accepted repeat ... until with no condition"
    );
    let run = stage2("post135_repeat_no_condition", source);
    assert!(
        !run.succeeded,
        "stage 2 accepted repeat ... until with no condition"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote {} bytes for a missing until condition",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused without an error message:\n{}",
        run.stderr
    );
}

/// An empty text record-pattern key is valid syntax in both stages. Treating
/// an empty byte list as "no key yet" made the self-hosted compiler refuse
/// `{"": v}` even though stage 1 accepts it, so pin their byte identity.
#[test]
fn edge_post_135_when_empty_text_record_key_compiles_identically() {
    assert_identical(
        "when_empty_text_record_key",
        "when 1 matches {\"\": v} then\n    say v\nend\n",
    );
}

/// Scans one block for a jump whose target is itself an unconditional `JUMP`:
/// such a chain is a duplicate target the compiler should have threaded away.
fn assert_block_has_no_jump_to_jump_targets(block: &redblue::bytecode::Block, source_name: &str) {
    for (index, instruction) in block.code.iter().enumerate() {
        if matches!(
            instruction.opcode,
            redblue::Opcode::Jump | redblue::Opcode::JumpIfFalse
        ) {
            let target = instruction.arg as usize;
            if let Some(next) = block.code.get(target) {
                assert!(
                    !matches!(next.opcode, redblue::Opcode::Jump),
                    "{source_name}: block '{}' instruction {index} ({:?}) jumps to \\
                     instruction {target}, which is another JUMP to {}: a jump-to-jump \\
                     chain survived code generation",
                    block.name,
                    instruction.opcode,
                    next.arg
                );
            }
        }
    }
}

/// Collects `block` and every nested block into `out`, so a test can assert on
/// each compilation unit explicitly and prove none was skipped.
fn collect_block_tree<'a>(
    block: &'a redblue::bytecode::Block,
    out: &mut Vec<&'a redblue::bytecode::Block>,
) {
    out.push(block);
    for child in &block.blocks {
        collect_block_tree(child, out);
    }
}

/// Whether `block` contains an earlier and a later unconditional `JUMP` that
/// share one forward destination: the collapsed-chain shape jump threading
/// produces from a nested ladder.
fn block_has_shared_forward_target(block: &redblue::bytecode::Block) -> bool {
    block.code.iter().enumerate().any(|(at, jump)| {
        if jump.opcode != redblue::Opcode::Jump {
            return false;
        }
        let target = jump.arg as usize;
        if target <= at + 1 || target > block.code.len() {
            return false;
        }
        block.code[at + 1..target]
            .iter()
            .any(|later| later.opcode == redblue::Opcode::Jump && later.arg as usize == target)
    })
}

/// The nested-`else if` shape that used to leave a `JUMP` pointing at the
/// outer branch's trailing `JUMP`: an inner `if ... else ... end` is the last
/// statement of an outer branch that itself has an `else`. The fixture carries
/// the shape in `main`, a function, a module body and a `test` block so every
/// block-compilation path is covered.
const NESTED_ELSE_IF_LADDER: &str = "\
set a to 1
if a is 1 then
    if a is 2 then
        say \"one\"
    else
        say \"two\"
    end
else
    say \"three\"
end
to pick(x)
    if x is 1 then
        if x is 2 then
            say \"f1\"
        else
            say \"f2\"
        end
    else
        say \"f3\"
    end
end
say pick(1)
module Mod
    export pick
    if a is 1 then
        if a is 2 then
            say \"m1\"
        else
            say \"m2\"
        end
    else
        say \"m3\"
    end
    to pick(x)
        if x is 1 then
            if x is 2 then
                say \"mf1\"
            else
                say \"mf2\"
            end
        else
            say \"mf3\"
        end
    end
end
test \"nested jumps\"
    if a is 1 then
        if a is 2 then
            expect 1 to be 1
        else
            expect 2 to be 2
        end
    else
        expect 3 to be 3
    end
end
";

/// F-037-02: nested `else if` ladders must not emit `JUMP` instructions whose
/// target is another `JUMP`, and the Stage-1 and Stage-2 compilers must agree
/// on the threaded bytes.
#[test]
fn edge_nested_else_if_ladders_have_no_jump_to_jump_targets() {
    let expected = stage1("nested_else_if_ladder", NESTED_ELSE_IF_LADDER);
    let actual = stage2("nested_else_if_ladder", NESTED_ELSE_IF_LADDER);
    assert!(
        actual.succeeded,
        "stage 2 refused the nested else-if ladder:\n{}",
        actual.stderr
    );
    assert_eq!(
        actual.bytes, expected,
        "stage 2 and stage 1 disagree on the nested else-if ladder after jump threading"
    );

    let decoded =
        redblue::Chunk::decode(&actual.bytes).expect("the threaded nested ladder decodes");
    let mut blocks = Vec::new();
    collect_block_tree(&decoded.main, &mut blocks);
    for kind in [
        redblue::bytecode::BlockKind::Main,
        redblue::bytecode::BlockKind::Function,
        redblue::bytecode::BlockKind::Module,
        redblue::bytecode::BlockKind::Test,
    ] {
        assert!(
            blocks.iter().any(|block| block.kind == kind),
            "the nested ladder fixture must compile a {kind:?} block; found {:?}",
            blocks.iter().map(|block| block.kind).collect::<Vec<_>>()
        );
    }

    // Every block the fixture compiles — main, the function, the module body
    // and the test body — must be threaded independently: each has the
    // collapsed-chain shape that threading removes, and none retains a jump
    // whose target is another unconditional `JUMP`.
    for block in &blocks {
        assert!(
            block_has_shared_forward_target(block),
            "block '{}' ({:?}) has no earlier/later JUMP pair sharing a forward \
             destination, so the no-chain assertion would not exercise jump threading there",
            block.name,
            block.kind
        );
        assert_block_has_no_jump_to_jump_targets(block, "nested_else_if_ladder");
    }
}

/// F-037-02 failure channel: a malformed nested ladder is refused cleanly and
/// leaves no output file, just as before jump threading changed codegen.
#[test]
fn edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode() {
    let source = "\
if 1 is 1 then
    if 2 is 2 then
        say \"inner\"
    else
        say \"other\"
    end
else
    say \"outer\"
";
    assert!(
        redblue::compile_source(source).is_err(),
        "stage 1 accepted a nested else-if ladder with no outer end"
    );
    let run = stage2("malformed_nested_else_if", source);
    assert!(
        !run.succeeded,
        "stage 2 accepted a nested else-if ladder with no outer end"
    );
    assert!(
        run.bytes.is_empty(),
        "stage 2 wrote {} bytes for a malformed nested ladder",
        run.bytes.len()
    );
    assert!(
        run.stderr.contains("Error"),
        "stage 2 refused the malformed ladder without printing an error:\n{}",
        run.stderr
    );
}

/// F-074-01: long list literals must parse in a loop, not one call frame per
/// item, and must be quadratic-copy-free. The lowered call-depth limit makes a
/// recursive item parser fail immediately; the source is still large enough to
/// pin a real multi-item list.
#[test]
fn edge_a_long_list_literal_compiles_without_a_frame_per_element() {
    let call_depth = 64usize;
    let count = 128usize;
    let items = vec!["1"; count].join(", ");
    let source = format!("set xs to [{items}]\nsay length(xs)\n");

    let expected = stage1("long_list_literal", &source);
    let run = stage2_with_call_depth("long_list_literal", &source, call_depth);
    assert!(
        run.succeeded,
        "stage 2 failed on a {count}-item list literal under call-depth limit \
         {call_depth}:\n{}",
        run.stderr
    );
    assert_eq!(
        run.bytes, expected,
        "stage 2's bytes differ from stage 1's for a {count}-item list literal"
    );
}

/// F-074-01: wide record literals and object bodies use the same iterative
/// list-building path, so neither may consume one call frame per field or
/// member.
#[test]
fn edge_wide_records_and_objects_do_not_exhaust_call_depth() {
    let call_depth = 64usize;
    let count = 128usize;
    let fields: Vec<String> = (0..count).map(|i| format!("f{i}: 1")).collect();
    let record_source = format!("set r to {{{}}}\nsay r.f0\n", fields.join(", "));
    let mut object_source = String::from("object Wide\n");
    for i in 0..count {
        object_source.push_str(&format!("    has f{i} default 1\n"));
    }
    object_source.push_str("end\nsay Wide.f0\n");

    for (name, source) in [
        ("wide_record_literal", record_source),
        ("wide_object_body", object_source),
    ] {
        let expected = stage1(name, &source);
        let run = stage2_with_call_depth(name, &source, call_depth);
        assert!(
            run.succeeded,
            "stage 2 failed on {name} under call-depth limit {call_depth}:\n{}\nsource:\n{source}",
            run.stderr
        );
        assert_eq!(
            run.bytes, expected,
            "stage 2's bytes differ from stage 1's for {name} under call-depth limit {call_depth}"
        );
    }
}

/// F-074-01: a flat program of 10,000 statements compiles in bounded call
/// depth and remains byte-identical to stage 1. Every statement is a `skip`,
/// the smallest valid statement, so the test measures compiler loops rather
/// than expression or numeric-literal work. The decoded instruction count is a
/// deterministic proxy that every statement was compiled, without a wall-clock
/// assertion that depends on machine speed.
#[test]
fn edge_ten_thousand_flat_statements_compile_in_bounded_call_depth() {
    let call_depth = 64usize;
    let count = 10_000usize;
    let source = "skip\n".repeat(count);
    let actual = stage2_with_call_depth("ten_thousand_flat_statements", &source, call_depth);
    assert!(
        actual.succeeded,
        "stage 2 failed on {count} flat statements under call-depth limit {call_depth}:\n{}",
        actual.stderr
    );
    let expected = stage1("ten_thousand_flat_statements", &source);
    assert_eq!(
        actual.bytes, expected,
        "stage 2's bytes differ from stage 1's for {count} flat statements"
    );
    let decoded =
        redblue::Chunk::decode(&actual.bytes).expect("the threaded flat-statement program decodes");
    assert_eq!(
        decoded.main.code.len(),
        count * 2,
        "each of the {count} skip statements must emit one NOP and one SKIP"
    );
    assert!(
        decoded
            .main
            .code
            .iter()
            .enumerate()
            .all(|(position, instruction)| {
                let expected = if position % 2 == 0 {
                    redblue::Opcode::Nop
                } else {
                    redblue::Opcode::Skip
                };
                instruction.opcode == expected
            }),
        "the decoded flat program must be {count} NOP/SKIP pairs in source order"
    );
    assert_eq!(
        decoded
            .main
            .code
            .last()
            .expect("the program has instructions")
            .line,
        count as u32,
        "the last statement must be the {count}th source line"
    );
}

/// F-074-01: the import list is iterative, so a wide import list (including
/// aliases) must compile under call-depth limit 64 and match Stage 1 bytes.
#[test]
fn edge_wide_import_lists_compile_in_bounded_call_depth() {
    let call_depth = 64usize;
    let count = 96usize;
    let modules: Vec<String> = (0..count)
        .map(|i| {
            if i % 3 == 0 {
                format!("Module{i} as Alias{i}")
            } else {
                format!("Module{i}")
            }
        })
        .collect();
    let source = format!("import {}\nsay 1\n", modules.join(", "));
    let expected = stage1("phase284_wide_import_lists", &source);
    let run = stage2_with_call_depth("phase284_wide_import_lists", &source, call_depth);
    assert!(
        run.succeeded,
        "stage 2 failed on {count} imports under call-depth limit {call_depth}:\n{}",
        run.stderr
    );
    assert_eq!(
        run.bytes, expected,
        "stage 2's bytes differ from stage 1's for a {count}-item import list"
    );
}

/// F-074-01: callable parameter lists and call argument lists parse in loops,
/// so both sides of a wide call compile under call-depth limit 64 and agree
/// with Stage 1 byte-for-byte.
#[test]
fn edge_wide_call_arguments_and_parameters_compile_in_bounded_call_depth() {
    let call_depth = 64usize;
    let count = 96usize;
    let params: Vec<String> = (0..count).map(|i| format!("p{i}")).collect();
    let args: Vec<String> = (0..count).map(|i| i.to_string()).collect();
    let source = format!(
        "to wide({})\n    give back p0\nend\nsay wide({})\n",
        params.join(", "),
        args.join(", ")
    );
    let expected = stage1("phase284_wide_call_args", &source);
    let run = stage2_with_call_depth("phase284_wide_call_args", &source, call_depth);
    assert!(
        run.succeeded,
        "stage 2 failed on {count} parameters/arguments under call-depth limit \
         {call_depth}:\n{}",
        run.stderr
    );
    assert_eq!(
        run.bytes, expected,
        "stage 2's bytes differ from stage 1's for {count} parameters and arguments"
    );
}

/// F-074-01: list and record patterns parse their elements/fields in loops, so
/// wide patterns must compile under call-depth limit 64 and match Stage 1.
#[test]
fn edge_wide_list_and_record_patterns_compile_in_bounded_call_depth() {
    let call_depth = 64usize;
    let count = 96usize;
    let list_bindings: Vec<String> = (0..count).map(|i| format!("a{i}")).collect();
    let record_fields: Vec<String> = (0..count).map(|i| format!("f{i}: b{i}")).collect();
    let list_source = format!(
        "set xs to []\nwhen xs matches [{}] then\n    say 1\nend\n",
        list_bindings.join(", ")
    );
    let record_source = format!(
        "set record to {{}}\nwhen record matches {{{}}} then\n    say 1\nend\n",
        record_fields.join(", ")
    );
    for (name, source) in [
        ("phase284_wide_list_pattern", list_source),
        ("phase284_wide_record_pattern", record_source),
    ] {
        let expected = stage1(name, &source);
        let run = stage2_with_call_depth(name, &source, call_depth);
        assert!(
            run.succeeded,
            "stage 2 failed on {name} under call-depth limit {call_depth}:\n{}\nsource:\n{source}",
            run.stderr
        );
        assert_eq!(
            run.bytes, expected,
            "stage 2's bytes differ from stage 1's for {name} under call-depth limit {call_depth}"
        );
    }
}

/// F-074-01 failure channel: malformed import, call argument, callable
/// parameter, and list/record pattern tails must be refused cleanly by both
/// stages without writing an output file.
#[test]
fn edge_malformed_parser_loop_tails_are_refused_by_both_stages() {
    let cases = [
        ("import_trailing_comma", "import A, B,\nsay 1\n"),
        ("import_missing_alias", "import A as\nsay 1\n"),
        (
            "call_missing_rparen",
            "to f(a, b)\n    give back a\nend\nsay f(1, 2\n",
        ),
        (
            "callable_missing_rparen",
            "to f(a, b\n    give back a\nend\n",
        ),
        (
            "callable_missing_comma",
            "to f(a b)\n    give back a\nend\n",
        ),
        (
            "list_pattern_missing_comma",
            "set xs to [1, 2]\nwhen xs matches [1 2] then\n    say 1\nend\n",
        ),
        (
            "list_pattern_missing_bracket",
            "set xs to [1]\nwhen xs matches [1, 2 then\n    say 1\nend\n",
        ),
        (
            "record_pattern_missing_comma",
            "set record to {a: 1, b: 2}\nwhen record matches {a: 1 b: 2} then\n    say 1\nend\n",
        ),
        (
            "record_pattern_missing_colon",
            "set record to {a: 1}\nwhen record matches {a 1} then\n    say 1\nend\n",
        ),
    ];
    for (label, source) in cases {
        assert!(
            redblue::compile_source(source).is_err(),
            "stage 1 accepted malformed {label}:\n{source}"
        );
        let name = format!("phase284_malformed_{label}");
        let run = stage2(&name, source);
        assert!(
            !run.succeeded,
            "stage 2 accepted malformed {label}:\n{source}"
        );
        assert!(
            run.bytes.is_empty(),
            "stage 2 wrote {} bytes for malformed {label}",
            run.bytes.len()
        );
        assert!(
            run.stderr.contains("Error"),
            "stage 2 refused malformed {label} without printing an error:\n{}",
            run.stderr
        );
    }
}

/// Phase 284: the Stage-2 `thread_jumps` mirror's cyclic-chain and
/// out-of-range restore branches are unreachable from any valid source (code
/// generation emits only forward, in-range targets). This drives the actual
/// Stage-2 function through a probe fragment with hand-built decoded
/// instruction lists and compares every output field against the Rust
/// `thread_jumps`, covering the same cyclic/out-of-range shapes as
/// `edge_thread_jumps_restores_original_target_on_cyclic_chain`.
#[test]
fn edge_stage2_thread_jumps_mirror_matches_rust_on_cycles_and_out_of_range_targets() {
    use redblue::bytecode::{thread_jumps_for_test, Instruction, Opcode};

    let path = scratch("thread_jumps_selftest.rbl");
    let source = compiler_probe_source(
        "thread_jumps_selftest()",
        "bootstrap/thread_jumps_selftest.rbl",
    );
    fs::write(&path, source).expect("write the compiler and thread_jumps probe");
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("the rb binary runs");
    assert!(
        output.status.success(),
        "the thread_jumps probe failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual = String::from_utf8_lossy(&output.stdout).into_owned();

    let instruction = |opcode: Opcode, arg: u32, aux: u32, line: u32, column: u32| Instruction {
        opcode,
        arg,
        aux,
        line,
        column,
    };
    let cases: Vec<(&str, Vec<Instruction>)> = vec![
        (
            "forward_chain",
            vec![
                instruction(Opcode::JumpIfFalse, 1, 7, 11, 3),
                instruction(Opcode::Jump, 2, 8, 12, 4),
                instruction(Opcode::Jump, 3, 9, 13, 5),
                instruction(Opcode::Nop, 0, 0, 14, 6),
            ],
        ),
        (
            "self_and_out_of_range",
            vec![
                instruction(Opcode::Jump, 0, 0, 1, 1),
                instruction(Opcode::JumpIfFalse, 99, 0, 2, 2),
                instruction(Opcode::Jump, 99, 0, 3, 3),
                instruction(Opcode::Nop, 0, 0, 4, 4),
            ],
        ),
        (
            "out_of_range_tail",
            vec![
                instruction(Opcode::JumpIfFalse, 1, 0, 1, 1),
                instruction(Opcode::Jump, 99, 0, 2, 2),
            ],
        ),
        (
            "backward_edge",
            vec![
                instruction(Opcode::Jump, 3, 0, 1, 1),
                instruction(Opcode::Jump, 0, 0, 2, 2),
                instruction(Opcode::Nop, 0, 0, 3, 3),
                instruction(Opcode::Nop, 0, 0, 4, 4),
            ],
        ),
        (
            "cyclic_chain",
            vec![
                instruction(Opcode::Jump, 1, 0, 1, 1),
                instruction(Opcode::Jump, 2, 0, 2, 2),
                instruction(Opcode::Jump, 0, 0, 3, 3),
            ],
        ),
        (
            "unrelated_back_edge",
            vec![
                instruction(Opcode::Nop, 0, 0, 1, 1),
                instruction(Opcode::Nop, 0, 0, 2, 2),
                instruction(Opcode::JumpIfFalse, 3, 0, 3, 3),
                instruction(Opcode::Jump, 4, 0, 4, 4),
                instruction(Opcode::Jump, 1, 0, 5, 5),
            ],
        ),
        (
            "end_of_block_sentinel",
            vec![
                instruction(Opcode::JumpIfFalse, 1, 0, 1, 1),
                instruction(Opcode::Jump, 2, 0, 2, 2),
            ],
        ),
    ];

    let mut expected = String::new();
    for (name, mut code) in cases {
        expected.push_str(name);
        expected.push('\n');
        thread_jumps_for_test(&mut code);
        for instruction in &code {
            expected.push_str(&format!(
                "{} {} {} {} {}\n",
                instruction.opcode.to_byte(),
                instruction.arg,
                instruction.aux,
                instruction.line,
                instruction.column
            ));
        }
    }

    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "the Stage-2 thread_jumps mirror must match the Rust thread_jumps on hand-built cyclic and out-of-range blocks"
    );
}
