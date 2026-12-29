use crate::analyzer;
use crate::error::{Error, Result};
use crate::lexer::Lexer;
use crate::parser::{Parser, Program, Stmt};
use crate::testing::coverage::{Coverage, CoverageReport};
use crate::testing::{TestError, TestFailure, TestResults};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct TestHarness {
    results: TestResults,
    _globals: HashMap<String, crate::value::Value>,
    _test_context: HashMap<String, crate::value::Value>,
    source_name: String,
    /// Which VM executes each test body. The tiered bytecode VM is the default;
    /// `rb test --interpreter` selects the tree-walker. Coverage collection
    /// always uses the tree-walker because its instrumentation lives there.
    engine: crate::Engine,
    /// The directory the source came from, when it came from a file. A test
    /// body with a directory is analyzed against that directory's manifest; an
    /// inline body with none is analyzed without consulting a manifest at all.
    root: Option<PathBuf>,
    /// Whether a file run should record which lines and branch arms executed.
    coverage_enabled: bool,
    /// Feature names selected for manifest resolution while running tests.
    features: Vec<String>,
    /// What the file currently being run has executed so far.
    coverage: Coverage,
    /// One report per file that has finished running with coverage on.
    coverage_reports: Vec<CoverageReport>,
}

impl TestHarness {
    pub fn new() -> Self {
        Self {
            results: TestResults::new(),
            _globals: crate::stdlib::builtins(),
            _test_context: HashMap::new(),
            source_name: "inline".to_string(),
            engine: crate::Engine::Bytecode,
            root: None,
            coverage_enabled: false,
            features: Vec::new(),
            coverage: Coverage::default(),
            coverage_reports: Vec::new(),
        }
    }

    /// Turns coverage collection on for subsequent file runs.
    pub fn enable_coverage(&mut self) {
        self.coverage_enabled = true;
    }

    /// Selects which execution engine runs subsequent test bodies.
    pub fn set_engine(&mut self, engine: crate::Engine) {
        self.engine = engine;
    }

    /// Selects manifest features for subsequent file runs.
    pub fn set_features(&mut self, features: Vec<String>) {
        self.features = features;
    }

    /// The reports collected so far, one per file run with coverage on.
    pub fn coverage_reports(&self) -> &[CoverageReport] {
        &self.coverage_reports
    }

    pub fn run_source(&mut self, source: &str) -> Result<()> {
        // Real `test "..." ... end` blocks first: they are the language's own
        // test statement, so the parser tells us where each block ends rather
        // than a line scanner guessing.
        self.run_test_blocks(source);

        let lines: Vec<&str> = source.lines().collect();
        let mut i = 0;

        while i < lines.len() {
            let line = lines[i].trim();

            if line.starts_with("// test ") || line.starts_with("# test ") {
                let test_name = line
                    .trim_start_matches("// test ")
                    .trim_start_matches("# test ");
                self.run_single_test(&lines, &mut i, test_name)?;
            } else if line.starts_with("// bench ") || line.starts_with("# bench ") {
                let bench_name = line
                    .trim_start_matches("// bench ")
                    .trim_start_matches("# bench ");
                self.run_benchmark(&lines, &mut i, bench_name)?;
            } else if line.starts_with("// skip") || line.starts_with("# skip") {
                let reason = if i + 1 < lines.len() {
                    lines[i + 1].trim().to_string()
                } else {
                    "No reason provided".to_string()
                };
                self.results.add_skip();
                println!("SKIP: {} - {}", lines.get(i).unwrap_or(&""), reason);
                i += 1;
            } else {
                i += 1;
            }
        }

        Ok(())
    }

    pub fn run_file(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let source = std::fs::read_to_string(path)
            .map_err(|e| Error::Io(format!("Failed to read {}: {}", path.display(), e)))?;

        // A failure in a file should name that file, not every file as
        // "inline". The name is restored afterwards so one harness can run
        // several files without the second inheriting the first's label.
        let previous_name = std::mem::replace(&mut self.source_name, path.display().to_string());
        let file_root = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let root =
            crate::project::find_project_root(file_root).unwrap_or_else(|| file_root.to_path_buf());
        let previous_root = self.root.replace(root);

        self.coverage = Coverage::default();
        let result = self.run_source(&source);
        if self.coverage_enabled {
            if let Ok(program) =
                Lexer::tokenize(&source).and_then(|tokens| Parser::new(tokens).parse())
            {
                let marker_bodies = marker_body_line_ranges(&source);
                let report = CoverageReport::new(
                    path.display().to_string(),
                    &program,
                    &self.coverage,
                    &marker_bodies,
                );
                self.coverage_reports.push(report);
            }
        }
        self.coverage = Coverage::default();

        self.source_name = previous_name;
        self.root = previous_root;
        result
    }

    /// Runs every `test "..." ... end` block the parser found in `source`.
    ///
    /// Each block is analysed and executed on its own so that one failing
    /// `expect` fails one test instead of aborting the whole file. Block
    /// boundaries come from the parser, so a nested `if`/`for`/`try` inside a
    /// test cannot terminate the block early.
    fn run_test_blocks(&mut self, source: &str) {
        let program = match Lexer::tokenize(source).and_then(|tokens| Parser::new(tokens).parse()) {
            Ok(program) => program,
            Err(e) => {
                // A marker scan executes each `// test "..."` body on its own,
                // so an error inside a body belongs to that scan. An error
                // outside every body belongs to the file as a whole and must
                // still be reported even when the file also contains a marker
                // test: otherwise a stray syntax error after `// end` is hidden
                // behind a passing marker test and `rb test` exits 0.
                let inside_marker_body = e
                    .span()
                    .is_some_and(|span| line_is_in_marker_body(source, span.line));
                if !inside_marker_body {
                    self.add_source_error(&e);
                }
                return;
            }
        };

        let blocks: Vec<(String, usize, Vec<Stmt>)> = program
            .statements
            .into_iter()
            .filter_map(|stmt| match stmt.statement {
                crate::parser::Statement::Test { name, body } => Some((name, stmt.span.line, body)),
                _ => None,
            })
            .collect();

        for (name, line, body) in blocks {
            let outcome = self.execute_test_statements(body);
            self.report_test(&name, line, outcome);
        }
    }

    fn run_single_test(&mut self, lines: &[&str], i: &mut usize, test_name: &str) -> Result<()> {
        let mut test_lines = Vec::new();
        *i += 1;
        let body_start = *i;

        while *i < lines.len() {
            let line = lines[*i];
            if line.trim().starts_with("// end") || line.trim() == "end" {
                break;
            }
            test_lines.push(line);
            *i += 1;
        }

        let test_code = with_source_offset(body_start, &test_lines);

        let outcome = self.execute_test_code(&test_code);
        self.report_test(test_name, *i, outcome);

        Ok(())
    }

    /// Records one test outcome: a pass, an assertion failure, or a fault.
    fn report_test(
        &mut self,
        name: &str,
        line: usize,
        outcome: std::result::Result<(), TestFailure>,
    ) {
        match outcome {
            Ok(()) => {
                self.results.add_pass();
                print!(".");
            }
            Err(TestFailure::Assertion(failure)) => {
                self.results.add_fail(TestError {
                    test_name: name.to_string(),
                    file: self.source_name.clone(),
                    line: Some(line),
                    message: failure.message.clone(),
                    expected: failure.expected.clone(),
                    actual: failure.actual.clone(),
                });
                print!("F");
            }
            Err(TestFailure::Error(e)) => {
                self.results.add_fail(TestError {
                    test_name: name.to_string(),
                    file: self.source_name.clone(),
                    line: Some(line),
                    message: e.to_string(),
                    expected: None,
                    actual: None,
                });
                print!("F");
            }
        }
    }

    fn run_benchmark(&mut self, lines: &[&str], i: &mut usize, bench_name: &str) -> Result<()> {
        let line = *i + 1;
        let mut bench_lines = Vec::new();
        *i += 1;
        let body_start = *i;

        while *i < lines.len() {
            let line = lines[*i];
            if line.trim().starts_with("// end") || line.trim() == "end" {
                break;
            }
            bench_lines.push(line);
            *i += 1;
        }

        println!("BENCHMARK: {} - Running...", bench_name);

        let bench_code = with_source_offset(body_start, &bench_lines);
        let iterations = 1000;

        let start = std::time::Instant::now();

        let mut failure = None;
        for _ in 0..iterations {
            match self.execute_test_code(&bench_code) {
                Ok(()) => {}
                Err(error) => {
                    // A broken benchmark is a failure, not an absent test. The
                    // zero-execution guard would otherwise replace the benchmark
                    // body's own error with "No tests were defined".
                    failure = Some(error);
                    break;
                }
            }
        }

        if let Some(error) = failure {
            self.report_test(bench_name, line, Err(error));
            return Ok(());
        }

        let elapsed = start.elapsed();
        let avg_ns = elapsed.as_nanos() / iterations as u128;

        println!(
            "  {}: {} ns/iter ({} iterations)",
            bench_name, avg_ns, iterations
        );

        // A benchmark that ran to completion executed something, so it counts as
        // a pass. Without this the zero-execution guard saw `total == 0` and
        // rejected a file whose only test is a passing benchmark.
        self.results.add_pass();

        Ok(())
    }

    fn execute_test_code(&mut self, code: &str) -> std::result::Result<(), TestFailure> {
        let program = Lexer::tokenize(code)
            .and_then(|tokens| Parser::new(tokens).parse())
            .map_err(TestFailure::Error)?;

        self.analyze(&program).map_err(TestFailure::Error)?;

        self.execute_test_program(&program)
    }

    /// Same as [`Self::execute_test_code`], for a block the parser already
    /// turned into statements.
    fn execute_test_statements(&mut self, body: Vec<Stmt>) -> std::result::Result<(), TestFailure> {
        let program = Program {
            annotations: Vec::new(),
            statements: body,
        };

        self.analyze(&program).map_err(TestFailure::Error)?;

        self.execute_test_program(&program)
    }

    /// Analyzes a test body against the directory its file came from.
    ///
    /// The manifest check follows the file, not the process working directory.
    /// An inline body has no directory, so it is analyzed without a manifest
    /// check rather than against whatever manifest the caller happens to stand
    /// in.
    fn analyze(&self, program: &Program) -> Result<()> {
        match &self.root {
            Some(root) => {
                analyzer::analyze_in_for_test_with_features(program, root, &self.features)
            }
            None => analyzer::analyze(program),
        }
    }

    fn execute_test_program(&mut self, program: &Program) -> std::result::Result<(), TestFailure> {
        if self.engine == crate::Engine::Bytecode && !self.coverage_enabled {
            crate::logging::reset();
            let chunk = crate::bytecode::compile_program(program).map_err(TestFailure::Error)?;
            let mut vm = match &self.root {
                Some(root) => {
                    crate::bytecode::vm::BytecodeVm::new_test_in_with_features(root, &self.features)
                }
                None => crate::bytecode::vm::BytecodeVm::new_test_in_with_features(
                    std::path::Path::new("."),
                    &self.features,
                ),
            };
            vm.set_osr_enabled(true);
            let run = vm.run(&chunk);
            if run.is_err() {
                if let Some(failure) = vm.take_expectation_failure() {
                    return Err(TestFailure::Assertion(failure));
                }
            }
            return run.map(|_| ()).map_err(TestFailure::Error);
        }

        let (mut vm, run) = match &self.root {
            Some(root) => crate::interpreter::run_isolated_in_for_test_with_features(
                program,
                root,
                &self.features,
                self.coverage_enabled,
            ),
            None if self.coverage_enabled => {
                crate::interpreter::run_isolated_with_coverage(program)
            }
            None => crate::interpreter::run_isolated(program),
        };

        if self.coverage_enabled {
            if let Some(coverage) = vm.take_coverage() {
                self.coverage.merge(&coverage);
            }
        }

        if run.is_err() {
            // A failed `expect` carries more than the rendered message; keep the
            // expected and actual values so the reporter can name both.
            if let Some(failure) = vm.take_expectation_failure() {
                return Err(TestFailure::Assertion(failure));
            }
        }

        run.map(|_| ()).map_err(TestFailure::Error)
    }

    /// Records a whole-file lex/parse failure against the file it came from.
    ///
    /// The error still knows where it happened, so discarding its span would
    /// turn a located syntax error into `Location: unknown` with no line.
    fn add_source_error(&mut self, error: &Error) {
        let file = self.source_name.clone();
        self.add_located_error(&file, error);
    }

    /// Records an error raised while `run_file` was reading or running `path`.
    ///
    /// `run_file` restores the previous source label before returning, so the
    /// caller cannot rely on `source_name` to name the file that failed. This
    /// takes the path explicitly and keeps any span the error carried.
    pub fn add_source_error_at(&mut self, path: &Path, error: &Error) {
        self.add_located_error(&path.display().to_string(), error);
    }

    fn add_located_error(&mut self, file: &str, error: &Error) {
        self.results.add_fail(TestError {
            test_name: "File execution".to_string(),
            file: file.to_string(),
            line: error.span().map(|span| span.line),
            message: error.to_string(),
            expected: None,
            actual: None,
        });
    }

    pub fn results(&self) -> TestResults {
        self.results.clone()
    }
}

impl Default for TestHarness {
    fn default() -> Self {
        Self::new()
    }
}

/// Prefixes a re-lexed marker body with blank lines so its spans keep the file's
/// line numbers.
///
/// `body_start` is the zero-based index of the body's first source line, so
/// after `body_start` leading newlines the first body line is line
/// `body_start + 1`, exactly where it sits in the file. Without this a marker
/// body is re-lexed from line 1 and its coverage would be reported against the
/// wrong lines.
fn with_source_offset(body_start: usize, body_lines: &[&str]) -> String {
    let mut code = "\n".repeat(body_start);
    code.push_str(&body_lines.join("\n"));
    code
}

/// The 1-based `(start, end)` line ranges of marker-style `test`/`bench` bodies.
///
/// A body runs from the line after the marker to the line before its `end`.
/// Those are exactly the lines the marker scan executes separately, so they are
/// also the top-level statements coverage may measure.
fn marker_body_line_ranges(source: &str) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut ranges = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let text = lines[i].trim();
        let is_marker = text.starts_with("// test ")
            || text.starts_with("# test ")
            || text.starts_with("// bench ")
            || text.starts_with("# bench ");

        if !is_marker {
            i += 1;
            continue;
        }

        let body_start = i + 2;

        let mut end = i + 1;
        while end < lines.len() {
            let body_line = lines[end].trim();
            if body_line.starts_with("// end") || body_line == "end" {
                break;
            }
            end += 1;
        }

        // `end` is the 0-based terminator index, so its 1-based line is the
        // first line after the body. Without a terminator the body runs to EOF.
        let body_end = end + 1;
        if body_start < body_end {
            ranges.push((body_start, body_end));
        }

        i = end;
    }

    ranges
}

/// True when 1-based `line` falls inside a marker-style `test`/`bench` body.
///
/// Those are exactly the lines the marker scan executes separately, so their
/// parse errors belong to that scan. Any other line belongs to the file as a
/// whole, even when the file also contains a marker test.
fn line_is_in_marker_body(source: &str, line: usize) -> bool {
    marker_body_line_ranges(source)
        .iter()
        .any(|&(start, end)| line >= start && line < end)
}
