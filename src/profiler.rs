//! Deterministic function profiler for `rb profile`.
//!
//! The profiler measures *work units* (statements executed) rather than wall
//! clock nanoseconds. That makes two runs of the same program produce the exact
//! same hotspot table and folded stacks, while still showing which functions
//! dominate a run and how calls nest.
//!
//! A synthetic root frame wraps the whole program. Every user function call
//! pushes a frame named after the function, so recursion appears as repeated
//! frames in folded stacks and is aggregated by name in the table.
//!
//! The root is named `(root)` rather than `main` because `main` is an ordinary
//! Redblue identifier: a program may define `to main()` and call it, and a root
//! also called `main` would merge the two frames into one table row and make
//! folded paths such as `main;main` ambiguous. Parentheses cannot appear in an
//! identifier, so the root name can never collide with a user function.

use std::collections::BTreeMap;

/// The root frame that wraps a profiled program's top-level statements.
///
/// Deliberately not a valid Redblue identifier, so a user function named `main`
/// stays a separate row and a separate folded frame.
pub const ROOT_FRAME: &str = "(root)";

/// The most distinct folded stacks one profile keeps.
///
/// A folded stack is keyed by its full `;`-joined call path, so a deeply
/// recursive program would otherwise hold O(depth²) path text and copy the
/// whole path on every executed statement. Past this many distinct stacks,
/// further ticks are aggregated into [`FOLDED_OVERFLOW`], keeping memory
/// bounded while the report still sums to the root inclusive total.
pub const MAX_FOLDED_STACKS: usize = 10_000;

/// The stack that absorbs ticks once [`MAX_FOLDED_STACKS`] distinct stacks exist.
pub const FOLDED_OVERFLOW: &str = "(folded overflow)";

/// Totals for one function name, aggregated across all of its calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionStats {
    pub calls: u64,
    pub self_ticks: u64,
    pub inclusive_ticks: u64,
}

/// One active call frame.
#[derive(Debug)]
struct Frame {
    name: String,
    self_ticks: u64,
    inclusive_ticks: u64,
}

/// The finished profile, in deterministic sorted order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileReport {
    /// Rows of `(function name, stats)`, hottest inclusive first.
    pub functions: Vec<(String, FunctionStats)>,
    /// Folded stacks `(stack, ticks)`, sorted by stack text.
    pub folded: Vec<(String, u64)>,
    /// Total statement ticks recorded in the run.
    pub total_ticks: u64,
    /// Total function call entries recorded (including the root frame).
    pub total_calls: u64,
}

impl ProfileReport {
    /// Renders the ordered hotspot table.
    pub fn render_table(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Profile: {} function(s), {} call(s), {} tick(s)\n",
            self.functions.len(),
            self.total_calls,
            self.total_ticks
        ));
        let width = self
            .functions
            .iter()
            .map(|(name, _)| name.len())
            .max()
            .unwrap_or(0)
            .max("Function".len());
        out.push_str(&format!(
            "{:<width$} {:>8} {:>10} {:>12}\n",
            "Function",
            "Calls",
            "Self",
            "Inclusive",
            width = width
        ));
        for (name, stats) in &self.functions {
            out.push_str(&format!(
                "{:<width$} {:>8} {:>10} {:>12}\n",
                name,
                stats.calls,
                stats.self_ticks,
                stats.inclusive_ticks,
                width = width
            ));
        }
        out
    }

    /// Renders standard folded flamegraph stacks, one `stack;frames count` per
    /// line. A run that executed no work emits no lines.
    pub fn render_folded(&self) -> String {
        let mut out = String::new();
        for (stack, ticks) in &self.folded {
            out.push_str(stack);
            out.push(' ');
            out.push_str(&ticks.to_string());
            out.push('\n');
        }
        out
    }
}

/// Live profiling state held by a VM while `rb profile` runs a program.
#[derive(Debug, Default)]
pub struct Profiler {
    frames: Vec<Frame>,
    functions: BTreeMap<String, FunctionStats>,
    folded: BTreeMap<String, u64>,
    path: String,
    total_ticks: u64,
}

impl Profiler {
    /// Starts a profile with the synthetic root frame open.
    pub fn new() -> Self {
        let mut profiler = Self::default();
        profiler.enter(ROOT_FRAME);
        profiler
    }

    /// Enters a call to `name`, pushing a frame and counting the call.
    pub fn enter(&mut self, name: &str) {
        if self.path.is_empty() {
            self.path.push_str(name);
        } else {
            self.path.push(';');
            self.path.push_str(name);
        }
        self.functions.entry(name.to_string()).or_default().calls += 1;
        self.frames.push(Frame {
            name: name.to_string(),
            self_ticks: 0,
            inclusive_ticks: 0,
        });
    }

    /// Records a call answered from a cache without entering the body.
    ///
    /// A cache hit is still a call the program made, and the lookup is still
    /// work, so it is charged one tick to a leaf frame named after the
    /// function. That keeps the row's `Calls` column and its `Self`/`Inclusive`
    /// totals consistent instead of showing many calls with no measured work.
    pub fn record_cached_call(&mut self, name: &str) {
        self.enter(name);
        self.tick();
        self.exit();
    }

    /// Charges one executed statement to the innermost open frame and to its
    /// folded stack path.
    pub fn tick(&mut self) {
        let Some(frame) = self.frames.last_mut() else {
            return;
        };
        frame.self_ticks += 1;
        frame.inclusive_ticks += 1;
        self.total_ticks += 1;
        // Looking the existing key up borrowed avoids cloning the whole path on
        // every tick; only a path seen for the first time allocates its key.
        if let Some(count) = self.folded.get_mut(&self.path) {
            *count += 1;
        } else if self.folded.len() < MAX_FOLDED_STACKS {
            self.folded.insert(self.path.clone(), 1);
        } else {
            *self.folded.entry(FOLDED_OVERFLOW.to_string()).or_insert(0) += 1;
        }
    }

    /// Leaves the innermost frame, folding its inclusive ticks into its parent
    /// and its totals into the table.
    pub fn exit(&mut self) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        if let Some(stats) = self.functions.get_mut(&frame.name) {
            stats.self_ticks += frame.self_ticks;
            stats.inclusive_ticks += frame.inclusive_ticks;
        }
        if let Some(parent) = self.frames.last_mut() {
            parent.inclusive_ticks += frame.inclusive_ticks;
        }
        if let Some(position) = self.path.rfind(';') {
            self.path.truncate(position);
        } else {
            self.path.clear();
        }
    }

    /// Closes any frames still open (for example after a runtime failure) so a
    /// partial profile is still a balanced report.
    pub fn finish(&mut self) {
        while !self.frames.is_empty() {
            self.exit();
        }
    }

    /// Consumes the live state into a deterministic report.
    pub fn report(mut self) -> ProfileReport {
        self.finish();
        let total_calls: u64 = self.functions.values().map(|stats| stats.calls).sum();
        let mut functions: Vec<(String, FunctionStats)> = self.functions.into_iter().collect();
        functions.sort_by(|(left_name, left), (right_name, right)| {
            right
                .inclusive_ticks
                .cmp(&left.inclusive_ticks)
                .then_with(|| right.self_ticks.cmp(&left.self_ticks))
                .then_with(|| left_name.cmp(right_name))
        });
        ProfileReport {
            functions,
            folded: self.folded.into_iter().collect(),
            total_ticks: self.total_ticks,
            total_calls,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_profiler_aggregates_recursion_and_keeps_folded_paths() {
        let mut profiler = Profiler::new();
        profiler.tick();
        profiler.enter("countdown");
        profiler.tick();
        profiler.enter("countdown");
        profiler.tick();
        profiler.exit();
        profiler.exit();
        let report = profiler.report();

        let countdown = report
            .functions
            .iter()
            .find(|(name, _)| name == "countdown")
            .map(|(_, stats)| stats.clone())
            .expect("countdown row");
        assert_eq!(countdown.calls, 2);
        assert_eq!(countdown.self_ticks, 2);
        assert_eq!(countdown.inclusive_ticks, 3);
        assert_eq!(
            report.folded,
            vec![
                ("(root)".to_string(), 1),
                ("(root);countdown".to_string(), 1),
                ("(root);countdown;countdown".to_string(), 1),
            ]
        );
    }

    #[test]
    fn edge_profiler_cached_calls_are_counted_and_charged_one_tick() {
        let mut profiler = Profiler::new();
        profiler.tick();
        profiler.enter("memo");
        profiler.tick();
        profiler.exit();
        profiler.record_cached_call("memo");
        let report = profiler.report();

        let memo = report
            .functions
            .iter()
            .find(|(name, _)| name == "memo")
            .map(|(_, stats)| stats.clone())
            .expect("memo row");
        assert_eq!(memo.calls, 2, "the cached call still counts as a call");
        assert_eq!(
            memo.self_ticks, 2,
            "one tick for the body run and one for the cache lookup"
        );
        assert_eq!(
            memo.inclusive_ticks, 2,
            "a cache hit is a leaf frame with no callees"
        );
        assert_eq!(
            report.folded,
            vec![("(root)".to_string(), 1), ("(root);memo".to_string(), 2)],
            "cached ticks appear on the caller's folded path, not nowhere"
        );
    }

    #[test]
    fn edge_profiler_bounds_folded_stacks_to_a_fixed_map() {
        let mut profiler = Profiler::new();
        // More distinct call paths than the cap allows, so the overflow
        // aggregation is actually reached. Each path is shallow, which keeps
        // the test itself cheap while proving the map cannot grow without
        // bound.
        for index in 0..(MAX_FOLDED_STACKS + 500) {
            profiler.enter(&format!("fn{index}"));
            profiler.tick();
            profiler.exit();
        }
        let report = profiler.report();

        assert_eq!(
            report.folded.len(),
            MAX_FOLDED_STACKS + 1,
            "at most the cap plus the single overflow stack are kept"
        );
        assert!(
            report
                .folded
                .iter()
                .any(|(stack, _)| stack == FOLDED_OVERFLOW),
            "ticks past the cap are aggregated rather than dropped"
        );
        let folded_total: u64 = report.folded.iter().map(|(_, ticks)| *ticks).sum();
        assert_eq!(
            folded_total, report.total_ticks,
            "aggregation must not lose or duplicate ticks"
        );
    }

    #[test]
    fn edge_profiler_zero_work_has_root_only_and_no_folded_lines() {
        let report = Profiler::new().report();
        assert_eq!(report.total_ticks, 0);
        assert_eq!(report.total_calls, 1);
        assert_eq!(report.folded, Vec::new());
        assert!(report.render_folded().is_empty());
        assert!(report.render_table().contains("(root)"));
    }
}
