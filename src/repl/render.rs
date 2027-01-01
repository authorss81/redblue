//! Three ways to print one value: an indented structure, JSON, and a table.
//!
//! The REPL used to have exactly one shape for every value it printed — the
//! single-line `Display` — so a two-hundred-element list, a nested record and
//! a list of records all came out as one unreadable line, and there was no way
//! to ask for JSON or for columns. Ipp ships exactly this trio (`.pretty`,
//! `.json`, `.table`) because looking at data is REPL-native work.
//!
//! None of the three is a second rendering of the value. They all reuse the
//! rendering the language already has — the JSON writer behind `json.stringify`
//! and the single-line `Display` — and only reflow it. So a value printed as
//! JSON here is the same document `json.stringify` writes, for every value
//! JSON can hold, and a table cell holds what `say` would have printed for
//! that value, escaped so that a terminal cannot be mangled by it.
//!
//! Two things are this module's own, and both of them are refusals rather
//! than renderings. A value nested past [`MAX_RENDER_DEPTH`] is refused by
//! every renderer, the same way, because a printer that follows a value a
//! hundred thousand levels deep is a hundred thousand stack frames — and a
//! stack overflow in Rust is a fatal abort, not a catchable panic, so the
//! session dies instead of answering. And a value JSON has no literal for — a
//! function, a builtin, an object — is refused by `.json` rather than written
//! as the `null` that means "nothing"; `.pretty` shows those three the way
//! the language writes them.
//!
//! The three are pure functions over a [`Value`], so each can be tested
//! without a REPL, a terminal or a session.

use crate::value::{Value, ValueKind};

/// How many spaces one level of nesting is indented by.
///
/// Two, because that is what every JSON pretty-printer in the world uses and
/// because a wider indent pushes the right-hand edge of a table off the screen
/// sooner.
const INDENT: usize = 2;

/// The deepest nesting any of the three renderers will follow.
///
/// The same budget the parser allows a source expression
/// ([`crate::parser::MAX_NESTING_DEPTH`]): a value deeper than that can only
/// have been built at runtime, by a function that returns a list holding a
/// list holding a list, and the printer refuses it with a message rather than
/// recursing further than the stack can be trusted to hold.
///
/// One budget for all three, because a renderer that shows a value another one
/// cannot is a renderer that kills the process: a stack overflow in Rust is a
/// fatal abort, not a catchable panic, so the session dies instead of
/// answering.
pub const MAX_RENDER_DEPTH: usize = 64;

/// The value as JSON, on one line.
///
/// The language's own writer — the one behind `json.stringify` — so a document
/// printed here is the document a program would produce, escapes and all, for
/// every value JSON can hold. `nothing` is `null`, and a number that is not
/// finite is `null` as well: JSON has no literal for one.
///
/// `Err` in two cases, both of them a refusal to write a lie:
///
/// - a value nested past [`MAX_RENDER_DEPTH`], which no document can hold;
/// - a function, a builtin or an object, for which JSON has no literal.
///   `null` is what the language's writer gives them, and `null` says
///   "nothing" — about a value that is not nothing.
pub fn json(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_json(value, 0, &mut out)?;
    Ok(out)
}

/// Writes `value` into `out` as JSON, on one line.
///
/// The same document [`crate::runtime::json_stringify`] writes, and the same
/// way: a list as `[a, b]`, a record as `{"a": 1, "b": 2}`, a text escaped by
/// the language's own escaper. Only the depth budget and the refusal for a
/// value JSON cannot hold are this module's own.
fn write_json(value: &Value, depth: usize, out: &mut String) -> Result<(), String> {
    if depth > MAX_RENDER_DEPTH {
        return Err(too_deep());
    }

    match (value).kind() {
        ValueKind::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json(item, depth + 1, out)?;
            }
            out.push(']');
        }
        ValueKind::Record(fields) => {
            out.push('{');
            for (index, (key, field)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&crate::runtime::json_escape_text(key));
                out.push_str(": ");
                write_json(field, depth + 1, out)?;
            }
            out.push('}');
        }
        // JSON has no literal for any of these three, and `null` is a lie
        // about them: `null` is what `nothing` is, and none of them is
        // nothing. So the document is refused rather than written wrong.
        ValueKind::Function(_) | ValueKind::Builtin(_) | ValueKind::Object(_) => {
            return Err(format!(
                "Error: JSON has no literal for a value of the kind `{}`, and `null` would \
                 say 'nothing' about a value that is not nothing.",
                value.type_name()
            ));
        }
        // Everything else — a number, a text, a yes/no, `nothing` — is a leaf,
        // and a leaf is written by the language's own JSON writer so that the
        // escaping is the escaping `json.stringify` uses.
        _ => out.push_str(&crate::runtime::json_stringify(value)?),
    }
    Ok(())
}

/// The refusal for a value nested past the renderers' budget.
///
/// One message for all three renderers, because the situation is one
/// situation: half a structure is worse than none.
fn too_deep() -> String {
    format!(
        "Error: this value nests more than {MAX_RENDER_DEPTH} levels deep, and there is \
         no way to show all of it."
    )
}

/// The value as an indented structure — one level of indentation per level of
/// nesting.
///
/// The same document [`json`] writes, laid out over several lines, so it reads
/// back through `json.parse` as the value it came from — except for the three
/// values JSON cannot hold, which are written the way the language writes
/// them (`<function f>`) rather than as the `null` JSON would give them.
pub fn pretty(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_pretty(value, 0, &mut out)?;
    Ok(out)
}

/// Writes `value` into `out`, indented `depth` levels.
///
/// `Err` rather than a truncated document: a value nested past
/// [`MAX_RENDER_DEPTH`] is refused outright, because half a structure is
/// worse than none — a reader cannot tell what was left out.
fn write_pretty(value: &Value, depth: usize, out: &mut String) -> Result<(), String> {
    if depth > MAX_RENDER_DEPTH {
        return Err(too_deep());
    }

    match (value).kind() {
        ValueKind::List(items) if !items.is_empty() => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                push_indent(depth + 1, out);
                write_pretty(item, depth + 1, out)?;
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(depth, out);
            out.push(']');
        }
        ValueKind::Record(fields) if !fields.is_empty() => {
            out.push_str("{\n");
            for (index, (key, field)) in fields.iter().enumerate() {
                push_indent(depth + 1, out);
                out.push_str(&crate::runtime::json_escape_text(key));
                out.push_str(": ");
                write_pretty(field, depth + 1, out)?;
                if index + 1 < fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(depth, out);
            out.push('}');
        }
        // A function, a builtin and an object have no JSON form, so they are
        // written the way the language writes them — `<function f>` — and not
        // as the `null` the JSON writer would give them. `null` is what
        // `nothing` is, and a function is not nothing: a display command that
        // answers "null" about a function is telling the reader a lie.
        ValueKind::Function(_) | ValueKind::Builtin(_) | ValueKind::Object(_) => {
            out.push_str(&value.to_string());
        }
        // Everything else — a number, a text, a yes/no, `nothing` — is a leaf,
        // and a leaf is written by the language's own JSON writer so that the
        // escaping is the escaping `json.stringify` uses.
        _ => out.push_str(&crate::runtime::json_stringify(value)?),
    }
    Ok(())
}

/// Pushes the indentation of `depth` levels.
fn push_indent(depth: usize, out: &mut String) {
    for _ in 0..depth * INDENT {
        out.push(' ');
    }
}

/// The list as a table: a header row naming the keys, and one row per record.
///
/// The keys are the union of the keys every record holds, in the order they
/// were first seen: a record that does not hold one of them leaves that cell
/// empty rather than failing, because a list of records that is not quite
/// uniform is still a list of records.
///
/// `Err` when the value is not a list of records — a table of what is not
/// tabular is not a table, and saying so is more useful than a header row
/// with no rows under it — and when a cell holds a value nested past
/// [`MAX_RENDER_DEPTH`], which no row can be drawn around.
pub fn table(value: &Value) -> Result<String, String> {
    let items = match (value).kind() {
        ValueKind::List(items) => items,
        other => {
            return Err(format!(
                "Error: .table needs a list of records, but this is a {}.",
                other.type_name()
            ))
        }
    };

    if items.is_empty() {
        return Ok("The list is empty: no rows, and no keys to name.\n".to_string());
    }

    for (index, item) in items.iter().enumerate() {
        if !matches!((item).kind(), ValueKind::Record(_)) {
            return Err(format!(
                "Error: .table needs a list of records, but item {} is a {}.",
                index + 1,
                item.type_name()
            ));
        }
    }

    let keys = keys_of(&items);
    // The header row is spelled the way the cells are: a key may hold a line
    // break, and a header row that broke in two would be a header row the
    // reader could not read.
    let mut rows: Vec<Vec<String>> = vec![keys.iter().map(|key| one_line(key)).collect()];
    for item in items.iter() {
        let mut row = Vec::with_capacity(keys.len());
        for key in &keys {
            row.push(cell_of(item, key)?);
        }
        rows.push(row);
    }

    Ok(layout(&rows))
}

/// The keys every record in `items` holds, in the order they were first seen.
fn keys_of(items: &[Value]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for item in items {
        if let ValueKind::Record(fields) = (item).kind() {
            for key in fields.keys() {
                if !keys.iter().any(|held| held == key) {
                    keys.push(key.clone());
                }
            }
        }
    }
    keys
}

/// The cell `key` has in `item`, or the empty string when `item` does not hold
/// it.
fn cell_of(item: &Value, key: &str) -> Result<String, String> {
    let ValueKind::Record(fields) = (item).kind() else {
        return Ok(String::new());
    };
    match fields.get(key) {
        Some(value) => Ok(one_line(&single_line(value)?)),
        None => Ok(String::new()),
    }
}

/// The value on one line, the way the language writes it.
///
/// The same shape [`crate::value::Value`]'s own `Display` writes — a list as
/// `[a, b]`, a record as `{a: 1}`, a function as `<function f>` — with the
/// renderers' depth budget on it.
///
/// The budget is the whole point: the `Display` this replaces follows the
/// value as deep as it goes, and a value built at runtime a hundred thousand
/// levels deep is walked by a hundred thousand stack frames, which in Rust is
/// a fatal abort rather than a catchable panic. A cell is a cell: a table
/// that cannot be drawn is a message, not a dead session.
fn single_line(value: &Value) -> Result<String, String> {
    single_line_at(value, 0)
}

/// The value on one line, `depth` levels down.
fn single_line_at(value: &Value, depth: usize) -> Result<String, String> {
    if depth > MAX_RENDER_DEPTH {
        return Err(too_deep());
    }

    match (value).kind() {
        ValueKind::List(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items.iter() {
                parts.push(single_line_at(item, depth + 1)?);
            }
            Ok(format!("[{}]", parts.join(", ")))
        }
        ValueKind::Record(fields) => {
            let mut parts = Vec::with_capacity(fields.len());
            for (key, field) in fields.iter() {
                parts.push(format!("{}: {}", key, single_line_at(field, depth + 1)?));
            }
            Ok(format!("{{{}}}", parts.join(", ")))
        }
        // A leaf is written by the language's own `Display`, so a cell holds
        // exactly what `say` would have printed for that value.
        leaf => Ok(leaf.to_string()),
    }
}

/// A cell that fits on one line.
///
/// A text may hold a newline, and a row that broke in two would be a row the
/// reader could not read: the line break is written as the two characters
/// `\n` instead, which is how the JSON writer spells it too.
///
/// And a text may hold anything else a terminal would act on — an escape
/// sequence that colours the rest of the row, a right-to-left override that
/// reorders it — so those characters are spelled out rather than written out:
/// what a terminal would mangle is written as the name of the character
/// instead of the character. The escaped form is also what the column is
/// padded by, so the padding counts the cells the terminal draws and not the
/// cells the escape sequence would have swallowed.
///
/// Only the characters a terminal acts on are escaped. A quote, an
/// apostrophe, a backslash, a combining mark and a letter of any script are
/// drawn as they are, and a cell that escaped them would show the reader a
/// character the value does not hold: the cell is what `say` would have
/// printed, and the only thing it may change is what the terminal would do
/// with it.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if mangles_the_terminal(c) => {
                out.push_str(&format!("\\u{{{:x}}}", c as u32));
            }
            _ => out.push(c),
        }
    }
    out
}

/// Whether `c` is a Unicode format character (`Cf`) that can hide or reorder
/// what is drawn around it.
///
/// `char::is_control` only covers `Cc`; a format character is drawn in no cell
/// but can still move the caret, reorder the text that follows, or take part in
/// a spoof. The zero-width joiner is deliberately excluded: it is the one
/// format character that belongs to a legitimate display cluster (an emoji
/// sequence), and [`crate::error::text_cells`] measures it with its base glyph.
fn is_format_control(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200C
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Whether `c` is a character a terminal acts on rather than draws.
///
/// The C0 and C1 controls — the escape byte among them — and the bidi and
/// zero-width marks: the ones that move the cursor, colour the rest of the
/// row, reorder what follows them, or take no room at all while still
/// changing what is around them.
///
/// The format ranges are the ones [`crate::error::text_cells`] counts as zero
/// wide, plus the bidi isolates: a mark that is drawn in no cell is still
/// drawn, and a row it reorders is a row the reader cannot read. The line and
/// paragraph separators are included because they split the row the frame is
/// drawn around, and the joiner because a table cell has no cluster to keep.
fn mangles_the_terminal(c: char) -> bool {
    c.is_control() || matches!(c, '\u{200D}' | '\u{2028}' | '\u{2029}') || is_format_control(c)
}

/// Whether `c` must be spelled out before a card draws the text around it.
///
/// The card keeps a legitimate emoji joiner so a ZWJ sequence stays one glyph,
/// but every other control or format character is escaped just as a table cell
/// escapes it: a bidi override the card leaves raw can reorder the frame the
/// card exists to keep square.
fn mangles_the_card(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || is_format_control(c)
}

/// Lays `rows` out in columns, each as wide as its widest cell.
///
/// The width of a cell is the width a terminal draws it — a wide character is
/// two cells, a combining mark is none — so a column of CJK text lines up
/// with a column of ASCII text instead of drifting one cell per character.
fn layout(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0usize; columns];
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            let width = crate::error::text_cells(cell);
            if width > widths[index] {
                widths[index] = width;
            }
        }
    }

    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        // Where the content of the row ends: the byte after the last cell
        // that holds something. Everything past it is the layout's own.
        let mut content_end = 0;
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            if !cell.is_empty() {
                content_end = line.len();
            }
            // The last column is not padded: the padding is the layout's own,
            // and the layout's own padding belongs between two columns, not
            // after the last one.
            if index + 1 < row.len() {
                for _ in 0..widths[index] - crate::error::text_cells(cell) {
                    line.push(' ');
                }
            }
        }
        // What is dropped is the padding the layout added and the content
        // never brought: a row whose last cell is empty ends in the column
        // separator and the padding before it. What is kept is the content's
        // own trailing spaces, in the last column as much as in any other —
        // the same value must not be printed two different ways depending on
        // where it sat.
        out.push_str(without_layout_padding(&line, content_end));
        out.push('\n');
    }
    out
}

/// The line without the padding the layout added at its end.
///
/// `content_end` is where the content of the row ends: the byte after the
/// last cell that holds something. Everything past it is the layout's own —
/// the padding of the last column that holds a cell, and the separator that
/// follows it — and the layout's own whitespace is the layout's to drop.
///
/// The content's own trailing spaces are content, and they are kept wherever
/// they sit: in the last column as much as in any other, and in a column
/// that is followed by an empty cell as much as in one that is not. A row
/// whose last cell is empty ends in the separator and the padding before it,
/// and dropping that must not take the previous column's own trailing spaces
/// with it: the same value must not be printed two different ways depending
/// on where it sat.
fn without_layout_padding(line: &str, content_end: usize) -> &str {
    &line[..content_end]
}

/// The narrowest card the renderer will draw.
///
/// A frame needs two corners and two spaces of content; below this a card would
/// have to drop a border to fit, and a card without a border is not a card.
pub const MIN_CARD_WIDTH: usize = 7;

/// Which glyphs a card's frame is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardFrame {
    /// Rounded box-drawing corners and solid rules.
    Unicode,
    /// `+`, `-` and `|`, for a terminal whose font cannot draw the above.
    Ascii,
}

impl CardFrame {
    /// Top-left, top-right, bottom-left, bottom-right, horizontal, vertical.
    fn glyphs(self) -> [char; 6] {
        match self {
            CardFrame::Unicode => [
                '\u{256D}', '\u{256E}', '\u{2570}', '\u{256F}', '\u{2500}', '\u{2502}',
            ],
            CardFrame::Ascii => ['+', '+', '+', '+', '-', '|'],
        }
    }

    /// The marker appended to a line that does not fit.
    ///
    /// The ASCII frame keeps its promise to a terminal that cannot draw the
    /// box-drawing glyphs: its truncation marker is ASCII too.
    fn ellipsis(self) -> &'static str {
        match self {
            CardFrame::Unicode => "…",
            CardFrame::Ascii => "...",
        }
    }
}

/// The physical rows a terminal draws for `body`.
///
/// A body entry is not necessarily one row: a text value carries its own
/// newlines verbatim, so `set s to "a\nb"` puts a line break in the middle of
/// what the card treats as a cell. Framing that entry as a single row would
/// leave the extra line without a border and move the bottom rule down with it,
/// so each entry is split on `\n`, `\r` and `\r\n` before it is framed.
fn physical_rows(body: &[String]) -> Vec<String> {
    let mut rows = Vec::new();
    for line in body {
        let bytes = line.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\n' || bytes[i] == b'\r' {
                rows.push(line[start..i].to_string());
                if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            i += 1;
        }
        rows.push(line[start..].to_string());
    }
    rows
}

/// The tab stops a terminal uses, in cells.
const TAB_WIDTH: usize = 8;

/// A line rewritten so that every character it holds is drawn in the cells the
/// card measures.
///
/// A tab is not one cell: the terminal advances the caret to its next tab stop,
/// so a card that counts it as one draws its right edge at the wrong column.
/// The tab is expanded to the spaces it would have moved over, relative to the
/// current column, and no raw tab is left for the terminal to act on. The
/// column is advanced by whole display clusters, so a tab after an emoji
/// sequence starts from the two cells the terminal draws rather than the sum of
/// the sequence's codepoints.
///
/// Every other control character or format character is spelled out rather than
/// written out, the same way a table cell spells one out: an escape sequence
/// that colours the rest of the row, or a bidi override that reorders it, would
/// otherwise move through the card untouched while the width counted it as
/// nothing. The one exception is the zero-width joiner inside a wide cluster:
/// it is what holds an emoji sequence together, so it stays raw there and is
/// escaped everywhere else.
fn display_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut column = 0usize;
    let mut start = 0;
    while start < line.len() {
        let first = line[start..]
            .chars()
            .next()
            .expect("start is a character boundary");
        if first == '\t' {
            let advance = TAB_WIDTH - (column % TAB_WIDTH);
            for _ in 0..advance {
                out.push(' ');
            }
            column += advance;
            start += first.len_utf8();
            continue;
        }

        let end = crate::error::cluster_end(line, start);
        let cluster = &line[start..end];
        let mut buffer = [0u8; 4];
        let first_cells = crate::error::text_cells(first.encode_utf8(&mut buffer));
        let keeps_joiner =
            first != '\u{200D}' && (first_cells >= 2 || cluster.contains('\u{FE0F}'));
        let escapes = |c: char| mangles_the_card(c) || (c == '\u{200D}' && !keeps_joiner);
        if cluster.chars().any(escapes) {
            let mut segment = String::new();
            for c in cluster.chars() {
                if escapes(c) {
                    if !segment.is_empty() {
                        column += crate::error::text_cells(&segment);
                        out.push_str(&segment);
                        segment.clear();
                    }
                    let escaped = format!("\\u{{{:x}}}", c as u32);
                    column += crate::error::text_cells(&escaped);
                    out.push_str(&escaped);
                } else {
                    segment.push(c);
                }
            }
            if !segment.is_empty() {
                column += crate::error::text_cells(&segment);
                out.push_str(&segment);
            }
        } else {
            column += crate::error::text_cells(cluster);
            out.push_str(cluster);
        }
        start = end;
    }
    out
}

/// A titled frame around `body`, drawn to `width` terminal cells.
///
/// The title is plain text and is deliberately not painted: the renderer
/// measures and truncates it by the cells a terminal draws, and an ANSI
/// sequence is neither text nor width. A caller that wants a coloured title
/// should paint the finished card, not hand this function an escape sequence.
///
/// The width is a hard bound: a line wider than the card is truncated, and a
/// card narrower than [`MIN_CARD_WIDTH`] is widened to it, because a frame with
/// no room for its own corners is not drawable. Every line is measured by the
/// cells a terminal draws — a CJK glyph is two cells, a combining mark is none
/// — so the right edge stays a straight column in front of a mixed-script body.
pub fn card_with(title: &str, body: &[String], width: usize, frame: CardFrame) -> Vec<String> {
    let body: Vec<String> = physical_rows(body)
        .iter()
        .map(|line| display_line(line))
        .collect();
    let title = display_line(title);
    let [top_left, top_right, bottom_left, bottom_right, horizontal, vertical] = frame.glyphs();
    let ellipsis = frame.ellipsis();
    let total = width.max(MIN_CARD_WIDTH);
    let inner = total - 2;
    let content = inner.saturating_sub(2);

    let (title_kept, title_cells) = take_cells(&title, inner.saturating_sub(3), ellipsis);
    let (label, label_cells) = if title.is_empty() {
        (String::new(), 0)
    } else {
        (format!(" {} ", title_kept), title_cells + 2)
    };

    let used = 1 + label_cells;
    let fill = inner.saturating_sub(used);
    let mut top = String::new();
    top.push(top_left);
    top.push(horizontal);
    top.push_str(&label);
    for _ in 0..fill {
        top.push(horizontal);
    }
    top.push(top_right);

    let mut lines = Vec::with_capacity(body.len() + 2);
    lines.push(top);
    for line in &body {
        let mut row = String::with_capacity(total);
        row.push(vertical);
        row.push(' ');
        row.push_str(&pad_to_cells(line, content, ellipsis));
        row.push(' ');
        row.push(vertical);
        lines.push(row);
    }

    let mut bottom = String::with_capacity(total);
    bottom.push(bottom_left);
    for _ in 0..inner {
        bottom.push(horizontal);
    }
    bottom.push(bottom_right);
    lines.push(bottom);

    lines
}

/// Whether this REPL session echoes its input: its standard input is a terminal.
///
/// The line reader picks its echoing editor from standard input
/// (`editor::line_source`), so this is the fact that decides whether the Enter
/// that finished a command is already on the screen. A piped stdin has no echo,
/// so the card must start on a fresh line rather than after the prompt.
pub fn session_echoes_input() -> bool {
    use std::io::IsTerminal;

    std::io::stdin().is_terminal()
}

/// Whether this session draws to a terminal: its standard output is a terminal.
///
/// A card's width must fit the window it is drawn into, and that window belongs
/// to standard output, not standard input. The two can differ: `echo ':help' |
/// rb` run in a terminal has a piped stdin but a terminal stdout, so the card
/// starts on a fresh line yet is still bounded by `COLUMNS`.
pub fn session_draws_to_terminal() -> bool {
    use std::io::IsTerminal;

    std::io::stdout().is_terminal()
}

/// Draws a card for a session, with its two placement decisions taken from the
/// fact each actually depends on.
///
/// The leading newline is skipped only when the echoed Enter actually landed in
/// the stream the card is written to: `echoes_input && draws_to_terminal`. An
/// interactive stdin beside a redirected stdout has its Enter echoed to the
/// terminal, not to the pipe or file the prompt and card go to, so the captured
/// stream still ends on the prompt line and needs the newline. `draws_to_terminal`
/// decides the width: a terminal window wraps a wider card and breaks its
/// border, while a pipe has no window to fit. Both are parameters rather than
/// reads so every combination can be pinned without a real terminal; [`card`]
/// supplies them from [`session_echoes_input`] and
/// [`session_draws_to_terminal`].
///
/// The title is intentionally uncoloured here as well: [`card_with`] measures
/// plain text, so the heading keeps the frame's shape rather than being split
/// by escapes. A caller that needs colour should paint the returned card.
///
/// A session drawing to a terminal is bounded by `COLUMNS` (or 80), because a
/// line wider than the window would wrap and break the frame. A session whose
/// output is a pipe has no window to fit and is as wide as its content:
/// truncating a help line for a terminal that is not there would lose text for
/// no reason. That width is still capped at `MAX_TERMINAL_WIDTH`, so one long
/// value cannot make every row of a redirected card arbitrarily wide.
pub fn card_for(
    echoes_input: bool,
    draws_to_terminal: bool,
    title: &str,
    body: &[String],
) -> String {
    let frame = if crate::repl::banner::use_ascii() {
        CardFrame::Ascii
    } else {
        CardFrame::Unicode
    };
    let width = card_width(
        draws_to_terminal,
        crate::repl::banner::terminal_width(),
        title,
        body,
    );
    let mut out = String::new();
    if !(echoes_input && draws_to_terminal) {
        out.push('\n');
    }
    out.push_str(&card_with(title, body, width, frame).join("\n"));
    out.push('\n');
    out
}

/// The card for the current session, with the newline decided by the stream the
/// echoed Enter lands in and the width by standard output.
pub fn card(title: &str, body: &[String]) -> String {
    card_for(
        session_echoes_input(),
        session_draws_to_terminal(),
        title,
        body,
    )
}

/// Chooses the width a card is drawn at.
///
/// When the card is drawn to a terminal it is bounded by `columns`, because a
/// line wider than the window would wrap and break the frame. A `columns` below
/// [`MIN_CARD_WIDTH`] cannot hold a frame at all: no width both fits that window
/// and is drawable, so the default is used on purpose even though the card will
/// wrap on such a window. The frame is at least drawable, which a card narrower
/// than [`MIN_CARD_WIDTH`] would not be. When the output is a pipe there is no
/// window to fit, so the card is as wide as its content — but never wider than
/// `MAX_TERMINAL_WIDTH`, or one long value would pad every other row to its
/// length. Taking the decision as plain arguments keeps both sides testable
/// without a real terminal.
fn card_width(draws_to_terminal: bool, columns: usize, title: &str, body: &[String]) -> usize {
    use crate::repl::banner::{DEFAULT_TERMINAL_WIDTH, MAX_TERMINAL_WIDTH};

    if draws_to_terminal {
        if columns < MIN_CARD_WIDTH {
            DEFAULT_TERMINAL_WIDTH
        } else {
            columns
        }
    } else {
        natural_width(title, body).min(MAX_TERMINAL_WIDTH)
    }
}

/// The width a card needs to show all of `title` and `body` without truncation.
fn natural_width(title: &str, body: &[String]) -> usize {
    let title = display_line(title);
    let mut width = crate::error::text_cells(&title) + 5;
    for line in physical_rows(body) {
        let line = display_line(&line);
        width = width.max(crate::error::text_cells(&line) + 4);
    }
    width.max(MIN_CARD_WIDTH)
}

/// The longest prefix of `text` that fits in `max` terminal cells, and its
/// width in cells.
///
/// A glyph wider than the space that is left is left out rather than split, so
/// the kept text is always something a terminal can draw without overflowing.
/// When text is left out, room is reserved for `ellipsis` so the reader can
/// tell the line was truncated instead of thinking the value ended.
fn take_cells(text: &str, max: usize, ellipsis: &str) -> (String, usize) {
    let total = crate::error::text_cells(text);
    if total <= max {
        return (text.to_string(), total);
    }

    let marker_cells = crate::error::text_cells(ellipsis);
    if max < marker_cells {
        // There is not even room for the whole marker. Show the part of it that
        // fits rather than cutting the text silently: a reader still needs to
        // know the value was truncated, even in a card this narrow.
        return take_prefix_cells(ellipsis, max);
    }
    let (mut out, mut used) = take_prefix_cells(text, max - marker_cells);
    out.push_str(ellipsis);
    used += marker_cells;
    (out, used)
}

/// The longest prefix of `text` that fits in `max` terminal cells, and its
/// width in cells, without a truncation marker.
fn take_prefix_cells(text: &str, max: usize) -> (String, usize) {
    let (end, used) = crate::error::prefix_cells(text, max);
    (text[..end].to_string(), used)
}

/// `text` followed by enough spaces to be exactly `width` terminal cells.
fn pad_to_cells(text: &str, width: usize, ellipsis: &str) -> String {
    let (mut out, used) = take_cells(text, width, ellipsis);
    out.push_str(&" ".repeat(width - used));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Fields, Value};

    /// A record of `fields`, in the order they are written.
    fn record(fields: Vec<(&str, Value)>) -> Value {
        let mut map = Fields::new();
        for (key, value) in fields {
            map.insert(key.to_string(), value);
        }
        Value::record(map)
    }

    /// A function named `name`, with no body worth calling.
    fn function(name: &str) -> Value {
        Value::Function(Box::new(crate::value::FunctionValue::new(
            name.to_string(),
            Vec::new(),
            crate::value::FunctionBody::Statements(std::sync::Arc::new(Vec::new())),
            std::sync::Arc::new(Vec::new()),
        )))
    }

    /// The lines of `text`, with the trailing newline removed.
    fn lines(text: &str) -> Vec<&str> {
        text.trim_end_matches('\n').split('\n').collect()
    }

    /// The value as an indented structure, one level per depth.
    #[test]
    fn pretty_indents_one_level_per_depth() {
        let value = record(vec![
            ("name", Value::Text("ada".to_string())),
            (
                "tags",
                Value::list(vec![
                    Value::Text("x".to_string()),
                    Value::Text("y".to_string()),
                ]),
            ),
            ("meta", record(vec![("ok", Value::YesNo(true))])),
        ]);

        let shown = pretty(&value).expect("a record is showable");

        assert_eq!(
            shown,
            "{\n  \"name\": \"ada\",\n  \"tags\": [\n    \"x\",\n    \"y\"\n  ],\n  \
             \"meta\": {\n    \"ok\": true\n  }\n}",
            "one level of indentation per level of nesting"
        );
    }

    /// The three shapes that have no inside: an empty list, an empty record and
    /// a leaf. None of them may open a bracket it never closes.
    #[test]
    fn pretty_of_an_empty_thing_is_closed_on_the_same_line() {
        assert_eq!(pretty(&Value::list(Vec::new())).unwrap(), "[]");
        assert_eq!(pretty(&record(Vec::new())).unwrap(), "{}");
        assert_eq!(pretty(&Value::Number(1.5)).unwrap(), "1.5");
        assert_eq!(pretty(&Value::Text("hi".to_string())).unwrap(), "\"hi\"");
        assert_eq!(pretty(&Value::Nothing()).unwrap(), "null");
        assert_eq!(pretty(&Value::YesNo(false)).unwrap(), "false");
    }

    /// Ten levels deep, the printer still answers, every level is one level
    /// further in, and no line is longer than the structure it holds.
    #[test]
    fn edge_pretty_of_a_ten_deep_nesting_terminates_with_bounded_lines() {
        let mut value = Value::Number(1.0);
        for _ in 0..10 {
            value = Value::list(vec![value]);
        }

        let shown = pretty(&value).expect("ten levels is showable");
        let lines = lines(&shown);

        assert_eq!(
            lines.len(),
            21,
            "ten opening lines, ten values, one closing line"
        );
        assert!(
            lines[0].starts_with('[') && lines[20].trim() == "]",
            "the outermost bracket opens and closes: {:?}",
            lines
        );
        for (depth, line) in lines.iter().enumerate().skip(1).take(10) {
            let indent = line.len() - line.trim_start().len();
            assert_eq!(
                indent,
                depth * INDENT,
                "line {} is indented one level per depth: {:?}",
                depth,
                line
            );
        }
        for line in &lines {
            assert!(
                line.chars().count() <= 40,
                "no line of a ten-deep structure is wider than the structure: {:?}",
                line
            );
        }
    }

    /// A value nested past the printer's budget is refused, and refused as an
    /// error: half a structure is worse than none.
    #[test]
    fn edge_pretty_refuses_a_value_nested_past_its_budget() {
        let mut value = Value::Number(1.0);
        for _ in 0..=super::MAX_RENDER_DEPTH {
            value = Value::list(vec![value]);
        }

        let refusal = pretty(&value).expect_err("a value past the budget is refused");
        assert!(
            refusal.starts_with("Error:"),
            "and it is an error, not a truncated document: {}",
            refusal
        );
        assert!(
            refusal.contains(&super::MAX_RENDER_DEPTH.to_string()),
            "and it names the budget: {}",
            refusal
        );
    }

    /// The JSON is JSON: a reader that knows nothing about Redblue can read
    /// it, and it reads back as the value it came from.
    #[test]
    fn json_is_valid_json_per_serde_json() {
        let value = record(vec![
            ("name", Value::Text("ada".to_string())),
            ("count", Value::Number(3.0)),
            ("flag", Value::YesNo(true)),
            ("nothing", Value::Nothing()),
            (
                "list",
                Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
            ),
        ]);

        let written = json(&value).expect("a record is writable");
        let read: serde_json::Value =
            serde_json::from_str(&written).expect("the document is valid JSON");

        assert_eq!(read["name"], serde_json::json!("ada"));
        assert_eq!(read["count"], serde_json::json!(3));
        assert_eq!(read["flag"], serde_json::json!(true));
        assert_eq!(read["nothing"], serde_json::json!(null));
        assert_eq!(read["list"], serde_json::json!([1, 2]));
    }

    /// JSON has no literal for a number that is not finite. The writer answers
    /// `null`, as every JSON writer does, and never writes the word `NaN`.
    #[test]
    fn edge_json_of_a_number_that_is_not_finite_is_null_and_never_a_nan_literal() {
        for (value, what) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "infinity"),
            (f64::NEG_INFINITY, "negative infinity"),
        ] {
            let written = json(&Value::Number(value)).expect("a number is writable");
            assert_eq!(
                written, "null",
                "{} must be written as null, not as a JSON number",
                what
            );
            assert!(
                !written.contains("NaN") && !written.contains("Infinity"),
                "{} must not appear in the document: {}",
                what,
                written
            );
            serde_json::from_str::<serde_json::Value>(&written)
                .expect("and the document is still valid JSON");
        }
    }

    /// A table names its keys once, in a header row, and lines the columns up
    /// under it.
    #[test]
    fn table_aligns_its_columns_under_one_header_row() {
        let rows = Value::list(vec![
            record(vec![
                ("name", Value::Text("ada".to_string())),
                ("age", Value::Number(36.0)),
            ]),
            record(vec![
                ("name", Value::Text("bartholomew".to_string())),
                ("age", Value::Number(4.0)),
            ]),
        ]);

        let shown = table(&rows).expect("a list of records is a table");
        let lines = lines(&shown);

        assert_eq!(lines.len(), 3, "a header row and one row per record");
        assert_eq!(lines[0], "name         age", "the keys are named once");
        assert_eq!(lines[1], "ada          36");
        assert_eq!(lines[2], "bartholomew  4");
    }

    /// A record that does not hold one of the keys leaves that cell empty
    /// rather than failing: a list of records that is not quite uniform is
    /// still a list of records.
    #[test]
    fn edge_table_of_ragged_rows_fills_the_missing_cells_with_nothing() {
        let rows = Value::list(vec![
            record(vec![
                ("name", Value::Text("ada".to_string())),
                ("age", Value::Number(36.0)),
            ]),
            record(vec![("name", Value::Text("bob".to_string()))]),
        ]);

        let shown = table(&rows).expect("a ragged list of records is still a table");
        let lines = lines(&shown);

        assert_eq!(
            lines[0], "name  age",
            "the keys are the union of the keys held"
        );
        assert_eq!(lines[1], "ada   36");
        assert_eq!(lines[2], "bob", "and the missing cell is empty");
    }

    /// A key held by a later record and not by an earlier one still gets a
    /// column, and the earlier row leaves it empty.
    #[test]
    fn edge_table_gives_a_later_key_its_own_column() {
        let rows = Value::list(vec![
            record(vec![("a", Value::Number(1.0))]),
            record(vec![("a", Value::Number(2.0)), ("b", Value::Number(3.0))]),
        ]);

        let shown = table(&rows).expect("a ragged list of records is still a table");
        let lines = lines(&shown);

        assert_eq!(lines[0], "a  b");
        assert_eq!(lines[1], "1");
        assert_eq!(lines[2], "2  3");
    }

    /// An empty list has no rows and no keys: it is named, and it is not a
    /// crash.
    #[test]
    fn edge_table_of_an_empty_list_says_so_and_does_not_panic() {
        let shown = table(&Value::list(Vec::new())).expect("an empty list is not an error");
        assert!(
            shown.to_lowercase().contains("empty"),
            "the empty list is named: {}",
            shown
        );
    }

    /// A table of what is not tabular is refused, and the refusal says what
    /// it got.
    #[test]
    fn edge_table_refuses_anything_that_is_not_a_list_of_records() {
        let refusal = table(&Value::Number(3.0)).expect_err("a number is not a table");
        assert!(
            refusal.contains("list") && refusal.contains("number"),
            "the refusal names what it wanted and what it got: {}",
            refusal
        );

        let refusal = table(&Value::list(vec![Value::Number(1.0)]))
            .expect_err("a list of numbers is not a table");
        assert!(
            refusal.contains("item 1"),
            "and it names the item that is not a record: {}",
            refusal
        );
    }

    /// A cell that holds a newline stays on one line: a row that broke in two
    /// would be a row the reader could not read.
    #[test]
    fn edge_a_cell_holding_a_newline_stays_on_one_line() {
        let rows = Value::list(vec![record(vec![(
            "text",
            Value::Text("one\ntwo".to_string()),
        )])]);

        let shown = table(&rows).expect("a record is a table");
        let lines = lines(&shown);

        assert_eq!(lines.len(), 2, "a header row and one row");
        assert_eq!(
            lines[1], "one\\ntwo",
            "the line break is spelled, not printed"
        );
    }

    /// A **key** that holds a newline does the same: the header row is a row
    /// like any other, and a header row that broke in two would be a header row
    /// the reader could not read.
    #[test]
    fn edge_a_key_holding_a_newline_stays_on_one_line() {
        let rows = Value::list(vec![record(vec![(
            "one\ntwo",
            Value::Text("a".to_string()),
        )])]);

        let shown = table(&rows).expect("a record is a table");
        let lines = lines(&shown);

        assert_eq!(lines.len(), 2, "a header row and one row");
        assert_eq!(
            lines[0], "one\\ntwo",
            "the line break in the key is spelled, not printed"
        );
        assert_eq!(lines[1], "a", "and the row under it is a row");
    }

    /// A column of wide characters is padded by the cells a terminal draws, so
    /// the columns still line up.
    ///
    /// A cell padded by its character count drifts one cell for every wide
    /// character in it: "日本" is two characters and four cells, so a column
    /// holding it and a column holding "ada" would not meet.
    #[test]
    fn edge_table_aligns_a_wide_character_column_by_the_cells_it_is_drawn_in() {
        let rows = Value::list(vec![
            record(vec![
                ("name", Value::Text("日本".to_string())),
                ("n", Value::Number(1.0)),
            ]),
            record(vec![
                ("name", Value::Text("ada".to_string())),
                ("n", Value::Number(2.0)),
            ]),
        ]);

        let shown = table(&rows).expect("a list of records is a table");
        let lines = lines(&shown);

        assert_eq!(lines[0], "name  n", "the header row");
        assert_eq!(
            lines[1], "日本  1",
            "the wide cell is padded by cells, not by characters"
        );
        assert_eq!(
            lines[2], "ada   2",
            "and the narrow cell is padded to the same width"
        );

        let column = |line: &str, cell: &str| {
            let at = line.find(cell).expect("the cell is in the line");
            crate::error::text_cells(&line[..at])
        };
        assert_eq!(
            column(lines[1], "1"),
            column(lines[2], "2"),
            "the second column starts at the same cell in both rows: {:?}",
            lines
        );
    }

    /// A text with a quote, a backslash and a newline in it is escaped the way
    /// the language escapes it, so the document is still one document.
    #[test]
    fn json_escapes_the_characters_a_text_may_hold() {
        let value = Value::Text("a \"b\" c\\d\ne".to_string());
        let written = json(&value).expect("a text is writable");

        assert_eq!(written, "\"a \\\"b\\\" c\\\\d\\ne\"");
        let read: serde_json::Value =
            serde_json::from_str(&written).expect("the document is valid JSON");
        assert_eq!(read, serde_json::json!("a \"b\" c\\d\ne"));
    }

    /// A text written in a script, in a right-to-left script and in an emoji
    /// is written as it is: the escapes are the language's, not the writer's.
    #[test]
    fn edge_json_keeps_unicode_text_as_it_is() {
        for text in ["café", "日本語", "مرحبا", "🎉", "a\u{301}b"] {
            let written = json(&Value::Text(text.to_string())).expect("a text is writable");
            let read: serde_json::Value =
                serde_json::from_str(&written).expect("the document is valid JSON");
            assert_eq!(
                read,
                serde_json::json!(text),
                "{} survives the round trip",
                text
            );
        }
    }

    /// A function is not `nothing`, so no renderer may answer `null` about one.
    ///
    /// `null` is what `nothing` is written as, and the JSON writer has no
    /// literal for a function — so the writer writes `null` for it. A *display*
    /// command that answers `null` about a function is telling the reader that
    /// the value is nothing, which is a lie: `.type` answers `kind: function`
    /// about the very same value.
    #[test]
    fn edge_pretty_of_a_function_is_not_null() {
        let _serial = crate::value::cycle_test_lock();
        {
            let shown = pretty(&function("f")).expect("a function is showable");

            assert_eq!(
                shown, "<function f>",
                "a function is written the way the language writes it"
            );
            assert_ne!(shown, "null", "and never as the `null` that means nothing");
        }
        crate::value::collect_cycles();
    }

    /// The same leaf in the JSON renderer: JSON has no literal for a function,
    /// so the document is refused with a reason rather than written with a
    /// `null` in it.
    #[test]
    fn edge_json_of_a_function_is_refused_and_not_null() {
        let _serial = crate::value::cycle_test_lock();
        {
            let refusal = json(&function("f")).expect_err("JSON cannot hold a function");

            assert!(
                refusal.starts_with("Error:"),
                "and it is an error, not a document: {}",
                refusal
            );
            assert!(
                refusal.contains("function"),
                "and it names what it cannot write: {}",
                refusal
            );
            assert!(
                !refusal.trim_end().ends_with("null"),
                "and it does not answer `null`: {}",
                refusal
            );
        }
        crate::value::collect_cycles();
    }

    /// A builtin and an object are refused the same way, and named for what
    /// they are.
    #[test]
    fn edge_json_of_a_builtin_or_an_object_is_refused_and_not_null() {
        let builtin =
            json(&Value::Builtin("uppercase".to_string())).expect_err("JSON cannot hold a builtin");
        assert!(
            builtin.contains("builtin"),
            "a builtin is named for what it is: {}",
            builtin
        );

        let object = json(&Value::object("Counter".to_string(), Fields::new()))
            .expect_err("JSON cannot hold an object");
        assert!(
            object.contains("object"),
            "an object is named for what it is: {}",
            object
        );
    }

    /// A cell holding a function holds the function's own form: the cell is
    /// what `say` would have printed, and `say` does not print `null`.
    #[test]
    fn edge_a_table_cell_holding_a_function_is_not_null() {
        let _serial = crate::value::cycle_test_lock();
        {
            let rows = Value::list(vec![record(vec![("f", function("f"))])]);

            let shown = table(&rows).expect("a record is a table");
            let lines = lines(&shown);

            assert_eq!(
                lines[1], "<function f>",
                "the cell holds the function's own form"
            );
            assert!(
                !shown.contains("null"),
                "and never the `null` that means nothing: {}",
                shown
            );
        }
        crate::value::collect_cycles();
    }

    /// A value nested past the renderers' budget is refused by every one of
    /// them, the same way.
    ///
    /// The budget is what keeps a value built at runtime from being written by
    /// a recursion the stack cannot hold: a stack overflow in Rust is a fatal
    /// abort, not a catchable panic, so an unbounded renderer does not fail —
    /// it takes the session down with it. `.pretty` had the budget; `.json`
    /// and `.table` had none, so the same value was refused cleanly by one
    /// command and killed the process by another.
    #[test]
    fn edge_json_of_a_value_nested_past_its_budget_is_refused() {
        let mut value = Value::Number(1.0);
        for _ in 0..=super::MAX_RENDER_DEPTH {
            value = Value::list(vec![value]);
        }

        let refusal = json(&value).expect_err("a value past the budget is refused");
        assert!(
            refusal.starts_with("Error:"),
            "and it is an error, not a truncated document: {}",
            refusal
        );
        assert!(
            refusal.contains(&super::MAX_RENDER_DEPTH.to_string()),
            "and it names the budget: {}",
            refusal
        );
    }

    /// The same budget for the table, whose cells hold the value they were
    /// given.
    #[test]
    fn edge_table_of_a_value_nested_past_its_budget_is_refused() {
        let mut value = Value::Number(1.0);
        for _ in 0..=super::MAX_RENDER_DEPTH {
            value = Value::list(vec![value]);
        }
        let rows = Value::list(vec![record(vec![("deep", value)])]);

        let refusal = table(&rows).expect_err("a value past the budget is refused");
        assert!(
            refusal.starts_with("Error:"),
            "and it is an error, not a truncated cell: {}",
            refusal
        );
        assert!(
            refusal.contains(&super::MAX_RENDER_DEPTH.to_string()),
            "and it names the budget: {}",
            refusal
        );
    }

    /// A value just inside the budget is still written, by every renderer: the
    /// budget is a refusal, not a truncation.
    #[test]
    fn edge_a_value_just_inside_the_budget_is_still_written() {
        let mut value = Value::Number(1.0);
        for _ in 0..super::MAX_RENDER_DEPTH {
            value = Value::list(vec![value]);
        }

        let written = json(&value).expect("a value inside the budget is writable");
        assert!(
            written.starts_with('[') && written.ends_with(']'),
            "the document is whole: {}",
            written
        );

        let rows = Value::list(vec![record(vec![("deep", value)])]);
        let tabled = table(&rows).expect("a value inside the budget is tableable");
        assert!(
            tabled.contains("1"),
            "and the cell holds the value: {}",
            tabled
        );
    }

    /// A cell holding something a terminal would act on is escaped rather than
    /// written out: an escape sequence that colours the rest of the row, a
    /// right-to-left override that reorders it.
    ///
    /// The cell is also padded by what the terminal draws, so the column stays
    /// aligned: an escape sequence the terminal swallows is zero cells, and
    /// the escaped form the reader sees is what is counted.
    ///
    /// Both halves are in the fixture — an escape byte *and* a right-to-left
    /// override — because an assertion about a character the fixture does not
    /// hold cannot fail, whatever the renderer does with it.
    #[test]
    fn edge_a_cell_a_terminal_would_mangle_is_escaped_rather_than_written_out() {
        let rows = Value::list(vec![
            record(vec![("name", Value::Text("\u{1b}[31mred".to_string()))]),
            record(vec![("name", Value::Text("a\u{202e}b".to_string()))]),
            record(vec![("name", Value::Text("ada".to_string()))]),
        ]);

        let shown = table(&rows).expect("a record is a table");
        let lines = lines(&shown);

        assert!(
            !shown.contains('\u{1b}'),
            "no raw escape sequence reaches the terminal: {:?}",
            shown
        );
        assert!(
            lines[1].contains("\\u{1b}"),
            "the escape is spelled out instead: {:?}",
            lines[1]
        );
        assert!(
            !shown.contains('\u{202E}'),
            "and no right-to-left override either: {:?}",
            shown
        );
        assert!(
            lines[2].contains("\\u{202e}"),
            "the right-to-left override is spelled out as well: {:?}",
            lines[2]
        );

        // The column is padded by the cells the terminal draws, so the second
        // row's second column starts where the first row's does.
        let column = |line: &str, cell: &str| {
            let at = line.find(cell).expect("the cell is in the line");
            crate::error::text_cells(&line[..at])
        };
        assert_eq!(
            column(lines[1], "\\u{1b}[31mred"),
            column(lines[3], "ada"),
            "the columns line up: {:?}",
            lines
        );
    }

    /// A cell shows the characters a terminal draws as they are.
    ///
    /// Only the characters a terminal acts on are spelled out: a quote, an
    /// apostrophe and a combining mark are drawn by every terminal there is,
    /// so a cell that spelled them out would show the reader a character the
    /// value does not hold. The cell is what `say` would have printed, and
    /// the only thing it may change is what the terminal would do with it.
    #[test]
    fn edge_a_cell_shows_the_characters_a_terminal_draws_as_they_are() {
        let rows = Value::list(vec![record(vec![(
            "text",
            Value::Text("He said \"hi\" — it's a\u{301}b".to_string()),
        )])]);

        let shown = table(&rows).expect("a record is a table");
        let lines = lines(&shown);

        assert_eq!(
            lines[1], "He said \"hi\" — it's a\u{301}b",
            "the cell holds the text as the value holds it: {:?}",
            lines
        );
    }

    /// A cell that ends in spaces keeps them, in the last column as much as in
    /// any other.
    ///
    /// The layout's own padding is the layout's to drop; the content's own
    /// trailing spaces are the content's to keep. A table that drops them in
    /// the last column only prints the same value two different ways
    /// depending on where it sat.
    ///
    /// And the same is true of a cell that is *followed* by an empty one: the
    /// layout's separator and padding come after it, and dropping them must
    /// not take the content's own trailing spaces with them.
    #[test]
    fn edge_a_cell_ending_in_spaces_keeps_them_in_every_column() {
        let rows = Value::list(vec![
            record(vec![
                ("name", Value::Text("ada ".to_string())),
                ("note", Value::Text("keep ".to_string())),
            ]),
            record(vec![
                ("name", Value::Text("bo".to_string())),
                ("note", Value::Text("x".to_string())),
            ]),
        ]);

        let shown = table(&rows).expect("a list of records is a table");
        let lines = lines(&shown);

        assert_eq!(
            lines[1], "ada   keep ",
            "the spaces of the last cell are kept: {:?}",
            lines
        );
        assert!(
            lines[1].ends_with(' '),
            "and the row ends in the content's own space: {:?}",
            lines[1]
        );
        assert_eq!(
            lines[2], "bo    x",
            "and a row whose last cell is empty is not padded out: {:?}",
            lines
        );
    }

    /// The same value in the same column is printed the same way whether the
    /// cell after it holds something or nothing.
    ///
    /// The row's own trailing spaces are content, and the layout's separator
    /// and padding after them are the layout's. A row whose last cell is empty
    /// used to lose the content's own trailing spaces with them, so `ada ` was
    /// printed as `ada` in one row and as `ada ` in the next — the same value,
    /// printed two ways, depending on where it sat.
    #[test]
    fn edge_a_cell_ending_in_spaces_before_an_empty_cell_keeps_them_too() {
        let rows = Value::list(vec![
            record(vec![
                ("name", Value::Text("ada ".to_string())),
                ("note", Value::Text("x".to_string())),
            ]),
            record(vec![("name", Value::Text("ada ".to_string()))]),
        ]);

        let shown = table(&rows).expect("a list of records is a table");
        let lines = lines(&shown);

        assert_eq!(
            lines[1], "ada   x",
            "the row whose last cell holds something: {:?}",
            lines
        );
        assert_eq!(
            lines[2], "ada ",
            "and the row whose last cell is empty keeps the same spaces: {:?}",
            lines
        );
        assert!(
            lines[2].ends_with(' '),
            "the content's own space is still there: {:?}",
            lines[2]
        );
        assert!(
            !lines[2].ends_with("   "),
            "and the layout's own separator is not: {:?}",
            lines[2]
        );
    }
}

#[cfg(test)]
mod card_tests {
    use super::{card_for, card_width, card_with, natural_width, CardFrame, MIN_CARD_WIDTH};
    use crate::error::text_cells;
    use crate::repl::banner;

    /// A card is a frame around every line: a top edge, one bordered line per
    /// body line, and a bottom edge, each exactly the width that was asked for.
    #[test]
    fn card_draws_a_unicode_frame_around_every_line() {
        let body = vec!["a".to_string(), "bb".to_string()];
        let lines = card_with("Title", &body, 20, CardFrame::Unicode);

        assert_eq!(
            lines.len(),
            4,
            "a top edge, two body lines and a bottom edge"
        );
        assert!(
            lines[0].starts_with('╭') && lines[0].ends_with('╮'),
            "the top edge is a rounded box-drawing corner: {:?}",
            lines[0]
        );
        assert!(
            lines[0].contains("Title"),
            "the title is in the top edge: {:?}",
            lines[0]
        );
        assert!(
            lines[1].starts_with('│') && lines[1].ends_with('│'),
            "a body line has a vertical edge on both sides: {:?}",
            lines[1]
        );
        assert!(
            lines[3].starts_with('╰') && lines[3].ends_with('╯'),
            "the bottom edge closes the card: {:?}",
            lines[3]
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                20,
                "every line is exactly the requested width: {:?}",
                line
            );
        }
    }

    /// An interactive session already has the echoed Enter on screen, so its
    /// card must start on the current line rather than after a blank one. The
    /// end-to-end sessions always pipe stdin, so this branch is pinned here.
    #[test]
    fn edge_card_for_an_interactive_session_starts_on_the_current_line() {
        let body = vec!["body".to_string()];
        let card = card_for(true, true, "Title", &body);
        assert!(
            !card.starts_with('\n'),
            "an interactive card must not put a blank line before its frame: {card:?}"
        );
        assert!(
            card.starts_with('╭') || card.starts_with('+'),
            "the first thing an interactive card writes is its top-left corner: {card:?}"
        );
    }

    /// An interactive stdin beside a redirected stdout is the fourth
    /// combination: the user's Enter is echoed to the terminal, not to the pipe
    /// or file the prompt and card are written into. The captured stream
    /// therefore still ends on the `>>> ` prompt line, so the card must start on
    /// a fresh line even though stdin produced an echo.
    #[test]
    fn edge_card_for_an_interactive_stdin_with_redirected_stdout_starts_on_a_fresh_line() {
        let body = vec!["body".to_string()];
        let card = card_for(true, false, "Title", &body);
        let after = card.strip_prefix('\n').unwrap_or_else(|| {
            panic!(
                "an echoed Enter goes to the terminal, not the redirected output, so the \
                 card must start on a fresh line: {card:?}"
            )
        });
        assert!(
            !after.starts_with('\n'),
            "exactly one newline belongs before the redirected frame, not two: {card:?}"
        );
        assert!(
            after.starts_with('╭') || after.starts_with('+'),
            "the line the redirected card starts on is its top-left corner: {card:?}"
        );
    }

    /// A piped session has no echoed Enter, so its card must start on a line of
    /// its own. This is the branch the end-to-end piped sessions already cover;
    /// it is pinned beside the interactive one so neither decision can invert
    /// without the other failing.
    #[test]
    fn edge_card_for_a_non_interactive_session_starts_on_a_fresh_line() {
        let body = vec!["body".to_string()];
        let card = card_for(false, false, "Title", &body);
        let after = card
            .strip_prefix('\n')
            .unwrap_or_else(|| panic!("a piped card must start on a fresh line: {card:?}"));
        assert!(
            !after.starts_with('\n'),
            "exactly one newline belongs before a piped frame, not two: {card:?}"
        );
        assert!(
            after.starts_with('╭') || after.starts_with('+'),
            "the line the piped card starts on is its top-left corner: {card:?}"
        );
    }

    /// A session can have a piped stdin and a terminal stdout, as in
    /// `echo ':help' | rb` run inside a terminal. The leading newline follows
    /// the pipe (no echoed Enter), but the width must still follow stdout:
    /// sizing such a card to its content would let it wrap past the real window
    /// and lose its right border.
    #[test]
    fn edge_card_sizes_to_stdout_when_stdin_is_a_pipe() {
        let long = "x".repeat(banner::MAX_TERMINAL_WIDTH * 2);
        let body = vec![long];
        let card = card_for(false, true, "T", &body);

        let after = card.strip_prefix('\n').unwrap_or_else(|| {
            panic!("a piped stdin must start the card on a fresh line: {card:?}")
        });
        let top = after.lines().next().expect("a card always has a top edge");

        let expected = card_width(true, banner::terminal_width(), "T", &body);
        assert_eq!(
            text_cells(top),
            expected,
            "a terminal stdout must bound the card even when stdin is piped: {top:?}"
        );
        assert!(
            text_cells(top) <= banner::MAX_TERMINAL_WIDTH,
            "the window, not the unpiped content, bounds the card: {top:?}"
        );
        assert_ne!(
            text_cells(top),
            natural_width("T", &body),
            "stdout being a terminal must not be ignored in favour of the piped stdin: {top:?}"
        );
    }

    /// The width decision follows the terminal-output fact rather than the
    /// echo fact. A card drawn to a terminal is bounded by the window's
    /// `columns`; one whose output is a pipe grows to its content so no text is
    /// lost for a terminal that is not there. Both branches are pinned here
    /// because the end-to-end sessions always pipe stdin and can only ever
    /// exercise the pipe side.
    #[test]
    fn card_width_uses_columns_in_an_interactive_session_and_natural_width_otherwise() {
        let body = vec!["short".to_string()];
        let natural = natural_width("T", &body);

        assert_eq!(
            card_width(false, 10, "T", &body),
            natural,
            "a non-interactive session ignores the window and fits its content"
        );
        assert_eq!(
            card_width(true, 10, "T", &body),
            10,
            "an interactive session is bounded by its columns"
        );
        assert_eq!(
            card_width(true, 60, "T", &body),
            60,
            "a wide interactive window is honoured even for narrow content"
        );
        assert_eq!(
            card_width(true, 10, "a title wider than the window", &body),
            10,
            "a narrow interactive window bounds the card even when the content is wider"
        );
    }

    /// A pipe has no window to fit, but its width is still capped: one long
    /// value must not make every other row as long as it. The row that is cut
    /// is marked with an ellipsis, so the reader can tell it was truncated.
    #[test]
    fn edge_card_on_a_pipe_caps_the_width_at_the_terminal_maximum() {
        let long = "x".repeat(banner::MAX_TERMINAL_WIDTH * 4);
        let body = vec![long, "short".to_string()];
        let width = card_width(false, 10, "T", &body);

        assert_eq!(
            width,
            banner::MAX_TERMINAL_WIDTH,
            "a piped card is capped at the widest width the renderer honours"
        );
        let lines = card_with("T", &body, width, CardFrame::Unicode);
        for line in &lines {
            assert_eq!(
                text_cells(line),
                banner::MAX_TERMINAL_WIDTH,
                "every row is bounded by the cap: {:?}",
                line
            );
        }
        assert!(
            lines[1].contains('…'),
            "the over-long row is marked as truncated: {:?}",
            lines[1]
        );
        assert!(
            lines[2].contains("short"),
            "the short row is still shown inside the capped card: {:?}",
            lines[2]
        );
    }

    /// A window narrower than the smallest drawable frame cannot hold a card,
    /// so the width falls back to the default even though the card will wrap on
    /// a one-to-six-column terminal: no drawable width would fit that window.
    #[test]
    fn edge_card_on_a_terminal_too_narrow_for_a_frame_uses_the_default() {
        let body = vec!["body".to_string()];
        for columns in 0..MIN_CARD_WIDTH {
            assert_eq!(
                card_width(true, columns, "T", &body),
                banner::DEFAULT_TERMINAL_WIDTH,
                "{} columns cannot hold a frame, so the default is used",
                columns
            );
        }
        assert_eq!(
            card_width(true, MIN_CARD_WIDTH, "T", &body),
            MIN_CARD_WIDTH,
            "the narrowest frame that fits is honoured exactly"
        );
    }

    /// A card drawn for a terminal is exactly as wide as the window, so its
    /// right border lands in the terminal's last column. The width helper must
    /// pass the whole `columns` value through rather than shrinking it.
    #[test]
    fn edge_card_on_a_terminal_fills_exactly_the_window_width() {
        let columns = 40;
        let body = vec!["a command".to_string()];
        let width = card_width(true, columns, "Commands", &body);
        let lines = card_with("Commands", &body, width, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                columns,
                "the card fills the window exactly: {:?}",
                line
            );
            assert!(
                line.ends_with('╮') || line.ends_with('│') || line.ends_with('╯'),
                "the right border is the last cell, with nothing past it: {:?}",
                line
            );
        }
    }

    /// A narrow terminal truncates the help table to the window instead of
    /// letting it wrap. The truncation marker is visible and stays inside the
    /// window's cells.
    #[test]
    fn edge_card_on_a_narrow_terminal_truncates_the_help_table() {
        let columns = 24;
        let body = vec!["a command description that is far too wide for the window".to_string()];
        let width = card_width(true, columns, "Redblue REPL Commands:", &body);
        let lines = card_with("Redblue REPL Commands:", &body, width, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                columns,
                "a narrow window bounds every row: {:?}",
                line
            );
        }
        assert!(
            lines[0].contains('…'),
            "the title is truncated to the window: {:?}",
            lines[0]
        );
        assert!(
            lines[1].contains('…'),
            "the help row is truncated to the window: {:?}",
            lines[1]
        );
    }

    /// A body entry that carries its own newlines is split into separate
    /// bordered rows. Framing it as one row would leave the extra physical line
    /// without a left or right border and push the bottom rule past it.
    #[test]
    fn card_frames_every_physical_line_of_a_multiline_body() {
        let body = vec!["s = a\nb".to_string()];
        let lines = card_with("Variables", &body, 20, CardFrame::Unicode);

        assert_eq!(lines.len(), 4, "top, two physical rows and bottom");
        assert!(lines[0].starts_with('╭') && lines[0].ends_with('╮'));
        assert!(
            lines[1].starts_with('│') && lines[1].ends_with('│'),
            "the first physical row is bordered: {:?}",
            lines[1]
        );
        assert!(
            lines[2].starts_with('│') && lines[2].ends_with('│'),
            "the second physical row is bordered: {:?}",
            lines[2]
        );
        assert!(lines[3].starts_with('╰') && lines[3].ends_with('╯'));
        assert!(lines[1].contains('a') && lines[2].contains('b'));
        for line in &lines {
            assert_eq!(
                text_cells(line),
                20,
                "every physical line stays inside the frame: {:?}",
                line
            );
        }
    }

    /// `\r\n` is one line break, not two, so a CRLF value gets one extra row
    /// rather than a blank row between its halves.
    #[test]
    fn card_treats_crlf_as_a_single_line_break() {
        for body in ["a\r\nb", "a\rb", "a\nb"] {
            let lines = card_with("T", &[body.to_string()], 12, CardFrame::Unicode);
            assert_eq!(lines.len(), 4, "{:?} is two physical rows", body);
            for line in &lines {
                assert_eq!(text_cells(line), 12, "{:?} is framed: {:?}", body, line);
            }
        }
    }

    /// An empty body still gets a closed frame: a card with nothing to say is
    /// two edges, not an open bracket.
    #[test]
    fn edge_card_with_an_empty_body_is_still_closed() {
        let lines = card_with("Empty", &[], 16, CardFrame::Unicode);

        assert_eq!(lines.len(), 2, "a top edge and a bottom edge");
        assert!(lines[0].starts_with('╭') && lines[0].ends_with('╮'));
        assert!(lines[1].starts_with('╰') && lines[1].ends_with('╯'));
        for line in &lines {
            assert_eq!(text_cells(line), 16, "both edges span the whole card");
        }
    }

    /// An empty title draws no label rather than a pair of empty spaces, and the
    /// frame is still a closed rectangle of exactly the requested cell width.
    #[test]
    fn edge_card_with_an_empty_title_still_closes_at_the_requested_width() {
        let body = vec!["body".to_string()];
        let lines = card_with("", &body, 16, CardFrame::Unicode);

        assert_eq!(
            lines.len(),
            3,
            "a top edge, one body line and a bottom edge"
        );
        assert!(
            lines[0].starts_with('╭') && lines[0].ends_with('╮'),
            "an empty title leaves a closed top edge: {:?}",
            lines[0]
        );
        assert!(
            !lines[0].contains(' '),
            "an empty title draws no label and no padding between its corners: {:?}",
            lines[0]
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                16,
                "every line is exactly the requested width: {:?}",
                line
            );
        }
    }

    /// The ASCII frame is the fallback for a terminal that cannot draw the
    /// box-drawing glyphs: every byte is ASCII, and the corners are `+`.
    #[test]
    fn edge_card_ascii_fallback_is_pure_ascii() {
        let body = vec!["ada".to_string(), "bob".to_string()];
        let lines = card_with("Hi", &body, 16, CardFrame::Ascii);

        let joined = lines.join("\n");
        assert!(
            joined.is_ascii(),
            "the ASCII frame contains no non-ASCII glyph: {:?}",
            joined
        );
        assert!(
            lines[0].starts_with('+') && lines[0].ends_with('+'),
            "the top edge uses ASCII corners: {:?}",
            lines[0]
        );
        assert!(
            lines[1].starts_with('|') && lines[1].ends_with('|'),
            "and ASCII sides: {:?}",
            lines[1]
        );
    }

    /// The ASCII frame's truncation marker is ASCII too, so a terminal that
    /// cannot draw the box glyphs never receives a Unicode ellipsis.
    #[test]
    fn edge_card_ascii_truncation_marker_is_pure_ascii() {
        let lines = card_with(
            "a title that is far too long for the card",
            &["a body line that is far too long".to_string()],
            12,
            CardFrame::Ascii,
        );

        let joined = lines.join("\n");
        assert!(
            joined.is_ascii(),
            "a truncated ASCII card stays pure ASCII: {:?}",
            joined
        );
        assert!(
            lines[0].contains("...") && lines[1].contains("..."),
            "the truncation is still visible in ASCII: {:?}",
            lines
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                12,
                "and the marker stays inside the requested width: {:?}",
                line
            );
        }
    }

    /// Even at the narrowest ASCII card there is not room for the whole "..."
    /// marker, so the part that fits is shown. Truncation is never silent.
    #[test]
    fn edge_card_ascii_minimum_width_still_marks_a_truncated_title() {
        let lines = card_with(
            "Redblue REPL Commands:",
            &["body".to_string()],
            MIN_CARD_WIDTH,
            CardFrame::Ascii,
        );

        let joined = lines.join("\n");
        assert!(
            joined.is_ascii(),
            "the minimum ASCII card stays pure ASCII: {:?}",
            joined
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                MIN_CARD_WIDTH,
                "and every row is exactly the minimum width: {:?}",
                line
            );
        }
        assert!(
            lines[0].contains(".."),
            "a title too long for the minimum card is marked as truncated: {:?}",
            lines[0]
        );
    }

    /// A width of zero, or one too narrow to hold a frame, is clamped to the
    /// smallest card rather than panicking or producing a negative repeat.
    #[test]
    fn edge_card_clamps_zero_and_narrow_width_without_panicking() {
        for width in 0..MIN_CARD_WIDTH {
            let lines = card_with("Title", &["abcdef".to_string()], width, CardFrame::Unicode);
            for line in &lines {
                assert_eq!(
                    text_cells(line),
                    MIN_CARD_WIDTH,
                    "width {} is clamped to the smallest card: {:?}",
                    width,
                    line
                );
            }
        }
    }

    /// A wide CJK glyph is two terminal cells, so the frame is measured by the
    /// cells a terminal draws, not by the number of characters.
    #[test]
    fn edge_card_measures_wide_glyphs_by_terminal_cells() {
        let body = vec!["日本".to_string(), "ada".to_string()];
        let lines = card_with("日本語", &body, 16, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                16,
                "CJK content stays inside the frame: {:?}",
                line
            );
        }
    }

    /// Emoji sequences are one glyph to a terminal even though they are several
    /// codepoints. A skin tone, a zero-width join, a flag pair, and an emoji
    /// newer than the old hand-written blocks must all stay two cells, or the
    /// right border lands left of or past the frame.
    #[test]
    fn edge_card_measures_emoji_sequences_by_terminal_cells() {
        for value in [
            "👍🏽",
            "🧑‍🤝‍🧑",
            "\u{1FAE0}",
            "🇬🇧",
            "\u{2764}\u{FE0F}\u{200D}\u{1F525}",
            "\u{2764}\u{FE0F}\u{200D}\u{1FA79}",
        ] {
            assert_eq!(
                text_cells(value),
                2,
                "{:?} is one two-cell glyph to a terminal",
                value
            );
            let body = vec![value.to_string()];
            let lines = card_with("Vars", &body, 16, CardFrame::Unicode);
            for line in &lines {
                assert_eq!(
                    text_cells(line),
                    16,
                    "{:?} stays inside the frame: {:?}",
                    value,
                    line
                );
            }
            assert!(
                lines[1].contains(value),
                "the emoji is not split by measurement: {:?}",
                lines[1]
            );
        }
    }

    /// A title that exactly fills the cells the frame reserves for it is kept
    /// whole. This is the boundary just before truncation, where the
    /// `inner.saturating_sub(3)` reserve is most fragile: an off-by-one here
    /// would either drop a character or add an ellipsis to a title that fits.
    #[test]
    fn edge_card_keeps_a_title_that_exactly_fits_without_an_ellipsis() {
        let width = 20;
        let title = "x".repeat(width - 5);
        let lines = card_with(&title, &["body".to_string()], width, CardFrame::Unicode);

        assert!(
            lines[0].contains(&title),
            "the exactly-fitting title is kept whole: {:?}",
            lines[0]
        );
        assert!(
            !lines[0].contains('…'),
            "an exactly-fitting title is not marked as truncated: {:?}",
            lines[0]
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                width,
                "the exactly-fitting title does not widen the card: {:?}",
                line
            );
        }
    }

    /// A title longer than the card is truncated, not allowed to push the right
    /// edge out past the width it was given.
    #[test]
    fn edge_card_truncates_a_title_that_does_not_fit() {
        let title = "a title that is far too long for the card";
        let lines = card_with(title, &["body".to_string()], 12, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                12,
                "a long title cannot widen the card: {:?}",
                line
            );
        }
    }

    /// A truncated title or body is marked with an ellipsis, so a reader of an
    /// inspection card can tell the value was cut rather than ended there.
    #[test]
    fn edge_card_marks_truncated_title_and_body_with_an_ellipsis() {
        let title = "a title that is far too long for the card";
        let body = vec!["a body line that is far too long".to_string()];
        let lines = card_with(title, &body, 12, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                12,
                "the ellipsis stays inside the request width: {:?}",
                line
            );
        }
        assert!(
            lines[0].contains('…'),
            "the truncated title is marked: {:?}",
            lines[0]
        );
        assert!(
            lines[1].contains('…'),
            "the truncated body line is marked: {:?}",
            lines[1]
        );
    }

    /// A tab advances a terminal to its next tab stop, so the card expands it
    /// to the spaces it would have crossed; another control character is
    /// spelled out. Either way no raw control reaches the terminal and every
    /// row stays exactly as wide as the frame.
    #[test]
    fn edge_card_expands_tabs_and_escapes_controls_to_keep_the_frame_square() {
        let body = vec!["a\tb".to_string(), "x\u{1b}[31my".to_string()];
        let lines = card_with("Controls", &body, 20, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                20,
                "a tab or an escape cannot move the right edge: {:?}",
                line
            );
        }
        assert!(
            !lines[1].contains('\t'),
            "no raw tab is left for the terminal to expand: {:?}",
            lines[1]
        );
        assert!(
            lines[1].contains("a       b"),
            "the tab is expanded to the next tab stop: {:?}",
            lines[1]
        );
        assert!(
            !lines[2].contains('\u{1b}'),
            "no raw escape reaches the terminal: {:?}",
            lines[2]
        );
        assert!(
            lines[2].contains("\\u{1b}"),
            "and the escape is spelled out instead: {:?}",
            lines[2]
        );
    }

    /// Format characters (`Cf`) are not `char::is_control`, but a bidi override
    /// or isolate reorders the cells around it just the same. They must be
    /// spelled out too, or a variable value can destabilise the frame that the
    /// card exists to keep square.
    #[test]
    fn edge_card_escapes_bidi_and_format_characters_to_keep_the_frame_square() {
        let body = vec![
            "a\u{202e}b".to_string(),
            "\u{2066}x\u{2069}".to_string(),
            "l\u{200e}r\u{200f}".to_string(),
            "z\u{200b}w".to_string(),
            "s\u{00ad}t".to_string(),
            "a\u{200d}b".to_string(),
        ];
        let lines = card_with("Vars", &body, 24, CardFrame::Unicode);

        for line in &lines {
            assert_eq!(
                text_cells(line),
                24,
                "a format character cannot move the right edge: {:?}",
                line
            );
            for c in [
                '\u{202e}', '\u{2066}', '\u{2069}', '\u{200e}', '\u{200f}', '\u{200b}', '\u{00ad}',
                '\u{200d}',
            ] {
                assert!(
                    !line.contains(c),
                    "no raw format character reaches the terminal: {:?}",
                    line
                );
            }
        }
        assert!(
            lines[1].contains("\\u{202e}"),
            "the right-to-left override is spelled out instead: {:?}",
            lines[1]
        );
        assert!(
            lines[2].contains("\\u{2066}") && lines[2].contains("\\u{2069}"),
            "the isolate controls are spelled out instead: {:?}",
            lines[2]
        );
        assert!(
            lines[3].contains("\\u{200e}") && lines[3].contains("\\u{200f}"),
            "the direction marks are spelled out instead: {:?}",
            lines[3]
        );
        assert!(
            lines[6].contains("a\\u{200d}b"),
            "a joiner outside a wide cluster is spelled out too: {:?}",
            lines[6]
        );
    }

    /// A tab after an emoji sequence must start from the cells the terminal
    /// draws for the whole glyph, not from the sum of its codepoints. A skin
    /// tone is two cells on its own but shares the base glyph's two cells, so
    /// `👍🏽` is at column 2 and the tab advances six spaces.
    #[test]
    fn edge_card_expands_a_tab_after_an_emoji_cluster_from_the_glyph_width() {
        let body = vec!["👍🏽\tX".to_string()];
        let lines = card_with("T", &body, 24, CardFrame::Unicode);

        assert!(
            lines[1].contains("👍🏽      X"),
            "the tab advances from the two cells the whole glyph occupies: {:?}",
            lines[1]
        );
        for line in &lines {
            assert_eq!(
                text_cells(line),
                24,
                "the tab still lands on the card's right edge: {:?}",
                line
            );
        }
    }

    /// A format character in `COLUMNS` is not a digit. The width parser must
    /// reject it so a bidi override cannot ride in through the terminal size and
    /// reach the frame.
    #[test]
    fn edge_card_width_rejects_a_format_character_in_columns() {
        for raw in ["\u{202e}80", "8\u{200e}0", "80\u{2066}"] {
            assert!(
                banner::parse_columns(raw).is_err(),
                "{:?} is not a usable terminal width",
                raw
            );
        }
    }

    /// A malformed `COLUMNS` value is rejected rather than silently read as a
    /// width, and the caller can fall back to its default.
    #[test]
    fn edge_parse_columns_rejects_malformed_and_zero_widths() {
        for raw in ["", "abc", "0", "-5", "12x", "   "] {
            assert!(
                banner::parse_columns(raw).is_err(),
                "{:?} is not a usable terminal width",
                raw
            );
        }
        assert_eq!(
            banner::parse_columns(" 42 ").expect("a positive integer is a width"),
            42
        );
    }

    /// Non-ASCII digits and embedded whitespace are not a decimal cell width:
    /// the parser rejects them rather than accepting a value `parse::<usize>`
    /// would never produce, so no such string can become a card width.
    #[test]
    fn edge_parse_columns_rejects_non_ascii_and_embedded_whitespace_widths() {
        for raw in ["８０", "٨٠", "8\t0", "8 0"] {
            assert!(
                banner::parse_columns(raw).is_err(),
                "{:?} is not a usable terminal width",
                raw
            );
        }
    }

    /// A malformed `COLUMNS` value must never become a card width. This is the
    /// failure channel the interactive branch relies on: a bad value is
    /// rejected so the caller falls back to the default rather than drawing a
    /// card the terminal cannot show. The fallback itself is what is pinned
    /// here, not just the parser it goes through. The raw value is passed in
    /// rather than written to the process environment, so this cannot race a
    /// test on another thread.
    #[test]
    fn edge_card_width_rejects_a_malformed_terminal_width() {
        for raw in ["80px", "1e3", "0x10", "5.0", "1_000", " ", "0", "-5"] {
            assert!(
                banner::parse_columns(raw).is_err(),
                "{:?} is rejected rather than read as a width",
                raw
            );
            assert_eq!(
                banner::terminal_width_from(Some(raw)),
                banner::DEFAULT_TERMINAL_WIDTH,
                "{:?} must fall back to the default terminal width",
                raw
            );
        }
        assert_eq!(
            banner::terminal_width_from(None),
            banner::DEFAULT_TERMINAL_WIDTH,
            "an unset COLUMNS falls back to the default terminal width"
        );
    }

    /// A valid but enormous `COLUMNS` is clamped instead of being trusted as a
    /// width the renderer will allocate and loop over.
    #[test]
    fn edge_parse_columns_clamps_a_width_too_large_to_draw() {
        let max = banner::MAX_TERMINAL_WIDTH;
        for raw in [
            "100000000000".to_string(),
            usize::MAX.to_string(),
            (max + 1).to_string(),
        ] {
            assert_eq!(
                banner::parse_columns(&raw).expect("a positive integer is a width"),
                max,
                "{:?} is clamped to the widest card the renderer will draw",
                raw
            );
        }
        assert_eq!(
            banner::parse_columns(&max.to_string()).expect("the maximum is a usable width"),
            max
        );
    }
}
