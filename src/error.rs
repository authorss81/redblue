use std::fmt;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The most terminal cells of one drawn source line.
///
/// A drawn line is a line the reader can read, not the whole of an input file:
/// `rb run` renders whatever `fs::read_to_string` handed it
/// (`src/lib.rs`), so a file with a megabyte-long line would otherwise be drawn
/// a megabyte at a time. Past the limit the line is cut and marked with `…`, so
/// a diagnostic is bounded by this constant rather than by the program's input.
const MAX_DRAWN_CELLS: usize = 1024;

/// The most source lines one drawn range covers.
///
/// The counterpart to [`MAX_DRAWN_CELLS`] along the other axis: an unterminated
/// string runs to end of input, so without a limit its range is as long as the
/// file is.
const MAX_DRAWN_LINES: usize = 10;

/// The marker left where a drawn line or range was cut short.
const ELLIPSIS: char = '\u{2026}';

/// A source position: a 1-based line and a 1-based **character** column.
///
/// Columns count characters, not bytes, so a line that starts with an emoji
/// reports the column the caret is drawn at — and `display_width` is what
/// turns that character column into the cell the caret is *drawn* at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub column: usize,
    /// Where the offending thing stops.
    ///
    /// On a range — an unterminated string, which runs to the end of the file —
    /// this is the line and column the reading stopped at. On a single line it
    /// names the column just past the offending token, so the renderer can
    /// underline the whole token rather than only its first cell. A plain
    /// position (`end_column == column`) draws the one caret it always has.
    pub end_line: usize,
    pub end_column: usize,
}

impl Span {
    pub fn new(line: usize, column: usize) -> Self {
        Self {
            line,
            column,
            end_line: line,
            end_column: column,
        }
    }

    /// A span that starts at `line:column` and stops at `end_line:end_column`.
    ///
    /// The end column is exclusive, as a lexer's position after a token is:
    /// a two-character token that starts at column 7 ends at column 9, and the
    /// renderer underlines the two cells between them. An end that is not past
    /// the start is dropped, so the result is the plain position [`Span::new`]
    /// returns.
    pub fn between(line: usize, column: usize, end_line: usize, end_column: usize) -> Self {
        if end_line < line || (end_line == line && end_column <= column) {
            return Self::new(line, column);
        }

        Self {
            line,
            column,
            end_line,
            end_column,
        }
    }

    /// This span, extended to cover up to `end_line:end_column`.
    ///
    /// An end that is not past the start is dropped: a span that covers one line
    /// is drawn as one line, with the same caret it has always been drawn with.
    pub fn extended_to(self, end_line: usize, end_column: usize) -> Self {
        if end_line <= self.line {
            return self;
        }

        Self {
            line: self.line,
            column: self.column,
            end_line,
            end_column,
        }
    }

    /// Whether this span covers more than one line, and so has to be rendered as
    /// several.
    pub fn is_multiline(&self) -> bool {
        self.end_line > self.line
    }

    /// A position that is not attached to any source text. Only for failures
    /// that happen before a token exists, such as a module file that cannot be
    /// read.
    pub fn unknown() -> Self {
        Self {
            line: 0,
            column: 0,
            end_line: 0,
            end_column: 0,
        }
    }

    pub fn is_known(&self) -> bool {
        self.line > 0
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// Which host resource limit stopped a program.
///
/// The kind is a machine-readable discriminant carried alongside the
/// human-readable message so callers can classify a limit without matching its
/// wording. In particular the parallel collection pipeline uses this to tell a
/// step-budget failure apart from an output-limit failure (and both from every
/// other host guard) even if messages are reworded or limits differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    /// The program-wide statement budget (`max_steps`) was exhausted.
    StepBudget,
    /// The program-wide buffered output byte cap was exceeded.
    OutputLimit,
    /// The maximum call depth was reached.
    CallDepth,
    /// A loop, collection, or iteration cap was reached.
    IterationLimit,
    /// A huge-integer magnitude cap was reached.
    BigInt,
    /// A channel capacity or aggregate buffer cap was reached.
    Channel,
    /// A live-fiber or fiber-id cap was reached.
    Fiber,
    /// A parallel worker-scope or worker-count cap was reached.
    ParallelWorkers,
    /// A container materialization cap (such as `product` pairs) was reached.
    Product,
    /// A native JIT resource cap was reached.
    Native,
    /// A host stack could not be reserved for the interpreter.
    Stack,
}

#[derive(Debug, Clone)]
pub enum Error {
    Lexer(String, Span),
    Parser(String, Span),
    Analyzer(String, Span),
    Runtime(String, Span),
    /// One of the host's own resource limits — the step budget, the call-depth
    /// limit, the output cap, or a loop's iteration cap.
    ///
    /// A variant rather than a `Runtime` whose message happens to read like one,
    /// because the question `might fail` asks of a failure — *is this the host
    /// stopping the program, or the program's own expression going wrong?* — has
    /// to be answerable from the failure itself. Matching a message prefix made
    /// the answer depend on the wording: rewording a limit message would silently
    /// turn every guard around a runaway program into one that swallows it, and
    /// any failure a program produced that began the same way would be reported as
    /// a resource error and escape the guard written for it. It renders as a
    /// `RuntimeError` and reads exactly as one — a limit is a runtime failure — but
    /// nothing has to agree on how it is spelled for it to be told apart.
    Limit(LimitKind, String, Span),
    Io(String),
}

impl Error {
    /// The source position of this failure, or `None` for failures that have
    /// no position at all (`Io`) and for failures reported as `unknown`.
    pub fn span(&self) -> Option<&Span> {
        let span = match self {
            Error::Lexer(_, span)
            | Error::Parser(_, span)
            | Error::Analyzer(_, span)
            | Error::Runtime(_, span)
            | Error::Limit(_, _, span) => span,
            Error::Io(_) => return None,
        };

        if span.is_known() {
            Some(span)
        } else {
            None
        }
    }

    /// The name of this error's kind, as it appears in a rendered failure.
    ///
    /// Public so that a caller comparing two failures — the bytecode VM against
    /// the tree-walking one — can assert on the kind without matching the whole
    /// rendered string.
    pub fn label(&self) -> &'static str {
        match self {
            Error::Lexer(_, _) => "LexerError",
            Error::Parser(_, _) => "ParserError",
            Error::Analyzer(_, _) => "AnalyzerError",
            // A limit is a runtime failure and is labelled as one, so a rendered
            // message and an asserted `label()` do not change when this stops
            // being spelled as a message prefix.
            Error::Runtime(_, _) | Error::Limit(..) => "RuntimeError",
            Error::Io(_) => "IoError",
        }
    }

    /// Whether this failure is one of the host's resource limits — the step
    /// budget, the call-depth limit, or a loop's iteration cap — rather than
    /// something the program got wrong.
    ///
    /// The three limits are the host refusing to keep going rather than a failure
    /// of the expression that was running: a program stopped at its step budget has
    /// not computed a wrong answer, it has been stopped. `might fail` is defined
    /// over a failure of its own expression and so does not take these; both VMs
    /// ask this question so the two agree, and so does the guard written around a
    /// call that hits a limit report the limit rather than yield `nothing`.
    pub fn is_resource_limit(&self) -> bool {
        matches!(self, Error::Limit(..))
    }

    /// The failure message on its own, with no position.
    ///
    /// Editor tooling carries the position in its own field, so it wants the
    /// message alone rather than the multi-line [`fmt::Display`] form, which
    /// repeats the location on a second line.
    pub fn message(&self) -> &str {
        match self {
            Error::Lexer(msg, _)
            | Error::Parser(msg, _)
            | Error::Analyzer(msg, _)
            | Error::Runtime(msg, _)
            | Error::Limit(_, msg, _)
            | Error::Io(msg) => msg,
        }
    }

    fn location(&self, file: Option<&str>) -> Option<String> {
        let span = self.span()?;
        Some(match file {
            Some(name) => format!("{}:{}", name, span),
            None => span.to_string(),
        })
    }

    /// Renders the message, the source position, the offending source line and
    /// a caret under the column. A span covering more than one line renders
    /// every line it covers. Falls back to the message alone when the line is
    /// not present in `source`.
    pub fn render(&self, source: &str, file: Option<&str>) -> String {
        let mut out = format!("{}: {}", self.label(), self.message());

        let location = match self.location(file) {
            Some(location) => location,
            None => return out,
        };

        let span = self.span().expect("location implies a known span");

        out.push_str(&format!("\n  --> {}", location));

        let lines: Vec<&str> = source.lines().collect();
        if span.line == 0 || span.line > lines.len() {
            return out;
        }

        if span.is_multiline() {
            render_range(&mut out, span, &lines);
        } else {
            render_single(&mut out, span, lines[span.line - 1]);
        }

        out
    }
}

/// Whether `c` is a regional indicator, the letters a flag is built from.
///
/// Two of them side by side are drawn as one flag, so they are measured as one
/// cluster rather than as two separate two-cell glyphs.
fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// Whether `c` continues the display cluster of the character before it.
///
/// Combining marks, variation selectors, emoji skin tones, tag characters and
/// joiners are drawn with the base glyph, not beside it. `unicode-width`
/// reports a lone skin tone as two cells, so the sequence has to be measured
/// whole for `👍🏽` to stay two cells rather than becoming four.
fn is_cluster_extend(c: char) -> bool {
    if matches!(c as u32, 0x1F3FB..=0x1F3FF) {
        return true;
    }
    c != '\t' && !c.is_control() && c != '\u{200D}' && UnicodeWidthChar::width(c) == Some(0)
}

/// The byte just past the display cluster that starts at `start`.
///
/// A cluster is a base character plus everything a terminal draws with it: the
/// extends above, a zero-width joiner and the glyph it joins, and a regional
/// indicator pair. Grouping before measuring is what keeps an emoji sequence
/// from being counted once per codepoint.
pub(crate) fn cluster_end(text: &str, start: usize) -> usize {
    let mut chars = text[start..].char_indices().peekable();
    let (_, first) = chars.next().expect("start is a character boundary");
    let mut end = start + first.len_utf8();

    if is_regional_indicator(first) {
        if let Some(&(offset, next)) = chars.peek() {
            if is_regional_indicator(next) {
                end = start + offset + next.len_utf8();
            }
        }
        return end;
    }

    let mut after_joiner = false;
    while let Some(&(offset, next)) = chars.peek() {
        let next_end = start + offset + next.len_utf8();
        if after_joiner {
            end = next_end;
            after_joiner = next == '\u{200D}';
            chars.next();
        } else if next == '\u{200D}' {
            end = next_end;
            after_joiner = true;
            chars.next();
        } else if is_cluster_extend(next) {
            end = next_end;
            chars.next();
        } else {
            break;
        }
    }
    end
}

/// How many terminal cells the display cluster `text` is drawn in.
fn cluster_cells(cluster: &str) -> usize {
    match cluster.chars().next() {
        Some('\t') => 1,
        Some(c) if c.is_control() => 0,
        Some(_) => UnicodeWidthStr::width(cluster),
        None => 0,
    }
}

/// The terminal cells the first `chars` characters of `line` are drawn in.
///
/// This is the distance from the left of the drawn line to the column a span
/// names, which is what a caret has to step over to be *under* that column.
/// Counting characters instead — which is what a [`Span`] records — puts the
/// caret one cell left of the thing it points at for every wide character
/// before it, and a reader following a line of mixed CJK and ASCII sees a caret
/// that lands in the wrong place.
///
/// Only the prefix is measured, and only up to the drawn limit: the whole
/// point is that a caret is bounded by what is on screen.
fn display_width(line: &str, chars: usize) -> usize {
    let end = line
        .char_indices()
        .nth(chars)
        .map(|(offset, _)| offset)
        .unwrap_or(line.len());
    text_cells(&line[..end])
}

/// How many terminal cells `text` is drawn in.
///
/// The width of a text as a terminal draws it: a wide character is two cells, a
/// combining mark is none, and an emoji sequence (skin tone, variation
/// selector, zero-width join, flag pair) is one glyph rather than the sum of
/// its codepoints. Exposed for the REPL's table renderer, whose columns are
/// only aligned if the padding counts the same cells the terminal draws — a
/// table padded by character count is a table whose CJK columns do not line up.
pub(crate) fn text_cells(text: &str) -> usize {
    let mut cells = 0;
    let mut start = 0;
    while start < text.len() {
        let end = cluster_end(text, start);
        cells += cluster_cells(&text[start..end]);
        start = end;
    }
    cells
}

/// The byte just past the longest prefix of `text` that fits in `max` cells,
/// and that prefix's width in cells.
///
/// Cutting only at cluster boundaries keeps an emoji sequence whole, and
/// measuring each cluster once keeps the scan linear in the length of `text`
/// rather than quadratic in the number of prefixes.
pub(crate) fn prefix_cells(text: &str, max: usize) -> (usize, usize) {
    let mut used = 0;
    let mut start = 0;
    while start < text.len() {
        let end = cluster_end(text, start);
        let cells = cluster_cells(&text[start..end]);
        if used + cells > max {
            break;
        }
        used += cells;
        start = end;
    }
    (start, used)
}

/// One source line as it is drawn, and the cells that drawing took.
///
/// At most [`MAX_DRAWN_CELLS`] cells of the line, with [`ELLIPSIS`] in place of
/// what was left out. The cell count is the width of the text *kept*, so a
/// caret clamped to it lands where the cut was rather than under the marker.
fn drawn_line(line: &str) -> (String, usize) {
    let (end, cells) = prefix_cells(line, MAX_DRAWN_CELLS);
    let mut drawn = line[..end].to_string();

    if end < line.len() {
        drawn.push(ELLIPSIS);
    }
    (drawn, cells)
}

/// Draws one line of source and a caret under the offending column.
fn render_single(out: &mut String, span: &Span, line: &str) {
    let line_number = span.line.to_string();
    let gutter = " ".repeat(line_number.len());
    let (drawn, cells) = drawn_line(line);

    // Clamped to what is drawn, so the spaces the caret is indented by are
    // bounded by [`MAX_DRAWN_CELLS`] however large a column the failure carries,
    // and so a failure past the cut lands where the text that is not drawn
    // begins.
    let offset = display_width(line, span.column.saturating_sub(1)).min(cells);

    // A span that records where the token stops underlines every cell it
    // covers, in cells rather than characters. A plain position records no end,
    // so it keeps the single caret it has always been drawn with.
    let end = if span.end_line == span.line && span.end_column > span.column {
        display_width(line, span.end_column.saturating_sub(1)).min(cells)
    } else {
        offset
    };
    let carets = end.saturating_sub(offset).max(1);

    out.push('\n');
    out.push_str(&format!("{} | {}", line_number, drawn));
    out.push('\n');
    out.push_str(&format!(
        "{} | {}{}",
        gutter,
        " ".repeat(offset),
        "^".repeat(carets)
    ));
}

/// Draws every line a range covers, underlined under the column it opens at.
///
/// The range is clamped to the lines the source actually has — a span that runs
/// to end of input ends one line past the last line of the file, and the lines
/// after that are not there to be printed — and then to [`MAX_DRAWN_LINES`],
/// which is what stops a string left open at the top of a long file from
/// drawing the whole file.
fn render_range(out: &mut String, span: &Span, lines: &[&str]) {
    let first = span.line;
    let last = span.end_line.min(lines.len());
    let width = last.to_string().len();
    let shown = (last - first + 1).min(MAX_DRAWN_LINES);

    for number in first..first + shown {
        let (drawn, _) = drawn_line(lines[number - 1]);
        out.push('\n');
        out.push_str(&format!("{:>width$} | {}", number, drawn, width = width));
    }

    if shown < last - first + 1 {
        out.push('\n');
        out.push_str(&format!(
            "{:>width$} | {ELLIPSIS} {} more line(s) not drawn",
            "",
            last - first + 1 - shown,
            width = width
        ));
    }

    // The underline runs from where the range opens to the end of the line it
    // opens on, in cells rather than in characters, so it covers what is drawn.
    // Where it closes is the next line's business: the lines between are shown,
    // and underlining each of them would underline the source.
    let opening = lines[first - 1];
    let (_, cells) = drawn_line(opening);
    let start = display_width(opening, span.column.saturating_sub(1)).min(cells);

    out.push('\n');
    out.push_str(&format!(
        "{} | {}^{}",
        " ".repeat(width),
        " ".repeat(start),
        "~".repeat(cells - start)
    ));
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.label(), self.message())?;

        if let Some(location) = self.location(None) {
            write!(f, "\n  --> {}", location)?;
        }

        Ok(())
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
