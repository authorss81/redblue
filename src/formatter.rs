use crate::dialect::Dialect;
use crate::error::Span;
use crate::lexer::{Lexer, TokenKind};
use crate::parser::{
    Annotation, AnnotationTarget, BinaryOp, Expr, Program, Statement, Stmt, TypeExpr, UnaryOp,
};

/// A `//` comment recovered from the source text, together with the line it was
/// written on.
///
/// The lexer throws comments away, so the formatter reads them back out of the
/// source itself and re-attaches them by line number: [`Stmt::span`] says where
/// each statement begins, so every comment above that line is emitted just
/// before it.
struct Comment {
    line: usize,
    text: String,
}

/// How tightly an operator binds, loosest first. Mirrors the parser's own
/// ladder (`parse_or` → `parse_and` → `parse_comparison` → `parse_addition` →
/// `parse_multiplication` → `parse_unary` → `parse_postfix`), because the
/// formatter prints the tree it is given and has to put back every pair of
/// parentheses the source used to force a different grouping.
const PRECEDENCE_OR: u8 = 1;
const PRECEDENCE_AND: u8 = 2;
const PRECEDENCE_COMPARISON: u8 = 3;
const PRECEDENCE_ADDITION: u8 = 4;
const PRECEDENCE_MULTIPLICATION: u8 = 5;
const PRECEDENCE_UNARY: u8 = 6;
const PRECEDENCE_PRIMARY: u8 = 7;

fn binary_precedence(op: &BinaryOp) -> u8 {
    match op {
        BinaryOp::Or => PRECEDENCE_OR,
        BinaryOp::And => PRECEDENCE_AND,
        BinaryOp::Equal
        | BinaryOp::NotEqual
        | BinaryOp::Less
        | BinaryOp::LessEqual
        | BinaryOp::Greater
        | BinaryOp::GreaterEqual
        | BinaryOp::In => PRECEDENCE_COMPARISON,
        BinaryOp::Add | BinaryOp::Sub => PRECEDENCE_ADDITION,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => PRECEDENCE_MULTIPLICATION,
    }
}

/// The precedence an expression prints at: the precedence of its loosest
/// operator, or [`PRECEDENCE_PRIMARY`] when it is an atom.
fn expression_precedence(expr: &Expr) -> u8 {
    match expr {
        Expr::Binary { op, .. } => binary_precedence(op),
        Expr::Unary { .. } => PRECEDENCE_UNARY,
        // `expect … to be …` parses as a whole expression, so nothing may bind
        // into it and anything it holds must be parenthesised around it.
        Expr::Expect { .. } => 0,
        Expr::ChannelReceive { .. } | Expr::Spawn { .. } | Expr::Await { .. } => PRECEDENCE_UNARY,
        _ => PRECEDENCE_PRIMARY,
    }
}

/// Whether a returned expression needs its parentheses kept in the terse
/// `ret <expr>` form.
///
/// `at` is not a reserved word: it is both the index operator and a perfectly
/// good variable or function name. The parser's lookahead leaves
/// `ret at <operand>` to the expression parser, so `ret at[0]`, `ret at(0)`
/// and `ret at - 1` read back as an index on a variable called `ret` rather
/// than as a return of `at[0]`, `at(0)` or `at - 1`. Those shapes are
/// therefore written `ret (at[0])`, whose spaced `(` the lookahead reads as a
/// return operand.
///
/// Only a token that starts an operand directly after the leading `at` is
/// ambiguous; `at`, `at.x`, `at + 1` and `not at` already read back as the
/// return they are.
fn terse_return_needs_parentheses(expr: &Expr) -> bool {
    match expr {
        // `at(…)` is a call of the variable `at`, printed tight against it.
        Expr::Call { name, .. } => name == "at",
        // A postfix chain prints its base first, so the token following the
        // leading `at` belongs to the node that wraps it: a bracket index
        // starts an operand, a property or method access does not.
        Expr::Index { object, .. } => {
            matches!(object.as_ref(), Expr::Variable(name, _) if name == "at")
                || terse_return_needs_parentheses(object)
        }
        Expr::Property { object, .. }
        | Expr::MethodCall {
            receiver: object, ..
        } => terse_return_needs_parentheses(object),
        Expr::Binary { op, left, .. } => match left.as_ref() {
            // `at - 1` prints the sign straight after `at`, and a sign is how
            // a negative operand begins (`ret at -1`), so the lookahead reads
            // it as an index on `ret`. Every other operator word or symbol is
            // not an operand start.
            Expr::Variable(name, _) if name == "at" => matches!(op, BinaryOp::Sub),
            _ => terse_return_needs_parentheses(left),
        },
        _ => false,
    }
}

/// Reads every `//` comment out of `source`, with its 1-based line.
///
/// A `//` inside a text literal is text, not a comment, so the scan tracks
/// string state exactly as the lexer does: `"` opens and closes, `\` escapes
/// the next character, and a literal may span lines.
fn collect_comments(source: &str) -> Vec<Comment> {
    let mut comments = Vec::new();
    let mut in_text = false;
    let mut escaped = false;
    let mut line = 1usize;

    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if in_text {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_text = false;
            }
            if c == '\n' {
                line += 1;
            }
            continue;
        }

        if c == '"' {
            in_text = true;
        } else if c == '/' && chars.peek() == Some(&'/') {
            let mut text = String::from("//");
            chars.next();
            while let Some(&next) = chars.peek() {
                if next == '\n' {
                    break;
                }
                text.push(next);
                chars.next();
            }
            comments.push(Comment {
                line,
                text: text.trim_end().to_string(),
            });
            continue;
        }

        if c == '\n' {
            line += 1;
        }
    }

    comments
}

/// A keyword of the source that closes or reopens a block — `else`, `catch`,
/// `finally`, `end`, and the `until` that closes a post-test loop — with the line
/// it was written on.
#[derive(Clone)]
struct Closing {
    line: usize,
    keyword: TokenKind,
}

/// Every closing keyword of the source, in the order the source wrote them.
///
/// A comment is attached to the innermost block that contains it, and the tree
/// alone cannot say where a block stops: only the closing keyword's line does.
/// With these lines, a block's tail is every comment after its last statement
/// and before its own closing keyword, which is exactly the set of comments the
/// source wrote inside that block and had nothing further to attach to.
///
/// Which keyword it is matters as much as where it is. The tree records that a
/// `try` has a catch *body* and that the body has no name — the parser takes a
/// name after `catch` only if one follows — but the same tree comes from a
/// `try` with no catch clause at all, and only the keyword on the line tells the
/// two apart. Without it a bare `catch` cannot be written back out, and the
/// branch it opens would be dropped.
fn closing_lines(tokens: &[crate::lexer::Token]) -> Vec<Closing> {
    let mut closings: Vec<Closing> = tokens
        .iter()
        .filter_map(|token| {
            let keyword = match &token.kind {
                TokenKind::Else => TokenKind::Else,
                TokenKind::Catch => TokenKind::Catch,
                TokenKind::Finally => TokenKind::Finally,
                TokenKind::End => TokenKind::End,
                // `repeat ... until <condition>` has no `end`: its `until` is what
                // closes the body, so it is a closing keyword like the others.
                // Left out, the loop's body ran on past its own `until` and took
                // the enclosing block's `end` as its bound — a tail comment of
                // the body was written after the `until`, and a comment written
                // after the `until` was pulled up into the body.
                TokenKind::Until => TokenKind::Until,
                _ => return None,
            };
            Some(Closing {
                line: token.line,
                keyword,
            })
        })
        .collect();
    // A stable sort, so keywords written on the same line keep the order they
    // were written in: that order is the only thing that can tell them apart.
    closings.sort_by_key(|closing| closing.line);
    closings
}

/// The surface style [`Formatter`] projects the tree into.
///
/// Both styles parse to the same AST: the formatter only changes how an
/// assignment, a return and the symbolic operators are spelled. The default is
/// [`FormatStyle::English`], which keeps `rb format` byte-for-byte compatible
/// with the canonical output existing tools depend on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormatStyle {
    /// Canonical plain-English keywords (`set ... to`, `give back`, `is`).
    #[default]
    English,
    /// Compact aliases (`let ... =`, `ret`, `==`, `!=`, `!`).
    Terse,
}

/// Compatibility alias for [`FormatStyle`] used by callers that name the style
/// a format style rather than a format enum.
pub type Style = FormatStyle;

impl FormatStyle {
    /// Every `--style` spelling [`FormatStyle::parse`] accepts, in the order
    /// diagnostics and help text list them.
    pub const ACCEPTED: [&'static str; 4] = ["english", "canonical", "terse", "compact"];

    /// The accepted spellings separated by `|`, for `--style=...` usage text.
    pub fn accepted_alternatives() -> String {
        Self::ACCEPTED.join("|")
    }

    /// The accepted spellings separated by `, `, for diagnostics.
    pub fn accepted_spellings() -> String {
        Self::ACCEPTED.join(", ")
    }

    /// Parses the value of `--style=...`, accepting the documented names plus
    /// the roadmap's `compact` and `canonical` synonyms.
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "english" | "canonical" => Some(Self::English),
            "terse" | "compact" => Some(Self::Terse),
            _ => None,
        }
    }

    /// The canonical lowercase name printed in diagnostics and help.
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "english",
            Self::Terse => "terse",
        }
    }
}

pub struct Formatter {
    indent: usize,
    output: String,
    comments: Vec<Comment>,
    next_comment: usize,
    closing_lines: Vec<Closing>,
    next_closing: usize,
    last_line: usize,
    /// The source line of each contract clause head, in the order the parser
    /// read them, so comments around a clause stay attached to its line.
    clause_lines: Vec<usize>,
    next_clause: usize,
    /// The program's gradual type annotations, so a formatted program keeps the
    /// annotations it wrote — an annotation dropped by the formatter would
    /// silently stop the analyzer from checking the program.
    annotations: Vec<Annotation>,
    style: FormatStyle,
    /// The keyword dialect the source being formatted is written in. The
    /// output is always canonical English; dialect projection happens after
    /// formatting, on the keyword tokens of the result.
    input_dialect: Dialect,
}

impl Formatter {
    pub fn new() -> Self {
        Self::with_style(FormatStyle::English)
    }

    /// A formatter that writes `style` on every call until [`Formatter::set_style`]
    /// changes it.
    pub fn with_style(style: FormatStyle) -> Self {
        Self {
            indent: 0,
            output: String::new(),
            comments: Vec::new(),
            next_comment: 0,
            closing_lines: Vec::new(),
            next_closing: 0,
            last_line: 0,
            clause_lines: Vec::new(),
            next_clause: 0,
            annotations: Vec::new(),
            style,
            input_dialect: Dialect::English,
        }
    }

    /// A formatter that reads source written in `dialect`.
    ///
    /// The tree it builds is the canonical one, so formatting dialect source
    /// produces canonical English output.
    pub fn with_input_dialect(mut self, dialect: Dialect) -> Self {
        self.input_dialect = dialect;
        self
    }

    /// The style this formatter writes.
    pub fn style(&self) -> FormatStyle {
        self.style
    }

    /// Changes the style used by later [`Formatter::format`] calls.
    pub fn set_style(&mut self, style: FormatStyle) {
        self.style = style;
    }

    /// Formats `source`, replacing whatever a previous call left behind: a
    /// formatter is reusable, and one source must never inherit another's text.
    pub fn format(&mut self, source: &str) -> Result<String, String> {
        let tokens = Lexer::tokenize_in(source, self.input_dialect)
            .map_err(|e| format!("Lexer error: {}", e))?;

        // Read before the parser takes the tokens: the line of the `else`,
        // `catch`, `finally` or `end` that closes a block is what tells the
        // formatter where that block stops, and nothing else in the tree says.
        self.closing_lines = closing_lines(&tokens);

        let mut parser = crate::parser::Parser::new(tokens);
        let program = parser.parse().map_err(|e| format!("Parser error: {}", e))?;

        self.annotations = program.annotations.clone();
        self.clause_lines = parser.contract_clause_lines().to_vec();
        self.indent = 0;
        self.output = String::new();
        self.comments = collect_comments(source);
        self.next_comment = 0;
        self.next_closing = 0;
        self.next_clause = 0;
        self.last_line = 0;

        self.format_program(&program);

        // Exactly one trailing newline, so a formatted file ends the way every
        // text file should and `--check` can compare the bytes exactly.
        if !self.output.is_empty() && !self.output.ends_with('\n') {
            self.newline();
        }

        Ok(self.output.clone())
    }

    fn format_program(&mut self, program: &Program) {
        self.format_statements(&program.statements);
        // Comments inside the last block, or after the last statement, have no
        // later statement to attach to; they keep their text at the end.
        self.emit_comments(usize::MAX);
    }

    /// Writes each statement on its own line, and the comments that precede it.
    fn format_statements(&mut self, body: &[Stmt]) {
        for stmt in body {
            self.emit_comments(stmt.span.line);
            self.last_line = self.last_line.max(stmt.span.line);
            self.write_indent();
            self.format_statement(stmt);
            self.write_trailing_comment(stmt.span.line);
            self.newline();
        }
    }

    /// Writes `ret [expr]` for either return statement in the terse style.
    ///
    /// `ret at[0]` would re-parse as an index on a variable called `ret`, so a
    /// return that begins with `at` keeps parentheses.
    fn write_terse_return(&mut self, expr: &Option<Expr>) {
        match expr {
            None => self.write("ret"),
            Some(e) => {
                self.write("ret ");
                let parenthesise = terse_return_needs_parentheses(e);
                if parenthesise {
                    self.write("(");
                }
                self.format_expression(e);
                if parenthesise {
                    self.write(")");
                }
            }
        }
    }

    /// Writes one statement's own text, without the comments that precede it —
    /// [`Formatter::format_statements`] has already written those, and the
    /// indentation with them.
    fn format_statement(&mut self, stmt: &Stmt) {
        match &stmt.statement {
            Statement::Say(expr) => {
                self.write("say ");
                self.format_expression(expr);
            }
            Statement::Print(expr) => {
                self.write("print ");
                self.format_expression(expr);
            }
            Statement::Send { value, channel } => {
                self.write("send ");
                self.format_expression(value);
                self.write(" to ");
                self.format_expression(channel);
            }
            Statement::Set { name, value } => {
                // A binding annotation (`set x : number to 1`) has no terse
                // spelling, so keep the English form for that one shape rather
                // than emitting a `let` line that drops the annotation.
                let annotated = self.annotations.iter().any(|annotation| {
                    annotation.target
                        == AnnotationTarget::Binding {
                            statement: stmt.span,
                        }
                });
                if self.style == FormatStyle::Terse && !annotated {
                    self.write("let ");
                    self.write(name);
                    self.write(" = ");
                } else {
                    self.write("set ");
                    self.write(name);
                    self.write_annotation(AnnotationTarget::Binding {
                        statement: stmt.span,
                    });
                    self.write(" to ");
                }
                self.format_expression(value);
            }
            Statement::SetMultiple { names, values } => {
                // `this` is accepted as a target by `set this, b to …`, but
                // the terse parser refuses `let this, … =` because `this` is
                // only a single-target terse target. Printing the terse form
                // for this tree would therefore emit a file its own parser
                // rejects, so keep the English spelling for this one shape.
                let terse =
                    self.style == FormatStyle::Terse && !names.iter().any(|name| name == "this");
                self.write(if terse { "let " } else { "set " });
                for (i, name) in names.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.write(name);
                }
                self.write(if terse { " = " } else { " to " });
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.format_expression(value);
                }
            }
            Statement::Constant { name, value } => {
                self.write("constant ");
                self.write(name);
                self.write_annotation(AnnotationTarget::Constant {
                    statement: stmt.span,
                });
                self.write(" to ");
                self.format_expression(value);
            }
            Statement::SetProperty {
                object,
                property,
                value,
            } => {
                self.write(if self.style == FormatStyle::Terse {
                    "let "
                } else {
                    "set "
                });
                self.write(object);
                self.write(".");
                self.write(property);
                self.write(if self.style == FormatStyle::Terse {
                    " = "
                } else {
                    " to "
                });
                self.format_expression(value);
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.format_if(stmt.span.line, condition, then_branch, else_branch);
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                self.write("when ");
                self.format_expression(value);
                self.newline();
                for arm in arms {
                    self.write_indent();
                    self.write("matches ");
                    self.write(&arm.pattern.to_string());
                    if let Some(guard) = &arm.guard {
                        self.write(" if ");
                        self.format_expression(guard);
                    }
                    self.write(" then");
                    self.newline();
                    self.format_block(&arm.body);
                }
                if let Some(body) = otherwise {
                    self.write_indent();
                    self.write("otherwise");
                    self.newline();
                    self.format_block(body);
                }
                self.write_keyword_line("end");
            }
            Statement::Unless { condition, body } => {
                self.write("unless ");
                self.format_expression(condition);
                // `then` is not optional to the parser.
                self.write(" then");
                self.newline();
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Using {
                resource,
                name,
                body,
            } => {
                self.write("using ");
                self.format_expression(resource);
                self.write(" as ");
                self.write(name);
                self.write(" then");
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::ForEach {
                variable,
                iterable,
                body,
            } => {
                self.write("for each ");
                self.write(variable);
                self.write(" in ");
                self.format_expression(iterable);
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::ParallelForEach {
                variable,
                iterable,
                body,
            } => {
                self.write("parallel for each ");
                self.write(variable);
                self.write(" in ");
                self.format_expression(iterable);
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::ForRange {
                variable,
                start,
                end,
                step,
                body,
            } => {
                self.write("for each ");
                self.write(variable);
                self.write(" from ");
                self.format_expression(start);
                self.write(" to ");
                self.format_expression(end);
                if let Some(s) = step {
                    self.write(" by ");
                    self.format_expression(s);
                }
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Repeat { count, body } => {
                self.write("repeat ");
                self.format_expression(count);
                self.write(" times");
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                self.write("repeat");
                self.open_line(stmt.span.line);
                self.format_block(body);
                // `format_block` left `last_line` on the `until` line — it is a
                // closing keyword now, like `end` — so a comment written at the
                // end of that line is still recognised. It goes after the
                // condition rather than after the `until`, for the reason the
                // `catch` name is written the same way: a word written after a
                // comment lands in it.
                self.write_indent();
                self.write("until ");
                self.format_expression(condition);
                self.write_trailing_comment(self.last_line);
            }
            Statement::While { condition, body } => {
                self.write("while ");
                self.format_expression(condition);
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Break => {
                self.write("break");
            }
            Statement::Skip => {
                self.write("skip");
            }
            Statement::Return(expr) => {
                if self.style == FormatStyle::Terse {
                    self.write_terse_return(expr);
                } else {
                    self.write("return");
                    if let Some(e) = expr {
                        self.write(" ");
                        self.format_expression(e);
                    }
                }
            }
            Statement::GiveBack(expr) => {
                if self.style == FormatStyle::Terse {
                    self.write_terse_return(expr);
                } else {
                    self.write("give back");
                    if let Some(e) = expr {
                        self.write(" ");
                        self.format_expression(e);
                    }
                }
            }
            Statement::Function {
                name,
                type_params,
                params,
                body,
                cache,
                visibility,
                needs,
                guarantees,
            } => {
                if !visibility.is_public() {
                    self.write("private ");
                }
                if let Some(capacity) = cache {
                    self.write(&format!("lru_cache({capacity}) "));
                }
                let keyword = if cache.is_none() && self.style == FormatStyle::Terse {
                    "fn "
                } else {
                    "to "
                };
                self.write_signature_with_types(keyword, name, type_params, params, stmt.span);
                self.open_line(stmt.span.line);
                self.format_contract_body(body, needs, guarantees);
                self.write_keyword_line("end");
            }
            Statement::AsyncFunction {
                name,
                type_params,
                params,
                body,
                cache,
                visibility,
                needs,
                guarantees,
            } => {
                if !visibility.is_public() {
                    self.write("private ");
                }
                if let Some(capacity) = cache {
                    self.write(&format!("lru_cache({capacity}) "));
                }
                self.write_signature_with_types("async to ", name, type_params, params, stmt.span);
                self.open_line(stmt.span.line);
                self.format_contract_body(body, needs, guarantees);
                self.write_keyword_line("end");
            }
            Statement::Method {
                name,
                type_params,
                params,
                body,
                cache,
                has_can,
                needs,
                guarantees,
            } => {
                if let Some(capacity) = cache {
                    self.write(&format!("lru_cache({capacity}) "));
                }
                let keyword = if *has_can { "to can " } else { "to " };
                self.write_signature_with_types(keyword, name, type_params, params, stmt.span);
                self.open_line(stmt.span.line);
                self.format_contract_body(body, needs, guarantees);
                self.write_keyword_line("end");
            }
            Statement::Has { name, default } => {
                self.write("has ");
                self.write(name);
                self.write_annotation(AnnotationTarget::Field {
                    statement: stmt.span,
                });
                if let Some(expr) = default {
                    self.write(" default ");
                    self.format_expression(expr);
                }
            }
            Statement::Object {
                name,
                type_params,
                extends,
                body,
            } => {
                self.write("object ");
                self.write(name);
                self.write_type_params(type_params);
                if let Some(parent) = extends {
                    self.write(" extends ");
                    self.write(parent);
                }
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Enum {
                name,
                type_params,
                variants,
            } => {
                self.write("enum ");
                self.write(name);
                self.write_type_params(type_params);
                self.open_line(stmt.span.line);
                for variant in variants {
                    self.write("    ");
                    self.write(&variant.name);
                    if !variant.payload.is_empty() {
                        self.write(" of ");
                        for (index, ty) in variant.payload.iter().enumerate() {
                            if index > 0 {
                                self.write(" and ");
                            }
                            self.write(&ty.describe());
                        }
                    }
                    self.newline();
                }
                self.write_keyword_line("end");
            }
            Statement::Module { name, body } => {
                self.write("module ");
                self.write(name);
                self.newline();
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Export { names, all } => {
                self.write("export ");
                if *all {
                    self.write("all");
                }
                for (i, exported) in names.iter().enumerate() {
                    if *all || i > 0 {
                        self.write(", ");
                    }
                    self.write(exported);
                }
            }
            Statement::Try {
                body,
                catch_var,
                catch_kind,
                catch_body,
                finally_body,
            } => {
                self.write("try");
                self.open_line(stmt.span.line);
                // Which keyword closed the block just written — `catch` if the
                // source has a catch clause, `end` if it has none. Reassigned
                // when a catch clause is written, because then the catch body's
                // own closing keyword is the one the `finally` is judged against.
                let mut closed_by = self.format_block(body);

                // A bare `catch` — one with no name binding — is legal: the parser
                // leaves catch_var as None and still collects catch_body. Gating
                // the whole block on `Some(var)` DELETED the body: the formatter
                // silently discarded code the user wrote, which is the worst
                // thing a formatter can do.
                match catch_var {
                    Some(var) => {
                        // `catch` takes the error's name, so it cannot go through
                        // `write_keyword_line`: that helper ends the line with the
                        // trailing comment, and a name written after a comment
                        // lands in it — `catch err // note` came out as
                        // `catch // noteerr`, which does not read back at all. The
                        // name is written first, then the one trailing comment.
                        self.write_indent();
                        self.write("catch ");
                        // The kind a typed handler matches is part of the handler
                        // and not a note on it, so it is written between the
                        // keyword and the name. It comes first because dropping it
                        // would widen the handler into one that catches failures
                        // it was written not to catch — the formatter deleting a
                        // restriction the program depends on is worse than
                        // leaving the line alone.
                        match catch_kind {
                            // A typed handler's name is the word `error` unless
                            // the source gave it another one, and writing that
                            // word back after the kind would say the same thing
                            // twice: `catch error of Io error`.
                            Some(kind) => {
                                self.write("error of ");
                                self.write(kind.name());
                                if var != "error" {
                                    self.write(" ");
                                    self.write(var);
                                }
                            }
                            None => self.write(var),
                        }
                        self.write_trailing_comment(self.last_line);
                        self.newline();
                        closed_by = self.format_block(catch_body);
                    }
                    // The name is optional to the parser, so a nameless `catch` is
                    // a catch clause like any other and the body after it has to
                    // be written back out. The tree cannot tell a nameless `catch`
                    // from no `catch` at all — both are `None` with an empty body
                    // — so the keyword the source wrote is what decides, with the
                    // body as a second witness. A nameless `catch` may carry a
                    // trailing comment like any other line.
                    None if closed_by == Some(TokenKind::Catch) || !catch_body.is_empty() => {
                        self.write_keyword_line("catch");
                        self.newline();
                        closed_by = self.format_block(catch_body);
                    }
                    None => {}
                }

                // As with `else`: a `finally` the source wrote is written back
                // even when its body holds nothing, or the comment trailing that
                // line migrates onto the `end`.
                if closed_by == Some(TokenKind::Finally) || !finally_body.is_empty() {
                    self.write_keyword_line("finally");
                    self.newline();
                    self.format_block(finally_body);
                }
                self.write_keyword_line("end");
            }
            Statement::Import(items) => {
                self.write("import ");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.write(&item.name);
                    if let Some(alias) = &item.alias {
                        self.write(" to ");
                        self.write(alias);
                    }
                }
            }
            Statement::Test { name, body } => {
                self.write("test ");
                self.format_string_literal(name);
                self.open_line(stmt.span.line);
                self.format_block(body);
                self.write_keyword_line("end");
            }
            Statement::Expr(expr) => {
                self.format_expression(expr);
            }
        }
    }

    /// Writes an `if` and its arms, leaving the first line's indentation to the
    /// caller.
    ///
    /// The parser models an `else if` arm as a single nested `Statement::If` in
    /// `else_branch`. Writing that through [`Formatter::format_block`] would
    /// put the `else` on its own line, indent the arm and close it with its own
    /// `end` — turning the chain `SPEC.md` documents back into the two-`end`
    /// nested form. When the nested `if` begins on the same line as the `else`,
    /// the source wrote a chain arm, so it is written as `else if …` and the
    /// chain's one `end` is left to the outermost arm.
    ///
    /// An `if` that begins on a later line is the nested-statement form, and is
    /// still written by [`Formatter::format_block`] with its own `end`.
    fn format_if(
        &mut self,
        line: usize,
        condition: &Expr,
        then_branch: &[Stmt],
        else_branch: &[Stmt],
    ) {
        self.write("if ");
        self.format_expression(condition);
        // `then` is not optional to the parser.
        self.write(" then");
        self.open_line(line);
        let closed_by = self.format_block(then_branch);

        let chain = match else_branch {
            [Stmt {
                span,
                statement:
                    Statement::If {
                        condition,
                        then_branch,
                        else_branch,
                    },
            }] if closed_by == Some(TokenKind::Else) && span.line == self.last_line => {
                Some((span.line, condition, then_branch, else_branch))
            }
            _ => None,
        };

        if let Some((arm_line, condition, then_branch, else_branch)) = chain {
            self.write_indent();
            self.write("else ");
            self.format_if(arm_line, condition, then_branch, else_branch);
            return;
        }

        // An `else` the source wrote is written back even when its branch
        // holds nothing. Dropping it because the branch is empty loses
        // the comment the author put at the end of that line — with the
        // keyword gone there is nothing for `// …` to trail, and
        // `write_keyword_line("end")` re-attached it as `end // …`, a
        // note about the else branch attached to the line that closed
        // the whole `if`. The keyword on the line closing this branch is
        // what says the author wrote one.
        if closed_by == Some(TokenKind::Else) || !else_branch.is_empty() {
            self.write_keyword_line("else");
            self.newline();
            self.format_block(else_branch);
        }
        self.write_keyword_line("end");
    }

    /// Writes a block's statements, each on its own line, indented one level,
    /// then the comments the block ends with. Returns the keyword the source
    /// wrote to close or reopen this block — `end`, `else`, `catch` or
    /// `finally` — or `None` when there was none.
    ///
    /// A comment written after the block's last statement has no statement to
    /// attach to, so without this it would be flushed once the whole enclosing
    /// statement was done — outside the block, at the outer indentation, and in
    /// an `if`/`else` inside the *other* branch, where it would read as a note
    /// on that branch's first statement. The closing keyword's line is the bound
    /// that keeps those comments where the author put them.
    fn format_block(&mut self, body: &[Stmt]) -> Option<TokenKind> {
        self.indent();
        self.format_statements(body);
        let keyword = self.emit_block_tail();
        self.dedent();
        keyword
    }

    /// Writes a callable's contract clauses around its body, indented one
    /// level like the body itself.
    fn format_contract_body(&mut self, body: &[Stmt], needs: &[Expr], guarantees: &[Expr]) {
        self.indent();
        for condition in needs {
            let line = self.next_clause_line();
            self.emit_comments(line);
            self.last_line = self.last_line.max(line);
            self.write_indent();
            self.write("needs ");
            self.format_expression(condition);
            self.write_trailing_comment(line);
            self.newline();
        }
        self.format_statements(body);
        for condition in guarantees {
            let line = self.next_clause_line();
            self.emit_comments(line);
            self.last_line = self.last_line.max(line);
            self.write_indent();
            self.write("guarantees ");
            self.format_expression(condition);
            self.write_trailing_comment(line);
            self.newline();
        }
        let _ = self.emit_block_tail();
        self.dedent();
    }

    /// The source line of the next contract clause head. The parser recorded
    /// them in the same order this formatter writes them; if a program was
    /// built without the parser's record, fall back to the last written line
    /// rather than panic.
    fn next_clause_line(&mut self) -> usize {
        let line = self
            .clause_lines
            .get(self.next_clause)
            .copied()
            .unwrap_or(self.last_line);
        if self.next_clause < self.clause_lines.len() {
            self.next_clause += 1;
        }
        line
    }

    /// Writes the comments between the block just formatted and the keyword that
    /// closes it, and records that keyword's line so a comment written on the
    /// keyword's own line is still recognised as trailing it.
    ///
    /// The keyword itself is what the caller needs back: it says whether the
    /// source wrote an `else`, a bare `catch` or a `finally` here, which the tree
    /// alone cannot say when the branch that follows is empty.
    fn emit_block_tail(&mut self) -> Option<TokenKind> {
        let bound = self.closing_for_block()?;
        while let Some(comment) = self.comments.get(self.next_comment) {
            if comment.line <= self.last_line || comment.line >= bound.line {
                break;
            }
            let text = comment.text.clone();
            self.write_indent();
            self.write(&text);
            self.newline();
            self.next_comment += 1;
        }
        self.last_line = bound.line;
        Some(bound.keyword)
    }

    /// The keyword that closed the block just written.
    ///
    /// The line is the authority: the keyword that closes a block sits below the
    /// block's contents, so the first closing keyword on a later line is this
    /// block's own — even after a block written on one line has taken a keyword
    /// that the line alone would have pointed at.
    ///
    /// A block the author wrote entirely on one line has no later line to look
    /// at, and then only the order the keywords were written in can say which
    /// one closed it. That order is the same post-order the parser read them in
    /// and the formatter closes blocks in, so the next keyword not yet taken is
    /// this block's.
    fn closing_for_block(&mut self) -> Option<Closing> {
        if let Some(at) = self
            .closing_lines
            .iter()
            .position(|closing| closing.line > self.last_line)
        {
            self.next_closing = self.next_closing.max(at + 1);
            return Some(self.closing_lines[at].clone());
        }

        while self
            .closing_lines
            .get(self.next_closing)
            .is_some_and(|closing| closing.line < self.last_line)
        {
            self.next_closing += 1;
        }
        let bound = self.closing_lines.get(self.next_closing)?.clone();
        self.next_closing += 1;
        Some(bound)
    }

    fn write_type_params(&mut self, type_params: &[String]) {
        if type_params.is_empty() {
            return;
        }
        self.write("<");
        for (index, param) in type_params.iter().enumerate() {
            if index > 0 {
                self.write(", ");
            }
            self.write(param);
        }
        self.write(">");
    }

    fn write_signature_with_types(
        &mut self,
        keyword: &str,
        name: &str,
        type_params: &[String],
        params: &[String],
        statement_span: Span,
    ) {
        self.write(keyword);
        self.write(name);
        self.write_type_params(type_params);
        self.write("(");
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                self.write(", ");
            }
            self.write(param);
            self.write_annotation(AnnotationTarget::Parameter {
                statement: statement_span,
                index,
            });
        }
        self.write(")");
        self.write_annotation(AnnotationTarget::Return {
            statement: statement_span,
        });
    }

    fn write_call_type_args(&mut self, type_args: &[TypeExpr]) {
        if type_args.is_empty() {
            return;
        }
        self.write("<");
        for (index, ty) in type_args.iter().enumerate() {
            if index > 0 {
                self.write(", ");
            }
            self.write(&ty.describe());
        }
        self.write(">");
    }

    /// Writes ` : <type>` for the annotation written at `target`, or nothing
    /// where the program wrote none.
    fn write_annotation(&mut self, target: AnnotationTarget) {
        let Some(annotation) = self
            .annotations
            .iter()
            .find(|annotation| annotation.target == target)
        else {
            return;
        };
        let ty: TypeExpr = annotation.ty.clone();
        self.write(" : ");
        self.write(&ty.describe());
    }

    /// Writes `expr`, wrapping it in parentheses when it binds more loosely than
    /// `min_precedence` and would therefore re-parse as a different tree.
    fn format_expression(&mut self, expr: &Expr) {
        self.format_expression_at(expr, 0);
    }

    fn format_expression_at(&mut self, expr: &Expr, min_precedence: u8) {
        let precedence = expression_precedence(expr);
        let parenthesise = precedence < min_precedence;
        if parenthesise {
            self.write("(");
        }

        match expr {
            // Every f64 prints as a literal the lexer reads back as the same number —
            // Rust's own display is the shortest decimal that round-trips. The
            // one exception is a value that is not finite: `inf` would read
            // back as a variable called `inf`. Only a literal out of range
            // (`1e400`) can hold one, and the lexer parses it as an f64, so
            // printing the same out-of-range literal gives back the same value
            // and the program still fails the way it did.
            Expr::Number(n) => {
                if n.is_finite() {
                    self.write(&n.to_string());
                } else if *n > 0.0 {
                    self.write("1e400");
                } else {
                    self.write("-1e400");
                }
            }
            Expr::Text(s) => self.format_string_literal(s),
            Expr::YesNo(b) => self.write(if *b { "yes" } else { "no" }),
            Expr::Nothing => self.write("nothing"),
            Expr::Variable(name, _) => self.write(name),
            Expr::TypeApplication { base, type_args } => {
                self.format_expression_at(base, precedence);
                self.write_call_type_args(type_args);
            }
            Expr::Binary { op, left, right } => {
                // Every level above binds left to right, so the left side needs
                // parentheses only when it is looser than this operator, and the
                // right side when it is looser *or equal* — `1 - (2 - 3)` and
                // `1 - 2 - 3` are different programs.
                self.format_expression_at(left, precedence);
                self.write(" ");
                self.format_binary_op(op);
                self.write(" ");
                // `x is not y` is a `is not` comparison, so a right operand
                // that begins with the word `not` needs its parentheses back.
                let guard = matches!(op, BinaryOp::Equal)
                    && matches!(
                        right.as_ref(),
                        Expr::Unary {
                            op: UnaryOp::Not,
                            ..
                        }
                    );
                if guard {
                    self.write("(");
                }
                self.format_expression_at(right, precedence + 1);
                if guard {
                    self.write(")");
                }
            }
            Expr::Unary { op, expr: operand } => {
                self.format_unary_op(op);
                // English `- 1` and `-1` read the same, so the tight form stays
                // for a negative number; `not` needs its space for every operand
                // because `not1` is one identifier. Terse `!x` and `-x` are
                // punctuation and bind without a space.
                if self.style == FormatStyle::English {
                    match op {
                        UnaryOp::Not => self.write(" "),
                        UnaryOp::Neg if !matches!(operand.as_ref(), Expr::Number(_)) => {
                            self.write(" ")
                        }
                        UnaryOp::Neg => {}
                    }
                }
                self.format_expression_at(operand, PRECEDENCE_UNARY);
            }
            Expr::Call {
                name,
                args,
                type_args,
            } => {
                self.write(name);
                self.write_call_type_args(type_args);
                self.write_arguments(args);
            }
            Expr::Property { object, property } => {
                self.format_expression_at(object, PRECEDENCE_PRIMARY);
                self.write(".");
                self.write(property);
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
                type_args,
            } => {
                self.format_expression_at(receiver, PRECEDENCE_PRIMARY);
                self.write(".");
                self.write(method);
                self.write_call_type_args(type_args);
                self.write_arguments(args);
            }
            // `object at index` is the spelling SPEC.md § List Operations
            // documents, and the parser reads both it and `object[index]` as
            // one `Expr::Index`. The bracketed form is written back because it
            // is the one that is also valid on a line whose expression has not
            // been fully parenthesised — canonicalising to one spelling is the
            // formatter's job, and the two are the same operation.
            Expr::Index { object, index } => {
                self.format_expression_at(object, PRECEDENCE_PRIMARY);
                self.write("[");
                self.format_expression(index);
                self.write("]");
            }
            Expr::InterpolatedText(parts) => {
                self.write("\"");
                for part in parts {
                    match part {
                        Expr::Text(s) => self.write(&escape_text(s)),
                        _ => {
                            self.write("{");
                            self.format_expression(part);
                            self.write("}");
                        }
                    }
                }
                self.write("\"");
            }
            Expr::List(items) => {
                self.write("[");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.format_expression(item);
                }
                self.write("]");
            }
            Expr::Record(fields) => {
                // `{a: 1}` is the whole syntax: `record` is an ordinary
                // identifier, so writing it would read back as a bare word.
                self.write("{");
                for (i, (key, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.write(key);
                    self.write(": ");
                    self.format_expression(value);
                }
                self.write("}");
            }
            // A guarded call prints as it is written, so the output reads back
            // as the guard rather than as the bare call it wraps.
            Expr::MightFail(inner) => {
                self.write("might fail ");
                self.format_expression(inner);
            }
            Expr::ChannelCreate { capacity } => {
                self.write("new channel");
                if let Some(capacity) = capacity {
                    self.write("(");
                    self.format_expression(capacity);
                    self.write(")");
                }
            }
            Expr::ChannelReceive { channel } => {
                self.write("receive from ");
                self.format_expression_at(channel, PRECEDENCE_PRIMARY);
            }
            Expr::Spawn { call, .. } => {
                self.write("spawn ");
                self.format_expression_at(call, PRECEDENCE_PRIMARY);
            }
            Expr::Await { task } => {
                self.write("await ");
                self.format_expression_at(task, PRECEDENCE_UNARY);
            }
            Expr::Expect { actual, expected } => {
                self.write("expect ");
                self.format_expression(actual);
                self.write(" to be ");
                self.format_expression(expected);
            }
            // A literal is written as the block it is, so the output reads back
            // as the literal it was parsed from: the body is indented under its
            // own `to (`, and the `end` closes it at the indentation of the
            // statement the literal belongs to.
            Expr::FunctionLiteral { params, body } => {
                self.write("to ");
                self.write("(");
                self.write(&params.join(", "));
                self.write(")");
                self.newline();
                self.format_block(body);
                self.write_keyword_line("end");
            }
        }

        if parenthesise {
            self.write(")");
        }
    }

    fn write_arguments(&mut self, args: &[Expr]) {
        self.write("(");
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                self.write(", ");
            }
            self.format_expression(arg);
        }
        self.write(")");
    }

    /// Writes every comment that begins before `line` and has not been written
    /// yet, at the indentation of the statement it precedes.
    fn emit_comments(&mut self, line: usize) {
        while self.next_comment < self.comments.len() {
            let comment = &self.comments[self.next_comment];
            if comment.line >= line {
                break;
            }
            let text = comment.text.clone();
            self.write_indent();
            self.write(&text);
            self.newline();
            self.next_comment += 1;
        }
    }

    /// Writes the `//` escape hatch the lexer understands, so the text reads
    /// back as the same characters. Everything else — `{`, `}`, emoji, CJK,
    /// combining marks — is written as it stands.
    fn format_string_literal(&mut self, s: &str) {
        self.write("\"");
        self.write(&escape_text(s));
        self.write("\"");
    }

    /// Writes an operator the way the parser reads it back. Only `is` and
    /// `is not` are spellings the lexer produces today: `%` is the remainder
    /// operator, and `<`, `<=`, `>`, `>=` and `in` have no token at all, so
    /// those variants cannot reach this formatter from source text and are
    /// written in the symbolic form for a future lexer that grows them.
    fn format_binary_op(&mut self, op: &BinaryOp) {
        let s = match op {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Mod => "%",
            BinaryOp::Equal if self.style == FormatStyle::Terse => "==",
            BinaryOp::Equal => "is",
            BinaryOp::NotEqual if self.style == FormatStyle::Terse => "!=",
            BinaryOp::NotEqual => "is not",
            BinaryOp::Less => "<",
            BinaryOp::LessEqual => "<=",
            BinaryOp::Greater => ">",
            BinaryOp::GreaterEqual => ">=",
            BinaryOp::And => "and",
            BinaryOp::Or => "or",
            // `in` has no symbol of its own, and `x in list` does not parse:
            // membership is reached through `is`, so the formatter must write
            // the `is` back or the formatted source stops being Redblue.
            BinaryOp::In => "is in",
        };
        self.write(s);
    }

    fn format_unary_op(&mut self, op: &UnaryOp) {
        match op {
            UnaryOp::Neg => self.write("-"),
            UnaryOp::Not if self.style == FormatStyle::Terse => self.write("!"),
            UnaryOp::Not => self.write("not"),
        }
    }

    fn indent(&mut self) {
        self.indent += 4;
    }

    fn dedent(&mut self) {
        self.indent = self.indent.saturating_sub(4);
    }

    /// Writes the next comment, if it was written on `line` itself, at the end of
    /// the text already on the line. A comment that shared a line with a
    /// statement keeps that position rather than being pushed onto a line of
    /// its own, which is also what stops it from drifting out of its block.
    fn write_trailing_comment(&mut self, line: usize) {
        let Some(comment) = self.comments.get(self.next_comment) else {
            return;
        };
        if comment.line != line {
            return;
        }
        let text = comment.text.clone();
        self.write(" ");
        self.write(&text);
        self.next_comment += 1;
    }

    /// Writes a word that opens or closes a block at the start of its own
    /// line: `else`, `catch`, `finally` and the `end` that closes a block all
    /// sit at the indentation of the statement they belong to, which is one
    /// level out from the block itself.
    ///
    /// `self.last_line` is the line of the keyword being written —
    /// [`Formatter::emit_block_tail`] recorded it — so a comment that trailed
    /// the keyword in the source is still recognised here.
    fn write_keyword_line(&mut self, word: &str) {
        self.write_indent();
        self.write(word);
        self.write_trailing_comment(self.last_line);
    }

    /// Ends the line that *opens* a block: `if … then`, `for each …`,
    /// `repeat … times`, `while …`, `to …`, `object …`, `try`, `test …` and so
    /// on, all of which the author may have written a comment at the end of.
    ///
    /// Such a comment belongs to the statement's own line, so it is claimed
    /// here rather than left for the enclosing
    /// [`Formatter::format_statements`]. Left there it is looked for *after*
    /// the whole statement has been written, which put it in one of three
    /// wrong places: as a leading comment on the block's first statement
    /// (`if 1 is 1 then // note` became a note on the `say` inside), trailing
    /// the `end` that closed the block, or — for a block with an empty body —
    /// trailing that same `end`. All three move the note off the line its
    /// author wrote it on and make it read as a comment about something else.
    fn open_line(&mut self, line: usize) {
        self.write_trailing_comment(line);
        self.newline();
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.output.push(' ');
        }
    }

    fn newline(&mut self) {
        self.output.push('\n');
    }

    fn write(&mut self, s: &str) {
        self.output.push_str(s);
    }
}

impl Default for Formatter {
    fn default() -> Self {
        Self::new()
    }
}

/// Escapes the characters a text literal cannot carry verbatim.
fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

/// Whether `formatted` differs from `source`.
///
/// The comparison is exact: a missing trailing newline, a line of trailing
/// spaces, or a blank line at the end of the file are differences, because
/// trimming them first is how a file with trailing whitespace came to be
/// reported as already formatted.
pub fn needs_reformat(source: &str, formatted: &str) -> bool {
    source != formatted
}

pub fn format(source: &str) -> Result<String, String> {
    format_with_style(source, FormatStyle::English)
}

/// Formats `source` in `style`. The output parses back to the same tree as the
/// source; only the surface spelling of aliases and operators differs.
pub fn format_with_style(source: &str, style: FormatStyle) -> Result<String, String> {
    let mut formatter = Formatter::with_style(style);
    formatter.format(source)
}

/// Alias for [`format_with_style`] for callers that name the style explicitly
/// in the function.
pub fn format_style(source: &str, style: FormatStyle) -> Result<String, String> {
    format_with_style(source, style)
}
