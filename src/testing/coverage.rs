//! Statement and branch coverage for `rb test --coverage`.
//!
//! The VM records which source lines and which branch arms it executed. The
//! report compares that against the statements and branches the parser found in
//! the file, so a line or an arm the suite never reached is named rather than
//! merely lowering a percentage.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::parser::{Program, Statement, Stmt};

/// What one test run executed: source lines and `(line, column, arm)` branch
/// arms.
///
/// A `BTreeSet` rather than a `HashSet` because the report is written in source
/// order. Two runs of the same suite therefore print the same report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    lines: BTreeSet<usize>,
    branches: BTreeSet<(usize, usize, usize)>,
}

impl Coverage {
    pub fn record_line(&mut self, line: usize) {
        self.lines.insert(line);
    }

    pub fn record_branch(&mut self, line: usize, column: usize, arm: usize) {
        self.branches.insert((line, column, arm));
    }

    pub fn merge(&mut self, other: &Coverage) {
        self.lines.extend(other.lines.iter().copied());
        self.branches.extend(other.branches.iter().copied());
    }
}

/// One statement that can go more than one way. `arms` is how many ways.
///
/// The column is part of the identity because a one-line `if` can contain
/// another `if`; keying only by line would fold both branches onto the same two
/// arms and let one branch's taken arm cover the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BranchPoint {
    line: usize,
    column: usize,
    arms: usize,
}

/// The coverage of one test file, measured against the statements and branches
/// the parser found in it.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageReport {
    pub file: String,
    pub executable_lines: usize,
    pub covered_lines: usize,
    /// The number of branch arms the parser found, not the number of branch
    /// statements: an `if` contributes two arms, so `branch_arms` counts both.
    pub branch_arms: usize,
    pub covered_branches: usize,
    uncovered_lines: Vec<usize>,
    uncovered_branches: Vec<(usize, usize, usize)>,
}

impl CoverageReport {
    /// Measures `coverage` against `program`.
    ///
    /// `marker_bodies` are the `(start, end)` line ranges of legacy marker-style
    /// `// test` bodies. The harness runs those bodies but they parse as
    /// top-level statements, so they are the only top-level statements (besides
    /// real `test` bodies) that can be executed and therefore measured.
    pub fn new(
        file: impl Into<String>,
        program: &Program,
        coverage: &Coverage,
        marker_bodies: &[(usize, usize)],
    ) -> Self {
        let mut executable = BTreeSet::new();
        let mut branches = Vec::new();
        visit_top_level(
            &program.statements,
            marker_bodies,
            &mut executable,
            &mut branches,
        );

        let covered_lines = executable
            .iter()
            .filter(|line| coverage.lines.contains(line))
            .count();
        let uncovered_lines: Vec<usize> = executable
            .iter()
            .filter(|line| !coverage.lines.contains(line))
            .copied()
            .collect();

        let mut arm_count = 0;
        let mut covered_branches = 0;
        let mut uncovered_branches = Vec::new();
        for point in &branches {
            arm_count += point.arms;
            for arm in 0..point.arms {
                if coverage.branches.contains(&(point.line, point.column, arm)) {
                    covered_branches += 1;
                } else {
                    uncovered_branches.push((point.line, point.column, arm));
                }
            }
        }

        Self {
            file: file.into(),
            executable_lines: executable.len(),
            covered_lines,
            branch_arms: arm_count,
            covered_branches,
            uncovered_lines,
            uncovered_branches,
        }
    }

    /// Executed statement lines as a percentage of executable statement lines.
    ///
    /// A file with no executable statements is vacuously fully covered rather
    /// than a division by zero.
    pub fn line_percentage(&self) -> f64 {
        if self.executable_lines == 0 {
            100.0
        } else {
            (self.covered_lines as f64 / self.executable_lines as f64) * 100.0
        }
    }

    /// Executed branch arms as a percentage of all branch arms.
    ///
    /// A file with no branches is vacuously fully covered.
    pub fn branch_percentage(&self) -> f64 {
        if self.branch_arms == 0 {
            100.0
        } else {
            (self.covered_branches as f64 / self.branch_arms as f64) * 100.0
        }
    }

    /// The statement lines the suite never executed, ascending.
    pub fn uncovered_lines(&self) -> &[usize] {
        &self.uncovered_lines
    }

    /// The `(line, column, arm)` branch arms the suite never executed,
    /// ascending.
    ///
    /// The column is part of the identity so two branches on one line keep
    /// distinct names in the report.
    pub fn uncovered_branches(&self) -> &[(usize, usize, usize)] {
        &self.uncovered_branches
    }

    /// The uncovered lines compressed into `a` and `a-b` ranges.
    pub fn uncovered_ranges(&self) -> Vec<String> {
        let mut ranges: Vec<String> = Vec::new();
        let mut start: Option<usize> = None;
        let mut previous = 0;

        for &line in &self.uncovered_lines {
            match start {
                None => {
                    start = Some(line);
                    previous = line;
                }
                Some(_) if line == previous + 1 => previous = line,
                Some(first) => {
                    ranges.push(range_text(first, previous));
                    start = Some(line);
                    previous = line;
                }
            }
        }

        if let Some(first) = start {
            ranges.push(range_text(first, previous));
        }

        ranges
    }
}

fn range_text(first: usize, last: usize) -> String {
    if first == last {
        first.to_string()
    } else {
        format!("{first}-{last}")
    }
}

impl fmt::Display for CoverageReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "  {}", self.file)?;
        writeln!(
            f,
            "    Lines:    {:.1}% ({}/{})",
            self.line_percentage(),
            self.covered_lines,
            self.executable_lines
        )?;
        writeln!(
            f,
            "    Branches: {:.1}% ({}/{})",
            self.branch_percentage(),
            self.covered_branches,
            self.branch_arms
        )?;

        if !self.uncovered_lines.is_empty() {
            writeln!(
                f,
                "    Uncovered lines: {}",
                self.uncovered_ranges().join(", ")
            )?;
        }

        if !self.uncovered_branches.is_empty() {
            let arms: Vec<String> = self
                .uncovered_branches
                .iter()
                .map(|(line, column, arm)| format!("line {line} column {column} arm {}", arm + 1))
                .collect();
            writeln!(f, "    Uncovered branches: {}", arms.join(", "))?;
        }

        Ok(())
    }
}

/// Walks the statements the harness can actually run.
///
/// A real `test` declaration contributes its body. Legacy marker-style bodies
/// parse as top-level statements, so a top-level statement is measured only when
/// its line falls inside a marker body. Other top-level statements are never
/// executed by `rb test`, and counting them would report permanently-uncovered
/// dead lines.
fn visit_top_level(
    statements: &[Stmt],
    marker_bodies: &[(usize, usize)],
    lines: &mut BTreeSet<usize>,
    branches: &mut Vec<BranchPoint>,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Test { body, .. } => visit_statements(body, lines, branches),
            _ if marker_bodies
                .iter()
                .any(|&(start, end)| stmt.span.line >= start && stmt.span.line < end) =>
            {
                visit_statement(stmt, lines, branches);
            }
            _ => {}
        }
    }
}

/// Walks every statement, recording the lines that can execute and the
/// statements that branch.
///
/// A `test` declaration is not itself executable: the line that names a test is
/// not something a suite can "cover". Its body is, so the walk descends into it
/// and records the statements there.
fn visit_statements(
    statements: &[Stmt],
    lines: &mut BTreeSet<usize>,
    branches: &mut Vec<BranchPoint>,
) {
    for stmt in statements {
        visit_statement(stmt, lines, branches);
    }
}

fn visit_statement(stmt: &Stmt, lines: &mut BTreeSet<usize>, branches: &mut Vec<BranchPoint>) {
    match &stmt.statement {
        Statement::Test { body, .. } => visit_statements(body, lines, branches),
        Statement::If {
            then_branch,
            else_branch,
            ..
        } => {
            lines.insert(stmt.span.line);
            branches.push(BranchPoint {
                line: stmt.span.line,
                column: stmt.span.column,
                arms: 2,
            });
            visit_statements(then_branch, lines, branches);
            visit_statements(else_branch, lines, branches);
        }
        Statement::Unless { body, .. } => {
            lines.insert(stmt.span.line);
            branches.push(BranchPoint {
                line: stmt.span.line,
                column: stmt.span.column,
                arms: 2,
            });
            visit_statements(body, lines, branches);
        }
        Statement::Using { body, .. } => {
            lines.insert(stmt.span.line);
            visit_statements(body, lines, branches);
        }
        Statement::ForEach { body, .. }
        | Statement::ParallelForEach { body, .. }
        | Statement::ForRange { body, .. }
        | Statement::Repeat { body, .. }
        | Statement::RepeatUntil { body, .. }
        | Statement::While { body, .. }
        | Statement::Function { body, .. }
        | Statement::AsyncFunction { body, .. }
        | Statement::Method { body, .. }
        | Statement::Object { body, .. }
        | Statement::Module { body, .. } => {
            lines.insert(stmt.span.line);
            visit_statements(body, lines, branches);
        }
        Statement::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            lines.insert(stmt.span.line);
            visit_statements(body, lines, branches);
            visit_statements(catch_body, lines, branches);
            visit_statements(finally_body, lines, branches);
        }
        _ => {
            lines.insert(stmt.span.line);
        }
    }
}

/// Reports keyed by file, for a caller that wants to look one up by name.
pub type CoverageByFile = BTreeMap<String, CoverageReport>;
