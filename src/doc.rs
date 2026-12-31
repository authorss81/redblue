//! Extracts `///` doc-comments and declarations into Markdown API reference.
//!
//! `rb doc <file>` reads a Redblue source file, validates it with the normal
//! lexer and parser, and renders every module, object, method, function,
//! constant and field as deterministic GitHub-flavoured Markdown. The prose of
//! a declaration is the run of `///` lines immediately above it; ordinary `//`
//! comment lines between the run and the declaration are skipped, and multiple
//! `///` runs separated only by ordinary comments are merged, while a blank line
//! detaches the run. A declaration with no such run is still listed and marked
//! `_No documentation._` so a reader can see that the gap is real rather than an
//! extraction bug.
//!
//! The output order is source order and nothing in it depends on a hash map's
//! iteration order, so running the command twice over the same file produces
//! byte-identical Markdown.

use std::collections::HashMap;

use crate::error::Result;
use crate::lexer::Lexer;
use crate::parser::{self, Statement, Stmt, TypeExpr};

/// Renders the API reference for `source` as Markdown.
///
/// The source is tokenized and parsed first: a malformed program is a parser
/// failure naming its line, not a half-written document. The doc-comments
/// themselves are read from the source text because the lexer discards comments
/// after using them to find the start of the next token.
pub fn generate(source: &str) -> Result<String> {
    let tokens = Lexer::tokenize(source)?;
    let program = parser::parse(tokens)?;

    let blocks = doc_blocks(source);
    let mut writer = Writer {
        blocks: &blocks,
        out: String::from("# API Reference\n\n"),
    };
    writer.emit_statements(&program.statements, 2);
    Ok(writer.out)
}

/// The `///` prose that belongs to the declaration on each line.
///
/// A block is a run of consecutive `///` lines. It belongs to the next
/// declaration, skipping any ordinary `//` comment lines between the two.
/// Multiple runs separated only by ordinary comments are merged into one prose
/// block rather than silently overwriting each other. A blank line between the
/// prose and the declaration breaks the association, so a comment that documents
/// a section rather than the next item cannot silently become that item's
/// documentation.
fn doc_blocks(source: &str) -> HashMap<usize, String> {
    let lines: Vec<&str> = source.lines().collect();
    let in_string = string_lines(source);
    let mut blocks = HashMap::new();
    let mut prose = String::new();
    let mut index = 0;

    while index < lines.len() {
        // A physical line that continues a multi-line string is source text,
        // not a doc comment, an ordinary comment, or a blank separator. The
        // lexer lets a string span lines, so `///` inside one is data.
        if in_string[index] {
            index += 1;
            continue;
        }

        let line = lines[index];
        if let Some(text) = doc_line(line) {
            if !prose.is_empty() {
                prose.push('\n');
            }
            prose.push_str(text);
        } else if comment_only(line) {
            // Ordinary `//` comments between prose and the declaration are not
            // prose and are not declarations; stepping over them keeps the
            // block keyed to the line the parser actually emits.
        } else if line.trim().is_empty() {
            // A blank line detaches any prose collected so far.
            prose.clear();
        } else if !prose.is_empty() {
            // `index` is zero-based, so its one-based line is one more.
            blocks.insert(index + 1, prose.trim_end().to_string());
            prose.clear();
        }
        index += 1;
    }

    blocks
}

/// Whether each physical line begins inside a multi-line string literal.
///
/// Doc comments are read from raw lines, so the extractor has to know which
/// lines are really code: a string may contain newlines, and a `///` or `//`
/// inside one is data rather than documentation. The scan follows the lexer's
/// rules for strings and line comments, including backslash escapes.
fn string_lines(source: &str) -> Vec<bool> {
    let mut in_string = false;
    let mut escaped = false;
    let mut lines_in_string = Vec::new();

    for line in source.lines() {
        lines_in_string.push(in_string);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
            } else if c == '/' && chars.peek() == Some(&'/') {
                // The rest of a line comment cannot open or close a string.
                break;
            } else if c == '"' {
                in_string = true;
                escaped = false;
            }
        }
    }

    lines_in_string
}

/// True for a line that is only a comment, so `doc_blocks` can step over it.
///
/// `///` and `////` are included: a run of `///` has already been collected as
/// prose by the time this is consulted, and `////` is an ordinary comment.
fn comment_only(line: &str) -> bool {
    line.trim_start().starts_with("//")
}

/// The prose of one `///` line, or `None` for any other line.
///
/// `////` is an ordinary comment, not documentation, so it is refused here for
/// the same reason Rust refuses it: a banner of slashes is not prose.
fn doc_line(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("///")?;
    if rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

struct Writer<'a> {
    blocks: &'a HashMap<usize, String>,
    out: String,
}

impl Writer<'_> {
    fn emit_statements(&mut self, statements: &[Stmt], depth: usize) {
        for stmt in statements {
            self.emit_statement(stmt, depth);
        }
    }

    fn emit_statement(&mut self, stmt: &Stmt, depth: usize) {
        match &stmt.statement {
            Statement::Module { name, body } => {
                self.heading(depth, &format!("Module {name}"));
                self.prose(stmt.span.line);
                self.emit_statements(body, depth + 1);
            }
            Statement::Object {
                name,
                type_params,
                extends,
                body,
            } => {
                let params = if type_params.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", type_params.join(", "))
                };
                let signature = match extends {
                    Some(base) => format!("object {name}{params} extends {base}"),
                    None => format!("object {name}{params}"),
                };
                self.heading(depth, &signature);
                self.prose(stmt.span.line);
                self.emit_statements(body, depth + 1);
            }
            Statement::Function { name, params, .. } => {
                self.heading(depth, &format!("to {}({})", name, params.join(", ")));
                self.prose(stmt.span.line);
            }
            Statement::AsyncFunction { name, params, .. } => {
                self.heading(depth, &format!("async to {}({})", name, params.join(", ")));
                self.prose(stmt.span.line);
            }
            Statement::Method {
                name,
                params,
                has_can,
                ..
            } => {
                let keyword = if *has_can { "to can" } else { "to" };
                self.heading(depth, &format!("{keyword} {}({})", name, params.join(", ")));
                self.prose(stmt.span.line);
            }
            Statement::Has { name, default } => {
                let signature = if default.is_some() {
                    format!("has {name} default ...")
                } else {
                    format!("has {name}")
                };
                self.heading(depth, &signature);
                self.prose(stmt.span.line);
            }
            Statement::Constant { name, .. } => {
                self.heading(depth, &format!("constant {name}"));
                self.prose(stmt.span.line);
            }
            Statement::Enum {
                name,
                type_params,
                variants,
            } => {
                let params = if type_params.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", type_params.join(", "))
                };
                self.heading(depth, &format!("enum {name}{params}"));
                self.prose(stmt.span.line);
                for variant in variants {
                    let signature = if variant.payload.is_empty() {
                        variant.name.clone()
                    } else {
                        format!(
                            "{} of {}",
                            variant.name,
                            variant
                                .payload
                                .iter()
                                .map(TypeExpr::describe)
                                .collect::<Vec<_>>()
                                .join(" and ")
                        )
                    };
                    self.heading(depth + 1, &signature);
                }
            }
            _ => {}
        }
    }

    fn heading(&mut self, depth: usize, signature: &str) {
        let level = depth.clamp(1, 6);
        self.out.push_str(&"#".repeat(level));
        self.out.push_str(" `");
        self.out.push_str(signature);
        self.out.push_str("`\n\n");
    }

    fn prose(&mut self, line: usize) {
        match self.blocks.get(&line) {
            Some(text) if !text.trim().is_empty() => {
                self.out.push_str(text.trim_end());
                self.out.push_str("\n\n");
            }
            _ => self.out.push_str("_No documentation._\n\n"),
        }
    }
}
