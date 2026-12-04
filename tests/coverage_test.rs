//! Coverage profiling for `rb test --coverage`.
//!
//! The profiler has to report the lines and branches a test suite actually
//! executed, and it has to keep reporting when the suite has no statements or
//! when a test fails. These tests drive the harness directly so each edge can
//! be asserted on the exact numbers rather than on printed text.

use std::fs;
use std::path::{Path, PathBuf};

use redblue::testing::TestHarness;

/// Scratch directory inside the project's own `target/tmp`, never the system
/// temp dir, so nothing outside the checkout is touched.
fn scratch_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/rb-coverage-test")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn write_program(name: &str, source: &str) -> PathBuf {
    let dir = scratch_dir(name);
    let path = dir.join("probe.rb");
    fs::write(&path, source).expect("scratch program should be writable");
    path
}

fn run_with_coverage(
    path: &Path,
) -> (
    redblue::testing::TestResults,
    Vec<redblue::testing::CoverageReport>,
) {
    let mut harness = TestHarness::new();
    harness.enable_coverage();
    harness
        .run_file(path)
        .expect("the coverage harness should read the file");
    let results = harness.results();
    let reports = harness.coverage_reports().to_vec();
    (results, reports)
}

#[test]
fn edge_zero_statement_file_reports_full_coverage() {
    let path = write_program("zero-statements", "// a file with no statements at all\n");
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.total, 0, "an empty file defines no tests");
    assert_eq!(reports.len(), 1, "the file still gets a coverage report");
    let report = &reports[0];
    assert_eq!(report.executable_lines, 0, "no statements to cover");
    assert_eq!(report.covered_lines, 0);
    assert_eq!(
        report.line_percentage(),
        100.0,
        "nothing to cover is fully covered"
    );
    assert_eq!(report.branch_points, 0);
    assert_eq!(report.branch_percentage(), 100.0);
    assert!(report.uncovered_lines().is_empty());
}

#[test]
fn edge_fully_covered_file_reports_one_hundred_percent() {
    let path = write_program(
        "fully-covered",
        r#"test "all lines and branches"
    for each n in [1, 2]
        if n is 1 then
            set a to 1
        else
            set b to 2
        end
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the fixture test passes");
    assert_eq!(results.failed, 0);
    let report = &reports[0];
    assert_eq!(
        report.covered_lines, report.executable_lines,
        "every statement line ran: {} of {}",
        report.covered_lines, report.executable_lines
    );
    assert_eq!(report.line_percentage(), 100.0);
    assert_eq!(report.covered_branches, report.branch_points);
    assert_eq!(report.branch_percentage(), 100.0);
    assert!(report.uncovered_lines().is_empty());
    assert!(report.uncovered_branches().is_empty());
}

#[test]
fn edge_partial_coverage_lists_uncovered_lines_and_branches() {
    let path = write_program(
        "partial",
        r#"test "takes only the then arm"
    if 1 is 1 then
        set taken to 1
    else
        set missed to 2
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(report.executable_lines, 3, "if plus both arm statements");
    assert_eq!(report.covered_lines, 2, "if and the then arm ran");
    assert!(
        (report.line_percentage() - 66.666_666_666_666_66).abs() < 0.000_001,
        "two of three lines is about 66.7%, got {}",
        report.line_percentage()
    );

    let uncovered = report.uncovered_lines();
    assert_eq!(
        uncovered.len(),
        1,
        "exactly the else statement is uncovered"
    );
    assert_eq!(uncovered[0], 5, "the else arm is on line 5");

    assert_eq!(report.branch_points, 2, "an if has two arms");
    assert_eq!(report.covered_branches, 1, "only the then arm ran");
    let uncovered_branches = report.uncovered_branches();
    assert_eq!(uncovered_branches.len(), 1);
    assert_eq!(uncovered_branches[0].0, 2, "the branch is on the if line");
}

#[test]
fn edge_failing_test_run_still_reports_the_lines_it_reached() {
    let path = write_program(
        "failing",
        r#"test "fails after two statements"
    set x to 1
    expect x to be 2
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.failed, 1, "the fixture test must fail");
    assert_eq!(results.passed, 0);
    assert_eq!(
        reports.len(),
        1,
        "a failed run still has coverage to report"
    );
    let report = &reports[0];
    assert!(
        report.covered_lines >= 2,
        "the statements before the failure ran, got {}",
        report.covered_lines
    );
    assert!(
        report.line_percentage() > 0.0,
        "a failing run must not report zero coverage"
    );
}

#[test]
fn edge_malformed_source_fails_without_a_coverage_report() {
    let source = "test \"broken\"\n    if 1 is 1 then\nend\n";
    let path = write_program("malformed", source);
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(
        results.failed, 1,
        "an unclosed test block is reported as a failure"
    );
    assert!(
        reports.is_empty(),
        "a file that cannot be parsed has no coverage to report"
    );
    assert!(
        redblue::run_source(source).is_err(),
        "the same malformed source must be a clean error, not a panic"
    );
}

#[test]
fn coverage_is_off_by_default() {
    let path = write_program("off-by-default", "test \"passes\"\n    set x to 1\nend\n");
    let mut harness = TestHarness::new();
    harness.run_file(&path).expect("the file runs");
    assert!(
        harness.coverage_reports().is_empty(),
        "coverage must only be collected when it is asked for"
    );
}

#[test]
fn cli_coverage_flag_reports_a_summary() {
    let path = write_program(
        "cli",
        r#"test "passes"
    if 1 is 1 then
        set x to 1
    else
        set x to 2
    end
end
"#,
    );

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["test", "--coverage", path.to_str().expect("utf-8 path")])
        .output()
        .expect("the rb binary should start");

    assert!(
        output.status.success(),
        "a passing suite exits 0, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Coverage"),
        "the summary must name coverage, got: {stdout}"
    );
    assert!(
        stdout.contains("50.0%") || stdout.contains("66.7%"),
        "the summary must print a coverage percentage, got: {stdout}"
    );
}
