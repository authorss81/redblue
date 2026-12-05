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
    assert_eq!(report.branch_arms, 0);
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
    assert_eq!(report.covered_branches, report.branch_arms);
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

    assert_eq!(report.branch_arms, 2, "an if has two arms");
    assert_eq!(report.covered_branches, 1, "only the then arm ran");
    let uncovered_branches = report.uncovered_branches();
    assert_eq!(uncovered_branches.len(), 1);
    assert_eq!(
        uncovered_branches[0],
        (2, 5, 1),
        "the branch is on the if line at the if's column"
    );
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
    let refused = redblue::run_source(source);
    assert!(
        refused.is_err(),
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
        stdout.contains("Lines:    66.7% (2/3)"),
        "the summary must print the line percentage and counts, got: {stdout}"
    );
    assert!(
        stdout.contains("Branches: 50.0% (1/2)"),
        "the summary must print the branch percentage and counts, got: {stdout}"
    );
    assert!(
        stdout.contains("Uncovered lines: 5"),
        "the summary must name the uncovered line, got: {stdout}"
    );
    assert!(
        stdout.contains("Uncovered branches: line 2 column 5 arm 2"),
        "the summary must name the uncovered branch arm, got: {stdout}"
    );
}

#[test]
fn cli_coverage_prints_the_report_before_rejecting_a_file_without_tests() {
    let path = write_program("cli-zero-tests", "// a file with no tests at all\n");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["test", "--coverage", path.to_str().expect("utf-8 path")])
        .output()
        .expect("the rb binary should start");

    assert!(
        !output.status.success(),
        "a file with no tests still exits non-zero"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Coverage:"),
        "coverage must be printed before the zero-test guard, got: {stdout}"
    );
    assert!(
        stdout.contains("Lines:    100.0% (0/0)"),
        "a zero-statement file is fully covered, got: {stdout}"
    );
}

#[test]
fn cli_project_coverage_prints_the_report_before_rejecting_a_project_without_tests() {
    let parent = scratch_dir("cli-project-zero-tests");
    let root = redblue::project::create_project(&parent, "hello")
        .expect("the fixture project should be creatable");
    fs::write(
        root.join("tests/main_test.rb"),
        "// a file with no tests at all\n",
    )
    .expect("fixture suite should be writable");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(&root)
        .args(["test", "--coverage"])
        .output()
        .expect("the rb binary should start");

    assert!(
        !output.status.success(),
        "a project with no tests still exits non-zero"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Coverage:"),
        "coverage must be printed before the zero-test guard, got: {stdout}"
    );
    assert!(
        stdout.contains("Lines:    100.0% (0/0)"),
        "a zero-statement project is fully covered, got: {stdout}"
    );
}

#[test]
fn cli_project_coverage_reports_when_no_files_were_measured() {
    let parent = scratch_dir("cli-project-unmeasured");
    let root = redblue::project::create_project(&parent, "hello")
        .expect("the fixture project should be creatable");
    fs::write(
        root.join("tests/main_test.rb"),
        "test \"broken\"\n    if 1 is 1 then\nend\n",
    )
    .expect("fixture suite should be writable");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(&root)
        .args(["test", "--coverage"])
        .output()
        .expect("the rb binary should start");

    assert!(
        !output.status.success(),
        "a malformed project test file fails the suite"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Coverage: no test files were measured"),
        "a project file that cannot be parsed says so instead of printing an empty heading, got: {stdout}"
    );
}

#[test]
fn edge_top_level_statements_outside_tests_are_not_measured() {
    let path = write_program(
        "top-level",
        r#"set top_level to 1
test "only the body runs"
    set body to 2
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 1,
        "the harness never executes top-level non-test statements"
    );
    assert_eq!(report.covered_lines, 1);
    assert_eq!(report.line_percentage(), 100.0);
    assert!(
        report.uncovered_lines().is_empty(),
        "an unexecuted top-level statement must not be reported as dead coverage"
    );
}

#[test]
fn edge_one_line_nested_branches_do_not_collapse_onto_the_same_arms() {
    let path = write_program(
        "one-line-nested",
        r#"test "one line"
    for each n in [1, 2]
        if n is 1 then if n is 1 then
            set both to 1
        else
            set inner_miss to 2
        end else
            set outer_miss to 3
        end
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(
        report.branch_arms, 4,
        "both ifs on the same line still contribute two arms each"
    );
    assert_eq!(
        report.covered_branches, 3,
        "outer then, outer else and inner then ran; the inner else did not"
    );
    assert_eq!(report.branch_percentage(), 75.0);
    assert_eq!(
        report.uncovered_branches(),
        &[(3, 24, 1)],
        "only the inner else arm is uncovered, named by its own column"
    );
}

#[test]
fn edge_two_uncovered_arms_on_one_line_render_distinctly() {
    let path = write_program(
        "one-line-two-misses",
        r#"test "one line, two misses"
    if 1 is 1 then if 2 is 2 then
        set both to 1
    else
        set inner_miss to 2
    end else
        set outer_miss to 3
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(report.branch_arms, 4);
    assert_eq!(
        report.uncovered_branches(),
        &[(2, 5, 1), (2, 20, 1)],
        "the two uncovered else arms keep their own columns"
    );

    let rendered = format!("{report}");
    assert!(
        rendered.contains("line 2 column 5 arm 2") && rendered.contains("line 2 column 20 arm 2"),
        "each missed arm is named by its own column, got: {rendered}"
    );
}

#[test]
fn edge_unicode_source_keeps_line_numbers_stable() {
    let path = write_program(
        "unicode",
        r#"test "unicode"
    set greeting to "héllo 世界 🚀"
    if greeting is "héllo 世界 🚀" then
        set hit to 1
    else
        set miss to 2
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the unicode fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 4,
        "set, if, then arm and else arm are the executable lines"
    );
    assert_eq!(report.covered_lines, 3, "the else arm was not taken");
    assert_eq!(
        report.uncovered_lines(),
        &[6],
        "unicode text must not shift the else arm off line 6"
    );
    assert_eq!(report.branch_arms, 2);
    assert_eq!(report.covered_branches, 1);
    assert_eq!(report.uncovered_branches(), &[(3, 5, 1)]);
}

#[test]
fn edge_nested_branches_report_each_untaken_arm() {
    let path = write_program(
        "nested-branches",
        r#"test "nested"
    if 1 is 1 then
        if 2 is 2 then
            set both to 1
        else
            set inner_miss to 1
        end
    else
        set outer_miss to 1
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 5,
        "both ifs and three body statements"
    );
    assert_eq!(report.covered_lines, 3, "only the two taken then arms ran");
    assert_eq!(report.uncovered_lines(), &[6, 9]);
    assert_eq!(report.branch_arms, 4, "two nested ifs, two arms each");
    assert_eq!(report.covered_branches, 2);
    assert_eq!(
        report.uncovered_branches(),
        &[(2, 5, 1), (3, 9, 1)],
        "the else arm of each if is uncovered"
    );
}

#[test]
fn edge_marker_style_test_reports_file_line_numbers() {
    let path = write_program(
        "marker-lines",
        r#"// test "marker"
set marker_hit to 1
if marker_hit is 1 then
    set marker_then to 2
else
    set marker_else to 3
end // closes the if, not the marker body
// end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the marker fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 4,
        "the marker body's set, if and both arms"
    );
    assert_eq!(
        report.covered_lines, 3,
        "a re-lexed marker body must be measured at its file lines"
    );
    assert_eq!(
        report.uncovered_lines(),
        &[6],
        "the else arm is on file line 6, not a body-relative line"
    );
    assert_eq!(report.branch_arms, 2);
    assert_eq!(report.covered_branches, 1);
    assert_eq!(
        report.uncovered_branches(),
        &[(3, 1, 1)],
        "the if branch is on file line 3"
    );
}

#[test]
fn edge_unless_records_the_arm_it_took() {
    let path = write_program(
        "unless-arms",
        r#"test "unless arms"
    unless 1 is 2 then
        set ran to 1
    end
    unless 1 is 1 then
        set skipped to 2
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the unless fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 4,
        "both unless headers and both bodies are executable"
    );
    assert_eq!(
        report.covered_lines, 3,
        "the skipped unless body did not run"
    );
    assert_eq!(report.uncovered_lines(), &[6]);
    assert_eq!(report.branch_arms, 4, "two unlesses, two arms each");
    assert_eq!(report.covered_branches, 2);
    assert_eq!(
        report.uncovered_branches(),
        &[(2, 5, 1), (5, 5, 0)],
        "a taken body is arm 0 and a skipped body is arm 1"
    );
}

#[test]
fn edge_uncovered_ranges_compress_consecutive_lines() {
    let path = write_program(
        "ranges",
        r#"test "ranges"
    if 1 is 2 then
        set a to 1
        set b to 2
        set c to 3
    end
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1);
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 4,
        "if plus the three then statements"
    );
    assert_eq!(report.covered_lines, 1, "only the if line ran");
    assert_eq!(
        report.uncovered_ranges(),
        vec!["3-5".to_string()],
        "three consecutive uncovered lines collapse into one range"
    );
    assert_eq!(report.branch_percentage(), 50.0, "one of two arms ran");
}

#[test]
fn edge_loop_bodies_are_measured_for_every_loop_form() {
    let path = write_program(
        "loop-forms",
        r#"test "loop forms"
    set total to 0
    for each i from 1 to 3
        set total to total + i
    end
    repeat 2 times
        set total to total + 1
    end
    set n to 0
    repeat
        set n to n + 1
    until n is 2
    while n is not 4
        set n to n + 1
    end
    expect total to be 8
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the loop fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 11,
        "every loop header and body statement is executable"
    );
    assert_eq!(report.covered_lines, 11, "every loop ran its body");
    assert!(
        report.uncovered_lines().is_empty(),
        "a loop form's body must not be reported as dead coverage"
    );
}

#[test]
fn edge_function_body_is_measured_when_it_is_called() {
    let path = write_program(
        "function-body",
        r#"test "function body"
    to add(a, b)
        give back a + b
    end
    expect add(1, 2) to be 3
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the function fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 3,
        "the declaration header, the body's give back, and the expect are measured"
    );
    assert_eq!(report.covered_lines, 3);
    assert!(
        report.uncovered_lines().is_empty(),
        "a called function body must not be reported as dead coverage"
    );
}

#[test]
fn edge_object_and_method_bodies_are_measured() {
    let path = write_program(
        "object-body",
        r#"test "object body"
    object Counter
        has count default 0
        to bump()
            give back 1
        end
    end
    set hit to Counter.bump()
    expect hit to be 1
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the object fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 6,
        "the object header, has, method header and body, set and expect"
    );
    assert_eq!(report.covered_lines, 6);
    assert!(
        report.uncovered_lines().is_empty(),
        "an object's field and method declarations run at declaration time"
    );
}

#[test]
fn edge_module_body_and_export_are_measured() {
    let path = write_program(
        "module-body",
        r#"test "module body"
    module Geometry
        to area(r)
            give back r * r
        end
        export all
    end
    expect Geometry.area(2) to be 4
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the module fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 5,
        "module header, function header and body, export, and expect"
    );
    assert_eq!(report.covered_lines, 5);
    assert!(
        report.uncovered_lines().is_empty(),
        "a module body and its export are measured at declaration time"
    );
}

#[test]
fn edge_try_bodies_are_measured() {
    let path = write_program(
        "try-bodies",
        r#"test "try bodies"
    set caught to no
    set cleaned to no
    try
        set bad to 1 / 0
    catch error
        set caught to yes
    finally
        set cleaned to yes
    end
    expect caught to be yes
    expect cleaned to be yes
end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the try fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 8,
        "the try header and each body statement are measured"
    );
    assert_eq!(report.covered_lines, 8);
    assert!(report.uncovered_lines().is_empty());
}

#[test]
fn edge_marker_style_bench_body_is_measured() {
    let path = write_program(
        "bench-lines",
        r#"// bench "bench marker"
set bench_hit to 1
// end
"#,
    );
    let (results, reports) = run_with_coverage(&path);

    assert_eq!(results.passed, 1, "the marker bench fixture passes");
    let report = &reports[0];
    assert_eq!(
        report.executable_lines, 1,
        "the bench body's set is measured"
    );
    assert_eq!(report.covered_lines, 1);
    assert!(
        report.uncovered_lines().is_empty(),
        "a benchmark body is not reported as dead coverage"
    );
}
