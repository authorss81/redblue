//! The zero-dependency `tui` module.
//!
//! Every function here is a pure function of its arguments. Rendering answers a
//! `text` of box-drawing characters, a gauge or a selectable list; event polling
//! answers the next queued key or `nothing` when the queue is empty. There is no
//! global terminal state and no real key reading, so the same call renders the
//! same bytes on either engine and no test ever blocks on a terminal.
//!
//! The functions are registered under their `<module>_<member>` names, exactly
//! like every other stdlib module, so `tui.frame(...)` reaches `tui_frame`.

use unicode_width::UnicodeWidthChar;

use crate::error::{Error, Result, Span};
use crate::value::{Value, ValueKind, ValueKindOption};

/// The largest width or height a rendering call will accept.
///
/// A frame or gauge allocates its width in bytes, so an unbounded argument is an
/// unbounded allocation from a program's first line. The ceiling is far past any
/// terminal a person uses and small enough to answer instantly.
const MAX_DIMENSION: usize = 1024;

/// The largest answer a split may render, in bytes.
///
/// A split's output is its row count times its two block widths, so two modest
/// inputs can ask for a product far larger than either. The ceiling keeps that
/// product from becoming an allocation a program can only reach by dying.
const MAX_RENDER_BYTES: usize = 4 * 1024 * 1024;

fn runtime(span: Span, message: impl Into<String>) -> Error {
    Error::Runtime(message.into(), span)
}

/// Reads a whole, non-negative argument, refusing anything else by name.
fn whole_number(span: Span, function: &str, args: &[Value], index: usize) -> Result<usize> {
    let value = args.get(index).ok_or_else(|| {
        runtime(
            span,
            format!("{function} requires a number at argument {}", index + 1),
        )
    })?;
    let number = match value.kind() {
        ValueKind::Number(number) => number,
        other => {
            return Err(runtime(
                span,
                format!(
                    "{function} requires a number at argument {}, not a {}",
                    index + 1,
                    other.type_name()
                ),
            ))
        }
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(runtime(
            span,
            format!(
                "{function} requires a whole number at argument {}",
                index + 1
            ),
        ));
    }
    if number < 0.0 {
        return Err(runtime(
            span,
            format!(
                "{function} requires a non-negative number at argument {}",
                index + 1
            ),
        ));
    }
    Ok(number as usize)
}

/// Reads a whole dimension of at least `minimum`, refusing anything beyond the
/// allocation ceiling.
fn dimension(
    span: Span,
    function: &str,
    args: &[Value],
    index: usize,
    minimum: usize,
) -> Result<usize> {
    let number = whole_number(span, function, args, index)?;
    if number > MAX_DIMENSION {
        return Err(runtime(
            span,
            format!("{function} requires a number no greater than {MAX_DIMENSION}"),
        ));
    }
    if number < minimum {
        return Err(runtime(
            span,
            format!(
                "{function} requires a number of at least {minimum} at argument {}",
                index + 1
            ),
        ));
    }
    Ok(number)
}

fn text_argument<'a>(
    span: Span,
    function: &str,
    args: &'a [Value],
    index: usize,
) -> Result<&'a str> {
    match args.get(index) {
        Some(value) => match value.kind_ref() {
            Some(ValueKind::Text(text)) => Ok(text.as_str()),
            _ => Err(runtime(
                span,
                format!(
                    "{function} requires text at argument {}, not a {}",
                    index + 1,
                    value.type_name()
                ),
            )),
        },
        None => Err(runtime(
            span,
            format!("{function} requires text at argument {}", index + 1),
        )),
    }
}

fn list_argument<'a>(
    span: Span,
    function: &str,
    args: &'a [Value],
    index: usize,
) -> Result<&'a [Value]> {
    match args.get(index) {
        Some(value) => match value.kind_ref() {
            Some(ValueKind::List(items)) => Ok(items.as_slice()),
            _ => Err(runtime(
                span,
                format!(
                    "{function} requires a list at argument {}, not a {}",
                    index + 1,
                    value.type_name()
                ),
            )),
        },
        None => Err(runtime(
            span,
            format!("{function} requires a list at argument {}", index + 1),
        )),
    }
}

/// The terminal width of `text` in display columns.
///
/// A wide glyph (CJK, many emoji) occupies two columns even though it is one
/// character, so a count of characters would let a frame row overrun its width.
fn display_width(text: &str) -> usize {
    text.chars()
        .map(|character| UnicodeWidthChar::width(character).unwrap_or(0))
        .sum()
}

/// The byte length of `text` padded on the right to `width` display columns.
fn padded_len(text: &str, width: usize) -> usize {
    text.len() + width.saturating_sub(display_width(text))
}

/// Pads `text` on the right to `width` display columns, never truncating it.
fn pad_right(text: &str, width: usize) -> String {
    let len = display_width(text);
    if len >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}

/// Centres `text` in `width` display columns, truncating from the right if it is
/// wider.
fn centre(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut kept = String::new();
    for character in text.chars() {
        let cells = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + cells > width {
            break;
        }
        kept.push(character);
        used += cells;
    }
    let left = (width - used) / 2;
    let right = width - used - left;
    let mut out = String::new();
    out.push_str(&" ".repeat(left));
    out.push_str(&kept);
    out.push_str(&" ".repeat(right));
    out
}

fn lines_of(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

fn widest(text: &str) -> usize {
    lines_of(text)
        .into_iter()
        .map(display_width)
        .max()
        .unwrap_or(0)
}

/// The exact byte length a split would render, or `None` on overflow.
fn split_bytes(
    left_lines: &[&str],
    right_lines: &[&str],
    left_width: usize,
    right_width: usize,
    gap: usize,
) -> Option<usize> {
    let rows = left_lines.len().max(right_lines.len());
    let mut total = 0usize;
    for row in 0..rows {
        let left = left_lines.get(row).copied().unwrap_or("");
        let right = right_lines.get(row).copied().unwrap_or("");
        let line = padded_len(left, left_width)
            .checked_add(gap)?
            .checked_add(padded_len(right, right_width))?;
        total = total.checked_add(line)?;
        if row + 1 < rows {
            total = total.checked_add(1)?;
        }
    }
    Some(total)
}

fn frame(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let title = text_argument(span, function, args, 0)?;
    if title.contains('\n') || title.contains('\r') {
        return Err(runtime(
            span,
            format!("{function} requires a one-line title, but the title has a line break"),
        ));
    }
    let width = dimension(span, function, args, 1, 2)?;
    let height = dimension(span, function, args, 2, 2)?;
    let inner = width - 2;

    let mut lines: Vec<String> = Vec::with_capacity(height);
    lines.push(format!("+{}+", "-".repeat(inner)));
    if height > 2 {
        lines.push(format!("|{}|", centre(title, inner)));
        for _ in 3..height {
            lines.push(format!("|{}|", " ".repeat(inner)));
        }
    }
    lines.push(format!("+{}+", "-".repeat(inner)));
    Ok(Value::Text(lines.join("\n")))
}

fn hsplit(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let left = text_argument(span, function, args, 0)?;
    let right = text_argument(span, function, args, 1)?;
    let gap = dimension(span, function, args, 2, 0)?;

    let left_width = widest(left);
    let right_width = widest(right);
    let left_lines = lines_of(left);
    let right_lines = lines_of(right);
    let rows = left_lines.len().max(right_lines.len());

    match split_bytes(&left_lines, &right_lines, left_width, right_width, gap) {
        Some(bytes) if bytes <= MAX_RENDER_BYTES => {}
        _ => {
            return Err(runtime(
                span,
                format!(
                    "{function} requires a rendered output no greater than {MAX_RENDER_BYTES} bytes"
                ),
            ))
        }
    }

    let mut rendered: Vec<String> = Vec::with_capacity(rows);
    for row in 0..rows {
        let l = left_lines.get(row).copied().unwrap_or("");
        let r = right_lines.get(row).copied().unwrap_or("");
        rendered.push(format!(
            "{}{}{}",
            pad_right(l, left_width),
            " ".repeat(gap),
            pad_right(r, right_width)
        ));
    }
    Ok(Value::Text(rendered.join("\n")))
}

fn vsplit(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let top = text_argument(span, function, args, 0)?;
    let bottom = text_argument(span, function, args, 1)?;

    match top
        .len()
        .checked_add(1)
        .and_then(|n| n.checked_add(bottom.len()))
    {
        Some(bytes) if bytes <= MAX_RENDER_BYTES => {}
        _ => {
            return Err(runtime(
                span,
                format!(
                    "{function} requires a rendered output no greater than {MAX_RENDER_BYTES} bytes"
                ),
            ))
        }
    }

    Ok(Value::Text(format!("{top}\n{bottom}")))
}

fn gauge(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let ratio = match args.first().kind() {
        Some(ValueKind::Number(number)) => number,
        Some(other) => {
            return Err(runtime(
                span,
                format!(
                    "{function} requires a number ratio, not a {}",
                    other.type_name()
                ),
            ))
        }
        None => return Err(runtime(span, format!("{function} requires a number ratio"))),
    };
    if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
        return Err(runtime(
            span,
            format!("{function} requires a ratio between 0 and 1"),
        ));
    }
    let width = dimension(span, function, args, 1, 1)?;
    let filled = (ratio * width as f64).round() as usize;
    let filled = filled.min(width);
    let percent = (ratio * 100.0).round() as i64;
    Ok(Value::Text(format!(
        "[{}{}] {}%",
        "#".repeat(filled),
        "-".repeat(width - filled),
        percent
    )))
}

/// Reads one option as a single line of text, refusing anything else by name.
fn option_text<'a>(span: Span, function: &str, item: &'a Value, index: usize) -> Result<&'a str> {
    let text = match item.kind_ref() {
        Some(ValueKind::Text(text)) => text.as_str(),
        _ => {
            return Err(runtime(
                span,
                format!(
                    "{function} requires text options, but option {} is a {}",
                    index + 1,
                    item.type_name()
                ),
            ))
        }
    };
    if text.contains('\n') || text.contains('\r') {
        return Err(runtime(
            span,
            format!(
                "{function} requires one-line options, but option {} has a line break",
                index + 1
            ),
        ));
    }
    Ok(text)
}

fn list(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let items = list_argument(span, function, args, 0)?;
    if items.is_empty() {
        return Err(runtime(
            span,
            format!("{function} requires at least one option"),
        ));
    }
    let selected = whole_number(span, function, args, 1)?;
    if selected >= items.len() {
        return Err(runtime(
            span,
            format!(
                "{function} selected index {selected} is out of range for {} options",
                items.len()
            ),
        ));
    }

    let mut lines: Vec<String> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let text = option_text(span, function, item, index)?;
        let marker = if index == selected { "> " } else { "  " };
        lines.push(format!("{marker}{text}"));
    }
    Ok(Value::Text(lines.join("\n")))
}

fn select(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let items = list_argument(span, function, args, 0)?;
    if items.is_empty() {
        return Err(runtime(
            span,
            format!("{function} requires at least one option"),
        ));
    }
    let selected = whole_number(span, function, args, 1)?;
    if selected >= items.len() {
        return Err(runtime(
            span,
            format!(
                "{function} selected index {selected} is out of range for {} options",
                items.len()
            ),
        ));
    }
    let key = text_argument(span, function, args, 2)?;
    for (index, item) in items.iter().enumerate() {
        option_text(span, function, item, index)?;
    }

    let next = match key.to_ascii_lowercase().as_str() {
        "up" | "k" => {
            if selected == 0 {
                items.len() - 1
            } else {
                selected - 1
            }
        }
        "down" | "j" => (selected + 1) % items.len(),
        "home" => 0,
        "end" => items.len() - 1,
        _ => selected,
    };
    Ok(Value::Number(next as f64))
}

fn poll_key(span: Span, function: &str, args: &[Value]) -> Result<Value> {
    let events = list_argument(span, function, args, 0)?;
    let mut first = None;
    for (index, event) in events.iter().enumerate() {
        match event.kind() {
            ValueKind::Text(key) => {
                if first.is_none() {
                    first = Some(key.clone());
                }
            }
            other => {
                return Err(runtime(
                    span,
                    format!(
                        "{function} requires text key events, but event {} is a {}",
                        index + 1,
                        other.type_name()
                    ),
                ))
            }
        }
    }
    Ok(match first {
        Some(key) => Value::Text(key),
        None => Value::Nothing(),
    })
}

/// Answers a `tui_*` call, or `None` when `name` is not one of them.
pub fn builtin(span: Span, name: &str, args: &[Value]) -> Result<Option<Value>> {
    let value = match name {
        "tui_frame" => frame(span, "tui.frame", args)?,
        "tui_hsplit" => hsplit(span, "tui.hsplit", args)?,
        "tui_vsplit" => vsplit(span, "tui.vsplit", args)?,
        "tui_gauge" => gauge(span, "tui.gauge", args)?,
        "tui_list" => list(span, "tui.list", args)?,
        "tui_select" => select(span, "tui.select", args)?,
        "tui_poll_key" => poll_key(span, "tui.poll_key", args)?,
        _ => return Ok(None),
    };
    Ok(Some(value))
}
