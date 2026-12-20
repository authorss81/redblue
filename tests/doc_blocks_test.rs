//! Every ```redblue block in the five documents that define Redblue is
//! extracted, classified and — where it is a program — executed.
//!
//! The finding this pins: the five documents carried **117** code blocks
//! (`SPEC.md` 84, `docs/GRAMMAR.md` 9, `PHILOSOPHY.md` 9, `HANDOUT.md` 8,
//! `README.md` 7) and **no test ran any of them**. Every existing reference to
//! documentation was a hand-quoted single example:
//! `tests/for_range_test.rs:2` cites `SPEC.md:380-391` and
//! `tests/formatter_test.rs:2008` cites `SPEC.md:383`. A block that nobody
//! executes rots in silence, which is exactly how `items at 0` sat in
//! SPEC.md as dead syntax until phase-080 found it.
//!
//! So the harness is the deliverable, not a number. Two data files in this
//! directory hold the classification, matched by `doc:line`:
//!
//! - `doc_blocks_runs.txt` — executed, and it exits 0.
//! - `doc_blocks_fragments.txt` — not executed, with the reason written down.
//! - `doc_blocks_known_fail.txt` — executed, exited non-zero, and the exact
//!   first line of stderr is recorded.
//!
//! **A RUNS block has to compile as well as run.** `rb run` reads the
//! tree-walking engine and nothing else, so before `compile_block` existed a
//! block could be listed here as working documentation while `rb compile`
//! refused it outright — and `SPEC.md:647`, the program the specification uses
//! to introduce function values, sat in that file for a whole phase with
//! `rb compile` stopping on it with "`to (x) ... end` as an expression is not
//! compiled yet". Every gate was green and the headline example still could
//! not be compiled. RUNS now means `rb run` exits 0 **and** `rb compile`
//! exits 0; the compiler lowers a function literal now, and
//! `tests/function_literal_test.rs` is where that is pinned.
//!
//! All three lists are checked in, and a block in none of them fails the suite, so
//! none of the lists can rot: adding a block to a document without classifying
//! it fails here, and so does deleting one — the extracted count is pinned, and
//! the entry would point at a block that is no longer there.
//!
//! Listing the *working* blocks is what makes the suite worth running. If a
//! block in `doc_blocks_runs.txt` stops exiting 0, the run test fails and it
//! has to be re-classified, rather than drifting silently into "not one of the
//! ones we run".
//!
//! **No network.** Two blocks make live HTTP requests to a host that does not
//! exist; they are classified `network` in the fragment file with that reason
//! written beside them. They are the only two, and a reader must not read the
//! fragment bucket as "runs".
//!
//! **Sandbox.** Each run gets its own empty working directory, so a block that
//! writes `output.txt` writes it there and not in the repository. The program
//! file itself is written *into the project root*, because
//! `redblue::root_of` resolves `import <name>` against the directory holding
//! the program — a block that imports `MathUtils` has to see `modules/`. The
//! scratch files are named `*.tmp`, which `.gitignore` already covers.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The five documents that define the language, and the only ones this suite
/// reads. The order is fixed so a failure message reads the same every run.
const DOCS: &[&str] = &[
    "SPEC.md",
    "README.md",
    "PHILOSOPHY.md",
    "HANDOUT.md",
    "docs/GRAMMAR.md",
];

/// The number of ```redblue blocks the audit measured across [`DOCS`].
///
/// This is a floor, not a measurement. The harness measures the real count and
/// reports it; this number exists so that *deleting* an example from a document
/// fails the suite. Without it, the cheapest way to make this test green would
/// be to delete the blocks it cannot run, which is the rot this file exists to
/// prevent.
const MINIMUM_BLOCKS: usize = 117;

/// One fenced `redblue` block, with the position a reader would jump to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Block {
    doc: String,
    /// 1-based line of the opening fence.
    line: usize,
    body: String,
    /// False when the document ends before the closing fence.
    closed: bool,
}

impl Block {
    /// The `doc:line` key both data files are matched on.
    fn key(&self) -> String {
        format!("{}:{}", self.doc, self.line)
    }

    /// The program text handed to `rb`.
    fn source(&self) -> String {
        format!("{}\n", self.body)
    }
}

/// Extracts every ```redblue block from `text`, in document order.
///
/// A fence opens a block when the first whitespace-delimited word after the
/// backticks is `redblue`, so ```redblue and ```redblue title="…" both open one
/// and ```text, ```bash and a bare ``` do not. A fence inside the block closes
/// it whatever its info string is, because Markdown allows no other spelling and
/// an unterminated block must not swallow the rest of the document.
///
/// A block with no closing fence is still returned, with [`Block::closed`]
/// false: dropping it would let a document acquire an unterminated block and
/// have the count fall silently, which is the same failure this file exists to
/// catch, one level down.
fn extract_blocks(text: &str) -> Vec<Block> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let trimmed = lines[index].trim();
        if !is_redblue_fence(trimmed) {
            index += 1;
            continue;
        }
        let open = index;
        let mut cursor = index + 1;
        while cursor < lines.len() && !is_fence(lines[cursor].trim()) {
            cursor += 1;
        }
        let closed = cursor < lines.len();
        blocks.push(Block {
            doc: String::new(),
            line: open + 1,
            body: lines[open + 1..cursor].join("\n"),
            closed,
        });
        index = if closed { cursor + 1 } else { cursor };
    }

    blocks
}

/// Whether a trimmed line opens a `redblue` block.
fn is_redblue_fence(trimmed: &str) -> bool {
    fence_info(trimmed) == Some("redblue")
}

/// Whether a trimmed line is a fence at all, opening or closing.
fn is_fence(trimmed: &str) -> bool {
    trimmed.starts_with("```")
}

/// The info string of a fence: everything after the backticks, or `None` when
/// the line is not a fence at all. A closing fence carries no info string,
/// which is why the first word is what [`is_redblue_fence`] compares.
fn fence_info(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("```")?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    Some(rest.split_whitespace().next().unwrap_or(rest))
}

/// Reads `doc` under `root`, or `Err` naming the file when it is not there.
///
/// `Result`, not a panic and not an empty vector: a document that has been
/// renamed or deleted must be a failure a reader can act on, and a suite that
/// reports "0 blocks found" for a missing document is indistinguishable from a
/// suite that ran clean.
fn read_doc(root: &Path, doc: &str) -> Result<String, String> {
    fs::read_to_string(root.join(doc)).map_err(|error| format!("{doc}: {error}"))
}

/// Every block in every document in [`DOCS`], keyed by `doc:line`.
fn all_blocks(root: &Path) -> BTreeMap<String, Block> {
    let mut found = BTreeMap::new();
    for doc in DOCS {
        let text = read_doc(root, doc).unwrap_or_else(|error| panic!("{error}"));
        for mut block in extract_blocks(&text) {
            block.doc = (*doc).to_string();
            let key = block.key();
            assert!(
                found.insert(key.clone(), block).is_none(),
                "{key} was extracted twice; two blocks share one opening line"
            );
        }
    }
    found
}

/// One row of a data file: a `doc:line` key and the text written after it.
#[derive(Clone, Debug)]
struct Row {
    key: String,
    value: String,
    file: &'static str,
    line: usize,
}

/// Parses a data file. `#` comments and blank lines are ignored; every other
/// line must carry a key, and a key may be followed by a tab and a value. The
/// RUNS file has no second column, so a value is optional here and its absence
/// is checked where it is required — a fragment with no reason, a known
/// failure with no recorded message.
fn read_rows(path: &Path, file: &'static str) -> Vec<Row> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key, value) = match trimmed.split_once('\t') {
            Some((key, value)) => (key, value),
            None => (trimmed, ""),
        };
        let key = key.trim();
        assert!(
            !key.is_empty(),
            "{file}:{number} has an empty key: `{trimmed}`"
        );
        rows.push(Row {
            key: key.to_string(),
            value: value.trim().to_string(),
            file,
            line: number,
        });
    }
    rows
}

/// The root of the checkout: the directory holding `Cargo.toml`.
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// An empty working directory for `tag`, unique to the test that asked.
///
/// Each run gets its own: `cargo test` runs tests in parallel, and one test's
/// block writing `output.txt` would otherwise be another's.
fn scratch(tag: &str) -> PathBuf {
    let dir = root().join("target/tmp/docblocks").join(tag);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
    dir
}

/// What `rb compile` produced for one block.
#[derive(Clone, Debug)]
struct Compiled {
    compiled: bool,
    first_error_line: String,
}

/// Compiles `block` with `rb compile`, the same way [`run_block`] runs it, and
/// reports whether a `.rbc` was written at all.
///
/// `rb run` only ever reads the tree-walking engine, so a block in the RUNS
/// bucket could be listed as working documentation while `rb compile` refused
/// it outright — and that is not a hypothetical: `SPEC.md:647`, the program the
/// specification uses to introduce function values, was in this file for a
/// whole phase while `rb compile` stopped on it with `` `to (x) ... end` as an
/// expression is not compiled yet ``, a limitation no other check in the suite
/// could see. The classification said "runs", so every gate was green and the
/// specification's headline example still could not be compiled.
///
/// So a RUNS block has to be *both* runnable and compilable, and this is the
/// half that was missing. It checks that the compile succeeds and nothing more:
/// whether the compiled program then *answers* the same thing is what
/// `tests/differential_test.rs` is for, and a block can legitimately differ
/// there for reasons recorded in `phases/` rather than in a bucket here.
fn compile_block(tag: &str, key: &str, block: &Block) -> Compiled {
    let file = root().join(format!("docblocks-{tag}.tmp"));
    fs::write(&file, block.source()).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let dir = scratch(tag);

    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("compile")
        .arg(&file)
        .arg("-o")
        .arg(dir.join(format!("{tag}.rbc")))
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("rb compile {key}: {error}"));

    let _ = fs::remove_file(&file);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Compiled {
        compiled: output.status.success(),
        first_error_line: stderr
            .lines()
            .find(|line| line.trim_start().starts_with("Error"))
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

/// What running one block produced.
#[derive(Clone, Debug)]
struct Outcome {
    exit_ok: bool,
    first_error_line: String,
}

/// Writes `block` to a program file in the project root and runs it with `rb`,
/// from the scratch directory.
///
/// The program goes in the project root because `redblue::root_of` resolves
/// `import MathUtils` against the directory holding the program, and
/// `SPEC.md:780` imports it. The working directory is the scratch directory so
/// the side effects of a block land there. Stdin is closed, not inherited, so
/// `SPEC.md:1080`'s `input(...)` reads end-of-file instead of waiting on a
/// terminal nobody is sitting at.
fn run_block(tag: &str, key: &str, block: &Block) -> Outcome {
    let file = root().join(format!("docblocks-{tag}.tmp"));
    fs::write(&file, block.source()).unwrap_or_else(|error| panic!("{}: {error}", file.display()));

    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&file)
        .current_dir(scratch(tag))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("rb run {key}: {error}"));

    let _ = fs::remove_file(&file);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Outcome {
        exit_ok: output.status.success(),
        first_error_line: stderr
            .lines()
            .find(|line| line.trim_start().starts_with("Error"))
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

/// What a checked KNOWN-FAIL row is: the block exited non-zero and printed
/// exactly the recorded first line. A unit struct rather than a bare `()` so a
/// caller can assert *that* it checked, instead of calling and hoping.
#[derive(Debug, PartialEq, Eq)]
struct Recorded;

/// Checks a KNOWN-FAIL row against the stderr the block produced today.
///
/// A free function so the mutation test can hand it a deliberately wrong
/// recording and assert the check has teeth, rather than only ever being shown
/// an entry that happens to be right.
fn normalize_os_error_line(line: &str) -> String {
    line.replace(
        "The system cannot find the file specified. (os error 2)",
        "No such file or directory (os error 2)",
    )
}

fn check_known_fail(key: &str, recorded: &str, outcome: &Outcome) -> Recorded {
    assert!(
        !outcome.exit_ok,
        "{key} is recorded as KNOWN-FAIL but it ran to completion.\n\
         Either the documentation promise was fixed, or the entry belongs in \
         the fragment file with a reason; it does not belong in this file any \
         more."
    );
    let printed = normalize_os_error_line(&outcome.first_error_line);
    assert_eq!(
        printed, recorded,
        "{key} is recorded as failing with a different first line of stderr.\n\
         recorded: {recorded}\n\
         printed:  {}\n\
         The failure moved, changed its wording, or stopped happening. \
         Re-read the block and re-record what it does today.",
        outcome.first_error_line
    );
    Recorded
}

/// The suite as a whole: the blocks, the two tables, and the report the phase
/// is measured by. One struct so the four tests below read the same fixture
/// and cannot disagree about it.
struct Audit {
    blocks: BTreeMap<String, Block>,
    runs: Vec<Row>,
    fragments: Vec<Row>,
    known_fail: Vec<Row>,
}

impl Audit {
    fn load() -> Audit {
        let dir = root().join("tests");
        Audit {
            blocks: all_blocks(&root()),
            runs: read_rows(&dir.join("doc_blocks_runs.txt"), "doc_blocks_runs.txt"),
            fragments: read_rows(
                &dir.join("doc_blocks_fragments.txt"),
                "doc_blocks_fragments.txt",
            ),
            known_fail: read_rows(
                &dir.join("doc_blocks_known_fail.txt"),
                "doc_blocks_known_fail.txt",
            ),
        }
    }

    /// The keys in `rows`, rejecting a duplicate. Two rows for one block is a
    /// block in two buckets, which is the one classification error the test
    /// cannot otherwise see: the union still contains it.
    fn keys(&self, rows: &[Row]) -> Vec<String> {
        let mut seen = BTreeMap::new();
        for row in rows {
            assert!(
                seen.insert(row.key.clone(), row.line).is_none(),
                "{}:{} lists {} twice: it is in two buckets at once",
                row.file,
                row.line,
                row.key
            );
        }
        seen.into_keys().collect()
    }

    /// The rows of the two files that carry a value, which are the two whose
    /// value the suite checks.
    fn valued_rows(&self) -> Vec<&Row> {
        self.fragments
            .iter()
            .chain(self.known_fail.iter())
            .collect()
    }

    /// The bucket of one block, by key. `None` when the block is in none of
    /// the three files — which the classification test treats as a failure, so
    /// the run below can treat it as a bucket name rather than an error.
    fn bucket_of<'a>(&'a self, key: &str) -> Option<(&'static str, Option<&'a Row>)> {
        for (name, rows) in [
            ("RUNS", &self.runs),
            ("FRAGMENT", &self.fragments),
            ("KNOWN-FAIL", &self.known_fail),
        ] {
            if let Some(row) = rows.iter().find(|row| row.key == key) {
                return Some((name, Some(row)));
            }
        }
        None
    }
}

/// A human-readable list, one entry per line, for a failure message.
fn list(keys: &[String]) -> String {
    keys.iter()
        .map(|key| format!("  {key}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a FRAGMENT reason names an actual non-program property.
///
/// The reason beside a fragment is not decoration: it is the claim that the
/// block is not a program. This recognises the properties the bucket defines —
/// an unbound name, a placeholder body, an elided `end`, illustrative
/// pseudo-code, a catalogue of spellings — so a whole program cannot be parked
/// here under arbitrary prose. `network` is handled by the caller: those blocks
/// are programs, deliberately not executed.
fn fragment_reason_names_non_program(reason: &str) -> bool {
    const MARKERS: &[&str] = &[
        "unbound",
        "bound nowhere",
        "not bound",
        "not in this one",
        "placeholder",
        "elided",
        "no `end`",
        "not a program",
        "not redblue",
        "illustrative",
        "pseudo",
        "catalogue",
        "not a form",
        "not forms",
        "not redblue spellings",
        "not redblue forms",
        "not redblue syntax",
        "only valid inside a loop",
        "not implemented",
        "not in scope",
        "declared elsewhere",
        "never creates",
    ];
    let reason = reason.to_ascii_lowercase();
    MARKERS.iter().any(|marker| reason.contains(marker))
}

/// Whether a fragment body carries no executable statement: every non-blank
/// line is a comment.
///
/// A placeholder such as `// ...` or `// statements` is a comment, so a body
/// that is nothing but a placeholder is not a program. A placeholder line
/// beside executable statements does not make those statements disappear, so
/// this deliberately asks about the whole body rather than any one line.
fn body_is_only_comments(body: &str) -> bool {
    body.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with("//")
    })
}

/// The KNOWN-FAIL rows whose recorded first stderr line is the missing-`then`
/// parser error.
///
/// A free function over a row slice so the teeth test can hand it a mixed list
/// containing a known offender and a known innocent, and assert it returns the
/// offender and only the offender.
fn missing_then_offenders(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.value.contains("Expected 'then'"))
        .map(|row| format!("{}:{} {}", row.file, row.line, row.key))
        .collect()
}

// ---------------------------------------------------------------------------

/// The measured count is at least the audited floor, every block is in exactly
/// one bucket, and no real document has an unterminated fence.
#[test]
fn every_documentation_block_is_classified_exactly_once() {
    let audit = Audit::load();
    let measured = audit.blocks.len();

    assert!(
        measured >= MINIMUM_BLOCKS,
        "the five documents now hold {measured} ```redblue blocks, below the \
         {MINIMUM_BLOCKS} this suite was written against.\n\
         A block was deleted, or its fence was re-tagged, and the suite no \
         longer covers what it used to. If the deletion was deliberate, say so \
         here; do not lower the number to make this pass."
    );

    for block in audit.blocks.values() {
        assert!(
            block.closed,
            "{}:{} opens a ```redblue fence that is never closed.\n\
             The extractor stopped reading at end of input, so every block \
             after this one in that document is not covered.",
            block.doc, block.line
        );
    }

    let runs = audit.keys(&audit.runs);
    let fragments = audit.keys(&audit.fragments);
    let known_fail = audit.keys(&audit.known_fail);
    let all: Vec<String> = audit.blocks.keys().cloned().collect();

    // A block in two buckets is one classification error the union cannot see,
    // so it is looked for across all three lists rather than pairwise.
    let in_two: Vec<String> = all
        .iter()
        .filter(|key| {
            [
                (&runs, "RUNS"),
                (&fragments, "FRAGMENT"),
                (&known_fail, "KNOWN-FAIL"),
            ]
            .iter()
            .filter(|(keys, _)| keys.contains(key))
            .count()
                > 1
        })
        .cloned()
        .collect();
    assert!(
        in_two.is_empty(),
        "these blocks are in more than one bucket:\n{}\n\
         A block is either executed or it is not; the lists have to say which.",
        list(&in_two)
    );

    let dangling: Vec<String> = runs
        .iter()
        .chain(fragments.iter())
        .chain(known_fail.iter())
        .filter(|key| !audit.blocks.contains_key(*key))
        .cloned()
        .collect();
    assert!(
        dangling.is_empty(),
        "these entries point at a block that is not in any document:\n{}\n\
         A document was edited and a block moved, or one was deleted. The entry \
         has to move with the block it describes.",
        list(&dangling)
    );

    let unclassified: Vec<String> = all
        .iter()
        .filter(|key| audit.bucket_of(key).is_none())
        .cloned()
        .collect();
    assert!(
        unclassified.is_empty(),
        "these ```redblue blocks are in no bucket at all:\n{}\n\
         A new example was added to a document, or an existing one stopped \
         running. Classify it: RUNS if it exits 0, KNOWN-FAIL with the first \
         line of stderr it prints, or FRAGMENT with the reason it is not a \
         program.",
        list(&unclassified)
    );

    for row in audit.valued_rows() {
        assert!(
            !row.value.is_empty(),
            "{}:{} gives {} no value: a fragment with no reason and a known \
             failure with no recorded stderr are the two entries this suite \
             cannot check",
            row.file,
            row.line,
            row.key
        );
    }
}

/// A FRAGMENT is not a program, and this checks that claim rather than trusting
/// the prose beside it.
///
/// The reason has to name a real non-program property, and — the root cause of a
/// whole program being parked here — a block with executable statements has to be
/// refused by `rb compile`. A program that compiles is a program, even when it
/// then fails at runtime on a file it never creates, so it belongs in RUNS or
/// KNOWN-FAIL. The only exception is a body that is *entirely* comments or a
/// placeholder (`// ...`), which compiles because it is a comment but is not the
/// program the surrounding prose promises. A placeholder line beside real
/// statements is not an exception: the statements are still executable.
#[test]
fn edge_a_fragment_is_not_a_self_contained_program() {
    let audit = Audit::load();
    let mut checked = 0usize;
    let mut only_comments = 0usize;

    for row in &audit.fragments {
        // `network` is the other kind of fragment: a program deliberately not
        // run because AGENTS.md forbids a test that depends on the network.
        if row.value.starts_with("network") {
            continue;
        }
        assert!(
            fragment_reason_names_non_program(&row.value),
            "{}:{} gives {} a reason that names no non-program property:\n  {}\n\
             A fragment must say why it is not a program — an unbound name, a \
             placeholder body, an elided `end`, or illustrative pseudo-code. \
             Without that, a whole program can be parked here under arbitrary \
             prose.",
            row.file,
            row.line,
            row.key,
            row.value
        );

        let block = audit
            .blocks
            .get(&row.key)
            .unwrap_or_else(|| panic!("{} lists {}, which is not a block", row.file, row.key));
        let outcome = compile_block("fragment", &row.key, block);
        checked += 1;

        if body_is_only_comments(&block.body) {
            only_comments += 1;
            continue;
        }

        assert!(
            !outcome.compiled,
            "{}:{} ({}) is classified FRAGMENT, but `rb compile` accepts it as a \
             whole program.\n\
             reason: {}\n\
             body:\n{}\n\
             A block with executable statements that compiles is a program: move \
             it to RUNS if it runs, or to KNOWN-FAIL with the first line of stderr \
             it prints. Only a body that is entirely comments or placeholders may \
             stay here.",
            row.file, row.line, row.key, row.value, block.body
        );
    }

    assert!(
        checked > 0,
        "no non-network fragment was compile-checked, so this test asserts nothing"
    );
    assert!(
        only_comments < checked,
        "every non-network fragment is only comments, so the compile check \
         asserts nothing"
    );
}

/// The bucket a block is in: run it, and assert it did what the bucket says.
#[test]
fn running_every_block_agrees_with_the_bucket_it_is_in() {
    let audit = Audit::load();
    let mut ran = 0usize;
    let mut known = 0usize;
    let mut notes = String::new();

    for (key, block) in &audit.blocks {
        // The classification test rejects a block in no bucket; this one is
        // about what a bucket means, so a missing entry is reported as such.
        let (bucket, row) = audit
            .bucket_of(key)
            .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));

        match bucket {
            "RUNS" => {
                let outcome = run_block("agrees", key, block);
                assert!(
                    outcome.exit_ok,
                    "{key} is classified RUNS and did not run.\n\
                     first error line: {}\n\
                     body:\n{}",
                    outcome.first_error_line, block.body
                );
                let compiled = compile_block("agrees-compile", key, block);
                assert!(
                    compiled.compiled,
                    "{key} is classified RUNS and `rb compile` refused it.\n\
                     first error line: {}\n\
                     body:\n{}\n\
                     A RUNS block is a program `rb` runs *and* compiles. Either \
                     the compiler cannot lower this program yet — in which case \
                     that is the gap to fix and not this list to edit — or it \
                     belongs in the fragment file with the reason it is not a \
                     program.",
                    compiled.first_error_line, block.body
                );
                ran += 1;
            }
            // FRAGMENT: the suite does not execute it. The reason is checked
            // for existence in the classification test; executing a fragment
            // is exactly what the bucket says does not happen.
            "FRAGMENT" => {}
            "KNOWN-FAIL" => {
                let recorded = row.expect("a KNOWN-FAIL row").value.clone();
                let outcome = run_block("agrees", key, block);
                assert_eq!(
                    check_known_fail(key, &recorded, &outcome),
                    Recorded,
                    "{key}: a row whose recording is right must be accepted, \
                     or the mutation test below proves nothing"
                );
                known += 1;
                let _ = writeln!(notes, "  {key}  {}", outcome.first_error_line);
            }
            other => panic!("{key} is in an unknown bucket, {other}"),
        }
    }

    assert!(
        ran > 0 && known > 0,
        "the audit ran {ran} blocks and checked {known} known failures; one of \
         those numbers is zero, so half the suite asserts nothing.\n{notes}"
    );
}

/// The KNOWN-FAIL check rejects a recording that is not what the block prints.
///
/// This is the failure channel: `check_known_fail` is handed every recorded
/// entry with its message deliberately changed, and each one must be refused.
/// Without this, `check_known_fail` is only ever shown entries that happen to
/// be right, and a check that compares two equal strings cannot be shown to
/// compare two different ones.
#[test]
fn edge_a_known_fail_recording_that_is_wrong_is_rejected() {
    let audit = Audit::load();
    assert!(
        !audit.known_fail.is_empty(),
        "no KNOWN-FAIL entry exists, so there is no recorded failure to check"
    );

    for row in &audit.known_fail {
        let block = audit
            .blocks
            .get(&row.key)
            .unwrap_or_else(|| panic!("{} lists {}, which is not a block", row.file, row.key));
        let outcome = run_block("wrong-recording", &row.key, block);
        assert!(
            !outcome.exit_ok,
            "{} records {} as failing and it ran to completion",
            row.file, row.key
        );

        // The recording as written must pass, or nothing below means anything.
        assert_eq!(
            check_known_fail(&row.key, &row.value, &outcome),
            Recorded,
            "{}:{} does not record what {} does today",
            row.file,
            row.line,
            row.key
        );

        // Four wrong recordings, each a different way of being wrong.
        let mutated = [
            ("Error: A different failure entirely", "a different failure"),
            ("", "an empty recording"),
            (
                &format!("{} ", outcome.first_error_line),
                "a trailing space",
            ),
            (
                "Error: this is not what Redblue prints at all",
                "a plausible invented message",
            ),
        ];
        for (recording, what) in mutated {
            if recording == outcome.first_error_line {
                continue;
            }
            let verdict =
                std::panic::catch_unwind(|| check_known_fail(&row.key, recording, &outcome));
            assert!(
                verdict.is_err(),
                "{}: recording {} as {what} was accepted; the recorded first \
                 line of stderr is not being compared",
                row.key,
                recording
            );
        }

        // And a recording of success must be refused too, since the block did
        // not exit 0.
        let claimed_ok = Outcome {
            exit_ok: true,
            first_error_line: row.value.clone(),
        };
        let verdict =
            std::panic::catch_unwind(|| check_known_fail(&row.key, &row.value, &claimed_ok));
        assert!(
            verdict.is_err(),
            "{}: a block that failed was accepted as having exited 0",
            row.key
        );
    }
}

/// An unterminated block is extracted, with `closed` false, rather than
/// swallowing the rest of the document or disappearing.
#[test]
fn edge_a_block_with_no_closing_fence_is_still_extracted() {
    // Two blocks, both closed: the extractor moves past a closing fence and
    // finds the next one, rather than treating the first close as an opening.
    let text = concat!(
        "```redblue\n",
        "say \"first\"\n",
        "```\n",
        "\n",
        "some prose between the blocks\n",
        "\n",
        "```redblue\n",
        "say \"second\"\n",
        "```\n",
    );
    let blocks = extract_blocks(text);
    assert_eq!(blocks.len(), 2, "both fences open a block: {blocks:?}");
    assert_eq!(blocks[0].line, 1);
    assert_eq!(blocks[0].body, "say \"first\"");
    assert_eq!(blocks[1].line, 7, "the second block opens on line 7");
    assert_eq!(blocks[1].body, "say \"second\"");
    assert!(blocks.iter().all(|block| block.closed));

    // The unterminated case: the document ends before the closing fence. The
    // block is returned with `closed` false rather than dropped — dropping it
    // would let a document acquire an unterminated block and have the count
    // fall silently, which is the failure this file exists to catch.
    let cut = "before\n```redblue\nsay \"never closed\"\n";
    let blocks = extract_blocks(cut);
    assert_eq!(
        blocks.len(),
        1,
        "the unterminated block is returned, not dropped: {blocks:?}"
    );
    assert_eq!(blocks[0].line, 2);
    assert!(!blocks[0].closed, "and it is marked unterminated");
    assert_eq!(blocks[0].body, "say \"never closed\"");
    assert_eq!(blocks[0].source(), "say \"never closed\"\n");

    // An unterminated *first* block does not stop the extractor reaching a
    // later closed one, because a fence closes whatever opened it.
    let recovered = concat!(
        "```redblue\n",
        "say \"swallows the next fence as its own close\"\n",
        "```\n",
        "```redblue\n",
        "say \"second\"\n",
        "```\n",
    );
    let blocks = extract_blocks(recovered);
    assert_eq!(blocks.len(), 2);
    assert!(blocks.iter().all(|block| block.closed));
    assert_eq!(blocks[1].body, "say \"second\"");

    // No fence at all is no block, not an empty block.
    assert!(extract_blocks("just prose\nwith lines\n").is_empty());
    assert!(extract_blocks("").is_empty());
}

/// An empty block is a block: it is extracted, and it is neither a fence nor
/// skipped for having nothing in it.
#[test]
fn edge_an_empty_block_is_extracted() {
    let blocks = extract_blocks("```redblue\n```\n");
    assert_eq!(blocks.len(), 1, "an empty body is still a block");
    assert_eq!(blocks[0].body, "");
    assert!(blocks[0].closed);
    assert_eq!(blocks[0].source(), "\n");
    assert_eq!(
        blocks[0].key(),
        ":1",
        "an unfiled block has no document yet"
    );

    // A fence with only blank lines inside it is the same case, and the real
    // documents have no such block — so if one appears it is classified rather
    // than skipped.
    let blocks = extract_blocks("```redblue\n\n\n```\n");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].body, "\n");
}

/// A fence that is not tagged `redblue` is not documentation Redblue code, and
/// is left alone — as is a bare fence.
#[test]
fn edge_a_fence_that_is_not_tagged_redblue_is_ignored() {
    let text = concat!(
        "```\n",                         // 1  bare: not tagged
        "say \"bare fence\"\n",          // 2
        "```\n",                         // 3
        "```text\n",                     // 4
        "say \"prose, not code\"\n",     // 5
        "```\n",                         // 6
        "```bash\n",                     // 7
        "rb run hello.rb\n",             // 8
        "```\n",                         // 9
        "```ruby\n",                     // 10
        "puts \"hi\"\n",                 // 11
        "```\n",                         // 12
        "```redblue\n",                  // 13
        "say \"the one that counts\"\n", // 14
        "```\n",                         // 15
    );
    let blocks = extract_blocks(text);
    assert_eq!(
        blocks.len(),
        1,
        "only the ```redblue block is documentation; got {blocks:?}"
    );
    assert_eq!(blocks[0].body, "say \"the one that counts\"");
    assert_eq!(blocks[0].line, 13);

    // An info string with a suffix still tags the block redblue — Markdown
    // convention — while a different first word does not, and a tag that merely
    // contains "redblue" is not the tag.
    let blocks = extract_blocks("```redblue title=\"Set the name\"\nset n to 1\n```\n");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].body, "set n to 1");
    for ignored in ["```notredblue", "```Redblue", "```rust", "```red"] {
        assert!(
            extract_blocks(&format!("{ignored}\nset n to 1\n```\n")).is_empty(),
            "{ignored} must not open a documentation block"
        );
    }

    // CommonMark strips whitespace around the info string, so a fence written
    // ``` redblue is the same fence. The real documents do not write it that
    // way; the rule is pinned so that a future reader of `fence_info` does not
    // have to guess which of the two it is implementing.
    let blocks = extract_blocks("``` redblue \nset n to 1\n```\n");
    assert_eq!(blocks.len(), 1, "a spaced tag is still the tag");
    assert_eq!(blocks[0].body, "set n to 1");
    // An indented fence is still a fence: the documents indent their blocks
    // inside list items, and those are blocks too.
    let blocks = extract_blocks("  ```redblue\n  set n to 1\n  ```\n");
    assert_eq!(blocks.len(), 1, "an indented fence is a fence");
    assert_eq!(blocks[0].body, "  set n to 1");
}

/// A document that is not there is an error naming the document, not a panic
/// and not an empty list.
#[test]
fn edge_a_document_that_does_not_exist_is_an_error_rather_than_a_panic() {
    let error = read_doc(&root(), "docs/NOT_A_DOCUMENT.md")
        .expect_err("a missing document must not read as an empty one");
    assert!(
        error.starts_with("docs/NOT_A_DOCUMENT.md: "),
        "the error must name the document it could not read, got: {error}"
    );

    // And the same call on a real one succeeds, so the error above is about the
    // file and not about the signature.
    let text = read_doc(&root(), "SPEC.md").expect("SPEC.md is in the checkout");
    assert!(
        text.contains("```redblue"),
        "SPEC.md carries redblue blocks"
    );
}

// ---------------------------------------------------------------------------
// Phase 122: `then` on `if`/`unless`, and the `when` marker.
// ---------------------------------------------------------------------------

/// No documentation block may be recorded as a known failure whose first line
/// is `Expected 'then'`. That error is the one this phase removed from every
/// example; if a block goes back to omitting `then`, it belongs in neither the
/// RUNS nor the KNOWN-FAIL bucket until the example is fixed, and this test
/// names the offender instead of letting the docs quietly drift from the
/// parser again.
#[test]
fn edge_no_documentation_block_is_recorded_as_failing_on_missing_then() {
    let audit = Audit::load();
    let offenders = missing_then_offenders(&audit.known_fail);

    assert!(
        offenders.is_empty(),
        "these documentation blocks are still recorded as failing on a missing \
         `then`:\n{}\n\
         Every `if` and `unless` header in a document must carry `then`, or the \
         block must be a fragment whose reason names a different construct.",
        list(&offenders)
    );

    // The check has teeth: a mixed list holding one offending row and one
    // innocent row must return exactly the offender. Chaining the synthetic row
    // onto the real list would be a tautology — it would "find" the value the
    // synthetic row was constructed with — so the helper is handed a list of
    // rows and its answer is compared.
    let synthetic = Row {
        file: "synthetic.txt",
        line: 1,
        key: "SPEC.md:1".to_string(),
        value: "Error: ParserError: Expected 'then' but got 'say'".to_string(),
    };
    let innocent = Row {
        file: "synthetic.txt",
        line: 2,
        key: "SPEC.md:2".to_string(),
        value: "Error: ParserError: Expected field name".to_string(),
    };
    let mixed = [innocent, synthetic];
    let found = missing_then_offenders(&mixed);
    assert_eq!(
        found,
        vec!["synthetic.txt:1 SPEC.md:1".to_string()],
        "the matcher must return the offending key and only it, got: {found:?}"
    );
}

/// A source with no `then` must still be rejected, with the parser error the
/// documents now describe. This is the failure channel for the phase: if the
/// parser ever accepts a bare `if` condition, the sentence added to SPEC.md
/// would be false and this test would say so.
#[test]
fn edge_missing_then_is_a_parser_error_not_silently_accepted() {
    let result = redblue::run_source("if 1 > 0\n    say \"positive\"\nend\n");
    assert!(
        result.is_err(),
        "a bare `if 1 > 0` must not run; the parser requires `then`"
    );
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("Expected 'then'"),
        "the failure must be the missing-`then` parser error, got: {error}"
    );

    // `then` is required on `unless` too, and SPEC.md says so. The parser
    // already enforces it; this is the parallel failure channel that keeps the
    // sentence from becoming false if `unless` ever drifts from `if`.
    let result = redblue::run_source("unless 1 is nothing\n    say \"one\"\nend\n");
    assert!(
        result.is_err(),
        "a bare `unless 1 is nothing` must not run; the parser requires `then`"
    );
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("Expected 'then'"),
        "the `unless` failure must be the missing-`then` parser error, got: {error}"
    );
}

/// SPEC.md says `then` may sit on the line after the condition, so that claim
/// has to be pinned to the parser rather than only to the prose. If the parser
/// stops skipping the newline before `then`, the sentence becomes false and this
/// test fails.
#[test]
fn edge_then_on_the_following_line_is_accepted() {
    let value = redblue::run_source_value("if 1 > 0\nthen\n    say \"x\"\nend\n")
        .expect("`then` on the line after an `if` condition must be accepted");
    assert_eq!(
        value,
        redblue::Value::Nothing(),
        "the split-header `if` must run to completion, got: {value:?}"
    );

    let value = redblue::run_source_value("unless 1 is nothing\nthen\n    say \"x\"\nend\n")
        .expect("`then` on the line after an `unless` condition must be accepted");
    assert_eq!(
        value,
        redblue::Value::Nothing(),
        "the split-header `unless` must run to completion, got: {value:?}"
    );
}

/// SPEC.md must say in prose that `then` is required, so a reader who meets the
/// examples knows the word is not optional decoration.
#[test]
fn spec_states_that_then_is_required_after_if_and_unless() {
    let spec = read_doc(&root(), "SPEC.md").expect("SPEC.md is in the checkout");
    assert!(
        spec.contains("`then` is required after the condition on both the `if` and the `unless`"),
        "SPEC.md must state that `then` is required after `if` and after `unless`"
    );
    let spec_words = spec.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        spec_words.contains("after an `else if` condition as well"),
        "SPEC.md must say that `then` is required after `else if` too, not only \
         after `if` and `unless`"
    );
    assert!(
        spec_words.contains("on the following line"),
        "SPEC.md must not claim `then` has to share the header line: the parser \
         also accepts it on the following line, and the prose has to say so"
    );
}

/// The `when` section documents the implemented pattern-matching statement.
#[test]
fn spec_when_section_documents_the_implemented_form() {
    let spec = read_doc(&root(), "SPEC.md").expect("SPEC.md is in the checkout");
    let start = spec
        .find("### When (Pattern Matching)")
        .expect("SPEC.md still has a When section");
    let rest = &spec[start..];
    let end = rest[3..]
        .find("\n### ")
        .map_or(rest.len(), |offset| offset + 3);
    let section = &rest[..end];

    assert!(
        !section.contains("Not implemented"),
        "the implemented When section must not carry a `Not implemented` marker"
    );
    assert!(
        section.contains("matches") && section.contains("otherwise"),
        "the When section must document `matches` arms and the `otherwise` fallback"
    );
    assert!(
        section.contains("ordinary identifier"),
        "the section must say `when` remains an ordinary identifier outside the statement"
    );
}

/// `when` is an ordinary identifier, not a keyword, and the old `case` form
/// that the language never implemented is still a parser error.
///
/// The implemented `when ... matches` form runs on the same pipeline, so the
/// statement is recognised by position without taking the name `when` away
/// from ordinary programs.
#[test]
fn edge_when_is_an_ordinary_identifier_and_the_old_form_does_not_parse() {
    redblue::run_source("set when to 41\nsay when + 1\n")
        .expect("`when` must remain usable as an ordinary identifier");

    redblue::run_source(
        "when 2 matches 1 then\n    say \"one\"\nmatches 2 then\n    say \"two\"\notherwise\n    say \"other\"\nend\n",
    )
    .expect("the implemented `when ... matches` form must run");

    let form = redblue::run_source(
        "when value\n    case 1 then say \"one\"\n    case 2 then say \"two\"\n    else say \"other\"\nend\n",
    );
    let error = form.expect_err("the never-implemented `case` form must still be rejected");
    assert!(
        matches!(error, redblue::Error::Parser(..)),
        "the old `case` form must be a parser error, got: {error:?}"
    );
}

/// The `when` block SPEC.md shows is a complete program and runs on both the
/// tree-walking interpreter and the bytecode compiler.
#[test]
fn spec_when_block_is_a_run_and_compiles() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "SPEC.md"
                && block
                    .body
                    .trim_start()
                    .starts_with("set value to 2\nwhen value matches 1")
        })
        .expect("SPEC.md still shows the implemented `when` example");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "RUNS",
        "{key} is a complete program, so it must be RUNS, not {bucket}"
    );

    let outcome = run_block("spec-when", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );
    let compiled = compile_block("spec-when", key, block);
    assert!(
        compiled.compiled,
        "{key} is classified RUNS and `rb compile` refused it: {}",
        compiled.first_error_line
    );
}

/// The grammar document is the source of truth for `then`, and documents the
/// implemented `when ... matches ... then ... otherwise ... end` production.
///
/// The finding cites `docs/GRAMMAR.md` for both rules. Checking the productions
/// rather than only the examples keeps the defining document from drifting away
/// from the parser the examples are edited to match.
#[test]
fn edge_grammar_productions_require_then_and_document_when_matches() {
    let grammar = read_doc(&root(), "docs/GRAMMAR.md").expect("docs/GRAMMAR.md is in the checkout");

    let if_start = grammar
        .find("if_statement     = 'if'")
        .expect("GRAMMAR still defines if_statement");
    let if_tail = &grammar[if_start..];
    let if_end = if_tail
        .find("// `else if`")
        .expect("the if production is still followed by its else-if note");
    assert!(
        if_tail[..if_end].contains("'then'"),
        "the if_statement production must require 'then'"
    );

    let unless_start = grammar
        .find("unless_statement = 'unless'")
        .expect("GRAMMAR still defines unless_statement");
    let unless_tail = &grammar[unless_start..];
    let unless_end = unless_tail
        .find("\n\n")
        .expect("the unless production ends a paragraph");
    assert!(
        unless_tail[..unless_end].contains("'then'"),
        "the unless_statement production must require 'then'"
    );

    let when_start = grammar
        .find("when_statement    = 'when'")
        .expect("GRAMMAR still defines when_statement");
    let when_end = grammar[when_start..]
        .find("\n\n")
        .expect("the when production ends a paragraph")
        + when_start;
    let when_rhs = &grammar[when_start..when_end];
    assert!(
        when_rhs.contains("'matches'")
            && when_rhs.contains("'then'")
            && when_rhs.contains("'otherwise'"),
        "the when_statement production must document matches, then and otherwise:\n{when_rhs}"
    );
    let context = grammar[..when_start]
        .trim_end()
        .rsplit("\n\n")
        .next()
        .unwrap_or("");
    assert!(
        !context.to_lowercase().contains("not implemented"),
        "the when_statement production must no longer carry a NOT IMPLEMENTED note:\n{context}"
    );
}

/// Every `if`, `else if`, and `unless` header in the normative documents
/// carries `then`.
///
/// The phase removed the four missing-`then` entries from the KNOWN-FAIL list by
/// editing the examples. This test scans the documents themselves, so a new
/// example that omits `then` is caught even if it happens to sit in a block
/// that is not currently executed. It covers `SPEC.md`, `HANDOUT.md`,
/// `docs/GRAMMAR.md` and `README.md`, the four documents whose examples teach
/// the conditional syntax. `PHILOSOPHY.md` is deliberately excluded because it
/// also shows code
/// that is not Redblue on purpose — the Rust comparison at `:17` and the
/// `object` / `this purchase count` pseudo-code in the `:198` block — so
/// scanning it would flag prose the language never claims to parse. Its Redblue
/// conditional examples already carry `then`. It counts the headers it checked,
/// so an extraction bug that finds none cannot make it pass vacuously.
#[test]
fn edge_every_conditional_header_in_documents_carries_then() {
    const DOCS_WITH_EXAMPLES: &[&str] = &["SPEC.md", "HANDOUT.md", "docs/GRAMMAR.md", "README.md"];
    let audit = Audit::load();
    let mut headers = 0usize;
    let mut offenders = Vec::new();

    for (key, block) in &audit.blocks {
        if !DOCS_WITH_EXAMPLES.contains(&block.doc.as_str()) {
            continue;
        }
        for line in block.body.lines() {
            let trimmed = line.trim();
            let is_conditional_header = trimmed.starts_with("if ")
                || trimmed.starts_with("else if ")
                || trimmed.starts_with("unless ");
            if !is_conditional_header {
                continue;
            }
            headers += 1;
            if !trimmed.split_whitespace().any(|word| word == "then") {
                offenders.push(format!("{key}: {trimmed}"));
            }
        }
    }

    assert!(
        headers > 0,
        "no `if`, `else if`, or `unless` header was found in the normative \
         documents, so this test asserts nothing"
    );
    assert!(
        offenders.is_empty(),
        "these headers omit `then`:\n{}\n\
         `then` is required after `if`, `else if`, and `unless`; the examples \
         must show it.",
        list(&offenders)
    );
}

/// The HANDOUT file example writes the input it reads, so it is a whole,
/// self-contained program and must stay RUNS.
///
/// The write is load-bearing: removing it from the same program must bring the
/// missing-file failure back, so the example cannot quietly stop providing its
/// own input. This is also the failure channel for the block that used to be
/// excused on the missing `then`.
#[test]
fn edge_handout_files_example_is_self_contained_and_its_write_is_load_bearing() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "HANDOUT.md" && block.body.contains(r#"files.read("data.txt")"#)
        })
        .expect("the HANDOUT file example is still in the document");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "RUNS",
        "{key} creates the file it reads, so it is a runnable program"
    );

    let outcome = run_block("edge-handout-files", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );
    let compiled = compile_block("edge-handout-files", key, block);
    assert!(
        compiled.compiled,
        "{key} is classified RUNS and `rb compile` refused it: {}",
        compiled.first_error_line
    );

    let without_write = block
        .body
        .replace("files.write(\"data.txt\", \"Hello!\")\n", "");
    assert_ne!(
        without_write, block.body,
        "the example must still contain the write that creates `data.txt`"
    );
    let result = redblue::run_source(&without_write);
    assert!(
        result.is_err(),
        "removing the write that creates `data.txt` must not run"
    );
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("IoError") && error.contains("data.txt"),
        "the failure must be the missing-file error, got: {error}"
    );
}

/// The `zip`/`tar` example is a self-contained program: it writes the archives
/// it reads, so it must be classified RUNS and must both run and compile.
#[test]
fn edge_spec_zip_and_tar_block_is_runs() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "SPEC.md" && block.body.contains(r#"zip.write("records.zip""#)
        })
        .expect("the zip and tar example is still in SPEC.md");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "RUNS",
        "{key} creates every file it reads, so it is a runnable program"
    );

    let outcome = run_block("edge-zip-tar", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );
    let compiled = compile_block("edge-zip-tar", key, block);
    assert!(
        compiled.compiled,
        "{key} is classified RUNS and `rb compile` refused it: {}",
        compiled.first_error_line
    );
}

/// `then` is required on an `else if` header too, not only on the opening `if`.
///
/// The phase's prose says `then` is required on every conditional header, so an
/// `else if` that omits it must be the same clean parser error rather than an
/// accepted program. The matching form that carries `then` must still run, so
/// the test is about the missing word and not about `else if` being rejected.
#[test]
fn edge_then_is_required_after_else_if() {
    let missing =
        redblue::run_source("if 1 > 2 then\n    say \"a\"\nelse if 1 > 0\n    say \"b\"\nend\n");
    assert!(
        missing.is_err(),
        "an `else if` header without `then` must not run"
    );
    let error = missing.unwrap_err().to_string();
    assert!(
        error.contains("Expected 'then'"),
        "the `else if` failure must be the missing-`then` parser error, got: {error}"
    );

    redblue::run_source("if 1 > 2 then\n    say \"a\"\nelse if 1 > 0 then\n    say \"b\"\nend\n")
        .expect("the same form with `then` must run");
}

/// The `to max(a, b)` block is one of the examples this phase moved out of the
/// missing-`then` bucket. It must stay RUNS and must both run and compile; if it
/// drifts back to a bare `if a > b`, the parser error would come back with it.
#[test]
fn edge_spec_function_return_example_is_runs() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "SPEC.md"
                && block.body.contains("to max(a, b)")
                && block.body.contains("if a > b then")
        })
        .expect("the function return example is still in SPEC.md");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "RUNS",
        "{key} carries `then`, so it is a runnable program"
    );

    let outcome = run_block("edge-spec-function-return", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );
    let compiled = compile_block("edge-spec-function-return", key, block);
    assert!(
        compiled.compiled,
        "{key} is classified RUNS and `rb compile` refused it: {}",
        compiled.first_error_line
    );
}

/// The `might fail` block is the other SPEC.md example this phase moved out of
/// the missing-`then` bucket. It reads a file the document never creates, but
/// `might fail` discards that failure, so it is a runnable program.
#[test]
fn edge_spec_might_fail_example_is_runs() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "SPEC.md" && block.body.contains(r#"might fail files.read("config.rb")"#)
        })
        .expect("the `might fail` example is still in SPEC.md");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "RUNS",
        "{key} discards the missing-file failure, so it is a runnable program"
    );

    let outcome = run_block("edge-spec-might-fail", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );
    let compiled = compile_block("edge-spec-might-fail", key, block);
    assert!(
        compiled.compiled,
        "{key} is classified RUNS and `rb compile` refused it: {}",
        compiled.first_error_line
    );
}

/// The HANDOUT conditional example is the fourth block this phase unblocked. It
/// must stay RUNS, and the `then` in it must be load-bearing: deleting that one
/// word from the very same program must reproduce the parser error, so the
/// example cannot silently lose it again.
#[test]
fn edge_handout_conditional_example_is_runs_and_its_then_is_load_bearing() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "HANDOUT.md" && block.body.contains(r#"if name is "World" then"#)
        })
        .expect("the HANDOUT conditional example is still in the document");

    let (bucket, _) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(bucket, "RUNS", "{key} carries `then`, so it is runnable");

    let outcome = run_block("edge-handout-conditional", key, block);
    assert!(
        outcome.exit_ok,
        "{key} is classified RUNS and did not run: {}",
        outcome.first_error_line
    );

    let without_then = block
        .body
        .replace(r#"if name is "World" then"#, r#"if name is "World""#);
    assert_ne!(
        without_then, block.body,
        "the example must still contain the `then` this test removes"
    );
    let result = redblue::run_source(&without_then);
    assert!(
        result.is_err(),
        "removing `then` from the HANDOUT example must not run"
    );
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("Expected 'then'"),
        "the failure must be the missing-`then` parser error, got: {error}"
    );
}

/// The bare `break` example is a whole program that fails for a documented
/// reason, so it belongs in KNOWN-FAIL rather than being excused as a fragment.
///
/// This is the failure channel for that moved block: a bare `break` must be a
/// clean `RuntimeError`, not a panic and not silent success.
#[test]
fn edge_spec_break_example_is_a_known_failure() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| block.doc == "SPEC.md" && block.body.trim() == "break")
        .expect("the bare `break` example is still in SPEC.md");

    let (bucket, row) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "KNOWN-FAIL",
        "{key} is a whole program that fails, so it belongs in KNOWN-FAIL, not {bucket}"
    );

    let outcome = run_block("edge-spec-break", key, block);
    assert!(
        !outcome.exit_ok,
        "{key} is recorded as failing and it ran to completion"
    );
    assert!(
        outcome
            .first_error_line
            .contains("'break' is only valid inside a loop"),
        "{key} must fail on the loop-control rule, got: {}",
        outcome.first_error_line
    );
    assert_eq!(
        row.expect("a KNOWN-FAIL row").value,
        normalize_os_error_line(&outcome.first_error_line),
        "{key} records a different first line of stderr than it prints"
    );

    let direct = redblue::run_source("break\n");
    assert!(
        direct.is_err(),
        "a bare `break` outside a loop must not run to completion"
    );
    assert!(
        direct
            .unwrap_err()
            .to_string()
            .contains("only valid inside a loop"),
        "a bare `break` must be the documented loop-control error"
    );
}

/// The `files and path` example reads `data.rb`, which the document never
/// creates, so it is a whole program that fails with `IoError`. It moved out of
/// the fragment bucket for that reason and must not drift back.
#[test]
fn edge_spec_files_example_is_a_known_failure_on_the_missing_input() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| {
            block.doc == "SPEC.md"
                && block.body.contains(r#"files.read("data.rb")"#)
                && block
                    .body
                    .contains(r#"files.rename("copy.rb", "moved.rb")"#)
        })
        .expect("the files and path example is still in SPEC.md");

    let (bucket, row) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "KNOWN-FAIL",
        "{key} reads a file the document never creates, so it belongs in \
         KNOWN-FAIL, not {bucket}"
    );

    let outcome = run_block("edge-spec-files", key, block);
    assert!(
        !outcome.exit_ok,
        "{key} is recorded as failing and it ran to completion"
    );
    assert!(
        outcome.first_error_line.contains("IoError")
            && outcome.first_error_line.contains("data.rb"),
        "{key} must fail on the missing `data.rb`, got: {}",
        outcome.first_error_line
    );
    assert_eq!(
        row.expect("a KNOWN-FAIL row").value,
        normalize_os_error_line(&outcome.first_error_line),
        "{key} records a different first line of stderr than it prints"
    );
}

/// The `unless` example is not a program: `is_valid` is bound nowhere in the
/// block, so it stays a FRAGMENT whose reason names the unbound name, even
/// after the phase added its required `then`.
#[test]
fn edge_spec_unless_example_is_a_fragment_with_unbound_name() {
    let audit = Audit::load();
    let (key, block) = audit
        .blocks
        .iter()
        .find(|(_, block)| block.doc == "SPEC.md" && block.body.contains("unless is_valid then"))
        .expect("the unless example is still in SPEC.md");

    let (bucket, row) = audit
        .bucket_of(key)
        .unwrap_or_else(|| panic!("{key} is in no bucket; classify it"));
    assert_eq!(
        bucket, "FRAGMENT",
        "{key} has an unbound name, so it belongs in FRAGMENT, not {bucket}"
    );

    let reason = row.expect("a FRAGMENT row").value.to_ascii_lowercase();
    assert!(
        reason.contains("is_valid"),
        "{key} must name the unbound `is_valid`, got: {reason}"
    );
    assert!(
        reason.contains("bound nowhere") || reason.contains("unbound"),
        "{key} must say the name is unbound, got: {reason}"
    );

    let compiled = compile_block("edge-spec-unless", key, block);
    assert!(
        !compiled.compiled,
        "{key} is classified FRAGMENT but `rb compile` accepts it: {}",
        compiled.first_error_line
    );
}

/// The four keys the finding named must no longer be recorded as failing on a
/// missing `then`. They may point at a different block after the documents were
/// edited, so the check is on the recorded error, not on the bare key: a legacy
/// key that has since moved is allowed to be a known failure for a different
/// reason, but it may never carry the parser error this phase removed.
#[test]
fn edge_legacy_missing_then_known_fail_keys_are_gone() {
    let audit = Audit::load();
    const LEGACY: &[&str] = &[
        "SPEC.md:610",
        "SPEC.md:1017",
        "HANDOUT.md:42",
        "HANDOUT.md:140",
    ];

    for key in LEGACY {
        if let Some(row) = audit.known_fail.iter().find(|row| row.key == *key) {
            assert!(
                !row.value.contains("Expected 'then'"),
                "{key} is still recorded as failing on a missing `then`: {}",
                row.value
            );
        }
    }

    let offenders = missing_then_offenders(&audit.known_fail);
    assert!(
        offenders.is_empty(),
        "no KNOWN-FAIL row may record the missing-`then` parser error:\n{}",
        list(&offenders)
    );
}

/// The missing-`then` failure has to be a clean parser error that names the
/// token it found and the line it is on, not a panic or a bare "invalid
/// syntax". A reader who meets the example and omits `then` needs to be told
/// both what is missing and where the parser stopped.
#[test]
fn edge_missing_then_error_names_the_offending_token_and_line() {
    let error = redblue::run_source("if 1 > 0\n    say \"positive\"\nend\n")
        .expect_err("a bare `if` must be rejected");
    match error {
        redblue::Error::Parser(message, span) => {
            assert!(
                message.contains("Expected 'then'"),
                "the parser must say `then` is missing, got: {message}"
            );
            assert!(
                message.contains("say"),
                "the parser must name the token it found, got: {message}"
            );
            assert_eq!(
                span.line, 2,
                "the failure must point at the body line the parser stopped on, got: {span:?}"
            );
        }
        other => panic!("a bare `if` must be a parser error, got: {other:?}"),
    }
}

/// A conditional nested inside a loop is still a conditional: the parser must
/// demand `then` on the inner header too, and the same form with `then` must
/// run. Nesting is where a parser that only special-cases the top-level
/// statement would silently accept the bare spelling.
#[test]
fn edge_then_is_required_for_nested_if_inside_loop() {
    let missing = redblue::run_source(
        "set total to 0\n\
         for each n in [1, 2, 3]\n\
             if n > 1\n\
                 set total to total + n\n\
             end\n\
         end\n\
         say total\n",
    );
    let error = missing.expect_err("a nested `if` without `then` must not run");
    assert!(
        error.to_string().contains("Expected 'then'"),
        "the nested failure must be the missing-`then` parser error, got: {error}"
    );

    let value = redblue::run_source_value(
        "set total to 0\n\
         for each n in [1, 2, 3]\n\
             if n > 1 then\n\
                 set total to total + n\n\
             end\n\
         end\n\
         total\n",
    )
    .expect("the same nested form with `then` must run");
    assert_eq!(
        value,
        redblue::Value::Number(5.0),
        "the nested loop must sum 2 + 3, got: {value:?}"
    );
}

/// `then` is a word in the grammar, not an ASCII heuristic: a condition made of
/// non-ASCII text must still be rejected without `then` and accepted with it.
/// This keeps the requirement from silently depending on the condition's
/// spelling.
#[test]
fn edge_then_is_required_after_a_unicode_condition() {
    let missing = redblue::run_source("if \"héllo\" is \"héllo\"\n    say \"ok\"\nend\n");
    let error = missing.expect_err("a bare `if` with a unicode condition must not run");
    assert!(
        error.to_string().contains("Expected 'then'"),
        "the unicode condition must fail on the missing `then`, got: {error}"
    );

    redblue::run_source("if \"héllo\" is \"héllo\" then\n    say \"ok\"\nend\n")
        .expect("the same unicode condition with `then` must run");
}
