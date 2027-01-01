//! Live syntax highlighting for the line editor, taken from Redblue's own
//! lexer.
//!
//! The whole point is that there is no second classifier. Ipp ships a
//! hand-written lexer of its own for its prompt, because a Python host cannot
//! borrow the one it already has; Redblue *is* the language, so the editor asks
//! [`crate::lexer::Lexer`] the same question the parser asks and takes the
//! answer it gets. A word that stops being a keyword stops being coloured the
//! moment the lexer stops reserving it — there is no second table to forget to
//! update.
//!
//! Two rules govern what comes out, and both exist because this runs on a line
//! the user is still in the middle of typing:
//!
//! 1. **A line the lexer rejects comes back plain.** Half a line is being typed
//!    all the time, and the usual half-written line is one the lexer cannot read
//!    yet. Colouring what it can read would leave the text the user is looking
//!    at disagreeing with the text being run, and an unterminated string is the
//!    most common line there is. This is display-only: nothing here can change
//!    what gets executed, because nothing here is on the path to the parser.
//! 2. **Colour is off means no escapes at all.** A session with colour off gets
//!    the line back as it was typed, which is also what a piped session gets,
//!    because a piped session is never given an editor to colour.

use crate::lexer::{Lexer, Token, TokenKind};
use crate::stdlib::BUILTIN_NAMES;

use super::style::{Paint, Style, Theme, TokenClass};

/// The line as [`Lexer`] should read it, to make comments visible.
///
/// The lexer *skips* comments: they are not tokens, so a plain tokenize of
/// `say 1 // count` cannot say where the comment began, only that something
/// between the `1` and the end of the line was not a token. Recovering that
/// from token positions alone is impossible — the token before a trailing
/// comment has no end position, only the start of whatever came after, which is
/// the end of the line.
///
/// So the line is rewritten before it is read: every `//` becomes `!!`, two
/// characters for two, so every position the lexer reports is the position it
/// would have reported for the line as written. `!` is an operator the lexer
/// already has, so `!!` lexes to two `Not` tokens where the comment used to be
/// invisible, and a `//` *inside* a string stays inside the string token because
/// the substitution does not change which quote opens or closes it.
///
/// The rewrite records where each `//` began, as a character index into the
/// original line. That is what makes the comment recoverable without guessing
/// from the token stream: a user is allowed to type `!!` themselves, and two
/// adjacent `Not` tokens are not evidence of a comment. The caller keeps only
/// the positions that are not inside a text literal, which is how a `//` inside
/// a string stays text while a real comment is still found.
///
/// The cost is one pass over the line, not two: the rewritten line is the only
/// one lexed.
struct MarkedLine {
    /// The line with every `//` rewritten to `!!`.
    text: String,
    /// The character index of each rewritten `//`, in order.
    comments: Vec<usize>,
}

fn mark_comments(line: &str) -> MarkedLine {
    let mut marked = String::with_capacity(line.len());
    let mut comments = Vec::new();
    let mut chars = line.chars().peekable();
    let mut index = 0usize;
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            marked.push_str("!!");
            comments.push(index);
            index += 2;
        } else {
            marked.push(ch);
            index += 1;
        }
    }
    MarkedLine {
        text: marked,
        comments,
    }
}

/// A matching pair of balanced delimiters, as byte offsets into the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelimiterPair {
    /// The byte offset of the opening `(`, `[`, or `{`.
    pub open: usize,
    /// The byte offset of the closing `)`, `]`, or `}`.
    pub close: usize,
}

/// A delimiter with no partner, as byte offset and the character itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnmatchedDelimiter {
    pub offset: usize,
    pub delimiter: char,
}

/// Why a line's delimiters do not balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelimiterError {
    /// An opener with nothing closing it.
    UnmatchedOpen { offset: usize, delimiter: char },
    /// A closer with nothing opening it.
    UnmatchedClose { offset: usize, delimiter: char },
}

/// Every matched `()`/`[]`/`{}` pair and every delimiter left without a partner.
///
/// The scan reads the line the way [`crate::lexer`] and [`crate::parser`] do, so
/// a bracket inside a text literal or a `//` comment is text and not a
/// delimiter: `say "([)]"` is balanced, because none of its brackets is a
/// bracket. That is the property a half-typed line needs — the quotes are
/// exactly what a reader is still in the middle of writing.
///
/// The one exception is interpolation: a `{…}` with a matching close inside a
/// text literal is code, so its own braces and any brackets written inside it
/// are delimiters again. The pre-pass mirrors `crate::parser::unmatched_opens`:
/// a `{` no `}` reaches stays ordinary text, which is what keeps a lone brace
/// from becoming code.
///
/// Offset are *bytes*, not characters, so a caller can paint the delimiter
/// without first converting columns: an `é` before a `(` would otherwise move
/// every offset after it by one.
pub fn delimiter_spans(line: &str) -> (Vec<DelimiterPair>, Vec<UnmatchedDelimiter>) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut stack: Vec<(char, usize, bool)> = Vec::new();
    let mut pairs = Vec::new();
    let mut unmatched = Vec::new();
    let mut index = 0usize;
    scan_code(
        &chars,
        &mut index,
        chars.len(),
        &mut stack,
        &mut pairs,
        &mut unmatched,
    );
    for (delimiter, offset, _) in stack {
        unmatched.push(UnmatchedDelimiter { offset, delimiter });
    }
    pairs.sort_by_key(|pair| pair.open);
    unmatched.sort_by_key(|delimiter| delimiter.offset);
    (pairs, unmatched)
}

/// Scans `chars[*index..limit]` as code, stopping when the interpolation that
/// opened this scan closes.
///
/// The third field of a stack entry is `true` for the `{` that opened an
/// interpolation: closing that brace ends this scan, while closing an ordinary
/// record brace only pops it. `limit` is the end of the enclosing text literal,
/// so a half-typed interpolation cannot run off the end of the string it was
/// written in.
fn scan_code(
    chars: &[(usize, char)],
    index: &mut usize,
    limit: usize,
    stack: &mut Vec<(char, usize, bool)>,
    pairs: &mut Vec<DelimiterPair>,
    unmatched: &mut Vec<UnmatchedDelimiter>,
) {
    while *index < limit {
        let (offset, ch) = chars[*index];
        match ch {
            '"' => {
                *index += 1;
                scan_text(chars, index, limit, stack, pairs, unmatched);
            }
            '/' if *index + 1 < limit && chars[*index + 1].1 == '/' => break,
            '(' | '[' | '{' => {
                stack.push((ch, offset, false));
                *index += 1;
            }
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.last() {
                    Some((open, _, _)) if *open == expected => {
                        let (_, open_offset, interpolation) =
                            stack.pop().expect("the last entry was just matched");
                        pairs.push(DelimiterPair {
                            open: open_offset,
                            close: offset,
                        });
                        *index += 1;
                        if interpolation {
                            return;
                        }
                    }
                    _ => {
                        unmatched.push(UnmatchedDelimiter {
                            offset,
                            delimiter: ch,
                        });
                        *index += 1;
                    }
                }
            }
            _ => *index += 1,
        }
    }
}

/// Scans one text literal starting just after its opening quote, entering an
/// interpolation for every `{` that a `}` in the literal actually closes.
fn scan_text(
    chars: &[(usize, char)],
    index: &mut usize,
    limit: usize,
    stack: &mut Vec<(char, usize, bool)>,
    pairs: &mut Vec<DelimiterPair>,
    unmatched: &mut Vec<UnmatchedDelimiter>,
) {
    let start = *index;
    let mut end = start;
    while end < limit {
        match chars[end].1 {
            '\\' => end += 2,
            '"' => break,
            _ => end += 1,
        }
    }
    let end = end.min(limit);
    let literal: Vec<char> = chars[start..end].iter().map(|(_, ch)| *ch).collect();
    let unmatched_opens = crate::parser::unmatched_opens(&literal);
    let mut cursor = start;
    while cursor < end {
        let (offset, ch) = chars[cursor];
        match ch {
            '\\' => cursor += 2,
            '{' if !unmatched_opens[cursor - start] => {
                stack.push(('{', offset, true));
                cursor += 1;
                scan_code(chars, &mut cursor, end, stack, pairs, unmatched);
            }
            _ => cursor += 1,
        }
    }
    *index = if end < limit { end + 1 } else { end };
}

/// The matched delimiters of `line`, or the first reason they do not balance.
///
/// A mismatched pair is reported where the two meet: `([)]` opens a `[` and
/// meets a `)`, so the closer is the first delimiter that closes nothing the
/// line opened. An unmatched closer is therefore reported before any opener
/// left on the stack, even when that opener sits at a lower byte offset.
pub fn delimiter_pairs(line: &str) -> Result<Vec<DelimiterPair>, DelimiterError> {
    let (pairs, unmatched) = delimiter_spans(line);
    if let Some(first) = unmatched
        .iter()
        .find(|delimiter| matches!(delimiter.delimiter, ')' | ']' | '}'))
    {
        return Err(DelimiterError::UnmatchedClose {
            offset: first.offset,
            delimiter: first.delimiter,
        });
    }
    let Some(first) = unmatched.first() else {
        return Ok(pairs);
    };
    Err(DelimiterError::UnmatchedOpen {
        offset: first.offset,
        delimiter: first.delimiter,
    })
}

/// One byte range of the line as typed, and what should be painted there.
struct Run {
    start: usize,
    end: usize,
    kind: RunKind,
}

/// What a run is: a token the lexer found, or a delimiter the matcher found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Token(TokenClass),
    Matched,
    Unmatched,
}

/// The line as it should be drawn.
///
/// Returns `line` unchanged when colour is off and when the lexer rejects the
/// line — in both cases byte for byte what was passed in, because the caller
/// is about to hand the *typed* line to the parser and a highlighter that
/// disagreed with it by a byte would be a bug with no visible cause.
pub fn highlight(line: &str, style: &Style, theme: &Theme) -> String {
    if !style.enabled() {
        return line.to_string();
    }
    match runs(line) {
        Some(runs) => render(line, style, theme, &runs),
        None => line.to_string(),
    }
}

/// The non-plain byte ranges of `line`, in the order they appear, or `None`
/// when the line is not one this can read.
fn runs(line: &str) -> Option<Vec<Run>> {
    // A line editor asks about one line at a time. A caller handing over more
    // than that gets the whole thing plain, which is not a wrong answer so much
    // as no answer at all — and better than guessing where lines begin.
    if line.contains('\n') {
        return None;
    }
    // The rewritten line, which is the only one lexed, has the same number of
    // characters as the line as written, so every column it reports is a valid
    // index into this one's characters.
    let offsets = byte_offsets(line);
    // One pass, because the walk back over trailing whitespace below asks this
    // once per token, and asking the line itself would make a long line cost a
    // scan of itself per token — quadratic on exactly the input a benchmark
    // test exists to catch.
    let whitespace: Vec<bool> = line.chars().map(char::is_whitespace).collect();
    let chars = whitespace.len();
    let marked = mark_comments(line);
    let tokens: Vec<Token> = Lexer::tokenize(&marked.text).ok()?;

    // The start of each token, as an index into `line`'s characters, and the
    // token itself. `Eof` and `Newline` are not on the line the user can see,
    // so they carry no position worth painting.
    let mut starts: Vec<(usize, &Token)> = Vec::with_capacity(tokens.len());
    for token in &tokens {
        if matches!(token.kind, TokenKind::Eof | TokenKind::Newline) {
            continue;
        }
        starts.push((token.column.saturating_sub(1), token));
    }

    // A comment runs to the end of the line, so it is always the last thing on
    // it: nothing the lexer read can follow one. The marker positions are the
    // evidence of a rewritten `//`; a marker inside a text literal is the `//`
    // of a URL, not a comment, so those positions are skipped and the first
    // marker outside every string is where it began. Two adjacent `Not` tokens
    // the user typed are treated as a comment too, which is what `//` becomes
    // after the rewrite and keeps the editor's long-standing behaviour.
    let text_spans: Vec<(usize, usize)> = tokens
        .iter()
        .filter(|token| matches!(token.kind, TokenKind::Text(_)))
        .map(|token| {
            (
                token.column.saturating_sub(1),
                token.end_column.saturating_sub(1),
            )
        })
        .collect();
    let marker_at = marked.comments.iter().copied().find(|&at| {
        !text_spans
            .iter()
            .any(|&(start, end)| at >= start && at < end)
    });
    let bangs_at = starts
        .windows(2)
        .find(|pair| is_not(pair[0].1) && is_not(pair[1].1) && pair[1].0 == pair[0].0 + 1)
        .map(|pair| pair[0].0);
    let comment_at = match (marker_at, bangs_at) {
        (Some(marker), Some(bangs)) => Some(marker.min(bangs)),
        (marker, bangs) => marker.or(bangs),
    };
    if let Some(at) = comment_at {
        starts.retain(|(start, _)| *start < at);
    }

    let mut token_runs = Vec::new();
    for (index, (start, token)) in starts.iter().enumerate() {
        let Some(class) = class_of(token) else {
            continue;
        };
        // A token ends where the next one starts, and nowhere else: it is the
        // only end position the lexer can give. Trailing whitespace between the
        // two belongs to neither, so it is walked back off.
        let limit = comment_at.unwrap_or(chars);
        let mut end = starts.get(index + 1).map_or(limit, |(next, _)| *next);
        end = end.min(limit);
        while end > *start && whitespace[end - 1] {
            end -= 1;
        }
        if end <= *start {
            continue;
        }
        token_runs.push(Run {
            start: *offsets.get(*start)?,
            end: *offsets.get(end)?,
            kind: RunKind::Token(class),
        });
    }

    if let Some(at) = comment_at {
        let start = *offsets.get(at)?;
        if start < line.len() {
            token_runs.push(Run {
                start,
                end: line.len(),
                kind: RunKind::Token(TokenClass::Comment),
            });
        }
    }

    // Delimiters are not tokens the theme colours, so the matcher adds them
    // after the lexer has had its say. A delimiter inside a text literal can
    // sit under the string token — that is exactly what an interpolation brace
    // does — so the two layers are overlaid with the delimiter winning.
    let (pairs, unmatched) = delimiter_spans(line);
    // A line with any unmatched or mismatched delimiter is not balanced, so no
    // pair on it may be drawn as a valid match: every delimiter is an error.
    let matched_kind = if unmatched.is_empty() {
        RunKind::Matched
    } else {
        RunKind::Unmatched
    };
    let mut delimiter_runs = Vec::new();
    for pair in pairs {
        for offset in [pair.open, pair.close] {
            delimiter_runs.push(Run {
                start: offset,
                end: offset + 1,
                kind: matched_kind,
            });
        }
    }
    for delimiter in unmatched {
        delimiter_runs.push(Run {
            start: delimiter.offset,
            end: delimiter.offset + delimiter.delimiter.len_utf8(),
            kind: RunKind::Unmatched,
        });
    }
    Some(overlay(token_runs, delimiter_runs, line.len()))
}

/// Lays delimiter runs over token runs, one byte at a time, and coalesces the
/// result back into non-overlapping runs.
///
/// A delimiter is one ASCII byte and every token boundary is a character
/// boundary, so painting per byte can split a token but never a character. The
/// delimiter layer is applied second because it is the finer, more urgent one:
/// a bracket inside a string still has to show as a bracket.
fn overlay(token_runs: Vec<Run>, delimiter_runs: Vec<Run>, len: usize) -> Vec<Run> {
    let mut kinds: Vec<Option<RunKind>> = vec![None; len];
    for run in token_runs.iter().chain(delimiter_runs.iter()) {
        if run.start >= run.end || run.end > len {
            continue;
        }
        for slot in &mut kinds[run.start..run.end] {
            *slot = Some(run.kind);
        }
    }
    let mut runs = Vec::new();
    let mut at = 0usize;
    while at < len {
        let kind = kinds[at];
        let start = at;
        at += 1;
        while at < len && kinds[at] == kind {
            at += 1;
        }
        if let Some(kind) = kind {
            runs.push(Run {
                start,
                end: at,
                kind,
            });
        }
    }
    runs
}

/// The class the lexer put `token` in, or `None` when the theme has nothing to
/// say about it and the text is better left plain.
///
/// `token.word` is what settles the keywords rather than a hand-written list:
/// it is set by exactly the tokens the lexer read from [`crate::lexer::KEYWORDS`],
/// and it distinguishes the words that share a kind from the symbols that make
/// it — `mod` is a keyword, `%` is the same token and is an operator, and
/// neither needed a line here to say so.
fn class_of(token: &Token) -> Option<TokenClass> {
    if token.word.is_some() {
        return Some(TokenClass::Keyword);
    }
    match &token.kind {
        TokenKind::Text(_) => Some(TokenClass::Str),
        TokenKind::Number(_) => Some(TokenClass::Number),
        TokenKind::Identifier(name) => is_builtin(name).then_some(TokenClass::Builtin),
        TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::Mod
        | TokenKind::Not
        | TokenKind::Equal
        | TokenKind::NotEqual
        | TokenKind::Less
        | TokenKind::LessEqual
        | TokenKind::Greater
        | TokenKind::GreaterEqual => Some(TokenClass::Operator),
        _ => None,
    }
}

/// The classes a theme needs, drawn from the standard library's own name table
/// so a builtin cannot be one colour today and another tomorrow.
fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

fn is_not(token: &Token) -> bool {
    matches!(token.kind, TokenKind::Not)
}

/// The byte offset of every character in `line`, plus the end of it, so a
/// column the lexer reported can be turned into a slice boundary without
/// walking the line once per token.
fn byte_offsets(line: &str) -> Vec<usize> {
    let mut offsets: Vec<usize> = line.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(line.len());
    offsets
}

/// `line` with each run painted, and nothing else changed.
///
/// A run whose class the theme has no colour for is copied across unaltered,
/// which is why a theme is allowed to be incomplete.
fn render(line: &str, style: &Style, theme: &Theme, runs: &[Run]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    for run in runs {
        // Overlapping or out-of-order runs would be a bug in `runs`, not
        // something to draw: skipping one leaves the text readable.
        if run.start < at || run.end > line.len() || run.end <= run.start {
            continue;
        }
        out.push_str(&line[at..run.start]);
        let text = &line[run.start..run.end];
        let role = match run.kind {
            RunKind::Token(class) => theme.role(class),
            RunKind::Matched => Some(Paint::Dim),
            RunKind::Unmatched => Some(Paint::Error),
        };
        match role {
            Some(role) => out.push_str(&style.paint(role, text)),
            None => out.push_str(text),
        }
        at = run.end;
    }
    out.push_str(&line[at.min(line.len())..]);
    out
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        delimiter_pairs, delimiter_spans, highlight, mark_comments, DelimiterError, DelimiterPair,
        UnmatchedDelimiter,
    };
    use crate::lexer::Lexer;
    use crate::repl::style::{Paint, Style, Theme, TokenClass};

    /// Colour on, which is the only way an escape-code assertion runs at all:
    /// tests cannot make stdout a terminal.
    fn on() -> Style {
        Style::forced(true)
    }

    /// `painted` — the escape sequence a role is wrapped in — with its text.
    fn painted(role: Paint, text: &str) -> String {
        on().paint(role, text)
    }

    /// What the line looks like with every escape sequence removed, which is
    /// the property the whole module exists to keep.
    fn strip(coloured: &str) -> String {
        let mut plain = String::new();
        let mut chars = coloured.chars();
        while let Some(ch) = chars.next() {
            if ch != '\u{1b}' {
                plain.push(ch);
                continue;
            }
            // Skip `ESC [ … m`, which is every sequence this emits.
            for skipped in chars.by_ref() {
                if skipped == 'm' {
                    break;
                }
            }
        }
        plain
    }

    /// The escape sequence a role opens a run with, which every coloured run
    /// emits exactly once.
    fn prefix(role: Paint) -> String {
        let wrapped = on().paint(role, "");
        wrapped
            .strip_suffix("\u{1b}[0m")
            .unwrap_or(&wrapped)
            .to_string()
    }

    /// How many runs on `line` take `role`.
    fn count_painted(line: &str, role: Paint) -> usize {
        highlight(line, &on(), &Theme::standard())
            .matches(&prefix(role))
            .count()
    }

    #[test]
    fn a_keyword_and_a_string_each_take_their_own_colour() {
        let line = "say \"hi\"";
        let coloured = highlight(line, &on(), &Theme::standard());

        assert_eq!(
            strip(&coloured),
            line,
            "the drawn line reads exactly as it was typed once the colour is taken off"
        );
        assert!(
            coloured.contains(&painted(Paint::Keyword, "say")),
            "`say` is a reserved word and takes the keyword colour, got {}",
            coloured.escape_debug()
        );
        assert!(
            coloured.contains(&painted(Paint::Str, "\"hi\"")),
            "a string literal takes the string colour, quotes and all, got {}",
            coloured.escape_debug()
        );
        assert_eq!(
            count_painted(line, Paint::Keyword),
            1,
            "only `say` is a keyword on this line"
        );
    }

    #[test]
    fn a_line_the_lexer_rejects_comes_back_plain_and_byte_identical() {
        // An unterminated string is the commonest half-typed line there is,
        // and it is the one the editor most wants to colour.
        let line = "say \"hi";
        assert!(
            Lexer::tokenize(line).is_err(),
            "the line under test must be one the lexer actually rejects, or this proves nothing"
        );

        let coloured = highlight(line, &on(), &Theme::standard());
        assert_eq!(
            coloured, line,
            "a line the lexer rejects is drawn plain, so nothing can colour a program that runs"
        );
        assert!(
            !coloured.contains('\u{1b}'),
            "and plain means no escape sequences at all, got {}",
            coloured.escape_debug()
        );
    }

    #[test]
    fn an_unexpected_character_is_also_a_failure_rather_than_a_colour() {
        // The other shape of rejection: no string to be unterminated, just a
        // character the language has no token for.
        let line = "say \u{1}";
        assert!(
            Lexer::tokenize(line).is_err(),
            "a control character has no token, so the lexer must refuse it"
        );
        assert_eq!(
            highlight(line, &on(), &Theme::standard()),
            line,
            "and an unexpected character leaves the line plain"
        );
    }

    #[test]
    fn numbers_comments_and_builtins_are_told_apart() {
        let theme = Theme::standard();
        let on = on();

        assert!(
            highlight("set total to 42", &on, &theme).contains(&painted(Paint::Number, "42")),
            "a numeric literal takes the number colour"
        );
        assert!(
            highlight("set total to 42", &on, &theme).contains(&painted(Paint::Keyword, "set")),
            "and `set` is still a keyword on the same line"
        );
        assert!(
            highlight("set x to uppercase(\"a\")", &on, &theme)
                .contains(&painted(Paint::Builtin, "uppercase")),
            "a standard-library name takes the builtin colour"
        );
        assert!(
            highlight("set x to total + 1", &on, &theme).contains(&painted(Paint::Operator, "+")),
            "an operator takes the operator colour"
        );

        // `//` is not a token — the lexer skips comments — so this colour comes
        // from somewhere other than the token stream.
        let commented = highlight("set x to 1 // the answer", &on, &theme);
        assert!(
            commented.contains(&painted(Paint::Comment, "// the answer")),
            "a comment to the end of the line takes the comment colour, got {}",
            commented.escape_debug()
        );
        assert_eq!(
            strip(&commented),
            "set x to 1 // the answer",
            "and the comment is still every character the user typed"
        );
    }

    #[test]
    fn a_slash_inside_a_string_is_text_and_not_a_comment() {
        let line = "set url to \"http://example.com\"";
        let coloured = highlight(line, &on(), &Theme::standard());

        assert!(
            !coloured.contains(&painted(Paint::Comment, "//")),
            "a `//` inside a string literal is part of the string, not a comment"
        );
        assert!(
            coloured.contains(&painted(Paint::Str, "\"http://example.com\"")),
            "and the whole literal stays one string-coloured run, got {}",
            coloured.escape_debug()
        );
    }

    #[test]
    fn colour_off_returns_the_line_untouched() {
        let line = "say \"hi\"";
        let off = Style::forced(false);

        assert_eq!(
            highlight(line, &off, &Theme::standard()),
            line,
            "a session with colour off gets the line back exactly, not a stripped copy of it"
        );
        assert!(
            !highlight(line, &off, &Theme::standard()).contains('\u{1b}'),
            "and emits no escape sequence even though the theme would colour every token"
        );
    }

    #[test]
    fn a_multibyte_string_is_one_run_and_never_split() {
        // Each of these is more than one byte and more than one char, and a
        // colour run that started or ended mid-character would panic on the
        // slice or emit a broken escape sequence.
        for text in [
            "\"héllo\"",
            "\"日本語\"",
            "\"\u{1F600}\u{1F680}\"",
            "\"e\u{301}\u{332}\"",
        ] {
            let line = format!("say {text}");
            let coloured = highlight(&line, &on(), &Theme::standard());

            assert_eq!(
                strip(&coloured),
                line,
                "{text:?} reads back exactly once the colour is off"
            );
            assert!(
                coloured.contains(&painted(Paint::Str, text)),
                "{text:?} is coloured as one whole run rather than split, got {}",
                coloured.escape_debug()
            );
            // Two runs on every one of these lines — `say` and the string — and
            // each run emits an opening and a closing escape, so four escapes
            // in total. More would mean a run was split, which is the bug.
            assert_eq!(
                coloured.matches('\u{1b}').count(),
                4,
                "{text:?} is drawn as two whole runs and nothing else, got {}",
                coloured.escape_debug()
            );
        }
    }

    #[test]
    fn edge_an_empty_line_is_plain_and_costs_nothing() {
        let line = "";
        assert_eq!(
            highlight(line, &on(), &Theme::standard()),
            "",
            "there is nothing on an empty line to colour"
        );
        assert!(
            !highlight(line, &on(), &Theme::standard()).contains('\u{1b}'),
            "and an empty line is drawn without a stray escape sequence"
        );
    }

    #[test]
    fn edge_a_line_that_is_only_whitespace_is_left_where_it_is() {
        for line in ["   ", "\t", "\u{00A0}\u{3000}"] {
            assert_eq!(
                highlight(line, &on(), &Theme::standard()),
                line,
                "a line of nothing but spaces is drawn exactly as typed"
            );
        }
    }

    #[test]
    fn edge_a_theme_missing_a_class_leaves_its_tokens_plain() {
        // A theme is the part a user replaces, so a hole in one is ordinary.
        // `TokenClass::Str` is the hole here; everything else still paints.
        let theme = Theme::standard().without(TokenClass::Str);
        let line = "set greeting to \"hi\"";

        let coloured = highlight(line, &on(), &theme);
        assert_eq!(
            strip(&coloured),
            line,
            "a theme with a hole still draws every character it was given"
        );
        assert!(
            !coloured.contains(&painted(Paint::Str, "\"hi\"")),
            "the class the theme has nothing to say about is left plain"
        );
        assert!(
            coloured.contains(&painted(Paint::Keyword, "set")),
            "and the classes it does have an opinion about are unaffected"
        );
        assert_eq!(
            theme.role(TokenClass::Str),
            None,
            "which is exactly what `role` reports for the class that was removed"
        );
        assert_eq!(
            Theme::standard().role(TokenClass::Comment),
            Some(Paint::Comment),
            "and the shipped theme has an opinion about every class it lists"
        );
    }

    #[test]
    fn edge_a_ten_kilobyte_line_is_highlighted_without_blowing_up() {
        let style = on();
        let theme = Theme::standard();

        // Two shapes on one line, because they fail in different ways. One very
        // long identifier is a single token the lexer walks once; several
        // thousand small ones are several thousand tokens, each one walking back
        // over the whitespace behind it — which is the loop that turns linear
        // work into quadratic the moment anything on it scans the line.
        let one_token = format!("say {}", "x".repeat(10_000));
        let many_tokens: String = (0..1_000)
            .map(|n| format!("set v{n} to {n} "))
            .collect::<String>()
            .trim_end()
            .to_string();

        for line in [&one_token, &many_tokens] {
            let started = Instant::now();
            let coloured = highlight(line, &style, &theme);
            let spent = started.elapsed();

            assert_eq!(strip(&coloured), *line, "the line reads back exactly");
            assert!(
                spent < Duration::from_millis(500),
                "a {} byte line took {spent:?}, which is quadratic behaviour rather than fast",
                line.len()
            );
        }
        assert!(
            many_tokens.len() > 10_000,
            "the many-token line is meant to be the larger of the two, got {} bytes",
            many_tokens.len()
        );
    }

    #[test]
    fn two_thousand_lines_of_real_code_highlight_in_under_a_second() {
        let source = include_str!("../../bootstrap/compiler.rbl");
        let lines: Vec<&str> = source.lines().collect();
        assert!(
            !lines.is_empty(),
            "the bootstrap compiler is what this benchmarks, and it is not empty"
        );

        let mut corpus: Vec<&str> = Vec::with_capacity(2000);
        while corpus.len() < 2000 {
            corpus.extend(lines.iter().copied());
        }
        corpus.truncate(2000);

        let started = Instant::now();
        let mut painted = 0usize;
        for line in &corpus {
            painted += highlight(line, &on(), &Theme::standard()).len();
        }
        let spent = started.elapsed();

        assert!(
            painted > 0,
            "the corpus produced no output at all, so the timing below means nothing"
        );
        assert!(
            spent < Duration::from_secs(1),
            "2000 lines of the bootstrap compiler took {spent:?}, which is over the budget"
        );
    }

    #[test]
    fn the_marked_line_is_the_same_length_so_every_column_still_lands() {
        // The whole trick rests on this: the rewritten line has to be exactly
        // as many characters as the line as written, or every position the
        // lexer reports would point somewhere else in it.
        for line in [
            "say \"hi\"",
            "set url to \"http://example.com\" // where",
            "//",
            "///",
            "/",
            "say 1 / 2",
            "say !!",
            "// // //",
        ] {
            let marked = mark_comments(line);
            assert_eq!(
                marked.text.chars().count(),
                line.chars().count(),
                "{line:?} must survive the rewrite at the same length"
            );
            assert_eq!(
                marked.text.len(),
                line.len(),
                "{line:?} must survive the rewrite at the same byte length"
            );
        }
        let marked = mark_comments("set url to \"http://example.com\" // where");
        assert_eq!(
            marked.text, "set url to \"http:!!example.com\" !! where",
            "a `//` is rewritten wherever it stands, including inside a string"
        );
        assert_eq!(
            marked.comments,
            vec![17, 32],
            "and each rewrite is recorded where it began, in characters"
        );
    }

    #[test]
    fn edge_a_bare_bang_is_an_operator_and_a_doubled_one_is_a_comment() {
        // `!` is the operator and `!!` is what a `//` is rewritten to, so this
        // is where the rewrite could be confused for something the user typed.
        let theme = Theme::standard();
        let on = on();

        assert!(
            highlight("say not true", &on, &theme).contains(&painted(Paint::Keyword, "not")),
            "the word `not` is a keyword"
        );
        assert!(
            !highlight("say not true", &on, &theme).contains(&painted(Paint::Comment, "not")),
            "and is not mistaken for the start of a comment"
        );
        assert!(
            highlight("say !!", &on, &theme).contains(&painted(Paint::Comment, "!!")),
            "two bangs in a row are a comment, exactly as two slashes are"
        );
        assert!(
            highlight("set ok to yes", &on, &theme).contains(&painted(Paint::Keyword, "yes")),
            "`yes` is a keyword token and is coloured as one"
        );
        assert!(
            highlight("set r to 5 mod 2", &on, &theme).contains(&painted(Paint::Keyword, "mod")),
            "and `mod` is a keyword even though `%` is the same token"
        );
        assert!(
            highlight("set r to 5 % 2", &on, &theme).contains(&painted(Paint::Operator, "%")),
            "while the symbol that makes the same token is an operator"
        );
    }

    /// The matcher pairs an outer `()` with an inner `[]` and reports the byte
    /// offsets the painter needs, sorted so the outer pair comes first.
    #[test]
    fn a_matching_pair_of_delimiters_comes_back_with_its_offsets() {
        assert_eq!(
            delimiter_pairs("(a [b])").expect("the line balances"),
            vec![
                DelimiterPair { open: 0, close: 6 },
                DelimiterPair { open: 3, close: 5 },
            ]
        );
    }

    /// A bracket in a string is text, and a bracket after a `//` is a comment:
    /// neither is a delimiter for the matcher, however unbalanced it looks.
    #[test]
    fn edge_brackets_inside_strings_and_comments_are_not_delimiters() {
        let line = r#"say "([)]" here ([1])"#;
        assert_eq!(
            delimiter_pairs(line).expect("the real brackets balance"),
            vec![
                DelimiterPair {
                    open: 16,
                    close: 20
                },
                DelimiterPair {
                    open: 17,
                    close: 19
                },
            ],
            "the brackets inside the quotes are text, not delimiters"
        );
        assert_eq!(
            delimiter_pairs("say (1) // )").expect("the close is outside the comment"),
            vec![DelimiterPair { open: 4, close: 6 }]
        );
        assert!(
            delimiter_pairs("say (1 // )").is_err(),
            "a close bracket inside a comment does not close the bracket before it"
        );
    }

    /// Offsets are bytes, not columns: a wide character before a bracket must
    /// not shift the span onto the wrong bytes of the line.
    #[test]
    fn edge_delimiter_offsets_are_byte_offsets_after_a_wide_character() {
        let line = "say é([x])";
        assert_eq!(
            delimiter_pairs(line).expect("the line balances"),
            vec![
                DelimiterPair { open: 6, close: 10 },
                DelimiterPair { open: 7, close: 9 },
            ],
            "`é` is two bytes, so the `(` starts at byte six"
        );
    }

    /// A delimiter with no partner is a failure the caller can report, and the
    /// unmatched side is named with the byte it stands at.
    #[test]
    fn edge_unmatched_and_mismatched_delimiters_are_reported() {
        assert!(delimiter_pairs("set x to (1").is_err(), "an unclosed `(`");
        assert!(delimiter_pairs("set x to 1)").is_err(), "a stray `)`");
        assert_eq!(
            delimiter_pairs("([)]"),
            Err(DelimiterError::UnmatchedClose {
                offset: 2,
                delimiter: ')'
            }),
            "the closer where the mismatch happens is reported, not the opener below it"
        );

        let (pairs, unmatched) = delimiter_spans("set x to (1");
        assert!(pairs.is_empty());
        assert_eq!(
            unmatched,
            vec![UnmatchedDelimiter {
                offset: 9,
                delimiter: '('
            }]
        );
    }

    /// Braces are delimiters too: the parser builds record literals out of
    /// them, so an unclosed `{` is as much a half-typed line as an unclosed
    /// `(`. The nested line exercises all three pairs at once.
    #[test]
    fn braces_are_delimiters_like_parens_and_brackets() {
        assert_eq!(
            delimiter_pairs("{ [ ( ) ] }").expect("the line balances"),
            vec![
                DelimiterPair { open: 0, close: 10 },
                DelimiterPair { open: 2, close: 8 },
                DelimiterPair { open: 4, close: 6 },
            ]
        );
        assert_eq!(
            delimiter_pairs("set r to { x: 1"),
            Err(DelimiterError::UnmatchedOpen {
                offset: 9,
                delimiter: '{'
            }),
            "an unclosed record brace is flagged"
        );
        assert_eq!(
            delimiter_pairs("set r to 1 }"),
            Err(DelimiterError::UnmatchedClose {
                offset: 11,
                delimiter: '}'
            }),
            "a stray closing brace is flagged"
        );
    }

    /// The same three delimiters are painted the same way, including the two
    /// brace cases that used to be invisible.
    #[test]
    fn braces_are_painted_dim_when_matched_and_errors_when_not() {
        let theme = Theme::standard();
        let on = on();

        let balanced = highlight("set r to { x: [1] }", &on, &theme);
        assert!(balanced.contains(&painted(Paint::Dim, "{")));
        assert!(balanced.contains(&painted(Paint::Dim, "}")));
        assert_eq!(strip(&balanced), "set r to { x: [1] }");

        let unclosed = highlight("set r to { x: 1", &on, &theme);
        assert!(
            unclosed.contains(&painted(Paint::Error, "{")),
            "the `{{` that never closes is flagged, got {}",
            unclosed.escape_debug()
        );
        assert_eq!(strip(&unclosed), "set r to { x: 1");

        let stray = highlight("set r to 1 }", &on, &theme);
        assert!(
            stray.contains(&painted(Paint::Error, "}")),
            "the `}}` with nothing opening it is flagged, got {}",
            stray.escape_debug()
        );
        assert_eq!(strip(&stray), "set r to 1 }");
    }

    /// Balanced delimiters are drawn dim and an unmatched one is drawn as the
    /// error it is, with the visible text unchanged in both cases.
    #[test]
    fn matched_delimiters_are_dim_and_unmatched_ones_are_errors() {
        let theme = Theme::standard();
        let on = on();

        let balanced = highlight("say (1 + 2)", &on, &theme);
        assert!(balanced.contains(&painted(Paint::Dim, "(")));
        assert!(balanced.contains(&painted(Paint::Dim, ")")));
        assert_eq!(strip(&balanced), "say (1 + 2)");

        let unbalanced = highlight("say (1 + 2", &on, &theme);
        assert!(
            unbalanced.contains(&painted(Paint::Error, "(")),
            "the `(` that never closes is flagged, got {}",
            unbalanced.escape_debug()
        );
        assert_eq!(strip(&unbalanced), "say (1 + 2");
    }

    /// A `{…}` inside a text literal is interpolation, so its own braces and
    /// the brackets written inside it are delimiters rather than string text.
    #[test]
    fn braces_inside_text_open_code_for_the_brackets_inside_them() {
        assert_eq!(
            delimiter_pairs(r#"say "{[1]}""#).expect("the interpolation balances"),
            vec![
                DelimiterPair { open: 5, close: 9 },
                DelimiterPair { open: 6, close: 8 },
            ],
            "the interpolation braces and the list brackets inside them both count"
        );
        assert!(
            delimiter_pairs(r#"say "{f(}""#).is_err(),
            "a half-typed `(` inside an interpolation is not silently balanced"
        );
        assert_eq!(
            delimiter_pairs(r#"say "{f(""#)
                .expect("an open brace with no close stays ordinary text"),
            Vec::new(),
            "an open brace that no close reaches is text, so the bracket beside it is text too"
        );
    }

    /// Interpolation is painted, not just matched: the brackets are drawn even
    /// though the whole literal is one string token, and a half-typed one shows
    /// the error colour.
    #[test]
    fn interpolation_brackets_are_painted_over_the_string_run() {
        let theme = Theme::standard();
        let on = on();

        let balanced = highlight(r#"say "{[1]}""#, &on, &theme);
        assert!(
            balanced.contains(&painted(Paint::Dim, "{[")),
            "the `[` inside interpolation takes the delimiter colour, got {}",
            balanced.escape_debug()
        );
        assert!(balanced.contains(&painted(Paint::Dim, "]}")));
        assert_eq!(strip(&balanced), r#"say "{[1]}""#);

        let half = highlight(r#"say "{[1}""#, &on, &theme);
        assert!(
            half.contains(&painted(Paint::Error, "{[")),
            "the `[` left open inside interpolation is flagged, got {}",
            half.escape_debug()
        );
        assert_eq!(strip(&half), r#"say "{[1}""#);
    }

    /// A line with any mismatch is not balanced, so no delimiter on it may be
    /// painted as a valid match — `([)]` draws all four as errors, not the
    /// inner `[]` as a dim success.
    #[test]
    fn a_mismatched_line_paints_every_delimiter_as_an_error() {
        let line = "([)]";
        let coloured = highlight(line, &on(), &Theme::standard());

        assert_eq!(
            count_painted(line, Paint::Dim),
            0,
            "an invalid line must not show a delimiter as matched, got {}",
            coloured.escape_debug()
        );
        assert_eq!(
            coloured,
            painted(Paint::Error, line),
            "all four delimiters on `([)]` are errors, got {}",
            coloured.escape_debug()
        );
        assert_eq!(strip(&coloured), line);
    }

    /// A line the lexer rejects still comes back plain even when it holds an
    /// unmatched delimiter: colour is only ever a view of a line that lexes.
    #[test]
    fn a_rejected_line_with_a_delimiter_stays_plain() {
        let line = "say (\"abc";
        assert!(
            Lexer::tokenize(line).is_err(),
            "the unterminated string must make the line one the lexer rejects"
        );
        let coloured = highlight(line, &on(), &Theme::standard());
        assert_eq!(
            coloured, line,
            "an unmatched `(` does not override the plain-on-reject rule"
        );
        assert!(
            !coloured.contains('\u{1b}'),
            "and plain means no escape sequences at all, got {}",
            coloured.escape_debug()
        );
    }

    /// The highlighter keeps its long-standing reading of two adjacent bangs
    /// as a comment: a user can type `!!` where a `//` would be, and the rest
    /// of the line still ends up in the comment colour.
    #[test]
    fn edge_two_bangs_still_mark_the_rest_of_the_line_as_a_comment() {
        let line = "set x to 1 !! note";
        let coloured = highlight(line, &on(), &Theme::standard());
        assert!(
            coloured.contains(&painted(Paint::Comment, "!! note")),
            "two bangs start a comment that runs to the end of the line, got {}",
            coloured.escape_debug()
        );
        assert_eq!(strip(&coloured), line);
    }

    /// A close with nothing open is the other side of the balance rule, and it
    /// must be a value the caller can match on rather than a panic.
    #[test]
    fn edge_a_close_without_an_open_is_an_unmatched_close_error() {
        assert!(
            delimiter_pairs(")").is_err(),
            "a stray close must be a failure rather than a balanced line"
        );
        assert_eq!(
            delimiter_pairs(")"),
            Err(DelimiterError::UnmatchedClose {
                offset: 0,
                delimiter: ')',
            })
        );
        assert_eq!(
            delimiter_spans(")"),
            (
                Vec::new(),
                vec![UnmatchedDelimiter {
                    offset: 0,
                    delimiter: ')',
                }],
            )
        );
    }

    /// A quote escaped inside a text literal does not end it, so a bracket
    /// written after that escaped quote is still text and not a delimiter.
    #[test]
    fn edge_an_escaped_quote_keeps_brackets_after_it_inside_the_text() {
        let line = r#"say "a \" ( b""#;
        assert_eq!(
            delimiter_pairs(line).expect("the escaped quote does not end the text"),
            Vec::new(),
            "the `(` after the escaped quote is still inside the string"
        );
    }
}
